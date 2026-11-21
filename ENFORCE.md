# Making Claude use the kit, every time

Instructions are advice: a model can forget them, reinterpret them, or decide the task is
too small to bother. So the rules that matter here are not left to instructions. They are
enforced by things that run whether or not the model remembers: **hooks** that Claude Code
executes around every tool call and before every "done", a **gate** that fingerprints the
code it verified, and a **pre-push hook** that refuses to send anything the gate has not passed.

## Set up, once per machine

### 1. Register the hooks

```bash
scripts/install-claude.sh
```

It changes three things under `~/.claude`, keeps a copy of your settings as they were
(`settings.json.bak-before-rust-guard`) until you uninstall, and changes nothing else.
Running it again is harmless.

| What | Where | Why |
|---|---|---|
| A link to this folder | `~/.claude/skills/rust-hyper-optimizer` | Claude finds the skill in every project |
| Five hooks | `~/.claude/settings.json` | The harness enforces the workflow |
| hydra as an MCP server | `~/.claude.json`, through `claude mcp add --scope user` | Claude calls hydra as a tool, with the index kept in memory |
| One short marked block | `~/.claude/CLAUDE.md` | The standing rule, loaded in every session |

```bash
scripts/install-claude.sh --status      # what is installed, and a live probe of the guard
scripts/install-claude.sh --uninstall   # remove everything that was added, backup included
```

Start a new Claude session afterwards. The Claude desktop app's Code tab, the terminal
`claude`, and the IDE extensions all read these same files.

### 2. Install the verification tools

```bash
template/gate.sh setup
```

The hooks hold Claude to the gate, and the gate can only run the checks whose tools are
present. Until this has been run (`template/gate.sh doctor` shows what is missing):

- the supply-chain, Kani and fuzz steps print `SKIPPED`, so a pass covers lint, tests and
  the benchmark build only. You are told once per session;
- in a project with Postgres, the first change to any SQL ends in `GATE BLOCKED`, because
  nothing on the machine can check the query. Claude is told to report that and stop, and
  you get a message naming what to install.

Claude is instructed not to install tools on its own initiative: `setup` downloads and
compiles for several minutes, so it asks. The database steps also need Docker running.

## What is enforced, and by what

| Rule | Enforced by | If Claude tries anyway |
|---|---|---|
| New Rust projects start from the template | `PreToolUse` hook | Writing a `Cargo.toml` or running `cargo new` outside a gated repository is denied, with the `new-project.sh` command to run instead |
| Existing Rust code is adopted before it is changed | `PreToolUse` hook | Editing a `.rs` file or `Cargo.toml` in a repository without the gate is denied, with the `adopt.sh` command |
| The gate's policy cannot be weakened | `PreToolUse` hook, and the gate's own checksum | Edits to `gate.sh`, `clippy.toml`, `deny.toml`, the toolchain pin, `.cargo/config.toml`, the hook files and the generated `.sqlx/` query data are denied; a change to the lint or profile tables by any route fails the gate |
| `relock` and `baseline` are yours | `PreToolUse` hook | `./gate.sh relock`, `./gate.sh baseline`, and writes to the gate's records (`.gate-lock`, `.gate-baseline`, `.gate-pass`, `.gate-run`) or to `.rust-gate-off` are denied |
| The kit is yours | `PreToolUse` hook | Edits to the kit's own files are denied unless the session was opened in the kit folder |
| Changed code is not "done" until it has passed | `Stop` hook + the gate's pass stamp | The turn is held open and Claude is told to run `./gate.sh`. After two pushes it is released, and **you** get a warning that the gate has not passed |
| Work the speed tool does is not done another way | `PreToolUse` hook (`Bash` and `Read`) | A gate run by hand (`./gate.sh`, `./gate.sh fast`), raw `cargo clippy` in a gated repository, `git diff` with `--stat`, `--shortstat` or `--numstat`, `wc` over Rust, `find … | xargs cat` over sources, and reading a Rust file of more than 300 lines whole (`Read` without a limit, or `cat`) are denied, each with the `hydra gate`, `check`, `count` or `map` command to use instead. `./gate.sh verified`, `fingerprint` and `arch`, `cargo test`, `cargo check`, ordinary `git diff` and `git log`, reading with a limit and reading documents are untouched |
| hydra's own edits are edits | `PreToolUse` hook on `mcp__hydra__hydra_edit`, `hydra_rename` and `hydra_rewrite` | Refused outside a gated repository (with the `adopt.sh` command); inside one, the repository is registered so the Stop hook holds the turn to the gate. hydra itself writes only Rust sources the index knows, and only when the whole file still parses; an applied rewrite keeps only what compiles, and journals the originals until it finishes |
| Problems surface right after an edit | `PostToolUse` hook on Edit, Write, MultiEdit and hydra's edits | `hydra check` runs and its placed problems are handed back as context (at most 2,000 characters); silent when there are none, outside a gated repository, or for a non-Rust file |
| The design is written down | `./gate.sh arch` and the full gate | A domain crate with a state machine needs a `//! Machine: <pattern> because <reason>` line, and a public type in `adapters` or `app` may not have a lifetime parameter without `// kit:borrow <reason>` above it. `hydra audit` says the same in milliseconds |
| Claude knows the rules before it starts | `SessionStart` and `UserPromptSubmit` hooks, `CLAUDE.md`, the skill | Context is added only when the session is in a Rust repository or the request mentions Rust: nothing is spent on other work |
| Nothing unverified is pushed | The pre-push hook in `.githooks/`, part of the locked policy | The push is refused unless the checked-out, clean tree is exactly what passed the full gate; `--no-verify` and moving the hooks path are denied |
| The code itself meets the standard | `./gate.sh` | One line per problem; `GATE FAIL` |

