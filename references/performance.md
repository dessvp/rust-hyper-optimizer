# Performance

Fast by construction first, then by measurement. Never by guesswork.

## Already in place

- Release profile: `opt-level = 3`, fat LTO, one codegen unit, `panic = "abort"`.
- `mimalloc` as the global allocator in `app`.
- x86-64 builds target `x86-64-v3` (AVX2, BMI2, FMA) via `.cargo/config.toml`.
- `debug!` and `trace!` are compiled out of release builds.
- Clippy's `perf` group plus `redundant_clone`, `needless_collect`, `or_fun_call`,
  `needless_pass_by_value`, `large_futures` and friends run in the gate.

## Write it fast the first time

These cost nothing in clarity, so they are the default rather than an optimisation:

- **Hot paths do not allocate.** No `String`, `Vec`, `Box`, `format!` or `.clone()` inside
  a loop or per message. Reuse a buffer (`clear()` keeps capacity), take `&mut Vec<T>`
  scratch space, `Vec::with_capacity`, `SmallVec<[T; N]>`, `Cow<'_, str>`, `bytes::Bytes`.
- **Borrow at the edges.** Serialise from borrowed views (`OrderView<'_>` in
  `example/crates/adapters/src/http/orders.rs`); pass `&str`
  and `&[T]`, not `String` and `Vec<T>`.
- **Static dispatch** on anything called per message: generics or `impl Trait`. `dyn` is
  for start-up wiring.
- **Shared state**: `Arc::clone` once per task, not per call. Read-mostly → `ArcSwap`.
  Counters → atomics. A lock is the last option, and never around I/O.
- **Iterate slices.** `for x in &items` and `iter().zip()` let the compiler drop bounds
  checks and vectorise; index loops do neither (and are banned by lint).
- **Checked arithmetic is cheap**; `saturating_*` and `wrapping_*` are branch-free. Use
  the one that states the intent.
- **Integers for money and quantities.** Fixed-point in a newtype; never `f64`.
- **Error paths are cold**: construct errors in a `#[cold]` function so the happy path
  stays compact (`ApiError::internal`).
- **Batch across awaits**: `recv_many`, `UNNEST` inserts, one write of a full buffer.

## Layout and contention

rustc already reorders the fields of ordinary structs to minimise padding; only
`#[repr(C)]` types need ordering by hand. What is worth stating in code:

```rust
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use arc_swap::ArcSwap;
use crossbeam_utils::CachePadded;

/// One price level. Read in tight loops, so it must stay small.
#[derive(Debug, Clone, Copy)]
pub struct Level {
    /// Price in minor units.
    pub price: i64,
    /// Resting size in lots.
    pub size: u64,
    /// Number of orders at this price.
    pub orders: u32,
}

// Growing the hot struct past half a cache line is a compile error, not a silent regression.
const _: () = assert!(size_of::<Level>() <= 32);

/// Counters written by different threads, each on its own cache line, so one writer never
/// invalidates another's line. `CachePadded` knows the line size of the target.
#[derive(Debug, Default)]
pub struct Stats {
    accepted: CachePadded<AtomicU64>,
    rejected: CachePadded<AtomicU64>,
}

impl Stats {
    /// Counts one accepted message.
    pub fn accept(&self) {
        self.accepted.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one rejected message.
    pub fn reject(&self) {
        self.rejected.fetch_add(1, Ordering::Relaxed);
    }

    /// Accepted and rejected totals.
    #[must_use]
    pub fn totals(&self) -> (u64, u64) {
        (self.accepted.load(Ordering::Relaxed), self.rejected.load(Ordering::Relaxed))
    }
}

/// Read-mostly limits. Readers never block and never contend; a writer swaps the whole
/// value atomically.
#[derive(Debug)]
pub struct LiveLimits(ArcSwap<u64>);

impl LiveLimits {
    /// Starts with `max_order`.
    #[must_use]
    pub fn new(max_order: u64) -> Self {
        Self(ArcSwap::from_pointee(max_order))
    }

    /// Hot path: wait-free read.
    #[must_use]
    pub fn max_order(&self) -> u64 {
        **self.0.load()
    }

    /// Cold path: publish a new value to every reader.
    pub fn replace(&self, max_order: u64) {
        self.0.store(Arc::new(max_order));
    }
}

/// Columns instead of rows: a scan over prices touches only prices.
#[derive(Debug, Default)]
pub struct Book {
    prices: Vec<i64>,
    sizes: Vec<u64>,
}

impl Book {
    /// Adds a level.
    pub fn push(&mut self, level: Level) {
        self.prices.push(level.price);
        self.sizes.push(level.size);
    }

    /// Total size resting at or below `limit`. Zipped slice iterators: no bounds checks
    /// in the loop, and the compiler can vectorise it.
    #[must_use]
    pub fn size_through(&self, limit: i64) -> u64 {
        self.prices
            .iter()
            .zip(&self.sizes)
            .filter(|&(&price, _)| price <= limit)
            .fold(0, |total, (_, &size)| total.saturating_add(size))
    }
}
```

