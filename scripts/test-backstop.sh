#!/usr/bin/env bash
# test-backstop.sh — the pre-push hook, against a real bare remote, in a sandbox.
#
# A scaffolded project may push only the checked-out commit, only from a clean tree, and only
# when that tree is exactly what passed the full gate. The full gate itself is not run here
# (the self-test does that); a pass is recorded the way the gate records one.
set -u

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d "${TMPDIR:-/tmp}/kit backstop.XXXXXX")"
trap 'rm -rf "${W:?}"' EXIT
P="$W/project"
PASS=0
FAIL=0

check() { # check <label> <want: pass|fail> <command…>
    local label="$1" want="$2" got
    shift 2
    if "$@" >"$W/out" 2>&1; then got=pass; else got=fail; fi
    cp "$W/out" "$W/last"
    if [ "$got" = "$want" ]; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        echo "FAIL  $label (wanted $want, got $got)"
        sed 's/^/      /' "$W/out" | head -8
    fi
}

g() { git -C "$P" -c user.name=t -c user.email=t@example.invalid "$@"; }
push() { g push -q origin "$@"; }
# Records a full-gate pass of the tree as it is, the way the gate writes one.
record_pass() {
    local hash
    hash="$(cd "$P" && ./gate.sh fingerprint)"
    printf '%s full %s\nGATE PASS · test\n' "$hash" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >"$P/.gate-pass"
}

"$KIT/scripts/new-project.sh" "$P" --name backstop --no-pg >/dev/null 2>&1 || { echo "FAIL  could not scaffold"; exit 1; }
git init -q --bare "$W/remote.git"
g remote add origin "$W/remote.git"
g checkout -q -b main
g add -A
g commit -q -m scaffold

check "the scaffold routes git hooks to .githooks" pass test "$(g config core.hooksPath)" = ".githooks"
check "the hook is executable" pass test -x "$P/.githooks/pre-push"
check "the scaffold carries no forge workflow" pass test ! -e "$P/.github"
check "an unverified commit is refused" fail push main
check "and says what to do" pass grep -q "full gate" "$W/last"

record_pass
check "a verified, clean, checked-out commit is pushed" pass push main

echo '// more' >>"$P/crates/domain/src/lib.rs"
g commit -q -am "after the pass"
check "a commit made after the pass is refused" fail push main
record_pass
echo 'scratch' >"$P/notes.txt"
check "an untracked file blocks the push" fail push main
rm -f "$P/notes.txt"
check "removed again, the same commit goes out" pass push main

g branch -q side HEAD~1
check "a ref that is not the checked-out commit is refused" fail push side
check "deleting a remote ref is allowed" pass push --delete main

printf '\n# weakened\nexit 0\n' >>"$P/.githooks/pre-push"
check "an edited pre-push hook fails the gate's policy check" fail bash -c "cd '$P' && ./gate.sh arch"

echo "backstop tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
