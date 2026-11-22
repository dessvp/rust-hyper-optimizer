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
   rustup (https://rustup.rs). The `claude` command must be on PATH to register hydra's MCP
   server. Docker is optional; only the gate's Postgres step uses it.
2. **Clone** to a folder you keep. The install links to it, so do not delete or move it
   (after a move, run step 3 again):
   ```bash
   git clone https://github.com/dessvp/rust-hyper-optimizer.git ~/rust-hyper-optimizer
   ```
3. **Register it with Claude Code**: the skill link, five hooks, one marked block in
   `~/.claude/CLAUDE.md`, and hydra as a user-scope MCP server. Existing settings are kept,
   with a backup:
   ```bash
   ~/rust-hyper-optimizer/scripts/install-claude.sh
   ```
4. **Install the gate's verification tools** at their pinned versions (cargo-deny,
   sqlx-cli, cargo-fuzz, Kani). They go into `~/.cargo/gate-tools`, so nothing installed
   globally is replaced. This takes some minutes:
   ```bash
   ~/rust-hyper-optimizer/template/gate.sh setup
   ```
5. **Build hydra once.** It is built from source on first use, and again after any change
   to its source. rustup installs hydra's pinned toolchain with clippy, rustfmt and
   llvm-tools (`hydra reach` measures tests with llvm-tools). The build takes about two
   minutes:
   ```bash
   ~/rust-hyper-optimizer/scripts/hydra --help
   ```
6. **Verify.** Every line must read `ok`, and the guard must answer the probe:
   ```bash
   ~/rust-hyper-optimizer/scripts/install-claude.sh --status
   ```
7. **Start a new Claude Code session.** Hooks and MCP servers load when a session starts.

**Update:** run `git -C ~/rust-hyper-optimizer pull`, then step 3 again. hydra rebuilds
itself, and every project brings its policy files up to the kit's at its next session.

**Uninstall:**

1. Remove everything step 3 added (the skill link, the hooks with the settings restored,
   the CLAUDE.md block, the MCP registration):
   ```bash
   ~/rust-hyper-optimizer/scripts/install-claude.sh --uninstall
   ```
2. Optionally delete what the kit keeps outside `~/.claude`. Each is a cache that is
   rebuilt when needed:
   - `~/.cargo/gate-tools`: the verification tools;
   - `~/.cache/rust-hyper-optimizer`: hydra's builds;
   - `~/.local/state/hydra`: indexes and test measurements;
   - `~/rust-hyper-optimizer`: the clone.
3. Projects keep their `gate.sh` and policy files and stay valid on their own: `./gate.sh`
   needs only cargo.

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

Every project gets the same proven core: the `domain` crate with its design lock, the
`lifecycle!` brick, the gate, the policy, proofs, fuzzing, benchmarks and mutation testing.
On top of it comes one face per kind, chosen with `new-project.sh --kind`: `service` (HTTP,
with or without Postgres), `lib`, `cli`, `worker` or `engine`. Each kind is scaffolded and
gated by the self-test. gRPC is not a kind yet: Claude starts from `service` and replaces
the HTTP layer. Keep the word "Rust" in the request: outside a Rust repository it is what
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

## Hydra: what the model sees

`tools/hydra` is a Rust program that answers the model's questions about a repository from an
index instead of from files, so a question costs a few hundred tokens and a few milliseconds
instead of a file read. It belongs to you, not to any project: it is built from the kit on
first use and after any change to its source, and writes nothing into a repository. Its
index and records live under `~/.local/state/hydra`, its binary under
`~/.cache/rust-hyper-optimizer`.

**Two layers, and every answer says which one it came from.**

- *The code index* (`syn`, parallel, incremental). Every item with its exact line span,
  owner, test marking and a one-line signature; every name each item uses, with line and
  column, including inside macro bodies (`proptest!` cases, `cfg_*!` wrappers); local
  bindings are not uses. Only files whose size or time changed are parsed again, and when no
  directory changed the tree is not walked at all. Matching is by name, with one refinement:
  a method's use counts only where its type is named too.