### How "done" is checked

When the gate passes, it writes `.gate-pass`: a fingerprint of every source file, manifest,
lock file, migration and policy file it judged. `./gate.sh verified` recomputes it in
milliseconds. The `Stop` hook asks that question each time Claude tries to finish:

- nothing changed in this session → it stays out of the way, even on an unverified tree;
- the tree is exactly what passed the **full** gate → done;
- a gate run is still in progress (a cold build takes minutes, so Claude may have put it
  in the background) → the turn may end, you are told it is still running, and the
  question is asked again the next time Claude stops;
- the gate ended in `GATE BLOCKED` → the turn ends, and you are told what is missing;
- anything else → not done. A pass of `./gate.sh fast` does not count.

If a step was skipped because a tool is missing, the pass still counts, and you are told
once per session which steps were skipped.

## What you will see

- Asking for Rust outside any repository adds one line of context pointing Claude at the
  skill. It scaffolds with `new-project.sh` instead of writing files by hand.
- Opening a session in a Rust repository without the gate tells Claude to run `adopt.sh`
  first. It needs a clean git tree, so commit or stash before you ask.
- If Claude stops after changing code without a green gate, the turn continues by itself
  and it runs the gate. You only hear about it if it still gives up:
  `⚠ Rust gate NOT passed in <repo> … do not treat this work as done.`
- Hook denials appear in the transcript as blocked tool calls with the reason.

## Your controls

| To | Do |
|---|---|
| Accept a deliberate policy change | Edit the file yourself, then `./gate.sh relock` |
| Leave one repository alone | `touch .rust-gate-off` in it (Claude cannot create this file) |
| Switch the guard off for one launch | `RUST_GUARD=off claude` |
| Make `Stop` warn instead of hold | set `RUST_GUARD_PUSHES=0` (default `2`) |
| Bring a large old codebase in gradually | `adopt.sh` starts a lint ratchet; the gate passes while the count only falls |
| Allow ungated Rust somewhere | `RUST_GUARD_SCRATCH=/path/a:/path/b` (default: the system temp directories) |
| Change the kit | Open a session in the kit folder, then `scripts/selftest.sh`; `tools/`, `bricks/`, `scripts/`, `hooks/`, `template/`, `references/` and `evals/` are the kit |
| Bring a project's rules and pages up to the current kit | `scripts/update-project.sh <project>` from the kit folder. It never touches code or policy, and keeps an `AGENTS.md` you edited |

For the desktop app, set environment variables in the `env` block of
`~/.claude/settings.json` rather than on a command line.

## How to ask

The wording is free, with one exception: outside a Rust repository, say "Rust" (or name
cargo or a crate such as tokio). That word is what the prompt hook looks for; without it
Claude is still refused at its first hand-written `Cargo.toml`, one wasted step later.
What saves turns is giving the facts the design lock needs, up front. `README.md` has
ready-to-paste prompts for every kind of project and task under "Prompts"; the two
shapes are:

> Build a Rust `<service / tool / library>` in `~/code/<name>`: `<what it does>`.
> Entities and their rules: … Lifecycle: … Limits on input: … Hot path: … Storage:
> Postgres / none.

> In the Rust repository `~/code/<repo>`: remove every panic path from `<module>` / make
> `<function>` faster without changing behaviour / move `<logic>` behind a typed boundary.

Then read the report, not the code: the gate's summary line, the design locks, every
`#[expect]` with its reason, every `SKIPPED` step. That is what "no re-review" rests on.

## Where enforcement applies

