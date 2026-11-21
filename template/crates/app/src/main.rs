//! Composition root: read config, wire adapters to the domain, supervise until shutdown.

mod config;

use std::io::Write as _;
use std::net::SocketAddr;
use std::process::ExitCode;

use adapters::http::{self, AppState, Router, ServerLimits, WeakApiKey};
// kit:nopg use adapters::mem::MemOrderRepo;
// kit:pg-begin
use adapters::pg::{self, PgOrderRepo, PgSetupError};
// kit:pg-end
use adapters::telemetry::{self, ErrorChain, MetricsHandle, TelemetryError};
use clap::Parser;
use mimalloc::MiMalloc;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::config::Config;

/// One allocator for the whole process: no global-lock contention under multi-threaded load.
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// Startup failed, or a supervised task died.
#[derive(Debug, thiserror::Error)]
enum AppError {
    #[error("invalid configuration")]
    Config(#[from] WeakApiKey),
    #[error("cannot install telemetry")]
    Telemetry(#[from] TelemetryError),
    // kit:pg-begin
    #[error("cannot prepare the database")]
    Postgres(#[from] PgSetupError),
    // kit:pg-end
    #[error("cannot bind the {what} listener to {addr}")]
    Bind {
        what: &'static str,
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("the {what} server failed")]
    Serve {
        what: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("a supervised task panicked or was aborted")]
    Task(#[from] tokio::task::JoinError),
}

fn main() -> ExitCode {
    let config = Config::parse();
    if let Err(error) = telemetry::init_tracing(config.log_format) {
        // No logger exists yet to report this through, so it goes to stderr as plain text.
        writeln!(std::io::stderr(), "fatal: {}", ErrorChain(&error)).ok();
        return ExitCode::FAILURE;
    }
    match run(&config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // One structured line with the whole cause chain, in the configured log format.
            tracing::error!(error = %ErrorChain(&error), "fatal");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn run(config: &Config) -> Result<(), AppError> {
    let http_config = config.http()?;
    let metrics = MetricsHandle::install()?;

    // kit:pg-begin
    let pool = pg::connect(&config.pg()).await?;
    pg::migrate(&pool).await?;
    let repo = PgOrderRepo::new(pool);
    // kit:pg-end
    // kit:nopg let repo = MemOrderRepo::default();

    let api = bind("API", config.http_addr).await?;
    let ops = bind("operations", config.ops_addr).await?;
    let api_router = http::router(AppState::new(repo), &http_config);
    let ops_router = http::ops_router(metrics.clone());
    tracing::info!(api = %config.http_addr, ops = %config.ops_addr, "listening");

    // Structured concurrency: every task lives in this set, observes `shutdown`, and is
    // joined before the process exits. Nothing is spawned and forgotten.
    let shutdown = CancellationToken::new();
    let mut tasks: JoinSet<Result<(), AppError>> = JoinSet::new();
    let limits = config.server_limits();
    // The operations listener is internal: a handful of scrapers and probes.
    let ops_limits = ServerLimits {
        max_connections: 64,
        ..limits
    };
    tasks.spawn(serve("API", api, api_router, limits, shutdown.clone()));
    tasks.spawn(serve(
        "operations",
        ops,
        ops_router,
        ops_limits,
        shutdown.clone(),
    ));
    tasks.spawn({
        let shutdown = shutdown.clone();
        async move {
            metrics.run_upkeep(shutdown).await;
            Ok(())
        }
    });

    // Run until a signal arrives or any task ends; a task ending early is a failure.
    let early_exit = tokio::select! {
        () = shutdown_signal() => None,
        joined = tasks.join_next() => joined,
    };
    shutdown.cancel();

    let drain = async {
        let mut drained = Ok(());
        while let Some(joined) = tasks.join_next().await {
            drained = drained.and(flatten(Some(joined)));
        }
        drained
    };
    let drained = if let Ok(drained) = tokio::time::timeout(config.shutdown_grace(), drain).await {
        drained
    } else {
        tracing::warn!("grace period elapsed; aborting remaining tasks");
        tasks.shutdown().await;
        Ok(())
    };
    tracing::info!("stopped");
    flatten(early_exit).and(drained)
}

async fn bind(what: &'static str, addr: SocketAddr) -> Result<TcpListener, AppError> {
    TcpListener::bind(addr)
        .await
        .map_err(|source| AppError::Bind { what, addr, source })
}

async fn serve(
    what: &'static str,
    listener: TcpListener,
    router: Router,
    limits: ServerLimits,
    shutdown: CancellationToken,
) -> Result<(), AppError> {
    http::serve(listener, router, limits, shutdown)
        .await
        .map_err(|source| AppError::Serve { what, source })
}

/// Collapses a join result: a panic, an abort and a task error are all failures.
fn flatten(
    joined: Option<Result<Result<(), AppError>, tokio::task::JoinError>>,
) -> Result<(), AppError> {
    match joined {
        None | Some(Ok(Ok(()))) => Ok(()),
        Some(Ok(Err(error))) => Err(error),
        Some(Err(join_error)) => Err(join_error.into()),
    }
}

/// Resolves on SIGINT or SIGTERM.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, "cannot listen for SIGTERM; falling back to SIGINT only");
                wait_for_ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    wait_for_ctrl_c().await;
}

async fn wait_for_ctrl_c() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "cannot listen for SIGINT");
    }
}
