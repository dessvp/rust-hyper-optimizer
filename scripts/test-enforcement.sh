#!/usr/bin/env bash
# test-enforcement.sh — tests for hooks/rust-guard.sh and scripts/install-claude.sh.
#
# No Claude session and no build is needed: each hook is fed the JSON the harness would
# send, and the answer is checked. Everything runs in a temporary directory with its own
# CLAUDE_CONFIG_DIR, so the real ~/.claude is never read or written. The directory has a
# space in its name on purpose: real projects live under paths like "Application Support".
#
# The kit is opt-in. The first part runs with the test directory ($W) and the kit folder
# enabled, and checks what the guard enforces there. "Opt-in" then checks a second
# directory ($O) that is not enabled: every event must be silent in it.
set -u

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d "${TMPDIR:-/tmp}/kit enforce.XXXXXX")"
W="$(cd -P "$W" && pwd)"
O="$(mktemp -d "${TMPDIR:-/tmp}/kit outside.XXXXXX")"
O="$(cd -P "$O" && pwd)"
DUMMY=""
trap '[ -n "$DUMMY" ] && kill "$DUMMY" 2>/dev/null; rm -rf "${W:?}" "${O:?}"' EXIT
export CLAUDE_CONFIG_DIR="$W/claude"
export TMPDIR="$W/tmp"
mkdir -p "$TMPDIR"
export RUST_GUARD_SCRATCH="" # these tests live in a temp dir: do not exempt it
unset RUST_GUARD RUST_GUARD_PUSHES CLAUDE_PROJECT_DIR
GUARD="$KIT/hooks/rust-guard.sh"
KITSH="$KIT/scripts/kit.sh"
LIST="$CLAUDE_CONFIG_DIR/rust-guard/enabled"
PASS=0
FAIL=0

check() { # check <label> <allow | deny:text | context:text | hold | warn:text> <output>
    local label="$1" want="$2" out="$3" ok=1 kind text
    kind="${want%%:*}"
    text="${want#*:}"
    case "$kind" in
        allow) [ -z "$out" ] || ok=0 ;;
        deny) printf '%s' "$out" | jq -e --arg t "$text" '.hookSpecificOutput.permissionDecision == "deny" and (.hookSpecificOutput.hookEventName == "PreToolUse") and (.hookSpecificOutput.permissionDecisionReason | contains($t))' >/dev/null 2>&1 || ok=0 ;;
        context) printf '%s' "$out" | jq -e --arg t "$text" '.hookSpecificOutput.additionalContext | contains($t)' >/dev/null 2>&1 || ok=0 ;;
        hold) printf '%s' "$out" | jq -e '.decision == "block" and (.reason | length > 20)' >/dev/null 2>&1 || ok=0 ;;
        warn) printf '%s' "$out" | jq -e --arg t "$text" '.systemMessage | contains($t)' >/dev/null 2>&1 || ok=0 ;;
    esac
    if [ "$ok" -eq 1 ]; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        printf 'FAIL  %s\n      wanted %s\n      got    %s\n' "$label" "$want" "${out:-<nothing>}"
    fi
}
is() { # is <label> <command...>: the command must succeed
    local label="$1"
    shift
    if "$@" >/dev/null 2>&1; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL  $label"; fi
}

quiet() { # quiet <label> <event> <json>: as if the kit were not installed — no output, exit 0, no state kept
    local label="$1" out rc
    out="$(printf '%s' "$3" | TMPDIR="$O/tmp" "$GUARD" "$2" 2>&1)"
    rc=$?
    if [ -z "$out" ] && [ "$rc" -eq 0 ] && [ -z "$(ls -A "$O/tmp")" ]; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        printf 'FAIL  %s\n      wanted silence\n      got    exit %s, state: %s, output: %s\n' "$label" "$rc" "$(find "$O/tmp" -mindepth 1 -maxdepth 1 -exec basename {} \; | tr '\n' ' ')" "${out:-<nothing>}"
        rm -rf "${O:?}/tmp" && mkdir -p "$O/tmp" # one failure is one failure
    fi
}

read_call() { jq -cn --arg f "$1" --arg l "$2" --arg c "$3" --arg s "${4:-s1}" '{hook_event_name: "PreToolUse", tool_name: "Read", tool_input: ({file_path: $f} + (if $l == "" then {} else {limit: ($l | tonumber)} end)), cwd: $c, session_id: $s}'; }
edit() { jq -cn --arg t "${3:-Edit}" --arg f "$1" --arg c "$2" --arg s "${4:-s1}" '{hook_event_name: "PreToolUse", tool_name: $t, tool_input: {file_path: $f}, cwd: $c, session_id: $s}'; }
bash_call() { jq -cn --arg cmd "$1" --arg c "$2" --arg s "${3:-s1}" '{hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: {command: $cmd}, cwd: $c, session_id: $s}'; }
stop() { jq -cn --arg c "$1" --argjson a "$2" --arg s "${3:-s1}" '{hook_event_name: "Stop", cwd: $c, stop_hook_active: $a, session_id: $s}'; }
start() { jq -cn --arg c "$1" --arg s "${2:-s1}" '{hook_event_name: "SessionStart", source: "startup", cwd: $c, session_id: $s}'; }
prompt() { jq -cn --arg p "$1" --arg c "$2" --arg s "${3:-s1}" '{hook_event_name: "UserPromptSubmit", prompt: $p, cwd: $c, session_id: $s}'; }
run() { printf '%s' "$2" | "${3:-$GUARD}" "$1"; }
# The guard as a GUI app would run it: no shell profile, a minimal PATH.
bare() { printf '%s' "$2" | env -i HOME="$HOME" PATH=/usr/bin:/bin:/usr/sbin:/sbin TMPDIR="$TMPDIR" CLAUDE_CONFIG_DIR="$CLAUDE_CONFIG_DIR" RUST_GUARD_SCRATCH="" "$GUARD" "$1"; }
fp() { (cd "$G" && ./gate.sh fingerprint); }
mode() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; } # GNU form first, then BSD
stamp() { (cd "$1" && printf '%s %s %s\n%s\n' "$(./gate.sh fingerprint)" "${2:-full}" "2026-01-01T00:00:00Z" "${3:-GATE PASS · test}" >.gate-pass); }

# ── fixtures ─────────────────────────────────────────────────────────────────
G="$W/gated"
U="$W/ungated"
N="$W/plain"
"$KIT/scripts/new-project.sh" "$G" --name gated --no-pg >/dev/null 2>&1 || { echo "FAIL  could not scaffold the gated fixture"; exit 1; }
mkdir -p "$U/src" "$N"
seq 1 400 | sed 's/^/pub const C/;s/$/: u8 = 0;/' >"$W/big.rs"
# A source file past the guard's limit, inside the gated fixture.
seq 1 700 | sed 's|^|// line |' >"$G/crates/adapters/src/long_table.rs"
printf '[package]\nname = "ungated"\nversion = "0.1.0"\nedition = "2021"\n' >"$U/Cargo.toml"
echo 'pub fn f() {}' >"$U/src/lib.rs"
# The kit applies where the owner enabled it: here, the test directory and the kit folder.
"$KITSH" enable "$W" >/dev/null
"$KITSH" enable "$KIT" >/dev/null

# ── PreToolUse: an ungated repository, a new project, unrelated files ────────
check "edit .rs in an ungated repo is denied" "deny:adopt.sh" "$(run pre "$(edit "$U/src/lib.rs" "$U")")"
check "write a new .rs in an ungated repo is denied" "deny:not under the gate" "$(run pre "$(edit "$U/src/new.rs" "$U" Write)")"
check "edit Cargo.toml in an ungated repo is denied" "deny:adopt.sh" "$(run pre "$(edit "$U/Cargo.toml" "$U")")"
check "relative path is resolved against cwd" "deny:adopt.sh" "$(run pre "$(edit "src/lib.rs" "$U")")"
check "hand-written Cargo.toml for a new project is denied" "deny:new-project.sh" "$(run pre "$(edit "$N/svc/Cargo.toml" "$N" Write)")"
check "a markdown file anywhere is allowed" "allow" "$(run pre "$(edit "$N/notes.md" "$N" Write)")"
check "a lone .rs with no crate around it is allowed" "allow" "$(run pre "$(edit "$N/snippet.rs" "$N" Write)")"
check "non-Rust file in an ungated repo is allowed" "allow" "$(run pre "$(edit "$U/README.md" "$U" Write)")"
check "cargo new outside a gated repo is denied" "deny:new-project.sh" "$(run pre "$(bash_call "cargo new svc" "$N")")"
check "cargo init after cd is denied" "deny:new-project.sh" "$(run pre "$(bash_call "mkdir x && cd x && cargo init --lib" "$N")")"
check "building an ungated repo is allowed" "allow" "$(run pre "$(bash_call "cargo build && cargo test" "$U")")"
check "a command that merely mentions cargo is allowed" "allow" "$(run pre "$(bash_call "echo cargo newsletter" "$N")")"

