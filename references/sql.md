# SQL and persistence

Reference code, under `example/`: `crates/adapters/src/pg.rs`,
`crates/adapters/src/pg/orders.rs`, `crates/adapters/tests/pg_orders.rs`, `migrations/`.

## Workflow

`./gate.sh` does the database work for you when Docker is running:

1. starts a throwaway Postgres and applies `migrations/`;
2. compiles with the sqlx macros checking every query against that real schema, so a
   wrong column or type is a compile error with the database's own message;
3. runs the `#[sqlx::test]` tests (each gets a fresh, migrated database);
4. refreshes `.sqlx/` — commit it. That directory is what lets a build without a
   database (`SQLX_OFFLINE=true`, set in `.cargo/config.toml`) still type-check the SQL.

`./gate.sh fast` does the same except for step 3, so the inner loop also checks SQL
against the live schema. You never need to start a database or run `cargo sqlx` yourself.
After changing a query, plain `cargo` commands fail with "no cached data" until a gate
run has refreshed `.sqlx/`: run the gate instead.

Without Docker, point `GATE_DATABASE_URL` at a **disposable** database. The gate ignores
`DATABASE_URL` from your shell on purpose. If no database is available, or the pinned
`sqlx-cli` is not installed, the step reports `SKIPPED` while the SQL is untouched. Change
a query in that state and the gate ends with `GATE BLOCKED`: nothing can check the new
SQL. That is for the owner to resolve (`./gate.sh setup`, start Docker). Report it and
stop; do not switch to unchecked queries, and never write `.sqlx/` by hand.

Schema changes are new files in `migrations/` (`NNNN_name.sql`); never edit one that has
shipped.

## Rules

- **Only the macros**: `sqlx::query!`, `query_as!`, `query_scalar!`. The function forms
  and string-built SQL are banned by lint.
- **Rows are untrusted input.** Decode into a private row struct, then `TryFrom` into the
  domain type (`OrderRow` → `Order::restore`). A corrupt row is a typed error, not a panic.
- **Mirror invariants as constraints** (`CHECK`, `NOT NULL`, `UNIQUE`) so no writer can
  store what the domain would reject — and test that they fire.
- **One unit of work, one transaction, inside one repository method.** Helpers take
  `&mut Transaction<'_, Postgres>`. Lock rows with `FOR UPDATE`, run the pure domain
  function, write, commit. An early return drops the transaction, which rolls it back.
  Every such method gets a race test (`verification.md`): sequential calls cannot tell a
  correct lock from a missing one.
- **Never hold a transaction across a network call** other than the database itself.
  Decide first, then call out, then record the result in a second transaction, or use an
  outbox row.
- **Idempotent writes**: a client-supplied key plus `ON CONFLICT … DO NOTHING`, then
  return the existing row.
- **Bounded reads only**: `fetch_all` needs a `LIMIT` that comes from a bounded type
  (`PageLimit`); otherwise stream with `fetch`.
- **Keyset pagination**: `WHERE seq > $1 ORDER BY seq LIMIT $2`, or
  `WHERE (created_at, id) > ($1, $2)`. Never `OFFSET`.
- **No N+1**: one statement per batch. Insert with
  `SELECT * FROM UNNEST($1::uuid[], $2::text[], $3::bigint[])`; fetch with `= ANY($1)`.
- **Pool**: `max_connections`, `acquire_timeout`, `idle_timeout` and a server-side
  `statement_timeout` are all set (`pg::connect`). Size the pool to what the database can
  take, not to the request concurrency; the HTTP concurrency limit sheds the rest.
- **Integers**: Postgres has no unsigned types. Convert with `i64::try_from` /
  `u64::try_from` at the boundary and keep domain values within range by construction.
