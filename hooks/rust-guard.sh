#!/usr/bin/env bash
# rust-guard.sh — Claude Code hooks that hold Rust work to the gate.
#
#   rust-guard.sh session   SessionStart      tell Claude where this repository stands
#   rust-guard.sh prompt    UserPromptSubmit  point a Rust request at the kit
#   rust-guard.sh pre       PreToolUse        refuse what would bypass the kit
#   rust-guard.sh post      PostToolUse       note whether this session's shell command changed code
#   rust-guard.sh stop      Stop              refuse "done" while code this session changed is unverified
#
# The harness runs these, not the model, so they hold whether or not the model remembers
# a rule. Input is the hook JSON on stdin; output is the hook JSON protocol on stdout.
# The script always exits 0 and fails open with a visible message: a broken guard must
# never brick a session.
#
# The guard is opt-in. It applies only under the paths the owner has enabled, one absolute
# path per line (a directory and everything below it, or one file), in
#   ~/.claude/rust-guard/enabled        (or $CLAUDE_CONFIG_DIR/rust-guard/enabled)
# and under the same paths in every linked git worktree of the repository they are in.
# Everywhere else each event prints nothing and exits 0, as if the kit were not installed.
# The one thing it does everywhere is keep that list the owner's: Claude may not write it
# or run the commands that change it.
#
# Owner controls:
#   scripts/kit.sh enable|disable <path>   add or remove an enabled path
#   scripts/kit.sh list                    show the enabled paths
#   scripts/kit.sh off | on                switch the guard off everywhere, and back on
#   RUST_GUARD=off               switch the guard off (environment variable)
#   touch <repo>/.rust-gate-off  exempt one repository inside an enabled path
#   RUST_GUARD_PUSHES=2          times Stop pushes back before letting go with a warning
#   RUST_GUARD_SCRATCH=a:b       path prefixes inside enabled paths where ungated Rust is allowed
#
# This runs before every tool call, so it is written for speed: the enabled list is read
# and the "nothing to do here" answer is reached with shell built-ins only; paths are walked
# with built-ins, and the helpers answer in $R instead of printing (no subshell each).
set -u
: "${HOME:=/}"
EVENT="${1:-}"
[ "${RUST_GUARD:-on}" = "off" ] && exit 0
CLAUDE_DIR="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
LIST_DIR="$CLAUDE_DIR/rust-guard"

# ── where am I running from, and where do I apply ────────────────────────────
# Installed for the user: this file lives in the kit, and the owner's list decides where it
# applies. Copied into a repository (.claude/hooks/): there is no kit and no list, and the
# copy applies to the project that carries it, nowhere else.
SELF="${0%/*}"
[ "$SELF" != "$0" ] || SELF="."
ENABLED=()
N_ENABLED=0
KIT=""
if [ -f "$SELF/../SKILL.md" ] && [ -f "$SELF/../template/gate.sh" ]; then
    KIT="kit"
    if [ ! -e "$LIST_DIR/off" ] && [ -r "$LIST_DIR/enabled" ]; then
        while IFS= read -r line || [ -n "$line" ]; do
            case "$line" in /?*) ;; *) continue ;; esac
            ENABLED[N_ENABLED]="${line%/}"
            N_ENABLED=$((N_ENABLED + 1))
        done <"$LIST_DIR/enabled"
    fi
    # Nothing is enabled: say nothing, at the cost of starting this shell. Only a tool call
    # that could touch the owner's list is looked at.
    if [ "$N_ENABLED" -eq 0 ]; then
        [ "$EVENT" = "pre" ] || exit 0
        IFS= read -r -d '' INPUT || :
        case "$INPUT" in *rust-guard* | *kit.sh*) ;; *) exit 0 ;; esac
    else
        IFS= read -r -d '' INPUT || :
    fi
    SELF="$(cd -P "$SELF" 2>/dev/null && pwd)"
    KIT="${SELF%/*}"