# ── PreToolUse: a gated repository ───────────────────────────────────────────
check "edit code in a gated repo is allowed" "allow" "$(run pre "$(edit "$G/crates/domain/src/order.rs" "$G")")"
check "edit Cargo.toml in a gated repo is allowed (the gate guards the lint tables)" "allow" "$(run pre "$(edit "$G/Cargo.toml" "$G")")"
check "new file in a new directory of a gated repo is allowed" "allow" "$(run pre "$(edit "$G/crates/domain/src/new/mod.rs" "$G" Write)")"
for policy in gate.sh clippy.toml deny.toml rust-toolchain.toml rustfmt.toml .cargo/config.toml .gate-lock .gate-baseline .gate-pass .gate-run .claude/settings.json .claude/hooks/rust-guard.sh; do
    check "edit $policy in a gated repo is denied" "deny:locked gate policy" "$(run pre "$(edit "$G/$policy" "$G" Write)")"
done
check "the model cannot create the opt-out marker in a gated repo" "deny:only the repository owner" "$(run pre "$(edit "$G/.rust-gate-off" "$G" Write)")"
check "./gate.sh relock is denied" "deny:owner" "$(run pre "$(bash_call "./gate.sh relock" "$G")")"
check "eject.sh --apply is the owner's" "deny:owner's command" "$(run pre "$(bash_call "\"$KIT/scripts/eject.sh\" . --apply" "$G")")"
check "so is it with --all first" "deny:owner's command" "$(run pre "$(bash_call "scripts/eject.sh --all --apply \"$G\"" "$KIT")")"
check "its dry run is Claude's to run" "allow" "$(run pre "$(bash_call "\"$KIT/scripts/eject.sh\" ." "$G")")"
check "bash gate.sh baseline after cd is denied" "deny:owner" "$(run pre "$(bash_call "cd $G && bash gate.sh baseline" "$N")")"
check "./gate.sh runs directly" "allow" "$(run pre "$(bash_call "./gate.sh" "$G")")"
check "./gate.sh fast with a variable and a pipe runs too" "allow" "$(run pre "$(bash_call "GATE_LINT=unwrap ./gate.sh fast 2>&1 | tail -20" "$G")")"
check "bash gate.sh runs too" "allow" "$(run pre "$(bash_call "bash gate.sh" "$G")")"
check "the gate chained after a build runs too" "allow" "$(run pre "$(bash_call "cargo build && ./gate.sh" "$G")")"
check "./gate.sh mutants runs too" "allow" "$(run pre "$(bash_call "./gate.sh mutants" "$G")")"
check "the gate by its full path after a cd runs too" "allow" "$(run pre "$(bash_call "cd $G && \"$G/gate.sh\"" "$N")")"
check "naming gate.sh in grep is not a gate run" "allow" "$(run pre "$(bash_call "grep -n step_lint gate.sh" "$G")")"
check "nor in a copy or a syntax check" "allow" "$(run pre "$(bash_call "cp gate.sh /tmp/x && diff gate.sh /tmp/x" "$G")")"
post_call() { jq -cn --arg t "$1" --arg f "$2" --arg c "$3" '{hook_event_name: "PostToolUse", tool_name: $t, tool_input: {file_path: $f}, cwd: $c, session_id: "s1"}'; }
check "after an edit to a non-Rust file, the post hook says nothing" "allow" "$(run post "$(post_call Edit "$G/notes.md" "$G")")"
check "after an edit in an ungated repo, nothing either" "allow" "$(run post "$(post_call Edit "$U/src/lib.rs" "$U")")"
check "git push --no-verify is denied" "deny:pre-push" "$(run pre "$(bash_call "git push --no-verify origin main" "$G")")"
check "so is moving the hooks path" "deny:hooksPath" "$(run pre "$(bash_call "git config core.hooksPath /dev/null" "$G")")"
check "and per command" "deny:hooksPath" "$(run pre "$(bash_call "git -c core.hooksPath=x push" "$G")")"
check "a plain push is allowed (the hook decides)" "allow" "$(run pre "$(bash_call "git push origin main" "$G")")"
check "editing the pre-push hook is denied" "deny:policy" "$(run pre "$(edit "$G/.githooks/pre-push" "$G")")"
check "./gate.sh verified is allowed" "allow" "$(run pre "$(bash_call "./gate.sh verified" "$G")")"
check "./gate.sh arch is allowed" "allow" "$(run pre "$(bash_call "./gate.sh arch" "$G")")"
check "./gate.sh fingerprint is allowed" "allow" "$(run pre "$(bash_call "./gate.sh fingerprint" "$G")")"
check "clippy runs by hand in a gated repo" "allow" "$(run pre "$(bash_call "cargo clippy --workspace --all-targets" "$G")")"
check "clippy with a toolchain selector runs too" "allow" "$(run pre "$(bash_call "cargo +nightly clippy" "$G")")"
check "clippy outside a gated repo is the owner's business" "allow" "$(run pre "$(bash_call "cargo clippy" "$N")")"
check "cargo test and cargo check stay available" "allow" "$(run pre "$(bash_call "cargo test -p domain order && cargo check" "$G")")"
check "git diff --stat runs" "allow" "$(run pre "$(bash_call "git diff --stat main" "$G")")"
check "a long source file is read whole when Claude chooses" "allow" "$(run pre "$(read_call "$G/crates/adapters/src/long_table.rs" "" "$G")")"
check "a short one too" "allow" "$(run pre "$(read_call "$G/crates/adapters/src/http.rs" "" "$G")")"
check "the same by a relative path" "allow" "$(run pre "$(read_call "crates/adapters/src/long_table.rs" "" "$G")")"
check "with a limit it is allowed" "allow" "$(run pre "$(read_call "$G/crates/adapters/src/http.rs" 80 "$G")")"
check "a short source file is allowed" "allow" "$(run pre "$(read_call "$G/crates/domain/src/lib.rs" "" "$G")")"
check "a long document is allowed" "allow" "$(run pre "$(read_call "$G/AGENTS.md" "" "$G")")"
check "a long Rust file outside a gated repo is allowed" "allow" "$(run pre "$(read_call "$W/big.rs" "" "$N")")"
check "cat of a long source file runs" "allow" "$(run pre "$(bash_call "cat crates/adapters/src/long_table.rs" "$G")")"
check "listing Rust files with find runs" "allow" "$(run pre "$(bash_call "find crates -name '*.rs'" "$G")")"
check "find with -exec is left alone" "allow" "$(run pre "$(bash_call "find . -name '*.rs' -exec grep -l unsafe {} +" "$G")")"
check "find for other files is left alone" "allow" "$(run pre "$(bash_call "find . -name '*.toml'" "$G")")"
check "the session context names the gate and its fast mode" "context:./gate.sh fast" "$(run session "$(start "$G" s2)")"
check "cat of a short source file is allowed" "allow" "$(run pre "$(bash_call "cat crates/domain/src/lib.rs" "$G")")"
check "overwriting the ratchet is denied" "deny:written only by gate.sh" "$(run pre "$(bash_call "echo 0 > .gate-baseline" "$G")")"
check "deleting the pass stamp is denied" "deny:written only by gate.sh" "$(run pre "$(bash_call "rm -f .gate-pass" "$G")")"
check "creating the opt-out marker is denied" "deny:written only by gate.sh" "$(run pre "$(bash_call "touch .rust-gate-off" "$G")")"
check "faking a running gate is denied" "deny:written only by gate.sh" "$(run pre "$(bash_call "echo 1 > .gate-run" "$G")")"
check "hand-editing the generated query data is denied" "deny:generated by the gate" "$(run pre "$(edit "$G/.sqlx/query-1.json" "$G" Write)")"
check "reading the lock is allowed" "allow" "$(run pre "$(bash_call "cat .gate-lock" "$G")")"
check "git add of the lock is allowed" "allow" "$(run pre "$(bash_call "git add .gate-lock Cargo.toml" "$G")")"
check "git add -A is allowed" "allow" "$(run pre "$(bash_call "git add -A && git commit -m wip" "$G")")"
check "cargo new for a member crate inside a gated repo is allowed" "allow" "$(run pre "$(bash_call "cargo new crates/extra --lib" "$G")")"

# ── owner controls and exemptions ────────────────────────────────────────────
check "the model cannot create the opt-out marker in an ungated repo" "deny:only the repository owner" "$(run pre "$(edit "$U/.rust-gate-off" "$U" Write)")"
check "nor with a shell command" "deny:written only by gate.sh" "$(run pre "$(bash_call "touch .rust-gate-off" "$U")")"
check "RUST_GUARD=off disables the guard" "allow" "$(RUST_GUARD=off run pre "$(edit "$U/src/lib.rs" "$U")")"
touch "$U/.rust-gate-off"
check ".rust-gate-off exempts a repository" "allow" "$(run pre "$(edit "$U/src/lib.rs" "$U")")"
rm "$U/.rust-gate-off"
check "scratch prefixes allow ungated Rust" "allow" "$(RUST_GUARD_SCRATCH="$W" run pre "$(edit "$U/src/lib.rs" "$U")")"
check "scratch prefixes do not unlock a gated repo's policy" "deny:locked gate policy" "$(RUST_GUARD_SCRATCH="$W" run pre "$(edit "$G/clippy.toml" "$G")")"