- *The exact layer* (`hydra exact`). rust-analyzer, the compiler's own front end, resolves
  every reference through types, traits, imports and macros, and hydra keeps the result in a
  compact form of its own. Exactness is per file: a file changed since then falls back to
  the code index, and the answer says `by name`. On `similar`, the name-based answer for
  `TextDiff::from_lines` claimed 25 callers and 18 tests; the exact one is 16 and 10.

**The commands the model works with** (`scripts/hydra <command> [repo]`):

| Command | Answers |
|---|---|
| `ctx <name / Owner::name / path:line>` | Everything before changing one item: its span and the exact read window (offset, limit), what it uses, who uses it, the tests that reach it and the `cargo test` line that runs them |
| `brief [--base B]` | The change in progress: the items the diff touches, what outside it can break, and one `cargo test` line for every test that reaches it |
| `test [--target ITEM]` | The tests that reach an item, or the change in progress, run exactly as `ctx` or `brief` names them: one line when they pass, else each failure placed in its test with the assertion's own words |
| `check [--path P] [--lint L [--shapes]]` | Compile and lint problems, each placed in its item with the read window, the compiler's notes said once per group, and for compile errors the definitions they name. Default: the files you changed; with `--path`, a module of an adopted codebase, one lint at a time. `--shapes`: the lint's places grouped by the rewrite pattern of their code (`$a + ($b / $c % $d) as u8`, method names and `?` kept), most first, each with an example and its `at:` |
| `rewrite '<rules>' [--at …] [--expect …] [--accept …] [--repeat] [--apply]` | Rules at every place they match (one per line; an indented line continues a replacement; the earlier rule wins where two match), `$name` holes on token trees, held to Rust's precedence. Applied, the compiler checks the whole workspace and the places it rejects are handed back, grouped by its diagnosis with an `at:` for a follow-up rule; `--expect` states what Claude expects and gets a one-line answer when it holds (see below) |
| `rename <item> <new> [--apply]` | A type-exact rename everywhere, doc comments included (counted apart, by name); refused unless every file is as rust-analyzer saw it and every place reads the old name |
| `mutants` | The gate's mutation step alone: changed code no test notices, each placed in its item |
| `find`, `refs`, `outline`, `impact`, `graph` | Where an item is, where a name is used, what a file holds, what a change reaches, how the crates hang together |
| `grep <pattern>` | ripgrep's own engine (SIMD literal search), every hit labelled with its item |
| `edit <item> <file> [--insert after\|before\|end]` | Replace one item by name (`name`, `Owner::name`, `path.rs:name`, `path:line`) with new text, its doc comments and attributes included; or, with `--insert`, add new items after or before it, or at the end of a file. The whole file is parse-checked before anything is written. Only Rust sources of a gated repository |
| `mcp` | The 13 commands that pay for their context as MCP tools over stdio (`hydra_map`, `hydra_ctx`, `hydra_refs`, `hydra_edit`, `hydra_rewrite`, `hydra_rename`, `hydra_check`, `hydra_test`, `hydra_features`, `hydra_bench`, `hydra_count`, `hydra_split`, `hydra_gate`), with the index kept in memory between calls; an argument a tool does not take is refused. The other commands stay on the command line |
| `gate [--fast]`, `audit`, `map`, `count`, `split`, `fp` | The gate reported short and cached; the design rules; the public surface; merge-request size and split |

**Measured** (Apple M1 Max, 10 cores, warm unless it says cold):

- *tokio* (573 files, 9,920 items, 175,148 references): the index takes 85 ms cold and 8 ms
  warm. Total calls: `find` 7.2 ms, `refs` 8.6 ms, `impact` 9.1 ms, `ctx` on `JoinSet::spawn`
  (a name used everywhere) 14.4 ms, of which starting a process is 2.4 ms and the launcher
  adds about 5 ms. Inside the process, the warm load is decode 2.6 ms, listing 0.3 ms, file
  checks 1.5 ms; the "who uses what" table is a counting sort over the reference ids built in
  about 0.9 ms, with no hashing.
- *similar* (47 files, 21,600 lines): reading its sources whole is about 149,000 tokens; one
  `ctx` is 117 to 418 tokens, one `brief` of a 31-item change 178 tokens with the exact layer
  (587 by name). `hydra exact` takes 5 to 13 s. `hydra check --path <module> --lint <lint>`
  served nine problems of one module in 284 tokens (1,071 before notes were grouped).
