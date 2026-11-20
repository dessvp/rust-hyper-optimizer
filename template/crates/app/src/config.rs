//! Process configuration: flags or `APP_*` environment variables, validated at startup.

use core::convert::Infallible;
use core::str::FromStr;
use std::net::SocketAddr;
use std::time::Duration;

use adapters::http::{ApiKey, HttpConfig, ServerLimits, WeakApiKey};
// kit:pg-begin
use adapters::pg::PgConfig;
// kit:pg-end
use adapters::telemetry::LogFormat;
use secrecy::SecretString;

/// Everything the process needs to start. Numeric settings are range-checked by the parser,
/// so a typo in the environment fails at startup instead of becoming an unbounded limit.
#[derive(Debug, clap::Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version, about)]
pub(crate) struct Config {
    /// Address the public API binds to.
    #[arg(long, env = "APP_HTTP_ADDR", default_value = "127.0.0.1:8080")]
    pub(crate) http_addr: SocketAddr,

    /// Address for health and metrics. Keep it on loopback or an internal network.
    #[arg(long, env = "APP_OPS_ADDR", default_value = "127.0.0.1:9090")]
    pub(crate) ops_addr: SocketAddr,

    /// API key clients send in `x-api-key` (at least 16 bytes).
    #[arg(long, env = "APP_API_KEY", hide_env_values = true)]
    api_key: Secret,

    /// Open connections the API listener serves at once.
    #[arg(long, env = "APP_MAX_CONNECTIONS", default_value_t = 1024, value_parser = clap::value_parser!(u32).range(1..=1_000_000))]
    max_connections: u32,

    /// Seconds a client has to send a complete request head; also the keep-alive idle limit.
    #[arg(long, env = "APP_HEADER_TIMEOUT_SECS", default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=3_600))]
    header_timeout_secs: u64,

    /// Requests in flight before load is shed.
    #[arg(long, env = "APP_MAX_IN_FLIGHT", default_value_t = 1024, value_parser = clap::value_parser!(u32).range(1..=1_000_000))]
    max_in_flight: u32,

    /// Per-request deadline in milliseconds.
    #[arg(long, env = "APP_REQUEST_TIMEOUT_MS", default_value_t = 5_000, value_parser = clap::value_parser!(u64).range(1..=600_000))]
    request_timeout_ms: u64,

    /// Largest accepted request body in bytes.
    #[arg(long, env = "APP_MAX_BODY_BYTES", default_value_t = 65_536, value_parser = clap::value_parser!(u32).range(1..=16_777_216))]
    max_body_bytes: u32,

    /// How long in-flight work may take to finish after a shutdown signal, in milliseconds.
    #[arg(long, env = "APP_SHUTDOWN_GRACE_MS", default_value_t = 10_000, value_parser = clap::value_parser!(u64).range(0..=600_000))]
    shutdown_grace_ms: u64,

    /// Log format: `json` or `text`.
    #[arg(long, env = "APP_LOG_FORMAT", default_value = "json")]
    pub(crate) log_format: LogFormat,

    // kit:pg-begin
    /// Postgres connection string.
    #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
    database_url: Secret,

    /// Upper bound on open database connections.
    #[arg(long, env = "APP_PG_MAX_CONNECTIONS", default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..=1_000))]
    pg_max_connections: u32,

    /// Longest wait for a free database connection, in milliseconds.
    #[arg(long, env = "APP_PG_ACQUIRE_TIMEOUT_MS", default_value_t = 2_000, value_parser = clap::value_parser!(u64).range(1..=60_000))]
    pg_acquire_timeout_ms: u64,

    /// Server-side cap on any single statement, in milliseconds.
    #[arg(long, env = "APP_PG_STATEMENT_TIMEOUT_MS", default_value_t = 5_000, value_parser = clap::value_parser!(u64).range(1..=600_000))]
    pg_statement_timeout_ms: u64,
    // kit:pg-end
}

impl Config {
    /// Limits for the HTTP edge. Fails if the API key is too weak to be a secret.
    pub(crate) fn http(&self) -> Result<HttpConfig, WeakApiKey> {
        Ok(HttpConfig {
            max_in_flight: usize::try_from(self.max_in_flight).unwrap_or(usize::MAX),
            request_timeout: Duration::from_millis(self.request_timeout_ms),
            max_body_bytes: usize::try_from(self.max_body_bytes).unwrap_or(usize::MAX),
            api_key: ApiKey::new(self.api_key.0.clone())?,
        })
    }

    /// Grace period for draining in-flight work.
    pub(crate) const fn shutdown_grace(&self) -> Duration {
        Duration::from_millis(self.shutdown_grace_ms)
    }

    /// Connection-level limits of the API listener.
    pub(crate) fn server_limits(&self) -> ServerLimits {
        ServerLimits {
            max_connections: usize::try_from(self.max_connections).unwrap_or(usize::MAX),
            header_read_timeout: Duration::from_secs(self.header_timeout_secs),
            drain_timeout: self.shutdown_grace(),
            ..ServerLimits::default()
        }
    }

    // kit:pg-begin
    /// Pool sizing and timeouts.
    pub(crate) fn pg(&self) -> PgConfig {
        PgConfig {
            url: self.database_url.0.clone(),
            application_name: env!("CARGO_BIN_NAME").to_owned(),
            max_connections: self.pg_max_connections,
            acquire_timeout: Duration::from_millis(self.pg_acquire_timeout_ms),
            statement_timeout: Duration::from_millis(self.pg_statement_timeout_ms),
            idle_timeout: Duration::from_secs(300),
        }
    }
    // kit:pg-end
}

/// A secret command-line or environment value.
///
/// Parsing never fails and the value is validated later, so the argument parser can never
/// echo a secret back in an error message; `Debug` prints a redaction marker.
#[derive(Debug, Clone)]
struct Secret(SecretString);

impl FromStr for Secret {
    type Err = Infallible;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Ok(Self(SecretString::from(raw)))
    }
}
