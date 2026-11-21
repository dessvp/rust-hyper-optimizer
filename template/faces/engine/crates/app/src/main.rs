//! A low-latency engine. Events arrive on standard input as fixed 9-byte frames
//! (`order: u32 LE · kind: u8 (0 fill, 1 cancel) · lots: u32 LE`). A reader thread decodes
//! them straight from its read buffer into fixed-size batches on the stack and hands each
//! batch over a bounded channel to the single writer, which owns a dense, preallocated table
//! of orders: no lock, no allocation and no hashing on the hot path. Both threads are scoped,
//! so neither outlives `run`. At the end of the input the writer prints one summary line.
//!
//! kit:example — replace the frame and the work, keep the shape: a closed binary format checked
//! before use, a bounded hand-off, one writer that owns its state, everything joined.

use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use clap::Parser;
use domain::{Order, OrderEvent, OrderId, Quantity, QuantityError, Symbol, SymbolError};
use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// Bytes per frame.
const FRAME: usize = 9;
/// Frames per batch: one batch is about 2 KiB and lives on the stack.
const BATCH: usize = 256;
/// Batches in flight between the threads: the reader waits when the writer falls behind.
const IN_FLIGHT: usize = 8;
/// Largest order table one run may preallocate.
const MAX_ORDERS: u32 = 1_000_000;

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Applies 9-byte order frames from standard input on a single writer."
)]
struct Args {
    /// Orders in the table (ids 0 to N-1), at most 1,000,000.
    #[arg(long, default_value_t = 1_024, value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_ORDERS)))]
    orders: u32,
    /// Size of every order, in lots.
    #[arg(long, default_value_t = 100)]
    quantity: u64,
}

#[derive(Debug, thiserror::Error)]
enum EngineError {
    #[error("invalid --quantity")]
    Quantity(#[from] QuantityError),
    #[error("invalid symbol")]
    Symbol(#[from] SymbolError),
    #[error("cannot read the input or write the result")]
    Io(#[from] std::io::Error),
    #[error("the {0} thread panicked")]
    Thread(&'static str),
}

/// One decoded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    order: u32,
    event: OrderEvent,
}

/// Frames decoded from one read, in order.
#[derive(Clone, Copy)]
struct Batch {
    frames: [Option<Frame>; BATCH],
    len: usize,
}

impl Batch {
    const EMPTY: Self = Self {
        frames: [None; BATCH],
        len: 0,
    };

    fn push(&mut self, frame: Frame) -> bool {
        let Some(slot) = self.frames.get_mut(self.len) else {
            return false;
        };
        *slot = Some(frame);
        self.len = self.len.saturating_add(1);
        true
    }

    fn iter(&self) -> impl Iterator<Item = Frame> + '_ {
        self.frames.iter().take(self.len).filter_map(|frame| *frame)
    }
}

/// What a run did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Summary {
    accepted: u64,
    rejected: u64,
    malformed: u64,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let mut stdout = std::io::stdout().lock();
    // `Stdin` itself, not its lock: the reader thread owns it.
    let result = run(&args, std::io::stdin()).and_then(|summary| {
        writeln!(
            stdout,
            "accepted {} rejected {} malformed {}",
            summary.accepted, summary.rejected, summary.malformed
        )
        .map_err(EngineError::from)
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            writeln!(std::io::stderr(), "fatal: {error}").ok();
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args, input: impl Read + Send) -> Result<Summary, EngineError> {
    let quantity = Quantity::try_new(args.quantity)?;
    let symbol = Symbol::try_new("ENGINE")?;
    // The whole table up front: the hot path never allocates.
    let table: Vec<Order> = (0..args.orders)
        .map(|_| Order::new(OrderId::new(uuid::Uuid::nil()), symbol.clone(), quantity))
        .collect();
    let (sender, receiver) = sync_channel::<Batch>(IN_FLIGHT);
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || read_frames(input, args.orders, &sender));
        let writer = scope.spawn(move || apply(table, &receiver));
        let malformed = reader.join().map_err(|_| EngineError::Thread("reader"))??;
        let mut summary = writer.join().map_err(|_| EngineError::Thread("writer"))?;
        summary.malformed = malformed;
        Ok(summary)
    })
}

