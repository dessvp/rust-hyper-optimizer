---
name: rust-hyper-optimizer
description: Write-once, mission-critical Rust. Use this skill whenever the task is to create a new Rust service, engine, bot or workspace, or to refactor, harden, review-proof or performance-tune existing Rust — especially production, low-latency or security-sensitive work with tokio, axum, tonic, sqlx, reqwest or rkyv, and whenever the user says things like "build this in Rust properly", "make this Rust production-ready", "no review needed", "zero panics" or "optimize this Rust". It scaffolds from a compile-verified template instead of generating boilerplate, enforces zero-panic, zero-cast, zero-escape lints and architecture boundaries through one gate command (lint, tests, Postgres, supply chain, Kani, fuzzing, benchmarks), and supplies the idioms and current crate APIs that make code pass on the first run.
---

# Rust Hyper-Optimizer

Production Rust that passes review the first time, for the fewest tokens. Three ideas do
the work:

1. **Copy, don't generate.** The workspace, lints, profiles, CI, middleware stack,
   shutdown, telemetry and one worked vertical slice already exist in `template/` and
   were compiled, linted, tested, fuzzed and model-checked together. You write only what
   is specific to the task.
2. **The gate is the reviewer.** `./gate.sh` decides whether work is done. It prints one
   line per problem and one summary line, so there is nothing to argue with and little
   to read.
3. **Rules live with the code.** Every project gets `AGENTS.md` (the working rules and
   the idioms that pass first time) and `docs/rust-kit/` (the pages below). This file
   only tells you how to start.

## Start

Paths are relative to this skill's folder.

**New project**

```bash
scripts/new-project.sh <target-dir> [--kind service|lib|cli|worker|engine] [--name <binary-name>] [--no-pg]
```

Every kind shares the core (domain crate, lifecycle brick, gate, policy, proofs, fuzzing,
benchmarks, mutation testing) and brings its own front end: `service` (HTTP; the default),
`lib` (the core only), `cli`, `worker` (tokio, bounded queues, single-writer shards) or
`engine` (binary frames, one writer, no locks). Pick the kind closest to the request; for
anything else start from `service` and replace the HTTP layer. `--no-pg` leaves
out Postgres and sqlx from a service; the in-memory repository is wired in instead.

Optional code that the kit has already proven comes as **bricks**. Nothing scaffolds them:
add one when the project needs it (`scripts/add-brick.sh --list`), not before.

```bash
scripts/add-brick.sh http-lifecycle <repo>   # an entity's lifecycle over HTTP: describe, allowed events, fire one
scripts/add-brick.sh grpc <repo>             # the same over gRPC (tonic + prost, generated code committed)
```

Each one runs on top of an entity's `lifecycle!` table and the ports `lifecycle::Lifecycle`
and `lifecycle::Transitions`. Add `http-lifecycle` when an entity has events without data,
instead of writing one handler per event. Add `grpc` when the request asks for gRPC. Its
generated `proto` crate needs the owner to put it in `LINT_EXEMPT` and relock. `add-brick`
prints that step: ask the owner, never do it yourself.
The result compiles and passes its own gate before you change anything. The target is
never inside this folder; if the user named no place, ask or use `~/code/<name>`.

**Existing project**

```bash
scripts/adopt.sh <repo-dir>
```

Adds the gate, the policy and the rules without overwriting anything, then starts a lint
ratchet at today's problem count so the gate can pass while the count is burned down.
Read `docs/rust-kit/refactor.md` in that repository next.

**A project that already has `gate.sh`** was created by this skill. Skip the scripts.
When the user asks to bring its rules up to this kit, run
`scripts/update-project.sh <project-dir>`: it replaces `AGENTS.md` and `docs/rust-kit/`,
keeps an `AGENTS.md` the owner edited, and never touches code or the gate's policy.

**Then, in the project** (change into it first; `template/` in this folder is the source
every project is copied from, never a place to build or run the gate):

1. Read `AGENTS.md`. It is short and it is the contract.
2. Write the design lock (invariants → types, lifecycles → state machines, bounds on
   every input), then the code, mirroring the existing slice. Choose each state machine by the
   ordered test in `design-locks.md` and write `//! Machine: <pattern> because <reason>` in
   the domain crate docs: the gate refuses a state machine without it. Adapters and the app own
   their data: no lifetime parameter on a public type there. Then decide what the change owes
   from the table in `AGENTS.md` (proptest, Kani proof, fuzz target, benchmark, race test,
   tests that kill every mutant) and write each one with the change.
