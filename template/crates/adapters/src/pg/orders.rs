//! [`OrderRepo`] on Postgres.
//!
//! kit:example

use core::num::TryFromIntError;

use domain::{
    ApplyError, CreateOutcome, Cursor, InvariantViolation, Order, OrderEvent, OrderId, OrderRepo,
    OrderState, Page, PageLimit, Quantity, QuantityError, Symbol, SymbolError,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Orders in Postgres. Cloning shares the pool.
#[derive(Debug, Clone)]
pub struct PgOrderRepo {
    pool: PgPool,
}

impl PgOrderRepo {
    /// Wraps an open pool.
    #[must_use]
    pub const fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

/// A stored row that does not decode into a valid order. Storage is untrusted input too.
#[derive(Debug, thiserror::Error)]
pub enum RowError {
    /// The symbol column violates the symbol rules.
    #[error(transparent)]
    Symbol(#[from] SymbolError),
    /// The quantity column is out of range.
    #[error(transparent)]
    Quantity(#[from] QuantityError),
    /// A numeric column does not fit the domain type.
    #[error(transparent)]
    Range(#[from] TryFromIntError),
    /// The state column holds an unknown code.
    #[error("unknown order state code {0}")]
    State(i16),
    /// The columns contradict each other.
    #[error(transparent)]
    Invariant(#[from] InvariantViolation),
}

/// Why a repository call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgRepoError {
    /// The database rejected or could not run the statement.
    #[error("database error")]
    Db(#[from] sqlx::Error),
    /// A row could not be decoded.
    #[error("corrupt order row")]
    Row(#[from] RowError),
}

struct OrderRow {
    seq: i64,
    id: Uuid,
    symbol: String,
    quantity: i64,
    filled: i64,
    state: i16,
}

impl TryFrom<OrderRow> for Order {
    type Error = RowError;

    fn try_from(row: OrderRow) -> Result<Self, Self::Error> {
        Ok(Self::restore(
            OrderId::new(row.id),
            Symbol::try_new(row.symbol)?,
            Quantity::try_new(u64::try_from(row.quantity)?)?,
            u64::try_from(row.filled)?,
            state_from_code(row.state)?,
        )?)
    }
}

const fn state_code(state: OrderState) -> i16 {
    match state {
        OrderState::Open => 0,
        OrderState::PartiallyFilled => 1,
        OrderState::Filled => 2,
        OrderState::Cancelled => 3,
    }
}

const fn state_from_code(code: i16) -> Result<OrderState, RowError> {
    match code {
        0 => Ok(OrderState::Open),
        1 => Ok(OrderState::PartiallyFilled),
        2 => Ok(OrderState::Filled),
        3 => Ok(OrderState::Cancelled),
        unknown => Err(RowError::State(unknown)),
    }
}

/// Locks one order for the rest of the transaction.
async fn lock_order(
    tx: &mut Transaction<'_, Postgres>,
    id: OrderId,
) -> Result<Option<Order>, PgRepoError> {
    let row = sqlx::query_as!(
        OrderRow,
        "SELECT seq, id, symbol, quantity, filled, state FROM orders WHERE id = $1 FOR UPDATE",
        id.get()
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(Order::try_from).transpose()?)
}

/// Writes the fill progress of an order locked by [`lock_order`].
async fn store_progress(
    tx: &mut Transaction<'_, Postgres>,
    order: &Order,
) -> Result<(), PgRepoError> {
    let filled = i64::try_from(order.filled()).map_err(RowError::from)?;
    sqlx::query!(
        "UPDATE orders SET filled = $2, state = $3, updated_at = now() WHERE id = $1",
        order.id().get(),
        filled,
        state_code(order.state())
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl OrderRepo for PgOrderRepo {
    type Error = PgRepoError;

    async fn create(&self, order: &Order) -> Result<CreateOutcome, Self::Error> {
        let quantity = i64::try_from(order.quantity().into_inner()).map_err(RowError::from)?;
        let inserted = sqlx::query!(
            "INSERT INTO orders (id, symbol, quantity) VALUES ($1, $2, $3) ON CONFLICT (id) DO NOTHING",
            order.id().get(),
            order.symbol().as_ref(),
            quantity
        )
        .execute(&self.pool)
        .await?
        .rows_affected();
        if inserted == 1 {
            return Ok(CreateOutcome::Created);
        }
        let existing = self
            .get(order.id())
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        Ok(CreateOutcome::AlreadyExists(existing))
    }

    async fn get(&self, id: OrderId) -> Result<Option<Order>, Self::Error> {
        let row = sqlx::query_as!(
            OrderRow,
            "SELECT seq, id, symbol, quantity, filled, state FROM orders WHERE id = $1",
            id.get()
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Order::try_from).transpose()?)
    }

    /// One short transaction: lock, run the pure state machine, write, commit. No network
    /// call other than the database happens while the row lock is held, and an early return
    /// drops the transaction, which rolls it back.
    async fn apply(
        &self,
        id: OrderId,
        event: OrderEvent,
    ) -> Result<Order, ApplyError<Self::Error>> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ApplyError::Storage(e.into()))?;
        let mut order = lock_order(&mut tx, id)
            .await
            .map_err(ApplyError::Storage)?
            .ok_or(ApplyError::NotFound)?;
        order.apply(event)?;
        store_progress(&mut tx, &order)
            .await
            .map_err(ApplyError::Storage)?;
        tx.commit()
            .await
            .map_err(|e| ApplyError::Storage(e.into()))?;
        Ok(order)
    }

    /// Keyset pagination: `seq > $1 ORDER BY seq LIMIT $2`. Cost does not grow with page
    /// depth, and `fetch_all` is safe here only because `LIMIT` is bounded by [`PageLimit`].
    async fn list(&self, after: Option<Cursor>, limit: PageLimit) -> Result<Page, Self::Error> {
        let limit = limit.into_inner();
        let rows = sqlx::query_as!(
            OrderRow,
            "SELECT seq, id, symbol, quantity, filled, state FROM orders WHERE seq > $1 ORDER BY seq LIMIT $2",
            after.map_or(0, Cursor::get),
            i64::from(limit)
        )
        .fetch_all(&self.pool)
        .await?;
        let full = u32::try_from(rows.len()).is_ok_and(|count| count == limit);
        let next = rows.last().filter(|_| full).map(|row| Cursor::new(row.seq));
        let items = rows
            .into_iter()
            .map(Order::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page { items, next })
    }
}
