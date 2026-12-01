#!/usr/bin/env bash
# selftest.sh — prove the kit still works. Run it after changing any pin, lint or doc.
#
#   scripts/selftest.sh           test the hooks, the installer, the project updater, the design rules,
#                                 the pre-push backstop and eject, scaffold the service (with and without
#                                 Postgres) and every other kind (lib, cli, worker, engine), check they are formatted as
#                                 scaffolded and run the fast gate on each, then compile
#                                 and run every Rust block in references/*.md
#   scripts/selftest.sh --full    run the full gate on the scaffolds (Docker, Kani, fuzz) and
#                                 ./gate.sh coverage on the lib scaffold; shellcheck is required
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
# The probe crate at the end builds every crate in the catalog, and jemalloc's configure
# refuses a build path with a space in it ("Prefix should not contain spaces"). Its build
# output therefore goes to a directory without one; the scaffolds keep theirs under $WORK.
PLAIN="$(mktemp -d "${TMPDIR:-/tmp}/kit-selftest.XXXXXX")"
trap 'rm -rf "${WORK:?}" "${PLAIN:?}"' EXIT
PROBE_TARGET="${CARGO_TARGET_DIR:-$PLAIN/target}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$WORK/target}"
STATUS=0

run_gate() { # run_gate <dir> <label> [gate-mode]
    local out
    # GATE_NO_FIX: code must be clean exactly as written, not after clippy repairs it.
    out="$(cd "$1" && GATE_NO_FIX=1 ./gate.sh "${3:-fast}" 2>&1)" || true
    if printf '%s\n' "$out" | grep -q '^GATE PASS'; then
        echo "ok    $2: $(printf '%s\n' "$out" | grep '^GATE PASS')"
        # No scaffold has crate features or a publishable crate: the full gate says so.
        if [ "${3:-fast}" = full ]; then
            for line in 'features none(no crate has features)' 'semver none(skipped: nothing published)' 'minver none(skipped: nothing published)'; do
                printf '%s\n' "$out" | grep -qF "· $line" || { echo "FAIL  $2: the full gate did not say '$line'"; STATUS=1; }
            done
        fi
    else
        echo "FAIL  $2"
        printf '%s\n' "$out" | tail -40
        STATUS=1
    fi
}

# A project has to be formatted as it is scaffolded. The gate formats on a local pass, so
# it would hide this; CI is read-only and fails on any file rustfmt would change.
check_format() { # check_format <dir> <label>
    local out
    if out="$(cd "$1" && cargo fmt --all -- --check -l 2>&1)"; then
        echo "ok    $2: formatted as scaffolded"
    else
        echo "FAIL  $2: not formatted as scaffolded (format the template: cd template && cargo fmt --all)"
        printf '%s\n' "$out" | sed "s|^$1/||" | sort -u | head -20
        STATUS=1
    fi
}

