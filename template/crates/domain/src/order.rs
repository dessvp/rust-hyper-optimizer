//! The order entity and its lifecycle state machine.
//!
//! kit:example — this file is the worked pattern. Mirror its shape, then replace it.

use core::fmt;

use nutype::nutype;
use uuid::Uuid;

/// Client-supplied order identifier; doubles as the idempotency key for creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OrderId(Uuid);

impl OrderId {
    /// Wraps a raw identifier.
    #[must_use]
    pub const fn new(raw: Uuid) -> Self {
        Self(raw)
    }

    /// Returns the raw identifier.
    #[must_use]
    pub const fn get(self) -> Uuid {
        self.0
    }
}

impl fmt::Display for OrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Instrument symbol: trimmed, upper-cased, 1..=16 characters of `A-Z`, `0-9`, `_` or `-`.
#[nutype(
    sanitize(trim, uppercase),
    validate(not_empty, len_char_max = 16, predicate = is_symbol),
    derive(Debug, Clone, PartialEq, Eq, Hash, AsRef, Display)
)]
pub struct Symbol(String);

fn is_symbol(raw: &str) -> bool {
    raw.bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Order size in lots: strictly positive and small enough to round-trip through signed
/// 64-bit storage and wire formats.
#[nutype(
    validate(greater = 0, less_or_equal = 9_223_372_036_854_775_807),
    derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display)
)]
pub struct Quantity(u64);

/// Lifecycle state. Payload-free and one byte wide, so it packs into dense tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum OrderState {
    /// Accepted, nothing filled yet.
    Open,
    /// Some, but not all, of the quantity is filled.
    PartiallyFilled,
    /// The whole quantity is filled. Terminal.
    Filled,
    /// Cancelled before completion. Terminal.
    Cancelled,
}

impl OrderState {
    /// Every state, for exhaustive iteration in tests and tables.
    pub const ALL: [Self; 4] = [
        Self::Open,
        Self::PartiallyFilled,
        Self::Filled,
        Self::Cancelled,
    ];

    /// Stable lower-case name used on the wire and in logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::PartiallyFilled => "partially_filled",
            Self::Filled => "filled",
            Self::Cancelled => "cancelled",
        }
    }

    /// `true` once no further event can change the order.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        match self {
            Self::Open | Self::PartiallyFilled => false,
            Self::Filled | Self::Cancelled => true,
        }
    }
}

/// Something that happened to an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderEvent {
    /// The venue filled this many lots.
    Fill(Quantity),
    /// The owner asked to cancel the unfilled remainder.
    Cancel,
}

/// Why an event was rejected. The order is left unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    /// The order already reached a terminal state.
    #[error("order is already {}", .0.as_str())]
    Terminal(OrderState),
    /// The fill is larger than the unfilled remainder.
    #[error("fill of {fill} exceeds the remaining {remaining}")]
    Overfill {
        /// Lots the event tried to fill.
        fill: u64,
        /// Lots still unfilled.
        remaining: u64,
    },
}

/// Stored data that does not describe a valid order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("inconsistent order: {} with {filled} of {quantity} filled", .state.as_str())]
pub struct InvariantViolation {
    state: OrderState,
    filled: u64,
    quantity: u64,
}

/// The cross-field invariant: `state` and `filled` must tell the same story.
const fn is_consistent(state: OrderState, quantity: u64, filled: u64) -> bool {
    match state {
        OrderState::Open => filled == 0,
        OrderState::PartiallyFilled => filled > 0 && filled < quantity,
        OrderState::Filled => filled == quantity,
        OrderState::Cancelled => filled < quantity,
    }
}