# ── the speed tool replaces shell work ───────────────────────────────────────
check "git diff --shortstat runs" "allow" "$(run pre "$(bash_call "git diff --shortstat main...HEAD" "$G")")"
check "so does --numstat with -C" "allow" "$(run pre "$(bash_call "git -C $G diff --numstat main" "$N")")"
check "find piped to cat runs" "allow" "$(run pre "$(bash_call "find . -name '*.rs' | xargs cat" "$G")")"
check "counting Rust with wc runs" "allow" "$(run pre "$(bash_call "find crates -name '*.rs' | xargs wc -l" "$G")")"
check "an ordinary git diff is allowed" "allow" "$(run pre "$(bash_call "git diff HEAD~1 -- crates" "$G")")"
check "wc on a document is allowed" "allow" "$(run pre "$(bash_call "wc -l README.md" "$G")")"
check "git log and status are allowed" "allow" "$(run pre "$(bash_call "git status --short && git log --oneline -3" "$G")")"

# ── the kit folder itself ────────────────────────────────────────────────────
check "a session opened in the kit folder can maintain it: edit" "allow" "$(run pre "$(edit "$KIT/template/gate.sh" "$KIT")")"
check "and by relative path" "allow" "$(run pre "$(edit "references/http.md" "$KIT")")"
check "and relock its template by full path" "allow" "$(run pre "$(bash_call "GATE_IN_KIT=1 \"$KIT/template/gate.sh\" relock" "$KIT")")"
check "a relative relock there is refused, with the way to do it" "deny:full path" "$(run pre "$(bash_call "cd template && ./gate.sh relock" "$KIT")")"
check "a session in the kit folder cannot relock a project" "deny:owner" "$(run pre "$(bash_call "cd \"$G\" && ./gate.sh relock" "$KIT")")"
check "kit files are not edited from a project session" "deny:kit folder itself" "$(run pre "$(edit "$KIT/template/gate.sh" "$G")")"
check "nor is the guard itself" "deny:kit folder itself" "$(run pre "$(edit "$KIT/hooks/rust-guard.sh" "$N" Write)")"
check "nor is the kit's template relocked from a project session" "deny:owner" "$(run pre "$(bash_call "$KIT/template/gate.sh relock" "$N")")"
check "the opt-out marker cannot be planted in the template" "deny:only the repository owner" "$(run pre "$(edit "$KIT/template/.rust-gate-off" "$KIT" Write)")"
check "the kit's scripts are the kit: a kit session may edit them" "allow" "$(run pre "$(edit "$KIT/scripts/selftest-behaviour.rs" "$KIT" Write)")"
check "and so may the template's Cargo.toml" "allow" "$(run pre "$(edit "$KIT/template/Cargo.toml" "$KIT" Write)")"
check "but not a session opened in a project" "deny:kit folder itself" "$(run pre "$(edit "$KIT/scripts/selftest-behaviour.rs" "$G")")"
check "the kit's bricks are the kit too" "allow" "$(run pre "$(edit "$KIT/bricks/lifecycle/src/lib.rs" "$KIT" Write)")"
check "and are not edited from a project session" "deny:kit folder itself" "$(run pre "$(edit "$KIT/bricks/lifecycle/src/lib.rs" "$G")")"
check "a project hand-written inside the kit folder is not exempt" "deny:new-project.sh" "$(run pre "$(edit "$KIT/zz-inside/Cargo.toml" "$KIT" Write)")"
is "new-project.sh refuses a target inside the kit" sh -c "! '$KIT/scripts/new-project.sh' '$KIT/zz-inside' && [ ! -e '$KIT/zz-inside' ]"
is "adopt.sh refuses a repository inside the kit" sh -c "! '$KIT/scripts/adopt.sh' '$KIT/template'"

# ── SessionStart and UserPromptSubmit ────────────────────────────────────────
check "session in a gated repo states the contract" "context:under the rust-hyper-optimizer gate" "$(run session "$(start "$G" s2)")"
check "session in an ungated repo names adopt.sh" "context:adopt.sh" "$(run session "$(start "$U" s2)")"
check "session in an enabled folder with no Rust yet gives the standing rule and the kit's path" "context:$KIT/SKILL.md" "$(run session "$(start "$N" s2)")"
check "and so does one in an ungated repo" "context:Never work around it" "$(run session "$(start "$U" s2)")"
check "and one in a gated repo" "context:Never work around it" "$(run session "$(start "$G" s2)")"
check "a Rust request outside any repo is pointed at the kit" "context:new-project.sh" "$(run prompt "$(prompt "build me a small Rust service with axum" "$N")")"
check "a request naming a .rs file is pointed at the kit" "context:rust-hyper-optimizer" "$(run prompt "$(prompt "port main.rs to async" "$N")")"
check "an unrelated request adds nothing" "allow" "$(run prompt "$(prompt "fix the trust issue in my python script" "$N")")"
check "a prompt inside a gated repo adds nothing (already told at start)" "allow" "$(run prompt "$(prompt "add a rust endpoint" "$G")")"
check "a session opened in the kit folder gets no repository contract" "allow" "$(run session "$(start "$KIT" s2)")"
check "but a Rust request there is still pointed at the scripts" "context:new-project.sh" "$(run prompt "$(prompt "build me a Rust service in ~/code/x" "$KIT")")"

# ── Stop ─────────────────────────────────────────────────────────────────────
run session "$(start "$G" st1)" >/dev/null
check "stop with nothing changed is allowed" "allow" "$(run stop "$(stop "$G" false st1)")"
own_edit() { run pre "$(edit "$1" "$2" Edit "$3")" >/dev/null; } # own_edit <file> <cwd> <session>: the session's own Edit
own_edit "$G/crates/domain/src/lib.rs" "$G" st1
echo '// changed by the test' >>"$G/crates/domain/src/lib.rs"
check "stop after an unverified change is held" "hold" "$(run stop "$(stop "$G" false st1)")"
check "second stop while still unverified is held again" "hold" "$(run stop "$(stop "$G" true st1)")"
check "third stop lets go with a warning to the user" "warn:NOT passed" "$(run stop "$(stop "$G" true st1)")"
check "a new turn starts the count again" "hold" "$(run stop "$(stop "$G" false st1)")"
check "RUST_GUARD_PUSHES=0 only warns" "warn:NOT passed" "$(RUST_GUARD_PUSHES=0 run stop "$(stop "$G" false st1)")"
stamp "$G" fast
check "a fast-gate pass does not count as done" "hold" "$(run stop "$(stop "$G" false st1)")"
stamp "$G" full
check "stop after a full gate pass is allowed" "allow" "$(run stop "$(stop "$G" false st1)")"
is "gate.sh verified agrees" sh -c "cd '$G' && ./gate.sh verified"
sleep 1 # the pass above and the change below fall in different seconds
own_edit "$G/crates/domain/src/lib.rs" "$G" st1
echo '// second change' >>"$G/crates/domain/src/lib.rs"
is "gate.sh verified notices a later change" sh -c "cd '$G' && ! ./gate.sh verified"
check "a change after the pass is held again" "hold" "$(run stop "$(stop "$G" false st1)")"
check "the guard works without the shell's environment: deny" "deny:locked gate policy" "$(bare pre "$(edit "$G/clippy.toml" "$G")")"
check "the guard works without the shell's environment: stop" "hold" "$(bare stop "$(stop "$G" false st1)")"
(exec -a gate.sh-in-progress sleep 60) &
DUMMY=$!
sleep 1
echo "$DUMMY" >"$G/.gate-run"
check "stop while a gate run is in progress is not held" "warn:still running" "$(run stop "$(stop "$G" false st1)")"
kill "$DUMMY" 2>/dev/null
wait "$DUMMY" 2>/dev/null
DUMMY=""
check "a record left by a run that died does not excuse the stop" "hold" "$(run stop "$(stop "$G" false st1)")"
echo "$$" >"$G/.gate-run"
check "nor does a live process that is not a gate (a reused process id)" "hold" "$(run stop "$(stop "$G" false st1)")"
rm -f "$G/.gate-run"
stamp "$G" blocked "SQL changed and no database is available to check it (missing: sqlx-cli 0.9.x)"
is "gate.sh verified reports a blocked gate" sh -c "cd '$G' && ./gate.sh verified | grep -q '^not verified: blocked: SQL changed'"
check "a blocked gate releases the stop and tells the user what is missing" "warn:BLOCKED" "$(run stop "$(stop "$G" false st1)")"
own_edit "$G/crates/domain/src/lib.rs" "$G" st1
echo '// change after the block' >>"$G/crates/domain/src/lib.rs"
check "a change after the block is held again" "hold" "$(run stop "$(stop "$G" false st1)")"
stamp "$G" full "GATE PASS · lint ok · deny SKIPPED(cargo-deny)"
check "a pass with skipped steps tells the user once" "warn:skipped" "$(run stop "$(stop "$G" false st1)")"
check "and stays quiet afterwards" "allow" "$(run stop "$(stop "$G" false st1)")"
# A session that started elsewhere but edited the gated repository by absolute path.
run pre "$(edit "$G/crates/domain/src/order.rs" "$N" Edit st2)" >/dev/null
echo '// third change' >>"$G/crates/domain/src/order.rs"
check "stop from another directory still covers the repo it edited" "hold" "$(run stop "$(stop "$N" false st2)")"
check "stop in a session that touched no Rust is allowed" "allow" "$(run stop "$(stop "$N" false st3)")"
# A session opened in the kit folder that builds a project elsewhere.
run pre "$(edit "$G/crates/domain/src/order.rs" "$KIT" Edit st4)" >/dev/null
echo '// kit-session change' >>"$G/crates/domain/src/order.rs"
check "a session opened in the kit folder is held for the project it edited" "hold" "$(run stop "$(stop "$KIT" false st4)")"
# Changes made only with shell commands.
run pre "$(bash_call "cd \"$G\" && sed -i.bak s/a/b/ crates/domain/src/lib.rs" "$N" st5)" >/dev/null
echo '// shell change' >>"$G/crates/domain/src/lib.rs"
check "a shell command that names a gated repo (quoted, with a space) registers it" "hold" "$(run stop "$(stop "$N" false st5)")"
run pre "$(bash_call "cd gated && cargo add serde" "$W" st6)" >/dev/null
echo '// another shell change' >>"$G/crates/domain/src/lib.rs"
check "so does a relative cd" "hold" "$(run stop "$(stop "$W" false st6)")"
run pre "$(bash_call "printf '%s' hello > \"$G/notes.txt\"" "$N" st7)" >/dev/null
check "a registered repo that did not change afterwards is not held" "allow" "$(run stop "$(stop "$N" false st7)")"
run pre "$(bash_call "ls /usr/bin | head -3" "$N" st8)" >/dev/null
check "an unrelated shell command registers nothing" "allow" "$(run stop "$(stop "$N" false st8)")"
# A gate this guard cannot read.
mkdir -p "$W/oldgate"
printf '#!/usr/bin/env bash\n# the single definition of done, from before `verified` existed\necho "usage: ./gate.sh [fast|ci]"\nexit 2\n' >"$W/oldgate/gate.sh"
chmod +x "$W/oldgate/gate.sh"
check "an unreadable gate state is reported, not passed silently" "warn:NOT checked" "$(run stop "$(stop "$W/oldgate" false st9)")"
check "and only once per session" "allow" "$(run stop "$(stop "$W/oldgate" false st9)")"
touch "$G/.rust-gate-off"
check ".rust-gate-off releases the stop hook too" "allow" "$(run stop "$(stop "$G" false st1)")"
rm "$G/.rust-gate-off"

