//! In-memory [`OrderRepo`]: the test double, and the store when running without a database.
//!
//! kit:example

use core::convert::Infallible;
use std::collections::HashMap;

use domain::{
    ApplyError, CreateOutcome, Cursor, Order, OrderEvent, OrderId, OrderRepo, Page, PageLimit,
};
use parking_lot::Mutex;

/// Orders in insertion order plus an id index. The lock is never held across an `.await`.
#[derive(Debug, Default)]
pub struct MemOrderRepo {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    orders: Vec<Order>,
    by_id: HashMap<OrderId, usize>,
}

impl Inner {
    fn find(&self, id: OrderId) -> Option<&Order> {
        self.by_id
            .get(&id)
            .and_then(|&position| self.orders.get(position))
    }
}

impl OrderRepo for MemOrderRepo {
    type Error = Infallible;

    async fn create(&self, order: &Order) -> Result<CreateOutcome, Self::Error> {
        let mut inner = self.inner.lock();
        if let Some(existing) = inner.find(order.id()) {
            return Ok(CreateOutcome::AlreadyExists(existing.clone()));
        }
        let position = inner.orders.len();
        inner.orders.push(order.clone());
        inner.by_id.insert(order.id(), position);
        Ok(CreateOutcome::Created)
    }

    async fn get(&self, id: OrderId) -> Result<Option<Order>, Self::Error> {
        Ok(self.inner.lock().find(id).cloned())
    }

    async fn apply(
        &self,
        id: OrderId,
        event: OrderEvent,
    ) -> Result<Order, ApplyError<Self::Error>> {
        let mut inner = self.inner.lock();
        let position = inner.by_id.get(&id).copied().ok_or(ApplyError::NotFound)?;
        let order = inner.orders.get_mut(position).ok_or(ApplyError::NotFound)?;
        order.apply(event)?;
        Ok(order.clone())
    }

    async fn list(&self, after: Option<Cursor>, limit: PageLimit) -> Result<Page, Self::Error> {
        let inner = self.inner.lock();
        // The cursor is the count of orders already seen, so it is also the next index.
        let start = after.map_or(0, |cursor| {
            usize::try_from(cursor.get()).unwrap_or(usize::MAX)
        });
        let limit = usize::try_from(limit.into_inner()).unwrap_or(usize::MAX);
        let items: Vec<Order> = inner
            .orders
            .iter()
            .skip(start)
            .take(limit)
            .cloned()
            .collect();
        let seen = start.saturating_add(items.len());
        let next = if items.len() == limit {
            i64::try_from(seen).ok().map(Cursor::new)
        } else {
            None
        };
        Ok(Page { items, next })
    }
}
