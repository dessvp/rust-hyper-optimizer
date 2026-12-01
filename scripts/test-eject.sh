#!/usr/bin/env bash
# test-eject.sh — tests for scripts/eject.sh, in a sandbox.
#
# A scaffold in its own repository (with the pre-push backstop), a scaffold in a folder of a
# larger repository, and an adopted crate that kept files of its own: the dry run lists and
# changes nothing; --apply leaves the code and takes out every trace of the kit it placed.
# No build: the manifests are checked with `cargo metadata --offline`.
set -u

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d "${TMPDIR:-/tmp}/kit eject.XXXXXX")"
W="$(cd -P "$W" && pwd)"
trap 'rm -rf "${W:?}"' EXIT
export CLAUDE_CONFIG_DIR="$W/claude"
EJECT="$KIT/scripts/eject.sh"
PASS=0
FAIL=0

is() { # is <label> <command…>
    local label="$1"
    shift
    if "$@" >/dev/null 2>&1; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL  $label"; fi
}
tree() { (cd "$1" && find . -path ./target -prune -o -path ./.git -prune -o -type f -print0 | sort -z | xargs -0 cksum | cksum); }
has() { printf '%s\n' "$1" | grep -qF -- "$2"; }
traces() { # kit traces left in the project $1, one per line
    (cd "$1" && grep -rlE 'kit:example|kit:borrow|^\[package\.metadata\.kit\]|rust-guard|single definition of done' \
        --exclude-dir=target --exclude-dir=.git . 2>/dev/null)
    for f in gate.sh .gate-lock .gate-baseline .gate-pass AGENTS.md docs/rust-kit .githooks .claude clippy.toml deny.toml rustfmt.toml; do
        [ -e "$1/$f" ] && echo "$f"
    done
    grep -qxE '/\.gate-(pass|run)' "$1/.gitignore" 2>/dev/null && echo ".gitignore lines"
    return 0
}
g() { local d="$1"; shift; git -C "$d" -c user.name=t -c user.email=t@example.invalid "$@"; }

# ── a scaffold in a repository of its own ────────────────────────────────────
S="$W/service"
"$KIT/scripts/new-project.sh" "$S" --name svc --no-pg >/dev/null 2>&1 || { echo "FAIL  could not scaffold"; exit 1; }
(cd "$S" && printf '%s full 2026-01-01T00:00:00Z\nGATE PASS · test\n' "$(./gate.sh fingerprint)" >.gate-pass)
g "$S" add -A && g "$S" commit -q -m scaffold
before="$(tree "$S")"
dry="$("$EJECT" "$S" 2>&1)"
is "the dry run succeeds" test $? -eq 0
is "and changes nothing" test "$before" = "$(tree "$S")"
is "nor git's hooks path" test "$(git -C "$S" config --get core.hooksPath)" = .githooks
for item in gate.sh .gate-lock .gate-pass AGENTS.md CLAUDE.md docs/rust-kit .claude/hooks/rust-guard.sh .claude/settings.json .githooks/pre-push clippy.toml deny.toml rustfmt.toml; do
    is "the dry run lists $item" has "$dry" "  $item"