# ── Stop holds only the session that changed the code ────────────────────────
# Two sessions in the same gated folder: a helper that edits, and one that only looks.
stamp "$G" full
sleep 1
run session "$(start "$G" look)" >/dev/null
run pre "$(bash_call "git status && cat crates/domain/src/lib.rs | head -3 && ./gate.sh verified" "$G" look)" >/dev/null
own_edit "$G/crates/domain/src/lib.rs" "$G" helper
echo '// the helper is half way' >>"$G/crates/domain/src/lib.rs"
check "the session that edited is held" "hold" "$(run stop "$(stop "$G" false helper)")"
check "a session that only read there is not, though its folder is the same" "allow" "$(run stop "$(stop "$G" false look)")"
check "nor a session that only started there" "allow" "$(run stop "$(stop "$G" false st1b)")"
check "an edit to a file the gate does not judge marks nothing" "allow" "$(run pre "$(edit "$G/README.md" "$G" Edit notes)")"
echo '// more of the helper' >>"$G/crates/domain/src/lib.rs"
check "so that session is not held for the helper's work" "allow" "$(run stop "$(stop "$G" false notes)")"
# A shell command that changes code is this session's change; PostToolUse settles it at once.
post_bash() { jq -cn --arg cmd "$1" --arg c "$2" --arg s "$3" '{hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: {command: $cmd}, cwd: $c, session_id: $s}'; }
run pre "$(bash_call "cargo fmt --all" "$G" fmt1)" >/dev/null
echo '// what the command changed' >>"$G/crates/domain/src/lib.rs"
run post "$(post_bash "cargo fmt --all" "$G" fmt1)" >/dev/null
check "a shell command that changed code holds its session" "hold" "$(run stop "$(stop "$G" false fmt1)")"
run pre "$(bash_call "cargo build" "$G" build1)" >/dev/null
run post "$(post_bash "cargo build" "$G" build1)" >/dev/null
echo '// another session, after that command ended' >>"$G/crates/domain/src/lib.rs"
check "one that changed nothing does not, whatever changed after it ended" "allow" "$(run stop "$(stop "$G" false build1)")"
run pre "$(bash_call "git log --oneline > \"$G/log.txt\"" "$G" redir)" >/dev/null
is "a redirect into a file is not a read: the command is noted" sh -c "ls '$TMPDIR'/rust-guard-*/redir.*.shell"
run pre "$(bash_call "git status" "$G" redir2)" >/dev/null
is "a read is not noted" sh -c "! ls '$TMPDIR'/rust-guard-*/redir2.*.shell"
# A full pass after a session's change covers it, even if someone else changes code later.
own_edit "$G/crates/domain/src/lib.rs" "$G" early
sleep 1
stamp "$G" full
sleep 1
echo '// someone else, after the pass' >>"$G/crates/domain/src/lib.rs"
check "a session whose change a later full pass covered is not held" "allow" "$(run stop "$(stop "$G" false early)")"
stamp "$G" fast
check "a fast pass does not cover it" "hold" "$(run stop "$(stop "$G" false early)")"
stamp "$G" full

# ── the gate's own bookkeeping (no build needed) ─────────────────────────────
a="$(fp)"
mkdir -p "$G/.claude/worktrees/w/crates" "$G/target/debug"
echo '{}' >"$G/.claude/settings.local.json"
echo 'fn in_a_worktree() {}' >"$G/.claude/worktrees/w/crates/x.rs"
echo 'fn generated() {}' >"$G/target/debug/generated.rs"
is "local agent settings, agent worktrees and build output do not change the fingerprint" test "$a" = "$(fp)"
echo 'pub fn odd() {}' >"$G/crates/domain/src/odd name.rs"
b="$(fp)"
is "a source file with a space in its name is fingerprinted" test "$a" != "$b"
echo '// more' >>"$G/crates/domain/src/odd name.rs"
c="$(fp)"
is "and so is a change to it" test "$b" != "$c"
mkdir -p "$G/crates/domain/src/target"
echo 'pub fn t() {}' >"$G/crates/domain/src/target/mod.rs"
is "a module directory named target is source, not build output" test "$c" != "$(fp)"
c="$(fp)"
echo '# changed' >>"$G/.claude/hooks/rust-guard.sh"
is "the agent hooks are part of the fingerprint" test "$c" != "$(fp)"
cp "$GUARD" "$G/.claude/hooks/rust-guard.sh"
rm -rf "$G/crates/domain/src/odd name.rs" "$G/crates/domain/src/target" "$G/.claude/worktrees" "$G/.claude/settings.local.json" "${G:?}/target"
(exec -a gate.sh-in-progress sleep 60) &
DUMMY=$!
sleep 1
echo "$DUMMY" >"$G/.gate-run"
second="$(cd "$G" && ./gate.sh fast 2>&1)"
second_rc=$?
is "a second gate run is refused while one is in progress" sh -c "[ $second_rc -eq 3 ] && printf '%s' \"\$1\" | grep -q 'already in progress'" _ "$second"
is "and leaves the first run's record alone" sh -c "[ \"\$(cat '$G/.gate-run')\" = '$DUMMY' ]"
kill "$DUMMY" 2>/dev/null
wait "$DUMMY" 2>/dev/null
DUMMY=""
rm -f "$G/.gate-run"