| Where Claude runs | What holds |
|---|---|
| Desktop app Code tab, terminal, IDE extensions on this machine | Everything above, whatever folder the session was opened in. Projects are never created inside the kit folder: the scripts refuse |
| Cloud sessions, another machine, a teammate's checkout | Your `~/.claude` is not there. Every project carries its own copy of the hooks in `.claude/` (commit it), which protects the policy and holds unverified stops. Scaffolding and adoption are not enforced there; the pre-push hook still is, wherever git runs |
| claude.ai chat, or the desktop app's chat | No hooks exist. Zip this folder, upload it under Settings → Capabilities → Skills, and treat anything it writes as unverified until `./gate.sh` passes on your machine |
| Other coding agents | `AGENTS.md`, the gate and the pre-push hook. No agent hooks |

A project's own hooks stand down when your user-level install is present, so nothing runs
twice.

## The backstop: nothing leaves without a passing gate

Hooks cover Claude on your machine. The backstop covers every push from a checkout, needs no
forge, and works the same for you, Claude and any other agent: every project carries
`.githooks/pre-push`, and scaffolding and adoption point git at it.

A push is allowed only when every ref it sends is the checked-out commit, the working tree has
nothing uncommitted or untracked, and `./gate.sh verified` says that tree is exactly what passed
the full gate. Deleting a remote ref is always allowed. The hook is part of the locked policy
(an edit to it fails the gate until you run `./gate.sh relock`), and the guard refuses
`git push --no-verify` and changes to git's hooks path. A repository that already routes its
hooks elsewhere keeps its setting; adoption says so and you chain the gate's hook in.

To also run the gate on a server, any CI runs one command: `./gate.sh ci`. In CI the gate
changes no source file, a missing verification tool is a failure rather than a skip, and a
stale lock file or stale `.sqlx/` fails the build. The kit ships no workflow file for a
particular forge.

## Limits

- **The gate proves what its checks cover.** Lints, tests, proofs and fuzzing cannot find
  a wrong requirement, or logic that no test exercises. Whether each new invariant got its
  property test is an instruction, not a mechanism. Read the design lock.
- **Merge-request size is an instruction, not a mechanism.** `AGENTS.md` tells the agent
  to split work for review into merge requests of about 1,500 to 2,000 changed lines.
  Nothing blocks a larger one, because some changes cannot be split; its description has
  to say why.
- **Hooks keep a cooperative model on the rails; they are not a sandbox.** A model that
  set out to defeat them could write files through a script, forge the stamp, or edit
  your settings. The policy checksum and the pre-push hook catch the ordinary routes; nothing here claims
  to contain a hostile one.
- **Shell commands are read, not parsed.** Only the file-editing tools can be refused. A
  shell command that writes Rust in an ungated repository is not blocked. In a gated
  repository a shell edit is not blocked either, but it is caught at the next stop: the
  repository is registered the first time a command runs in it or names its path, and
  any change shows in the fingerprint. A path assembled from shell variables is the gap.
- **`Stop` lets go after two pushes**, with the warning, rather than loop forever. A turn
  can therefore end red; it cannot end red silently.
- **Subagents** have their tool calls checked like the main session's, but only the main
  session's "done" is held to the gate.
- **Managed policy can switch hooks off** (`disableAllHooks`, `allowManagedHooksOnly`).
  `--status` reports the first.
- **How this was tested:** each hook is fed the JSON Claude Code documents for it, in
  sandboxed repositories and a sandboxed config directory (`scripts/test-enforcement.sh`,
  part of `scripts/selftest.sh`), and the denials and the stop hold were then seen live
  in the Claude desktop app. `README.md` lists exactly what was and was not exercised. To see it
  yourself after installing: ask Claude to create a `Cargo.toml` somewhere and watch it
  be refused.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| Hook error mentioning `rust-guard.sh` not found | The kit folder moved. Run `scripts/install-claude.sh` again from its new place |
| Hook error "Operation not permitted" (macOS) | The app running Claude may not read the folder the kit is in (Desktop and Documents are protected). Allow it under System Settings → Privacy & Security → Files and Folders, or move the kit somewhere like `~/rust-hyper-optimizer` and run the installer again |
| Nothing is enforced | `scripts/install-claude.sh --status`. Check `jq` is installed, and that `disableAllHooks` is not set. Start a new session |
| `GATE BLOCKED`, or "Rust gate is BLOCKED" | A tool is missing. Run `./gate.sh setup` in the project, start Docker, and tell Claude to continue |
| "A gate run is already in progress" | One run per checkout at a time. Wait for it; a record left by a killed run is ignored |
| Blocked in a repository you do not want gated | `touch .rust-gate-off` there |
| Claude says a policy file edit was denied and you wanted the change | Make the edit yourself, run `./gate.sh relock`, tell Claude to continue |
| A project's `.claude/settings.json` cannot be edited | It wires the hooks, so it is locked. Put personal permissions in `.claude/settings.local.json`, which is not |
| The turn keeps going after you thought it was finished | The `Stop` hook is holding it while the gate is red. That is the point; interrupt if you want to step in |
| You want to see the hooks run | `claude --debug` in a terminal shows each hook's input and output |
