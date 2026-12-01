#!/usr/bin/env bash
# test-rules.sh — the gate's design rules, tested.
#
# The rules (a state machine in the domain crate names its pattern and why; adapters and app
# own their data) are enforced by `./gate.sh arch`. It is run on a scaffolded project, clean
# and then broken in each way, and must pass and fail exactly when it should.
set -u

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d "${TMPDIR:-/tmp}/kit rules.XXXXXX")"
trap 'rm -rf "${W:?}"' EXIT
P="$W/project"
PASS=0
FAIL=0

"$KIT/scripts/new-project.sh" "$P" --name rules --no-pg >/dev/null 2>&1 || { echo "FAIL  could not scaffold"; exit 1; }
cd "$P" || exit 1

gate_says() { ./gate.sh arch >"$W/gate.out" 2>&1; }

# expect <label> <pass|fail> [text the gate must print when failing]
expect() {
    local label="$1" want="$2" text="${3:-}" g ok=1
    gate_says
    g=$?
    if [ "$want" = pass ]; then
        [ "$g" -eq 0 ] || ok=0
    else
        [ "$g" -ne 0 ] || ok=0
        if [ -n "$text" ]; then
            grep -q -- "$text" "$W/gate.out" || ok=0
        fi
    fi
    if [ "$ok" -eq 1 ]; then
        PASS=$((PASS + 1))
    else
        FAIL=$((FAIL + 1))
        printf 'FAIL  %s (gate exit %s)\n' "$label" "$g"
        sed 's/^/      gate:  /' "$W/gate.out" | head -4
    fi
}

DOMAIN=crates/domain/src/lib.rs
ADAPTERS=crates/adapters/src/lib.rs
APP=crates/app/src/main.rs
cp "$DOMAIN" "$W/domain.keep"
cp "$ADAPTERS" "$W/adapters.keep"
cp "$APP" "$W/app.keep"
restore() { cp "$W/domain.keep" "$DOMAIN"; cp "$W/adapters.keep" "$ADAPTERS"; cp "$W/app.keep" "$APP"; }

expect "a clean scaffold passes" pass

# ── the Machine line ─────────────────────────────────────────────────────────
grep -v 'Machine:' "$W/domain.keep" | grep -v '^//! requests; 2:' | grep -v '^//! picks the data-free' >"$DOMAIN"
expect "a state machine without a Machine line" fail "Machine:"
restore
sed 's/^\/\/! Machine: .*/\/\/! Machine: lifecycle table, stored./' "$W/domain.keep" | grep -v '^//! requests; 2:' | grep -v '^//! picks the data-free' >"$DOMAIN"
expect "a Machine line with no reason" fail "Machine:"
restore
expect "restored, it passes again" pass

# ── a hand-written transition function is proven by Kani ─────────────────────
ORDER=crates/domain/src/order.rs
cp "$ORDER" "$W/order.keep"
grep -v 'kani::proof' "$W/order.keep" >"$ORDER"
expect "a transition function with no Kani proof" fail "no #\[kani::proof\]"
cp "$W/order.keep" "$ORDER"
expect "with its proof back, it passes" pass

# ── unsafe: only a crate declared audited may lower the lint ─────────────────
printf '\n#[expect(unsafe_code, reason = "raw")]\npub fn raw() {}\n' >>"$ADAPTERS"
expect "lowering unsafe_code in a crate not declared audited" fail "without declaring itself audited"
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
expect "a public borrowing struct in adapters" fail "lifetime parameter"
restore
printf '\n/// A view.\npub enum Shape<'"'"'a> { One(&'"'"'a str) }\n' >>"$ADAPTERS"
expect "a public borrowing enum in adapters" fail "lifetime parameter"
restore
printf '\n/// A view.\npub trait Seen<'"'"'a> { fn get(&self) -> &'"'"'a str; }\n' >>"$ADAPTERS"
expect "a public borrowing trait in adapters" fail "lifetime parameter"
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
expect "restored, it passes again" pass

