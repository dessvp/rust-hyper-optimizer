#!/usr/bin/env bash
# rust-guard.sh — Claude Code hooks that hold Rust work to the gate.
#
#   rust-guard.sh session   SessionStart      tell Claude where this repository stands
#   rust-guard.sh prompt    UserPromptSubmit  point a Rust request at the kit
#   rust-guard.sh pre       PreToolUse        refuse what would bypass the kit
#   rust-guard.sh stop      Stop              refuse "done" while changed code is unverified
#
# The harness runs these, not the model, so they hold whether or not the model remembers
# a rule. Input is the hook JSON on stdin; output is the hook JSON protocol on stdout.
# The script always exits 0 and fails open with a visible message: a broken guard must
# never brick a session.
#
# Owner controls:
#   RUST_GUARD=off               switch the guard off (environment variable)
#   touch <repo>/.rust-gate-off  exempt one repository, and everything below it
#   RUST_GUARD_PUSHES=2          times Stop pushes back before letting go with a warning
#   RUST_GUARD_SCRATCH=a:b       path prefixes where ungated Rust is allowed (default: temp dirs)
#
# This runs before every tool call, so it is written for speed: paths are walked with
# shell built-ins, and the helpers answer in $R instead of printing (no subshell each).
set -u
: "${HOME:=/}"
# Hooks run in the app's environment, which may not have the PATH of the user's shell.
PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin"
export PATH

EVENT="${1:-}"
command -v jq >/dev/null 2>&1 || {
    printf '%s\n' '{"systemMessage":"rust-guard: jq is not installed, so the Rust gate is NOT being enforced. Install jq (brew install jq / apt-get install jq)."}'
    exit 0
}
[ "${RUST_GUARD:-on}" = "off" ] && exit 0

CWD="" SESSION="none" TOOL="" FILE="" CMD="" ACTIVE="false" PROMPT="" LIMIT=""
eval "$(jq -r '@sh "CWD=\(.cwd // "") SESSION=\((.session_id // "none") | gsub("[^A-Za-z0-9._-]"; "_")) TOOL=\(.tool_name // "") FILE=\(.tool_input.file_path // .tool_input.notebook_path // "") CMD=\((.tool_input.command // "")[0:4000]) ACTIVE=\(.stop_hook_active // false) PROMPT=\((.prompt // "")[0:2000]) LIMIT=\(.tool_input.limit // "") HREPO=\(.tool_input.repo // "") APPLIED=\(.tool_input.apply // false)"' 2>/dev/null)"
[ -n "$CWD" ] || CWD="${CLAUDE_PROJECT_DIR:-$PWD}"
case "$CWD" in ?*/) CWD="${CWD%/}" ;; esac

# ── where am I running from ──────────────────────────────────────────────────
# Installed for the user: this file lives in the kit, and KIT points at it.
# Copied into a repository (.claude/hooks/): there is no kit, and KIT stays empty.
SELF="${0%/*}"
[ "$SELF" != "$0" ] || SELF="."
SELF="$(cd -P "$SELF" 2>/dev/null && pwd)"
KIT=""
if [ -f "$SELF/../SKILL.md" ] && [ -f "$SELF/../template/gate.sh" ]; then
    KIT="${SELF%/*}"
fi
CLAUDE_DIR="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
# A repository's own copy stands down when the user-level guard is installed, so each
# event is handled exactly once and always by the newest logic.
if [ -z "$KIT" ] && grep -q 'rust-guard.sh' "$CLAUDE_DIR/settings.json" 2>/dev/null; then
    exit 0
fi
# The path to show Claude: the stable skills link when it exists, else the kit itself.
KIT_LINK="$CLAUDE_DIR/skills/rust-hyper-optimizer"
KIT_SHOWN="$KIT"
[ -n "$KIT" ] && [ -f "$KIT_LINK/SKILL.md" ] && KIT_SHOWN="$KIT_LINK"

STATE="${TMPDIR:-/tmp}/rust-guard-${UID:-0}"
[ -d "$STATE" ] || mkdir -p "$STATE" 2>/dev/null
SCRATCH="${RUST_GUARD_SCRATCH-/tmp:/private/tmp:/var/folders:/private/var/folders}"
PUSHES="${RUST_GUARD_PUSHES:-2}"
POLICY='gate.sh, clippy.toml, deny.toml, rust-toolchain.toml, rustfmt.toml, .cargo/config.toml, .claude/settings.json, .claude/hooks/, .githooks/, the lint and profile tables in Cargo.toml'

