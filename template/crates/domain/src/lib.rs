//! Pure domain core: entities, validated newtypes, state machines and ports.
//!
//! Machine: `lifecycle!` table (`OrderState`) because 1: an order is stored and shared across
//! requests; 2: its events carry no data (the fill quantity is checked by the aggregate, which
//! picks the data-free event and asks the table).
//!
//! # Design lock
//!
//! | Invariant | Enforced by |
//! |---|---|
//! | `quantity` is in `1..=i64::MAX` | [`Quantity`] |
//! | `symbol` is 1..=16 chars of `A-Z`, `0-9`, `_`, `-` | [`Symbol`] |
//! | `filled <= quantity` and `state` agrees with `filled` | [`Order::restore`], [`transition`] |
//! | terminal states accept no event, nothing is unreachable | the `lifecycle!` table of [`OrderState`] |
//! | no caller can ask for an unbounded page | [`PageLimit`] |
//!
//! Nothing here performs I/O, reads a clock, draws randomness or needs an async runtime,
//! so every function is deterministic and can be property-tested, fuzzed and model-checked.

mod order;
mod ports;

pub use order::{
    InvariantViolation, Order, OrderEvent, OrderId, OrderState, OrderStep, Quantity, QuantityError,
    Symbol, SymbolError, TransitionError, transition,
};
pub use ports::{ApplyError, CreateOutcome, Cursor, OrderRepo, Page, PageLimit, PageLimitError};