if [ "$MODE" != "--docs" ]; then
    # The kit's own bash (hooks, the gate template, every script) passes shellcheck, with the
    # settings in .shellcheckrc. Without shellcheck the default run says so; --full fails.
    if command -v shellcheck >/dev/null 2>&1; then
        sh_files="$(cd "$KIT" && git ls-files '*.sh' '*/.githooks/pre-push' 2>/dev/null)"
        [ -n "$sh_files" ] || sh_files="$(cd "$KIT" && find hooks scripts template bricks evals -name '*.sh' -o -path '*/.githooks/pre-push' | sort)"
        # shellcheck disable=SC2086 # one file name per word: the kit's names have no spaces
        if out="$(cd "$KIT" && shellcheck $sh_files 2>&1)"; then
            echo "ok    shellcheck: $(printf '%s\n' "$sh_files" | wc -l | tr -d ' ') files clean ($(shellcheck --version | sed -n 's/^version: //p'))"
        else
            echo "FAIL  shellcheck"
            printf '%s\n' "$out" | head -60
            STATUS=1
        fi
    elif [ "$MODE" = "--full" ]; then
        echo "FAIL  shellcheck: not installed (brew install shellcheck | apt-get install shellcheck)"
        STATUS=1
    else
        echo "skip  shellcheck: not installed (brew install shellcheck | apt-get install shellcheck)"
    fi
    # Hooks, installer and updater, each in a sandbox: no Claude session, nothing global
    # touched.
    for suite in enforcement update rules backstop eject; do
        if out="$("$KIT/scripts/test-$suite.sh" 2>&1)"; then
            echo "ok    $suite: $(printf '%s\n' "$out" | tail -1)"
        else
            echo "FAIL  $suite"
            printf '%s\n' "$out" | tail -40
            STATUS=1
        fi
    done
    gate_mode=fast
    [ "$MODE" = "--full" ] && gate_mode=full
    "$KIT/scripts/new-project.sh" "$WORK/with-pg" --name selftest >/dev/null
    check_format "$WORK/with-pg" "scaffold (postgres)"
    run_gate "$WORK/with-pg" "scaffold (postgres)" "$gate_mode"
    "$KIT/scripts/new-project.sh" "$WORK/no-pg" --name selftest --no-pg >/dev/null
    check_format "$WORK/no-pg" "scaffold (--no-pg)"
    run_gate "$WORK/no-pg" "scaffold (--no-pg)" "$gate_mode"
    # Every other kind shares the core and brings its own face; each must pass as scaffolded.
    for kind in lib cli worker engine; do
        "$KIT/scripts/new-project.sh" "$WORK/kind-$kind" --name selftest --kind "$kind" >/dev/null
        check_format "$WORK/kind-$kind" "scaffold (--kind $kind)"
        run_gate "$WORK/kind-$kind" "scaffold (--kind $kind)" "$gate_mode"
    done
    # Coverage is a report: it prints a total, exits 0 and leaves the pass stamp alone.
    if [ "$MODE" = "--full" ]; then
        stamp="$(cat "$WORK/kind-lib/.gate-pass" 2>/dev/null)"
        if out="$(cd "$WORK/kind-lib" && ./gate.sh coverage 2>&1)" && printf '%s\n' "$out" | grep -q '^TOTAL' &&
            [ "$(cat "$WORK/kind-lib/.gate-pass" 2>/dev/null)" = "$stamp" ]; then
            echo "ok    coverage (--kind lib): $(printf '%s\n' "$out" | grep '^TOTAL' | awk '{ print "lines " $(NF-3) }'), a report only, stamp unchanged"
        else
            echo "FAIL  coverage (--kind lib)"
            printf '%s\n' "$out" | tail -20
            STATUS=1
        fi
    fi
    # Every optional brick is proven where it is used: added to a fresh service, which must
    # still pass, its own tests included. Nothing scaffolds them, so nothing else would.
    for brick in http-lifecycle grpc; do
        "$KIT/scripts/new-project.sh" "$WORK/brick-$brick" --name selftest --no-pg >/dev/null
        if out="$("$KIT/scripts/add-brick.sh" "$brick" "$WORK/brick-$brick" 2>&1)"; then
            # grpc's generated crate needs the owner's exemption. The selftest owns its
            # throwaway project, so it does what add-brick tells the owner to do.
            if [ "$brick" = grpc ]; then
                sed -i.bak 's/^LINT_EXEMPT=""/LINT_EXEMPT="proto"/' "$WORK/brick-$brick/gate.sh"
                rm -f "$WORK/brick-$brick/gate.sh.bak"
                (cd "$WORK/brick-$brick" && ./gate.sh relock >/dev/null)
            fi
            run_gate "$WORK/brick-$brick" "brick ($brick)" "$gate_mode"
        else
            echo "FAIL  brick ($brick): add-brick.sh"
            printf '%s\n' "$out" | tail -20
            STATUS=1
        fi
    done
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
rust-version = "1.99.1"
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
    # The kit's own bricks, used by the snippets that show them.
    echo "lifecycle = { path = \"$KIT/bricks/lifecycle\" }"
    # The probe depends on the whole catalog on purpose, used by a snippet or not: its
    # dependencies are excused from the gate's unused-dependency check by name.
    printf '\n[package.metadata.cargo-machete]\nignored = [%s]\n' \
        "$(catalog | sed -n 's/^\([a-z0-9_-]*\) = .*/"\1"/p' | paste -sd, -)"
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
cp "$KIT/scripts/selftest-mtls.rs" "$P/crates/probe/tests/mtls.rs"
# A certificate generator, for the handshake test only: it is not part of the catalog.
printf '\n[dev-dependencies]\nrcgen = { version = "0.14", default-features = false, features = ["ring", "pem"] }\n' >>"$P/crates/probe/Cargo.toml"

(cd "$P" && ./gate.sh relock >/dev/null)
export CARGO_TARGET_DIR="$PROBE_TARGET"
run_gate "$P" "references: $count snippets + stack pins"

# A claim in the docs that something does NOT compile is tested by trying to compile it.
must_not_compile() { # must_not_compile <label> <rust source> <text the error must contain>
    local out
    mkdir -p "$P/crates/probe/examples"
    printf '%s\n' "$2" >"$P/crates/probe/examples/negative.rs"
    if out="$(cd "$P" && cargo check -p probe --example negative 2>&1)"; then
        echo "FAIL  $1: it compiled"
        STATUS=1
    elif printf '%s' "$out" | grep -q -- "$3"; then
        echo "ok    $1: refused by the compiler"
    else
        echo "FAIL  $1: refused, but not for the expected reason ($3)"
        printf '%s\n' "$out" | tail -8
        STATUS=1
    fi
    rm -rf "${P:?}/crates/probe/examples"
}
must_not_compile "a bon builder without a required field" \
    'fn main() { let _ = probe::design_locks_8::ConnectRequest::builder().host("db").build(); }' \
    'build'


[ "$STATUS" -eq 0 ] && echo "SELFTEST PASS" || echo "SELFTEST FAIL"
exit "$STATUS"
