//! A worker: events come in on standard input as `<order> fill <lots>` or `<order> cancel`,
//! are routed to one of N shards through bounded queues, and each shard is the only writer of
//! its orders, so no lock is ever taken. Shutdown is supervised: at the end of the input, or on
//! Ctrl-C / SIGTERM, the queues close, every shard drains and reports, and every task is
//! joined before the process exits.
//!
//! kit:example — replace the source (a queue client instead of stdin) and the work, keep the
//! shape: bounded queues for backpressure, a `JoinSet` that owns every task, a
//! `CancellationToken` every task observes, typed errors, one structured log line per outcome.

use std::collections::HashMap;
use std::io::Write as _;
use std::process::ExitCode;

use clap::Parser;
use domain::{Order, OrderEvent, OrderId, Quantity, QuantityError, Symbol, SymbolError};
use mimalloc::MiMalloc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// Longest accepted input line, in bytes.
const MAX_LINE: u64 = 256;
/// Most orders one run keeps: an unbounded map is a memory leak waiting for input.
const MAX_ORDERS: u32 = 100_000;
/// Events buffered per shard before the reader waits: backpressure, not memory growth.
const QUEUE: usize = 1_024;

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Applies order events from standard input across single-writer shards."
)]
struct Args {
    /// Number of shards (single-writer tasks), 1 to 64.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u8).range(1..=64))]
    shards: u8,
    /// Symbol of every order.
    #[arg(long, default_value = "BTC-USD")]
    symbol: String,
    /// Size of every order, in lots.
    #[arg(long, default_value_t = 100)]
    quantity: u64,
}

#[derive(Debug, thiserror::Error)]
enum WorkerError {
    #[error("invalid --symbol")]
    Symbol(#[from] SymbolError),
    #[error("invalid --quantity")]
    Quantity(#[from] QuantityError),
    #[error("cannot read the input")]
    Io(#[from] std::io::Error),
    #[error("a shard stopped before the input ended")]
    ShardGone,
    #[error("a task panicked or was aborted")]
    Task(#[from] tokio::task::JoinError),
}

/// One routed event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Routed {
    order: u32,
    event: OrderEvent,
}

/// What a shard did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Tally {
    accepted: u64,
    rejected: u64,
    orders: usize,
}

/// What the reader did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Read {
    routed: u64,
    malformed: u64,
}

fn main() -> ExitCode {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "fatal");
            writeln!(std::io::stderr(), "fatal: {error}").ok();
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn run(args: &Args) -> Result<(), WorkerError> {
    let symbol = Symbol::try_new(args.symbol.clone())?;
    let quantity = Quantity::try_new(args.quantity)?;
    let shutdown = CancellationToken::new();
    let watcher = shutdown.clone();
    let mut signals: JoinSet<()> = JoinSet::new();
    signals.spawn(async move {
        tokio::select! {
            () = signal() => watcher.cancel(),
            () = watcher.cancelled() => {}
        }
    });
    let input = BufReader::new(tokio::io::stdin());
    let (read, tallies) = process(input, args.shards, symbol, quantity, shutdown.clone()).await?;
    shutdown.cancel();
    while signals.join_next().await.is_some() {}
    let total = tallies.iter().fold(Tally::default(), |sum, tally| Tally {
        accepted: sum.accepted.saturating_add(tally.accepted),
        rejected: sum.rejected.saturating_add(tally.rejected),
        orders: sum.orders.saturating_add(tally.orders),
    });
    tracing::info!(
        routed = read.routed,
        malformed = read.malformed,
        accepted = total.accepted,
        rejected = total.rejected,
        orders = total.orders,
        "done"
    );
    Ok(())
}

/// Reads and routes until the input ends or `shutdown` fires, then lets every shard drain.
async fn process(
    mut input: impl AsyncBufRead + Unpin,
    shards: u8,
    symbol: Symbol,
    quantity: Quantity,
    shutdown: CancellationToken,
) -> Result<(Read, Vec<Tally>), WorkerError> {
    let mut tasks: JoinSet<Tally> = JoinSet::new();
    let mut queues = Vec::with_capacity(usize::from(shards));
    for _ in 0..shards {
        let (sender, receiver) = mpsc::channel(QUEUE);
        queues.push(sender);
        tasks.spawn(shard(receiver, symbol.clone(), quantity));
    }
    let mut read = Read::default();
    let mut line = String::new();
    loop {
        line.clear();
        // One byte more than the limit is read, so an over-long line is seen, not cut.
        let mut limited = (&mut input).take(MAX_LINE.saturating_add(1));
        let got = tokio::select! {
            () = shutdown.cancelled() => break,
            got = limited.read_line(&mut line) => got?,
        };
        if got == 0 {
            break;
        }
        let fits = u64::try_from(got).unwrap_or(u64::MAX) <= MAX_LINE;
        if !fits && !line.ends_with('\n') {
            // The rest of an over-long line is not a line of its own: drop it, still bounded.
            discard_line(&mut input).await?;
        }
        let parsed = fits.then(|| parse(line.trim())).flatten();
        let Some(routed) = parsed else {
            read.malformed = read.malformed.saturating_add(1);
            continue;
        };
        // The same order always goes to the same shard, so a shard owns its orders.
        let shard_of = routed.order.checked_rem(u32::from(shards)).unwrap_or(0);
        let at = usize::try_from(shard_of).unwrap_or(0);
        let queue = queues.get(at).ok_or(WorkerError::ShardGone)?;
        queue
            .send(routed)
            .await
            .map_err(|_| WorkerError::ShardGone)?;
        read.routed = read.routed.saturating_add(1);
    }
    // Closing the queues is the shards' signal to finish what they hold and report.
    drop(queues);
    let mut tallies = Vec::with_capacity(usize::from(shards));
    while let Some(joined) = tasks.join_next().await {
        tallies.push(joined?);
    }
    Ok((read, tallies))
}

/// Reads and drops bytes up to and including the next line break, a bounded chunk at a time.
async fn discard_line(input: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<()> {
    let mut sink = Vec::with_capacity(512);
    loop {
        sink.clear();
        let got = (&mut *input).take(512).read_until(b'\n', &mut sink).await?;
        if got == 0 || sink.last() == Some(&b'\n') {
            return Ok(());
        }
    }
}

/// The single writer of its orders: applies every event it receives until its queue closes.
async fn shard(mut queue: mpsc::Receiver<Routed>, symbol: Symbol, quantity: Quantity) -> Tally {
    let mut orders: HashMap<u32, Order> = HashMap::new();
    let mut tally = Tally::default();
    while let Some(Routed { order, event }) = queue.recv().await {
        let accepted = orders
            .get_mut(&order)
            .map(|known| known.apply(event).is_ok())
            .unwrap_or_else(|| {
                let mut fresh =
                    Order::new(OrderId::new(uuid::Uuid::nil()), symbol.clone(), quantity);
                let ok = fresh.apply(event).is_ok();
                orders.insert(order, fresh);
                ok
            });
        if accepted {
            tally.accepted = tally.accepted.saturating_add(1);
        } else {
            tally.rejected = tally.rejected.saturating_add(1);
        }
    }
    tally.orders = orders.len();
    tally
}

/// `<order> fill <lots>` or `<order> cancel`, with the order below `MAX_ORDERS`.
fn parse(line: &str) -> Option<Routed> {
    let mut words = line.split_whitespace();
    let order: u32 = words
        .next()?
        .parse()
        .ok()
        .filter(|order| *order < MAX_ORDERS)?;
    let verb = words.next()?;
    let argument = words.next();
    if words.next().is_some() {
        return None;
    }
    let event = match (verb, argument) {
        ("cancel", None) => OrderEvent::Cancel,
        ("fill", Some(lots)) => OrderEvent::Fill(Quantity::try_new(lots.parse().ok()?).ok()?),
        (_, None | Some(_)) => return None,
    };
    Some(Routed { order, event })
}

async fn signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_ORDERS, Read, Tally, parse, process};
    use domain::{Quantity, Symbol};
    use tokio_util::sync::CancellationToken;

