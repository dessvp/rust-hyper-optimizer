#!/usr/bin/env bash
# test-rules.sh — the gate's design rules, tested in both implementations.
#
# The rules (a state machine in the domain crate names its pattern and why; adapters and app
# own their data) are enforced twice: `./gate.sh arch` in bash, which decides, and
# `hydra audit` in Rust, which tells the model in milliseconds. Both are run on the same
# scaffolded project, clean and then broken in each way, and they must agree every time.
set -u

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d "${TMPDIR:-/tmp}/kit rules.XXXXXX")"
trap 'rm -rf "${W:?}"' EXIT
export HYDRA_CACHE="${HYDRA_CACHE:-$W/hydra-cache}"
export HYDRA_STATE="$W/hydra-state"
P="$W/project"
PASS=0
FAIL=0

"$KIT/scripts/new-project.sh" "$P" --name rules --no-pg >/dev/null 2>&1 || { echo "FAIL  could not scaffold"; exit 1; }
cd "$P" || exit 1

gate_says() { ./gate.sh arch >"$W/gate.out" 2>&1; }
audit_says() { "$KIT/scripts/hydra" audit "$P" >"$W/audit.out" 2>&1; }

# expect <label> <pass|fail> [text both must print when failing]
expect() {
    local label="$1" want="$2" text="${3:-}" g a ok=1
    gate_says
    g=$?
    audit_says
    a=$?
    if [ "$want" = pass ]; then
        [ "$g" -eq 0 ] && [ "$a" -eq 0 ] || ok=0
    else
        [ "$g" -ne 0 ] && [ "$a" -ne 0 ] || ok=0
        if [ -n "$text" ]; then
            grep -q -- "$text" "$W/gate.out" && grep -q -- "$text" "$W/audit.out" || ok=0
        fi
    fi
    if [ "$ok" -eq 1 ]; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        printf 'FAIL  %s (gate exit %s, audit exit %s)\n' "$label" "$g" "$a"
        sed 's/^/      gate:  /' "$W/gate.out" | head -4
        sed 's/^/      audit: /' "$W/audit.out" | head -4
    fi
}

DOMAIN=crates/domain/src/lib.rs
ADAPTERS=crates/adapters/src/lib.rs
APP=crates/app/src/main.rs
cp "$DOMAIN" "$W/domain.keep"
cp "$ADAPTERS" "$W/adapters.keep"
cp "$APP" "$W/app.keep"
restore() { cp "$W/domain.keep" "$DOMAIN"; cp "$W/adapters.keep" "$ADAPTERS"; cp "$W/app.keep" "$APP"; }

expect "a clean scaffold passes both" pass

# ── the Machine line ─────────────────────────────────────────────────────────
grep -v 'Machine:' "$W/domain.keep" | grep -v 'requests and its events carry no data' >"$DOMAIN"
expect "a state machine without a Machine line fails both" fail "Machine:"
restore
sed 's/^\/\/! Machine: .*/\/\/! Machine: lifecycle table, stored./' "$W/domain.keep" | grep -v 'requests and its events carry no data' >"$DOMAIN"
expect "a Machine line with no reason fails both" fail "Machine:"
restore
expect "restored, both pass again" pass

# ── unsafe: only a crate declared audited may lower the lint ─────────────────
printf '\n#[expect(unsafe_code, reason = "raw")]\npub fn raw() {}\n' >>"$ADAPTERS"
expect "lowering unsafe_code in a crate not declared audited fails both" fail "without declaring itself audited"
restore
printf '\n#![expect(\n    unsafe_code,\n    reason = "raw"\n)]\n' >"$W/inner.rs"
cat "$W/inner.rs" "$W/adapters.keep" >"$ADAPTERS"
expect "so does the multi-line inner form" fail "without declaring itself audited"
restore
cp crates/adapters/Cargo.toml "$W/adapters-manifest.keep"
printf '\n[package.metadata.kit]\nunsafe = "audited"\n' >>crates/adapters/Cargo.toml
printf '\n#[expect(unsafe_code, reason = "raw")]\npub fn raw() {}\n' >>"$ADAPTERS"
expect "a crate declared audited may lower it" pass
restore
cp "$W/adapters-manifest.keep" crates/adapters/Cargo.toml

