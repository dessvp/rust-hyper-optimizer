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
unverified. Ready-to-paste prompts for every kind of task are under [Prompts](#prompts).

> Build a Rust `<service / tool / library>` in `<dir>`: `<what it should do>`.

> In the Rust repository `<repo>`: `<harden / refactor / optimise what>`.

Without the hooks (another agent, or a chat without tools), name the skill explicitly:
"Use the skill in `<path to this folder>` (read `SKILL.md` first)…".

Or run the scripts yourself:

```bash
scripts/new-project.sh ~/code/my-service            # with Postgres
scripts/new-project.sh ~/code/my-worker --no-pg     # without
scripts/adopt.sh ~/code/existing-repo               # gate + lint ratchet, nothing overwritten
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
the kit folder), the project itself for everything else.

If the hooks are not installed (`scripts/install-claude.sh --status` tells you), or the
agent is not Claude Code, put this line first when you start or adopt a project. A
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

Every project starts from the same template, an HTTP service with or without Postgres;
for the other kinds Claude reshapes it. Keep the word "Rust" in the request: outside a
Rust repository it is what the hook looks for. Without it Claude is still refused at its
first hand-written `Cargo.toml`, one wasted step later.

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

Open the session in the kit folder. With the hooks installed, its files cannot be edited
from anywhere else.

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
still uses the hand-written pattern. Not done: converting the template's own order example (its
events carry quantities), and a brick for the next-biggest saving, the HTTP slice for an
entity.

## Hydra, the local speed tool

`tools/hydra` is a Rust program that does the file-level work the gate's bash does slowly,
in parallel and from a cache, and hands the model summaries instead of files. It belongs
to you, not to any project: it is built from the kit on first use (about 25 seconds, once)
and writes nothing into a repository. Its cache and records live under
`~/.local/state/hydra`, and its binary and build output under `~/.cache/rust-hyper-optimizer`.

```bash
scripts/hydra gate [repo] [--fast]     the gate, reported short; a verdict that still holds is cached
scripts/hydra check [repo] [--base B]  the gate's lint passes, only problems in changed files
scripts/hydra audit [repo]             the design rules (Machine line, owned data), in milliseconds
scripts/hydra map [repo] [--path P] [--grep T] [--budget N]   the public surface, one line per item
scripts/hydra count <target> [repo]    changed lines against <target>, as AGENTS.md counts them
scripts/hydra split <target> [repo] [--files]   how to cut the change into merge requests
scripts/hydra fp [repo]                fingerprint of sources, manifests, lock and SQL
```

**Measured** (Apple M1 Max, 10 cores). On the 56-file, 4,000-line trial project: the
fingerprint takes 3 to 6 ms warm and 8 ms cold, against 430 ms for the bash one; the map is
1,700 tokens against 38,000 tokens of source. On a fresh scaffold: `check` 1.2 s warm (2.4 s
with violations), `split` 25 to 30 ms, `audit` 5 ms, `gate` 22 ms wall when the verdict is
cached, a failing fast run 39 s and a full pass 83 s cold. At scale: `tokio` (557 files) takes
5 ms warm and 20 ms cold to fingerprint and 55 ms to map; all 1,070 crates in the local
registry as one tree (32,240 files) take 180 to 230 ms warm, 764 ms cold, and 3.95 s to map. The
map of `tokio` alone is about 19,600 tokens, which is why `map` shrinks to a count per directory
over 200 lines and says how to narrow it (`--path`, `--grep`).

**The split is exact.** An earlier greedy cut could leave a weak part (570 lines, then
2,137). It is now a dynamic program over the files in cutting order: fewest parts first, then the
most even ones, with a cut inside a group costing as much as being 500 lines off. It is checked
against every possible cut by brute force on 400 random inputs, and two planted defects (the
preference reversed, the group penalty removed) each make a test fail.

**Tests.** 40 unit tests, held to the same lints as the template. The launcher adds about
20 ms of its own.

## Design rules the gate refuses to skip

Two rules are checked by the gate itself, so a project cannot pass without them, and by
`hydra audit`, so the model hears about them in milliseconds instead of after a full run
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

`scripts/test-rules.sh` runs both implementations on the same scaffold, clean and broken in
14 ways, and they must agree every time. The gate also refuses the same code on a full run.
A fifteenth check makes a publishable crate with no license and confirms the gate's
supply-chain failure names the fix.

## A faster full gate

Nothing was dropped to make it faster. The supply-chain, Kani, fuzz, Miri and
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
| `template/` | The workspace that gets copied: `domain` / `adapters` / `app`, lints, profiles, `gate.sh`, CI, `AGENTS.md`, the agent hooks, a bounded HTTP server loop, and one worked slice (orders) with property tests, a Kani proof, a fuzz target, a benchmark, socket-level tests and Postgres tests including a race test |
| `references/` | Ten short pages (stack, design locks, async, HTTP, SQL, wire, security, performance, verification, refactoring). Copied into each project as `docs/rust-kit/` |
| `bricks/lifecycle` | The `lifecycle!` macro: a state table in, a total machine, its tests and its proof out. Vendored into every new project as `crates/lifecycle` |
| `tools/hydra` | Source of the local speed tool, run through `scripts/hydra` |
| `scripts/new-project.sh` | Scaffold a project from the template |
| `scripts/adopt.sh` | Put an existing repository under the gate, with a ratchet |
| `scripts/update-project.sh` | Bring an existing project's rules (`AGENTS.md`) and reference pages up to this kit. Never its code or the gate's policy; `--check` only reports |
| `scripts/install-claude.sh` | Register the skill, the hooks and the standing rule in `~/.claude` (`--status`, `--uninstall`) |
| `scripts/test-enforcement.sh` | About 177 checks of the hooks, the installer and the gate's bookkeeping, run in a sandbox |
| `scripts/test-rules.sh` | 15 checks that the gate's design rules and `hydra audit` agree on a scaffold, clean and broken |
| `scripts/hydra` | The kit's local speed tool, built from `tools/hydra` on first use and after any change to its source, then run. Parallel and cached; it writes nothing into a repository |
| `scripts/test-update.sh` | 55 checks of the updater, in a sandbox with a kit history of its own |
| `scripts/selftest.sh` | Proves the kit itself: runs both test suites, scaffolds both variants, checks each is formatted as scaffolded, runs their gates, compiles and runs every code block in `references/` against every pin in the stack |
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
- **Without the verification tools** (this machine as it stands): a fresh scaffold passes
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
  passes from a cold start: 181 enforcement checks, 55 update checks, 15 rule checks, both scaffolds
  formatted and through the fast gate, 14 snippets with every pin. Until this date a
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
- **Shell routes to hydra** (2026-11-21): the guard refuses a gate run by hand, raw clippy in a
  gated repository, `git diff --stat`/`--shortstat`/`--numstat`, `wc` over Rust, `find … | xargs cat`,
  and reading a Rust file of more than 300 lines whole (with the `Read` tool or `cat`), and names
  the hydra command to use; 20 checks cover what is refused and what stays allowed.
- **Updating older projects** (2026-11-21): 55 checks of `update-project.sh` in a
  sandbox, on macOS under bash 3.2 and on Debian 12 under bash 5.2 with mawk. Rules found
  in the kit's git history or noted at install are replaced; edited rules are never
  overwritten and each version of the kit's rules is offered once; a project on another
  gate keeps its rules and pages; no policy file and no code changes; the gate's
  fingerprint and a verified state survive; a second run changes nothing; the hooks let
  a project session run the script and do not hold the turn afterwards. Each of five
  deliberate defects planted in the updater makes the suite fail. A project created with
  the kit as pushed on 2026-11-20 was brought up to this one.

Not run:

- The hooks under the terminal `claude` and the IDE extensions (they read the same
  settings; the standalone CLI on the test machine was signed out).
- The GitHub Actions workflow (`.github/workflows/ci.yml`) has never executed on GitHub.
- x86-64: the `x86-64-v3` flags in `.cargo/config.toml` were not exercised (both test
  machines were aarch64).
- The `profiling` profile.
- gRPC: the `tonic` and `prost` pins compile, but there is no worked gRPC example.
- Rate limiting is a documented pattern (`http.md`), not part of the template.
- The HTTP slice for a new entity is still written by hand (about 200 lines of handlers per
  entity in the payment trial, plus their tests). A generic transition endpoint on top of the
  lifecycle table, and wire names generated for states and events, are designed but not built.
- `hydra` on Windows (not supported). On Linux (Debian 12, aarch64, in a container) it builds with
  the pinned toolchain, passes fmt, clippy and its 40 tests, and runs; x86-64 Linux was not tried.
- The prompt examples under [Prompts](#prompts): none has been run as written. Only the
  payment-intent task has been through an agent end to end (the trial below), in
  different words. The command-line, library, worker, gRPC and engine kinds all start
  from the HTTP template, and none of them has been built and gated yet.
- The adoption path on a larger codebase (the trial crate is about 100 lines) and on a
  workspace: the 20,000-line case is untried.
- The merge-request rule at scale: it was tried once, in one session, on one task. It
  has not been run through `claude plugin eval`, on Postgres, or on an adopted
  repository.