    async fn run(input: &str, shards: u8) -> (Read, Vec<Tally>) {
        process(
            input.as_bytes(),
            shards,
            Symbol::try_new("X").unwrap(),
            Quantity::try_new(10).unwrap(),
            CancellationToken::new(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn events_reach_the_shard_that_owns_their_order() {
        let (read, tallies) = run("1 fill 4\n2 fill 10\n1 fill 6\n1 cancel\nnonsense\n", 3).await;
        assert_eq!(
            read,
            Read {
                routed: 4,
                malformed: 1
            }
        );
        let accepted: u64 = tallies.iter().map(|t| t.accepted).sum();
        let rejected: u64 = tallies.iter().map(|t| t.rejected).sum();
        let orders: usize = tallies.iter().map(|t| t.orders).sum();
        // Order 1 is filled by its second event, so its cancel is refused.
        assert_eq!((accepted, rejected, orders), (3, 1, 2));
        assert_eq!(tallies.len(), 3);
    }

    #[tokio::test]
    async fn shutdown_stops_reading_and_still_drains() {
        let token = CancellationToken::new();
        token.cancel();
        let (read, tallies) = process(
            "1 fill 1\n".as_bytes(),
            2,
            Symbol::try_new("X").unwrap(),
            Quantity::try_new(10).unwrap(),
            token,
        )
        .await
        .unwrap();
        assert!(read.routed <= 1);
        assert_eq!(tallies.len(), 2);
    }

    #[tokio::test]
    async fn over_long_lines_are_malformed_not_fatal() {
        let line = format!("1 fill {}\n2 fill 1\n", "9".repeat(300));
        let (read, _) = run(&line, 1).await;
        assert_eq!(
            read,
            Read {
                routed: 1,
                malformed: 1
            }
        );
    }

    #[test]
    fn the_grammar_is_closed() {
        assert!(parse("0 cancel").is_some());
        assert!(parse("7 fill 3").is_some());
        let last = MAX_ORDERS - 1;
        assert!(parse(&format!("{last} cancel")).is_some());
        for line in [
            &format!("{MAX_ORDERS} cancel"),
            "x cancel",
            "1 fill",
            "1 fill 0",
            "1 cancel now",
            "1 buy 2",
            "",
        ] {
            assert!(parse(line).is_none(), "{line}");
        }
    }
}