- *A rename*: `capture_diff_slices` → `capture_slices` across `similar`: 70 places in 14 files
  in 20 ms (10 of them in doc comments), no use of the old name left, and the crate then
  compiled with all 211 tests passing, doc-tests included.
- *The launcher*: checking whether hydra must be rebuilt used to hash its whole source on
  every call (24 ms per call); it now compares file times with shell builtins (13 ms).

**The split is exact.** The merge-request split is a dynamic program over the files in
cutting order (fewest parts, then the most even, a cut inside a group costing as much as
being 500 lines off), checked against brute force on 400 random inputs.

**Inside Claude Code.** `scripts/install-claude.sh` registers hydra as a user-scope MCP server
(`claude mcp add --scope user hydra -- <kit>/scripts/hydra mcp`). Claude Code starts it per
session; it keeps the index, the exact layer and the crate list in memory, and before every
answer checks them against the files (a stat per file and directory), so no answer is staler
than a one-shot command's. On tokio, a round trip is about 1 ms for `find`, `refs`, `outline`
and `ctx` (against 11 to 17 ms through the command line). The server speaks MCP's stdio
JSON-RPC directly (`initialize`, `ping`, `tools/list`, `tools/call`; protocol 2024-11-05 to
2026-07-28), with no async runtime, and answers in plain text. The guard treats `hydra_edit`,
`hydra_rename` and `hydra_rewrite` as edits (only in a gated repository, and the Stop hook holds the turn to
the gate), and a PostToolUse hook hands back `hydra check`'s placed problems after every edit,
silent when there are none.

**The index on disk is used in place.** It is memory-mapped, and everything sized by the
references (the sorted name table, the 16-byte reference records, the precomputed postings)
is read where it lies: a name lookup is a binary search over the mapped table, a "who uses
this" a contiguous run found with two reads. On tokio the warm load went from 2.3 ms (read,
copy, decode) to 1.3 ms. This is hydra's one `unsafe` code, quarantined in `src/mapped.rs` under
an `#[expect(unsafe_code)]`: the index is only ever replaced by rename, never written in
place, so a mapping never sees its file change; another program truncating the file could
still end the process with SIGBUS, and Miri cannot check calls into the operating system.

**A rewrite is a conversation in one vocabulary.** Claude says what it means and what it
expects; hydra does the work at every place in parallel, lets the compiler judge it, and answers
in the same words, spelling out only what Claude did not foresee.

- *Claude to hydra:* a rule (`$a += 1 ==>> $a = $a.saturating_add(1)`) and an expectation
  (`places=133 left=3 handed=0..20 tests`; each count `N`, `N..M`, `..M` or `N..`). What the plan
  already knows (places, files, left) is checked before anything is written. What only the
  outcome knows (handed back, tests) puts every file back when it misses.
- *hydra and the compiler:* the files are written and `cargo check` runs over the whole
  workspace, every target, with the project's own flags (hydra wraps rustc to cap lints
  instead of replacing `RUSTFLAGS`), `--keep-going`, in a build directory of its own. Each error
  is placed on the rewritten place whose span holds it, else its line, else every place in its
  function (Rust infers types per function body, so naming a type at one line can break
  another). Those places go back as they were, and the rest is checked again, until it
  compiles. An error no place accounts for puts every file back. `tests` then runs the
  workspace's tests the same way; when the project's `[lints.cargo]` stop `cargo test`, hydra
  runs the test binaries itself and says the doc tests were left to the gate.
- *hydra to Claude:* `as expected: places=133 files=19 left=3 handed=14 (119 kept), compiling,
  tests pass`, then each kind of rejection once: the compiler's code and message, its help,
  and `at: src/a.rs:477,597 src/b.rs:57`, which is the exact argument scoping the follow-up rule
  to those places.
- *The compiler's own fix, on Claude's yes:* `--accept E0689` (codes from a hand-back, or `all`)
  lets hydra write the compiler's machine-applicable or maybe-incorrect suggestion for those
  kinds instead of handing the place back. A place that still fails after its fix goes back
  without it, and says what was tried and what the compiler said then. That is often the real
  type (`tried : i32, then: the type [bool] cannot be indexed by i32`), so the follow-up rule
  is one Claude can write at once. `fixed=N` joins the expectations.
