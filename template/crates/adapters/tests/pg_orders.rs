//! Postgres integration tests. Each test gets its own freshly migrated database.
//!
//! Ignored by default because they need a server: `./gate.sh` starts a throwaway Postgres
//! and runs them (or set `DATABASE_URL` and run `cargo test -- --ignored`).
//!
//! kit:example

use adapters::pg::PgOrderRepo;
use domain::{
    ApplyError, CreateOutcome, Cursor, Order, OrderEvent, OrderId, OrderRepo, OrderState,
    PageLimit, Quantity, Symbol, TransitionError,
};
use sqlx::PgPool;
use tokio::task::JoinSet;
use uuid::Uuid;

fn order(n: u128, quantity: u64) -> Order {
    Order::new(
        OrderId::new(Uuid::from_u128(n)),
        Symbol::try_new("BTC-USD").unwrap(),
        Quantity::try_new(quantity).unwrap(),
    )
}

fn fill(lots: u64) -> OrderEvent {
    OrderEvent::Fill(Quantity::try_new(lots).unwrap())
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs Postgres: run through ./gate.sh"]
async fn create_is_idempotent_and_apply_is_atomic(pool: PgPool) {
    let repo = PgOrderRepo::new(pool);
    let new = order(1, 10);

    assert_eq!(repo.create(&new).await.unwrap(), CreateOutcome::Created);
    assert_eq!(
        repo.create(&new).await.unwrap(),
        CreateOutcome::AlreadyExists(new.clone())
    );

    let partly = repo.apply(new.id(), fill(4)).await.unwrap();
    assert_eq!(
        (partly.state(), partly.filled()),
        (OrderState::PartiallyFilled, 4)
    );

    // A rejected event rolls the transaction back: the stored row is untouched.
    let rejected = repo.apply(new.id(), fill(7)).await;
    assert!(matches!(
        rejected,
        Err(ApplyError::Rejected(TransitionError::Overfill {
            fill: 7,
            remaining: 6
        }))
    ));
    assert_eq!(repo.get(new.id()).await.unwrap(), Some(partly));

    let missing = repo
        .apply(OrderId::new(Uuid::from_u128(99)), OrderEvent::Cancel)
        .await;
    assert!(matches!(missing, Err(ApplyError::NotFound)));
}

/// The row lock is real. Twelve fills of one lot race for five lots, ten times over:
/// exactly five must win each time and none may be lost. Delete `FOR UPDATE` from
/// `lock_order` and this fails, which is the point: an atomicity claim needs a test that
/// can catch its absence. One round is not enough to hit the window reliably.
#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs Postgres: run through ./gate.sh"]
async fn concurrent_fills_never_overfill_and_none_is_lost(pool: PgPool) {
    let repo = PgOrderRepo::new(pool);
    for round in 0..10_u128 {
        let new = order(1_000 + round, 5);
        repo.create(&new).await.unwrap();

        let mut racers = JoinSet::new();
        for _ in 0..12 {
            let repo = repo.clone();
            let id = new.id();
            racers.spawn(async move { repo.apply(id, fill(1)).await });
        }
        let mut accepted = 0;
        while let Some(joined) = racers.join_next().await {
            match joined.unwrap() {
                Ok(_) => accepted += 1,
                Err(ApplyError::Rejected(TransitionError::Terminal(OrderState::Filled))) => {}
                Err(other) => panic!("round {round}: unexpected failure: {other}"),
            }
        }

        let stored = repo.get(new.id()).await.unwrap().unwrap();
        assert_eq!(
            (accepted, stored.filled(), stored.state()),
            (5, 5, OrderState::Filled),
            "round {round}"
        );
    }
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs Postgres: run through ./gate.sh"]
async fn batch_insert_and_keyset_pagination(pool: PgPool) {
    // One round trip for the whole batch: UNNEST turns three arrays into rows.
    let ids: Vec<Uuid> = (1..=250_u128).map(Uuid::from_u128).collect();
    let symbols: Vec<String> = ids.iter().map(|_| "ETH-USD".to_owned()).collect();
    let quantities: Vec<i64> = (1..=250).collect();
    let inserted = sqlx::query!(
        "INSERT INTO orders (id, symbol, quantity)
         SELECT * FROM UNNEST($1::uuid[], $2::text[], $3::bigint[])",
        &ids,
        &symbols,
        &quantities
    )
    .execute(&pool)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(inserted, 250);

    let repo = PgOrderRepo::new(pool);
    let limit = PageLimit::try_new(100).unwrap();
    let mut after: Option<Cursor> = None;
    let mut seen = Vec::new();
    loop {
        let page = repo.list(after, limit).await.unwrap();
        seen.extend(page.items.iter().map(|order| order.id().get()));
        match page.next {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    assert_eq!(seen, ids);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs Postgres: run through ./gate.sh"]
async fn schema_constraints_reject_invalid_rows(pool: PgPool) {
    let overfilled = sqlx::query!(
        "INSERT INTO orders (id, symbol, quantity, filled) VALUES ($1, 'X', 1, 2)",
        Uuid::from_u128(1)
    )
    .execute(&pool)
    .await;
    assert!(
        overfilled
            .unwrap_err()
            .as_database_error()
            .is_some_and(sqlx::error::DatabaseError::is_check_violation)
    );

    let repo = PgOrderRepo::new(pool);
    repo.create(&order(2, 5)).await.unwrap();
    assert_eq!(
        repo.create(&order(2, 5)).await.unwrap(),
        CreateOutcome::AlreadyExists(order(2, 5))
    );
}
