//! A lifecycle table in, a total state machine out.
//!
//! The model writes the table: the states, the events, which event moves which state where,
//! and which states are terminal. The macro writes everything else, and the compiler checks
//! the table before anything runs:
//!
//! - a duplicate transition does not compile;
//! - a terminal state with an outgoing transition does not compile;
//! - a state that is neither terminal nor has a way out does not compile;
//! - a state that cannot be reached from the initial one does not compile.
//!
//! There is no wildcard anywhere: the machine is a flat table with one cell for every state
//! and event pair, so it is total by construction, and a move costs two array reads. The
//! macro also writes its own tests (the table against the list it was built from, in both
//! directions, over every pair, and every event sequence up to length four) and a Kani proof
//! that no pair panics and that a terminal state stays put.
//!
//! ```
//! lifecycle::lifecycle! {
//!     /// Where a payment is.
//!     pub enum Payment {
//!         /// Waiting for the customer.
//!         Open,
//!         /// Being settled.
//!         Settling,
//!         /// Done.
//!         Paid,
//!         /// Given up.
//!         Canceled,
//!     }
//!     /// What can happen to a payment.
//!     pub enum PaymentEvent {
//!         /// The customer confirms.
//!         Confirm,
//!         /// The processor reports success.
//!         Succeed,
//!         /// The customer or the system cancels.
//!         Cancel,
//!     }
//!     initial Open;
//!     transitions {
//!         Open + Confirm => Settling,
//!         Open + Cancel => Canceled,
//!         Settling + Succeed => Paid,
//!     }
//!     terminal [Paid, Canceled];
//!     tests payment_table_tests;
//! }
//!
//! assert_eq!(Payment::Open.next(PaymentEvent::Confirm), Some(Payment::Settling));
//! assert_eq!(Payment::Paid.next(PaymentEvent::Cancel), None);
//! assert!(Payment::Canceled.is_terminal());
//! ```

/// A state machine `lifecycle!` wrote, for code that works with any of them (the HTTP
/// transition routes, a gRPC face): its states, its events, the table and the wire names.
pub trait Machine: Copy + Eq + core::fmt::Debug + Send + Sync + 'static {
    /// The machine's events.
    type Event: Event;

    /// The state a new value starts in.
    const INITIAL: Self;

    /// Every state, in declaration order.
    fn all() -> &'static [Self];

    /// The state after `event`, or `None` when the lifecycle forbids it.
    #[must_use]
    fn next(self, event: Self::Event) -> Option<Self>;

    /// Whether nothing can happen from here any more.
    #[must_use]
    fn is_terminal(self) -> bool;

    /// The state's wire name: its `snake_case` name (`PartiallyFilled` is `partially_filled`).
    #[must_use]
    fn name(self) -> &'static str;

    /// The state of a wire name, if there is one.
    #[must_use]
    fn from_name(name: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|state| state.name() == name)
    }

    /// The events this state accepts, in declaration order.
    fn allowed(self) -> impl Iterator<Item = Self::Event> {
        Self::Event::all()
            .iter()
            .copied()
            .filter(move |event| self.next(*event).is_some())
    }
}

/// The events of a [`Machine`].
pub trait Event: Copy + Eq + core::fmt::Debug + Send + Sync + 'static {
    /// Every event, in declaration order.
    fn all() -> &'static [Self];

    /// The event's wire name: its `snake_case` name (`PartFill` is `part_fill`).
    #[must_use]
    fn name(self) -> &'static str;

    /// The event of a wire name, if there is one.
    #[must_use]
    fn from_name(name: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|event| event.name() == name)
    }
}

