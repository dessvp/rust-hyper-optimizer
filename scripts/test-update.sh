#!/usr/bin/env bash
# test-update.sh — tests for scripts/update-project.sh.
#
# No network, and no build beyond the lint baseline of a one-function crate in the
# adoption case. Everything happens in a temporary directory, against a copy of the kit
# that gets a git history of its own, so the result does not depend on the state of the
# real kit's repository. The directory has a space in its name on purpose.
set -u

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d "${TMPDIR:-/tmp}/kit update.XXXXXX")"
W="$(cd -P "$W" && pwd)"
trap 'rm -rf "${W:?}"' EXIT
export CLAUDE_CONFIG_DIR="$W/claude"
export TMPDIR="$W/tmp"
mkdir -p "$TMPDIR"
export RUST_GUARD_SCRATCH="" # these tests live in a temp dir: do not exempt it
unset RUST_GUARD RUST_GUARD_PUSHES CLAUDE_PROJECT_DIR
PASS=0
FAIL=0

is() { # is <label> <command...>: the command must succeed
    local label="$1"
    shift
    if "$@" >/dev/null 2>&1; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL  $label"; fi
}
same() { is "$1" test "$2" = "$3"; }
tree() { (cd "$1" && find . -type f -not -path './.git/*' -print0 | sort -z | xargs -0 cksum | cksum); }
code() { (cd "$1" && find crates fuzz -type f -print0 | sort -z | xargs -0 cksum | cksum); }
policy() { (cd "$1" && cat gate.sh clippy.toml deny.toml rust-toolchain.toml rustfmt.toml .cargo/config.toml .gate-lock Cargo.toml Cargo.lock .claude/settings.json .claude/hooks/rust-guard.sh | cksum); }
fp() { (cd "$1" && ./gate.sh fingerprint); }
scaffold() { "$K/scripts/new-project.sh" "$1" --name sample --no-pg >/dev/null 2>&1 || { echo "FAIL  could not scaffold $1"; exit 1; }; }
unrecord() { sed '/^rules /d' "$1/docs/rust-kit/VERSION" >"$1/v.tmp" && cat "$1/v.tmp" >"$1/docs/rust-kit/VERSION" && rm -f "$1/v.tmp"; }

# ── a kit of our own, in two versions ────────────────────────────────────────
K="$W/kit"
mkdir -p "$K"
cp -R "$KIT/scripts" "$KIT/hooks" "$KIT/references" "$KIT/template" "$KIT/bricks" "$KIT/SKILL.md" "$K/"
kgit() { git -C "$K" -c user.name=test -c user.email=test@example.invalid "$@"; }
UPDATE="$K/scripts/update-project.sh"

# Version 1: older rules, one older page.
printf '# Working rules\n\nThe rules as an earlier kit shipped them.\n' >"$K/template/AGENTS.md"
printf '\nA sentence only the earlier page had.\n' >>"$K/references/refactor.md"
echo "2020.01.01" >"$K/VERSION"
{ git init -q "$K" && kgit add -A && kgit commit -qm "kit version 1"; } || { echo "FAIL  could not create the test kit"; exit 1; }

A="$W/from history"   # no note of its rules: found in the kit's git history
B="$W/from note"      # carries the note of its rules
C="$W/edited"         # its owner edited AGENTS.md
D="$W/other gate"     # its gate.sh is not the kit's
N="$W/no note"        # no note, and updated from a kit without history
for p in "$A" "$B" "$C" "$D" "$N"; do scaffold "$p"; done
unrecord "$A"
unrecord "$N"
printf '\nOur own rule: deploys happen on Tuesdays.\n' >>"$C/AGENTS.md"
printf '\n# changed here\n' >>"$D/gate.sh"
is "a project scaffolded from version 1 notes which rules it holds" grep -q '^rules ' "$B/docs/rust-kit/VERSION"

# Version 2: the real rules and pages.
cp "$KIT/template/AGENTS.md" "$K/template/AGENTS.md"
cp "$KIT/references/refactor.md" "$K/references/refactor.md"
echo "2020.02.02" >"$K/VERSION"
{ kgit add -A && kgit commit -qm "kit version 2"; } || { echo "FAIL  could not create version 2 of the test kit"; exit 1; }
K2="$W/kit without history"
cp -R "$K" "$K2"
rm -rf "${K2:?}/.git"

