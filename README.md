# rust-hyper-optimizer

A kit you hand to an LLM so that the Rust it writes is production-grade on the first pass:
a compile-verified workspace template, one gate command that acts as the reviewer, and
short rule pages whose code samples are themselves compiled and tested.

It is a valid Claude skill (this folder is the skill) and works with any other coding
agent through `AGENTS.md`.

## Use it

**Once per machine: make Claude enforce it.** This registers the hooks that turn the
workflow from a request into a rule (details and limits in `ENFORCE.md`):

```bash
scripts/install-claude.sh
```

**Once per machine: install the verification tools** at the pinned versions (cargo-deny,
sqlx-cli, cargo-fuzz, Kani). They go into `~/.cargo/gate-tools`, a directory only the
gate uses, so nothing you have installed globally is replaced. Without them the gate still
runs, and reports those steps as `SKIPPED`.

```bash
template/gate.sh setup
```

**Then just ask.** With the hooks installed there is nothing to remember: a Rust request
is routed to the skill, a new project is scaffolded from the template, an existing
repository is adopted before it is changed, and a turn does not end while changed code is
unverified.

> Build `<what it should do>` in `<dir>`.

> In `<repo>`: `<harden / refactor / optimise what>`.

Without the hooks (another agent, or a chat without tools), name the skill explicitly:
"Use the skill in `<path to this folder>` (read `SKILL.md` first)…".

Or run the scripts yourself:

```bash
scripts/new-project.sh ~/code/my-service            # with Postgres
scripts/new-project.sh ~/code/my-worker --no-pg     # without
scripts/adopt.sh ~/code/existing-repo               # gate + lint ratchet, nothing overwritten
```

Inside a project the only command that matters is `./gate.sh`. `GATE PASS` means done.

## What is in the folder

| Path | What it is |
|---|---|
| `SKILL.md` | Entry point for the agent: how to start, which page to read when |
| `ENFORCE.md` | How Claude is made to follow the workflow: the hooks, what each one blocks, your controls, the limits |
| `hooks/rust-guard.sh` | The guard the four Claude Code hooks run. A copy travels with every project in `.claude/hooks/` |
| `template/` | The workspace that gets copied: `domain` / `adapters` / `app`, lints, profiles, `gate.sh`, CI, `AGENTS.md`, the agent hooks, a bounded HTTP server loop, and one worked slice (orders) with property tests, a Kani proof, a fuzz target, a benchmark, socket-level tests and Postgres tests including a race test |
| `references/` | Ten short pages (stack, design locks, async, HTTP, SQL, wire, security, performance, verification, refactoring). Copied into each project as `docs/rust-kit/` |
| `scripts/new-project.sh` | Scaffold a project from the template |
| `scripts/adopt.sh` | Put an existing repository under the gate, with a ratchet |
| `scripts/install-claude.sh` | Register the skill, the hooks and the standing rule in `~/.claude` (`--status`, `--uninstall`) |
| `scripts/test-enforcement.sh` | About 145 checks of the hooks, the installer and the gate's bookkeeping, run in a sandbox |
| `scripts/selftest.sh` | Proves the kit itself: scaffolds both variants, runs their gates, compiles and runs every code block in `references/` against every pin in the stack |
| `evals/` | Two test prompts with pass criteria (new service; harden a sloppy crate), in the layout `claude plugin eval` reads. Each run is a real, billed agent session |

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
| — | Cargo lints: unused dependencies, unused workspace dependencies, lint inheritance | Built into Cargo 1.100; replaces separate tools |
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

Run on macOS (Apple silicon) with Rust 1.100.0 on 2026-11-20, unless a line says otherwise:

- **Full gate** on the scaffold with Postgres and on the `--no-pg` scaffold: lint, 25
  tests, 4 database tests against a real Postgres 17, `cargo deny`, the Kani proof, a fuzz
  smoke run, benchmark build, format. `scripts/selftest.sh --full` reproduces this.
- **Enforcement**: 145 checks of the four hooks, the installer and the gate's bookkeeping.
  Each hook is fed the JSON Claude Code documents for it, in sandboxed repositories under
  a path with a space in it and a sandboxed config directory, also with the bare
  environment a desktop app gives its hooks. All 145 also pass on Linux (Debian 12,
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
- **Without the verification tools** (this machine as it stands): a fresh scaffold passes
  with the database, supply-chain, Kani and fuzz steps reported as `SKIPPED`. Changing a
  query then ends in `GATE BLOCKED`, and the Stop hook lets the turn end with a message
  naming the missing tool. With the tools, the same change passes and refreshes `.sqlx/`.
- **Two runs at once**: a second gate run in the same checkout is refused while the first
  is alive, the first one's database survives, and a stop during the run is not held.
- **A path with a space in it**: the full gate from a cold start, including Kani and
  fuzzing, with the sources and the build output both under it (3 minutes).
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

Not run:

- The hooks under the terminal `claude` and the IDE extensions (they read the same
  settings; the standalone CLI on the test machine was signed out).
- The GitHub Actions workflow (`.github/workflows/ci.yml`) has never executed on GitHub.
- x86-64: the `x86-64-v3` flags in `.cargo/config.toml` were not exercised (both test
  machines were aarch64).
- PGO, and the `profiling` profile.
- gRPC: the `tonic` and `prost` pins compile, but there is no worked gRPC example.
- Rate limiting is a documented pattern (`http.md`), not part of the template.

## One trial against the original spec

The same task (a payment-intent API on Postgres with an atomic lifecycle) was given once
to an agent with this kit and once to an agent with the original spec. One run each is an
anecdote, not a measurement. The machine was shared with other test runs, so the times
are not comparable, and a cleanup command of mine may have killed one clippy run in
either trial, so the run counts below could be off by one.

| | This kit (as of an earlier version) | Original spec |
|---|---|---|
| First full verification run on its own work | green | not green: clippy passed on its 4th run, Kani on its 3rd, cargo-deny on its 3rd |
| Verification it had to design itself | none | the gate script, `deny.toml`, the database workflow, the test-code lint exemptions |
| Tokens | 526k | 598k |
| Tool calls | 193 | 152 |
| Result, re-run independently | gate passes; lint policy byte-identical to the template | its own gate passes; `cargo audit` not installed |

Both results were good. What the trial changed in the kit: the kit agent's review found
six template defects (causes missing from error logs, unreadable startup failures, four
error responses without the JSON body, an untested atomicity claim, positional JSON
arrays accepted, metrics on the public listener), and the original-spec agent built a
bounded server loop that was better than the template's. All of that is now in the
template, with tests.

## Keeping it current

Pins are deliberate: `rust-toolchain.toml` (1.100.0), the stack catalog, the tool versions
at the top of `gate.sh`, and `template/Cargo.lock`. To move any of them:

1. Edit the pin (in `template/` and, for crates, in `references/stack.md`).
2. `cd template && ./gate.sh relock` if a policy file changed.
3. `scripts/selftest.sh --full`. Fix what it reports — usually a renamed feature flag or a
   new clippy lint.

The lock file will age; when `cargo deny` starts reporting advisories in a generated
project, run `cargo update` there and rerun the gate.