- *Many rules, one compile loop:* every rule of a call is planned in one parallel pass and
  checked in one loop. `--repeat` plans again on the rewritten files while the rules find new
  places (`i + 3 + j` takes two passes), each pass compiled and tested on its own.
- *The shapes first:* `hydra check --lint <lint> --shapes` turns a lint's places into the
  patterns Claude writes rules for, so Claude reads a dozen shapes, not every place.
- *Interrupted:* the originals are journaled (in hydra's state directory, written whole or not
  at all) before the first write; a killed run is refused until `hydra rewrite --restore` (or
  `restore=true`) puts them back.
- *Tests that already failed:* when a test fails with the rewrite, the same tests run on the
  originals, and only those that newly fail count; the others are named as not its doing.

On `similar`, overflow-safe counters took five calls: one rule for every `+= 1` (133 places,
119 kept, 14 handed back in two kinds), one follow-up naming `usize` for those (10 kept, 4
handed back with the real types), two typed rules for the last four, and one rule for every
`-= 1` (16 places). 149 places, all compiling, the tests passing, about 5 s each. Before the
compiler check, the same first rule left 16 compile errors to fix by hand. With `--accept
E0689`, the `+= 1` part took three calls: the first kept 122 (4 by the compiler's own fix),
and each place it handed back named the type the compiler wanted, answered by two typed rules.

On two more projects, adopted fresh (2026-11-22), unchecked arithmetic was answered from its
shapes:

- `rust-lang/glob` (2 files, 40 places in 9 shapes): one `check --shapes` (0.45 s), then one
  call of five rules with `--repeat`: 40 places, then 5 nested ones, all kept, compiling, the
  tests passing, 4.8 s, three lines of answer; none left. A first expectation of 38 was refused
  in 47 ms with nothing written: the rules matched 40.
- `tailhook/humantime` (6 files, 88 places in 26 shapes): one call of seven rules kept 48, with
  one fixed by the compiler's suggestion and one handed back; the 38 left are compound date
  formulas, operator impls and already-checked `.mul(…)?` calls clippy reports anyway, which
  are Claude's to judge.

The trials found engine faults, each fixed with a test:

- A placeholder took `1..` in `v[i + 1..]` as `1` with field accesses (the compiler rejected the
  result and hydra handed it back).
- The boundary check left `idx == b.len() - 1` alone, though `==` binds more loosely than `-`.
  It now follows Rust's binding powers on both sides of the match.
- Of the replacement too: one that binds more loosely than its place allows is parenthesised
  (`y * 2 ==>> y + y` in `x - y * 2` gives `x - (y + y)`), and nothing matches right after
  `as`, where a type stands.
- proc-macro2 joins `?;`, which read as one unknown operator and refused the statement after a
  `?`; operators are now the longest known one in a joined run, and an operand never starts
  with punctuation.
- With `--accept`, a second error from the same compile was reported as a failed try, and a
  fix that broke another place of its function cost that place. Errors from a function changed
  in a round now wait for the next one, and a function's fixes are suspected before its
  places: on `similar`, `--accept E0689` keeps 123 places, against 119 without it.

The full gate after the rewrite, with cargo-mutants 27.1.0 installed and both crates marked
`[package.metadata.kit] mutants = true` (an adopted crate is role `other`, which the step
otherwise leaves alone; it now says `mutants none(no domain crate)` instead of passing
silently):

- `glob`: `GATE PASS (ratchet: 41 lint problems left) · … · test ok(18) · deny ok · bench ok ·
  mutants ok(29 caught, diff) · fmt ok`. Two fixes by hand on the way: a crate doc line its
  integration test needed (it turns warnings into errors), and splitting `Pattern::new`, which
  the gate's formatting of the longer rewritten lines took to 108 lines.
- `humantime`: tests pass (38), `mutants ok(147 caught, diff)`, ratchet 146 of 224. The gate
  fails only `cargo deny`: its dev-dependency `chrono` is flagged unmaintained
  (RUSTSEC-2026-0543), which is the project's and the policy owner's to decide.

So every mutant of the rewritten lines in both crates is caught by a test: the change from a
panic to a clamp is checked, not only compiled.

**Any repository, from any session.** Every MCP tool takes an optional `repo` (absolute, or
relative to the session's folder); the guard checks that repository, not the session's, for
the edit tools. The first independent trial found the gap: the server served only the folder
the session started in.

**After an edit, only what it added.** The PostToolUse hook runs `hydra check --new`: lint
problems are compared with the last check by file, enclosing item and words (not line, so an
edit above them does not make them new), and only new ones are listed, with a count of the
rest. Compile errors are always listed. A one-line doc edit in `glob` had handed back 40 old
problems (about 330 tokens); it now hands back none.

**What the independent trials found** (2026-11-22). Fresh sessions used hydra over MCP, or
the command line where their MCP server was not connected: `andreasots/base32` took
`indexing_slicing` from 20 to 0 and `as_conversions` from 16 to 0 in 34 calls with no escape,
ending in `GATE PASS (ratchet: 55 lint problems left)`, and recorded 12 wishes. What they
reported, and what changed:

- `shapes` without a path answered "no … problem in scope" for 79 and 20 places: it looked at
  changed files only. Shapes now cover the whole code unless a path or item narrows them, and
  an empty answer says where it looked.
- An indexing shape read `$a` for `alphabet[value]`; indexing now stays in the shape
  (`$a[$b]`, `$a.table()[$b + $c]`).
- Before the exact layer, `ctx` found no caller of a method called as `self.method()` and no
  test of a method called on a constant. A type's own methods now count as naming it, and a
  method name that only one item in the workspace defines, and that is not a common one
  (`len`, `push`, `new`, …), counts without its type: on `base32`, `ctx encode_chunk` went from
  no caller and no test to its caller and the 12 tests the exact layer finds.
- `usize::from(((x & 0xF8) >> 3))`: a parenthesised operand placed alone in a call keeps one
  pair.
- `noted: asked 0 times`: a long wish is stored cut short and is now compared the same way.
- The MCP server did not connect within the client's 30 s while the launcher rebuilt hydra
  after a change. With a build already there, `mcp` now starts from it at once and rebuilds
  in the background for the next session.
- The check header listed 8 lints totalling less than the count, and the gate's per-lint list
  15: both now end with what they leave out. A parallel gate step with nothing to check shows
  `none` in the times line instead of `0s`.
- Every MCP tool takes `repo`, with the guard checking that repository (above).

The strsim trial (`rapidfuzz/strsim-rs`: `arithmetic_side_effects` 79 to 0, ending in
`GATE PASS (ratchet: 91 lint problems left) · … · test ok(96)`) found three more:

- `$a + $b` matched the trait bound `Elem: Eq + Hash + Clone`, and the plan was refused. Rules
  now never apply inside a type, a generic list, a bound or a `where` clause (syn finds them);
  an array length, which is an expression, is still rewritten.
- A bench broken before the work (`#![feature(test)]` on stable) refused every rewrite. When
  an error no rewritten place explains shows, hydra compiles the originals once: errors that
  were there before are named and left out, and the answer says `no new compile errors`
  instead of `compiling`.
- With `--lint`, the header counted every lint and the summary only the one asked for, which
  read as a contradiction; both now say what they count.

Found while checking those fixes: a match could start at a call's argument list (`.entry((a,
b))`), and two errors about one binding wrote the same `: i32` twice (`mon: i32: i32`), which
no longer happens. And the launcher dated a build by its copy, so a source edited during a
build ran stale; a build now takes the time its sources were read.

One call of one rule set, from each project's adoption commit, `--accept E0689 --repeat
--expect tests`: `glob` 40 to 0 (5 s), `humantime` 88 to 36 (9 s; the 67 handed back are
mostly `SystemTime` and `Duration` arithmetic, where `saturating_*` is unstable or missing),
`strsim` 79 to 10 (26 s, its old bench error named, not blocking). Every pass compiled and
passed the tests.

Answered since: `hydra_edit` inserts new items (`insert=after|before` next to an item,
`insert=end` at the end of a file), parse-checked like a replacement; `hydra_test` runs exactly
the tests `ctx` or `brief` names and answers with each failure placed in its test, in the
assertion's own words (one line when all pass); and `AGENTS.md` says what to do with an index
the code already proves in range, and with a cast inside a `const fn`. `check --new` keeps
its last full answer while the code does not compile, so the check after the fix does not call
every old problem new. Still open: `repeat` with `at`.

**Round two** (2026-11-22): fresh sessions on `Peternator7/strum` (a four-crate workspace,
arithmetic 5 to 0 and indexing 6 to 0, ending in `GATE PASS (ratchet: 163 lint problems left)
· … · test ok(167)`) and `chyh1990/yaml-rust` (`unwrap_used` 21 to 0 and `expect_used` 1 to 0
with 16 new error-path tests, ending in `GATE PASS (ratchet: 530 lint problems left) · … ·
test ok(162)`), 25 wishes between them. What changed:

- The worst: both sessions were served the previous build while the new one was built, and
  `hydra_edit insert=after` from that build replaced the item instead. Every tool now refuses
  an argument it does not take (`nothing done: hydra_edit takes no …`), a test keeps every
  argument a tool reads in its schema (`hydra_check` had never declared `target`, `all` or
  `base`), and a build served while a newer one is built says so in every answer.
- A rewrite's `tests pass` now says how many and how they were built (`167 tests passed, built
  with lints capped (the gate builds them with its lints)`): on strum the gate's own test
  build failed on a lint hydra had capped.
- `lint=panic` matches `clippy::panic` only, not `panic_in_result_fn`; with a lint asked for,
  the every-lint header is gone.
- The engine: a `pub` after an attribute or doc comment starts an item (it was "inside a
  larger expression"); nothing matches inside `quote!` templates; `x.unwrap().len()` becomes
  `x?.len()`; "left for you" counts a line once.
- `hydra_edit delete=true` removes an item with its docs and attributes; compiler suggestions
  that would bring back what the kit forbids (`unwrap()`, `let _ =`, a cast) are neither
  shown nor accepted.
- The after-edit hook takes its first baseline from the items the change touches, stays
  quiet after a plan-only rewrite or rename, and cuts on whole lines.
- `hydra_test` on a test function runs that test. By name, a method no type defines as an
  inherent method is reached through its trait: on yaml-rust, `YamlLoader::on_event` went from
  no user and no test to 7 users and 29 tests.
- Shapes keep item keywords (`pub struct $a`) and show a whole-item span by its head.
- The gate's test step shows the errors that stopped a test build before any warning.

Still open: tests that reach proc-macro code through a `#[derive]` in another crate, `repeat`
with `at`, and by-name callers in a child module file (iso8601) not reproduced yet. Every
finding of every round, with its status, is in `tools/hydra/FINDINGS.md`.