# ── an older project, never edited ───────────────────────────────────────────
(cd "$A" && printf '%s full %s\n%s\n' "$(./gate.sh fingerprint)" "2026-01-01T00:00:00Z" "GATE PASS · test" >.gate-pass)
echo "kept by the team" >"$A/docs/rust-kit/our-notes.md"
before="$(tree "$A")"
out="$("$UPDATE" "$A" --check 2>&1)"
rc=$?
same "--check reports an out-of-date project with exit 1" "$rc" 1
is "and says what a run would do" sh -c 'printf "%s" "$1" | grep -q "would be replaced"' _ "$out"
same "--check changes nothing" "$before" "$(tree "$A")"
fp_before="$(fp "$A")"
policy_before="$(policy "$A")"
code_before="$(code "$A")"
out="$("$UPDATE" "$A" 2>&1)"
same "updating an older project succeeds" "$?" 0
is "the rules found in the kit's history are replaced" cmp -s "$A/AGENTS.md" "$K/template/AGENTS.md"
is "the pages are replaced" cmp -s "$A/docs/rust-kit/refactor.md" "$K/references/refactor.md"
is "the worked example is still there" test -f "$A/docs/rust-kit/example/crates/domain/src/order.rs"
is "a file of the project's own among the pages is left alone" grep -q 'kept by the team' "$A/docs/rust-kit/our-notes.md"
is "the record names the new kit and keeps the kind of project" grep -q '^kit 2020\.02\.02 · new project, no postgres · ' "$A/docs/rust-kit/VERSION"
is "and notes the rules it now holds" grep -q '^rules ' "$A/docs/rust-kit/VERSION"
is "the report names the versions" sh -c 'printf "%s" "$1" | grep -q "kit 2020.01.01 → 2020.02.02"' _ "$out"
same "no policy file is touched" "$policy_before" "$(policy "$A")"
same "no code is touched" "$code_before" "$(code "$A")"
same "the gate's fingerprint is unchanged" "$fp_before" "$(fp "$A")"
is "so the project is still verified" sh -c "cd '$A' && ./gate.sh verified"
after="$(tree "$A")"
out="$("$UPDATE" "$A" 2>&1)"
is "a second run says the project is current" sh -c 'printf "%s" "$1" | grep -q "is current with kit 2020.02.02"' _ "$out"
same "and changes nothing" "$after" "$(tree "$A")"
is "--check now exits 0" "$UPDATE" "$A" --check

# ── the note alone is enough: a kit without git history ──────────────────────
"$K2/scripts/update-project.sh" "$B" >/dev/null 2>&1
is "rules noted at install are replaced by a kit without history" cmp -s "$B/AGENTS.md" "$K2/template/AGENTS.md"
"$K2/scripts/update-project.sh" "$N" >/dev/null 2>&1
is "rules that cannot be recognised are kept" grep -q 'as an earlier kit shipped them' "$N/AGENTS.md"
is "with the kit's version alongside" cmp -s "$N/AGENTS.md.kit" "$K2/template/AGENTS.md"

