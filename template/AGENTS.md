# Working rules

For any agent or human changing this repository. The compiler and `./gate.sh` enforce most
of the contract, so this file only covers what they cannot, plus the idioms that make code
pass on the first run.

## The loop

1. **Lock the design in types** before writing logic (next section).
2. **Write the code.** Copy shapes from the code that is already here; the template's
   worked slice is kept untouched in `docs/rust-kit/example/` for reference. Take crates,
   versions and feature sets from `docs/rust-kit/stack.md` — never from memory, never
   hand-roll what a listed crate does.
3. **Run `./gate.sh`** (`./gate.sh fast` while iterating). It prints one line per problem,
   and nothing until it is finished. The first run in a fresh checkout compiles every
   dependency: allow it ten minutes, in the background if your shell tool has a shorter
   limit, and wait for it. One run at a time: a second one is refused. After that `fast`
   takes seconds. A passing run formats the code and may refresh `.sqlx/`, so re-read a
   file before editing it again.
4. Fix, rerun, repeat until it prints **`GATE PASS`**. Only then is the work done.

`GATE BLOCKED` means a tool is missing and no edit can help (a changed query with no
database to check it against). Report its last lines to the user and stop. Installing
tools (`./gate.sh setup`: minutes of downloading and compiling) is the owner's decision:
ask, never run it unasked, and never work around a `SKIPPED` or blocked step.

The gate is the reviewer. Never make it pass by weakening it: no edits to lints, profiles,
`clippy.toml`, `deny.toml`, `rust-toolchain.toml` or `gate.sh`; no `#[allow]`; no deleted,
ignored or hollowed-out tests. `#[expect(lint, reason = "…")]` is the only escape hatch;
the gate prints every one and you must justify each in your report. If a rule looks wrong
for the task, stop and ask — `./gate.sh relock` is for the repository owner.

Hooks in `.claude/` hold Claude Code to the same contract: they refuse edits to the
policy files and to the generated `.sqlx/` data, and they keep a turn open while changed
code has not passed the full gate (`./gate.sh verified` answers that question). When a
hook blocks you, do what it says.

## Design lock (first, about ten lines, kept in the `domain` crate docs)

- **Every invariant becomes a type** that cannot hold an invalid value: `nutype`, or
  private fields with `try_new` / `restore`. Parse at the boundary, never re-validate inside.
- **Every lifecycle becomes a state machine**: a payload-free `#[repr(u8)]` enum and one
  total `transition(state, event)` whose `match` spells out both positions — no `_`.
  Linear compile-time flows use typestates that consume `self`. Never booleans or
  coordinated `Option`s. Patterns: `docs/rust-kit/design-locks.md`.
- **Every external input gets a hard bound** (bytes, length, count, depth) decided up front.
- **The hot path is named** and gets a criterion benchmark before it gets optimised.

## Where code goes

| Crate | Holds | Never |
|---|---|---|
| `domain` | entities, newtypes, state machines, pure functions, port traits | I/O, async runtime, clock, RNG, logging, wire formats |
| `adapters` | handlers, DTOs, SQL, clients, telemetry; `TryFrom<Dto>` into domain types | business rules |
| `app` | config, wiring, supervised shutdown | logic |

Errors are `thiserror` enums; no `anyhow` or `Box<dyn Error>` in libraries. Hot paths use
generics or `impl Trait`, not `dyn`. Async ports are declared as
`fn f(&self) -> impl Future<Output = T> + Send;` and implemented with `async fn`.

## Idioms that pass the gate the first time

| Instead of | Write |
|---|---|
| `.unwrap()`, `.expect()` | `?`, `.ok_or(Error::X)?`, `let Some(x) = … else { return … }` |
| `v[i]`, `&v[a..b]`, `&s[a..b]`, `map[&k]`, `split_at` | `.get(i)`, `.get(a..b)`, `.first()`, `split_first()`, `split_at_checked()`, iterators, `let [a, b] = arr` |
| `a + b`, `a * b`, `a / b`, `instant + dur` | `checked_*` then `?`; `saturating_*` / `wrapping_*` when that is the intended meaning |
| `x as T` | `T::from(x)`, `T::try_from(x)?`, `u64::try_from(len).unwrap_or(u64::MAX)` |
| `match e { A => …, _ => … }` | name every variant; for foreign `#[non_exhaustive]` enums use `matches!(e, A \| B)` |
| `assert!`, `panic!`, `unreachable!`, `todo!` | a typed error; `const { assert!(…) }` for compile-time facts; `debug_assert!` for internal invariants |
| `let _ = fallible();` | handle it, or `if let Err(error) = … { tracing::warn!(%error, "…") }` |
| `pub` in a private module or in `app` | `pub(crate)`; only items re-exported from `lib.rs` are `pub`, and each needs a `///` line |
| `tokio::spawn` | `JoinSet::spawn` or `TaskTracker`, with a `CancellationToken` |
| unbounded channel, queue or buffer | `mpsc::channel(CAP)`, `Semaphore`, a bounded newtype |
| `std::sync::Mutex` | `parking_lot::Mutex` (never across `.await`); `tokio::sync::Mutex` only when it must be |
| `arc.clone()` | `Arc::clone(&arc)` |
| `println!`, `dbg!` | `tracing::info!` / `warn!` / `error!` with fields |
| `sqlx::query("…")`, SQL built with `format!` | `sqlx::query!` / `query_as!` with bind parameters |

Tests, benches, examples and fuzz targets may `unwrap`, index, cast and use plain
arithmetic: the gate relaxes exactly that family there and nowhere else.

## What the gate cannot check — read the page before touching the area

- **Concurrency** (`docs/rust-kit/async.md`): every queue bounded; every task joined and
  cancellable; nothing blocking and no CPU burst over ~100µs on the runtime; no lock held
  across `.await`; every outbound call has a timeout; `select!` arms are cancel-safe.
- **HTTP/gRPC** (`http.md`): the middleware order in `adapters/src/http.rs` is fixed; a
  protected handler takes the `Authenticated` proof token; DTOs use `deny_unknown_fields`;
  metric labels come only from bounded sets, never ids or raw paths.
- **SQL** (`sql.md`): `query!` macros only; one transaction per unit of work and never
  across a network call; every multi-row read has a bounded `LIMIT` or streams; keyset
  pagination, not `OFFSET`; batches via `UNNEST`.
- **Security** (`security.md`): every input is hostile, including files, env and database
  rows; enforce limits before allocating or looping; secrets live in `SecretString`, are
  compared with `ct_eq`, and are never logged or echoed.
- **Performance** (`performance.md`): measure before changing; hot paths have no
  allocation, clone, `dyn` or lock; one change at a time; keep it only if the benchmark wins.
- **Verification** (`verification.md`): each new invariant gets a proptest, each
  transition function a Kani proof, each parser of untrusted bytes a fuzz target, each
  query path a `#[sqlx::test]`.
- **Existing code** (`refactor.md`): baseline first, then burn the gate's list down by category.

## Done

Done means `./gate.sh` printed `GATE PASS`. Report in ten lines or fewer: the gate's
summary line verbatim; the design locks you added; every `#[expect]` and why; every
`SKIPPED` step and what it would have checked. Do not restate code that is in the diff.
If the last word was `GATE FAIL` or `GATE BLOCKED`, say so first: the work is not done.