# ── answers ──────────────────────────────────────────────────────────────────
deny() {
    jq -cn --arg r "$1" '{hookSpecificOutput: {hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: $r}}'
    exit 0
}
context() {
    jq -cn --arg e "$1" --arg c "$2" '{hookSpecificOutput: {hookEventName: $e, additionalContext: $c}}'
    exit 0
}
hold() {
    jq -cn --arg r "$1" '{decision: "block", reason: $r}'
    exit 0
}
tell_user() {
    jq -cn --arg m "$1" '{systemMessage: $m}'
    exit 0
}

# ── paths (every helper answers in R) ────────────────────────────────────────
R=""
parent() { # R = the directory above $1, or "" at the top
    case "$1" in
        /*/*) R="${1%/*}" ;;
        *) R="" ;;
    esac
}
existing_dir() { # R = the deepest ancestor of $1 that exists
    R="$1"
    while [ -n "$R" ] && [ ! -d "$R" ]; do parent "$R"; done
    [ -n "$R" ] || R="/"
}
physical() { # R = the existing directory $1 with symbolic links resolved
    R="$(cd -P "$1" 2>/dev/null && pwd)" || R="$1"
}
up_find() { # up_find <dir> <name>: R = nearest ancestor of <dir> that contains <name>
    R="$1"
    while [ -n "$R" ]; do
        [ -e "$R/$2" ] && return 0
        parent "$R"
    done
    return 1
}
is_gate() { # the gate.sh in directory $1 is this kit's
    local line n=0
    [ -r "$1/gate.sh" ] || return 1
    while [ "$n" -lt 5 ] && IFS= read -r line; do
        case "$line" in *"single definition of done"*) return 0 ;; esac
        n=$((n + 1))
    done <"$1/gate.sh"
    return 1
}
hydra_target() { # R = the directory a hydra tool call works on: its `repo` argument, else the session's
    case "$HREPO" in
        '') R="$CWD" ;;
        /*) R="$HREPO" ;;
        *) R="$CWD/$HREPO" ;;
    esac
    [ -d "$R" ] && R="$(cd "$R" && pwd)"
}
gate_root() { # R = nearest ancestor of $1 that is under this kit's gate
    local d="$1"
    while up_find "$d" gate.sh; do
        is_gate "$R" && return 0
        parent "$R"
        d="$R"
    done
    return 1
}
cargo_root() { # R = the workspace (or crate) that contains $1, if any
    local d="$1" top=""
    while up_find "$d" Cargo.toml; do
        top="$R"
        grep -q '^\[workspace\]' "$R/Cargo.toml" 2>/dev/null && break
        parent "$R"
        d="$R"
    done
    R="$top"
    [ -n "$top" ]
}
# The kit's own files: its known folders and the documents at its top level. Anything else
# someone creates inside the kit folder is not the kit, and is treated like any other path.
in_kit() {
    [ -n "$KIT" ] || return 1
    local rest
    case "$1" in
        "$KIT") return 0 ;;
        "$KIT"/*) rest="${1#"$KIT"/}" ;;
        *) return 1 ;;
    esac
    case "$rest" in
        template | template/* | references | references/* | scripts | scripts/* | hooks | hooks/* | evals | evals/* | tools | tools/* | bricks | bricks/*) return 0 ;;
        */*) return 1 ;;
        *.md | VERSION) return 0 ;;
    esac
    return 1
}
# hydra's own state directory: the copies hydra makes of a repository and breaks on purpose
# (the oracle's `oracle-tree`), never code a session writes, so never a gate's to judge.
in_hydra_state() {
    local base="${HYDRA_STATE:-${XDG_STATE_HOME:-$HOME/.local/state}/hydra}"
    case "$1" in
        "$base" | "$base"/*) return 0 ;;
    esac
    return 1
}
names_kit() { # the command spells out the kit's own location
    [ -n "$KIT" ] || return 1
    case "$CMD" in *"$KIT/"* | *"$KIT_LINK/"*) return 0 ;; esac
    return 1
}
switched_off() {
    existing_dir "$1"
    up_find "$R" .rust-gate-off
}
scratch() {
    local p old_ifs="$IFS"
    IFS=:
    for p in $SCRATCH; do
        IFS="$old_ifs"
        case "$1/" in "$p"/*) return 0 ;; esac
    done
    IFS="$old_ifs"
    case "$1" in */target/* | "$HOME"/.cargo/* | "$HOME"/.rustup/*) return 0 ;; esac
    return 1
}
physical "$CWD"
CWD_IN_KIT=0
in_kit "$R" && CWD_IN_KIT=1

# ── session state ────────────────────────────────────────────────────────────
root_id() { # R = a short, stable file name for the path $1
    # shellcheck disable=SC2046
    set -- $(printf '%s' "$1" | cksum)
    R="$1"
}
fingerprint() { (cd "$1" && ./gate.sh fingerprint 2>/dev/null); }
known_root() { # this session has already met the repository $1
    local line
    [ -f "$STATE/$SESSION.roots" ] || return 1
    while IFS= read -r line; do
        [ "$line" = "$1" ] && return 0
    done <"$STATE/$SESSION.roots"
    return 1
}
remember() { # the first time a session meets a gated repository, note what it looked like
    known_root "$1" && return 0
    local base
    root_id "$1"
    base="$STATE/$SESSION.$R.base"
    [ -f "$base" ] || fingerprint "$1" >"$base" 2>/dev/null
    printf '%s\n' "$1" >>"$STATE/$SESSION.roots"
}
gate_running() { # a gate run is in progress in the repository $1
    local pid="" cmd=""
    [ -r "$1/.gate-run" ] && read -r pid <"$1/.gate-run"
    case "$pid" in '' | *[!0-9]*) return 1 ;; esac
    kill -0 "$pid" 2>/dev/null || return 1
    # The process id may have been reused since a run was killed: it must be a gate.
    # (Read from /proc where there is no ps, as in slim containers.)
    if [ -r "/proc/$pid/cmdline" ]; then
        cmd="$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null)"
    else
        cmd="$(ps -p "$pid" -o command= 2>/dev/null)"
    fi
    case "$cmd" in *gate.sh*) return 0 ;; esac
    return 1
}
# Absolute paths a shell command names, and the directories it changes to. Quoted strings
# are kept whole, so a path with spaces survives; anything built from other variables
# cannot be resolved and is skipped.
named_paths() {
    printf '%s\n' "$CMD" | grep -oE "\"[^\"]*\"|'[^']*'|[^[:space:]\"']+" | awk -v cwd="$CWD" -v home="$HOME" -v q="'" '
        {
            w = $0
            first = substr(w, 1, 1)
            if (length(w) >= 2 && first == substr(w, length(w), 1) && (first == "\"" || first == q)) {
                w = substr(w, 2, length(w) - 2)
            } else {
                sub(/^[A-Za-z_][A-Za-z0-9_]*=/, "", w)
                gsub(/^[(<>]+|[;)&|<>]+$/, "", w)
            }
            word = w
            if (w ~ /^~\//) w = home substr(w, 2)
            else if (w ~ /^\$HOME\//) w = home substr(w, 6)
            else if (w ~ /^\$\{HOME\}\//) w = home substr(w, 8)
            else if (after_cd && w != "" && w !~ /^[\/$~-]/) w = cwd "/" w
            after_cd = (word == "cd" || word == "pushd" || word == "-C")
            if (w ~ /^\//) { print w; if (++n >= 12) exit }
        }'
}
# Remember every gated repository a shell command works in or names, so a change made
# with sed, a script or a heredoc is held to the gate like one made with the edit tools.
note_roots() {
    local p
    if [ "$CWD_IN_KIT" -eq 0 ] && gate_root "$CWD"; then remember "$R"; fi
    case "$CMD" in */* | *cd[[:space:]]* | *pushd[[:space:]]* | *-C[[:space:]]*) ;; *) return 0 ;; esac
    named_paths | while IFS= read -r p; do
        existing_dir "$p"
        p="$R"
        physical "$p"
        in_kit "$R" && continue
        gate_root "$p" && remember "$R" </dev/null
    done
}

