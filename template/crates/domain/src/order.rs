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

lifecycle::lifecycle! {
    /// Lifecycle state. Payload-free and one byte wide, so it packs into dense tables.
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
    /// What the lifecycle table knows about an event: its kind, never its quantity. The
    /// aggregate decides which kind a fill is by checking the arithmetic.
    pub enum OrderStep {
        /// A fill that leaves some quantity unfilled.
        PartFill,
        /// A fill that takes the last of the quantity.
        Complete,
        /// The owner cancels the unfilled remainder.
        Cancel,
    }
    initial Open;
    transitions {
        Open + PartFill => PartiallyFilled,
        Open + Complete => Filled,
        Open + Cancel => Cancelled,
        PartiallyFilled + PartFill => PartiallyFilled,
        PartiallyFilled + Complete => Filled,
        PartiallyFilled + Cancel => Cancelled,
    }
    terminal [Filled, Cancelled];
    tests order_table_tests;
}

impl OrderState {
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

/// The order's step as one pure, total function over plain integers.
///
/// Given a consistent `(state, quantity, filled)` it returns the next `(state, filled)`, or
/// the reason the event is rejected. The quantity arithmetic lives here and is checked; which
/// moves are legal is the table's answer. [`Order::apply`] wraps it; proofs and benchmarks
/// target it directly.
pub fn transition(
    state: OrderState,
    quantity: u64,
    filled: u64,
    event: OrderEvent,
) -> Result<(OrderState, u64), TransitionError> {
    if state.is_terminal() {
        return Err(TransitionError::Terminal(state));
    }
    let (step, filled) = match event {
        OrderEvent::Cancel => (OrderStep::Cancel, filled),
        OrderEvent::Fill(lots) => {
            let fill = lots.into_inner();
            let Some(after) = filled.checked_add(fill).filter(|after| *after <= quantity) else {
                let remaining = quantity.saturating_sub(filled);
                return Err(TransitionError::Overfill { fill, remaining });
            };
            let step = if after == quantity {
                OrderStep::Complete
            } else {
                OrderStep::PartFill
            };
            (step, after)
        }
    };
    let next = state.next(step).ok_or(TransitionError::Terminal(state))?;
    Ok((next, filled))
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
            state: OrderState::INITIAL,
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

    fn any_state() -> Option<OrderState> {
        OrderState::ALL.get(usize::from(kani::any::<u8>())).copied()
    }

    fn any_event() -> Option<OrderEvent> {
        if kani::any() {
            Quantity::try_new(kani::any()).ok().map(OrderEvent::Fill)
        } else {
            Some(OrderEvent::Cancel)
        }
    }

    /// The table proves it never panics and terminal states stay put; this proves what the
    /// table cannot see, the quantity arithmetic: for every consistent order and every
    /// event, an accepted event yields a consistent order whose fill never decreases, and
    /// terminal states accept nothing.
    #[kani::proof]
    fn transition_preserves_the_invariant() {
        let quantity: u64 = kani::any();
        let filled: u64 = kani::any();
        let (Some(state), Some(event)) = (any_state(), any_event()) else {
            return;
        };
        kani::assume(quantity > 0);
        kani::assume(is_consistent(state, quantity, filled));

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

    /// The invariant spelled out row by row, independently of `is_consistent`: a property test
    /// that uses the function as its own oracle cannot catch a change to it.
    #[test]
    fn restore_accepts_exactly_these_rows() {
        use OrderState::{Cancelled, Filled, Open, PartiallyFilled};
        let rows = [
            (Open, 0, true),
            (Open, 1, false),
            (PartiallyFilled, 0, false),
            (PartiallyFilled, 1, true),
            (PartiallyFilled, 2, true),
            (PartiallyFilled, 3, false),
            (Filled, 2, false),
            (Filled, 3, true),
            (Cancelled, 0, true),
            (Cancelled, 2, true),
            (Cancelled, 3, false),
        ];
        for (state, filled, accepted) in rows {
            let restored = Order::restore(
                OrderId::new(Uuid::nil()),
                Symbol::try_new("X").unwrap(),
                Quantity::try_new(3).unwrap(),
                filled,
                state,
            );
            assert_eq!(
                restored.is_ok(),
                accepted,
                "{state:?} with {filled} of 3 filled"
            );
        }
    }

    /// The wire names are a contract with every client and every stored row.
    #[test]
    fn wire_names_are_stable() {
        let names: Vec<&str> = OrderState::ALL.iter().map(|state| state.as_str()).collect();
        assert_eq!(names, ["open", "partially_filled", "filled", "cancelled"]);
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

    /// Each allowed character class on its own, so dropping any one of them is noticed.
    #[test]
    fn symbol_accepts_every_allowed_character_class() {
        for raw in ["ABC", "123", "A_B", "A-B", "X9_Y-Z"] {
            assert_eq!(Symbol::try_new(raw).unwrap().as_ref(), raw);
        }
        for raw in ["A.B", "A/B", "Ä"] {
            assert!(Symbol::try_new(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn an_order_id_prints_as_its_uuid() {
        assert_eq!(
            OrderId::new(Uuid::nil()).to_string(),
            "00000000-0000-0000-0000-000000000000"
        );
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
