#!/usr/bin/env bash
# test-enforcement.sh — tests for hooks/rust-guard.sh and scripts/install-claude.sh.
#
# No Claude session and no build is needed: each hook is fed the JSON the harness would
# send, and the answer is checked. Everything runs in a temporary directory with its own
# CLAUDE_CONFIG_DIR, so the real ~/.claude is never read or written. The directory has a
# space in its name on purpose: real projects live under paths like "Application Support".
set -u

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d "${TMPDIR:-/tmp}/kit enforce.XXXXXX")"
W="$(cd -P "$W" && pwd)"
DUMMY=""
trap '[ -n "$DUMMY" ] && kill "$DUMMY" 2>/dev/null; rm -rf "${W:?}"' EXIT
export CLAUDE_CONFIG_DIR="$W/claude"
export TMPDIR="$W/tmp"
mkdir -p "$TMPDIR"
export RUST_GUARD_SCRATCH="" # these tests live in a temp dir: do not exempt it
unset RUST_GUARD RUST_GUARD_PUSHES CLAUDE_PROJECT_DIR
GUARD="$KIT/hooks/rust-guard.sh"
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
check "bash gate.sh baseline after cd is denied" "deny:owner" "$(run pre "$(bash_call "cd $G && bash gate.sh baseline" "$N")")"
check "./gate.sh runs directly" "allow" "$(run pre "$(bash_call "./gate.sh" "$G")")"
check "./gate.sh fast with a variable and a pipe runs too" "allow" "$(run pre "$(bash_call "GATE_LINT=unwrap ./gate.sh fast 2>&1 | tail -20" "$G")")"
check "bash gate.sh runs too" "allow" "$(run pre "$(bash_call "bash gate.sh" "$G")")"
check "the gate chained after a build runs too" "allow" "$(run pre "$(bash_call "cargo build && ./gate.sh" "$G")")"
check "./gate.sh mutants runs too" "allow" "$(run pre "$(bash_call "./gate.sh mutants" "$G")")"
check "the gate by its full path after a cd runs too" "allow" "$(run pre "$(bash_call "cd $G && \"$G/gate.sh\"" "$N")")"
check "naming gate.sh in grep is not a gate run" "allow" "$(run pre "$(bash_call "grep -n step_lint gate.sh" "$G")")"
check "nor in a copy or a syntax check" "allow" "$(run pre "$(bash_call "cp gate.sh /tmp/x && diff gate.sh /tmp/x" "$G")")"
mcp_call() { jq -cn --arg t "$1" --arg c "$2" '{hook_event_name: "PreToolUse", tool_name: $t, tool_input: {target: "x"}, cwd: $c, session_id: "s1"}'; }
post_call() { jq -cn --arg t "$1" --arg f "$2" --arg c "$3" '{hook_event_name: "PostToolUse", tool_name: $t, tool_input: {file_path: $f}, cwd: $c, session_id: "s1"}'; }
check "a hydra edit in a gated repo is allowed" "allow" "$(run pre "$(mcp_call mcp__hydra__hydra_edit "$G")")"
check "a hydra edit in an ungated repo is denied, pointing at adoption" "deny:adopt.sh" "$(run pre "$(mcp_call mcp__hydra__hydra_edit "$U")")"
check "a hydra rename in an ungated repo is denied too" "deny:adopt.sh" "$(run pre "$(mcp_call mcp__hydra__hydra_rename "$U")")"
check "a hydra rewrite in an ungated repo is denied too" "deny:adopt.sh" "$(run pre "$(mcp_call mcp__hydra__hydra_rewrite "$U")")"
check "a hydra rewrite in a gated repo is allowed" "allow" "$(run pre "$(mcp_call mcp__hydra__hydra_rewrite "$G")")"
mcp_repo_call() { jq -cn --arg t "$1" --arg c "$2" --arg r "$3" '{hook_event_name: "PreToolUse", tool_name: $t, tool_input: {rule: "x", repo: $r}, cwd: $c, session_id: "s1"}'; }
check "a hydra rewrite from a gated session into an ungated repo is denied" "deny:adopt.sh" "$(run pre "$(mcp_repo_call mcp__hydra__hydra_rewrite "$G" "$U")")"
check "a hydra rewrite from an ungated session into a gated repo is allowed" "allow" "$(run pre "$(mcp_repo_call mcp__hydra__hydra_rewrite "$U" "$G")")"
check "a hydra edit whose repo is no directory is denied" "deny:no directory" "$(run pre "$(mcp_repo_call mcp__hydra__hydra_edit "$G" "$G/nowhere")")"
post_plan() { jq -cn --arg t "$1" --arg c "$2" --argjson a "$3" '{hook_event_name: "PostToolUse", tool_name: $t, tool_input: {rule: "x", apply: $a}, cwd: $c, session_id: "s1"}'; }
check "a plan-only hydra rewrite is not checked after" "allow" "$(run post "$(post_plan mcp__hydra__hydra_rewrite "$G" false)")"
check "hydra's read-only tools are not the guard's business" "allow" "$(run pre "$(mcp_call mcp__hydra__hydra_ctx "$U")")"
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
check "hydra gate itself is allowed" "allow" "$(run pre "$(bash_call "$KIT/scripts/hydra gate" "$G")")"
check "clippy runs by hand in a gated repo" "allow" "$(run pre "$(bash_call "cargo clippy --workspace --all-targets" "$G")")"
check "clippy with a toolchain selector runs too" "allow" "$(run pre "$(bash_call "cargo +nightly clippy" "$G")")"
check "clippy outside a gated repo is the owner's business" "allow" "$(run pre "$(bash_call "cargo clippy" "$N")")"
check "cargo test and cargo check stay available" "allow" "$(run pre "$(bash_call "cargo test -p domain order && cargo check" "$G")")"
check "git diff --stat runs" "allow" "$(run pre "$(bash_call "git diff --stat main" "$G")")"
check "reading a very long source file whole is held to its parts" "deny:offset and limit" "$(run pre "$(read_call "$G/crates/adapters/src/long_table.rs" "" "$G")")"
check "a source file under the limit is read whole" "allow" "$(run pre "$(read_call "$G/crates/adapters/src/http.rs" "" "$G")")"
check "the same by a relative path" "deny:offset and limit" "$(run pre "$(read_call "crates/adapters/src/long_table.rs" "" "$G")")"
check "with a limit it is allowed" "allow" "$(run pre "$(read_call "$G/crates/adapters/src/http.rs" 80 "$G")")"
check "a short source file is allowed" "allow" "$(run pre "$(read_call "$G/crates/domain/src/lib.rs" "" "$G")")"
check "a long document is allowed" "allow" "$(run pre "$(read_call "$G/AGENTS.md" "" "$G")")"
check "a long Rust file outside a gated repo is allowed" "allow" "$(run pre "$(read_call "$W/big.rs" "" "$N")")"
check "cat of a very long source file is held too" "deny:offset and limit" "$(run pre "$(bash_call "cat crates/adapters/src/long_table.rs" "$G")")"
check "listing Rust files with find runs" "allow" "$(run pre "$(bash_call "find crates -name '*.rs'" "$G")")"
check "find with -exec is left alone" "allow" "$(run pre "$(bash_call "find . -name '*.rs' -exec grep -l unsafe {} +" "$G")")"
check "find for other files is left alone" "allow" "$(run pre "$(bash_call "find . -name '*.toml'" "$G")")"
check "the session context names the hydra commands" "context:hydra\" gate" "$(run session "$(start "$G" s2)")"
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
check "the kit's tools folder is the kit: a kit session may edit it" "allow" "$(run pre "$(edit "$KIT/tools/hydra/src/main.rs" "$KIT" Write)")"
check "and so may a Cargo.toml there" "allow" "$(run pre "$(edit "$KIT/tools/hydra/Cargo.toml" "$KIT" Write)")"
check "but not a session opened in a project" "deny:kit folder itself" "$(run pre "$(edit "$KIT/tools/hydra/src/main.rs" "$G")")"
check "the kit's bricks are the kit too" "allow" "$(run pre "$(edit "$KIT/bricks/lifecycle/src/lib.rs" "$KIT" Write)")"
check "and are not edited from a project session" "deny:kit folder itself" "$(run pre "$(edit "$KIT/bricks/lifecycle/src/lib.rs" "$G")")"
check "a project hand-written inside the kit folder is not exempt" "deny:new-project.sh" "$(run pre "$(edit "$KIT/zz-inside/Cargo.toml" "$KIT" Write)")"
is "new-project.sh refuses a target inside the kit" sh -c "! '$KIT/scripts/new-project.sh' '$KIT/zz-inside' && [ ! -e '$KIT/zz-inside' ]"
is "adopt.sh refuses a repository inside the kit" sh -c "! '$KIT/scripts/adopt.sh' '$KIT/template'"