# ── SessionStart ─────────────────────────────────────────────────────────────
do_session() {
    find "$STATE" -type f -mtime +7 -delete 2>/dev/null
    [ "$CWD_IN_KIT" -eq 1 ] && exit 0
    switched_off "$CWD" && exit 0
    local root status
    if gate_root "$CWD"; then
        root="$R"
        remember "$root"
        # The project follows the kit by itself: rules, pages and the policy files it never
        # edited (relocked only when the lock held). Nothing to do costs milliseconds.
        local updated=""
        if [ -n "$KIT" ] && [ -x "$KIT/scripts/update-project.sh" ]; then
            updated="$("$KIT/scripts/update-project.sh" "$root" 2>/dev/null | grep -E '^Updated|replaced' | tr '\n' ' ')"
        fi
        status="$(cd "$root" && ./gate.sh verified 2>&1 | head -1)"
        [ -n "$updated" ] && status="$status · kit update: $updated"
        context SessionStart "Rust gate: this repository ($root) is under the rust-hyper-optimizer gate. AGENTS.md there is the contract: read it before changing code. Done means GATE PASS from hydra_gate, and a Stop hook holds you to it. Policy files ($POLICY) and the gate's relock and baseline commands are the owner's: fix the code instead. The gate's setup installs tools: only when the user says so.
Use the hydra MCP tools for every step on Rust code. Without them, the command line is the same engine: hydra_<command> is \"$KIT_SHOWN/scripts/hydra\" <command> <repo>, so the gate is \"$KIT_SHOWN/scripts/hydra\" gate <repo> [--fast]. Never cat, grep, sed, wc, git diff --stat, cargo test or clippy by hand on Rust code:
- see one item before changing it: hydra_ctx target= (span, read window, uses, users, tests); read only that window
- what a change reaches: hydra_impact target=, or hydra_brief for the change in progress
- where things are: hydra_find, hydra_refs, hydra_grep, hydra_outline, hydra_map, hydra_graph
- change one item: hydra_edit (insert=after|before|end to add, delete=true to remove)
- the same change at many places: hydra_check lint= shapes=true, then one hydra_rewrite of several rules with expect='places=N tests'
- rename: hydra_exact once, then hydra_rename
- check: hydra_check, hydra_test target=, hydra_features (every Cargo feature combination), hydra_mutants, then hydra_gate (fast=true while iterating)
- size of the change: hydra_count, hydra_split
- hydra cannot do it: hydra_wish
Current state: $status"
    fi
    scratch "$CWD" && exit 0
    if cargo_root "$CWD"; then
        root="$R"
        [ -n "$KIT" ] || exit 0
        context SessionStart "Rust gate: this Rust repository ($root) is NOT under the gate yet, and edits to Rust files are blocked until it is. Before changing any code run: \"$KIT_SHOWN/scripts/adopt.sh\" \"$root\" — then read AGENTS.md and docs/rust-kit/refactor.md there. (Commit or stash uncommitted work first; the script refuses a dirty tree.)"
    fi
    exit 0
}