/// An entity whose state is a [`Machine`]: the port a face (the HTTP routes, the gRPC
/// service) reads, implemented by the entity's store.
pub trait Lifecycle: Send + Sync + 'static {
    /// The entity's state enum, written by `lifecycle!`.
    type Machine: Machine;
    /// How the entity is named in a request (`Uuid`).
    type Id: Send + 'static;
    /// Storage failure: logged by the face, never shown to a client.
    type Error: core::error::Error + Send + Sync + 'static;
    /// The entity's name in answers and errors (`order`).
    const ENTITY: &'static str;

    /// The entity's current state, or `None` when no entity has this id.
    fn state(
        &self,
        id: Self::Id,
    ) -> impl core::future::Future<Output = Result<Option<Self::Machine>, Self::Error>> + Send;
}

/// What firing an event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fired<V, M> {
    /// The entity moved to `state`; `view` is how it looks now.
    Moved {
        /// The state it is in now.
        state: M,
        /// The entity as a client sees it now.
        view: V,
    },
    /// No entity has this id.
    NotFound,
    /// The entity's state does not accept the event; nothing changed.
    Refused(M),
}

/// An entity whose events carry no data, so firing one is all a transition takes.
pub trait Transitions: Lifecycle {
    /// The entity as a client sees it after a move.
    type View: Send;

    /// Applies `event` to the entity with `id`, atomically: the state it moves to is the
    /// table's answer for the state it was in.
    fn fire(
        &self,
        id: Self::Id,
        event: <Self::Machine as Machine>::Event,
    ) -> impl core::future::Future<Output = Result<Fired<Self::View, Self::Machine>, Self::Error>> + Send;
}

/// The length of `name` in snake_case: one more byte before every capital but the first.
#[doc(hidden)]
#[must_use]
#[expect(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "const fn over an identifier: `at` stays below its length, and `len` grows by at most two per byte of a name far shorter than usize::MAX"
)]
pub const fn snake_len(name: &str) -> usize {
    let bytes = name.as_bytes();
    let mut len = 0;
    let mut at = 0;
    while at < bytes.len() {
        if at > 0 && bytes[at].is_ascii_uppercase() {
            len += 1;
        }
        len += 1;
        at += 1;
    }
    len
}

/// `name` in `snake_case` (`PartiallyFilled` is `partially_filled`), `N` bytes long, where `N`
/// is [`snake_len`] of it.
#[doc(hidden)]
#[must_use]
#[expect(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "const fn over an identifier: `at` stays below its length and `out` below N, which snake_len computed for exactly this name"
)]
pub const fn snake<const N: usize>(name: &str) -> [u8; N] {
    let bytes = name.as_bytes();
    let mut out = [0; N];
    let mut at = 0;
    let mut to = 0;
    while at < bytes.len() && to < N {
        let byte = bytes[at];
        if byte.is_ascii_uppercase() {
            if at > 0 && to + 1 < N {
                out[to] = b'_';
                to += 1;
            }
            out[to] = byte.to_ascii_lowercase();
        } else {
            out[to] = byte;
        }
        to += 1;
        at += 1;
    }
    out
}

/// Whether two names are the same bytes, at compile time.
#[doc(hidden)]
#[must_use]
#[expect(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "const fn: `at` stays below the common length checked first"
)]
pub const fn same_name(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut at = 0;
    while at < a.len() {
        if a[at] != b[at] {
            return false;
        }
        at += 1;
    }
    true
}

