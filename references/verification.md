# Verification

Each layer catches what the previous one cannot. All of them run in `./gate.sh`.

| Layer | Proves | Reference in this repository |
|---|---|---|
| Lints | no panics, casts, unchecked arithmetic, escapes | `Cargo.toml`, `clippy.toml` |
| Unit tests | named scenarios | `#[cfg(test)]` next to the code |
| Property tests | invariants over arbitrary inputs | `mod tests` in `example/crates/domain/src/order.rs` |
| Kani | invariants for **all** inputs of a bounded function | `lifecycle!` writes the table's proof; `mod proofs` in the same file proves the arithmetic |
| Fuzzing | parsers and machines never panic on hostile bytes | `example/fuzz/fuzz_targets/` |
| DB tests | constraints, transactions, races, real SQL | `example/crates/adapters/tests/pg_orders.rs` |
| HTTP tests | the full middleware stack, in memory | `mod tests` in `example/crates/adapters/src/http.rs` |
| Benchmarks | the hot path, before and after | `example/crates/domain/benches/` |
| Miri | undefined behaviour — only if `unsafe` exists | automatic in the gate |
| Loom | every interleaving of hand-written atomic code | `#[cfg(loom)]` model tests; the gate requires and runs them |
| Feature powerset | every combination of a crate's features builds | automatic for crates with features |
| semver, lowest versions | a published crate keeps its API and builds with the versions it declares | automatic for crates without `publish = false` |

## What each new piece of code owes

- **A new invariant** → a proptest that it survives arbitrary operation sequences.
  Generate operations, not states: `proptest::collection::vec(any_event(), 0..64)`.
  Assert with `prop_assert!` and `prop_assert_eq!`.
- **A transition function** → a `#[kani::proof]` over symbolic state and event:
  `kani::any()` for inputs, `kani::assume(...)` for the preconditions, plain `assert!`
  for the properties. Keep proofs on integer cores (no strings, no collections) so they
  finish in seconds; that is why `transition` takes plain numbers. A `lifecycle!` table already carries its
  own proof; write one only for what the table cannot see, such as quantities.
- **A parser of untrusted bytes** → a fuzz target that decodes, runs, and asserts the
  invariants. Add a `[[bin]]` entry in `fuzz/Cargo.toml` and a file in `fuzz_targets/`.
  The gate runs each target briefly; run it for hours before a release:
  `cargo +nightly-2026-08-21 fuzz run <target>`.
- **A query path** → an `#[sqlx::test(migrations = "../../migrations")]` that is
  `#[ignore = "needs Postgres: run through ./gate.sh"]`.
- **Anything claimed to be atomic** → a race test: many tasks in a `JoinSet` hit the same
  row, over several rounds, and the totals must add up exactly
  (`concurrent_fills_never_overfill_and_none_is_lost`). Then prove the test has teeth:
  remove the lock once and watch it fail. `#[sqlx::test]` hands out a small pool (five
  connections) on a single-threaded runtime; that is enough, because the race is between
  database round trips, not threads. One round is not enough to hit the window reliably.
- **Lock-free code** (a compare-and-swap: `compare_exchange`, `fetch_update`) → a loom
  model test (below). The gate refuses the crate without one and runs it with
  `--cfg loom`. Counters, flags and locks from a crate need none; prefer `crossbeam` or
  `parking_lot` to writing the protocol.
- **A handler** → a test through `router(...).oneshot(request)` with the in-memory
  repository, so auth, limits and error mapping are exercised too. Send the headers a
  real client sends (`content-type`, `content-length`).
- **A hot path** → a criterion benchmark.
- **A rewrite of existing logic** → a differential proptest: old and new give identical
  results on arbitrary input.

Test code may `unwrap`, index, cast and use plain arithmetic. Test names say what must
hold (`overfill_is_rejected_and_reports_the_remainder`), not what is called.

Tests must be deterministic: one green run of a flaky test proves nothing, and the gate
runs each test once. No sleeps as synchronisation, no reliance on test order, and no
assertions on process-global state — the tracing subscriber and the metrics recorder are
shared by every test in the binary, so assert on returned values, not on captured log
output. The gate runs tests with cargo-nextest, one process per test, so no test passes
because of state another test left behind. Run a new concurrency test a few dozen times before trusting it:
`for i in $(seq 30); do cargo test -p adapters name -- --ignored || break; done`.

## Lock-free code

The atomics come from loom under `--cfg loom` and from std otherwise, so one source is
both the product and the model. Add `[target.'cfg(loom)'.dependencies] loom.workspace = true`
to the crate (a normal dependency: the library code itself imports from loom under the cfg) (`loom` from `stack.md` in the workspace dependencies); `cfg(loom)` is
already declared in the workspace lints. `loom::model` runs the closure under every
interleaving the memory model allows, so assert what must hold in all of them.

```rust
#[cfg(loom)]
use loom::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(loom))]
use std::sync::atomic::{AtomicBool, Ordering};

/// A slot exactly one caller can claim.
#[derive(Debug)]
pub struct Slot(AtomicBool);

impl Default for Slot {
    fn default() -> Self {
        Self(AtomicBool::new(false))
    }
}

impl Slot {
    /// True for the one caller that claimed it.
    #[must_use]
    pub fn claim(&self) -> bool {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

#[cfg(all(test, loom))]
mod loom_tests {
    use super::Slot;
    use loom::sync::Arc;

    #[test]
    fn exactly_one_of_two_threads_claims() {
        loom::model(|| {
            let slot = Arc::new(Slot::default());
            let other = Arc::clone(&slot);
            let theirs = loom::thread::spawn(move || other.claim());
            let mine = slot.claim();
            assert!(mine ^ theirs.join().unwrap());
        });
    }
}
```

Under `--cfg loom` the crate's atomics are loom's, and those work only inside
`loom::model`: the crate's other tests would panic there. So the gate runs only the tests
whose path contains `loom` (a `loom_tests` module, or tests named `loom_…` in
`tests/loom.rs`): `RUSTFLAGS="--cfg loom" cargo test -p <crate> --release --lib --tests --
loom`, in a build directory of its own, and fails a crate where none ran.

## Reading failures

- **proptest** prints the minimal failing input and saves it under `proptest-regressions/`.
  Commit that file: it replays the case forever.
- **Kani** prints the failed check and its source location; `cargo kani -p <crate>
  --harness <name> --concrete-playback=print` turns the counterexample into a unit test.
- **fuzz** saves the crashing input in `fuzz/artifacts/<target>/`; replay with
  `cargo +nightly-2026-08-21 fuzz run <target> <file>`, then add it as a unit test.
