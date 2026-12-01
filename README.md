# rust-hyper-optimizer

A kit you hand to an LLM so that the Rust it writes is production-grade on the first pass:
a compile-verified workspace template, one gate command that acts as the reviewer, and
short rule pages whose code samples are themselves compiled and tested.

It is a valid Claude skill (this folder is the skill) and works with any other coding
agent through `AGENTS.md`.

## Install

Tell Claude Code:

> Install the Rust kit from https://github.com/dessvp/rust-hyper-optimizer: follow "Install" in its README.

These are the steps it runs, in order. Each is safe to run again.

1. **Prerequisites.** You need `git`, `jq` (`brew install jq`, `apt-get install jq`) and
   rustup (https://rustup.rs). Docker is optional; only the gate's Postgres step uses it.
2. **Clone** to a folder you keep. The install links to it, so do not delete or move it
   (after a move, run step 3 again):
   ```bash
   git clone https://github.com/dessvp/rust-hyper-optimizer.git ~/rust-hyper-optimizer
   ```
3. **Register it with Claude Code**: five hooks in `~/.claude/settings.json`, and nothing
   else. Existing settings are kept, with a backup. This alone changes nothing in any
   session: the kit applies only where you enable it (step 5).
   ```bash
   ~/rust-hyper-optimizer/scripts/install-claude.sh
   ```
4. **Install the gate's verification tools** at their pinned versions (cargo-deny,
   sqlx-cli, cargo-fuzz, Kani). They go into `~/.cargo/gate-tools`, so nothing installed
   globally is replaced. This takes some minutes:
   ```bash
   ~/rust-hyper-optimizer/template/gate.sh setup
   ```