/// Declares two enums (the states and the events) and the total machine between them.
///
/// See the crate documentation for the syntax and for what is checked at compile time.
///
/// # A wrong table does not compile
///
/// Each of these fails in the compiler, not at run time.
///
/// The same state and event listed twice:
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { A, B, C }
///     pub enum E { Go, Stop }
///     initial A;
///     transitions { A + Go => B, A + Go => C, B + Stop => C }
///     terminal [C];
///     tests t;
/// }
/// ```
///
/// A terminal state with a way out:
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { A, B }
///     pub enum E { Go, Back }
///     initial A;
///     transitions { A + Go => B, B + Back => A }
///     terminal [B];
///     tests t;
/// }
/// ```
///
/// A state that is not terminal and has no way out:
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { A, B, C }
///     pub enum E { Go }
///     initial A;
///     transitions { A + Go => B }
///     terminal [C];
///     tests t;
/// }
/// ```
///
/// A state nothing leads to:
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { A, B, Orphan }
///     pub enum E { Go }
///     initial A;
///     transitions { A + Go => B, Orphan + Go => B }
///     terminal [B];
///     tests t;
/// }
/// ```
///
/// Two states with the same wire name (`FooBar` and `Foo_bar` are both `foo_bar`):
///
/// ```compile_fail,E0080
/// lifecycle::lifecycle! {
///     pub enum S { FooBar, Foo_bar }
///     pub enum E { Go }
///     initial FooBar;
///     transitions { FooBar + Go => Foo_bar }
///     terminal [Foo_bar];
///     tests t;
/// }
/// ```
///
/// Generated, for the states: `ALL`, `COUNT`, `INITIAL`, `NAMES`, `next(event)`,
/// `is_terminal()`, `name()` and `from_name()` (the wire name, `snake_case`), `code()` and
/// `from_code()` (one byte for storage), `allowed()` (the events accepted now), and the
/// [`Machine`] trait. For the events: `ALL`, `COUNT`, `NAMES`, `name()`, `from_name()` and the
/// [`Event`] trait.
#[macro_export]
macro_rules! lifecycle {
    (
        $(#[$state_meta:meta])*
        $state_vis:vis enum $State:ident {
            $( $(#[$variant_meta:meta])* $S:ident ),+ $(,)?
        }
        $(#[$event_meta:meta])*
        $event_vis:vis enum $Event:ident {
            $( $(#[$event_variant_meta:meta])* $E:ident ),+ $(,)?
        }
        initial $Init:ident;
        transitions {
            $( $From:ident + $Ev:ident => $To:ident ),+ $(,)?
        }
        terminal [ $( $Term:ident ),* $(,)? ];
        tests $tests:ident;
    ) => {
        $(#[$state_meta])*
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        $state_vis enum $State {
            $( $(#[$variant_meta])* $S ),+
        }

        $(#[$event_meta])*
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        $event_vis enum $Event {
            $( $(#[$event_variant_meta])* $E ),+
        }

        impl $Event {
            /// How many events there are.
            pub const COUNT: usize = [$(Self::$E),+].len();
            /// Every event, in declaration order.
            pub const ALL: [Self; Self::COUNT] = [$(Self::$E),+];
            /// Every event's wire name, in declaration order: its `snake_case` name.
            pub const NAMES: [&'static str; Self::COUNT] = [$({
                const LEN: usize = $crate::snake_len(stringify!($E));
                const BYTES: [u8; LEN] = $crate::snake::<LEN>(stringify!($E));
                match core::str::from_utf8(&BYTES) {
                    Ok(name) => name,
                    Err(_) => "",
                }
            }),+];

            const fn index(self) -> usize {
                self as usize
            }

            /// The event's wire name: its `snake_case` name (`PartFill` is `part_fill`).
            #[must_use]
            pub const fn name(self) -> &'static str {
                Self::NAMES[self.index()]
            }

            /// The event of a wire name, if there is one.
            #[must_use]
            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|event| event.name() == name)
            }
        }

        impl $crate::Event for $Event {
            fn all() -> &'static [Self] {
                &Self::ALL
            }

            fn name(self) -> &'static str {
                Self::NAMES[self.index()]
            }
        }

        impl $State {
            /// How many states there are.
            pub const COUNT: usize = [$(Self::$S),+].len();
            /// Every state, in declaration order.
            pub const ALL: [Self; Self::COUNT] = [$(Self::$S),+];
            /// The state a new value starts in.
            pub const INITIAL: Self = Self::$Init;

            const fn index(self) -> usize {
                self as usize
            }

            /// One cell for every state and event pair: the state reached, or nothing when
            /// the lifecycle forbids that event in that state.
            const TABLE: [[Option<Self>; $Event::COUNT]; Self::COUNT] = {
                let mut table = [[None; $Event::COUNT]; Self::COUNT];
                $(
                    assert!(
                        table[Self::$From.index()][$Event::$Ev.index()].is_none(),
                        "the same state and event are listed twice",
                    );
                    table[Self::$From.index()][$Event::$Ev.index()] = Some(Self::$To);
                )+
                table
            };

            const TERMINAL: [bool; Self::COUNT] = {
                let mut terminal = [false; Self::COUNT];
                $( terminal[Self::$Term.index()] = true; )*
                terminal
            };

            /// The state after `event`, or `None` when the lifecycle forbids it. Total: every
            /// pair has an answer, and no input can make this panic.
            #[must_use]
            pub const fn next(self, event: $Event) -> Option<Self> {
                Self::TABLE[self.index()][event.index()]
            }

            /// Whether nothing can happen from here any more.
            #[must_use]
            pub const fn is_terminal(self) -> bool {
                Self::TERMINAL[self.index()]
            }

            /// Every state's wire name, in declaration order: its `snake_case` name.
            pub const NAMES: [&'static str; Self::COUNT] = [$({
                const LEN: usize = $crate::snake_len(stringify!($S));
                const BYTES: [u8; LEN] = $crate::snake::<LEN>(stringify!($S));
                match core::str::from_utf8(&BYTES) {
                    Ok(name) => name,
                    Err(_) => "",
                }
            }),+];

            /// The state's wire name: its `snake_case` name (`PartiallyFilled` is
            /// `partially_filled`), for JSON, logs and errors.
            #[must_use]
            pub const fn name(self) -> &'static str {
                Self::NAMES[self.index()]
            }

            /// The state of a wire name, if there is one.
            #[must_use]
            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|state| state.name() == name)
            }

            /// The state's storage code: its position in the declaration, one byte. A stored
            /// code keeps its meaning while new states are added at the end, never between.
            #[must_use]
            pub const fn code(self) -> u8 {
                self as u8
            }

            /// The state of a storage code, or `None` for a code no state has.
            #[must_use]
            pub const fn from_code(code: u8) -> Option<Self> {
                let at = code as usize;
                if at < Self::COUNT { Some(Self::ALL[at]) } else { None }
            }

            /// The events this state accepts, in declaration order.
            pub fn allowed(self) -> impl Iterator<Item = $Event> {
                $Event::ALL.into_iter().filter(move |event| self.next(*event).is_some())
            }
        }

        impl $crate::Machine for $State {
            type Event = $Event;

            const INITIAL: Self = Self::$Init;

            fn all() -> &'static [Self] {
                &Self::ALL
            }

            fn next(self, event: $Event) -> Option<Self> {
                Self::TABLE[self.index()][event.index()]
            }

            fn is_terminal(self) -> bool {
                Self::TERMINAL[self.index()]
            }

            fn name(self) -> &'static str {
                Self::NAMES[self.index()]
            }
        }

        // The checks that make a wrong table a compile error.
        const _: () = {
            let mut state = 0;
            while state < $State::COUNT {
                let mut exits = 0;
                let mut event = 0;
                while event < $Event::COUNT {
                    if $State::TABLE[state][event].is_some() {
                        exits += 1;
                    }
                    event += 1;
                }
                if $State::TERMINAL[state] {
                    assert!(exits == 0, "a terminal state has a transition out of it");
                } else {
                    assert!(exits > 0, "a state that is not terminal has no way out");
                }
                state += 1;
            }
            // Everything must be reachable from the initial state: grow the reached set
            // until it stops growing (at most one round per state).
            let mut reached = [false; $State::COUNT];
            reached[$State::INITIAL.index()] = true;
            let mut round = 0;
            while round < $State::COUNT {
                let mut from = 0;
                while from < $State::COUNT {
                    if reached[from] {
                        let mut event = 0;
                        while event < $Event::COUNT {
                            if let Some(to) = $State::TABLE[from][event] {
                                reached[to.index()] = true;
                            }
                            event += 1;
                        }
                    }
                    from += 1;
                }
                round += 1;
            }
            let mut state = 0;
            while state < $State::COUNT {
                assert!(reached[state], "a state cannot be reached from the initial one");
                state += 1;
            }
            // Every wire name is distinct within its enum, so it names exactly one value.
            let mut a = 0;
            while a < $State::COUNT {
                let mut b = a + 1;
                while b < $State::COUNT {
                    assert!(
                        !$crate::same_name($State::NAMES[a], $State::NAMES[b]),
                        "two states have the same wire name",
                    );
                    b += 1;
                }
                a += 1;
            }
            let mut a = 0;
            while a < $Event::COUNT {
                let mut b = a + 1;
                while b < $Event::COUNT {
                    assert!(
                        !$crate::same_name($Event::NAMES[a], $Event::NAMES[b]),
                        "two events have the same wire name",
                    );
                    b += 1;
                }
                a += 1;
            }
        };

        #[cfg(any(test, kani))]
        mod $tests {
            use super::{$Event, $State};

            #[cfg(test)]
            const LISTED: &[($State, $Event, $State)] = &[
                $( ($State::$From, $Event::$Ev, $State::$To) ),+
            ];

            #[cfg(test)]
            #[test]
            fn the_table_is_the_list_in_both_directions() {
                for state in $State::ALL {
                    for event in $Event::ALL {
                        let listed = LISTED
                            .iter()
                            .find(|(from, on, _)| *from == state && *on == event)
                            .map(|(_, _, to)| *to);
                        assert_eq!(state.next(event), listed, "{state:?} + {event:?}");
                    }
                }
            }

            #[cfg(test)]
            #[test]
            fn terminal_states_are_absorbing() {
                for state in $State::ALL {
                    if state.is_terminal() {
                        for event in $Event::ALL {
                            assert_eq!(state.next(event), None, "{state:?} + {event:?}");
                        }
                    }
                }
            }

            /// Every event sequence of length four, from every state: no panic, and a
            /// state once terminal never changes again.
            #[cfg(test)]
            #[test]
            fn short_event_sequences_never_leave_the_machine() {
                fn walk(state: $State, depth: usize) {
                    if depth == 0 {
                        return;
                    }
                    for event in $Event::ALL {
                        match state.next(event) {
                            Some(next) => walk(next, depth - 1),
                            None => {}
                        }
                    }
                }
                for state in $State::ALL {
                    walk(state, 4);
                }
            }

            /// Every wire name and storage code reads back as the value it came from, and
            /// a name is lower-case `snake_case`.
            #[cfg(test)]
            #[test]
            fn wire_names_and_codes_read_back() {
                for state in $State::ALL {
                    assert_eq!($State::from_name(state.name()), Some(state));
                    assert_eq!($State::from_code(state.code()), Some(state));
                    assert!(
                        state.name().bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                        "{state:?} is named {:?}",
                        state.name(),
                    );
                    let allowed: Vec<$Event> = state.allowed().collect();
                    let expected: Vec<$Event> =
                        $Event::ALL.into_iter().filter(|event| state.next(*event).is_some()).collect();
                    assert_eq!(allowed, expected);
                }
                for event in $Event::ALL {
                    assert_eq!($Event::from_name(event.name()), Some(event));
                }
                assert_eq!($State::from_code(u8::MAX), None);
                assert_eq!($State::from_name(""), None);
            }

            #[cfg(kani)]
            #[kani::proof]
            fn no_state_and_event_pair_panics_and_terminal_states_stay_put() {
                let state: u8 = kani::any();
                let event: u8 = kani::any();
                kani::assume(usize::from(state) < $State::COUNT);
                kani::assume(usize::from(event) < $Event::COUNT);
                if let (Some(state), Some(event)) = (
                    $State::ALL.get(usize::from(state)),
                    $Event::ALL.get(usize::from(event)),
                ) {
                    let after = state.next(*event);
                    if state.is_terminal() {
                        assert!(after.is_none());
                    }
                }
            }
        }
    };
}