else
    # A repository's own copy stands down when the user-level guard is installed, so each
    # event is handled exactly once, by the newest logic, and where the owner's list says.
    if grep -q 'rust-guard.sh' "$CLAUDE_DIR/settings.json" 2>/dev/null; then
        exit 0
    fi
    SELF="$(cd -P "$SELF" 2>/dev/null && pwd)"
    ENABLED[0]="${SELF%/.claude/hooks}"
    N_ENABLED=1
    IFS= read -r -d '' INPUT || :
fi

# Hooks run in the app's environment, which may not have the PATH of the user's shell.
PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin"
export PATH
command -v jq >/dev/null 2>&1 || {
    # Without jq the input cannot be read. Say so only when it names an enabled path.
    i=0
    while [ "$i" -lt "$N_ENABLED" ]; do
        case "$INPUT" in *"${ENABLED[i]}"*)
            printf '%s\n' '{"systemMessage":"rust-guard: jq is not installed, so the Rust gate is NOT being enforced. Install jq (brew install jq / apt-get install jq)."}'
            exit 0
            ;;
        esac
        i=$((i + 1))
    done
    exit 0
}

CWD="" SESSION="none" TOOL="" FILE="" CMD="" ACTIVE="false" PROMPT=""
eval "$(printf '%s' "$INPUT" | jq -r '@sh "CWD=\(.cwd // "") SESSION=\((.session_id // "none") | gsub("[^A-Za-z0-9._-]"; "_")) TOOL=\(.tool_name // "") FILE=\(.tool_input.file_path // .tool_input.notebook_path // "") CMD=\((.tool_input.command // "")[0:4000]) ACTIVE=\(.stop_hook_active // false) PROMPT=\((.prompt // "")[0:2000])"' 2>/dev/null)"
[ -n "$CWD" ] || CWD="${CLAUDE_PROJECT_DIR:-$PWD}"
case "$CWD" in ?*/) CWD="${CWD%/}" ;; esac

STATE="${TMPDIR:-/tmp}/rust-guard-${UID:-0}"
SCRATCH="${RUST_GUARD_SCRATCH-}"
PUSHES="${RUST_GUARD_PUSHES:-2}"
POLICY='gate.sh, clippy.toml, deny.toml, rust-toolchain.toml, rustfmt.toml, .cargo/config.toml, .claude/settings.json, .claude/hooks/, .githooks/, the lint and profile tables in Cargo.toml'