# ── the repository's own copy of the guard ───────────────────────────────────
COPY="$G/.claude/hooks/rust-guard.sh"
is "the scaffold carries the guard and its settings" test -x "$COPY" -a -f "$G/.claude/settings.json"
is "the scaffold's settings are valid and wire five hooks" jq -e '[.hooks[][] | .hooks[] | select(.command | contains("rust-guard.sh"))] | length == 5' "$G/.claude/settings.json"
is "the copy is identical to the kit's guard" cmp -s "$COPY" "$GUARD"
is "the scaffold keeps a reference copy of the worked slice" test -f "$G/docs/rust-kit/example/crates/domain/src/order.rs" -a ! -e "$G/docs/rust-kit/example/crates/domain/Cargo.toml"
is "the scaffold records the kit version" grep -q '^kit ' "$G/docs/rust-kit/VERSION"
check "in-repo copy protects the policy on a machine without the user install" "deny:locked gate policy" "$(run pre "$(edit "$G/clippy.toml" "$G")" "$COPY")"
sleep 1
run pre "$(edit "$G/crates/domain/src/lib.rs" "$G" Edit st1)" "$COPY" >/dev/null
echo '// changed under the in-repo copy' >>"$G/crates/domain/src/lib.rs"
check "in-repo copy holds an unverified stop" "hold" "$(run stop "$(stop "$G" false st1)" "$COPY")"
check "in-repo copy does not police other repositories" "allow" "$(run pre "$(edit "$U/src/lib.rs" "$U")" "$COPY")"

# ── opt-in: outside the enabled paths the kit is silent ───────────────────────
mkdir -p "$O/tmp" "$O/repo/src" "$O/plain"
printf '[package]\nname = "outside"\nversion = "0.1.0"\nedition = "2021"\n' >"$O/repo/Cargo.toml"
echo 'pub fn f() {}' >"$O/repo/src/lib.rs"
"$KIT/scripts/new-project.sh" "$O/gated" --name outside-gated --no-pg >/dev/null 2>&1 || { echo "FAIL  could not scaffold the second gated fixture"; exit 1; }
quiet "a session in a cargo repo that is not enabled gets nothing" session "$(start "$O/repo" o1)"
quiet "a prompt there that says Rust gets nothing" prompt "$(prompt "build me a Rust service with tokio and axum, edit main.rs and Cargo.toml" "$O/repo" o1)"
quiet "an edit to a .rs file there is not looked at" pre "$(edit "$O/repo/src/lib.rs" "$O/repo" Edit o1)"
quiet "nor an edit to its Cargo.toml" pre "$(edit "$O/repo/Cargo.toml" "$O/repo" Edit o1)"
quiet "nor eject.sh --apply there" pre "$(bash_call "eject.sh . --apply" "$O/repo" o1)"
quiet "nor a hand-written Cargo.toml for a new project" pre "$(edit "$O/plain/svc/Cargo.toml" "$O/plain" Write o1)"
quiet "nor cargo new" pre "$(bash_call "cargo new svc" "$O/plain" o1)"
quiet "nor cargo init after a cd" pre "$(bash_call "cd \"$O/repo\" && cargo init --lib" "$O/plain" o1)"
quiet "nor git push --no-verify" pre "$(bash_call "git push --no-verify origin main" "$O/repo" o1)"
quiet "nor git's hooks path" pre "$(bash_call "git config core.hooksPath .husky" "$O/repo" o1)"
quiet "nor a .rust-gate-off file" pre "$(edit "$O/repo/.rust-gate-off" "$O/repo" Write o1)"
quiet "nor one made with touch" pre "$(bash_call "touch .rust-gate-off" "$O/repo" o1)"
quiet "a Stop there is not held" stop "$(stop "$O/repo" false o1)"
quiet "a project that has the gate but is not enabled: session" session "$(start "$O/gated" o2)"
quiet "its policy files are its owner's business" pre "$(edit "$O/gated/clippy.toml" "$O/gated" Write o2)"
quiet "and so are relock" pre "$(bash_call "./gate.sh relock" "$O/gated" o2)"
quiet "and its gate records" pre "$(bash_call "rm -f .gate-pass" "$O/gated" o2)"
run pre "$(edit "$O/gated/crates/domain/src/lib.rs" "$O/gated" Edit o2)" >/dev/null
echo '// changed, not enabled' >>"$O/gated/crates/domain/src/lib.rs"
quiet "and a Stop after changing its code" stop "$(stop "$O/gated" false o2)"
# A session inside an enabled path, working on a path that is not enabled.
check "from an enabled folder, Rust that is not enabled is left alone: edit" "allow" "$(run pre "$(edit "$O/repo/src/lib.rs" "$G")")"
check "and a new Cargo.toml there" "allow" "$(run pre "$(edit "$O/plain/svc/Cargo.toml" "$G" Write)")"
check "and the policy of a gated project that is not enabled" "allow" "$(run pre "$(edit "$O/gated/clippy.toml" "$G" Write)")"
# A session outside, working on a path that is enabled.
check "from outside, an enabled project's policy is still protected" "deny:locked gate policy" "$(run pre "$(edit "$G/clippy.toml" "$O/plain" Write)")"
check "and so is its relock, named by path" "deny:owner" "$(run pre "$(bash_call "cd \"$G\" && ./gate.sh relock" "$O/plain")")"

# ── opt-in: the list is the owner's, everywhere ──────────────────────────────
for where in "$O/plain" "$G"; do
    check "Claude cannot write the list of enabled paths (from $where)" "deny:Only the owner" "$(run pre "$(edit "$LIST" "$where" Write)")"
    check "nor the off switch" "deny:Only the owner" "$(run pre "$(edit "$CLAUDE_CONFIG_DIR/rust-guard/off" "$where" Write)")"
    check "nor with a shell redirect" "deny:Only the owner" "$(run pre "$(bash_call "echo /somewhere >> \"$LIST\"" "$where")")"
    check "nor by the home-relative name" "deny:Only the owner" "$(run pre "$(bash_call "echo /x >> ~/.claude/rust-guard/enabled" "$where")")"
    check "nor by removing the folder" "deny:Only the owner" "$(run pre "$(bash_call "rm -rf \"$CLAUDE_CONFIG_DIR/rust-guard\"" "$where")")"
    check "nor run kit.sh enable" "deny:owner's commands" "$(run pre "$(bash_call "\"$KITSH\" enable \"$O/repo\"" "$where")")"
    check "nor kit.sh disable" "deny:owner's commands" "$(run pre "$(bash_call "scripts/kit.sh disable ." "$where")")"
    check "nor kit.sh off" "deny:owner's commands" "$(run pre "$(bash_call "cd \"$KIT\" && ./scripts/kit.sh off" "$where")")"
    check "nor kit.sh on" "deny:owner's commands" "$(run pre "$(bash_call "bash scripts/kit.sh on" "$where")")"
done
check "kit.sh list is anyone's to run" "allow" "$(run pre "$(bash_call "\"$KITSH\" list" "$O/plain")")"
check "and the list may be read" "allow" "$(run pre "$(bash_call "cat \"$LIST\"" "$O/plain")")"
quiet "by its home-relative name too, from anywhere" pre "$(bash_call "cat ~/.claude/rust-guard/enabled" "$O/plain")"
check "a script that only ends in kit.sh is not the kit's" "allow" "$(run pre "$(bash_call "./toolkit.sh on && devkit.sh enable x" "$O/plain")")"
check "a file that only starts like the list is not the list" "allow" "$(run pre "$(edit "$O/plain/rust-guard/offline.md" "$O/plain" Write)")"
is "none of that changed the list" sh -c "[ \"\$('$KITSH' list | grep -c '^enabled')\" = 2 ] && [ ! -e '$CLAUDE_CONFIG_DIR/rust-guard/off' ]"

# ── opt-in: one folder of someone else's git repository ──────────────────────
M="$O/mono"
mkdir -p "$M/other/src" "$M/legacy/src"
git -C "$M" init -q
for c in other legacy; do
    printf '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\npublish = false\n' "$c" >"$M/$c/Cargo.toml"
    echo 'pub fn f() {}' >"$M/$c/src/lib.rs"