Round four (a new library from the scaffold, a trait with 25 impls, macro-heavy num-integer)
taught hydra to read `macro_rules!` bodies: each arm that reads as items is indexed with the
macro's places (`method $T::div_floor`, `mod $test_mod`, its tests), exact answers take the
uses rust-analyzer cannot see there by name and say so, and a macro defined in a function is
that function's alone. Rules that start with a keyword (`pub fn $a() $b`, `for $x in $r $b`)
bind statements and items; `$$T` is a macro's own placeholder. Its replay against the recorded
answers caught three regressions before they shipped (179 tests → 3, a rename 25 places → 23,
statement rules across match arms), now part of `replay.sh`.

**What Claude could not get is recorded.** `hydra wish` (command line) takes what Claude wanted and what it
did instead; the server also notes every call it refused or answered with nothing (`0 items`,
`no item matches`). Both go to one local log in hydra's state directory, and `hydra wishes`
ranks them by how often they come up, each with its latest case: the list of tools to build
next.

**Compiler output, collapsed.** Problems in one item that say the same thing are one line: the
message once, then every place (`144:9,48` for two columns of one line). On one `similar`
module, 65 problems went from 8,652 to 3,104 characters.

**Not built**, and why: a daemon of its own (the MCP server is that, with Claude Code owning its
lifetime). rust-analyzer's own structural search and replace (`ssr`) was tried: it panics inside
rust-analyzer on `similar` and finds no files in a fresh scaffold, so `hydra rename` uses the
exact index instead.

