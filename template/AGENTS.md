# Working rules

For any agent or human changing this repository. The compiler and `./gate.sh` enforce most
of the contract, so this file only covers what they cannot, plus the idioms that make code
pass on the first run.

## The loop

1. **Lock the design in types** before writing logic (next section). Work that is headed
   for review and will not fit one merge request is cut into parts now (last section).
2. **Write the code.** Copy shapes from the code that is already here; the template's
   worked slice is kept untouched in `docs/rust-kit/example/` for reference. Take crates,
   versions and feature sets from `docs/rust-kit/stack.md` — never from memory, never
   hand-roll what a listed crate does.
   **Then decide what the change owes, and write it** — not later, and not only when asked:

   | The change adds | It owes | Checked by |
   |---|---|---|
   | an invariant | a proptest over arbitrary operation sequences | the gate's tests |
   | a hand-written `transition` | a `#[kani::proof]` over every state and event (a `lifecycle!` table writes its own) | the gate refuses the crate without one, then runs it |
   | a parser of untrusted bytes, or a machine fed by them | a fuzz target in `fuzz/` | the gate runs every target |
   | a hot path, or a claim that it is faster | a criterion benchmark, run before and after the change, both numbers in the report | the gate builds every bench; the numbers are yours to show |
   | code in a `domain` crate | tests that catch every mutation of it | the full gate mutates it and fails on a survivor |
   | `unsafe` (declared audited) | a `// SAFETY:` invariant per block | the gate runs miri |
   | a query path | a `#[sqlx::test]` against real Postgres | the gate's database step |
   | something claimed atomic or concurrent | a race test (many tasks, several rounds, exact totals) | the gate's tests |
   | lock-free code (a compare-and-swap: `compare_exchange`, `fetch_update`) | a loom model test under `#[cfg(loom)]` | the gate refuses the crate without one, then runs it |
   | a feature in a crate | code that builds with every combination of the features | the full gate checks the powerset |
   | a crate that may be published | no breaking API change without a major bump; builds with its lowest declared versions | the full gate (semver, minver) |

   `docs/rust-kit/verification.md` says how to write each. Nothing on this list is optional
   when its row applies, and the report names each one written.
3. **Run `./gate.sh`** (`./gate.sh fast` while iterating). It prints one line per problem,
   and nothing until it is finished. The first run in a fresh checkout compiles every
   dependency: allow it ten minutes, in the background if your shell tool has a shorter
   limit, and wait for it. One run at a time: a second one is refused. After that `fast`
   takes seconds. A passing run formats the code and may refresh `.sqlx/`, so re-read a
   file before editing it again.
4. Fix, rerun, repeat until it prints **`GATE PASS`**. Only then is the work done.

**The gRPC brick needs the owner once.** The crate `crates/proto` holds generated tonic code,
which cannot meet the workspace lints. It therefore has an empty `[lints]` table, and until
the owner exempts it the gate fails its arch step with `proto must inherit the workspace
lints`. That failure is expected; do not try to fix the code. Stop and ask the user to do
two things:

1. In `gate.sh`, set `LINT_EXEMPT="proto"`, keeping any names already listed, separated
   by spaces.
2. Run `./gate.sh relock`.

Never edit `gate.sh` or relock it yourself, and never give `proto` the workspace lints back
by hand. Once the owner has done this, run the gate again and continue.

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
- **Every lifecycle becomes a state machine, chosen by asking in this order** (the page
  `docs/rust-kit/design-locks.md` has the reasons): is the state stored, shared, or does it
  cross a request or a task? Then it is a runtime enum: events without data are a
  `lifecycle!` table (`crates/lifecycle`) and nothing else; events whose data decides the
  next state are a payload-free `#[repr(u8)]` enum with one total `transition` and no `_`.
  Raw bytes at high rate: a flat transition table. One owner inside one function or task
  (a handshake, a builder, a transaction): a typestate that consumes `self`. Linear outside,
  dynamic inside: a typestate around a runtime machine. Never booleans or coordinated
  `Option`s, and never a typestate in shared state, a row or a request.
  **Analyse before you choose**: answer the five questions of
  `docs/rust-kit/design-locks.md` ("Choosing the machine") one by one, in order, for this
  lifecycle, and stop at the first yes. **Write the choice down** in the `domain` crate docs as
  `//! Machine: <pattern> because <reason>`, where the reason names the question that decided
  it and the fact of this lifecycle that answered it (`because 1: the order is stored in a row;
  2: a fill's quantity decides the next state`). The gate fails a domain crate that has a state
  machine and no such line; your report repeats the answers.
- **Every external input gets a hard bound** (bytes, length, count, depth) decided up front.
- **The hot path is named** and gets a criterion benchmark before it gets optimised.

## Where code goes

The rules follow each crate's role, not its name: `[package.metadata.kit] role = "domain"`
(or `adapters`, `app`, `other`) in its `Cargo.toml`. Without it, a crate named `domain`,
`adapters` or `app` has that role. A project of another shape (a library, a CLI, an engine)
names its pure core `role = "domain"` and gets the same guarantees.