# ── SessionStart and UserPromptSubmit ────────────────────────────────────────
check "session in a gated repo states the contract" "context:under the rust-hyper-optimizer gate" "$(run session "$(start "$G" s2)")"
check "session in an ungated repo names adopt.sh" "context:adopt.sh" "$(run session "$(start "$U" s2)")"
check "session elsewhere adds nothing" "allow" "$(run session "$(start "$N" s2)")"
check "a Rust request outside any repo is pointed at the kit" "context:new-project.sh" "$(run prompt "$(prompt "build me a small Rust service with axum" "$N")")"
check "a request naming a .rs file is pointed at the kit" "context:rust-hyper-optimizer" "$(run prompt "$(prompt "port main.rs to async" "$N")")"
check "an unrelated request adds nothing" "allow" "$(run prompt "$(prompt "fix the trust issue in my python script" "$N")")"
check "a prompt inside a gated repo adds nothing (already told at start)" "allow" "$(run prompt "$(prompt "add a rust endpoint" "$G")")"
check "a session opened in the kit folder gets no repository contract" "allow" "$(run session "$(start "$KIT" s2)")"
check "but a Rust request there is still pointed at the scripts" "context:new-project.sh" "$(run prompt "$(prompt "build me a Rust service in ~/code/x" "$KIT")")"