**Tests.** 137 unit tests, held to the same lints as the template, `unsafe` included: denied
everywhere but the one module, which carries an `#[expect]` with its reason.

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

Both rules follow a crate's **role**, not its name: `[package.metadata.kit] role = "domain"`
(or `adapters`, `app`, `other`) in its `Cargo.toml`, and a crate named `domain`, `adapters` or
`app` without one has that role. A library's pure core called `matching-core` is held to the
domain rules as soon as it says so; the gate and `hydra audit` read the role the same way.

`scripts/test-rules.sh` runs both implementations on the same scaffold, clean and broken in
14 ways, and they must agree every time. The gate also refuses the same code on a full run.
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
| `bricks/lifecycle` | The `lifecycle!` macro: a state table in, a total machine, its tests and its proof out. Vendored into every new project as `crates/lifecycle` |
| `tools/hydra` | Source of hydra (code index, exact layer, queries, rename, check, gate front), run through `scripts/hydra` |
| `scripts/new-project.sh` | Scaffold a project from the template, of one kind (`--kind service|lib|cli|worker|engine`) |
| `scripts/adopt.sh` | Put an existing repository under the gate, with a ratchet |
| `scripts/update-project.sh` | Bring an existing project's rules (`AGENTS.md`) and reference pages up to this kit. Never its code or the gate's policy; `--check` only reports |
| `scripts/install-claude.sh` | Register the skill, the hooks and the standing rule in `~/.claude` (`--status`, `--uninstall`) |
| `scripts/test-enforcement.sh` | 202 checks of the hooks, the installer and the gate's bookkeeping, run in a sandbox |
| `tools/hydra/replay.sh` | Every answer an earlier hydra trial measured, asked again of a build (and of a baseline build beside it), one line of counts each: the regression check for hydra's own changes |
| `scripts/test-backstop.sh` | 12 checks of the pre-push hook against a real bare remote |
| `scripts/test-rules.sh` | 15 checks that the gate's design rules and `hydra audit` agree on a scaffold, clean and broken |
| `scripts/hydra` | The kit's local speed tool, built from `tools/hydra` on first use and after any change to its source, then run. Parallel and cached; it writes nothing into a repository |
| `scripts/test-update.sh` | 55 checks of the updater, in a sandbox with a kit history of its own |
| `scripts/selftest.sh` | Proves the kit itself: runs every test suite and hydra's tests, scaffolds the service with and without Postgres and every other kind, checks each is formatted as scaffolded, runs their gates, compiles and runs every code block in `references/` against every pin in the stack |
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
- **Shell routes to hydra** (2026-11-21, narrowed 2026-11-22): the guard once refused a gate run
  by hand, raw clippy, `git diff --stat`, `wc` and `find` over Rust. Those bans cost friction on
  every task for little gain, and they are gone, as is the refusal to read a long file whole:
  the guard now protects only what is not Claude's to change. The checks cover what now runs.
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
  on it (see "Hydra"). One module was then burned down with hydra alone: `src/algorithms/lcs.rs`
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
- gRPC: the `tonic` and `prost` pins compile, but there is no worked gRPC example.
- Rate limiting is a documented pattern (`http.md`), not part of the template.
- The HTTP slice for a new entity is still written by hand (about 200 lines of handlers per
  entity in the payment trial, plus their tests). A generic transition endpoint on top of the
  lifecycle table, and wire names generated for states and events, are designed but not built.
- `hydra` on Windows (not supported). An earlier version (40 tests) built and ran on Linux
  (Debian 12, aarch64, in a container); the current one (75 tests, the exact layer, rename)
  has only run on macOS, and x86-64 Linux was not tried.
- The prompt examples under [Prompts](#prompts): none has been run as written. Only the
  payment-intent task has been through an agent end to end (the trial below), in
  different words. The `cli`, `lib`, `worker` and `engine` kinds pass the gate as scaffolded,
  but no agent has built a real project from one of them yet.
- The adoption burn-down on a larger codebase: `similar` (21,600 lines) was adopted, but no
  agent has worked its 1,720 problems down yet, and a multi-crate workspace is untried.
- The merge-request rule at scale: it was tried once, in one session, on one task. It
  has not been run through `claude plugin eval`, on Postgres, or on an adopted
  repository.