# ── rules the owner edited ───────────────────────────────────────────────────
rules_before="$(cksum <"$C/AGENTS.md")"
out="$("$UPDATE" "$C" 2>&1)"
same "updating a project with edited rules succeeds" "$?" 0
same "edited rules are never overwritten" "$rules_before" "$(cksum <"$C/AGENTS.md")"
is "the kit's version is written alongside" cmp -s "$C/AGENTS.md.kit" "$K/template/AGENTS.md"
is "the report says so" sh -c 'printf "%s" "$1" | grep -q "kept: it is yours"' _ "$out"
is "the pages are still replaced" cmp -s "$C/docs/rust-kit/refactor.md" "$K/references/refactor.md"
after="$(tree "$C")"
"$UPDATE" "$C" >/dev/null 2>&1
same "a second run changes nothing" "$after" "$(tree "$C")"
rm -f "$C/AGENTS.md.kit" # the owner merged what they wanted
after="$(tree "$C")"
"$UPDATE" "$C" >/dev/null 2>&1
same "the same version is not offered twice" "$after" "$(tree "$C")"
is "--check exits 0 once there is nothing new to offer" "$UPDATE" "$C" --check
printf '\nA later rule.\n' >>"$K/template/AGENTS.md"
before="$(tree "$C")"
"$UPDATE" "$C" >/dev/null 2>&1
same "a kit change not yet committed reaches no project" "$before" "$(tree "$C")"
{ kgit add -A && kgit commit -qm "a later rule"; } || { echo "FAIL  could not commit the later rule"; exit 1; }
"$UPDATE" "$C" >/dev/null 2>&1
is "a later version of the kit's rules is offered again" cmp -s "$C/AGENTS.md.kit" "$K/template/AGENTS.md"
same "and the edited rules are still untouched" "$rules_before" "$(cksum <"$C/AGENTS.md")"
kgit checkout -q -- template/AGENTS.md

# ── a project on another gate ────────────────────────────────────────────────
policy_before="$(policy "$D")"
out="$("$UPDATE" "$D" 2>&1)"
same "a project on another gate is not an error" "$?" 0
is "its rules are kept" grep -q 'as an earlier kit shipped them' "$D/AGENTS.md"
is "its pages are kept" grep -q 'only the earlier page had' "$D/docs/rust-kit/refactor.md"
is "the kit's rules are offered alongside" cmp -s "$D/AGENTS.md.kit" "$K/template/AGENTS.md"
is "the report names the file that differs" sh -c 'printf "%s" "$1" | grep -q "gate.sh is not the kit"' _ "$out"
same "and its policy is untouched" "$policy_before" "$(policy "$D")"

# ── a current project, and what is refused ───────────────────────────────────
E="$W/current"
scaffold "$E"
before="$(tree "$E")"
out="$("$UPDATE" "$E" 2>&1)"
is "a project from the current kit is reported current" sh -c 'printf "%s" "$1" | grep -q "is current with kit"' _ "$out"
same "and left untouched" "$before" "$(tree "$E")"
mkdir -p "$W/plain"
is "a directory without gate.sh is refused" sh -c "! '$UPDATE' '$W/plain'"
is "a path inside the kit is refused" sh -c "! '$UPDATE' '$K/template'"
is "a missing directory is refused" sh -c "! '$UPDATE' '$W/nowhere'"
is "an unknown option is refused" sh -c "! '$UPDATE' '$E' --force"
is "and so is a call without a project" sh -c "! '$UPDATE'"

# ── an adopted repository that keeps its own AGENTS.md ───────────────────────
R="$W/adopted"
mkdir -p "$R/src"
printf '[package]\nname = "legacy"\nversion = "0.1.0"\nedition = "2021"\n' >"$R/Cargo.toml"
echo 'pub fn f() {}' >"$R/src/lib.rs"
printf '# Our own notes for agents\n' >"$R/AGENTS.md"
adopt_out="$("$K/scripts/adopt.sh" "$R" 2>&1)"
is "adoption keeps the repository's own AGENTS.md and puts the kit's alongside" sh -c "grep -q 'Our own notes' '$R/AGENTS.md' && cmp -s '$R/AGENTS.md.kit' '$K/template/AGENTS.md'"
is "adoption says a crate without a license will fail cargo deny, and how to fix it" sh -c 'printf "%s" "$1" | grep -q "no license" && printf "%s" "$1" | grep -q "publish = false"' _ "$adopt_out"
is "adoption makes sure build output is ignored" grep -qx '/target' "$R/.gitignore"
is "and notes that the kit's rules were offered" grep -q '^offered ' "$R/docs/rust-kit/VERSION"