# ── dependencies: declared means used ────────────────────────────────────────
# Cargo's own lints for these rules start at Cargo 1.100; the gate holds them itself.
cp Cargo.toml "$W/root-manifest.keep"
cp crates/domain/Cargo.toml "$W/domain-manifest.keep"
restore_manifests() { cp "$W/root-manifest.keep" Cargo.toml; cp "$W/domain-manifest.keep" crates/domain/Cargo.toml; }
if PATH="$HOME/.cargo/gate-tools/bin:$PATH" command -v cargo-machete >/dev/null 2>&1; then
    awk '{ print } /^\[dependencies\]$/ { print "itoa = \"1\"" }' "$W/domain-manifest.keep" >crates/domain/Cargo.toml
    expect "a dependency no source file uses" fail 'unused dependency `itoa` in domain'
    printf '\n[package.metadata.cargo-machete]\nignored = ["itoa"]\n' >>crates/domain/Cargo.toml
    expect "a dependency excused in its manifest is let through" pass
    restore_manifests
else
    echo "note: cargo-machete is not installed, so the unused-dependency check was skipped"
fi
awk '{ print } /^\[workspace\.dependencies\]$/ { print "ryu = \"1\"" }' "$W/root-manifest.keep" >Cargo.toml
expect "a workspace dependency no crate inherits" fail 'unused workspace dependency `ryu`'
restore_manifests
awk '/^\[lints\]$/ { skip = 1; next } skip && /^workspace *= *true$/ { skip = 0; next } { skip = 0; print }' "$W/domain-manifest.keep" >crates/domain/Cargo.toml
expect "a crate that does not inherit the workspace lints" fail "must inherit the workspace lints"
restore_manifests
expect "restored, it passes again" pass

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
    # The same full run also builds the docs: a link to an item that does not exist fails it.
    printf '\n/// See [`NoSuchItem`] for more.\npub const DOC_PROBE: u8 = 0;\n' >>crates/domain/src/lib.rs
    ./gate.sh relock >/dev/null 2>&1 # the scratch scaffold's own policy: this test is the owner
    out="$(PATH="$HOME/.cargo/gate-tools/bin:$PATH" GATE_NO_FIX=1 ./gate.sh 2>&1)"
    if printf '%s\n' "$out" | grep -q 'SKIPPED(offline)'; then
        echo "note: the advisory database could not be fetched, so the unlicensed-crate check was skipped"
    elif printf '%s\n' "$out" | grep -q 'has no license and may be published' && printf '%s\n' "$out" | grep -q '^GATE FAIL'; then
        PASS=$((PASS + 1))
        if printf '%s\n' "$out" | grep -q 'NoSuchItem' && printf '%s\n' "$out" | grep -q '· doc FAIL'; then
            PASS=$((PASS + 1))
        else
            FAIL=$((FAIL + 1))
            echo "FAIL  a broken intra-doc link does not fail the doc step"
        fi
    else
        FAIL=$((FAIL + 1))
        echo "FAIL  an unlicensed publishable crate does not get the fix named"
        printf '%s\n' "$out" | tail -8
    fi
else
    echo "note: cargo-deny is not installed, so the unlicensed-crate check was skipped"
fi