# ── ownership ────────────────────────────────────────────────────────────────
printf '\n/// A view.\npub struct View<'"'"'a>(pub &'"'"'a str);\n' >>"$ADAPTERS"
expect "a public borrowing struct in adapters fails both" fail "lifetime parameter"
restore
printf '\n/// A view.\npub enum Shape<'"'"'a> { One(&'"'"'a str) }\n' >>"$ADAPTERS"
expect "a public borrowing enum in adapters fails both" fail "lifetime parameter"
restore
printf '\n/// A view.\npub trait Seen<'"'"'a> { fn get(&self) -> &'"'"'a str; }\n' >>"$ADAPTERS"
expect "a public borrowing trait in adapters fails both" fail "lifetime parameter"
restore
printf '\n/// A view.\npub(crate) struct Inner<'"'"'a>(pub &'"'"'a str);\nstruct Private<'"'"'a>(&'"'"'a str);\npub fn f<'"'"'a>(x: &'"'"'a str) -> &'"'"'a str { x }\n' >>"$ADAPTERS"
expect "crate-private types and borrowing functions are not the rule's business" pass
restore
printf '\n// kit:borrow a view that lives for one call\n#[derive(Debug)]\npub struct View<'"'"'a>(pub &'"'"'a str);\n' >>"$ADAPTERS"
expect "the kit:borrow excuse above the attributes is honoured" pass
restore
printf '\n// kit:borrow a view that lives for one call\npub struct View<'"'"'a>(pub &'"'"'a str);\npub struct Other<'"'"'a>(pub &'"'"'a str);\n' >>"$ADAPTERS"
expect "an excuse covers one type, not the next" fail "lifetime parameter"
restore
printf '\n/// A view in the composition root.\npub struct Wire<'"'"'a>(pub &'"'"'a str);\n' >>"$APP"
expect "the same rule holds in app" fail "lifetime parameter"
restore
printf '\n/// Borrowing is how the pure core stays allocation-free.\npub struct Window<'"'"'a>(pub &'"'"'a [u8]);\n' >>"$DOMAIN"
expect "the domain crate may borrow" pass
restore
expect "restored, both pass again" pass

# ── the full gate refuses it too ─────────────────────────────────────────────
printf '\n/// A view.\npub struct View<'"'"'a>(pub &'"'"'a str);\n' >>"$ADAPTERS"
out="$(GATE_NO_FIX=1 ./gate.sh fast 2>&1)"
if printf '%s\n' "$out" | grep -q '^GATE FAIL' && printf '%s\n' "$out" | grep -q 'arch FAIL'; then
    PASS=$((PASS + 1))
else
    FAIL=$((FAIL + 1))
    echo "FAIL  the fast gate does not fail on the ownership rule"
    printf '%s\n' "$out" | tail -5
fi
restore

# ── the supply-chain step names the fix for an unlicensed crate ──────────────
if PATH="$HOME/.cargo/gate-tools/bin:$PATH" command -v cargo-deny >/dev/null 2>&1; then
    sed -i.bak '/^publish.workspace = true/d' crates/domain/Cargo.toml && rm -f crates/domain/Cargo.toml.bak
    ./gate.sh relock >/dev/null 2>&1 # the scratch scaffold's own policy: this test is the owner
    out="$(PATH="$HOME/.cargo/gate-tools/bin:$PATH" GATE_NO_FIX=1 ./gate.sh 2>&1)"
    if printf '%s\n' "$out" | grep -q 'SKIPPED(offline)'; then
        echo "note: the advisory database could not be fetched, so the unlicensed-crate check was skipped"
    elif printf '%s\n' "$out" | grep -q 'has no license and may be published' && printf '%s\n' "$out" | grep -q '^GATE FAIL'; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        echo "FAIL  an unlicensed publishable crate does not get the fix named"
        printf '%s\n' "$out" | tail -8
    fi
else
    echo "note: cargo-deny is not installed, so the unlicensed-crate check was skipped"
fi

echo "rule tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
