# Making Claude use the kit, where you enabled it

Instructions are advice: a model can forget them, reinterpret them, or decide the task is
too small to bother. So the rules that matter here are not left to instructions. They are
enforced by things that run whether or not the model remembers: **hooks** that Claude Code
executes around every tool call and before every "done", a **gate** that fingerprints the
code it verified, and a **pre-push hook** that refuses to send anything the gate has not passed.

The hooks are **opt-in**: they apply only under the paths you enable, and everywhere else
they are silent, as if the kit were not installed.

## Set up, once per machine

### 1. Register the hooks

```bash
scripts/install-claude.sh
```

It adds five hooks to `~/.claude/settings.json`, keeps a copy of your settings as they were
(`settings.json.bak-before-rust-guard`) until you uninstall, and changes nothing else.
Nothing is written to `~/.claude/CLAUDE.md` and no skill is linked into `~/.claude/skills`,
so no session reads or lists anything of the kit. (An install over an older version of the
kit removes the block and the link that version added.) Running it again is harmless, and
with no path enabled it changes nothing any session can observe.

```bash
scripts/install-claude.sh --status      # the hooks, the enabled paths, and a live probe of the guard
scripts/install-claude.sh --uninstall   # remove the hooks, the list of enabled paths and the backup
```

The Claude desktop app's Code tab, the terminal `claude`, and the IDE extensions all read
the same settings file.

### 2. Enable it where it should apply

```bash
scripts/kit.sh enable <path>     # a repository, one folder of a monorepo, or a single file
```

Start a new Claude session in that folder afterwards. See "Where it applies" below.

### 3. Install the verification tools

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

## Where it applies

```bash
scripts/kit.sh enable <path>     # apply the kit under <path>
scripts/kit.sh disable <path>    # stop applying it there
scripts/kit.sh list              # the enabled paths, and whether the kit is on
scripts/kit.sh off               # off everywhere; the list is kept
scripts/kit.sh on                # back on
```

The list is `~/.claude/rust-guard/enabled` (under `$CLAUDE_CONFIG_DIR` if you set it): one
absolute path per line. A missing or empty list means the kit applies nowhere.

- **A directory** covers everything below it: a whole repository, or one folder of a
  monorepo. **A file** covers that file alone: edits to it are checked as they would be in
  an enabled folder (its project's policy is protected, the Stop hook holds the session for
  that project's gate), and the files next to it are not looked at.
- **Git worktrees are covered without enabling each one.** A path in a linked git worktree
  stands for the same path in the repository's main checkout: enable `repo/mcp` once and
  it applies to `mcp/` in every worktree of `repo`, wherever git put the worktree (beside
  the repository, or under `.claude/worktrees/`), now and later. The rest of each worktree
  is outside, like the rest of the repository. The list names the path in the main
  checkout; `kit.sh enable` and `disable` given a path inside a worktree use that path and
  say so. (A repository whose main checkout is bare has no such path: enable each worktree.)
- A path may be enabled before it exists: enable the folder a new project will go into,
  then ask for the project.
- **Outside the enabled paths every hook prints nothing and exits 0**: no context at
  session start, nothing added to a prompt that says "Rust", no edit to a `.rs` file or a
  `Cargo.toml` refused, no `cargo new` refused, no Stop held, no state kept. An event is
  outside when neither the session's folder nor the file or path the tool call names is
  under an enabled path. A project that has `gate.sh` but is not enabled is outside too:
  its gate and its pre-push hook still work, Claude is just not held to them by hooks.
- A session in an enabled folder that edits Rust somewhere else is not stopped there. A
  session opened somewhere else that edits an enabled project is held to that project's
  rules for those edits and at its Stop, but gets no context at its start.
- **The list is yours.** Claude's writes to `~/.claude/rust-guard/`, and `kit.sh enable`,
  `disable`, `off` and `on` run by Claude, are refused in every session. This is the only
  thing the hooks do outside the enabled paths. `kit.sh list` and reading the file are
  allowed.
- `disable` and `off` take effect at the next tool call, also in a session that is already
  open. After `enable`, start a new session there so Claude is given the rules.

### One folder of a repository that is not yours

A gated project may be a folder inside a larger git repository. Enable the folder, then
scaffold into it or adopt it:

```bash
scripts/kit.sh enable ~/work/monorepo/mcp
scripts/new-project.sh ~/work/monorepo/mcp --kind lib     # or: scripts/adopt.sh ~/work/monorepo/mcp
```

`new-project.sh` and `adopt.sh` see that the folder is not the top of its git repository
and then: do not set `core.hooksPath`, write no `.githooks/` and no `.claude/` at the top
of the repository, do not run `git init`, and (`adopt.sh`) ask for a clean tree in that
folder only. Everything they write is inside the folder. **The pre-push backstop is not
installed there**, and the scripts say so: git has one hooks path for a repository, and it
belongs to that repository. So in such a folder the guard also leaves `git push
--no-verify` and `core.hooksPath` alone. Rust in the rest of the repository is not
enforced, blocked or mentioned. The gate's mutation step counts only the Rust changed in
the folder, against the merge-base with the repository's default branch
(`./gate.sh mutants-scope` shows the base and the files).

A workspace of several crates (a framework and the servers built on it) declares each
crate's role in its `Cargo.toml` (`[package.metadata.kit] role = "domain"`, `"adapters"`,
`"app"`); names are free and several crates may share a role. Give every crate with logic
a role: an undeclared crate is `other`, which none of the layer rules or mutation testing
reach. A crate that mixes pure logic and I/O is split into a `domain` core and an `app`
(or `adapters`) crate around it.