done
git -C "$M" add legacy
git -C "$M" -c user.name=t -c user.email=t@example.invalid commit -q -m legacy
sub_out="$("$KIT/scripts/new-project.sh" "$M/fw" --name fw --kind lib 2>&1)" || echo "FAIL  could not scaffold into a folder of a repository: $sub_out"
is "scaffolding into a folder of a repository leaves its hooks path unset" sh -c "[ -z \"\$(git -C '$M' config --get core.hooksPath)\" ]"
is "writes no .githooks or .claude at the top of that repository" test ! -e "$M/.githooks" -a ! -e "$M/.claude"
is "installs no pre-push hook in the folder, and says so" sh -c "[ ! -e '$M/fw/.githooks' ] && printf '%s' \"\$1\" | grep -q 'NOT installed'" _ "$sub_out"
is "does not make the folder a repository of its own" test ! -e "$M/fw/.git"
printf 'version = 3\n\n[[package]]\nname = "openssl"\nversion = "0.10.0"\n' >"$M/Cargo.lock"
git -C "$M" add Cargo.lock fw
git -C "$M" -c user.name=t -c user.email=t@example.invalid commit -q -m "fw, and a lock file at the top"
is "the updater fits the folder's bans to the folder's lock file, not the repository's" sh -c "! '$KIT/scripts/update-project.sh' --check '$M/fw' | grep -q 'deny.toml'"
is "and the folder is a gated project with its own copy of the hooks" sh -c "cd '$M/fw' && [ -x .claude/hooks/rust-guard.sh ] && ./gate.sh fingerprint"
is "whose policy lock holds without the pre-push hook" sh -c "cd '$M/fw' && [ \"\$(./gate.sh relock | sed 's/.*: //')\" = \"\$(git -C '$M' show :fw/.gate-lock 2>/dev/null || cat .gate-lock)\" ]"
# other/ is untracked: the repository as a whole is dirty, the folder being adopted is not.
adopt_out="$("$KIT/scripts/adopt.sh" "$M/legacy" 2>&1)"
is "adopting a clean folder of a repository that is dirty elsewhere works" test -x "$M/legacy/gate.sh"
is "and also leaves git's hooks path alone, with no pre-push hook" sh -c "[ -z \"\$(git -C '$M' config --get core.hooksPath)\" ] && [ ! -e '$M/legacy/.githooks' ] && [ ! -e '$M/.githooks' ] && printf '%s' \"\$1\" | grep -q 'NOT installed'" _ "$adopt_out"
quiet "before the folder is enabled, nothing is enforced in it" pre "$(edit "$M/fw/clippy.toml" "$M/fw" Write m0)"
"$KITSH" enable "$M/fw" >/dev/null
check "an enabled folder of a repository is enforced: policy" "deny:locked gate policy" "$(run pre "$(edit "$M/fw/clippy.toml" "$M/fw" Write m1)")"
check "and from a session opened at the top of the repository" "deny:locked gate policy" "$(run pre "$(edit "$M/fw/clippy.toml" "$M" Write m2)")"
check "relock by a relative cd from the top is the owner's" "deny:owner" "$(run pre "$(bash_call "cd fw && ./gate.sh relock" "$M" m2)")"
check "its code is edited freely" "allow" "$(run pre "$(edit "$M/fw/crates/domain/src/lib.rs" "$M" Edit m2)")"
check "a session in it is told the contract" "context:under the rust-hyper-optimizer gate" "$(run session "$(start "$M/fw" m1)")"
echo '// changed in the enabled folder' >>"$M/fw/crates/domain/src/lib.rs"
check "a Stop after changing its code is held, from the top of the repository too" "hold" "$(run stop "$(stop "$M" false m2)")"
check "git push --no-verify there is the repository's business: no backstop was installed" "allow" "$(run pre "$(bash_call "git push --no-verify origin main" "$M/fw" m1)")"
check "and so is git's hooks path" "allow" "$(run pre "$(bash_call "git config core.hooksPath .husky" "$M/fw" m1)")"
quiet "a session at the top of the repository gets nothing" session "$(start "$M" m3)"
quiet "nor a prompt there that says Rust" prompt "$(prompt "fix the rust crate in other/" "$M" m3)"
quiet "a sibling crate is not enforced: session" session "$(start "$M/other" m3)"
quiet "a sibling crate is not enforced: edit" pre "$(edit "$M/other/src/lib.rs" "$M/other" Edit m3)"
quiet "nor from the top of the repository" pre "$(edit "$M/other/src/lib.rs" "$M" Edit m3)"
quiet "nor cargo new beside it" pre "$(bash_call "cargo new another" "$M" m3)"
quiet "nor the adopted sibling that is not enabled" pre "$(edit "$M/legacy/clippy.toml" "$M/legacy" Write m3)"
check "nor from a session inside the enabled folder" "allow" "$(run pre "$(edit "$M/other/src/lib.rs" "$M/fw" Edit m1)")"
quiet "a Stop in a session that only touched the sibling is not held" stop "$(stop "$M" false m3)"
# Enable, then disable: back to silence, also for a session that already met the project.
"$KITSH" disable "$M/fw" >/dev/null
quiet "after disable the policy is no longer protected" pre "$(edit "$M/fw/clippy.toml" "$M/fw" Write m4)"
quiet "nor a session told anything" session "$(start "$M/fw" m4)"
check "and a session that changed code while it was enabled is let go" "allow" "$(run stop "$(stop "$M" false m2)")"
"$KITSH" enable "$M/fw" >/dev/null
check "enabled again, it is held again" "hold" "$(run stop "$(stop "$M" false m2)")"
# Git worktrees of that repository: one beside it, one inside it (.claude/worktrees), as
# agent sessions make them. The enabled folder is the same folder in each; nothing else is.
git -C "$M" -c user.name=t -c user.email=t@example.invalid commit -q -am "work in fw" 2>/dev/null
WT="$O/mono-wt"
WT2="$M/.claude/worktrees/helper"
git -C "$M" worktree add -q -b wt-one "$WT" 2>/dev/null
git -C "$M" worktree add -q -b wt-two "$WT2" 2>/dev/null
is "the worktrees hold the folder and its gate" test -x "$WT/fw/gate.sh" -a -x "$WT2/fw/gate.sh" -a -f "$WT/legacy/src/lib.rs"
for wt in "$WT" "$WT2"; do
    check "the enabled folder is enforced in a worktree: policy ($wt)" "deny:locked gate policy" "$(run pre "$(edit "$wt/fw/clippy.toml" "$wt/fw" Write w1)")"
    check "and from a session at the top of the worktree" "deny:locked gate policy" "$(run pre "$(edit "$wt/fw/clippy.toml" "$wt" Write w2)")"
    check "relock there is the owner's" "deny:owner" "$(run pre "$(bash_call "cd fw && ./gate.sh relock" "$wt" w2)")"
    check "a session in it is told the contract" "context:under the rust-hyper-optimizer gate" "$(run session "$(start "$wt/fw" w1)")"
    check "git's hooks path is left to the repository there too" "allow" "$(run pre "$(bash_call "git config core.hooksPath .husky" "$wt/fw" w1)")"
    quiet "a session at the top of the worktree gets nothing" session "$(start "$wt" w3)"
    quiet "a Rust prompt there gets nothing" prompt "$(prompt "fix the rust crate in legacy/ with cargo" "$wt" w3)"
    quiet "another crate in the worktree is not enforced: edit" pre "$(edit "$wt/legacy/src/lib.rs" "$wt/legacy" Edit w3)"
    quiet "nor its Cargo.toml" pre "$(edit "$wt/legacy/Cargo.toml" "$wt" Edit w3)"
    quiet "nor a new crate" pre "$(edit "$wt/newcrate/Cargo.toml" "$wt" Write w3)"
    quiet "nor cargo new" pre "$(bash_call "cargo new another" "$wt" w3)"
    quiet "nor a Stop" stop "$(stop "$wt" false w3)"
done
run pre "$(edit "$WT2/fw/crates/domain/src/lib.rs" "$WT2" Edit w4)" >/dev/null
echo '// changed in a worktree' >>"$WT2/fw/crates/domain/src/lib.rs"
check "a Stop after changing the enabled folder's code in a worktree is held" "hold" "$(run stop "$(stop "$WT2" false w4)")"
"$KITSH" disable "$M/fw" >/dev/null
quiet "disable covers the worktrees too: policy" pre "$(edit "$WT/fw/clippy.toml" "$WT/fw" Write w5)"
check "and releases the session that changed code there" "allow" "$(run stop "$(stop "$WT2" false w4)")"
wt_out="$("$KITSH" enable "$WT/fw")"
is "enabling the folder from inside a worktree lists the main checkout's path, once, and says so" sh -c "grep -qxF '$M/fw' '$LIST' && ! grep -qF '$WT' '$LIST' && printf '%s' \"\$1\" | grep -q 'every git worktree'" _ "$wt_out"
check "and it is enforced in the main checkout" "deny:locked gate policy" "$(run pre "$(edit "$M/fw/clippy.toml" "$M/fw" Write w6)")"
check "and in the other worktree" "deny:locked gate policy" "$(run pre "$(edit "$WT2/fw/clippy.toml" "$WT2/fw" Write w6)")"
is "disabling it from inside a worktree removes that one entry" sh -c "'$KITSH' disable '$WT2/fw' && ! grep -qF '/fw' '$LIST'"
"$KITSH" enable "$M/fw" >/dev/null
# Scaffolding into a folder of a worktree is the same case: the repository's git is left alone.
wt_new="$("$KIT/scripts/new-project.sh" "$WT/fresh" --name fresh --kind lib 2>&1)"
is "scaffolding into a folder of a worktree installs no backstop and sets no hooks path" sh -c "[ -x '$WT/fresh/gate.sh' ] && [ ! -e '$WT/fresh/.githooks' ] && [ ! -e '$WT/.githooks' ] && [ ! -e '$WT/.claude' ] && [ -z \"\$(git -C '$WT' config --get core.hooksPath)\" ] && printf '%s' \"\$1\" | grep -q 'NOT installed'" _ "$wt_new"
quiet "and that new folder is not enforced until it is enabled" pre "$(edit "$WT/fresh/clippy.toml" "$WT/fresh" Write w7)"
# The same names inside and outside the enabled folder: a repository keeps old crates at its
# top (servers/…) and gets a new workspace folder (here "stack") whose member crates carry
# the same names. Only the workspace folder is enabled; a folder that merely starts with
# its name is not it. Checked in the main checkout and in a worktree.
SH="$O/shape"
mkdir -p "$SH"
git -C "$SH" init -q
for c in mcp-zephyr mcp-trino stack-old; do
    mkdir -p "$SH/$c/src"
    printf '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\npublish = false\n' "$c" >"$SH/$c/Cargo.toml"
    echo 'pub fn old() {}' >"$SH/$c/src/lib.rs"
