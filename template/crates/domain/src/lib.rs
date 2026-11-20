//! Pure domain core: entities, validated newtypes, state machines and ports.
//!
//! # Design lock
//!
//! | Invariant | Enforced by |
//! |---|---|
//! | `quantity` is in `1..=i64::MAX` | [`Quantity`] |
//! | `symbol` is 1..=16 chars of `A-Z`, `0-9`, `_`, `-` | [`Symbol`] |
//! | `filled <= quantity` and `state` agrees with `filled` | [`Order::restore`], [`transition`] |
//! | terminal states accept no event | exhaustive `match` in [`transition`] |
//! | no caller can ask for an unbounded page | [`PageLimit`] |
//!
//! Nothing here performs I/O, reads a clock, draws randomness or needs an async runtime,
//! so every function is deterministic and can be property-tested, fuzzed and model-checked.

mod order;
mod ports;

pub use order::{
    InvariantViolation, Order, OrderEvent, OrderId, OrderState, Quantity, QuantityError, Symbol,
    SymbolError, TransitionError, transition,
};
pub use ports::{ApplyError, CreateOutcome, Cursor, OrderRepo, Page, PageLimit, PageLimitError};