# A manifest with its own [lints.rust] keeps it alone: the kit's goes alongside, never a second
# table with the same name (textwrap, in a trial: `duplicate key`).
L="$W/own-lints"
mkdir -p "$L/src"
printf '[package]\nname = "own_lints"\nversion = "0.1.0"\nedition = "2021"\npublish = false\n\n[lints.rust]\nunexpected_cfgs = "warn"\n' >"$L/Cargo.toml"
echo 'pub fn f() {}' >"$L/src/lib.rs"
"$K/scripts/adopt.sh" "$L" >/dev/null 2>&1
is "adoption leaves a manifest's own [lints.rust] as the only one" sh -c "[ \"\$(grep -c '^\[lints.rust\]' '$L/Cargo.toml')\" = 1 ] && [ -f '$L/Cargo.lints.kit.toml' ]"
is "and the manifest still parses" sh -c "cd '$L' && cargo metadata --format-version 1 --no-deps --offline >/dev/null 2>&1"

before="$(tree "$R")"
out="$("$UPDATE" "$R" 2>&1)"
same "an update right after adoption changes nothing" "$before" "$(tree "$R")"
is "and says there is nothing to update" sh -c 'printf "%s" "$1" | grep -q "nothing to update"' _ "$out"

# ── the agent hooks let it run, and do not hold a turn afterwards ────────────
# ── policy files follow the kit while nobody edited them ─────────────────────
G="$W/policy kit"      # its deny.toml is the kit's as shipped
H="$W/policy edited"   # its owner edited deny.toml (and relocked)
for p in "$G" "$H"; do scaffold "$p"; done
printf '\n# the owner allows one more\n' >>"$H/deny.toml"
(cd "$H" && ./gate.sh relock >/dev/null 2>&1)
# Version 3 of the kit allows one more licence.
sed -i.bak 's/^  "Zlib",$/  "Zlib",\n  "0BSD",/' "$K/template/deny.toml" && rm -f "$K/template/deny.toml.bak"
{ kgit add -A && kgit commit -qm "kit version 3: one more licence"; } || { echo "FAIL  could not create version 3 of the test kit"; exit 1; }
out="$("$UPDATE" "$G" --check 2>&1)"
is "--check names the policy file that would follow the kit" sh -c 'printf "%s" "$1" | grep -q "would be replaced with the kit.s: deny.toml"' _ "$out"
"$UPDATE" "$G" >/dev/null 2>&1
is "an unedited deny.toml follows the kit" cmp -s "$G/deny.toml" "$K/template/deny.toml"
is "and the policy is relocked: its lock holds" sh -c 'cd "$1" && ./gate.sh arch 2>/dev/null | grep -q "policy ok"' _ "$G"
before="$(policy "$H")"
out="$("$UPDATE" "$H" 2>&1)"
same "an edited deny.toml is kept, and nothing of the policy moves" "$before" "$(policy "$H")"
is "and the answer says it was kept" sh -c 'printf "%s" "$1" | grep -q "kept, edited here: deny.toml"' _ "$out"
# A lock that did not hold before is never relocked by the updater.
I="$W/policy unlocked"
scaffold "$I"
git -C "$K" show HEAD~1:template/deny.toml >"$I/deny.toml" 2>/dev/null
printf '\n' >>"$I/clippy.toml"
"$UPDATE" "$I" >/dev/null 2>&1
is "a lock that did not hold before stays unlocked" sh -c 'cd "$1" && ! ./gate.sh arch 2>/dev/null | grep -q "policy ok"' _ "$I"

# ── bans: what the project held when the kit came stays its choice ─────────────
B1="$W/bans"
mkdir -p "$B1"
printf '[bans]\ndeny = [\n  { crate = "openssl", reason = "TLS is rustls only" },\n  { crate = "native-tls", reason = "TLS is rustls only" },\n]\n\n[sources]\nx = 1\n' >"$B1/deny.toml"
printf '[[package]]\nname = "native-tls"\nversion = "0.2.18"\n\n[[package]]\nname = "ureq"\nversion = "3"\n' >"$B1/Cargo.lock"
(. "$K/scripts/lib.sh" && fit_bans "$B1/deny.toml" "$B1/Cargo.lock")
is "a ban on a crate the lock already holds is dropped, and said why" grep -q '^  # native-tls: in the dependency graph before the kit came' "$B1/deny.toml"
is "a ban on any other crate stays" grep -q '{ crate = "openssl"' "$B1/deny.toml"
is "nothing outside [bans] is touched" grep -q '^x = 1$' "$B1/deny.toml"
O="$W/bans later"      # took up native-tls after the kit came: its ban stays
scaffold "$O"
printf '\n[[package]]\nname = "native-tls"\nversion = "0.2.18"\n' >>"$O/Cargo.lock"
"$UPDATE" "$O" >/dev/null 2>&1
is "a banned crate taken up after the kit came stays banned" grep -q '{ crate = "native-tls"' "$O/deny.toml"

