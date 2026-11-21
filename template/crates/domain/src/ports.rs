//! Ports: what the domain needs from the outside world. Adapters implement them.
//!
//! kit:example

use core::error::Error;
use core::future::Future;

use nutype::nutype;

use crate::order::{Order, OrderEvent, OrderId, TransitionError};

/// Opaque position in the order listing (keyset pagination, never `OFFSET`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor(i64);

impl Cursor {
    /// Wraps a raw position.
    #[must_use]
    pub const fn new(raw: i64) -> Self {
        Self(raw)
    }

    /// Returns the raw position.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

/// Page size in `1..=100`: no caller can request an unbounded read.
#[nutype(
    validate(greater_or_equal = 1, less_or_equal = 100),
    derive(Debug, Clone, Copy, PartialEq, Eq)
)]
pub struct PageLimit(u32);

/// One page of orders, plus where the next page starts if this one was full.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Orders in listing order.
    pub items: Vec<Order>,
    /// Cursor to pass as `after` for the next page; `None` on the last page.
    pub next: Option<Cursor>,
}

/// Result of an idempotent create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateOutcome {
    /// The order was stored.
    Created,
    /// An order with this id already existed; it is returned untouched.
    AlreadyExists(Order),
}

/// Why applying an event failed.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError<E> {
    /// No order has this id.
    #[error("order not found")]
    NotFound,
    /// The state machine rejected the event.
    #[error(transparent)]
    Rejected(#[from] TransitionError),
    /// The adapter failed.
    #[error("storage failure")]
    Storage(#[source] E),
}

/// Order persistence. Every method is one atomic unit of work.
///
/// Methods return `Send` futures so callers can run on a multi-threaded runtime;
/// implementations simply write `async fn`.
pub trait OrderRepo: Send + Sync + 'static {
    /// Adapter-specific failure (lost connection, corrupt row, ...). Typed, never boxed.
    type Error: Error + Send + Sync + 'static;

    /// Stores `order` unless its id already exists.
    fn create(
        &self,
        order: &Order,
    ) -> impl Future<Output = Result<CreateOutcome, Self::Error>> + Send;

    /// Fetches one order.
    fn get(&self, id: OrderId) -> impl Future<Output = Result<Option<Order>, Self::Error>> + Send;

    /// Loads the order, runs `event` through the state machine and stores the result,
    /// atomically with respect to concurrent callers.
    fn apply(
        &self,
        id: OrderId,
        event: OrderEvent,
    ) -> impl Future<Output = Result<Order, ApplyError<Self::Error>>> + Send;

    /// Lists orders after `after`, oldest first, at most `limit` of them.
    fn list(
        &self,
        after: Option<Cursor>,
        limit: PageLimit,
    ) -> impl Future<Output = Result<Page, Self::Error>> + Send;
}

#[cfg(test)]
mod tests {
    use super::{Cursor, PageLimit};

    #[test]
    fn a_cursor_gives_back_the_position_it_was_made_from() {
        for raw in [i64::MIN, -1, 0, 1, 42, i64::MAX] {
            assert_eq!(Cursor::new(raw).get(), raw);
        }
        assert!(Cursor::new(1) < Cursor::new(2));
    }

    #[test]
    fn a_page_is_never_empty_or_unbounded() {
        assert!(PageLimit::try_new(0).is_err());
        assert!(PageLimit::try_new(1).is_ok());
        assert!(PageLimit::try_new(100).is_ok());
        assert!(PageLimit::try_new(101).is_err());
    }
}