5. **Enable it where you want it** ([Where it applies](#where-it-applies)): a repository,
   one folder of a monorepo, or the folder a new project will go into. This step is yours:
   Claude is refused it.
   ```bash
   ~/rust-hyper-optimizer/scripts/kit.sh enable <path>
   ```
6. **Verify.** Every line must read `ok`, the guard must answer the probe, and the enabled
   paths are listed:
   ```bash
   ~/rust-hyper-optimizer/scripts/install-claude.sh --status
   ```
7. **Start a new Claude Code session** in an enabled folder. Hooks load when a session starts.

**Update:** run `git -C ~/rust-hyper-optimizer pull`, then step 3 again. Every enabled
project brings its policy files up to the kit's at its next session.

**Uninstall:**

1. Remove everything the kit added to `~/.claude` (the hooks, with the settings restored,
   and the list of enabled paths):
   ```bash
   ~/rust-hyper-optimizer/scripts/install-claude.sh --uninstall
   ```
2. Optionally delete what the kit keeps outside `~/.claude`. Each is a cache that is
   rebuilt when needed:
   - `~/.cargo/gate-tools`: the verification tools;
   - `~/rust-hyper-optimizer`: the clone.
   - From an older version of the kit, if present: `~/.cache/rust-hyper-optimizer` and
     `~/.local/state/hydra` (the removed hydra tool's builds and indexes).
3. Projects keep their `gate.sh` and policy files and stay valid on their own: `./gate.sh`
   needs only cargo.

## Where it applies

The kit is opt-in. Its hooks do something only under the paths you enable; in every other
folder, repository and session they print nothing, block nothing and add nothing to a
prompt, as if the kit were not installed. Installing it enables nothing.

```bash
~/rust-hyper-optimizer/scripts/kit.sh enable ~/code/my-service        # a repository
~/rust-hyper-optimizer/scripts/kit.sh enable ~/work/monorepo/mcp      # one folder of a monorepo
~/rust-hyper-optimizer/scripts/kit.sh enable ~/code/tool/src/main.rs  # a single file
~/rust-hyper-optimizer/scripts/kit.sh disable ~/code/my-service       # stop applying it there
~/rust-hyper-optimizer/scripts/kit.sh list                            # where it applies now
~/rust-hyper-optimizer/scripts/kit.sh off                             # off everywhere, the list is kept
~/rust-hyper-optimizer/scripts/kit.sh on                              # back on
```

- The list is `~/.claude/rust-guard/enabled`, one absolute path per line. A directory
  covers everything below it. A path may be enabled before it exists, so you can enable
  the folder a new project will be scaffolded into.
- A change takes effect at the next tool call. The rules are given to Claude when a session
  starts, so start a new session in a folder after enabling it.
- Only you change the list: Claude's writes to it, and `kit.sh enable`, `disable`, `off`
  and `on` run by Claude, are refused. That one protection is all the hooks do outside the
  enabled paths.
- A project can be one folder of a repository that is not yours (a monorepo). Enable that
  folder: Rust elsewhere in the repository is not touched, and `new-project.sh` and
  `adopt.sh` leave the repository's git settings and hooks alone (see `ENFORCE.md`).
- **Git worktrees are covered.** An enabled path also applies to the same path in every
  linked git worktree of its repository, wherever the worktree is, so you enable a folder
  once and not per worktree. Everything else in a worktree stays untouched. The list names
  the path in the main checkout; `kit.sh enable` given a path inside a worktree stores that.
- A session opened above an enabled folder (at the top of the monorepo) is held to the
  gate and refused the same things when it works in that folder, but is not given the
  rules at its start. Open sessions in the enabled folder.

## The lean kit: what enforces what

A rule Claude only reads is a request. A rule the compiler, clippy or cargo-deny checks is
enforced, because the work fails until it is followed. So the kit is rules plus the checks
that hold Claude to them, and nothing else to install or maintain:

| Rule | Enforced by |
|---|---|
| What Rust to write: no panics, no unchecked casts or arithmetic, typed errors, no `#[allow]` | the `[lints]` table in each project's `Cargo.toml`, run by `./gate.sh` |
| "Use X, not Y" for APIs: joined tasks, bounded queues, no blocking on the runtime, HTTP clients with timeouts, compile-checked SQL, the right locks | `clippy.toml` `disallowed-methods`, `disallowed-types` and `await-holding-invalid-types`, each naming its replacement |
| Which crates: rustls only, no superseded error or CLI crates, licences, advisories | `deny.toml`, crates and versions taken from `docs/rust-kit/stack.md` |
| Architecture: what goes in `domain`, `adapters` and `app`, the state machine written down | `./gate.sh arch` |
| Format, tests, mutation testing of the domain, miri on audited `unsafe` | `./gate.sh` |
| Done means checked | the Stop hook: a turn in a gated repository under an enabled path does not end until `./gate.sh` passes |
| How a project starts | the PreToolUse hook, under an enabled path: no `cargo new` or hand-written workspace; no Rust edits in a repository that has not been adopted |
| What is the owner's | the PreToolUse hook: the policy files, `relock` and `baseline`, the kit's own files, the pre-push backstop, and the list of enabled paths |
| The idioms and the reasons behind them | `SKILL.md`, `AGENTS.md` and the `references/` pages, put in front of Claude at session start in an enabled path |
| Merge requests of about 1,500–2,000 changed lines | `AGENTS.md` and the rule given at session start (larger only when the functionality cannot be split) |

How Claude reads, searches or counts is never refused. Outside the enabled paths nothing
at all is refused or added ([Where it applies](#where-it-applies)).

**Why hydra is gone (2026-11-22).** hydra was a code-intelligence tool for Claude: an index,
a measured map of which tests reach each function, and an MCP server. Its last version was
correct where it counted. Across 9 trial repositories and sqlparser-rs (145,569 lines), an
oracle broke sampled functions and checked that hydra's test commands caught every failing
test, and found 0 misses. But each new project surfaced cases that needed fixing, and that
upkeep did not pay for itself on large projects. It stays in the git history (the
`hydra-engine` branch).

## The building blocks: crates Claude is given

Claude does not choose crates from memory. Every project carries `docs/rust-kit/stack.md`,
where each line below was resolved and compiled together under the kit's lints on the pinned
toolchain, with the versions and feature sets to copy. `AGENTS.md` makes it the source: never
from memory, never hand-rolled. `deny.toml` holds the line on the rest (rustls only, licences,
advisories, superseded crates banned).

| Need | Crate (version) | Why this one |
|---|---|---|
| Async runtime, structured tasks | `tokio` 1.54, `tokio-util` 0.7.20, `futures-util` 0.3.34 | `JoinSet`, `TaskTracker`, `CancellationToken`: every task joined and cancellable |
| CPU parallelism | `rayon` 1.12 | work over ~100µs leaves the async runtime |
| HTTP server and middleware | `axum` 0.8.9, `hyper` 1.12, `hyper-util` 0.1.21, `tower` 0.5.3, `tower-http` 0.7.1 | limits, timeouts and the fixed middleware order of `http.md` |
| gRPC | `tonic` 0.14.9, `tonic-prost` 0.14.9, `prost` 0.14.6 | generated code kept out of the strict lints |
| HTTP client, retry, rate limits | `reqwest` 0.13.5 on `rustls` 0.23, `backon` 1.6, `governor` 0.10.4 | one shared client with timeouts; retries with backoff; GCRA limits, no counter maps |
| Serialization, buffers, zero copy | `serde` 1.0, `serde_json` 1.0, `sonic-rs` 0.5.12, `bytes` 1.12, `rkyv` 0.8.18 | SIMD JSON on hot paths; zero-copy buffers and internal messages |
| SQL | `sqlx` 0.9.1 | queries checked against the schema at compile time |
| Lock-free and fast data | `crossbeam-channel` 0.5.17, `crossbeam-queue` 0.3.14, `crossbeam-utils` 0.8.23, `dashmap` 6.2, `parking_lot` 0.13, `arc-swap` 1.9, `smallvec` 1.16, `bumpalo` 3.20, `foldhash` 0.2 | bounded queues, padded per-core counters, short locks, read-mostly swaps, no per-call allocation, fast hashing of trusted keys |
| Errors, validation, builders | `thiserror` 2.0, `nutype` 0.8, `bon` 3.10 | typed errors; invalid values unrepresentable; builders checked at compile time |
| Security and crypto | `secrecy` 0.10, `zeroize` 1.9, `subtle` 2.6, `ring` 0.17.14, `argon2` 0.6 | secrets never logged, wiped and compared in constant time; vetted primitives; slow password hashing |
| Observability | `tracing` 0.1.44, `tracing-subscriber` 0.3.23, `metrics` 0.24, `metrics-exporter-prometheus` 0.18 | structured logs and bounded-label metrics, no `println!` |
| Allocator (one) | `mimalloc` 0.1.52 or `tikv-jemallocator` 0.7 | the system allocator falls behind under load |
| Config, ids, time, money | `clap` 4.6, `uuid` 1.29, `jiff` 1.0, `rust_decimal` 1.43 | no `f64` for money; the clock injected, never read inside the domain |
| State machines | `lifecycle!` (vendored in `crates/lifecycle`) | a state table in; a total machine, its tests and its Kani proof out |
| Verification (dev) | `proptest` 1.12, `criterion` 0.8, `loom` 0.7.3 | properties over arbitrary sequences, measured hot paths, every interleaving of lock-free code |

## How the code is checked and proven

`./gate.sh` runs every step below, and `GATE PASS` means all of them passed. The tools are
pinned: rustc 1.99.1 with clippy and rustfmt from `rust-toolchain.toml`; cargo-deny 0.20.2,
sqlx-cli 0.9.1, cargo-fuzz 0.13.2, Kani 0.68.0, cargo-mutants 27.1.0, cargo-machete 0.10.1,
cargo-nextest 0.9.152, cargo-hack 0.6.46, cargo-semver-checks 0.51.0 and cargo-llvm-cov 0.9.2
are installed by
`./gate.sh setup` into `~/.cargo/gate-tools`; fuzzing, miri and the lowest-versions
resolution run on nightly-2026-08-21.

| Step | What it proves |
|---|---|
| policy | the lints, `clippy.toml`, `deny.toml`, the toolchain and the gate itself are exactly as locked |
| arch | each crate keeps to its role; a domain state machine names its pattern and why; a hand-written `transition` has a Kani proof; only crates declared audited lower `unsafe_code`; lock-free code (a compare-and-swap: `compare_exchange`, `fetch_update`) has a loom model test |
| deps | every declared dependency is used: none unused in a crate, none in `[workspace.dependencies]` that no crate inherits |
| lint | clippy at the kit's levels: no panics, casts, unchecked arithmetic or `#[allow]`; every banned API named with its replacement (an adopted repository burns a ratchet down instead) |
| test | unit, property, HTTP and race tests through cargo-nextest (a process per test), and doc tests through `cargo test --doc`; the count in `test ok(N)` is the tests nextest passed, each criterion benchmark included (run once as a smoke test, as `cargo test` also does without counting it) |
| db | every query path against a real Postgres 17, and `.sqlx` refreshed from the live schema |
| deny | licences, security advisories, banned and duplicate-source crates |
| doc | the API docs build with warnings denied: broken or private intra-doc links, malformed code blocks, invalid HTML in docs |
| features | every combination of a crate's features builds (cargo-hack powerset, up to three at once); `features none(no crate has features)` otherwise |
| semver | a crate that may be published keeps its public API against the merge-base with the default branch (cargo-semver-checks); `semver none(skipped: nothing published)` otherwise |
| minver | a crate that may be published builds with the lowest dependency versions it declares; `minver none(skipped: nothing published)` otherwise |
| loom | every loom model test (tests whose path contains `loom`), under `--cfg loom` |
| kani | every `#[kani::proof]`: a transition holds its invariant for every state and event, not a sample |
| fuzz | every fuzz target, briefly: parsers and machines never panic on hostile bytes |
| miri | undefined behaviour in audited `unsafe` code |
| bench | every benchmark builds; Claude reports the before and after numbers for a hot path |
| mutants | the domain crates' changed code is mutated, and every mutation must make a test fail (a change with nothing to mutate, such as doc lines only, is `mutants none(no mutable change …)`; mutants of which none is caught fail). "Changed" is everything since the checkout parted from the default branch (`GATE_BASE` to name another), and only inside the project's folder; `./gate.sh mutants-scope` lists it without building |
| fmt | formatting |

`./gate.sh coverage` prints line coverage (cargo-llvm-cov over nextest). It is a report: no
threshold, no stamp, no effect on `GATE PASS`; mutation testing is what judges the tests.

**How a state machine is chosen.** Claude answers the five questions of
`docs/rust-kit/design-locks.md` in order and stops at the first yes. Is the state stored,
shared, or does it cross a request or task (then a runtime value)? Do the events carry no
data (a `lifecycle!` table) or does data decide the next state (a payload-free enum with one
total `transition`)? Raw bytes at a high rate (a flat transition table)? A linear flow with
one owner (a typestate)? Linear outside, dynamic inside (a typestate around a runtime
machine)? It writes the answers in the domain crate as `//! Machine: <pattern> because
<question: fact>`, and repeats them in its report. The gate refuses a state machine without
that line.

**How a state machine is proven.**

- **Compile time:** a typestate makes an illegal move a compile error; `bon` builders refuse
  a missing field.
- **Kani:** the transition holds its invariants for all inputs. `lifecycle!` writes this
  proof; a hand-written `transition` carries its own, or the gate refuses it.
- **proptest:** arbitrary sequences of events keep every invariant.
- **Fuzzing:** a machine fed by bytes never panics on hostile input.
- **Mutation testing:** proves those tests have teeth.
- **miri:** covers any `unsafe` inside.

`AGENTS.md` makes each of these owed when its case applies; Claude decides which apply and
writes them with the change, not when asked.

## Use it

**Once per machine: register the hooks,** which turn the workflow from a request into a
rule (details and limits in `ENFORCE.md`). **Then enable it** for each repository or folder
it should apply to; it applies nowhere else:

```bash
scripts/install-claude.sh
scripts/kit.sh enable <path>
```

**Once per machine: install the verification tools** at the pinned versions (cargo-deny,
sqlx-cli, cargo-fuzz, Kani). They go into `~/.cargo/gate-tools`, a directory only the
gate uses, so nothing you have installed globally is replaced. Without them the gate still
runs, and reports those steps as `SKIPPED`.

```bash
template/gate.sh setup
```

**Then just ask, in a session opened in an enabled folder.** There is nothing to remember:
a Rust request is routed to the skill, a new project is scaffolded from the template, an
existing repository is adopted before it is changed, and a turn does not end while changed
code is unverified. Ready-to-paste prompts for every kind of task are under [Prompts](#prompts).

> Build a Rust `<service / tool / library>` in `<dir>`: `<what it should do>`.

> In the Rust repository `<repo>`: `<harden / refactor / optimise what>`.

Without the hooks, or in a folder that is not enabled (another agent, a chat without
tools), name the skill explicitly:
"Use the skill in `<path to this folder>` (read `SKILL.md` first)…".

Or run the scripts yourself:

```bash
scripts/new-project.sh ~/code/my-service                 # HTTP service with Postgres
scripts/new-project.sh ~/code/my-api --no-pg             # HTTP service, in memory
scripts/new-project.sh ~/code/my-lib --kind lib          # the pure core only
scripts/new-project.sh ~/code/my-tool --kind cli         # command-line tool
scripts/new-project.sh ~/code/my-worker --kind worker    # tokio worker, bounded queues
scripts/new-project.sh ~/code/my-engine --kind engine    # low-latency engine, one writer
scripts/adopt.sh ~/code/existing-repo                    # gate + lint ratchet, nothing overwritten
scripts/update-project.sh ~/code/older-project      # rules and pages from the current kit
```

Inside a project the only command that matters is `./gate.sh`. `GATE PASS` means done.

## Prompts

Copy a block, fill in the `<...>` parts, paste it. The wording is otherwise free: the hooks
route the work and each project's `AGENTS.md` carries the rules. What saves turns is
stating up front the facts the design is built on, and that is what the fields below are:
the entities and their rules, the lifecycle, the limits on input, the hot path, the
storage. A field you leave out is one Claude has to guess or ask about.

Open the session in the right folder: where your projects live for a new project (never
the kit folder), the project itself for everything else. That folder has to be enabled
(`scripts/kit.sh enable <path>`) for the hooks to apply.

If the hooks are not installed or the folder is not enabled (`scripts/install-claude.sh
--status` shows both), or the agent is not Claude Code, put this line first when you start or adopt a project. A
project that already has `gate.sh` carries its own rules and does not need it:

```text
Use the skill in <path to the rust-hyper-optimizer folder>: read SKILL.md first.
```

[New project](#start-a-new-project) · [Add to a project](#add-to-a-project) ·
[Fix](#fix-something) · [Harden and verify](#harden-and-verify) ·
[Make it faster](#make-it-faster) · [Existing code](#bring-existing-code-under-the-gate) ·
[Review](#send-work-for-review) · [Dependencies](#dependencies-and-upkeep) ·
[Questions](#ask-without-changing-anything) · [The kit itself](#change-the-kit-itself)

### Start a new project

Every project gets the same proven core: the `domain` crate with its design lock, the
`lifecycle!` brick, the gate, the policy, proofs, fuzzing, benchmarks and mutation testing.
On top of it comes one face per kind, chosen with `new-project.sh --kind`: `service` (HTTP,
with or without Postgres), `lib`, `cli`, `worker` or `engine`. Each kind is scaffolded and
gated by the self-test. Optional pieces come as bricks that Claude adds when the project
needs them ([Bricks](#bricks)): an entity's lifecycle over HTTP, and the same over gRPC. Keep the word "Rust" in the request: outside a Rust repository it is what
the hook looks for. Without it Claude is still refused at its first hand-written
`Cargo.toml`, one wasted step later.

**HTTP API with Postgres**

```text
Build a Rust HTTP API in ~/code/<name>: <what it does, in one sentence>.
Entities and their rules: <each entity, its fields, what makes a value valid>.
Lifecycle: <the states, and which events move between them>.
Endpoints: <method and path of each operation>.
Limits on input: <maximum sizes, lengths and counts>.
Hot path: <the operation that must be fast>.
Storage: Postgres.
```

**HTTP service without a database**

```text
Build a Rust HTTP service in ~/code/<name>: <what it does, in one sentence>.
Entities and their rules: <each entity, its fields, what makes a value valid>.
Endpoints: <method and path of each operation>.
Limits on input: <maximum sizes, lengths and counts>.
Hot path: <the operation that must be fast>.
Storage: none; state lives in memory.
```

**Background worker or queue consumer**

```text
Build a Rust worker in ~/code/<name> that takes <what> from <where> and <does what>.
Delivery: <at least once, made safe by an idempotency key / at most once>.
On failure: <how often to retry, with what backoff, and where a poisoned item goes>.
Limits: <maximum item size, how many at once, queue depth>.
Hot path: <the per-item work>.
Storage: <Postgres / none>.
```

**Command-line tool**

```text
Build a Rust command-line tool in ~/code/<name>: <what it does, in one sentence>.
Commands and flags: <each one and what it does>.
Input: <files or stdin, the format, the maximum size>.
Output: <the format on stdout, what goes to stderr, the exit codes>.
Hot path: <the part that must be fast, or none>.
Storage: none.
```

**Library crate**

```text
Build a Rust library in ~/code/<name>: <what it provides, in one sentence>.
Public API: <the types and functions a caller gets>.
Invariants: <what must always hold>.
Limits on input: <maximum sizes, lengths and counts>.
Hot path: <the operation that must be fast>.
Pure logic only: no I/O and no async runtime.
```

**gRPC service**

```text
Build a Rust gRPC service in ~/code/<name>: <what it does, in one sentence>.
Services and methods: <request and response of each; which ones stream>.
Entities and their rules: <each entity, its fields, what makes a value valid>.
Limits on input: <maximum message size, stream length, deadline>.
Hot path: <the method that must be fast>.
Storage: <Postgres / none>.
```

**Low-latency engine or bot**

```text
Build a Rust <matching engine / market-data handler / trading bot> in ~/code/<name>:
<what it does, in one sentence>.
Messages in: <the source, the wire format, the maximum size, the peak rate>.
Messages out: <the destination and the wire format>.
State and its invariants: <what is held in memory and what must always hold>.
Lifecycle: <the states of an order, session or position, and what moves between them>.
Hot path: <the operation>, with a latency budget of <p99 target>.
Threading: <single writer / one shard per core>.
Persistence: <none / a journal / Postgres, off the hot path>.
```

**Port from another language**

```text
Port <component> at <path> from <language> to a new Rust project in ~/code/<name>.
Keep the behaviour identical: first capture test cases from the original (inputs and its
outputs), then make the Rust version pass them.
Limits on input: <maximum sizes, lengths and counts>.
Hot path: <the operation that must be fast>.
Storage: <Postgres / none>.
```

Filled in, this is the level of detail that works. It is the kit's own evaluation task
with the limits and the hot path added:

```text
Build a Rust HTTP API in ~/code/intents: a payment-intent API.
Entities and their rules: an intent has an id (a UUID chosen by the client, which is also
the idempotency key), an amount in minor units (1 to 100,000,000), a currency (exactly
three upper-case ASCII letters) and a state.
Lifecycle: requires_confirmation → processing → succeeded or failed. Cancel is allowed
only from requires_confirmation and leads to canceled. succeeded, failed and canceled are
terminal. Every other transition is rejected with a 409.
Endpoints: POST /intents (repeating an id returns the existing intent),
POST /intents/{id}/confirm, POST /intents/{id}/settle with an outcome of succeeded or
failed, POST /intents/{id}/cancel, GET /intents/{id}. Every request carries an API key.
Limits on input: bodies up to 4 KiB.
Hot path: confirm.
Storage: Postgres. A transition must be atomic under concurrent requests.
```

### Add to a project

Open the session in the project.

**A feature**

```text
Add <feature>.
Rules it must keep: <what must always hold>.
Limits on input: <maximum sizes, lengths and counts>.
```

**An endpoint**

```text
Add <METHOD /path>: <what it does>.
Request: <the fields and what makes each valid>. Response: <the fields>.
Errors: <which failure maps to which status code>.
Authenticated: <yes / no>.
```

**An entity with a lifecycle**

```text
Add <entity>: <its fields and what makes each valid>.
Lifecycle: <the states, the events, and which transitions are legal>.
Reject every other transition.
```

**A database change**

```text
Add <a column / a table / an index> for <purpose>, with the migration and the queries
that use it.
Existing rows: <how they are filled, or that there are none>.
Size to plan for: <rows in the largest table it touches>.
```

**A call to another service**

```text
Call <service> at <base URL> to <do what>.
Timeout: <duration>. Retries: <which errors, how many times, what backoff>.
If it stays down: <fail the request / degrade to what>.
```

**A background job**

```text
Add a job that <does what> <every interval / on which event>.
Concurrency: <one at a time / up to N>. If a run fails or overruns: <what happens>.
It must stop cleanly on shutdown.
```

**Authentication**

```text
Require <an API key / a bearer token> on <which routes>. Keys are stored <where>.
A missing or wrong key is a 401 with the JSON error body.
```

**Rate limiting**

```text
Rate-limit <which routes> to <N per second> per <API key / client address>.
Over the limit: 429 with a Retry-After header.
```

**A binary message format**

```text
Add a binary wire format for <which messages> between <sender> and <receiver>.
Largest frame: <bytes>. The peer is <trusted / untrusted>.
Versioning: <how old and new peers coexist>.
```

**Configuration and telemetry**

```text
Add a configuration option <name> (<type, allowed range, default>) that controls <what>.
```

```text
Add a metric for <what>, labelled by <a small fixed set of values>.
```

### Fix something

**A bug**

```text
Bug: <what happens> when <input or sequence of steps>. Expected: <what should happen>.
Reproduce it in a failing test first, then fix the cause. Change nothing else.
```

**An error from production**

```text
This came from production: <paste the log line, error or panic message>.
Find the cause, pin it with a test, fix it, and tell me whether other call sites have the
same flaw.
```

**A flaky test**

```text
<test name> fails now and then. Find the race or the timing assumption behind it and fix
the cause, not the test. Then run it 20 times.
```

**A red gate, locally or in CI**

```text
The gate is red. Make it pass without weakening it, and tell me what was wrong.
```

```text
CI failed on <branch or pull request> with this output: <paste it>. Fix it.
```

### Harden and verify

**Panic paths**

```text
Remove every panic path from <crate or module>: nothing that can unwrap, index or slice
its way into a crash. Each one becomes a typed error or a type that makes the failure
impossible. Keep the behaviour for valid input.
```

**Numbers**

```text
Eliminate `as` casts and unchecked arithmetic in <crate or module>. For each fix, say
whether overflow is now an error, saturates or wraps, and why.
```

**Input limits**

```text
List every external input of <crate> (requests, files, environment, database rows,
messages from peers) with the bound it has today. Then give each unbounded one a hard
limit that is enforced before anything is allocated or looped over.
```

**Missing tests and proofs**

```text
Add the verification <module> owes under docs/rust-kit/verification.md: a property test
for each invariant, a Kani proof for each transition function, a fuzz target for each
parser of untrusted bytes, a database test for each query path. Report what was missing.
```

**An audit of what the gate cannot check**

```text
Audit <crate> against docs/rust-kit/async.md, sql.md and security.md. List every
violation with its file and line, worst first. Change nothing yet.
```

```text
Fix the findings of that audit, one category at a time, with the gate green after each.
```

**One hostile input**

```text
Treat <endpoint / parser / file format> as hostile input. Show what an attacker controls
and what each value can reach, then fix whatever is unbounded, unvalidated or logged.
```

### Make it faster

**One function**

```text
Make <function> faster without changing behaviour. Benchmark first, one change at a time,
keep only what the benchmark wins, and report the numbers before and after.
```

**Where the time goes**

```text
Benchmark <operation> end to end and show where the time goes. Change nothing yet:
propose the three changes most likely to pay, with the reason for each.
```

**A clean hot path**

```text
Remove allocations, clones, locks and dynamic dispatch from the hot path of <operation>.
Benchmark before and after, and keep only what wins.
```

**A target to hit**

```text
<Operation> must sustain <N per second> with a p99 under <duration> on <hardware>.
Build the benchmark that measures exactly that, report today's numbers, then close the
gap one measured change at a time.
```

**Contention**

```text
<Structure> is shared between threads on the hot path. Measure the contention, then fix
it (padding, sharding or single ownership) and show the benchmark before and after.
```

### Bring existing code under the gate

Open the session in the repository with your work committed; adoption refuses a dirty
tree. Use one prompt per session, in this order. The lint ratchet only lets the problem
count fall, so every step can be merged by itself.

**1. Adopt**

```text
Adopt this repository under the Rust gate. Commit the adoption and the first formatting
pass as two separate commits. Change no behaviour.
```

**2. Pin today's behaviour**

```text
Add characterisation tests for the public entry points of <crate>: representative inputs
and today's outputs. Record a benchmark baseline for <hot function>. Change no behaviour.
```

**3. Burn the list down, one category per session**

```text
Show the lint histogram, then clear the compile errors and the unused dependencies.
```

```text
Remove the `unsafe` code in <crate>, or tell me what would have to be quarantined and why.
```

```text
Remove every panic path from <crate>. Keep the behaviour for valid input.
```

```text
Eliminate `as` casts and unchecked arithmetic in <crate>.
```

```text
Replace the banned APIs in <crate>: unbounded channels, bare spawns, std locks and
unchecked SQL.
```

```text
Document the public API of <crate>, then clear the remaining lints. What is left on the
ratchet?
```

**4. Give the rules types**

```text
Find the values in <module> that have a rule (non-empty, positive, bounded, one of a set)
and give each a type at the boundary where it enters.
```

**5. Move code to the boundaries**

```text
Move the pure logic of <module> into a domain crate, one module at a time, with the tests
green after each move.
```

**6. Optimise**, with the prompts under [Make it faster](#make-it-faster).

**A small crate, in one go**

```text
This crate was written in a hurry and can panic in several places. Harden it so it is safe
to run in production: no panics on bad input, typed errors, and nothing a reviewer would
send back. Keep the behaviour for valid input.
```

### Send work for review

Merge requests are kept to a size a person can read. Work larger than about 2,000 changed
lines is split into merge requests (pull requests on GitHub) of about 1,500 to 2,000
lines each, and every one passes the gate on its own branch. Neighbouring parts are
joined while they fit in that range (ten per cent over still counts), so a part is
smaller only where joining it would overshoot. Work that fits in one merge request stays
one. Lock files, `.sqlx/`, the copied reference pages and files that are only deleted do
not count. A change that cannot be split may be larger, with the reason at the top of its
description.

The rule is in each project's `AGENTS.md` under "Merge requests", so these prompts do not
have to repeat it. It is an instruction, not a hook: nothing blocks a larger merge request.

**Plan the split before the work starts**

```text
Build <feature> for review as merge requests. Before writing code, show me the planned
split: what each merge request contains, roughly how many lines, and the order. Wait for
my go-ahead.
```

**Open merge requests for finished work**

```text
Open merge requests for the work on this branch against <target branch>, split for
review. If a part cannot be split, say why at the top of its description.
```

**A branch that grew too large**

```text
This branch is too large to review. Count it against <target branch> the way AGENTS.md
counts, propose a split into merge requests, and wait for my answer.
```

**An adopted repository**

```text
Send the lint burn-down for review as a chain of merge requests: one lint or one module
at a time, each within the size rule.
```

A project created before kit 2026.11.21 does not carry the rule yet
(`docs/rust-kit/VERSION` in the project shows its kit version). Bring it up to date from
the kit folder:

```bash
scripts/update-project.sh ~/code/<project>
```

It replaces the project's `AGENTS.md` and `docs/rust-kit/` with the kit's current ones and
touches neither code nor the gate's policy. An `AGENTS.md` you have edited is kept, with
the kit's version next to it as `AGENTS.md.kit` to merge. Add `--check` to only see what
is out of date.

### Dependencies and upkeep

**A new dependency**

```text
We need <capability>. Take the crate from docs/rust-kit/stack.md. If nothing there fits,
propose one with its licence, how well it is maintained and the features to enable, and
wait for my answer.
```

**A routine update**

```text
Update the dependencies with cargo update, run the gate, and report which crates moved
and anything that had to change in our code.
```

**An advisory or a yanked crate**

```text
The gate is red on the supply-chain step: <paste its lines>. Update the affected crates
and rerun. If no fixed version exists, stop and give me the options.
Leave deny.toml alone.
```

**A new major version**

```text
Move <crate> from <old version> to <new version>. Read its changelog first and list what
breaks for us, then migrate and bring docs/rust-kit/stack.md in line.
```

**A new Rust toolchain.** The pin is policy, so you change it and Claude does the rest:

```text
I changed rust-toolchain.toml to <version> and ran ./gate.sh relock. Fix whatever the gate
reports now.
```

**A project made with an older kit**

```text
Bring this project's rules and reference pages up to the current kit: run
<path to the kit>/scripts/update-project.sh on it, and tell me what it replaced and what
it kept. If it left an AGENTS.md.kit, show me the differences before merging anything.
```

### Ask without changing anything

```text
Is this repository verified?
```

```text
What is left on the lint ratchet?
```

```text
List every #[expect] in the workspace with its reason. Which could be removed now?
```

```text
Which gate steps were skipped on this machine, and what would each have checked?
```

```text
Explain the design locks of <module>: which invalid states can no longer be written, and
which rules still rest on tests?
```

```text
Summarise this branch for a release note: the behaviour that changed, the gate's summary
line, and anything still unverified.
```

When Claude stops and says it cannot go on:

```text
The gate is blocked. What exactly do you need from me?
```

```text
A hook denied that. What does it protect, and what would I have to do to allow it?
```

### Change the kit itself

Open the session in the kit folder. From a session in an enabled path its files cannot be
edited.

```text
Bring the pins up to date: the latest stable Rust, cargo update in the template, newer
versions in the stack catalog and of the gate's tools. Relock the template, run
scripts/selftest.sh --full, and report what moved and what had to change.
```

```text
Add <lint / ban / rule> to the template. Show which template code it flags, fix that,
relock the template and run the self-test.
```

```text
Add a pattern for <topic> to references/<page>.md, with a code sample the self-test
compiles and a test that exercises it.
```

## The lifecycle brick

The largest single saving in what the model writes is the state machine. In the payment
trial, two small lifecycles (an intent and a refund) took about 450 of the 880 lines in
their two files, counting the enums, the transition functions, the proofs and the tests
(a rough count by section, not an exact one). `bricks/lifecycle` replaces all of that with
a table the model writes in about 25 lines:

```rust
lifecycle::lifecycle! {
    /// Where a job is.
    pub enum JobState { /// Waiting. Queued, /// Running. Running, /// Done. Done, /// Gave up. Failed }
    /// What can happen to a job.
    pub enum JobEvent { /// Pick up. Start, /// Finish. Finish, /// Fail. Fail }
    initial Queued;
    transitions { Queued + Start => Running, Running + Finish => Done, Running + Fail => Failed }
    terminal [Done, Failed];
    tests job_table_tests;
}
```

It is a macro with no dependencies. The table is one array with a cell for every state and
event pair, so the machine is total by construction, has no wildcard, and a move is two
array reads. A duplicate transition, a terminal state with a way out, a state with no way out
that is not terminal and a state nothing reaches are all compile errors (each is tested, with
the message it must give). The macro writes its own tests (the table against the list it was
built from in both directions, terminal states absorbing, every event sequence up to length
four) and a Kani proof, which the gate now runs for any crate that uses it. It was checked
under the template's own lints as a downstream crate, and every new project carries it as
`crates/lifecycle`. It covers events without data; an event whose data decides the next state
still uses the hand-written pattern. It also generates the wire names: `snake_case` names
(`name()`, `from_name()`), storage codes (`code()`, `from_code()`), `allowed()`, and the
`Machine` / `Event` traits. Two variants with the same wire name are a compile error.
Not done: converting the template's own order example (its events carry quantities).

## Bricks

A brick is optional code proven in the kit. Nothing scaffolds it: Claude adds one when the
project needs it, with `scripts/add-brick.sh <brick> <repo>` (`--list` names them). The
script copies the files, wires the module and the dependencies at the pins of `stack.md`,
and prints what is left to do. Running it twice changes nothing. A file that differs from
the brick's is kept, and the brick's version is written beside it as `.kit`. The self-test
adds each brick to a fresh service and runs the gate on it.

| Brick | What it gives | What the project still writes |
|---|---|---|
| `http-lifecycle` | `lifecycle_routes` / `transition_routes`. `GET {base}/lifecycle`, `GET {base}/{id}/events` and `POST {base}/{id}/events/{event}`, with `404`/`409` messages that name the valid events. Tests walk every state and event pair over the real auth middleware | `Lifecycle` + `Transitions` for the entity's store (one transaction per fire), and one `.merge()` |
| `grpc` | `proto/lifecycle/v1/lifecycle.proto`, its generated `proto` crate (committed, so no `protoc` at build time), and `adapters::grpc::serve`, which has a timeout, a per-connection limit, a message cap, keepalive and graceful shutdown. Tests drive every state and event over a real socket and send an oversized message | the same two ports, and the listener in `app`. **The owner** puts `proto` in `LINT_EXEMPT` in `gate.sh` and runs `./gate.sh relock`: generated code cannot meet the workspace lints |

These remove the next-biggest share of hand-written code after the state machine itself:
about 200 lines of handlers per entity in the payment trial, plus their tests.

## Design rules the gate refuses to skip

Two rules are checked by the gate itself, so a project cannot pass without them
(`./gate.sh arch` runs just these and the policy check, in 0.15 s, with no build).

- **The machine is chosen and written down.** A domain crate that has a state machine
  (`lifecycle!`, a typestate marker or a `#[repr(u8)]` enum) must say
  `//! Machine: <pattern> because <reason>` in its docs. `references/design-locks.md` gives the
  ordered test for choosing: stored, shared or crossing a request means a runtime enum (a
  `lifecycle!` table when the events carry no data); raw bytes at rate means a flat table; one
  owner inside one function or task means a typestate; and a typestate is never kept in shared
  state, a row or a request. The gate checks that the line exists, not that the reasoning is right.
- **Adapters and the app own their data.** A public struct, enum, trait or type alias there has no
  lifetime parameter unless `// kit:borrow <reason>` sits directly above it. The `domain` crate
  may borrow, because that is where the hot paths are.

Both rules follow a crate's **role**, not its name: `[package.metadata.kit] role = "domain"`
(or `adapters`, `app`, `other`) in its `Cargo.toml`, and a crate named `domain`, `adapters` or
`app` without one has that role. A library's pure core called `matching-core` is held to the
domain rules as soon as it says so.

`scripts/test-rules.sh` runs the gate on a scaffold, clean and broken in 14 ways, and it must
pass and fail exactly when it should. The gate also refuses the same code on a full run.
A fifteenth check makes a publishable crate with no license and confirms the gate's
supply-chain failure names the fix.

## A faster full gate

Nothing was dropped to make it faster. The supply-chain, Kani, fuzz, Miri, mutation and
benchmark-build steps do not depend on each other, so they now run side by side (the
benchmark build in a build directory of its own, because cargo locks one), and their output
and the summary line are merged in the old order. The gate also prints seconds per phase, so
the slow part is never a guess. On the same warm scaffold and the same kind of one-line
change, the old gate took 36 seconds and the new one 22; what is left is the longest of the
parallel steps (the 10-second fuzz run, the 16-second benchmark build). Cold, a new
project's first full gate takes about a minute. Measured on one machine (10 cores).

## What is in the folder

| Path | What it is |
|---|---|
| `SKILL.md` | Entry point for the agent: how to start, which page to read when |
| `ENFORCE.md` | How Claude is made to follow the workflow: the hooks, what each one blocks, your controls, the limits |
| `hooks/rust-guard.sh` | The guard the four Claude Code hooks run. A copy travels with every project in `.claude/hooks/` |
| `template/` | The workspace that gets copied: `domain` / `adapters` / `app`, lints, profiles, `gate.sh`, `AGENTS.md`, the agent hooks, the pre-push hook (`.githooks/`), a bounded HTTP server loop, and one worked slice (orders) with property tests, a Kani proof, a fuzz target, a benchmark, socket-level tests and Postgres tests including a race test |
| `template/faces/` | The front ends of the other kinds, each replacing `adapters` and `app` over the same core: `cli`, `worker`, `engine` (`lib` keeps the core only) |
| `references/` | Ten short pages (stack, design locks, async, HTTP, SQL, wire, security, performance, verification, refactoring). Copied into each project as `docs/rust-kit/` |
| `bricks/lifecycle` | The `lifecycle!` macro: a state table in, a total machine, its wire names, codes, tests and proof out, plus the ports `Lifecycle` / `Transitions`. Vendored into every new project as `crates/lifecycle` |
| `bricks/http-lifecycle`, `bricks/grpc` | Optional bricks: an entity's lifecycle over HTTP, and over gRPC |
| `scripts/add-brick.sh` | Add a brick to a gated project (`--list`) |
| `scripts/new-project.sh` | Scaffold a project from the template, of one kind (`--kind service|lib|cli|worker|engine`) |
| `scripts/adopt.sh` | Put an existing repository under the gate, with a ratchet |
| `scripts/update-project.sh` | Bring an existing project's rules (`AGENTS.md`) and reference pages up to this kit. Never its code or the gate's policy; `--check` only reports |
| `scripts/eject.sh` | Take the kit out of a project before it is merged where the kit does not go: lists what it would remove, `--apply` does it. The owner's command |
| `scripts/install-claude.sh` | Register the five hooks in `~/.claude/settings.json` (`--status`, `--uninstall`). Enables nothing by itself |
| `scripts/kit.sh` | Where the kit applies: `enable <path>`, `disable <path>`, `list`, `off`, `on`. The owner's commands |
| `scripts/test-enforcement.sh` | The checks of the hooks, the installer and the gate's bookkeeping, run in a sandbox |
| `scripts/test-backstop.sh` | 12 checks of the pre-push hook against a real bare remote |
| `scripts/test-rules.sh` | 18 checks that the gate's design rules hold on a scaffold, clean and broken |
| `scripts/test-update.sh` | The checks of the updater, in a sandbox with a kit history of its own |
| `scripts/test-eject.sh` | The checks of `eject.sh`: a scaffold, a folder of a larger repository, an adopted crate |
| `scripts/selftest.sh` | Proves the kit itself: runs every test suite, scaffolds the service with and without Postgres and every other kind, checks each is formatted as scaffolded, runs their gates, compiles and runs every code block in `references/` against every pin in the stack |
| `evals/` | Three test prompts with pass criteria (new service; harden a sloppy crate; build a feature as merge requests), in the layout `claude plugin eval` reads. Each run is a real, billed agent session |

## How it gets "write once"

- **Boilerplate is copied, not generated.** Config, middleware stack, shutdown, telemetry,
  CI: zero output tokens, zero drift.
- **Rules are mechanised.** Lints, `clippy.toml` bans, `deny.toml`, cargo's own lints and
  the gate's architecture check enforce what used to be prose. The agent cannot forget a
  rule the compiler rejects.
- **The workflow is enforced, not requested.** Claude Code hooks refuse hand-written
  workspaces and edits to ungated Rust, and hold a turn open while changed code has not
  passed the full gate. See `ENFORCE.md`.
- **The gate cannot be quietly weakened.** It checksums the lint tables, profiles,
  toolchain pin, `clippy.toml`, `deny.toml` and itself. An edit fails the gate until the
  owner runs `./gate.sh relock`. `#[allow]` is a lint error; every `#[expect]` is counted
  and printed.
- **Feedback is complete and compact.** One run lists every problem in the workspace, one
  line each with the fix when clippy knows it; mechanical fixes are applied automatically;
  formatting happens only once everything is green, so files are not rewritten mid-edit.
- **APIs are current.** Versions and feature flags come from a catalog that is compiled
  on every self-test, not from the model's memory.

## What changed from the original spec, and why

Your lint levels and release profile are kept exactly as written. Everything else that
differs is listed here.

| Original | Now | Why |
|---|---|---|
| Five mandatory response sections | Files on disk plus a report of ten lines or fewer | The largest token cost in the old spec; the gate output is the evidence |
| "Mode A / Mode B" prose | `new-project.sh` / `adopt.sh` + `refactor.md` | Deterministic start in one command |
| All rules as MUST / NEVER prose | Prose only for what tools cannot check | A lint is followed 100% of the time and costs no context |
| Lints apply to tests as written | Panic/cast/arithmetic family relaxed for tests, benches, examples (and only there) | As written, any test containing `unwrap()` or `as` fails `clippy --all-targets -D warnings` |
| Four cast lints | Those four plus `as_conversions` | The spec says "zero `as` casts"; the four lints miss cases such as `usize as u64` |
| — | Added: `unreachable`, `string_slice`, `panic_in_result_fn`, `unwrap_in_result`, `exit`, `allow_attributes`(+`_without_reason`), `let_underscore_must_use`, `undocumented_unsafe_blocks`, `clone_on_ref_ptr`, `pedantic` (three noisy lints allowed), three perf lints | Close the remaining panic paths, make escapes explicit, and catch what a reviewer would |
| — | Unused dependencies, unused workspace dependencies, lint inheritance | Cargo's own lints for these start at Cargo 1.100, and the pin is 1.99.1 (the version the team's pipelines run). Until the pin moves, the gate holds them itself: its `deps` step (cargo-machete for a crate's dependencies, a manifest check for the workspace's) and the `arch` step (lint inheritance). The `[workspace.lints.cargo]` table stays in `Cargo.toml` for that day; Cargo 1.99 prints "unused manifest key" for it |
| `cargo audit && cargo deny check` | `cargo deny check` | cargo-deny checks the same advisory database plus bans, licenses and sources |
| `RUSTFLAGS="-C target-cpu=native"` | `x86-64-v3` per target in `.cargo/config.toml` | `native` produces binaries that crash on any older CPU in the fleet |
| "Order struct fields largest to smallest" | Compile-time size assertions | rustc already reorders fields of ordinary structs; hand-ordering only matters for `repr(C)` |
| `#[repr(C, align(64))]` padding | `crossbeam_utils::CachePadded` | Correct line size per target (128 bytes on Apple silicon), and no hand-rolled layout |
| `reqwest` (`rustls`) | `rustls-no-provider` + `rustls` with `ring`, provider installed by the client factory | In reqwest 0.13 the default rustls feature pulls in a second crypto library (aws-lc) |
| `rkyv` + `bytecheck` | Same, with `unaligned` + `little_endian` | Lets a frame be validated in place straight from a network buffer; the default layout requires aligned buffers |
| `sonic-rs` as a default | `serde_json` by default, `sonic-rs` where a benchmark shows JSON is hot | Maturity first, speed where measured |
| `cargo +nightly miri test` | A dated nightly, and only when the workspace contains `unsafe` | Reproducible, and `unsafe` is forbidden by default |
| Stack table | Same crates, plus `backon`, `governor`, `foldhash`, `clap`, `uuid`, `jiff`, `rust_decimal`, `rustls`, `futures-util` | Retry, rate limiting, config, ids, time and money are where hand-rolling otherwise creeps in |
| — | Policy lock, escape counter, lint ratchet, `SKIPPED` reporting | So "no review" does not depend on trusting the agent |

Things the tools still cannot enforce, stated as rules in `AGENTS.md`: `assert!` in
non-test code that does not return `Result` (banning the macro would also ban
`debug_assert!` and compile-time asserts), panicking std APIs such as `map[&key]` and
`split_at`, and `_` inside a `(state, event)` tuple pattern. Fuzzing, property tests and
Kani are the backstop for those.

One original choice to be aware of: `panic = "abort"` means a panic anywhere, including in
a dependency, ends the whole process rather than one request. It is kept as you wrote it;
run the service under a supervisor.

## Verified, and not

Run on macOS (Apple silicon) with Rust 1.100.0 on 2026-11-20, unless a line says otherwise.
The pins were then moved to Rust 1.99.1 and cargo-deny 0.20.2, and the `deps` step added;
`scripts/selftest.sh --full` was run again on 2026-11-23 with those:

- **The lean kit** (2026-11-22): `scripts/selftest.sh` passes on the kit without hydra:
  enforcement 192, update 72, rules 20 (with the new Kani rule: a hand-written `transition`
  without a proof is refused, and passes once the proof is back), backstop 12, every scaffold
  kind formatted and through the gate, the 17 reference snippets with every pin. A fresh
  `--no-pg` scaffold passes the full gate: `GATE PASS · policy ok · arch ok · lint ok ·
  test ok(38) · deny ok · kani ok(2) · fuzz ok(1×10s) · bench ok · mutants ok(32 caught, all)
  · fmt ok`. `install-claude.sh` installs four hooks and the standing rule into a sandbox
  config and `--uninstall` leaves it exactly as it was; on a real installation it also takes
  away the old hydra MCP server.

- **Opt-in** (2026-12-01): the hooks apply only under the paths enabled with
  `scripts/kit.sh`; the install no longer writes a block into `~/.claude/CLAUDE.md` or links
  the skill into `~/.claude/skills`. `scripts/test-enforcement.sh` (402 checks) proves, in a
  sandboxed config directory: a cargo repository and a gated project that are not enabled
  get no output, exit 0 and no state from all four events (a prompt that says Rust, an edit
  to a `.rs` file, `cargo new`, a Stop); an enabled folder of a git repository is enforced
  while a sibling crate is not, in the main checkout and in git worktrees of it (one beside
  the repository, one under `.claude/worktrees`), also when crates at the top of the
  repository carry the same names as members of the enabled workspace folder; a single
  enabled file; enable, disable, off and on; Claude's
  writes to the list and its `kit.sh` commands are refused. `new-project.sh` and `adopt.sh`
  in a folder of another repository leave `core.hooksPath` unset and write nothing above
  the folder. A silent hook call costs about 4 ms with nothing enabled and about 15 ms with
  a list. Not seen live in the desktop app yet.

- **Full self-test with every tool** (2026-12-01): `scripts/selftest.sh --full` passes with
  cargo-deny 0.20.2, sqlx-cli 0.9.1, cargo-fuzz 0.13.2, Kani 0.68.0 (CBMC 6.11.0),
  cargo-mutants 27.1.0, cargo-machete 0.10.1, Miri on nightly-2026-08-21 and Docker 29.7.2:
  the suites (enforcement 414, update 72, rules 42, backstop 12, eject 50), every scaffold
  kind and both optional bricks through the full gate including the new `doc` step (the
  Postgres scaffold in 120 s with 4 database tests in a container capped at 1 GB and 2 CPUs),
  and the 17 reference snippets. 12 minutes in all, run one heavy job at a time.

- **A project in a folder of a larger repository, and eject** (2026-12-01): the mutation
  step diffs with `git diff --relative` against the merge-base with the default branch
  (the remote's HEAD, then `origin/main`, `origin/master`, `main`, `master`, the tracked
  branch), so it mutates only Rust changed inside the folder; with no usable base it takes
  the uncommitted work. `scripts/test-rules.sh` checks the scope without a build, and one
  real `./gate.sh mutants` run in such a folder printed `mutants ok(5 caught, diff)` with a
  change outside the folder left alone. The same suite runs `./gate.sh arch` on a workspace
  of a framework and several servers with declared roles (it passes). `scripts/eject.sh`
  is tested on a scaffold in its own repository, one in a folder of a larger repository and
  an adopted crate with files of its own (`scripts/test-eject.sh`). The guard refuses
  `cargo new` into an enabled folder that does not exist yet.

- **Full gate** on the scaffold with Postgres and on the `--no-pg` scaffold: lint, 25
  tests, 4 database tests against a real Postgres 17, `cargo deny`, the Kani proof, a fuzz
  smoke run, benchmark build, format. `scripts/selftest.sh --full` reproduces this.
- **Enforcement**: 177 checks of the four hooks, the installer and the gate's bookkeeping.
  Each hook is fed the JSON Claude Code documents for it, in sandboxed repositories under
  a path with a space in it and a sandboxed config directory, also with the bare
  environment a desktop app gives its hooks. 145 of them also passed on Linux (Debian 12,
  bash 5.2, mawk, no `ps`). Sabotaging the guard makes the suite fail (45 checks with
  denial disabled, 14 with the stop hold disabled). A hook adds about 25 ms to a tool
  call and 100 ms to a stop.
- **Live, in the Claude desktop app** (Code tab): with the hooks installed, the session
  that built this kit was itself refused a hand-written `Cargo.toml`, `cargo new`, an
  edit to a project's `clippy.toml`, `./gate.sh relock`, and a shell command naming a
  gate record. Trying to end a turn with an unverified change in a gated project was
  held with the instruction to run the gate, and released once it passed. The two
  context hooks (`SessionStart`, `UserPromptSubmit`) only fire on a new session and a
  new prompt, so they have not been seen live. Uninstalling afterwards showed that the
  installer left its settings backup and an empty `skills` folder behind; it now removes
  both, and the tests cover it.
- **Without the verification tools** (on a machine without them): a fresh scaffold passes
  with the database, supply-chain, Kani and fuzz steps reported as `SKIPPED`. Changing a
  query then ends in `GATE BLOCKED`, and the Stop hook lets the turn end with a message
  naming the missing tool. With the tools, the same change passes and refreshes `.sqlx/`.
- **Two runs at once**: a second gate run in the same checkout is refused while the first
  is alive, the first one's database survives, and a stop during the run is not held.
- **A path with a space in it**: the full gate from a cold start, including Kani and
  fuzzing, with the sources and the build output both under it (3 minutes). One crate in
  the catalog cannot be built there: `tikv-jemallocator` (see the note in `stack.md`).
- **CI mode** (`./gate.sh ci`): passes with all tools present; fails on an unformatted
  file, a stale lock file, and — naming each one — on missing tools.
- **Runtime**: the built service answered real HTTP requests in memory and against
  Postgres: create, idempotent repeat, fill, overfill rejection, cancel, listing; a JSON
  error body for unknown route, wrong method, oversized body, positional-array body and
  missing key; metrics only on the operations listener; one structured `fatal` line and
  exit code 1 for a bad configuration; clean exit on SIGTERM.
- **Server loop**: six tests against real sockets (silent connection, unfinished request
  head, too many headers, oversized head, connection cap, shutdown), stable over 15 runs.
- **The row lock**: removing `FOR UPDATE` makes the race test fail (12 fills accepted for
  5 lots), so the atomicity claim is tested, not asserted.
- **Linux**: in a Debian 12 container (aarch64, mawk, bash 5.2) the final template passes
  the fast gate, its socket tests are stable over 10 runs, and the release build succeeds.
  An earlier version's binary also served real requests there and exited cleanly; that
  smoke run has not been repeated since the server loop changed.
- **Docs**: every Rust block in `references/` compiled under the lints and exercised by
  13 behaviour tests, together with every line of the stack catalog. Planting a bad
  snippet, or a wrong expectation, makes the self-test fail.
- **Adoption**: `adopt.sh` on a sloppy single crate and on a two-crate workspace — the
  ratchet starts, moves down, fails on a new violation, and a dirty git tree is refused.
- **`unsafe` quarantine**: a crate with its own lint table is rejected until it is listed
  and relocked; editing the gate without relocking fails the policy check; then Miri runs.
- **Interrupted runs**: a gate killed with SIGTERM removes its database; one killed with
  SIGKILL has it removed by the next run.
- **Formatted as scaffolded** (2026-11-21): a new project of either variant passes
  `cargo fmt --all -- --check` before anything has run in it, and the self-test checks
  that on every run. Until this date eight template files were not formatted to the
  template's own `rustfmt.toml`: the first local gate run rewrote them, and a project
  pushed before that run would have failed CI on the format step. A project created
  earlier needs one local `./gate.sh` run, committed, before its first push. The
  reformat changed layout only (the same tokens apart from whitespace, commas and
  semicolons) and the order of two blocks in `app/src/config.rs`. Since then only the
  steps that need no extra tool have been rerun on the template (lint, 25 tests,
  benchmark build, format); the Postgres tests, `cargo deny`, Kani and fuzzing were last
  run on it the day before.
- **The self-test as documented** (2026-11-21): `scripts/selftest.sh` without arguments
  passes from a cold start: 202 enforcement checks, 55 update checks, 15 rule checks, 12
  backstop checks, 137 hydra tests, every scaffold kind formatted and through the fast gate,
  17 snippets with every pin. Until this date a
  default run failed at its last step: the probe crate was built under the temporary
  folder with a space in its name, and jemalloc's `configure` refuses such a path. The
  probe now builds in a folder without one.
- **Merge requests, one agent trial** (2026-11-21, no remote, so local branches): a
  payment API with refunds (about 3,000 new lines, in memory) was built from a
  scaffold, asked for as merge requests with the plan first. Counted afterwards from the
  repository, not from the agent's report: 1,342, 702 and 1,070 lines in three branches,
  each on top of the one before, each passing the full gate (the supply-chain, Kani and
  fuzz steps skipped on this machine), policy untouched, the example slice deleted in
  the last part. Its first split was finer than needed, so the rule now says to join
  neighbours while they fit (the chain became 1,342 and 1,772); the counting command
  now leaves out files that are only deleted; a small follow-up came back as one merge
  request of 144 lines. The agent used 551k tokens and about 46 minutes for the build,
  16 of them planning. `evals/split-for-review/` repeats the task; it has not been run
  through `claude plugin eval`.
- **Adopting an existing crate, one agent trial** (2026-11-21, final kit, hooks live): the eval's
  sloppy crate (44 lint problems, panics, a std mutex, `println!`, an unused dependency) was given
  to a fresh agent with the plain prompt "harden it". In 5.5 minutes and about 103,000 tokens it
  adopted the repository (three separate commits: adoption, the gate's mechanical pass, the
  hardening), pinned today's behaviour with tests first, removed every panic path
  (typed errors, checked arithmetic, an id above `u32::MAX` that used to be silently truncated
  now an error), took the ratchet from 44 to 0, left the policy files byte-identical to the kit's,
  used no `#[allow]` and two `#[expect]` with reasons, and reported the one thing it could not do.
  The fast gate passed. The full gate failed on `cargo deny` because the crate had no `license`
  and was publishable, which the agent correctly refused to work around (`deny.toml` is policy).
  That is now handled: adoption warns about it up front, and the gate names the fix. It also
  noticed adoption did not ignore `target/`; it does now. Not done by the agent: a fuzz target
  for the parser, which the verification page says it owes.
- **PGO and io_uring** (2026-11-21), both previously only documented, were run. PGO on the
  template's `order_fsm` benchmark gave nothing and made one case slower; on the service binary
  under 150,000-request loads it gave about +3% creating an order and nothing reading one, within
  the run-to-run spread, so the page now says to measure before adopting it. io_uring works on a
  6.12 kernel through the maintained `io-uring` crate and through `tokio-uring`, but Docker's
  default security profile refuses it ("Operation not permitted"); `tokio-uring` and `monoio`
  have had no release since 2024. Both pages now say what was measured.
- **mTLS** (2026-11-21): the `references/http.md` snippet is exercised by a real handshake, in
  memory, on every self-test: a client with a certificate from the internal CA is accepted; a
  client with none, a client certificate from another CA, and a server certificate from another
  CA are all refused. Removing client authentication from the server makes two of them fail.
- **Typestate builder with `bon`** (2026-11-21): a worked example in `design-locks.md`; the
  self-test runs it and checks that leaving out a required field does not compile.
- **Shell routes to hydra** (2026-11-21, removed 2026-11-22): the guard once refused a gate run
  by hand, raw clippy, `git diff --stat`, `wc` and `find` over Rust, pointing at hydra. Those
  bans, and hydra with them, are gone (see "The lean kit" below).
- **Updating older projects** (2026-11-21): 55 checks of `update-project.sh` in a
  sandbox, on macOS under bash 3.2 and on Debian 12 under bash 5.2 with mawk. Rules found
  in the kit's git history or noted at install are replaced; edited rules are never
  overwritten and each version of the kit's rules is offered once; a project on another
  gate keeps its rules and pages; no policy file and no code changes; the gate's
  fingerprint and a verified state survive; a second run changes nothing; the hooks let
  a project session run the script and do not hold the turn afterwards. Each of five
  deliberate defects planted in the updater makes the suite fail. A project created with
  the kit as pushed on 2026-11-20 was brought up to this one.
- **Project kinds** (2026-11-21): `lib`, `cli`, `worker` and `engine` are scaffolded and
  pass the fast gate with mechanical fixes off (lint exactly as written, 22 to 26 tests each);
  the self-test does this on every run. Their first gate runs found two compile errors and one
  real bug in the worker face (the rest of an over-long input line was read as a second line),
  all fixed with a test that pins them.
- **Mutation testing** (2026-11-21): on a fresh scaffold, the first run of cargo-mutants
  27.1.0 found 19 of 48 mutants unnoticed by the template's tests, among them a property test
  that used the function under test as its own oracle. With independent tests, all 32
  mutants outside the Kani proofs are caught (33 s). Deleting the new invariant test makes the
  step fail again with the four `is_consistent` mutants, each placed in its item. Parallel
  mutant builds sharing one `CARGO_TARGET_DIR` gave results that varied between runs; each
  build now has its own.
- **The pre-push backstop** (2026-11-21): 12 checks against a real bare remote. An unverified
  commit, a commit made after the pass, an untracked file, and a ref that is not the
  checked-out commit are refused; a verified clean commit and a deletion go through; an
  edited hook fails the gate's policy check. The guard refuses `git push --no-verify` and any
  change to git's hooks path.
- **A real codebase** (2026-11-21): `mitsuhiko/similar` (47 files, 21,600 lines) adopted in
  16 s with a ratchet of 1,720 problems (785 unchecked arithmetic, 321 index or slice panics,
  81 `as` casts). The exact layer, `ctx`, `brief`, `check --path` and `rename` were measured
  on it with hydra (since removed). One module was then burned down with hydra alone: `src/algorithms/lcs.rs`
  went from 65 problems to 0 in seven `hydra edit` calls (each parse-checked, 3 to 22 ms), with
  `check --path` read three times; the gate's first pass fixed 195 more mechanically, and the
  ratchet fell from 1,720 to 1,460. All 182 tests and 32 doc-tests pass. One test pinned the old
  panic on a table too large to address; it now states the new behaviour (no table, so the
  plain delete-and-insert fallback). The gate's test step still fails on `similar`'s own
  allocator bench, which uses `unsafe` (a counting global allocator) and so stops compiling
  under the kit's lints: that is the owner's decision (remove or quarantine), and `adopt.sh`
  now names such files when it adopts.

- **The verified rewrite** (2026-11-21, extended 2026-11-22): 35 rewrite tests, 20 of them on real cargo builds: a
  place the compiler rejects (handed back, the other kept), an inferred-type error two lines
  from its place (handed back by function), a crate failing a `[lints.cargo]` lint beside one
  with a rejected place (still found), the project's `--cfg` in `.cargo/config.toml` (kept), an
  expectation the plan contradicts (nothing written), a failing test (every file put back,
  also when cargo's manifest lints stop `cargo test`), a test that failed before the rewrite
  (named, not blamed), a two-line replacement (every printed line and `at:` counted in the file
  as it now is), and an interrupted run (refused until restored). On `similar`: the five calls
  above. Not covered: excluding a handed-back place can let a match it overlapped apply in the
  next round, so the kept count can differ from the plan's (that place is compile-checked
  like any other).

Not run:

- The hooks under the terminal `claude` and the IDE extensions (they read the same
  settings; the standalone CLI on the test machine was signed out).
- A forge CI. Projects carry no workflow file: the pre-push hook is the backstop, and
  `./gate.sh ci` is the one command any CI would run (read-only, a missing tool fails).
- x86-64: the `x86-64-v3` flags in `.cargo/config.toml` were not exercised (both test
  machines were aarch64).
- The `profiling` profile.
- gRPC streaming, and gRPC with TLS: the `grpc` brick serves unary calls over plain HTTP/2.
- Rate limiting is a documented pattern (`http.md`), not part of the template.
- The bricks in a real project: each passes the gate on a fresh scaffold, but neither has
  carried an entity's store in a trial yet.
- The prompt examples under [Prompts](#prompts): none has been run as written. Only the
  payment-intent task has been through an agent end to end (the trial below), in
  different words. The `cli`, `lib`, `worker` and `engine` kinds pass the gate as scaffolded,
  but no agent has built a real project from one of them yet.
- The adoption burn-down on a larger codebase: `similar` (21,600 lines) was adopted, but no
  agent has worked its 1,720 problems down yet, and a multi-crate workspace is untried.
- The merge-request rule at scale: it was tried once, in one session, on one task. It
  has not been run through `claude plugin eval`, on Postgres, or on an adopted
  repository.