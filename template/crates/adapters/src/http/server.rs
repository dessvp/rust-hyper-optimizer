//! The server loop: `hyper` driven directly, because a listener exposed to hostile clients
//! needs bounds that `axum::serve` does not offer.
//!
//! - a cap on open connections: at the cap the server stops accepting, and the kernel
//!   backlog absorbs the burst;
//! - a deadline for sending a complete request head, counted from the moment the server
//!   starts waiting for one, so a slow client, a silent one, and an idle keep-alive
//!   connection are all closed by the same clock;
//! - caps on the number and size of request headers;
//! - a bounded drain on shutdown.
//!
//! The listener speaks HTTP/1.1 with keep-alive. That is deliberate: hyper's protocol
//! auto-detection waits for the first bytes with no deadline, so a connection that never
//! sends anything would hold its slot forever. Terminate TLS and HTTP/2 at the proxy in
//! front, and serve gRPC with tonic's own server.
//!
//! Every connection is a task in one `JoinSet`: shutdown waits for exactly the work in
//! flight, then aborts what is left. Nothing is spawned and forgotten.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// The smallest request-head buffer `hyper` accepts.
const MIN_HEAD_BYTES: usize = 8_192;

/// Pause after `accept` fails (usually: out of file descriptors), so the loop cannot spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Connection-level limits of one listener. Every field is a hard bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerLimits {
    /// Connections served at once.
    pub max_connections: usize,
    /// Time a client has to send a complete request head. It also bounds how long a
    /// connection may stay silent, and how long a keep-alive connection may idle.
    pub header_read_timeout: Duration,
    /// Most headers accepted in one request.
    pub max_headers: usize,
    /// Largest accepted request head, in bytes (never below 8 KiB).
    pub max_head_bytes: usize,
    /// Time requests in flight get to finish once shutdown starts.
    pub drain_timeout: Duration,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self {
            max_connections: 1_024,
            header_read_timeout: Duration::from_secs(30),
            max_headers: 64,
            max_head_bytes: 16_384,
            drain_timeout: Duration::from_secs(25),
        }
    }
}

/// Serves `router` on `listener` until `shutdown` is cancelled, then drains.
///
/// On shutdown the listener closes, idle connections close, requests in flight get the
/// drain timeout to complete, and whatever is left is aborted. A failing connection is
/// logged and never stops the server.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    limits: ServerLimits,
    shutdown: CancellationToken,
) -> io::Result<()> {
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(limits.header_read_timeout)
        .max_headers(limits.max_headers)
        .max_buf_size(limits.max_head_bytes.max(MIN_HEAD_BYTES));

    let graceful = GracefulShutdown::new();
    let slots = Arc::new(Semaphore::new(
        limits.max_connections.clamp(1, Semaphore::MAX_PERMITS),
    ));
    let mut connections = JoinSet::new();

    loop {
        // Forget connections that have ended, so the set holds only live ones.
        reap(&mut connections);

        let accepted = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            accepted = accept(&listener, &slots) => accepted,
        };
        let (stream, peer, slot) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "accepting a connection failed");
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        if let Err(error) = stream.set_nodelay(true) {
            tracing::debug!(%peer, %error, "could not set TCP_NODELAY");
        }

        let service = TowerToHyperService::new(router.clone());
        let connection = graceful.watch(http.serve_connection(TokioIo::new(stream), service));
        connections.spawn(async move {
            // Held until the connection ends: this is what enforces the connection cap.
            let _slot = slot;
            if let Err(error) = connection.await {
                tracing::debug!(%peer, %error, "connection ended with an error");
            }
        });
    }

    // Stop accepting, then let requests in flight finish within the drain timeout.
    drop(listener);
    reap(&mut connections);
    tracing::info!(
        open_connections = connections.len(),
        "listener closed, draining"
    );
    if tokio::time::timeout(limits.drain_timeout, graceful.shutdown())
        .await
        .is_err()
    {
        tracing::warn!(
            open_connections = connections.len(),
            "drain timeout elapsed, aborting connections"
        );
    }
    connections.shutdown().await;
    Ok(())
}

/// Removes finished connection tasks from the set.
fn reap(connections: &mut JoinSet<()>) {
    while let Some(ended) = connections.try_join_next() {
        if let Err(error) = ended {
            tracing::error!(%error, "a connection task ended abnormally");
        }
    }
}

/// Waits for a free connection slot, then for a connection to fill it.
///
/// Taking the slot first means that at the cap the server simply stops accepting.
async fn accept(
    listener: &TcpListener,
    slots: &Arc<Semaphore>,
) -> io::Result<(TcpStream, SocketAddr, OwnedSemaphorePermit)> {
    let slot = Arc::clone(slots)
        .acquire_owned()
        .await
        .map_err(io::Error::other)?;
    let (stream, peer) = listener.accept().await?;
    Ok((stream, peer, slot))
}
