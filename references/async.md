# Concurrency

The runtime is shared: one blocked worker thread stalls every task scheduled on it. The
rules below keep latency flat under load. Clippy enforces the mechanical half (no bare
`tokio::spawn`, no unbounded channels, no `std` locks, no lock guard across `.await`); the
rest is judgment.

## Rules

- **Everything is bounded.** Channels (`mpsc::channel(CAP)`), in-flight work (`Semaphore`),
  buffers, batch sizes. When a bound is hit, either wait (backpressure) or reject
  (`try_send`, load shedding) — decide which, per queue, and write it down.
- **Every task is owned.** Spawn into a `JoinSet` or `TaskTracker`, pass a
  `CancellationToken`, and join before exit. `example/crates/app/src/main.rs` is the pattern:
  first task to end triggers shutdown, then a bounded drain.
- **Nothing blocks the runtime.** CPU work over ~100µs goes to rayon (below); blocking
  I/O and FFI go to `spawn_blocking`. Hashing passwords, compressing, parsing megabytes
  and sorting large vectors are all CPU work.
- **No lock across `.await`.** Take the `parking_lot` lock, copy out what you need, drop
  it, then await. If state must be held across an await, redesign around message passing
  first; `tokio::sync::Mutex` is the last resort.
- **Every await on the outside world has a deadline**: `tokio::time::timeout(limit, call)`
  around it, or timeouts configured on the client.
- **`select!` arms must be cancel-safe.** The losing arms are dropped mid-flight.
  `recv`, `recv_many`, `cancelled`, `tick` and `sleep` are safe; `read_exact`, `write_all`
  and anything holding partial state are not — move those into their own task and select
  on its channel.

## A bounded worker with batching

One allocation for the whole lifetime of the worker; batches amortise wake-ups.

```rust
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Queue capacity. Senders wait once this many events are pending (backpressure);
/// use `try_send` instead of `send` where shedding is the right answer.
pub const QUEUE: usize = 1024;

/// Largest batch handed to the sink at once.
const BATCH: usize = 256;

/// Creates the bounded queue between producers and the worker.
#[must_use]
pub fn queue() -> (mpsc::Sender<u64>, mpsc::Receiver<u64>) {
    mpsc::channel(QUEUE)
}

/// Drains the queue in batches until cancelled or until every sender is gone.
pub async fn run_worker(
    mut events: mpsc::Receiver<u64>,
    shutdown: CancellationToken,
    mut sink: impl FnMut(&[u64]),
) {
    let mut batch = Vec::with_capacity(BATCH);
    loop {
        tokio::select! {
            // Cancel-safe: if the other arm wins, no event is lost.
            received = events.recv_many(&mut batch, BATCH) => {
                if received == 0 {
                    return; // closed and fully drained
                }
                sink(&batch);
                batch.clear();
            }
            () = shutdown.cancelled() => return,
        }
    }
}
```

## CPU work off the runtime

The semaphore bounds how much CPU work can be queued; the rayon pool bounds how much runs.

```rust
use tokio::sync::{Semaphore, oneshot};

/// Runs `work` on the rayon pool and awaits the result without blocking the runtime.
/// Returns `None` if the semaphore was closed or the worker was torn down.
pub async fn offload<T, F>(permits: &Semaphore, work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let _permit = permits.acquire().await.ok()?;
    let (done, result) = oneshot::channel();
    rayon::spawn(move || {
        // The receiver is gone only if the caller was cancelled; nobody wants the result.
        done.send(work()).ok();
    });
    result.await.ok()
}
```

When discarding a result really is correct, `.ok();` with a comment saying why is the
accepted form. Anywhere else, handle the error or log it.

## Runtime notes

- Default to the multi-threaded runtime; one runtime per process.
- A long loop inside an async fn must yield: process in chunks and
  `tokio::task::yield_now().await` between them, or move it to rayon.
- `tokio::time::interval` for periodic work (it does not drift); set
  `MissedTickBehavior::Skip` when catching up would cause a burst.
- For hand-written lock-free structures add `loom` model tests under `#[cfg(loom)]`
  (the cfg is already declared in the workspace lints). Prefer `crossbeam` instead.
