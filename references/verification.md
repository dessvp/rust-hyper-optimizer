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
output. Run a new concurrency test a few dozen times before trusting it:
`for i in $(seq 30); do cargo test -p adapters name -- --ignored || break; done`.

## Reading failures

- **proptest** prints the minimal failing input and saves it under `proptest-regressions/`.
  Commit that file: it replays the case forever.
- **Kani** prints the failed check and its source location; `cargo kani -p <crate>
  --harness <name> --concrete-playback=print` turns the counterexample into a unit test.
- **fuzz** saves the crashing input in `fuzz/artifacts/<target>/`; replay with
  `cargo +nightly-2026-08-21 fuzz run <target> <file>`, then add it as a unit test.