Convert rows to columns only when a profile shows a hot loop reading a few fields of a
large struct.

## The measurement loop

1. Name the hot path and give it a criterion benchmark in the crate that owns it
   (`example/crates/domain/benches/order_fsm.rs` is the shape).
2. `cargo bench -p domain -- --save-baseline before`
3. Find where the time goes before changing anything:
   `cargo build --profile profiling`, then `samply record` or `perf record -g` on the
   binary; `cargo asm` for one function.
4. Change **one** thing.
5. `cargo bench -p domain -- --baseline before`. Keep the change only if it wins outside
   the noise; otherwise revert it. State the numbers in your report.
6. When refactoring, add a proptest that the new implementation equals the old one on
   arbitrary input, and delete the old one only after it passes.

## Release engineering

- **PGO** (`cargo-pgo` 0.3, needs the `llvm-tools-preview` component): `cargo pgo bench -- -p
  <crate> --bench <name>` gathers a profile, `cargo pgo optimize bench -- ...` rebuilds with it
  (the cargo arguments go after `--`). Keep it only if the benchmark wins, like any other change.
  It was run here on the template's `order_fsm` benchmark and did **not** win: `transition/fill`
  stayed at 1.62 ns, and `transition/terminal_reject` got slower (1.14 ns to about 2.0 ns), as it
  can on a function this small, where a profile gathered from the benchmark itself has nothing to
  teach the optimiser. A profile has to come from a representative load on the whole binary, not
  from a microbenchmark. That was run too, on the template's service (`oha`, 150,000 requests
  per part at 64 connections over loopback, three runs per build, the normal build measured
  before and after): creating an order went from about 108,400 to 112,000 requests per second
  (+3%, p99 1.62 to 1.54 ms), reading one stayed at about 114,500 (no change within the run-to-run
  spread of about 3%). On a service this small, with the load generator on the same machine, PGO
  is not worth its extra build step; measure before adopting it. cargo-pgo sets `RUSTFLAGS`, which
  replaces the flags in `.cargo/config.toml`: pass `-C target-cpu=x86-64-v3` explicitly.
- **`target-cpu=native`** only when the build host is the production host.
- **`panic = "abort"`** means a panic anywhere, including inside a dependency, ends the
  process. Run under a supervisor that restarts it. The zero-panic lints cover this
  workspace; fuzzing and proptests cover what the lints cannot see.
- **io_uring** only for a measured Linux I/O bottleneck: it is a different runtime model, not a
  drop-in switch. Checked here on a 6.12 kernel: the maintained low-level `io-uring` crate (0.7,
  current) and `tokio-uring` 0.5 both work, but only when the container's security profile allows
  the syscalls. **Docker's default profile refuses `io_uring_setup` with "Operation not
  permitted"**, so a service in a container may need its profile relaxed: it worked with
  `seccomp=unconfined`. `tokio-uring`
  and `monoio` have had no release since 2024, so prefer the low-level crate behind a small
  adapter of your own, and treat a runtime built on it as a dependency to watch.
