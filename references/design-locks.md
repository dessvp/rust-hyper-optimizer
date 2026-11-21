# Design locks: make the wrong program fail to compile

Pick the pattern from the shape of the lifecycle. Every block on this page compiles under
this repository's lints.

| Shape | Pattern |
|---|---|
| Events carry no data (intents, refunds, jobs, sessions, connections) | **L: the `lifecycle!` brick: write the table, nothing else** |
| Linear, known at compile time (connect → authenticate → use) | A: typestate |
| Driven by runtime events that carry data (an order's fill quantity) | L for the lifecycle, plus the aggregate that does the arithmetic and picks the table event — see `example/crates/domain/src/order.rs` |
| Large or generated transition set | B′: transition table |
| Linear outside, dynamic inside (`Parser<Ready>` → `Parser<Streaming>`) | C: a typestate handle that owns a B machine |

Never booleans (`is_authenticated`) or `Option` fields that are only valid together.

## Choosing the machine

Ask in this order and stop at the first yes. Then write the answer in the `domain` crate docs
as `//! Machine: <pattern> because <reason>`; the gate refuses a domain crate that has a state
machine and no such line.

1. **Is the state stored, shared between threads, or does it cross a request, a task or a
   row?** Then it must be a runtime value, because a typestate has no runtime tag: it
   cannot be written to a database, sent over a channel as one type, or kept in `AppState`.
   Go to 2.
2. **Do the events carry no data?** Use **L**, the `lifecycle!` table. **Does data decide
   the next state** (a fill quantity that completes an order or not)? Use **B**, a payload-free
   enum with one total `transition`, and keep the arithmetic in the aggregate: the aggregate
   picks the data-free event and asks the table (the template's `Order` does this).
3. **Do events arrive as raw bytes at a high rate** (a parser, a protocol decoder)? Use
   **B′**, the flat transition table.
4. **Is it a linear flow with one owner inside one function or task** (a handshake, a builder,
   a transaction)? Use **A**, a typestate, and convert to a runtime enum at the boundary
   (`TryFrom<Row>`, `From<State>` for the wire).
5. **Linear outside, dynamic inside?** Use **C**, a typestate that owns a B machine.

A typestate in `axum` state, a database row or a request extractor is the usual cause of
trait-bound errors that models cannot untangle. The test above rules it out by construction.

## A. Typestate

Each transition consumes `self`, so a stale handle cannot be reused, and a method that
needs a later stage does not exist on an earlier one.

```rust
use core::marker::PhantomData;

/// Stage marker: nothing established yet.
#[derive(Debug)]
pub struct Disconnected;
/// Stage marker: transport is up, peer identity unknown.
#[derive(Debug)]
pub struct Connected;
/// Stage marker: peer identity verified.
#[derive(Debug)]
pub struct Authenticated;

/// A session whose lifecycle stage is part of its type. Zero runtime cost.
#[derive(Debug)]
pub struct Session<Stage> {
    peer: String,
    stage: PhantomData<Stage>,
}

impl Session<Disconnected> {
    /// Describes a session with `peer`.
    #[must_use]
    pub const fn new(peer: String) -> Self {
        Self { peer, stage: PhantomData }
    }

    /// Moves to the next stage; the disconnected value is gone.
    #[must_use]
    pub fn connect(self) -> Session<Connected> {
        Session { peer: self.peer, stage: PhantomData }
    }
}

impl Session<Connected> {
    /// Only a connected session can authenticate. On failure the caller gets it back.
    pub fn authenticate(self, token: &str) -> Result<Session<Authenticated>, Self> {
        if token.is_empty() {
            return Err(self);
        }
        Ok(Session { peer: self.peer, stage: PhantomData })
    }
}

impl Session<Authenticated> {
    /// Exists only after authentication: calling it earlier is a compile error.
    #[must_use]
    pub fn peer(&self) -> &str {
        &self.peer
    }
}
```

For builders, derive it: with `bon`, forgetting a required field does not compile.

```rust
/// Connection pool settings.
#[derive(Debug, bon::Builder)]
pub struct PoolSettings {
    max_connections: u32,
    #[builder(default = 30)]
    acquire_timeout_secs: u64,
    label: Option<String>,
}

/// `max_connections` is required; the others have defaults.
#[must_use]
pub fn small_pool() -> PoolSettings {
    PoolSettings::builder().max_connections(8).build()
}

impl PoolSettings {
    /// A one-line description for logs.
    #[must_use]
    pub fn describe(&self) -> String {
        let label = self.label.as_deref().unwrap_or("default");
        format!("{label}: {} connections, {}s", self.max_connections, self.acquire_timeout_secs)
    }
}
```

## B′. Transition table

The array type carries the state and class counts, so a missing row or column is a compile
error. Lookups use `.get()`: with indices that come from exhaustive `match`es the bounds
checks are optimised away, and nothing can panic.

```rust
/// Parser state: payload-free, one byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    /// Between numbers.
    Start,
    /// Inside a run of digits.
    Number,
    /// Input rejected; absorbing.
    Invalid,
}

#[derive(Debug, Clone, Copy)]
enum Class {
    Digit,
    Comma,
    Other,
}

const STATES: usize = 3;
const CLASSES: usize = 3;

/// `TRANSITIONS[state][class]`.
const TRANSITIONS: [[State; CLASSES]; STATES] = [
    // Digit         Comma           Other
    [State::Number, State::Invalid, State::Invalid], // Start
    [State::Number, State::Start, State::Invalid],   // Number
    [State::Invalid, State::Invalid, State::Invalid], // Invalid
];

impl Class {
    const fn of(byte: u8) -> Self {
        match byte {
            b'0'..=b'9' => Self::Digit,
            b',' => Self::Comma,
            _ => Self::Other,
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Digit => 0,
            Self::Comma => 1,
            Self::Other => 2,
        }
    }
}

impl State {
    const fn index(self) -> usize {
        match self {
            Self::Start => 0,
            Self::Number => 1,
            Self::Invalid => 2,
        }
    }

    /// Advances by one input byte. Total: every `(state, byte)` pair has an entry.
    #[must_use]
    pub fn step(self, byte: u8) -> Self {
        TRANSITIONS
            .get(self.index())
            .and_then(|row| row.get(Class::of(byte).index()))
            .copied()
            .unwrap_or(Self::Invalid)
    }
}

/// `true` if `input` is a comma-separated list of unsigned integers.
#[must_use]
pub fn is_number_list(input: &[u8]) -> bool {
    input.iter().fold(State::Start, |state, &byte| state.step(byte)) == State::Number
}
```

## Zero-cost locks

**Parse, don't validate.** A value that exists is valid: `nutype` (see `Symbol`, `Quantity`
and `PageLimit` in `example/crates/domain/src/`) or a private field behind `try_new`.
Functions take the newtype, so nothing downstream re-checks.

Decide per type whether to *normalise* or to *reject*. `Symbol` uses
`sanitize(trim, uppercase)` because ` btc-usd ` and `BTC-USD` mean the same instrument.
Do not copy that for a strict format: if the specification says "exactly three upper-case
letters", validate only, so `usd` is an error rather than silently becoming `USD`. A
sanitiser changes what the caller sent; use one only when every accepted spelling is
genuinely equivalent.

**Capacities in the type, checked at compile time.** An associated `const` with an `assert!`
is evaluated when the type is instantiated: a bad capacity never builds, and the mask
arithmetic is a compile-time constant.

```rust
/// Fixed-capacity FIFO. `N` must be a power of two, so wrap-around is one bitwise AND.
#[derive(Debug)]
pub struct Ring<T, const N: usize> {
    slots: [Option<T>; N],
    head: usize,
    len: usize,
}

impl<T, const N: usize> Ring<T, N> {
    const MASK: usize = {
        assert!(N.is_power_of_two(), "Ring capacity must be a power of two");
        N - 1
    };

    /// An empty ring.
    #[must_use]
    pub const fn new() -> Self {
        Self { slots: [const { None }; N], head: 0, len: 0 }
    }

    /// Appends `value`, or hands it back when full: backpressure, never growth.
    pub fn push(&mut self, value: T) -> Result<(), T> {
        if self.len == N {
            return Err(value);
        }
        let tail = self.head.wrapping_add(self.len) & Self::MASK;
        let Some(slot) = self.slots.get_mut(tail) else { return Err(value) };
        *slot = Some(value);
        self.len = self.len.wrapping_add(1);
        Ok(())
    }

    /// Removes the oldest element.
    pub fn pop(&mut self) -> Option<T> {
        let value = self.slots.get_mut(self.head)?.take()?;
        self.head = self.head.wrapping_add(1) & Self::MASK;
        self.len = self.len.wrapping_sub(1);
        Some(value)
    }
}

impl<T, const N: usize> Default for Ring<T, N> {
    fn default() -> Self {
        Self::new()
    }
}
```

**Proof tokens.** A zero-sized type with a private field can only be minted by the function
that performed the check. A fast path that takes the token cannot be reached without it.
`Authenticated` in `example/crates/adapters/src/http/auth.rs` is the same idea for requests.

```rust
/// Proof that an order passed the risk limits. Only [`check_risk`] can create one.
#[derive(Debug, Clone, Copy)]
pub struct RiskChecked(());

/// The one place the limit is enforced.
#[must_use]
pub fn check_risk(notional: u64, limit: u64) -> Option<RiskChecked> {
    (notional <= limit).then_some(RiskChecked(()))
}

/// Hot path: demands the proof instead of re-checking. Skipping the check is a type error.
#[must_use]
pub const fn submit(_proof: RiskChecked, notional: u64) -> u64 {
    notional
}
```

**Sealed traits.** When a public trait carries an invariant, stop other crates from
implementing it, so every implementation is one you wrote and verified.

```rust
mod sealed {
    pub trait Sealed {}
}

/// Venues this crate knows how to price for. Sealed: usable outside, implementable only here.
pub trait Venue: sealed::Sealed {
    /// Smallest price increment, in minor units.
    const TICK: u64;
}

/// The spot venue.
#[derive(Debug)]
pub struct Spot;

impl sealed::Sealed for Spot {}

impl Venue for Spot {
    const TICK: u64 = 1;
}

/// Rounds `price` down to the venue's tick.
#[must_use]
pub const fn round_to_tick<V: Venue>(price: u64) -> u64 {
    match price.checked_rem(V::TICK) {
        Some(remainder) => price.saturating_sub(remainder),
        None => price,
    }
}
```

## L. The `lifecycle!` brick

Use this first. It lives in `crates/lifecycle`; a crate that needs it adds
`lifecycle = { path = "../lifecycle" }` to its dependencies. The model writes the table. The
macro writes the enums, the total transition function, the tests and the Kani proof, and the
compiler rejects a table with a duplicate transition, a terminal state that has a way out, a
state with no way out that is not terminal, or a state nothing reaches.

```rust
lifecycle::lifecycle! {
    /// Where a job is.
    pub enum JobState {
        /// Waiting for a worker.
        Queued,
        /// A worker has it.
        Running,
        /// Finished.
        Done,
        /// Gave up.
        Failed,
    }
    /// What can happen to a job.
    pub enum JobEvent {
        /// A worker picks it up.
        Start,
        /// The work finished.
        Finish,
        /// The work failed.
        Fail,
    }
    initial Queued;
    transitions {
        Queued + Start => Running,
        Running + Finish => Done,
        Running + Fail => Failed,
    }
    terminal [Done, Failed];
    tests job_table_tests;
}
```

`JobState::Queued.next(JobEvent::Start)` is `Some(JobState::Running)`; an event the
lifecycle forbids gives `None`, and the caller turns that into its own typed error (HTTP 409
at the edge). There is nothing to write beyond the table and that mapping.

Events that carry data (a settle with an outcome) become one event per outcome. The edge
(`TryFrom` on the request) picks the event, so the table stays payload-free. When the event
really must carry data that changes the next state, use pattern B.

The order slice (`example/crates/domain/src/order.rs`) is the worked case. Its table has
`PartFill`, `Complete` and `Cancel` as events: the legal moves of open, partially filled,
filled and cancelled. The quantity stays outside the table. `transition(state, quantity,
filled, event)` rejects a terminal state first, checks `filled + fill <= quantity` with
checked arithmetic (an overfill is its own typed error), picks `Complete` when the order
becomes full and `PartFill` otherwise, and asks `state.next(step)` for the new state.
`Order::apply` wraps it and keeps the fields in step. The macro's proof covers the table;
the order's own Kani proof covers the arithmetic the table cannot see.

## T. A typestate builder with `bon`

For a value built in one place, `bon` writes the typestate builder: `build()` does not exist
until every required field is set, so a forgotten field is a compile error, and there is no
runtime tag. The builder lives inside one function; what it builds is an ordinary struct.

```rust
use bon::Builder;

/// A connection request. The compiler refuses `build()` until `host` and `port` are set.
#[derive(Debug, Builder)]
pub struct ConnectRequest {
    /// Where to connect.
    #[builder(into)]
    pub host: String,
    /// Which port.
    pub port: u16,
    /// Seconds before giving up.
    #[builder(default = 30)]
    pub timeout_secs: u64,
}
```

Use it as `ConnectRequest::builder().host("db").port(5432).build()`. Leaving out `port`
does not compile (the self-test checks that, and the message).