# ── the mutation step's scope, in a folder of a larger repository ────────────────
# No build: `./gate.sh mutants-scope` prints the base and the files the step would mutate.
is() { # is <label> <command…>
    local label="$1"
    shift
    if "$@" >/dev/null 2>&1; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL  $label"; fi
}
scope() { (cd "$MR/stack" && ./gate.sh mutants-scope 2>&1); }
says() { printf '%s\n' "$1" | grep -qxF -- "$2"; }
MR="$W/mono"
g() { git -C "$MR" -c user.name=t -c user.email=t@example.invalid "$@"; }
mkdir -p "$MR/old/src"
git init -q -b main "$MR"
printf '[package]\nname = "old"\nversion = "0.1.0"\nedition = "2021"\n' >"$MR/old/Cargo.toml"
echo 'pub fn old() {}' >"$MR/old/src/lib.rs"
g add -A && g commit -q -m "the repository before the project"
"$KIT/scripts/new-project.sh" "$MR/stack" --name stack --kind lib >/dev/null 2>&1 || echo "FAIL  could not scaffold into a folder"
g add -A && g commit -q -m "the project folder"
out="$(scope)"
is "on the default branch with nothing changed, there is nothing to mutate" sh -c 'printf "%s" "$1" | grep -q "^mutants scope: none (against main)"' _ "$out"
g checkout -q -b feature
echo '// changed' >>"$MR/stack/crates/domain/src/lib.rs"
echo '// changed' >>"$MR/old/src/lib.rs"
g commit -q -am "a change inside and outside the folder"
echo 'pub fn fresh() {}' >"$MR/stack/crates/domain/src/fresh.rs"
echo 'pub fn fresh() {}' >"$MR/old/src/fresh.rs"
out="$(scope)"
is "a branch is compared with the merge-base of the default branch" sh -c 'printf "%s" "$1" | grep -q "^mutants scope: diff (against main)"' _ "$out"
is "a committed change in the folder is mutated, by a path relative to the folder" says "$out" "crates/domain/src/lib.rs"
is "so is an untracked file in the folder" says "$out" "crates/domain/src/fresh.rs"
is "Rust elsewhere in the repository is not" sh -c '! printf "%s" "$1" | grep -q "old/"' _ "$out"
is "and no path keeps the folder's name" sh -c '! printf "%s" "$1" | grep -q "^stack/"' _ "$out"
g branch -q -m main trunk
git -C "$MR" update-ref refs/remotes/origin/develop "$(git -C "$MR" rev-parse trunk)"
git -C "$MR" symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/develop
g checkout -q feature
out="$(scope)"
is "the remote's default branch is found by its HEAD, whatever it is called" sh -c 'printf "%s" "$1" | grep -q "^mutants scope: diff (against origin/develop)"' _ "$out"
out="$(cd "$MR/stack" && GATE_BASE=trunk ./gate.sh mutants-scope 2>&1)"
is "GATE_BASE wins" sh -c 'printf "%s" "$1" | grep -q "against trunk)"' _ "$out"
git -C "$MR" symbolic-ref -d refs/remotes/origin/HEAD
git -C "$MR" update-ref -d refs/remotes/origin/develop
g branch -q -D trunk
out="$(scope)"
is "with no base at all, only the uncommitted work counts" sh -c 'printf "%s" "$1" | grep -q "^mutants scope: diff (against the last commit)" && printf "%s\n" "$1" | grep -qx "crates/domain/src/fresh.rs" && ! printf "%s\n" "$1" | grep -qx "crates/domain/src/lib.rs"' _ "$out"
git -C "$MR" checkout -q --orphan unrelated
g commit -q -m "a history of its own"
g checkout -q feature
git -C "$MR" branch -q -m unrelated main
out="$(scope)"
is "a base with no common history falls back to the uncommitted work, without an error" sh -c 'printf "%s" "$1" | grep -q "^mutants scope: diff (against the last commit)" && ! printf "%s" "$1" | grep -qi "fatal"' _ "$out"
out="$(cd "$MR/stack" && GATE_MUTANTS=all ./gate.sh mutants-scope 2>&1)"
is "GATE_MUTANTS=all still means everything" sh -c 'printf "%s" "$1" | grep -q "^mutants scope: all"' _ "$out"