# ── UserPromptSubmit ─────────────────────────────────────────────────────────
do_prompt() {
    switched_off "$CWD" && exit 0
    if [ "$CWD_IN_KIT" -eq 0 ]; then
        if gate_root "$CWD"; then
            remember "$R" # the repository already told Claude the rules at session start
            exit 0
        fi
        cargo_root "$CWD" && exit 0
    fi
    [ -n "$KIT" ] || exit 0
    if printf '%s' "$PROMPT" | grep -Eiq '(^|[^a-z])(rust|cargo|tokio|axum|tonic|sqlx|rustc|clippy)([^a-z]|$)|\.rs([^a-z]|$)|Cargo\.toml'; then
        context UserPromptSubmit "Rust gate: Rust work goes through the rust-hyper-optimizer skill ($KIT_SHOWN/SKILL.md — read it first). New project: \"$KIT_SHOWN/scripts/new-project.sh\" <dir> [--kind service|lib|cli|worker|engine] [--name <binary>] [--no-pg], in a directory outside the kit folder. Existing repository: \"$KIT_SHOWN/scripts/adopt.sh\" <repo>. Hand-written Cargo.toml files, cargo new, and Rust edits outside a gated repository are blocked by a hook."
    fi
    exit 0
}

# ── PreToolUse ───────────────────────────────────────────────────────────────
RE_RELOCK='gate\.sh["'"'"']?[[:space:]]+(relock|baseline)([[:space:];&|]|$)'
# Work the local speed tool does in milliseconds, which the model would otherwise do with
# many shell steps and read back as pages of text.
RE_GIT_COUNT='git[[:space:]]([^|;&]*[[:space:]])?diff[[:space:]][^|;&]*--(shortstat|numstat|stat)'
# Only where gate.sh is the command being run: at the start or after a separator, after a
# shell or wrapper (with its flags), after variable assignments. A command that merely names
# the file (grep, sed, an editor, a copy) is not a gate run.
RE_GATE_RUN='(^|[;&|(]|(bash|sh|zsh|time|nohup|exec)([[:space:]]+-[A-Za-z]+)*[[:space:]])[[:space:]]*([A-Za-z_][A-Za-z0-9_]*=[^[:space:]]*[[:space:]]+)*("[^"]*gate\.sh"|'"'"'[^'"'"']*gate\.sh'"'"'|[^[:space:];&|"'"'"']*gate\.sh)([[:space:]]+(fast|mutants))?[[:space:]]*($|[;&|<>]|[0-9]>)'
RE_CLIPPY='(^|[;&|[:space:]])cargo[[:space:]]+(\+[^[:space:]]+[[:space:]]+)?clippy([[:space:]]|$)'
RE_CAT_ONE='^[[:space:]]*(cat|bat|less)[[:space:]]+[^|;&<>]*\.rs[[:space:]]*$'
# A source file longer than this is read through its map, then in parts.
BIG_FILE=300
RE_FIND_RS='(^|[;&|[:space:]])find[[:space:]][^|;&]*-name[[:space:]]+["'"'"']?\*\.rs'
RE_WC_RS='(wc[[:space:]]+-l|xargs[[:space:]]+wc)'
RE_CAT_ALL='(find|git[[:space:]]+ls-files)[^|]*\.rs[^|]*\|[[:space:]]*xargs[[:space:]]+(cat|head)'
RE_PUSH_SKIP='(^|[;&|[:space:]])git[[:space:]]([^;&|]*[[:space:]])?push[[:space:]]([^;&|]*[[:space:]])?--no-verify'
RE_HOOKS_PATH='core\.hooksPath'
RE_CARGO_NEW='(^|[;&|[:space:]])cargo[[:space:]]+(new|init)([[:space:]]|$)'