done
is "it lists the hooks path, the ignore lines and the marked code" sh -c 'printf "%s" "$1" | grep -q "core.hooksPath" && printf "%s" "$1" | grep -q "/.gate-pass" && printf "%s" "$1" | grep -q "crates/domain/src/order.rs"' _ "$dry"
is "it says what it keeps: the build settings, the lint tables, the vendored crate" sh -c 'printf "%s" "$1" | grep -q "rust-toolchain.toml.*--all" && printf "%s" "$1" | grep -q "Cargo.toml.*lint" && printf "%s" "$1" | grep -q "crates/lifecycle"' _ "$dry"
out="$("$EJECT" "$S" --apply 2>&1)"
is "--apply succeeds" test $? -eq 0
left="$(traces "$S")"
is "no trace of the kit is left" test -z "$left"
[ -z "$left" ] || printf '      left: %s\n' $left
is "git's own hooks folder is used again" test -z "$(git -C "$S" config --get core.hooksPath)"
is "the code is all there" sh -c "cd '$S' && [ -f crates/domain/src/order.rs ] && [ -f crates/lifecycle/src/lib.rs ] && [ -f Cargo.lock ] && [ -f fuzz/fuzz_targets/order_events.rs ]"
is "the manifests still parse" sh -c "cd '$S' && cargo metadata --format-version 1 --no-deps --offline"
is "the toolchain pin and cargo config are kept without --all" test -f "$S/rust-toolchain.toml" -a -f "$S/.cargo/config.toml"
is "the workspace lints are kept" grep -q '^\[workspace\.lints' "$S/Cargo.toml"
is "a kit:borrow reason survives as a plain comment" grep -q '^// a view over an error that exists only' "$S/crates/adapters/src/telemetry.rs"
is "a doc block keeps its own lines when its kit:example note goes" sh -c "head -3 '$S/crates/domain/src/order.rs' | grep -q '^//! The order entity' && ! grep -q 'Mirror its shape' '$S/crates/domain/src/order.rs'"
is "no doc block is left ending in an empty //! line" sh -c "! grep -rn -A1 '^//!\$' '$S/crates' --include='*.rs' | grep -qE '^[^:]+-[0-9]+-(use |\$|#!?\[|pub |mod )'"
is "the change is only removals and the marker edits git can show" sh -c "cd '$S' && git status --porcelain | grep -qv '^ [DM] \\|^D '; [ \$? -ne 0 ]"
again="$("$EJECT" "$S" 2>&1)"
is "ejecting twice is refused: nothing of the kit is left" sh -c '! "$1" "$2" >/dev/null 2>&1' _ "$EJECT" "$S"
"$EJECT" "$S" --apply --all >/dev/null 2>&1 || true
g "$S" stash -q 2>/dev/null
g "$S" checkout -q . 2>/dev/null
"$EJECT" "$S" --apply --all >/dev/null 2>&1
is "--all also takes the toolchain pin and the cargo config" test ! -e "$S/rust-toolchain.toml" -a ! -e "$S/.cargo"
is "and still leaves the manifests valid" sh -c "cd '$S' && cargo metadata --format-version 1 --no-deps --offline"

# ── a scaffold in a folder of a larger repository ────────────────────────────
M="$W/mono"
mkdir -p "$M/old/src"
git init -q -b main "$M"
printf '[package]\nname = "old"\nversion = "0.1.0"\nedition = "2021"\n' >"$M/old/Cargo.toml"
echo 'pub fn old() {} // kit:example is only a phrase here' >"$M/old/src/lib.rs"
mkdir -p "$M/.githooks" && printf '#!/bin/sh\nexit 0\n' >"$M/.githooks/pre-commit"
g "$M" config core.hooksPath .husky
g "$M" add -A && g "$M" commit -q -m base
"$KIT/scripts/new-project.sh" "$M/stack" --name stack --kind lib >/dev/null 2>&1 || echo "FAIL  could not scaffold into a folder"
g "$M" add -A && g "$M" commit -q -m stack
outside="$(cd "$M" && find old .githooks -type f -print0 | sort -z | xargs -0 cksum | cksum)"
dry="$("$EJECT" "$M/stack" 2>&1)"
is "in a folder: the dry run names no hooks path and nothing outside the folder" sh -c '! printf "%s" "$1" | grep -qE "hooksPath|\.\./|old/"' _ "$dry"
"$EJECT" "$M/stack" --apply >/dev/null 2>&1
is "in a folder: --apply leaves no trace in it" test -z "$(traces "$M/stack")"
is "and touches nothing outside it, not even a phrase in another crate" test "$outside" = "$(cd "$M" && find old .githooks -type f -print0 | sort -z | xargs -0 cksum | cksum)"
is "and leaves the repository's hooks path as it was" test "$(git -C "$M" config --get core.hooksPath)" = .husky
is "the folder's manifests still parse" sh -c "cd '$M/stack' && cargo metadata --format-version 1 --no-deps --offline"
is "git shows only changes inside the folder" sh -c "cd '$M' && [ -z \"\$(git status --porcelain | grep -v ' stack/')\" ]"

