//! Postgres adapter: a bounded pool, compile-time checked SQL, explicit transactions.

mod orders;

use std::str::FromStr;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

pub use self::orders::{PgOrderRepo, PgRepoError, RowError};

/// Pool sizing and timeouts. Every wait is bounded.
#[derive(Debug, Clone)]
pub struct PgConfig {
    /// Connection string; never logged.
    pub url: SecretString,
    /// Name this service reports to Postgres (`pg_stat_activity.application_name`).
    pub application_name: String,
    /// Upper bound on open connections.
    pub max_connections: u32,
    /// Longest a caller waits for a free connection before failing fast.
    pub acquire_timeout: Duration,
    /// Server-side cap on any single statement.
    pub statement_timeout: Duration,
    /// Idle connections are closed after this long.
    pub idle_timeout: Duration,
}

/// Connecting or migrating failed.
#[derive(Debug, thiserror::Error)]
pub enum PgSetupError {
    /// The pool could not be created.
    #[error("cannot connect to postgres")]
    Connect(#[from] sqlx::Error),
    /// A migration failed to apply.
    #[error("cannot apply migrations")]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

/// Opens the connection pool.
pub async fn connect(config: &PgConfig) -> Result<PgPool, PgSetupError> {
    let statement_timeout = config.statement_timeout.as_millis().to_string();
    let options = PgConnectOptions::from_str(config.url.expose_secret())?
        .application_name(&config.application_name)
        .options([("statement_timeout", statement_timeout.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(config.max_connections)
        .acquire_timeout(config.acquire_timeout)
        .idle_timeout(config.idle_timeout)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Applies the migrations embedded at compile time.
pub async fn migrate(pool: &PgPool) -> Result<(), PgSetupError> {
    sqlx::migrate!("../../migrations").run(pool).await?;
    Ok(())
}