# A long Rust source file is not read whole: its map shows what it offers, and the part
# that matters is read with an offset and a limit. Reading everything costs tokens on every
# turn that follows, for lines that were not needed.
big_file_check() { # big_file_check <path>
    local file="$1" lines
    file="${file%\"}"
    file="${file#\"}"
    file="${file%\'}"
    file="${file#\'}"
    case "$file" in /*) ;; *) file="$CWD/$file" ;; esac
    [ -f "$file" ] || return 0
    lines="$(awk 'END { print NR }' "$file" 2>/dev/null)"
    case "$lines" in '' | *[!0-9]*) return 0 ;; esac
    [ "$lines" -gt "$BIG_FILE" ] || return 0
    deny "This file has $lines lines. Do not read it whole: \"$KIT_SHOWN/scripts/hydra\" map --path ${file#"$CWD"/} lists everything it offers in a few lines, then read only the part you need with offset and limit."
}

do_pre() {
    local path dir real root rel base first
    case "$TOOL" in
        mcp__hydra__hydra_edit | mcp__hydra__hydra_rename | mcp__hydra__hydra_rewrite)
            # hydra's own edits land in the session's repository, or the one its `repo`
            # argument names. They are edits like any other: only under the gate, and the
            # repository is remembered so that the Stop hook holds the turn to the gate. hydra
            # itself refuses policy files and ungated repositories as well; this is the guard
            # saying it first.
            hydra_target || deny "hydra's repo argument names no directory: $HREPO"
            local target="$R"
            if [ -z "$HREPO" ]; then [ "$CWD_IN_KIT" -eq 1 ] && exit 0; fi
            switched_off "$target" && exit 0
            if gate_root "$target"; then
                remember "$R"
                exit 0
            fi
            deny "hydra edits only repositories under the gate. Adopt this one first: \"$KIT_SHOWN/scripts/adopt.sh\" <repo>, then read AGENTS.md there."
            ;;
        Edit | Write | MultiEdit | NotebookEdit)
            [ -n "$FILE" ] || exit 0
            case "$FILE" in
                /*) path="$FILE" ;;
                *) path="$CWD/$FILE" ;;
            esac
            base="${path##*/}"
            # The opt-out marker is the owner's switch, wherever it would be created.
            [ "$base" = ".rust-gate-off" ] &&
                deny ".rust-gate-off exempts a repository from the Rust gate, and only the repository owner creates it. Continue under the gate, or ask the user."
            existing_dir "${path%/*}"
            dir="$R"
            # The kit may be reached through the skills link: compare real locations.
            physical "$dir"
            real="${R%/}/${path#"${dir%/}"/}"
            if in_kit "$path" || in_kit "$real"; then
                [ "$CWD_IN_KIT" -eq 1 ] && exit 0
                deny "This file belongs to the rust-hyper-optimizer kit ($KIT), which every project's gate and these hooks come from. It is changed only in a session opened in the kit folder itself. If the kit is wrong, tell the user what and why; do not edit it from here."
            fi
            switched_off "$dir" && exit 0
            if gate_root "$dir"; then
                root="$R"
                rel="${path#"$root"/}"
                case "$rel" in
                    gate.sh | clippy.toml | deny.toml | rust-toolchain.toml | rustfmt.toml | .cargo/config.toml | \
                        .gate-lock | .gate-baseline | .gate-pass | .gate-run | .claude/settings.json | .claude/hooks/* | .githooks/*)
                        deny "$rel is part of the locked gate policy and belongs to the repository owner. Fix the code so it satisfies the rule; do not change the rule. If the rule itself is wrong for this task, stop and ask the user (only they run ./gate.sh relock)."
                        ;;
                    .sqlx/*)
                        deny ".sqlx/ is generated by the gate from the live database schema and is never written by hand. Change the query in the code and run ./gate.sh; it refreshes .sqlx/ itself."
                        ;;
                esac
                remember "$root"
                exit 0
            fi
            case "$base" in
                *.rs | Cargo.toml) ;;
                *) exit 0 ;;
            esac
            scratch "$path" && exit 0
            [ -n "$KIT" ] || exit 0
            if cargo_root "$dir"; then
                deny "This Rust repository ($R) is not under the gate, so Rust edits here are blocked. Run: \"$KIT_SHOWN/scripts/adopt.sh\" \"$R\" (it refuses a dirty git tree: commit or stash first), then read AGENTS.md and docs/rust-kit/refactor.md there and continue. (If the user wants this repository left alone, they create .rust-gate-off in it themselves.)"
            fi
            if [ "$base" = "Cargo.toml" ]; then
                deny "New Rust projects are scaffolded, not hand-written. Run: \"$KIT_SHOWN/scripts/new-project.sh\" <dir> [--kind service|lib|cli|worker|engine] [--name <binary>] [--no-pg] with a directory outside the kit folder — then read AGENTS.md there and replace the example slice. Read $KIT_SHOWN/SKILL.md first if you have not."
            fi
            exit 0
            ;;
        Read)
            [ -n "$KIT" ] || exit 0
            case "$FILE" in *.rs) ;; *) exit 0 ;; esac
            [ -z "$LIMIT" ] || exit 0
            case "$FILE" in
                /*) path="$FILE" ;;
                *) path="$CWD/$FILE" ;;
            esac
            existing_dir "${path%/*}"
            gate_root "$R" || exit 0
            big_file_check "$path"
            exit 0
            ;;
        Bash)
            [ -n "$CMD" ] || exit 0
            # The gate's own records and the opt-out marker: readable, never hand-written.
            case "$CMD" in
                *.gate-lock* | *.gate-baseline* | *.gate-pass* | *.gate-run* | *.rust-gate-off*)
                    first="${CMD#"${CMD%%[![:space:]]*}"}"
                    first="${first%%[[:space:]]*}"
                    case "$first" in
                        git | cat | head | tail | less | wc | ls | stat | diff | grep | rg)
                            case "$CMD" in *[\>\;\|\&]*) ;; *) exit 0 ;; esac
                            ;;
                    esac
                    [ "$CWD_IN_KIT" -eq 1 ] && names_kit && exit 0
                    deny ".gate-lock, .gate-baseline, .gate-pass, .gate-run and .rust-gate-off are written only by gate.sh or by the repository owner. Run ./gate.sh and fix what it reports instead."
                    ;;
            esac
            switched_off "$CWD" && exit 0
            note_roots
            if [[ "$CMD" =~ $RE_RELOCK ]]; then
                if [ "$CWD_IN_KIT" -eq 1 ]; then
                    names_kit && exit 0
                    deny "./gate.sh relock and ./gate.sh baseline are the repository owner's commands. To relock the kit's own template, name it by its full path: GATE_IN_KIT=1 \"$KIT/template/gate.sh\" relock. In a project, fix the code; if its policy really must change, ask the user to run the command themselves."
                fi
                deny "./gate.sh relock and ./gate.sh baseline are the repository owner's commands: they accept a policy change or reset the lint ratchet. Do not run them to make a failure go away. Fix the code; if the policy really must change, stop and ask the user to run the command themselves."
            fi
            # The pre-push hook is the backstop: it is neither skipped nor routed around.
            if [[ "$CMD" =~ $RE_PUSH_SKIP ]]; then
                deny "git push --no-verify skips the pre-push hook, the check that nothing leaves this checkout without a passing gate. Run the full gate (hydra gate) and push normally; if the push must go out unverified, the user does it."
            fi
            if [[ "$CMD" =~ $RE_HOOKS_PATH ]]; then
                deny "core.hooksPath decides whether the pre-push backstop runs; it is the repository owner's setting. Leave it as it is."
            fi
            if [[ "$CMD" =~ $RE_CARGO_NEW ]]; then
                [ "$CWD_IN_KIT" -eq 0 ] && gate_root "$CWD" && exit 0 # a new member crate inside a gated workspace
                scratch "$CWD" && exit 0
                [ -n "$KIT" ] || exit 0
                deny "New Rust projects are scaffolded, not created with cargo new. Run: \"$KIT_SHOWN/scripts/new-project.sh\" <dir> [--kind service|lib|cli|worker|engine] [--name <binary>] [--no-pg] with a directory outside the kit folder — then read AGENTS.md there."
            fi
            if [ -n "$KIT" ]; then
                if [[ "$CMD" =~ $RE_GIT_COUNT ]]; then
                    deny "Count changed lines with the speed tool, not with git: \"$KIT_SHOWN/scripts/hydra\" count <target-branch> [repo] prints the total the way AGENTS.md counts it (without lock files, .sqlx and deleted files) in milliseconds. For the diff itself use git diff without --shortstat or --numstat."
                fi
                if [[ "$CMD" =~ $RE_CAT_ALL ]]; then
                    deny "Do not read every source file. \"$KIT_SHOWN/scripts/hydra\" map [repo] prints the public surface of the whole repository, one line per item, in a few thousand tokens. Read a single file only when you need its body."
                fi
                if [[ "$CMD" =~ $RE_GATE_RUN ]] && [[ "$CMD" != *relock* ]] && [[ "$CMD" != *baseline* ]]; then
                    deny "Run the gate through the speed tool: \"$KIT_SHOWN/scripts/hydra\" gate [repo] [--fast]. It runs the same gate, prints only the verdict, the failing sections and the seconds per phase, and answers in milliseconds when the tree has already passed. Environment variables such as GATE_LINT=<lint> work in front of it. ./gate.sh verified, fingerprint and arch are fine to run directly."
                fi
                if [[ "$CMD" =~ $RE_CLIPPY ]] && gate_root "$CWD"; then
                    deny "Do not run clippy by hand in a gated repository: \"$KIT_SHOWN/scripts/hydra\" check [repo] [--base <branch>] runs the gate's own lint passes, with the same flags, and prints only the problems in the files you changed (at most 40 lines, compile errors in full). Raw clippy output is many times longer and uses different flags."
                fi
                if [[ "$CMD" =~ $RE_FIND_RS ]] && [[ "$CMD" != *-exec* ]] && [[ "$CMD" != *-newer* ]]; then
                    deny "Do not list Rust files with find: \"$KIT_SHOWN/scripts/hydra\" map [repo] [--path <dir>] lists every file with the public items in it, so you see what exists and where, in a fraction of the tokens."
                fi
                if [[ "$CMD" =~ $RE_CAT_ONE ]]; then
                    big_file_check "${CMD#*[[:space:]]}"
                fi
                if [[ "$CMD" =~ $RE_WC_RS ]] && [[ "$CMD" == *.rs* ]]; then
                    deny "Do not count lines of Rust with wc. \"$KIT_SHOWN/scripts/hydra\" count <target-branch> [repo] counts what changed, and \"$KIT_SHOWN/scripts/hydra\" map [repo] shows what exists."
                fi
            fi
            exit 0
            ;;
    esac
    exit 0
}

# ── Stop ─────────────────────────────────────────────────────────────────────
do_stop() {
    local roots="" root out base now n pending="" detail="" skipped="" running="" blocked="" odd=""
    [ -f "$STATE/$SESSION.roots" ] && roots="$(cat "$STATE/$SESSION.roots")"
    if [ "$CWD_IN_KIT" -eq 0 ] && gate_root "$CWD" && ! known_root "$R"; then
        roots="$roots
$R"
    fi
    case "$roots" in *[![:space:]]*) ;; *) exit 0 ;; esac

    while IFS= read -r root; do
        [ -n "$root" ] && [ -x "$root/gate.sh" ] || continue
        switched_off "$root" && continue
        physical "$root"
        in_kit "$R" && continue
        in_hydra_state "$R" && continue
        out="$(cd "$root" && ./gate.sh verified 2>&1 | head -1)"
        case "$out" in
            verified*)
                case "$out" in *SKIPPED*) skipped="$out" ;; esac
                continue
                ;;
            "not verified"*) ;;
            *)
                # Not an answer this guard understands: say so instead of passing silently.
                odd="$root: ${out:-no answer from ./gate.sh verified}"
                continue
                ;;
        esac
        # Unverified. Only this session's own changes are this session's job.
        root_id "$root"
        base="$STATE/$SESSION.$R.base"
        now="$(fingerprint "$root")"
        if [ ! -s "$base" ]; then
            printf '%s' "$now" >"$base"
            continue
        fi
        [ "$(cat "$base")" = "$now" ] && continue
        case "$out" in
            "not verified: blocked"*)
                blocked="$root (${out#not verified: blocked: })"
                continue
                ;;
        esac
        if gate_running "$root"; then
            running="$root"
            continue
        fi
        pending="$root"
        detail="$out"
    done <<EOF
$roots
EOF

    if [ -z "$pending" ]; then
        rm -f "$STATE/$SESSION.pushes"
        [ -n "$blocked" ] &&
            tell_user "⚠ Rust gate is BLOCKED in $blocked. Claude cannot fix this in code: run ./gate.sh setup there once and start Docker, then tell Claude to continue. This work is NOT verified."
        [ -n "$running" ] &&
            tell_user "Rust gate is still running in $running. This work is not verified until it prints GATE PASS."
        if [ -n "$odd" ] && [ ! -f "$STATE/$SESSION.oddnote" ]; then
            : >"$STATE/$SESSION.oddnote"
            tell_user "rust-guard could not read the gate's state, so this stop was NOT checked ($odd)."
        fi
        if [ -n "$skipped" ] && [ ! -f "$STATE/$SESSION.skipnote" ]; then
            : >"$STATE/$SESSION.skipnote"
            tell_user "Rust gate passed, but with steps skipped because a tool is missing — run ./gate.sh setup once to enable them. ($skipped)"
        fi
        exit 0
    fi

    n=0
    [ "$ACTIVE" = "true" ] && [ -f "$STATE/$SESSION.pushes" ] && read -r n <"$STATE/$SESSION.pushes"
    case "$n" in '' | *[!0-9]*) n=0 ;; esac
    if [ "$n" -lt "$PUSHES" ]; then
        echo $((n + 1)) >"$STATE/$SESSION.pushes"
        hold "Rust code in $pending changed in this session and has not passed the gate ($detail). You are not done. Run the full gate there now with \"$KIT_SHOWN/scripts/hydra\" gate <repo> (not --fast; it runs ./gate.sh and prints only what matters). A cold build can take ten minutes: give it the time, or run it in the background and wait for it; never start a second run. Fix what it lists and repeat until it prints GATE PASS, then report with the gate's summary line. Do not ask the user to run it for you. If it prints GATE BLOCKED, or you truly cannot continue without a decision from the user, say exactly what is needed and why, and stop."
    fi
    rm -f "$STATE/$SESSION.pushes"
    tell_user "⚠ Rust gate NOT passed in $pending ($detail). Claude stopped with unverified changes — do not treat this work as done."
}

# After an edit: the compile and lint problems it left, placed in their items, handed back
# without being asked for (SWE-agent's lint-on-edit, measured as fewer failed edits). Silent
# when there are none, outside a gated repository, or without the kit's hydra.
do_post() {
    local root="" out
    [ -n "$KIT" ] || exit 0
    case "$TOOL" in
        mcp__hydra__hydra_edit | mcp__hydra__hydra_rename | mcp__hydra__hydra_rewrite)
            # A plan wrote nothing: there is nothing new to check.
            case "$TOOL" in
                mcp__hydra__hydra_rename | mcp__hydra__hydra_rewrite) [ "$APPLIED" = "true" ] || exit 0 ;;
            esac
            hydra_target && gate_root "$R" && root="$R"
            ;;
        Edit | Write | MultiEdit)
            case "$FILE" in *.rs) ;; *) exit 0 ;; esac
            existing_dir "${FILE%/*}"
            gate_root "$R" && root="$R"
            ;;
        *) exit 0 ;;
    esac
    [ -n "$root" ] || exit 0
    switched_off "$root" && exit 0
    out="$("$KIT/scripts/hydra" check "$root" --new --budget 15 2>/dev/null)" && exit 0
    [ -n "$out" ] || exit 0
    # A context field holds at most 10,000 characters; the answer is kept far below that.
    # Whole lines only: a problem cut in the middle reads as a different one.
    context PostToolUse "hydra check after this edit (fix these before going on):
$(printf '%s\n' "$out" | awk '{ n += length($0) + 1; if (n > 2000) { print "… (more: hydra check)"; exit } print }')"
}

case "$EVENT" in
    session) do_session ;;
    prompt) do_prompt ;;
    pre) do_pre ;;
    post) do_post ;;
    stop) do_stop ;;
    *) echo "usage: rust-guard.sh session|prompt|pre|post|stop  (reads the hook JSON on stdin)" >&2 ;;
esac
exit 0