/// The whole state machine as one pure, total function over plain integers.
///
/// Given a consistent `(state, quantity, filled)` it returns the next `(state, filled)`, or
/// the reason the event is rejected. [`Order::apply`] is a thin wrapper around it; proofs
/// and benchmarks target this function directly.
///
/// Both positions of the `match` are spelled out — no `_` — so adding a state or an event
/// is a compile error until every combination has been decided.
pub fn transition(
    state: OrderState,
    quantity: u64,
    filled: u64,
    event: OrderEvent,
) -> Result<(OrderState, u64), TransitionError> {
    match (state, event) {
        (OrderState::Filled | OrderState::Cancelled, OrderEvent::Fill(_) | OrderEvent::Cancel) => {
            Err(TransitionError::Terminal(state))
        }
        (OrderState::Open | OrderState::PartiallyFilled, OrderEvent::Cancel) => {
            Ok((OrderState::Cancelled, filled))
        }
        (OrderState::Open | OrderState::PartiallyFilled, OrderEvent::Fill(fill)) => {
            let fill = fill.into_inner();
            let remaining = quantity.saturating_sub(filled);
            if fill > remaining {
                return Err(TransitionError::Overfill { fill, remaining });
            }
            // Cannot saturate: `fill <= remaining` was just checked.
            let filled = filled.saturating_add(fill);
            let next = if filled == quantity {
                OrderState::Filled
            } else {
                OrderState::PartiallyFilled
            };
            Ok((next, filled))
        }
    }
}

/// An order and its fill progress.
///
/// Fields are private: every value of this type satisfies the invariants in the crate docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    id: OrderId,
    symbol: Symbol,
    quantity: Quantity,
    filled: u64,
    state: OrderState,
}

impl Order {
    /// A new, open order with nothing filled.
    #[must_use]
    pub const fn new(id: OrderId, symbol: Symbol, quantity: Quantity) -> Self {
        Self {
            id,
            symbol,
            quantity,
            filled: 0,
            state: OrderState::Open,
        }
    }

    /// Rebuilds an order from untrusted storage, re-checking the cross-field invariant.
    pub fn restore(
        id: OrderId,
        symbol: Symbol,
        quantity: Quantity,
        filled: u64,
        state: OrderState,
    ) -> Result<Self, InvariantViolation> {
        let total = quantity.into_inner();
        if is_consistent(state, total, filled) {
            Ok(Self {
                id,
                symbol,
                quantity,
                filled,
                state,
            })
        } else {
            Err(InvariantViolation {
                state,
                filled,
                quantity: total,
            })
        }
    }

    /// Applies one event. On error the order is unchanged.
    pub fn apply(&mut self, event: OrderEvent) -> Result<(), TransitionError> {
        let (state, filled) =
            transition(self.state, self.quantity.into_inner(), self.filled, event)?;
        self.state = state;
        self.filled = filled;
        Ok(())
    }

    /// The order identifier.
    #[must_use]
    pub const fn id(&self) -> OrderId {
        self.id
    }

    /// The instrument symbol.
    #[must_use]
    pub const fn symbol(&self) -> &Symbol {
        &self.symbol
    }

    /// The total order size.
    #[must_use]
    pub const fn quantity(&self) -> Quantity {
        self.quantity
    }

    /// Lots filled so far.
    #[must_use]
    pub const fn filled(&self) -> u64 {
        self.filled
    }

