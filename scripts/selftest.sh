#!/usr/bin/env bash
# selftest.sh — prove the kit still works. Run it after changing any pin, lint or doc.
#
#   scripts/selftest.sh           test the hooks and installer, scaffold both variants and
#                                 run the fast gate on each, then compile and run every
#                                 Rust block in references/*.md
#   scripts/selftest.sh --full    run the full gate on the scaffolds (Docker, Kani, fuzz)
#   scripts/selftest.sh --docs    only the references/*.md snippets and the stack pins
#
# The docs are tests: each ```rust block in references/ becomes a module of a probe crate
# that depends on every line of the catalog in references/stack.md and is linted with the
# template's own gate. A snippet or a pin that rots fails here.
set -eu

KIT="$(cd "$(dirname "$0")/.." && pwd)"
MODE="${1:-}"
# A space in the path on purpose: real projects live under names like "Application Support".
WORK="$(mktemp -d "${TMPDIR:-/tmp}/kit selftest.XXXXXX")"
trap 'rm -rf "${WORK:?}"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$WORK/target}"
STATUS=0

run_gate() { # run_gate <dir> <label> [gate-mode]
    local out
    # GATE_NO_FIX: code must be clean exactly as written, not after clippy repairs it.
    out="$(cd "$1" && GATE_NO_FIX=1 ./gate.sh ${3:-fast} 2>&1)" || true
    if printf '%s\n' "$out" | grep -q '^GATE PASS'; then
        echo "ok    $2: $(printf '%s\n' "$out" | grep '^GATE PASS')"
    else
        echo "FAIL  $2"
        printf '%s\n' "$out" | tail -40
        STATUS=1
    fi
}

if [ "$MODE" != "--docs" ]; then
    # Hooks and installer, in a sandbox: no Claude session, no build, nothing global touched.
    if out="$("$KIT/scripts/test-enforcement.sh" 2>&1)"; then
        echo "ok    enforcement: $(printf '%s\n' "$out" | tail -1)"
    else
        echo "FAIL  enforcement"
        printf '%s\n' "$out" | tail -40
        STATUS=1
    fi
    gate_mode=fast
    [ "$MODE" = "--full" ] && gate_mode=full
    "$KIT/scripts/new-project.sh" "$WORK/with-pg" --name selftest >/dev/null
    run_gate "$WORK/with-pg" "scaffold (postgres)" "$gate_mode"
    "$KIT/scripts/new-project.sh" "$WORK/no-pg" --name selftest --no-pg >/dev/null
    run_gate "$WORK/no-pg" "scaffold (--no-pg)" "$gate_mode"
fi

# ── docs snippets + stack pins ───────────────────────────────────────────────
P="$WORK/snippets"
mkdir -p "$P/crates/probe/src"
for f in rust-toolchain.toml rustfmt.toml clippy.toml gate.sh; do cp "$KIT/template/$f" "$P/$f"; done

catalog() { awk '/^```toml$/ { on = 1; next } /^```/ { on = 0 } on' "$KIT/references/stack.md"; }

{
    cat <<'EOF'
[workspace]
resolver = "3"
members = ["crates/*"]

[workspace.package]
version = "0.0.0"
edition = "2024"
rust-version = "1.100"
publish = false

[workspace.dependencies]
EOF
    catalog
    echo
    # The template's rust and clippy lint tables, verbatim. Cargo's unused-dependency
    # lint is left out: the probe depends on the whole catalog on purpose.
    awk '/^\[workspace\.lints\.(rust|clippy)\]/ { on = 1 } /^\[workspace\.lints\.cargo\]|^# ── Profiles/ { on = 0 } on' \
        "$KIT/template/Cargo.toml"
} >"$P/Cargo.toml"

{
    cat <<'EOF'
[package]
name = "probe"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
publish.workspace = true

[lints]
workspace = true

[dependencies]
EOF
    catalog | sed -n 's/^\([a-z0-9_-]*\) = .*/\1.workspace = true/p'
} >"$P/crates/probe/Cargo.toml"

{
    echo '//! Every Rust block from references/*.md, compiled under the workspace lints.'
    echo
} >"$P/crates/probe/src/lib.rs"
count=0
for md in "$KIT"/references/*.md; do
    base="$(basename "$md" .md | tr '-' '_')"
    awk -v dir="$P/crates/probe/src" -v base="$base" '
        /^```rust$/ { n++; out = sprintf("%s/%s_%d.rs", dir, base, n); on = 1; next }
        /^```/ && on { on = 0; close(out); next }
        on { print > out }
    ' "$md"
    for rs in "$P/crates/probe/src/${base}"_*.rs; do
        [ -f "$rs" ] || continue
        module="$(basename "$rs" .rs)"
        printf '/// Snippet from references/%s.\npub mod %s;\n' "$(basename "$md")" "$module" >>"$P/crates/probe/src/lib.rs"
        count=$((count + 1))
    done
done

mkdir -p "$P/crates/probe/tests"
cp "$KIT/scripts/selftest-behaviour.rs" "$P/crates/probe/tests/behaviour.rs"

(cd "$P" && ./gate.sh relock >/dev/null)
run_gate "$P" "references: $count snippets + stack pins"

[ "$STATUS" -eq 0 ] && echo "SELFTEST PASS" || echo "SELFTEST FAIL"
exit "$STATUS"