done
"$KITSH" enable "$SH/stack" >/dev/null
"$KIT/scripts/new-project.sh" "$SH/stack" --name stack --kind lib >/dev/null 2>&1 || echo "FAIL  could not scaffold the workspace folder"
for c in mcp-kit mcp-zephyr mcp-trino; do
    mkdir -p "$SH/stack/$c/src"
    printf '[package]\nname = "%s"\nversion.workspace = true\nedition.workspace = true\n\n[lints]\nworkspace = true\n' "$c" >"$SH/stack/$c/Cargo.toml"
    echo 'pub fn new() {}' >"$SH/stack/$c/src/lib.rs"
done
git -C "$SH" add -A
git -C "$SH" -c user.name=t -c user.email=t@example.invalid commit -q -m "old crates at the top, the new workspace in a folder"
git -C "$SH" worktree add -q -b shape-wt "$SH/.claude/worktrees/agent" 2>/dev/null
is "scaffolding the workspace folder left the repository's git alone" sh -c "[ -z \"\$(git -C '$SH' config --get core.hooksPath)\" ] && [ ! -e '$SH/.githooks' ] && [ ! -e '$SH/stack/.githooks' ] && [ ! -e '$SH/stack/.git' ]"
n=0
for top in "$SH" "$SH/.claude/worktrees/agent"; do
    n=$((n + 1))
    check "the workspace folder is enforced: policy ($top)" "deny:locked gate policy" "$(run pre "$(edit "$top/stack/clippy.toml" "$top" Write "sh$n")")"
    check "a session in a member crate is told the contract" "context:under the rust-hyper-optimizer gate" "$(run session "$(start "$top/stack/mcp-zephyr" "sh$n")")"
    check "a member crate's code is edited freely" "allow" "$(run pre "$(edit "$top/stack/mcp-zephyr/src/lib.rs" "$top" Edit "sh$n")")"
    for c in mcp-zephyr mcp-trino stack-old; do
        quiet "the crate of the same name at the top is not enforced: session ($c)" session "$(start "$top/$c" "old$n")"
        quiet "a Rust prompt there" prompt "$(prompt "fix the rust in src/lib.rs, cargo test" "$top/$c" "old$n")"
        quiet "an edit to its code" pre "$(edit "$top/$c/src/lib.rs" "$top/$c" Edit "old$n")"
        quiet "the same from the top of the repository" pre "$(edit "$top/$c/src/lib.rs" "$top" Edit "old$n")"
        quiet "an edit to its Cargo.toml" pre "$(edit "$top/$c/Cargo.toml" "$top" Edit "old$n")"
        quiet "a build of it" pre "$(bash_call "cd $c && cargo build && cargo test" "$top" "old$n")"
        quiet "a build of it by its full path" pre "$(bash_call "cargo test --manifest-path \"$top/$c/Cargo.toml\"" "$top" "old$n")"
        quiet "a Stop after working in it" stop "$(stop "$top/$c" false "old$n")"
    done
    check "from a session in the workspace folder, the old crate is still left alone" "allow" "$(run pre "$(edit "$top/mcp-zephyr/src/lib.rs" "$top/stack/mcp-zephyr" Edit "sh$n")")"
    run pre "$(bash_call "cd stack/mcp-zephyr && cargo add serde" "$top" "mix$n")" >/dev/null
    echo '// changed in the new crate' >>"$top/stack/mcp-zephyr/src/lib.rs"
    check "a session at the top that changed the new crate is held at its Stop" "hold" "$(run stop "$(stop "$top" false "mix$n")")"
    echo '// changed in the old crate' >>"$top/mcp-zephyr/src/lib.rs"
    quiet "one that changed only the old crate is not" stop "$(stop "$top" false "old$n")"
done
"$KITSH" disable "$SH/stack" >/dev/null

"$KITSH" off >/dev/null
quiet "kit.sh off silences every enabled path: policy" pre "$(edit "$G/clippy.toml" "$G" Write m5)"
quiet "kit.sh off: session" session "$(start "$G" m5)"
quiet "kit.sh off: prompt" prompt "$(prompt "add a rust endpoint" "$N" m5)"
quiet "kit.sh off: stop" stop "$(stop "$M" false m5)"
check "but the list stays the owner's" "deny:Only the owner" "$(run pre "$(edit "$LIST" "$G" Write)")"
check "and so does switching back on" "deny:owner's commands" "$(run pre "$(bash_call "\"$KITSH\" on" "$G")")"
"$KITSH" on >/dev/null
check "kit.sh on brings the same paths back" "deny:locked gate policy" "$(run pre "$(edit "$M/fw/clippy.toml" "$M/fw" Write m1)")"
"$KITSH" disable "$M/fw" >/dev/null

# ── opt-in: a single file ────────────────────────────────────────────────────
"$KITSH" enable "$M/fw/clippy.toml" >/dev/null
"$KITSH" enable "$O/repo/src/lib.rs" >/dev/null
check "a single enabled file in a gated project is enforced" "deny:locked gate policy" "$(run pre "$(edit "$M/fw/clippy.toml" "$M/fw" Write f1)")"
quiet "the file next to it is not" pre "$(edit "$M/fw/deny.toml" "$M/fw" Write f1)"
quiet "nor a session in its folder" session "$(start "$M/fw" f1)"
check "a single enabled file in a crate without the gate is blocked, and the user is asked" "deny:ask the user" "$(run pre "$(edit "$O/repo/src/lib.rs" "$O/repo" Edit f1)")"
quiet "the file next to it is not" pre "$(edit "$O/repo/src/other.rs" "$O/repo" Write f1)"
"$KITSH" disable "$M/fw/clippy.toml" >/dev/null
"$KITSH" disable "$O/repo/src/lib.rs" >/dev/null
quiet "and disabling the file returns it to silence" pre "$(edit "$M/fw/clippy.toml" "$M/fw" Write f1)"

# ── kit.sh ───────────────────────────────────────────────────────────────────
is "enable twice lists the path once" sh -c "'$KITSH' enable '$M/fw' && '$KITSH' enable '$M/fw/' && [ \"\$(grep -cxF '$M/fw' '$LIST')\" = 1 ]"
is "a relative path is stored absolute" sh -c "cd '$M' && '$KITSH' disable fw && ! grep -qxF '$M/fw' '$LIST'"
is "a path that does not exist yet can be enabled" sh -c "'$KITSH' enable '$O/plain/not-yet/project' && grep -qxF '$O/plain/not-yet/project' '$LIST'"
check "and is enforced as soon as it is used" "deny:new-project.sh" "$(run pre "$(edit "$O/plain/not-yet/project/Cargo.toml" "$O/plain" Write k1)")"
check "cargo new after a cd into it is refused, from a session outside it" "deny:new-project.sh" "$(run pre "$(bash_call "cd \"$O/plain/not-yet/project\" && cargo new kit --lib" "$O" k1)")"
check "so is mkdir, cd and cargo init by a relative path" "deny:new-project.sh" "$(run pre "$(bash_call "mkdir -p not-yet/project && cd not-yet/project && cargo init" "$O/plain" k1)")"
check "so is cargo new naming it, relative to the session's folder" "deny:new-project.sh" "$(run pre "$(bash_call "cargo new not-yet/project" "$O/plain" k1)")"
check "so is cargo new of a crate below it by its full path, options before it" "deny:new-project.sh" "$(run pre "$(bash_call "cargo new --vcs none --name x \"$O/plain/not-yet/project/foo\"" "/" k1)")"
quiet "cargo new of a folder beside it is not the kit's business" pre "$(bash_call "cargo new other" "$O/plain/not-yet" k1)"
quiet "nor is an option value that merely names it" pre "$(bash_call "cargo new --name project elsewhere" "$O/plain/not-yet" k1)"
check "a build in it is allowed" "allow" "$(run pre "$(bash_call "cd \"$O/plain/not-yet/project\" && cargo build" "$O" k1)")"
mkdir -p "$O/plain/not-yet/project"
cp "$G/gate.sh" "$O/plain/not-yet/project/gate.sh"
check "once it holds a gated workspace, a new member crate in it is allowed" "allow" "$(run pre "$(bash_call "cargo new \"$O/plain/not-yet/project/crates/extra\" --lib" "$O" k1)")"
rm -rf "${O:?}/plain/not-yet"
is "disable removes it" sh -c "'$KITSH' disable '$O/plain/not-yet/project' && ! grep -q 'not-yet' '$LIST'"
is "disabling a path that is not listed fails" sh -c "! '$KITSH' disable '$O/plain'"
is "the whole machine cannot be enabled" sh -c "! '$KITSH' enable /"
is "the list is back to the two paths this test started with" sh -c "[ \"\$(grep -c . '$LIST')\" = 2 ]"
mv "$LIST" "$LIST.kept"
quiet "with no list at all, a gated project is silent: policy" pre "$(edit "$G/clippy.toml" "$G" Write e1)"
quiet "session" session "$(start "$G" e1)"
quiet "prompt" prompt "$(prompt "add a rust endpoint" "$N" e1)"
quiet "stop" stop "$(stop "$G" false st1)"
: >"$LIST"
quiet "and the same with an empty list" pre "$(edit "$U/src/lib.rs" "$U" Edit e1)"
check "the list is still the owner's when it is empty" "deny:Only the owner" "$(run pre "$(edit "$LIST" "$U" Write)")"
mv "$LIST.kept" "$LIST"