3. Take crates and feature flags from `docs/rust-kit/stack.md`, not from memory: several
   major versions are newer than most training data.
4. Run the gate until it prints `GATE PASS`: `./gate.sh fast` while iterating, then the full
   `./gate.sh`. Every problem comes back as one line with its place and, for a lint, the rule
   and its replacement (`clippy.toml` names the replacement of every banned API, `deny.toml`
   the reason for every banned crate). The first run compiles every dependency: give it the
   time.
5. Report in ten lines or fewer: the gate summary line, the design locks added, every
   `#[expect]` with its reason, every `SKIPPED` step.
6. Work that goes to review goes as merge requests of about 1,500 to 2,000 changed lines
   each, every one passing the gate on its own branch. Plan that split in step 2, not
   afterwards; a change that cannot be split may be larger if its description says why
   (`AGENTS.md`, "Merge requests").

Never weaken the gate to make code pass: no edits to lints, profiles, `clippy.toml`,
`deny.toml`, the toolchain pin or `gate.sh`, no `#[allow]`, no deleted tests. The gate
detects policy edits and fails.

**No shell available** (chat only): read `template/AGENTS.md`, follow it, output complete
files, and say plainly that the gate was not run.

## Pages — read only what the task touches

In this folder they are under `references/`; in a project, under `docs/rust-kit/`.
Every Rust block in them is compiled and exercised by `scripts/selftest.sh`. Paths in
them that start with `example/` point at the worked slice: `docs/rust-kit/example/` in a
project, `template/` here.

| Page | Read before |
|---|---|
| `stack.md` | adding any dependency — verified pins, feature sets, version gotchas |
| `design-locks.md` | modelling a lifecycle or invariant — the `lifecycle!` table first, then typestate, state tables, proof tokens |
| `async.md` | spawning tasks, queues, locks, CPU-heavy work |
| `http.md` | adding routes or middleware, calling other services, rate limiting |
| `sql.md` | any query, migration or transaction |
| `wire.md` | binary protocols and internal IPC |
| `security.md` | parsing external input, secrets, passwords, `unsafe` |
| `performance.md` | optimising anything — the measure-first loop, layout, PGO |
| `verification.md` | deciding which tests, proofs and fuzz targets new code owes |
| `refactor.md` | working in an adopted codebase |

## Tools

`./gate.sh doctor` lists what is installed; `./gate.sh setup` installs the rest at pinned
versions (cargo-deny, sqlx-cli, cargo-fuzz, Kani, a dated nightly for fuzzing) into the
gate's own directory, `~/.cargo/gate-tools`, without replacing anything global. It
downloads and compiles for several minutes, so it is the user's decision: ask before
running it. A missing tool makes its step print `SKIPPED` locally and fail in CI — never
a silent pass — and a changed query with no way to check it ends in `GATE BLOCKED`. Say
so in your report. The gate also starts and removes its own throwaway Postgres; never
point it at a real database.

## Enforcement

`ENFORCE.md` explains how the workflow is enforced rather than requested:
`scripts/install-claude.sh` registers four Claude Code hooks that, under the paths the
owner enabled with `scripts/kit.sh` and nowhere else, refuse hand-written workspaces and
edits to ungated Rust, protect the gate's policy, and hold a turn open while changed code
is unverified. Which paths are enabled is the owner's decision: never write the list or
run `kit.sh enable`, `disable`, `on` or `off`. If a hook blocks a tool call, follow its message; do not
look for another route.

## Maintaining the kit

After changing a version pin, a lint, a hook or a page: `scripts/selftest.sh` (add
`--full` for the database, Kani and fuzz steps). It tests the hooks, the installer and the
project updater in a sandbox, scaffolds both variants, checks that each is formatted as
scaffolded and runs their gates, and compiles and runs every snippet in the pages against
every line of the stack catalog, and checks every kind is formatted as scaffolded. After
editing template code, format the files you changed with the template's own configuration
(`cargo fmt` cannot run in `template/`: the lifecycle crate is added only when a project is
scaffolded): `rustfmt --edition 2024 --config-path template/rustfmt.toml <files>`.