# The standing rule, given at session start inside an enabled path.
RULE="All Rust work here goes through the rust-hyper-optimizer skill, and hooks enforce it: read $KIT/SKILL.md first. New project: scaffold with \"$KIT/scripts/new-project.sh\" <dir> [--kind service|lib|cli|worker|engine] [--name <binary>] [--no-pg]; never hand-write a workspace or use cargo new. Existing repository without gate.sh: run \"$KIT/scripts/adopt.sh\" <repo> before changing code. Repository with gate.sh: its AGENTS.md is the contract, and work is done only when ./gate.sh prints GATE PASS. Merge requests: about 1,500-2,000 changed lines each; larger only when the functionality cannot be split. The gate's policy files and ./gate.sh relock / baseline are the owner's, and so is the list of paths the kit applies to. When a rule or a hook blocks you, fix the code or ask the user. Never work around it."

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
        template | template/* | references | references/* | scripts | scripts/* | hooks | hooks/* | evals | evals/* | bricks | bricks/*) return 0 ;;
        */*) return 1 ;;
        *.md | VERSION) return 0 ;;
    esac
    return 1
}
names_kit() { # the command spells out the kit's own location
    [ -n "$KIT" ] || return 1
    case "$CMD" in *"$KIT/"*) return 0 ;; esac
    return 1
}
# ── the enabled paths ────────────────────────────────────────────────────────
ENTRY=""
under() { # the path $1 is an enabled entry or lies below one; ENTRY = that entry
    local i=0
    while [ "$i" -lt "$N_ENABLED" ]; do
        ENTRY="${ENABLED[i]}"
        case "$1" in "$ENTRY" | "$ENTRY"/*) return 0 ;; esac
        i=$((i + 1))
    done
    return 1
}
# A linked git worktree is another checkout of the same repository: a path in it stands
# for the same path in the main checkout, which is the one the list names.
in_main() { # R = the path $1 as it is in the main checkout, when $1 lies in a linked git worktree
    local top line="" main
    existing_dir "$1"
    up_find "$R" .git || return 1
    top="$R"
    [ -f "$top/.git" ] || return 1
    IFS= read -r line <"$top/.git" || [ -n "$line" ] || return 1
    case "$line" in "gitdir: "*/.git/worktrees/*) ;; *) return 1 ;; esac
    main="${line#gitdir: }"
    main="${main%/.git/worktrees/*}"
    case "$main" in
        /*) ;;
        *) main="$(cd -P "$top/$main" 2>/dev/null && pwd)" || return 1 ;;
    esac
    R="$main${1#"$top"}"
}
enabled() { # the same, for $1 as given, with symbolic links resolved, or as it is in the main checkout
    under "$1" && return 0
    local dir p="$1"
    existing_dir "$1"
    dir="$R"
    physical "$dir"
    if [ "$R" != "$dir" ]; then
        p="${R%/}${1#"${dir%/}"}"
        under "$p" && return 0
    fi
    in_main "$p" && under "$R"
}
covers() { # the gated repository $1 lies under an enabled entry, or holds one
    enabled "$1" && return 0
    local i=0 root="$1"
    in_main "$1" && root="$R"
    while [ "$i" -lt "$N_ENABLED" ]; do
        case "${ENABLED[i]}" in "$1"/* | "$root"/*) return 0 ;; esac
        i=$((i + 1))
    done
    return 1
}
adopt_target() { # R = the crate or workspace to adopt for the enabled path $1, never one outside the enabled paths
    cargo_root "$1" || return 1
    enabled "$R" && return 0
    up_find "$1" Cargo.toml && enabled "$R"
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
CWD_REAL="$R"
CWD_ON=0
CWD_ENTRY=""
if under "$CWD" || enabled "$CWD_REAL"; then
    CWD_ON=1
    CWD_ENTRY="$ENTRY"
fi
CWD_IN_KIT=0
setup() { # called once an event is known to concern an enabled path
    [ -d "$STATE" ] || mkdir -p "$STATE" 2>/dev/null
    in_kit "$CWD_REAL" && CWD_IN_KIT=1
    return 0
}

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
remember() { # note a gated repository this session works in (Stop looks at these)
    known_root "$1" && return 0
    printf '%s\n' "$1" >>"$STATE/$SESSION.roots"
}
# Who changed the code. A Stop holds only the session that changed code itself; another
# session's work in the same folder is that session's job. A session's own change is:
#   - an Edit/Write/MultiEdit/NotebookEdit of a file the gate's fingerprint covers (*.rs,
#     *.toml, Cargo.lock, *.sql, *.proto), seen in its own PreToolUse;
#   - a shell command whose run changed that fingerprint: PreToolUse notes it before the
#     command, PostToolUse compares after it. Without PostToolUse installed the comparison
#     happens at the session's next tool call or Stop (a wider window, which can take in
#     another session's edits made meanwhile). Commands that only read are not noted.
# The mark is a file per session and repository; its time says when. A full gate pass
# recorded after it covers it.
counts_for_gate() { # the file name $1 is one the gate's fingerprint covers
    case "$1" in
        *.rs | *.toml | Cargo.lock | *.sql | *.proto) return 0 ;;
    esac
    return 1
}
own_change() { # this session changed code in the repository $1, now
    root_id "$1"
    printf '%s\n' "$1" >"$STATE/$SESSION.$R.changed"
}
changed_since_pass() { # this session changed code in $1 and no full pass was recorded after it
    local mark kind=""
    root_id "$1"
    mark="$STATE/$SESSION.$R.changed"
    [ -f "$mark" ] || return 1
    [ -f "$1/.gate-pass" ] || return 0
    read -r _ kind _ <"$1/.gate-pass" 2>/dev/null
    case "$kind" in full | ci) ;; *) return 0 ;; esac
    # A pass in the same second as the change does not count: the change may be after it.
    [ "$1/.gate-pass" -nt "$mark" ] && return 1
    return 0
}
# A shell command only reads when every part of it starts with a reader and nothing is
# redirected into a file. Anything else may write.
reads_only() {
    local rest seg word sub
    rest="$(printf '%s' "$CMD" | sed -E 's/[0-9]*>&[0-9]+//g; s#[0-9]*>+[[:space:]]*/dev/null##g')"
    case "$rest" in *\>* | *\`* | *'$('*) return 1 ;; esac
    while IFS= read -r seg; do
        seg="${seg#"${seg%%[![:space:]]*}"}"
        [ -n "$seg" ] || continue
        word="${seg%%[[:space:]]*}"
        sub="${seg#"$word"}"
        sub="${sub#"${sub%%[![:space:]]*}"}"
        sub="${sub%%[[:space:]]*}"
        case "$word" in
            cd | pushd | popd | pwd | ls | cat | head | tail | less | more | wc | stat | file | grep | egrep | fgrep | rg | tree | du | df | which | type | echo | printf | jq | true | test | '[' | sort | uniq | cut | tr | basename | dirname | realpath | readlink | date) ;;
            find) case "$seg" in *-delete* | *-exec* | *-ok* | *-fprint*) return 1 ;; esac ;;
            sed | awk) case "$seg" in *' -i'* | *system* | *'print >'*) return 1 ;; esac ;;
            git)
                case "$sub" in
                    status | log | diff | show | rev-parse | ls-files | grep | blame | describe | shortlog | reflog | remote | fetch | merge-base | cat-file | branch | tag | config) ;;
                    -C) ;;
                    *) return 1 ;;
                esac
                case "$seg" in *' -C '*) case "$seg" in *' status'* | *' log'* | *' diff'* | *' show'* | *' rev-parse'* | *' ls-files'*) ;; *) return 1 ;; esac ;; esac
                ;;
            ./gate.sh | gate.sh)
                case "$sub" in verified | fingerprint | mutants-scope | doctor | arch) ;; *) return 1 ;; esac
                ;;
            cargo)
                case "$sub" in metadata | tree | --version | -V | search | locate-project | pkgid) ;; *) return 1 ;; esac
                ;;
            *) return 1 ;;
        esac
    done <<EOF
$(printf '%s\n' "$rest" | awk '{ gsub(/&&|\|\||;|\|/, "\n"); print }')
EOF
    return 0
}
note_shell() { # before a shell command that may write: the fingerprint of each repository it concerns
    local root
    while IFS= read -r root; do
        [ -n "$root" ] || continue
        root_id "$root"
        printf '%s\n%s\n' "$root" "$(fingerprint "$root")" >"$STATE/$SESSION.$R.shell"
    done <<EOF
$NOTED
EOF
}
settle_shell() { # after it (or at the next event): a changed fingerprint was this session's change
    local f root before now
    for f in "$STATE/$SESSION".*.shell; do
        [ -f "$f" ] || continue
        { IFS= read -r root && IFS= read -r before; } <"$f"
        rm -f "$f"
        [ -n "$root" ] && [ -d "$root" ] || continue
        now="$(fingerprint "$root")"
        [ "$now" = "$before" ] || own_change "$root"
    done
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
# The directories a `cargo new` / `cargo init` in the command would create or fill: its path
# arguments, made absolute against the session's folder. Options and their values are skipped.
new_targets() {
    printf '%s\n' "$CMD" | grep -oE '(^|[;&|[:space:]])cargo[[:space:]]+(new|init)[^;&|]*' | awk -v cwd="$CWD" -v q="'" '
        {
            skip = 0; seen = 0
            for (i = 1; i <= NF; i++) {
                w = $i
                if (!seen) { if (w == "new" || w == "init") seen = 1; continue }
                if (skip) { skip = 0; continue }
                if (w ~ /^--(name|vcs|edition|registry|color|config|lib-name)$/ || w == "-Z") { skip = 1; continue }
                if (w ~ /^-/) continue
                gsub("^[\"" q "]|[\"" q "]$", "", w)
                if (w == "") continue
                if (w ~ /^\//) print w; else print cwd "/" w
            }
        }'
}
# Only repositories under an enabled path count. BACKSTOP says one of them is its own git
# repository, where the kit's pre-push hook is in force.
NAMED=""
NOTED=""
BACKSTOP=0
note_roots() {
    local p
    if [ "$CWD_ON" -eq 1 ] && [ "$CWD_IN_KIT" -eq 0 ] && gate_root "$CWD"; then
        remember "$R"
        NOTED="$R"
        [ -e "$R/.git" ] && BACKSTOP=1
    fi
    [ -n "$NAMED" ] || return 0
    while IFS= read -r p; do
        [ -n "$p" ] || continue
        enabled "$p" || continue
        existing_dir "$p"
        p="$R"
        physical "$p"
        in_kit "$R" && continue
        if gate_root "$p"; then
            remember "$R"
            case "
$NOTED
" in *"
$R
"*) ;; *) NOTED="$NOTED
$R" ;; esac
            [ -e "$R/.git" ] && BACKSTOP=1
        fi
    done <<EOF
$NAMED
EOF
}

# ── SessionStart ─────────────────────────────────────────────────────────────
do_session() {
    [ "$CWD_ON" -eq 1 ] || exit 0
    setup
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
        context SessionStart "Rust gate: this repository ($root) is under the rust-hyper-optimizer gate. AGENTS.md there is the contract: read it before changing code, and write the code its rules and docs/rust-kit/ pages describe, with the crates they name. Done means GATE PASS from ./gate.sh (./gate.sh fast while iterating), and a Stop hook holds you to it; report that line. Policy files ($POLICY) and the gate's relock and baseline commands are the owner's: fix the code instead. The gate's setup installs tools: only when the user says so. Merge requests: about 1,500-2,000 changed lines each, each passing the gate on its own; larger only when the functionality cannot be split, and the description says why. When a rule or a hook blocks you, fix the code or ask the user. Never work around it.${KIT:+ The kit and its skill are at $KIT (SKILL.md).}
Current state: $status"
    fi
    scratch "$CWD" && exit 0
    [ -n "$KIT" ] || exit 0
    if adopt_target "$CWD"; then
        root="$R"
        context SessionStart "Rust gate: this Rust repository ($root) is NOT under the gate yet, and edits to Rust files are blocked until it is. Before changing any code run: \"$KIT/scripts/adopt.sh\" \"$root\" — then read AGENTS.md and docs/rust-kit/refactor.md there. (Commit or stash uncommitted work in it first; the script refuses a dirty tree.) $RULE"
    fi
    context SessionStart "Rust gate: this folder is one the owner enabled for the rust-hyper-optimizer kit ($CWD_ENTRY). $RULE"
}

# ── UserPromptSubmit ─────────────────────────────────────────────────────────
do_prompt() {
    [ "$CWD_ON" -eq 1 ] || exit 0
    setup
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
        context UserPromptSubmit "Rust gate: Rust work here goes through the rust-hyper-optimizer skill ($KIT/SKILL.md — read it first). New project: \"$KIT/scripts/new-project.sh\" <dir> [--kind service|lib|cli|worker|engine] [--name <binary>] [--no-pg], in a directory outside the kit folder. Existing repository: \"$KIT/scripts/adopt.sh\" <repo>. Hand-written Cargo.toml files, cargo new, and Rust edits outside a gated repository are blocked by a hook here."
    fi
    exit 0
}

# ── PreToolUse ───────────────────────────────────────────────────────────────
# The guard protects what is not Claude's to change: the owner's gate policy and its commands,
# the kit, the backstop, and the way projects start. How Claude reads, counts or searches is
# never refused.
RE_KIT_SWITCH='(^|[/[:space:];&|"'"'"'])kit\.sh["'"'"']?[[:space:]]+(enable|disable|on|off)([[:space:];&|"'"'"']|$)'
RE_EJECT='(^|[/[:space:];&|"'"'"'])eject\.sh["'"'"']?[[:space:]]([^;&|]*[[:space:]])?--apply([[:space:];&|]|$)'
RE_RELOCK='gate\.sh["'"'"']?[[:space:]]+(relock|baseline)([[:space:];&|]|$)'
RE_PUSH_SKIP='(^|[;&|[:space:]])git[[:space:]]([^;&|]*[[:space:]])?push[[:space:]]([^;&|]*[[:space:]])?--no-verify'
RE_HOOKS_PATH='core\.hooksPath'
RE_CARGO_NEW='(^|[;&|[:space:]])cargo[[:space:]]+(new|init)([[:space:]]|$)'

do_pre() {
    local path dir real root rel base first on p
    # A shell command noted earlier and not settled by PostToolUse: settle it now.
    for p in "$STATE/$SESSION".*.shell; do
        [ -f "$p" ] && settle_shell
        break
    done
    case "$TOOL" in
        Edit | Write | MultiEdit | NotebookEdit)
            [ -n "$FILE" ] || exit 0
            case "$FILE" in
                /*) path="$FILE" ;;
                *) path="$CWD/$FILE" ;;
            esac
            base="${path##*/}"
            existing_dir "${path%/*}"
            dir="$R"
            # A path may run through a symbolic link: compare real locations too.
            physical "$dir"
            real="${R%/}/${path#"${dir%/}"/}"
            # The list of enabled paths is the owner's. This holds everywhere.
            case "$path|$real" in
                "$LIST_DIR"/* | *"|$LIST_DIR"/* | */rust-guard/enabled | */rust-guard/enabled"|"* | */rust-guard/off | */rust-guard/off"|"*)
                    deny "$LIST_DIR holds the list of paths the rust-hyper-optimizer kit applies to, and its off switch. Only the owner changes them, with the kit's scripts/kit.sh. If the kit should apply somewhere else, or not here, ask the user."
                    ;;
            esac
            on=0
            if under "$path" || enabled "$real"; then on=1; fi
            [ "$on" -eq 1 ] || [ "$CWD_ON" -eq 1 ] || exit 0
            setup
            # The opt-out marker is the owner's switch.
            [ "$on" -eq 1 ] && [ "$base" = ".rust-gate-off" ] &&
                deny ".rust-gate-off exempts a repository from the Rust gate, and only the repository owner creates it. Continue under the gate, or ask the user."
            if in_kit "$path" || in_kit "$real"; then
                [ "$CWD_IN_KIT" -eq 1 ] && exit 0
                deny "This file belongs to the rust-hyper-optimizer kit ($KIT), which every project's gate and these hooks come from. It is changed only in a session opened in the kit folder itself. If the kit is wrong, tell the user what and why; do not edit it from here."
            fi
            # A file outside the enabled paths is none of the kit's business.
            [ "$on" -eq 1 ] || exit 0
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
                counts_for_gate "$base" && own_change "$root"
                exit 0
            fi
            case "$base" in
                *.rs | Cargo.toml) ;;
                *) exit 0 ;;
            esac
            scratch "$path" && exit 0
            [ -n "$KIT" ] || exit 0
            if adopt_target "$dir"; then
                deny "This Rust repository ($R) is not under the gate, so Rust edits here are blocked. Run: \"$KIT/scripts/adopt.sh\" \"$R\" (it refuses uncommitted changes in it: commit or stash first), then read AGENTS.md and docs/rust-kit/refactor.md there and continue. (If the user wants this repository left alone, they create .rust-gate-off in it themselves.)"
            fi
            if cargo_root "$dir"; then
                deny "This file is under a path the owner enabled for the rust-hyper-optimizer kit, but the crate it belongs to ($R) is not under the gate and lies outside the enabled paths. Do not adopt it yourself: stop and ask the user."
            fi
            if [ "$base" = "Cargo.toml" ]; then
                deny "New Rust projects are scaffolded, not hand-written. Run: \"$KIT/scripts/new-project.sh\" <dir> [--kind service|lib|cli|worker|engine] [--name <binary>] [--no-pg] with a directory outside the kit folder — then read AGENTS.md there and replace the example slice. Read $KIT/SKILL.md first if you have not."
            fi
            exit 0
            ;;
        Bash)
            [ -n "$CMD" ] || exit 0
            # The list of enabled paths is the owner's: readable, changed only by the owner.
            # This holds everywhere, and is all the guard does outside the enabled paths.
            case "$CMD" in
                *rust-guard/enabled* | *rust-guard/off* | *"$LIST_DIR"* | *.claude/rust-guard*)
                    first="${CMD#"${CMD%%[![:space:]]*}"}"
                    first="${first%%[[:space:]]*}"
                    case "$first" in
                        git | cat | head | tail | less | wc | ls | stat | diff | grep | rg)
                            case "$CMD" in *\>*) first="" ;; esac
                            ;;
                        *) first="" ;;
                    esac
                    [ -n "$first" ] ||
                        deny "$LIST_DIR holds the list of paths the rust-hyper-optimizer kit applies to, and its off switch. Only the owner changes them, with the kit's scripts/kit.sh. If the kit should apply somewhere else, or not here, ask the user."
                    ;;
            esac
            if [[ "$CMD" =~ $RE_KIT_SWITCH ]]; then
                deny "kit.sh enable, disable, on and off decide where the rust-hyper-optimizer kit applies, and they are the owner's commands (kit.sh list is yours to run). If the kit should apply somewhere else, or not here, ask the user to run the command."
            fi
            # Everything below concerns enabled paths only: the folder the command runs in,
            # or a path it names.
            case "$CMD" in */* | *cd[[:space:]]* | *pushd[[:space:]]* | *-C[[:space:]]*) NAMED="$(named_paths)" ;; esac
            # `cargo new` into an enabled folder counts wherever the session is, also when the
            # folder does not exist yet. NEW_AT = the first enabled place it would be created in.
            NEW_AT=""
            if [[ "$CMD" =~ $RE_CARGO_NEW ]]; then
                while IFS= read -r p; do
                    if [ -n "$p" ] && enabled "$p"; then
                        NEW_AT="$p"
                        break
                    fi
                done <<EOF
$(new_targets)
$NAMED
EOF
                [ -n "$NEW_AT" ] || [ "$CWD_ON" -eq 0 ] || NEW_AT="$CWD"
            fi
            on="$CWD_ON"
            [ -z "$NEW_AT" ] || on=1
            if [ "$on" -eq 0 ] && [ -n "$NAMED" ]; then
                while IFS= read -r p; do
                    if [ -n "$p" ] && enabled "$p"; then
                        on=1
                        break
                    fi
                done <<EOF
$NAMED
EOF
            fi
            [ "$on" -eq 1 ] || exit 0
            setup
            # Taking the kit out of a project is the owner's step; listing what it would do is not.
            if [[ "$CMD" =~ $RE_EJECT ]]; then
                deny "eject.sh --apply takes the kit out of a project, and it is the owner's command. Run it without --apply to show what it would remove, and ask the user to run it."
            fi
            # The gate's own records and the opt-out marker: readable, never hand-written.
            case "$CMD" in
                *.gate-lock* | *.gate-baseline* | *.gate-pass* | *.gate-run* | *.rust-gate-off*)
                    first="${CMD#"${CMD%%[![:space:]]*}"}"
                    first="${first%%[[:space:]]*}"
                    # A reader (git, cat, grep …) may pipe or chain; only a redirect writes.
                    case "$first" in
                        git | cat | head | tail | less | wc | ls | stat | diff | grep | rg)
                            case "$CMD" in *\>*) ;; *) exit 0 ;; esac
                            ;;
                    esac
                    [ "$CWD_IN_KIT" -eq 1 ] && names_kit && exit 0
                    deny ".gate-lock, .gate-baseline, .gate-pass, .gate-run and .rust-gate-off are written only by gate.sh or by the repository owner. Run ./gate.sh and fix what it reports instead."
                    ;;
            esac
            switched_off "$CWD" && exit 0
            note_roots
            [ -n "$NOTED" ] && ! reads_only && note_shell
            if [[ "$CMD" =~ $RE_RELOCK ]]; then
                if [ "$CWD_IN_KIT" -eq 1 ]; then
                    names_kit && exit 0
                    deny "./gate.sh relock and ./gate.sh baseline are the repository owner's commands. To relock the kit's own template, name it by its full path: GATE_IN_KIT=1 \"$KIT/template/gate.sh\" relock. In a project, fix the code; if its policy really must change, ask the user to run the command themselves."
                fi
                deny "./gate.sh relock and ./gate.sh baseline are the repository owner's commands: they accept a policy change or reset the lint ratchet. Do not run them to make a failure go away. Fix the code; if the policy really must change, stop and ask the user to run the command themselves."
            fi
            # The pre-push hook is the backstop: it is neither skipped nor routed around. It
            # exists only where the gated project is its own git repository; a project in a
            # subfolder of someone else's repository leaves that repository's git alone.
            if [ "$BACKSTOP" -eq 1 ] && [[ "$CMD" =~ $RE_PUSH_SKIP ]]; then
                deny "git push --no-verify skips the pre-push hook, the check that nothing leaves this checkout without a passing gate. Run the full gate (./gate.sh) and push normally; if the push must go out unverified, the user does it."
            fi
            if [ "$BACKSTOP" -eq 1 ] && [[ "$CMD" =~ $RE_HOOKS_PATH ]]; then
                deny "core.hooksPath decides whether the pre-push backstop runs; it is the repository owner's setting. Leave it as it is."
            fi
            if [ -n "$NEW_AT" ]; then
                if [ "$CWD_IN_KIT" -eq 0 ] || [ "$NEW_AT" != "$CWD" ]; then
                    gate_root "$NEW_AT" && exit 0 # a new member crate inside a gated workspace
                fi
                scratch "$NEW_AT" && exit 0
                [ -n "$KIT" ] || exit 0
                deny "New Rust projects are scaffolded, not created with cargo new. Run: \"$KIT/scripts/new-project.sh\" <dir> [--kind service|lib|cli|worker|engine] [--name <binary>] [--no-pg] with a directory outside the kit folder — then read AGENTS.md there."
            fi
            exit 0
            ;;
    esac
    exit 0
}

# ── PostToolUse ──────────────────────────────────────────────────────────────
do_post() {
    local f
    for f in "$STATE/$SESSION".*.shell; do
        [ -f "$f" ] && settle_shell
        break
    done
    exit 0
}

# ── Stop ─────────────────────────────────────────────────────────────────────
do_stop() {
    local roots="" root out n pending="" detail="" skipped="" running="" blocked="" odd=""
    [ "$CWD_ON" -eq 1 ] || [ -f "$STATE/$SESSION.roots" ] || exit 0
    setup
    settle_shell
    [ -f "$STATE/$SESSION.roots" ] && roots="$(cat "$STATE/$SESSION.roots")"
    if [ "$CWD_ON" -eq 1 ] && [ "$CWD_IN_KIT" -eq 0 ] && gate_root "$CWD" && ! known_root "$R"; then
        roots="$roots
$R"
    fi
    case "$roots" in *[![:space:]]*) ;; *) exit 0 ;; esac

    while IFS= read -r root; do
        [ -n "$root" ] && [ -x "$root/gate.sh" ] || continue
        covers "$root" || continue # disabled since this session met it
        switched_off "$root" && continue
        physical "$root"
        in_kit "$R" && continue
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
        # Unverified. Only this session's own changes are this session's job: code another
        # session changed, or that was already so, holds nobody here.
        changed_since_pass "$root" || continue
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
        hold "Rust code in $pending changed in this session (by its own edits or shell commands) and has not passed the gate ($detail). You are not done. Run the full gate there now: cd into it and run ./gate.sh (not ./gate.sh fast). A cold build can take ten minutes: give it the time, or run it in the background and wait for it; never start a second run. Fix what it lists and repeat until it prints GATE PASS, then report with the gate's summary line. Do not ask the user to run it for you. If it prints GATE BLOCKED, or you truly cannot continue without a decision from the user, say exactly what is needed and why, and stop."
    fi
    rm -f "$STATE/$SESSION.pushes"
    tell_user "⚠ Rust gate NOT passed in $pending ($detail). Claude stopped with unverified changes — do not treat this work as done."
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