### Ejecting the kit before merge

The kit is a development aid. Before the folder is merged where the kit does not go:

```bash
scripts/eject.sh <project>            # lists what it would remove or change; touches nothing
scripts/eject.sh <project> --apply    # does it (commit first, so git shows it)
scripts/kit.sh disable <project>
```

It removes the gate and its records, the kit's `AGENTS.md` / `CLAUDE.md` and `.claude/`
hook entries, `docs/rust-kit/`, the pre-push hook (and git's hooks path, in a repository
of the project's own), the kit's `.gitignore` lines, the `*.kit` copies, the kit's policy
files (`clippy.toml`, `deny.toml`, `rustfmt.toml`), and the marker comments and
`[package.metadata.kit]` tables in the code. A file the kit placed and you changed is kept
and named. `rust-toolchain.toml` and `.cargo/config.toml` are kept unless `--all`; the lint
and profile tables in `Cargo.toml` and the vendored `crates/lifecycle` are always kept.
Claude may run the dry run; `--apply` is refused to it.

## What is enforced, and by what

All of this holds under the enabled paths only.

| Rule | Enforced by | If Claude tries anyway |
|---|---|---|
| New Rust projects start from the template | `PreToolUse` hook | Writing a `Cargo.toml` or running `cargo new` outside a gated repository is denied, with the `new-project.sh` command to run instead |
| Existing Rust code is adopted before it is changed | `PreToolUse` hook | Editing a `.rs` file or `Cargo.toml` in a repository without the gate is denied, with the `adopt.sh` command |
| The gate's policy cannot be weakened | `PreToolUse` hook, and the gate's own checksum | Edits to `gate.sh`, `clippy.toml`, `deny.toml`, the toolchain pin, `.cargo/config.toml`, the hook files and the generated `.sqlx/` query data are denied; a change to the lint or profile tables by any route fails the gate |
| `relock`, `baseline` and ejecting are yours | `PreToolUse` hook | `scripts/eject.sh --apply`, `./gate.sh relock`, `./gate.sh baseline`, and writes to the gate's records (`.gate-lock`, `.gate-baseline`, `.gate-pass`, `.gate-run`) or to `.rust-gate-off` are denied |
| The kit is yours | `PreToolUse` hook | From a session in an enabled path, edits to the kit's own files are denied (the kit is changed in a session opened in the kit folder) |
| Where the kit applies is yours | `PreToolUse` hook, in every session | Writes to `~/.claude/rust-guard/` and `kit.sh enable`, `disable`, `off`, `on` are denied |
| Changed code is not "done" until it has passed | `Stop` hook + the gate's pass stamp | Only the session that changed the code is held: its turn is held open and Claude is told to run `./gate.sh`. After two pushes it is released, and **you** get a warning that the gate has not passed |
| The design is written down | `./gate.sh arch` and the full gate | A domain crate with a state machine needs a `//! Machine: <pattern> because <reason>` line, and a public type in `adapters` or `app` may not have a lifetime parameter without `// kit:borrow <reason>` above it. |
| Claude knows the rules before it starts | `SessionStart` and `UserPromptSubmit` hooks | A session opened under an enabled path is given the standing rule and the kit's location; a request there that mentions Rust, outside a repository, is pointed at the scripts. Nothing is added anywhere else |
| Nothing unverified is pushed | The pre-push hook in `.githooks/`, part of the locked policy (not in a folder of someone else's repository) | The push is refused unless the checked-out, clean tree is exactly what passed the full gate; `--no-verify` and moving the hooks path are denied |
| The code itself meets the standard | `./gate.sh` | One line per problem; `GATE FAIL` |

### How "done" is checked

When the gate passes, it writes `.gate-pass`: a fingerprint of every source file, manifest,
lock file, migration and policy file it judged. `./gate.sh verified` recomputes it in
milliseconds. The `Stop` hook asks that question each time Claude tries to finish:

- this session changed no code there → it stays out of the way, even on an unverified tree
  that another session (a helper working in the same folder) is still changing. "This
  session changed it" means one of its own Edit/Write tool calls on a file the fingerprint
  covers (`*.rs`, `*.toml`, `Cargo.lock`, `*.sql`, `*.proto`), or one of its own shell
  commands after which the fingerprint differed from before it (`PostToolUse` compares;
  commands that only read, such as `git status`, `cat`, `./gate.sh verified`, are not
  compared). A full pass recorded after the session's last change covers it;
- the tree is exactly what passed the **full** gate → done;
- a gate run is still in progress (a cold build takes minutes, so Claude may have put it
  in the background) → the turn may end, you are told it is still running, and the
  question is asked again the next time Claude stops;
- the gate ended in `GATE BLOCKED` → the turn ends, and you are told what is missing;
- anything else → not done. A pass of `./gate.sh fast` does not count.

If a step was skipped because a tool is missing, the pass still counts, and you are told
once per session which steps were skipped.

## What you will see

Under an enabled path:

- Opening a session tells Claude the standing rule and where the kit is. In a folder with
  no Rust yet, asking for Rust adds one line pointing Claude at the skill, and it scaffolds
  with `new-project.sh` instead of writing files by hand.
- Opening a session in a Rust repository without the gate tells Claude to run `adopt.sh`
  first. It needs a clean git tree in that folder, so commit or stash before you ask.
- If Claude stops after changing code without a green gate, the turn continues by itself
  and it runs the gate. You only hear about it if it still gives up:
  `⚠ Rust gate NOT passed in <repo> … do not treat this work as done.`
- Hook denials appear in the transcript as blocked tool calls with the reason.

Anywhere else: nothing.

## Your controls

| To | Do |
|---|---|
| Apply the kit to a repository, a folder or a file | `scripts/kit.sh enable <path>` |
| Stop applying it there | `scripts/kit.sh disable <path>` |
| See where it applies | `scripts/kit.sh list` (also in `scripts/install-claude.sh --status`) |
| Switch it off everywhere, and back on | `scripts/kit.sh off`, `scripts/kit.sh on` (the list is kept) |
| Accept a deliberate policy change | Edit the file yourself, then `./gate.sh relock` |
| Leave one repository inside an enabled folder alone | `touch .rust-gate-off` in it (Claude cannot create this file there) |
| Switch the guard off for one launch | `RUST_GUARD=off claude` |
| Make `Stop` warn instead of hold | set `RUST_GUARD_PUSHES=0` (default `2`) |
| Bring a large old codebase in gradually | `adopt.sh` starts a lint ratchet; the gate passes while the count only falls |
| See which lines the tests reach | `./gate.sh coverage` (a report only, never a gate) |
| Check more features at once in the powerset | `GATE_FEATURE_DEPTH=<n>` (default `3`) |
| Give the gate's throwaway Postgres more room | `GATE_PG_MEMORY=2g GATE_PG_CPUS=4` (defaults `1g`, `2`) |
| Allow ungated Rust somewhere inside an enabled folder | `RUST_GUARD_SCRATCH=/path/a:/path/b` (default: none; `target/` is always allowed) |
| Change the kit | Open a session in the kit folder, then `scripts/selftest.sh`; `tools/`, `bricks/`, `scripts/`, `hooks/`, `template/`, `references/` and `evals/` are the kit. Enable the kit folder too if its sessions should be refused a relative `relock` and get the Rust pointer |
| Take the kit out of a project before merge | `scripts/eject.sh <project>` to see, `--apply` to do it |
| Bring a project's rules and pages up to the current kit | `scripts/update-project.sh <project>` from the kit folder. It never touches code or policy, and keeps an `AGENTS.md` you edited |

For the desktop app, set environment variables in the `env` block of
`~/.claude/settings.json` rather than on a command line.

## How to ask

Open the session in an enabled folder. The wording is then free, with one exception: in
a folder with no Rust repository yet, say "Rust" (or name cargo or a crate such as tokio).
That word is what the prompt hook looks for; without it Claude is still refused at its
first hand-written `Cargo.toml`, one wasted step later.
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

## Which Claude it applies to

| Where Claude runs | What holds |
|---|---|
| Desktop app Code tab, terminal, IDE extensions on this machine | Everything above, under the enabled paths and nowhere else. Projects are never created inside the kit folder: the scripts refuse |
| Cloud sessions, another machine, a teammate's checkout | Your `~/.claude` and your list are not there. Every project carries its own copy of the hooks in `.claude/` (commit it). The copy applies to the project that carries it and to nothing else: it protects the policy and holds unverified stops there. Scaffolding and adoption are not enforced there; the pre-push hook still is, wherever git runs |
| claude.ai chat, or the desktop app's chat | No hooks exist. Zip this folder, upload it under Settings → Capabilities → Skills, and treat anything it writes as unverified until `./gate.sh` passes on your machine |
| Other coding agents | `AGENTS.md`, the gate and the pre-push hook. No agent hooks |

A project's own hooks stand down when your user-level install is present, so nothing runs
twice and your list alone decides: on your machine a project you have not enabled is not
enforced by hooks, even though it carries the copy.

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
A project that is a folder of someone else's repository gets no backstop at all (see "One
folder of a repository that is not yours").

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
  shell command that writes Rust in an ungated repository is not blocked. Whether a command
  concerns an enabled path is read the same way: from the folder it runs in and the
  absolute paths (and `cd` targets) it names. In a gated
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
  in the Claude desktop app (before the kit became opt-in; the opt-in behaviour has been
  tested in the sandbox only). `README.md` lists exactly what was and was not exercised. To
  see it yourself after installing: enable an empty folder, open a session in it, ask
  Claude to create a `Cargo.toml` there and watch it be refused; then ask the same in a
  folder that is not enabled and watch nothing happen.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| Hook error mentioning `rust-guard.sh` not found | The kit folder moved. Run `scripts/install-claude.sh` again from its new place |
| Hook error "Operation not permitted" (macOS) | The app running Claude may not read the folder the kit is in (Desktop and Documents are protected). Allow it under System Settings → Privacy & Security → Files and Folders, or move the kit somewhere like `~/rust-hyper-optimizer` and run the installer again |
| Nothing is enforced | `scripts/install-claude.sh --status`. Check the path is in the list (`scripts/kit.sh list`) and the kit is not switched off, `jq` is installed, and `disableAllHooks` is not set. Start a new session |
| Something is enforced where you did not want it | `scripts/kit.sh list`: a parent folder is enabled. `scripts/kit.sh disable <path>`, or `scripts/kit.sh off` |
| `GATE BLOCKED`, or "Rust gate is BLOCKED" | A tool is missing. Run `./gate.sh setup` in the project, start Docker, and tell Claude to continue |
| "A gate run is already in progress" | One run per checkout at a time. Wait for it; a record left by a killed run is ignored |
| Blocked in a repository you do not want gated | `scripts/kit.sh disable <path>`; for one repository inside an enabled folder, `touch .rust-gate-off` there |
| Claude says a policy file edit was denied and you wanted the change | Make the edit yourself, run `./gate.sh relock`, tell Claude to continue |
| A project's `.claude/settings.json` cannot be edited | It wires the hooks, so it is locked. Put personal permissions in `.claude/settings.local.json`, which is not |
| The turn keeps going after you thought it was finished | The `Stop` hook is holding it while the gate is red. That is the point; interrupt if you want to step in |
| You want to see the hooks run | `claude --debug` in a terminal shows each hook's input and output |