# ── Stop ─────────────────────────────────────────────────────────────────────
run session "$(start "$G" st1)" >/dev/null
check "stop with nothing changed is allowed" "allow" "$(run stop "$(stop "$G" false st1)")"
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
# hydra's own copies (the oracle breaks function bodies in one on purpose) are no session's code.
HS="$W/state/hydra"
mkdir -p "$HS/0123456789abcdef"
cp -R "$G" "$HS/0123456789abcdef/oracle-tree"
O="$HS/0123456789abcdef/oracle-tree"
HYDRA_STATE="$HS" run pre "$(edit "$O/crates/domain/src/order.rs" "$N" Edit st5)" >/dev/null
echo '// the oracle broke a body here' >>"$O/crates/domain/src/order.rs"
check "a copy in hydra's state directory is never held for a gate" "allow" "$(HYDRA_STATE="$HS" run stop "$(stop "$N" false st5)")"
check "the same tree outside hydra's state directory is held" "hold" "$(HYDRA_STATE="$W/elsewhere" run stop "$(stop "$N" false st5)")"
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
check "in-repo copy holds an unverified stop" "hold" "$(run stop "$(stop "$G" false st1)" "$COPY")"
check "in-repo copy does not police other repositories" "allow" "$(run pre "$(edit "$U/src/lib.rs" "$U")" "$COPY")"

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
is "install succeeds" "$INSTALL"
is "install is reported healthy by --status" "$INSTALL" --status
is "the guard also watches the Read tool" jq -e '[.hooks.PreToolUse[] | select(.matcher | contains("Read"))] | length == 1' "$S"
is "five guard hooks are registered" jq -e '[.hooks[][] | .hooks[] | select(.command | contains("rust-guard.sh"))] | length == 5' "$S"
is "existing settings keys survive" jq -e '.model == "x" and .theme == "dark"' "$S"
is "an existing hook of the user's survives" jq -e '[.hooks.PreToolUse[] | .hooks[] | select(.command == "echo mine")] | length == 1' "$S"
is "the settings file keeps its permissions" test "$(mode "$S")" = 600
is "a backup of the settings as they were is kept" test "$(cat "$S.bak-before-rust-guard")" = "$ORIGINAL"
is "the standing rule is added and existing notes are kept" sh -c "grep -q 'Keep this.' '$M' && grep -q 'rust-hyper-optimizer:begin' '$M'"
is "the skill link points at the kit" sh -c "[ \"\$(cd -P '$CLAUDE_CONFIG_DIR/skills/rust-hyper-optimizer' && pwd)\" = '$KIT' ]"
before="$(cksum "$S" "$M")"
"$INSTALL" >/dev/null 2>&1
is "installing twice changes nothing" sh -c "[ \"$before\" = \"\$(cksum '$S' '$M')\" ]"
jq '.hooks.Stop[0].hooks[0].timeout = 5' "$S" >"$S.edited" && cat "$S.edited" >"$S" && rm -f "$S.edited"
"$INSTALL" >/dev/null 2>&1
is "an update repairs the hooks" jq -e '[.hooks.Stop[] | .hooks[] | select(.command | contains("rust-guard.sh")) | .timeout] == [60]' "$S"
is "and does not replace the backup with settings that already had the hooks" test "$(cat "$S.bak-before-rust-guard")" = "$ORIGINAL"
check "with the user install present the in-repo copy stands down" "allow" "$(run pre "$(edit "$G/clippy.toml" "$G")" "$COPY")"
check "the user-level guard answers through the installed command" "deny:locked gate policy" "$(edit "$G/clippy.toml" "$G" | sh -c "$(jq -r '.hooks.PreToolUse[] | .hooks[] | select(.command | contains("rust-guard.sh")) | .command' "$S")")"
check "messages point at the stable skills path" "deny:$CLAUDE_CONFIG_DIR/skills/rust-hyper-optimizer/scripts/adopt.sh" "$(run pre "$(edit "$U/src/lib.rs" "$U")")"
check "the kit reached through the skills link is still the kit" "deny:kit folder itself" "$(run pre "$(edit "$CLAUDE_CONFIG_DIR/skills/rust-hyper-optimizer/hooks/rust-guard.sh" "$N")")"
check "and still maintainable from a kit session" "allow" "$(run pre "$(edit "$CLAUDE_CONFIG_DIR/skills/rust-hyper-optimizer/references/http.md" "$KIT")")"
is "uninstall succeeds" "$INSTALL" --uninstall
is "uninstall removes only the guard hooks" jq -e '([.hooks[][] | .hooks[] | select(.command | contains("rust-guard.sh"))] | length == 0) and ([.hooks.PreToolUse[] | .hooks[] | select(.command == "echo mine")] | length == 1) and .model == "x"' "$S"
is "uninstall removes the standing rule and keeps the notes" sh -c "grep -q 'Keep this.' '$M' && ! grep -q 'rust-hyper-optimizer' '$M'"
is "uninstall removes the skill link" test ! -e "$CLAUDE_CONFIG_DIR/skills/rust-hyper-optimizer"
is "uninstall removes the settings backup" test ! -e "$S.bak-before-rust-guard"
is "and the skills folder, when nothing else is in it" test ! -d "$CLAUDE_CONFIG_DIR/skills"
mkdir -p "$CLAUDE_CONFIG_DIR/skills/someone-elses-skill"
"$INSTALL" >/dev/null 2>&1
"$INSTALL" --uninstall >/dev/null 2>&1
is "but never a skills folder that holds other skills" test -d "$CLAUDE_CONFIG_DIR/skills/someone-elses-skill"
rm -rf "${CLAUDE_CONFIG_DIR:?}/skills"
printf '{ not json' >"$S"
is "a broken settings file is refused" sh -c "! '$INSTALL'"
is "and left untouched" sh -c "[ \"\$(cat '$S')\" = '{ not json' ]"
rm -f "$S" "$M"
is "install works with no settings file at all" "$INSTALL"
is "and creates a private one" test "$(mode "$S")" = 600
is "with the five hooks in it" jq -e '.hooks | length == 5' "$S"
"$INSTALL" --uninstall >/dev/null 2>&1
is "a full uninstall leaves no hooks key and no memory file" sh -c "jq -e 'has(\"hooks\") | not' '$S' && [ ! -e '$M' ]"

echo "enforcement tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