/// Reads whole frames, decodes them in place and sends full batches; returns how many frames
/// were malformed (an unknown kind, an order outside the table, zero lots, a torn last frame).
fn read_frames(
    mut input: impl Read,
    orders: u32,
    out: &SyncSender<Batch>,
) -> Result<u64, EngineError> {
    let mut buffer = [0_u8; FRAME * BATCH];
    let mut kept = 0_usize; // bytes of a frame split across two reads
    let mut malformed = 0_u64;
    loop {
        let free = buffer.get_mut(kept..).unwrap_or_default();
        let read = input.read(free)?;
        if read == 0 {
            if kept > 0 {
                malformed = malformed.saturating_add(1);
            }
            return Ok(malformed);
        }
        let filled = kept.saturating_add(read);
        let whole = filled.saturating_sub(filled % FRAME);
        let mut batch = Batch::EMPTY;
        let (frames, _) = buffer.get(..whole).unwrap_or_default().as_chunks::<FRAME>();
        for raw in frames {
            match decode(*raw, orders) {
                Some(frame) => {
                    batch.push(frame);
                }
                None => malformed = malformed.saturating_add(1),
            }
        }
        // A frame torn by the read moves to the front for the next one.
        buffer.copy_within(whole..filled, 0);
        kept = filled.saturating_sub(whole);
        if batch.len > 0 && out.send(batch).is_err() {
            return Err(EngineError::Thread("writer"));
        }
    }
}

fn decode(raw: [u8; FRAME], orders: u32) -> Option<Frame> {
    let [o0, o1, o2, o3, kind, l0, l1, l2, l3] = raw;
    let order = u32::from_le_bytes([o0, o1, o2, o3]);
    let lots = u32::from_le_bytes([l0, l1, l2, l3]);
    if order >= orders {
        return None;
    }
    let event = match (kind, lots) {
        (0, lots) => OrderEvent::Fill(Quantity::try_new(u64::from(lots)).ok()?),
        (1, 0) => OrderEvent::Cancel,
        _ => return None,
    };
    Some(Frame { order, event })
}

/// The single writer: owns the table, applies every frame of every batch, in order.
fn apply(mut table: Vec<Order>, batches: &Receiver<Batch>) -> Summary {
    let mut summary = Summary::default();
    for batch in batches {
        for Frame { order, event } in batch.iter() {
            let accepted = usize::try_from(order)
                .ok()
                .and_then(|at| table.get_mut(at))
                .is_some_and(|slot| slot.apply(event).is_ok());
            if accepted {
                summary.accepted = summary.accepted.saturating_add(1);
            } else {
                summary.rejected = summary.rejected.saturating_add(1);
            }
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::{Args, BATCH, FRAME, Summary, decode, run};

    fn frame(order: u32, kind: u8, lots: u32) -> Vec<u8> {
        let mut out = order.to_le_bytes().to_vec();
        out.push(kind);
        out.extend_from_slice(&lots.to_le_bytes());
        out
    }

    fn args() -> Args {
        Args {
            orders: 4,
            quantity: 10,
        }
    }

    #[test]
    fn frames_are_applied_in_order_on_one_writer() {
        let input: Vec<u8> = [
            frame(1, 0, 4),
            frame(1, 0, 6),
            frame(1, 1, 0),
            frame(2, 1, 0),
        ]
        .concat();
        let summary = run(&args(), input.as_slice()).unwrap();
        // Order 1 is filled, so its cancel is refused; order 2 cancels.
        assert_eq!(
            summary,
            Summary {
                accepted: 3,
                rejected: 1,
                malformed: 0
            }
        );
    }

    #[test]
    fn malformed_frames_are_counted_not_applied() {
        let mut input: Vec<u8> = [
            frame(9, 0, 1),
            frame(0, 7, 1),
            frame(0, 0, 0),
            frame(0, 1, 5),
            frame(0, 0, 1),
        ]
        .concat();
        input.extend_from_slice(&[1, 2, 3]); // a torn last frame
        let summary = run(&args(), input.as_slice()).unwrap();
        assert_eq!(
            summary,
            Summary {
                accepted: 1,
                rejected: 0,
                malformed: 5
            }
        );
    }

    #[test]
    fn frames_torn_across_reads_are_joined() {
        // A reader that returns one byte at a time.
        struct Drip<'a>(&'a [u8]);
        impl std::io::Read for Drip<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let Some((first, rest)) = self.0.split_first() else {
                    return Ok(0);
                };
                buf[0] = *first;
                self.0 = rest;
                Ok(1)
            }
        }
        let input: Vec<u8> = (0..(BATCH as u32 + 3))
            .flat_map(|i| frame(i % 4, 0, 1))
            .collect();
        let summary = run(
            &Args {
                orders: 4,
                quantity: 1_000,
            },
            Drip(&input),
        )
        .unwrap();
        assert_eq!(summary.accepted, BATCH as u64 + 3);
        assert_eq!(input.len(), (BATCH + 3) * FRAME);
    }

    #[test]
    fn the_format_is_closed() {
        let raw = |order: u32, kind: u8, lots: u32| {
            <[u8; FRAME]>::try_from(frame(order, kind, lots)).unwrap()
        };
        assert!(decode(raw(3, 0, 1), 4).is_some());
        assert!(decode(raw(3, 1, 0), 4).is_some());
        assert!(decode(raw(4, 0, 1), 4).is_none());
        assert!(decode(raw(0, 2, 0), 4).is_none());
        assert!(decode(raw(0, 1, 1), 4).is_none());
        assert!(decode(raw(0, 0, 0), 4).is_none());
    }
}