    /// The current lifecycle state.
    #[must_use]
    pub const fn state(&self) -> OrderState {
        self.state
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    fn any_state() -> OrderState {
        match kani::any::<u8>() % 4 {
            0 => OrderState::Open,
            1 => OrderState::PartiallyFilled,
            2 => OrderState::Filled,
            _ => OrderState::Cancelled,
        }
    }

    fn any_event() -> Option<OrderEvent> {
        if kani::any() {
            Quantity::try_new(kani::any()).ok().map(OrderEvent::Fill)
        } else {
            Some(OrderEvent::Cancel)
        }
    }

    /// For every consistent order and every event: the machine never panics, an accepted
    /// event yields a consistent order whose fill never decreases, and terminal states
    /// accept nothing.
    #[kani::proof]
    fn transition_preserves_the_invariant() {
        let quantity: u64 = kani::any();
        let filled: u64 = kani::any();
        let state = any_state();
        kani::assume(quantity > 0);
        kani::assume(is_consistent(state, quantity, filled));
        let Some(event) = any_event() else { return };

        match transition(state, quantity, filled, event) {
            Ok((next, next_filled)) => {
                assert!(!state.is_terminal());
                assert!(next_filled >= filled);
                assert!(is_consistent(next, quantity, next_filled));
            }
            Err(TransitionError::Terminal(reported)) => {
                assert!(state.is_terminal());
                assert!(reported == state);
            }
            Err(TransitionError::Overfill { fill, remaining }) => {
                assert!(!state.is_terminal());
                assert!(fill > remaining);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn order(quantity: u64) -> Order {
        Order::new(
            OrderId::new(Uuid::nil()),
            Symbol::try_new("btc-usd").unwrap(),
            Quantity::try_new(quantity).unwrap(),
        )
    }

    fn fill(lots: u64) -> OrderEvent {
        OrderEvent::Fill(Quantity::try_new(lots).unwrap())
    }

    fn any_event() -> impl Strategy<Value = OrderEvent> {
        prop_oneof![4 => (1_u64..=64).prop_map(fill), 1 => Just(OrderEvent::Cancel)]
    }

    proptest! {
        /// Any event sequence keeps the invariant, and a rejected event changes nothing.
        #[test]
        fn invariant_survives_any_event_sequence(
            quantity in 1_u64..=256,
            events in proptest::collection::vec(any_event(), 0..64),
        ) {
            let mut order = order(quantity);
            for event in events {
                let before = order.clone();
                if order.apply(event).is_ok() {
                    prop_assert!(order.filled() >= before.filled());
                } else {
                    prop_assert_eq!(&order, &before);
                }
                prop_assert!(is_consistent(order.state(), quantity, order.filled()));
            }
        }

        /// `restore` accepts exactly the rows the state machine can produce.
        #[test]
        fn restore_agrees_with_the_invariant(quantity in 1_u64..=8, filled in 0_u64..=9, index in 0_usize..4) {
            let state = OrderState::ALL[index];
            let restored = Order::restore(
                OrderId::new(Uuid::nil()),
                Symbol::try_new("X").unwrap(),
                Quantity::try_new(quantity).unwrap(),
                filled,
                state,
            );
            prop_assert_eq!(restored.is_ok(), is_consistent(state, quantity, filled));
        }

        /// Symbols never panic on arbitrary input and are normalised when accepted.
        #[test]
        fn symbol_parsing_is_total(raw in ".{0,40}") {
            if let Ok(symbol) = Symbol::try_new(raw) {
                let text: &str = symbol.as_ref();
                prop_assert!(!text.is_empty() && text.len() <= 16);
                prop_assert!(is_symbol(text));
            }
        }
    }

    #[test]
    fn fills_accumulate_until_filled() {
        let mut order = order(10);
        order.apply(fill(4)).unwrap();
        assert_eq!(
            (order.state(), order.filled()),
            (OrderState::PartiallyFilled, 4)
        );
        order.apply(fill(6)).unwrap();
        assert_eq!((order.state(), order.filled()), (OrderState::Filled, 10));
        assert_eq!(
            order.apply(OrderEvent::Cancel),
            Err(TransitionError::Terminal(OrderState::Filled))
        );
    }

    #[test]
    fn overfill_is_rejected_and_reports_the_remainder() {
        let mut order = order(10);
        order.apply(fill(7)).unwrap();
        assert_eq!(
            order.apply(fill(4)),
            Err(TransitionError::Overfill {
                fill: 4,
                remaining: 3
            })
        );
        assert_eq!(order.filled(), 7);
    }

    #[test]
    fn symbol_is_trimmed_and_upper_cased() {
        assert_eq!(Symbol::try_new("  eth-usd ").unwrap().as_ref(), "ETH-USD");
        assert!(Symbol::try_new("").is_err());
        assert!(Symbol::try_new("has space").is_err());
        assert!(Symbol::try_new("SEVENTEEN-CHARS-X").is_err());
    }

    #[test]
    fn quantity_is_bounded() {
        assert!(Quantity::try_new(0).is_err());
        assert!(Quantity::try_new(u64::MAX).is_err());
        assert!(Quantity::try_new(i64::MAX.unsigned_abs()).is_ok());
    }
}
