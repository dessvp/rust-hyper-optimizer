//! Process-wide telemetry: structured logs and Prometheus metrics.

use core::error::Error;
use core::fmt;
use std::str::FromStr;
use std::time::Duration;

use metrics_exporter_prometheus::{BuildError, Matcher, PrometheusBuilder, PrometheusHandle};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::{SubscriberInitExt, TryInitError};

/// Counter: requests by method, route template and status class.
pub(crate) const HTTP_REQUESTS: &str = "http_requests_total";
/// Histogram: request latency in seconds by method and route template.
pub(crate) const HTTP_LATENCY: &str = "http_request_duration_seconds";

/// Latency buckets in seconds, 500µs to 5s.
const LATENCY_BUCKETS: [f64; 12] = [
    0.000_5, 0.001, 0.002_5, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 5.0,
];

/// How often idle histogram storage is compacted.
const UPKEEP_EVERY: Duration = Duration::from_secs(5);

/// Log output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// One JSON object per line: for production log pipelines.
    Json,
    /// Human-readable lines: for local runs.
    Text,
}

/// The log format name was not recognised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("log format must be `json` or `text`")]
pub struct UnknownLogFormat;

impl FromStr for LogFormat {
    type Err = UnknownLogFormat;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "json" => Ok(Self::Json),
            "text" => Ok(Self::Text),
            _ => Err(UnknownLogFormat),
        }
    }
}

/// Telemetry could not be installed.
#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    /// A global tracing subscriber is already set.
    #[error("cannot install the tracing subscriber")]
    Tracing(#[from] TryInitError),
    /// The metrics recorder could not be built or installed.
    #[error("cannot install the metrics recorder")]
    Metrics(#[from] BuildError),
}

/// Installs the global tracing subscriber. Verbosity comes from `RUST_LOG`, default `info`.
pub fn init_tracing(format: LogFormat) -> Result<(), TelemetryError> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter);
    match format {
        LogFormat::Json => registry
            .with(tracing_subscriber::fmt::layer().json())
            .try_init()?,
        LogFormat::Text => registry.with(tracing_subscriber::fmt::layer()).try_init()?,
    }
    Ok(())
}

/// Formats an error together with every cause in its `source()` chain.
///
/// A log line records only the `Display` of the value it is given, so without this a
/// storage failure is logged as "database error" and the actual cause is lost.
// kit:borrow a view over an error that exists only for the duration of one log call
#[derive(Debug)]
pub struct ErrorChain<'a>(pub &'a (dyn Error + 'static));

impl fmt::Display for ErrorChain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;
        let mut cause = self.0.source();
        while let Some(error) = cause {
            write!(f, ": {error}")?;
            cause = error.source();
        }
        Ok(())
    }
}

/// Handle to the Prometheus registry. Cheap to clone.
#[derive(Debug, Clone)]
pub struct MetricsHandle(PrometheusHandle);

impl MetricsHandle {
    /// Installs the process-wide recorder. Call once, at startup.
    pub fn install() -> Result<Self, TelemetryError> {
        Ok(Self(builder()?.install_recorder()?))
    }

    /// A registry that is not installed globally: for tests.
    pub fn detached() -> Result<Self, TelemetryError> {
        Ok(Self(builder()?.build_recorder().handle()))
    }

    /// Renders the Prometheus text exposition.
    #[must_use]
    pub fn render(&self) -> String {
        self.0.render()
    }

    /// Compacts histogram storage until `shutdown` fires. Run it as a supervised task.
    pub async fn run_upkeep(self, shutdown: CancellationToken) {
        let mut tick = tokio::time::interval(UPKEEP_EVERY);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = tick.tick() => self.0.run_upkeep(),
            }
        }
    }
}

fn builder() -> Result<PrometheusBuilder, BuildError> {
    PrometheusBuilder::new()
        .set_buckets_for_metric(Matcher::Full(HTTP_LATENCY.to_owned()), &LATENCY_BUCKETS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("disk is full")]
    struct Root;

    #[derive(Debug, thiserror::Error)]
    #[error("cannot write the batch")]
    struct Middle(#[source] Root);

    #[derive(Debug, thiserror::Error)]
    #[error("request failed")]
    struct Top(#[source] Middle);

    #[test]
    fn error_chain_names_every_cause() {
        let error = Top(Middle(Root));
        assert_eq!(
            ErrorChain(&error).to_string(),
            "request failed: cannot write the batch: disk is full"
        );
        assert_eq!(ErrorChain(&Root).to_string(), "disk is full");
    }

    #[test]
    fn log_format_parses_its_two_names_only() {
        assert_eq!("json".parse(), Ok(LogFormat::Json));
        assert_eq!("text".parse(), Ok(LogFormat::Text));
        assert_eq!("yaml".parse::<LogFormat>(), Err(UnknownLogFormat));
    }
}