| Role | Holds | Never |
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
| an index the code around it already proves in range, with no error to return | first a shape that cannot go out of range: iterators, `zip`, `chunks_exact`, `split_first`, slice patterns (`while let [b, rest @ ..] = bytes`); only then `#[expect(clippy::indexing_slicing, reason = "<the proof, in words>")]` on the smallest item that holds it |
| `x as T` | `T::from(x)`, `T::try_from(x)?`, `u64::try_from(len).unwrap_or(u64::MAX)` |
| `x as T` inside a `const fn`, where `From` cannot be called yet | first a shape with no cast: a `match` on the value, or a `const` table indexed by a value of the right type; otherwise, for a widening only, `#[expect(clippy::as_conversions, reason = "const fn: <from> to <to> is lossless")]` on that function |
| `unsafe` (a container's raw memory, FFI, SIMD) | first a safe shape: std's own containers and `MaybeUninit` helpers, a crate from `docs/rust-kit/stack.md`, a measured safe version; only where none exists, `[package.metadata.kit] unsafe = "audited"` in that crate's `Cargo.toml`, `#[expect(unsafe_code, reason = "<why no safe shape>")]` on the smallest item, and `// SAFETY: <the invariant>` on every block. The gate refuses the escape in any crate not declared audited, and runs miri on unsafe code |
| `match e { A => …, _ => … }` | name every variant; for foreign `#[non_exhaustive]` enums use `matches!(e, A \| B)` |
| `assert!`, `panic!`, `unreachable!`, `todo!` | a typed error; `const { assert!(…) }` for compile-time facts; `debug_assert!` for internal invariants |
| `let _ = fallible();` | handle it, or `if let Err(error) = … { tracing::warn!(%error, "…") }` |
| `pub` in a private module or in `app` | `pub(crate)`; only items re-exported from `lib.rs` are `pub`, and each needs a `///` line |
| `tokio::spawn` | `JoinSet::spawn` or `TaskTracker`, with a `CancellationToken` |
| unbounded channel, queue or buffer | `mpsc::channel(CAP)`, `Semaphore`, a bounded newtype |
| `std::sync::Mutex` | `parking_lot::Mutex` (never across `.await`); `tokio::sync::Mutex` only when it must be |
| a lifetime parameter on a public type in `adapters` or `app`, or a borrow held across `.await` | own the data (`String`, `Vec`, `Arc`) and `.clone()` on cold paths; borrow only inside `domain` hot paths. The gate refuses a public type with a lifetime outside `domain` unless `// kit:borrow <reason>` is directly above it |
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
  query path a `#[sqlx::test]`. The full gate then mutates the changed code of the pure
  crates (role `domain`) and fails on every change no test notices: write the test that
  catches it, with an oracle of its own (a property test that calls the function it checks
  catches nothing). `#[mutants::skip]` is an escape and is counted like `#[expect]`.
- **Existing code** (`refactor.md`): baseline first, then burn the gate's list down by category.

## Done

Done means `./gate.sh` printed `GATE PASS`. Report in ten lines or fewer: the gate's
summary line verbatim; the design locks you added, with each state machine's pattern and
the ordered test's answers that chose it; how each is proven (its proptest, Kani proof,
fuzz target); every `#[expect]` and why; every `SKIPPED` step and what it would have checked. Do not restate code that is in the diff.
If the last word was `GATE FAIL` or `GATE BLOCKED`, say so first: the work is not done.

## Merge requests

When work goes to review, a person has to be able to read it. A merge request (pull
request) that would exceed about 2,000 changed lines is split into parts of about 1,500
to 2,000 each. Join neighbouring parts while they fit in that range; ten per cent over is
still in it. A smaller part is right only where joining it to a neighbour would
overshoot. Work that fits in one merge request stays one.

- **Count** what a reviewer reads: lines added plus lines removed against the target
  branch, without generated files and without files that are only deleted. From the
  repository root:
  `git diff --shortstat --diff-filter=d <target>...HEAD -- . ':!*.lock' ':!.sqlx' ':!docs/rust-kit'`
  (`<target>` is the branch it merges into: for a later part of a chain, the part before).
- **Plan the split before writing** and build in that order, so each part is gated
  before the next begins. Cut where a part stands on its own: the design lock (types,
  state machine, their proofs and property tests), storage (migration, queries), the
  HTTP or wire layer, wiring and configuration. Tests go with the code they test.
- **Every merge request passes `./gate.sh` on its own branch.** Open them as a chain,
  each branch on top of the one before, and say in each description where it sits
  ("2 of 4") and what it builds on.
- **Dead code leaves with the part that kills it.** The template's example slice stays
  until the part that replaces its last use, so that every part builds. That part
  deletes it, in a commit of its own; deleted files do not count.
- **Never pad, never bundle.** Unrelated changes do not share a merge request to reach
  the size, and a part is not cut finer than a reviewer needs.
- **When a split is not possible, the merge request may be larger.** That covers
  mechanical changes (the scaffold, an adoption, a whole-repository format, a rename)
  and a change whose parts cannot pass the gate alone. Keep mechanical changes in
  commits of their own, and start the description with why it is not split and which
  part was written by hand. A scaffold has no parent commit to count against: count it
  against git's empty tree (`4b825dc642cb6eb9a060e54bf8d69288fbee4904`).

This governs merge requests you are asked to open. It is not a reason to open one.