# ── an adopted crate that kept files of its own ──────────────────────────────
A="$W/adopted"
mkdir -p "$A/src"
git init -q -b main "$A"
printf '[package]\nname = "adopted"\nversion = "0.1.0"\nedition = "2021"\npublish = false\n' >"$A/Cargo.toml"
echo 'pub fn f() {}' >"$A/src/lib.rs"
printf '# Our own rules\n\nKeep these.\n' >"$A/AGENTS.md"
printf 'max_width = 120\n' >"$A/rustfmt.toml"
g "$A" add -A && g "$A" commit -q -m mine
"$KIT/scripts/adopt.sh" "$A" >/dev/null 2>&1 || echo "FAIL  could not adopt"
is "adoption put the kit's versions beside the owner's files" test -f "$A/AGENTS.md.kit" -a -f "$A/rustfmt.toml.kit"
printf '\n# a rule of the owner\n' >>"$A/clippy.toml"
g "$A" add -A && g "$A" commit -q -m adopted
dry="$("$EJECT" "$A" 2>&1)"
is "the owner's AGENTS.md is kept and said so" sh -c 'printf "%s" "$1" | grep -q "AGENTS.md *the project.s own rules"' _ "$dry"
"$EJECT" "$A" --apply >/dev/null 2>&1
is "the owner's rules and rustfmt.toml survive, unchanged" sh -c "grep -q 'Keep these.' '$A/AGENTS.md' && [ \"\$(cat '$A/rustfmt.toml')\" = 'max_width = 120' ]"
is "the kit's copies beside them are gone" test ! -e "$A/AGENTS.md.kit" -a ! -e "$A/rustfmt.toml.kit"
is "a kit file the owner then edited is kept" test -f "$A/clippy.toml"
is "the gate, its records and the docs are gone" test ! -e "$A/gate.sh" -a ! -e "$A/.gate-lock" -a ! -e "$A/.gate-baseline" -a ! -e "$A/docs"
is "the crate still parses" sh -c "cd '$A' && cargo metadata --format-version 1 --no-deps --offline"

# ── files from an older kit ──────────────────────────────────────────────────
# A project made with an earlier kit holds the policy files as that kit shipped them. Eject
# recognises them through the kit's git history, as the updater does.
O="$W/older"
"$KIT/scripts/new-project.sh" "$O" --name older --kind lib >/dev/null 2>&1 || echo "FAIL  could not scaffold the older project"
old_deny="$(git -C "$KIT" log --format=%H -- template/deny.toml | tail -1)"
old_hook="$(git -C "$KIT" log --format=%H -- template/.githooks/pre-push | tail -1)"
if [ -n "$old_deny" ] && [ -n "$old_hook" ] && ! git -C "$KIT" show "$old_deny:template/deny.toml" | cmp -s - "$KIT/template/deny.toml"; then
    git -C "$KIT" show "$old_deny:template/deny.toml" >"$O/deny.toml"
    git -C "$KIT" show "$old_hook:template/.githooks/pre-push" >"$O/.githooks/pre-push"
    dry="$("$EJECT" "$O" 2>&1)"
    is "a deny.toml as an older kit shipped it is recognised as the kit's" sh -c 'printf "%s" "$1" | sed -n "/^Would remove:/,/^Would change:/p" | grep -qx "  deny.toml"' _ "$dry"
    is "and so is an older pre-push hook" sh -c 'printf "%s" "$1" | sed -n "/^Would remove:/,/^Would change:/p" | grep -qx "  .githooks/pre-push"' _ "$dry"
    printf '\n# the owner added this\n' >>"$O/deny.toml"
    dry="$("$EJECT" "$O" 2>&1)"
    is "an older kit file the owner then edited is kept" sh -c 'printf "%s" "$1" | grep -q "deny.toml *not a version the kit shipped"' _ "$dry"
else
    echo "note: the kit's history has no older deny.toml or pre-push hook here, so the older-kit checks were skipped"
fi

# ── refusals ─────────────────────────────────────────────────────────────────
mkdir -p "$W/plain"
is "a folder without the kit is refused" sh -c '! "$1" "$2"' _ "$EJECT" "$W/plain"
is "the kit's own template is refused" sh -c '! "$1" "$2"' _ "$EJECT" "$KIT/template"
is "an unknown option is refused" sh -c '! "$1" "$2" --force' _ "$EJECT" "$A"

echo "eject tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