# ── lint lines follow the kit while nobody chose them ──────────────────────────
L="$W/lints kit"       # its lint lines are the kit's
M="$W/lints edited"    # its owner raised one
for p in "$L" "$M"; do scaffold "$p"; done
sed -i.bak 's/^missing_docs = "warn"$/missing_docs = "deny"/' "$M/Cargo.toml" && rm -f "$M/Cargo.toml.bak"
(cd "$M" && ./gate.sh relock >/dev/null 2>&1)
# Version 4 of the kit lowers a lint's level.
sed -i.bak 's/^unreachable_pub = "deny"$/unreachable_pub = "warn"/; s/^missing_docs = "warn"$/missing_docs = "allow"/' "$K/template/Cargo.toml" && rm -f "$K/template/Cargo.toml.bak"
{ kgit add -A && kgit commit -qm "kit version 4: lint levels"; } || { echo "FAIL  could not create version 4 of the test kit"; exit 1; }
out="$("$UPDATE" "$L" 2>&1)"
is "a lint line at a value the kit shipped follows the kit" grep -q '^unreachable_pub = "warn"$' "$L/Cargo.toml"
is "and the answer says which" sh -c 'printf "%s" "$1" | grep -q "follow the kit: .*unreachable_pub"' _ "$out"
is "and the policy is relocked" sh -c 'cd "$1" && ./gate.sh arch 2>/dev/null | grep -q "policy ok"' _ "$L"
"$UPDATE" "$M" >/dev/null 2>&1
is "a lint line its owner chose is kept" grep -q '^missing_docs = "deny"$' "$M/Cargo.toml"

if command -v jq >/dev/null 2>&1; then
    GUARD="$KIT/hooks/rust-guard.sh"
    F="$W/hooked"
    scaffold "$F"
    "$KIT/scripts/kit.sh" enable "$F" >/dev/null # the guard applies only where it is enabled
    printf '# Working rules\n\nThe rules as an earlier kit shipped them.\n' >"$F/AGENTS.md"
    printf 'rules %s\n' "$(cksum <"$F/AGENTS.md" | awk '{ print $1 "-" $2 }')" >>"$F/docs/rust-kit/VERSION"
    (cd "$F" && printf '%s full %s\n%s\n' "$(./gate.sh fingerprint)" "2026-01-01T00:00:00Z" "GATE PASS · test" >.gate-pass)
    call="$(jq -cn --arg cmd "\"$UPDATE\" ." --arg c "$F" '{hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: {command: $cmd}, cwd: $c, session_id: "u1"}')"
    same "the guard lets a project session run the updater" "$(printf '%s' "$call" | "$GUARD" pre)" ""
    "$UPDATE" "$F" >/dev/null 2>&1
    is "the updater replaced the rules there" cmp -s "$F/AGENTS.md" "$K/template/AGENTS.md"
    stop="$(jq -cn --arg c "$F" '{hook_event_name: "Stop", cwd: $c, stop_hook_active: false, session_id: "u1"}')"
    same "and the stop hook does not hold the turn after an update" "$(printf '%s' "$stop" | "$GUARD" stop)" ""
    jq -cn --arg f "$F/crates/domain/src/lib.rs" --arg c "$F" '{hook_event_name: "PreToolUse", tool_name: "Edit", tool_input: {file_path: $f}, cwd: $c, session_id: "u1"}' | "$GUARD" pre >/dev/null
    echo '// a real change' >>"$F/crates/domain/src/lib.rs"
    is "while its own change to the code afterwards is still held" sh -c 'printf "%s" "$1" | "$2" stop | jq -e ".decision == \"block\""' _ "$stop" "$GUARD"
else
    echo "note: jq is not installed, so the checks against the agent hooks were skipped"
fi

echo "update tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