# ── installer ────────────────────────────────────────────────────────────────
INSTALL="$KIT/scripts/install-claude.sh"
S="$CLAUDE_CONFIG_DIR/settings.json"
M="$CLAUDE_CONFIG_DIR/CLAUDE.md"
is "status fails before installing" sh -c "! '$INSTALL' --status"
mkdir -p "$CLAUDE_CONFIG_DIR"
ORIGINAL='{"model":"x","theme":"dark","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo mine"}]}]}}'
printf '%s\n' "$ORIGINAL" >"$S"
chmod 600 "$S"
printf '# My notes\n\nKeep this.\n' >"$M"
memory_before="$(cksum "$M")"
is "install succeeds" "$INSTALL"
is "install is reported healthy by --status" "$INSTALL" --status
is "--status shows the enabled paths" sh -c "'$INSTALL' --status | grep -qF 'enabled  $W'"
is "the guard leaves the Read tool alone" jq -e '[.hooks.PreToolUse[] | select(.matcher | test("(^|\\|)Read(\\||$)"))] | length == 0' "$S"
is "five guard hooks are registered" jq -e '[.hooks[][] | .hooks[] | select(.command | contains("rust-guard.sh"))] | length == 5' "$S"
is "PostToolUse watches shell commands only" jq -e '[.hooks.PostToolUse[] | select(.hooks[].command | contains("rust-guard.sh")) | .matcher] == ["Bash"]' "$S"
is "existing settings keys survive" jq -e '.model == "x" and .theme == "dark"' "$S"
is "an existing hook of the user's survives" jq -e '[.hooks.PreToolUse[] | .hooks[] | select(.command == "echo mine")] | length == 1' "$S"
is "the settings file keeps its permissions" test "$(mode "$S")" = 600
is "a backup of the settings as they were is kept" test "$(cat "$S.bak-before-rust-guard")" = "$ORIGINAL"
is "nothing every session reads is touched: CLAUDE.md is as it was" test "$memory_before" = "$(cksum "$M")"
is "and no skill is linked" test ! -e "$CLAUDE_CONFIG_DIR/skills"
before="$(cksum "$S" "$M")"
"$INSTALL" >/dev/null 2>&1
is "installing twice changes nothing" sh -c "[ \"$before\" = \"\$(cksum '$S' '$M')\" ]"
jq '.hooks.Stop[0].hooks[0].timeout = 5' "$S" >"$S.edited" && cat "$S.edited" >"$S" && rm -f "$S.edited"
"$INSTALL" >/dev/null 2>&1
is "an update repairs the hooks" jq -e '[.hooks.Stop[] | .hooks[] | select(.command | contains("rust-guard.sh")) | .timeout] == [60]' "$S"
is "and does not replace the backup with settings that already had the hooks" test "$(cat "$S.bak-before-rust-guard")" = "$ORIGINAL"
check "with the user install present the in-repo copy stands down" "allow" "$(run pre "$(edit "$G/clippy.toml" "$G")" "$COPY")"
installed() { sh -c "$(jq -r --arg e "$1" '.hooks[$e][] | .hooks[] | select(.command | contains("rust-guard.sh")) | .command' "$S")"; }
check "the user-level guard answers through the installed command" "deny:locked gate policy" "$(edit "$G/clippy.toml" "$G" | installed PreToolUse)"
check "messages point at the kit by its path" "deny:$KIT/scripts/adopt.sh" "$(run pre "$(edit "$U/src/lib.rs" "$U")")"
# Installed, the kit must be unobservable outside the enabled paths, through the very
# commands the settings file runs.
is "installed: SessionStart outside the enabled paths prints nothing" sh -c "[ -z \"\$1\" ]" _ "$(start "$O/repo" i1 | installed SessionStart 2>&1)"
is "installed: a Rust prompt outside prints nothing" sh -c "[ -z \"\$1\" ]" _ "$(prompt "write rust with cargo" "$O/repo" i1 | installed UserPromptSubmit 2>&1)"
is "installed: a .rs edit outside prints nothing" sh -c "[ -z \"\$1\" ]" _ "$(edit "$O/repo/src/lib.rs" "$O/repo" Edit i1 | installed PreToolUse 2>&1)"
is "installed: cargo new outside prints nothing" sh -c "[ -z \"\$1\" ]" _ "$(bash_call "cargo new x" "$O/plain" i1 | installed PreToolUse 2>&1)"
is "installed: a Stop outside prints nothing" sh -c "[ -z \"\$1\" ]" _ "$(stop "$O/repo" false i1 | installed Stop 2>&1)"
mv "$LIST" "$LIST.kept"
is "installed with nothing enabled, --status is still healthy and says so" sh -c "'$INSTALL' --status | grep -q 'applies nowhere'"
mv "$LIST.kept" "$LIST"
# What an older version of the kit put in every session is taken away by an install.
printf '\n<!-- rust-hyper-optimizer:begin (managed by install-claude.sh; edits here are overwritten) -->\n## Rust\n\nold rule\n<!-- rust-hyper-optimizer:end -->\n' >>"$M"
mkdir -p "$CLAUDE_CONFIG_DIR/skills"
ln -s "$KIT" "$CLAUDE_CONFIG_DIR/skills/rust-hyper-optimizer"
is "--status reports the leftovers of an older install" sh -c "! '$INSTALL' --status && '$INSTALL' --status | grep -c '^OLD' | grep -qx 2"
"$INSTALL" >/dev/null 2>&1
is "an install removes the old standing rule and keeps the notes" sh -c "grep -q 'Keep this.' '$M' && ! grep -q 'rust-hyper-optimizer' '$M'"
is "and the old skill link" test ! -e "$CLAUDE_CONFIG_DIR/skills"
is "and is healthy again" "$INSTALL" --status
is "uninstall succeeds" "$INSTALL" --uninstall
is "uninstall removes only the guard hooks" jq -e '([.hooks[][] | .hooks[] | select(.command | contains("rust-guard.sh"))] | length == 0) and ([.hooks.PreToolUse[] | .hooks[] | select(.command == "echo mine")] | length == 1) and .model == "x"' "$S"
is "uninstall keeps the notes" grep -q 'Keep this.' "$M"
is "uninstall removes the list of enabled paths" test ! -e "$CLAUDE_CONFIG_DIR/rust-guard"
is "uninstall removes the settings backup" test ! -e "$S.bak-before-rust-guard"
mkdir -p "$CLAUDE_CONFIG_DIR/skills/someone-elses-skill"
"$INSTALL" >/dev/null 2>&1
"$INSTALL" --uninstall >/dev/null 2>&1
is "a skills folder that holds other skills is never removed" test -d "$CLAUDE_CONFIG_DIR/skills/someone-elses-skill"
rm -rf "${CLAUDE_CONFIG_DIR:?}/skills"
printf '{ not json' >"$S"
is "a broken settings file is refused" sh -c "! '$INSTALL'"
is "and left untouched" sh -c "[ \"\$(cat '$S')\" = '{ not json' ]"
rm -f "$S" "$M"
is "install works with no settings file at all" "$INSTALL"
is "and creates a private one" test "$(mode "$S")" = 600
is "with the five hooks in it" jq -e '.hooks | length == 5' "$S"
is "and nothing else: no CLAUDE.md, no skills, no list" test ! -e "$M" -a ! -e "$CLAUDE_CONFIG_DIR/skills" -a ! -e "$CLAUDE_CONFIG_DIR/rust-guard"
"$INSTALL" --uninstall >/dev/null 2>&1
is "a full uninstall leaves no hooks key and no memory file" sh -c "jq -e 'has(\"hooks\") | not' '$S' && [ ! -e '$M' ]"

echo "enforcement tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