# ── a workspace of one framework and several servers, each crate with a declared role ──
# The layout of an MCP workspace: the framework (protocol, kit, testing), servers that each
# split into a pure core and a binary, and a certification tool. Roles are declared, not
# taken from crate names; several domain crates and nested member paths are ordinary.
F="$W/servers"
"$KIT/scripts/new-project.sh" "$F" --name servers --kind lib >/dev/null 2>&1 || echo "FAIL  could not scaffold the servers workspace"
member() { # member <path> <name> <role> <lib|bin> [path dependency…]
    local dir="$F/$1" name="$2" role="$3" kind="$4" dep
    shift 4
    mkdir -p "$dir/src"
    {
        printf '[package]\nname = "%s"\ndescription = "%s"\nversion.workspace = true\nedition.workspace = true\nrust-version.workspace = true\npublish.workspace = true\n' "$name" "$name"
        printf '\n[package.metadata.kit]\nrole = "%s"\n' "$role"
        if [ "$#" -gt 0 ]; then
            printf '\n[dependencies]\n'
            for dep in "$@"; do printf '%s = { path = "%s" }\n' "${dep##*/}" "$(printf '%s' "$1" | sed 's|[^/]*|..|g')/$dep"; done
        fi
        printf '\n[lints]\nworkspace = true\n'
    } >"$dir/Cargo.toml"
    if [ "$kind" = bin ]; then
        printf '//! The %s binary.\n\nfn main() {}\n' "$name" >"$dir/src/main.rs"
    else
        printf '//! The %s crate.\n' "$name" >"$dir/src/lib.rs"
    fi
}
member mcp-kit/protocol mcp-protocol domain lib
member mcp-kit/kit mcp-kit adapters lib
member mcp-kit/testing mcp-testing adapters lib
for srv in zephyr trino status; do
    member "mcp-$srv/core" "mcp-$srv-core" domain lib
    member "mcp-$srv/server" "mcp-$srv" app bin
done
member certify/core certify-core domain lib
member certify/cli certify app bin
awk '/^members = \[/ { print "members = [\"crates/*\", \"mcp-kit/*\", \"mcp-zephyr/*\", \"mcp-trino/*\", \"mcp-status/*\", \"certify/*\"]"; skip = 1; next }
     skip && /\]/ { skip = 0; next } skip { next } { print }' "$F/Cargo.toml" >"$F/Cargo.toml.tmp" && mv "$F/Cargo.toml.tmp" "$F/Cargo.toml"
roles="$(cd "$F" && cargo metadata --format-version 1 --no-deps --offline 2>/dev/null | jq -r '.packages[] | "\(.name) \(.metadata.kit.role // "other")"' | sort)"
is "every crate of the servers workspace has the role it declares" sh -c 'printf "%s\n" "$1" | grep -qx "mcp-protocol domain" && printf "%s\n" "$1" | grep -qx "mcp-trino app" && [ "$(printf "%s\n" "$1" | grep -c " domain$")" -ge 5 ]' _ "$roles"
is "no crate of the framework or the servers is role other" sh -c '! printf "%s\n" "$1" | grep -E "^(mcp|certify)" | grep -q " other$"' _ "$roles"
out="$(cd "$F" && ./gate.sh arch 2>&1)"
is "the gate's design rules hold on that layout" sh -c 'printf "%s" "$1" | grep -q "^ARCH PASS"' _ "$out"
[ -n "$(printf '%s' "$out" | grep '^ARCH PASS')" ] || printf '%s\n' "$out" | tail -8 | sed 's/^/      gate:  /'
muts="$(cd "$F" && cargo metadata --format-version 1 --no-deps --offline 2>/dev/null | jq -r '.packages[] | select((.metadata.kit.role // (if .name == "domain" then "domain" else "" end)) == "domain") | .name' | sort | tr '\n' ' ')"
is "mutation testing covers every domain crate: the protocol and each server's core" sh -c 'for c in mcp-protocol mcp-zephyr-core mcp-trino-core mcp-status-core certify-core; do printf "%s" "$1" | grep -qw "$c" || exit 1; done' _ "$muts"

is "the gate's throwaway Postgres runs with a memory and CPU cap" sh -c "grep -qE 'docker run [^|]*--memory \"\\\$PG_MEMORY\" --cpus \"\\\$PG_CPUS\"' '$KIT/template/gate.sh'"

echo "rule tests: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
