#!/usr/bin/env bash
# new-project.sh — scaffold a new workspace from the verified template.
#
#   scripts/new-project.sh <target-dir> [--kind <kind>] [--name <binary-name>] [--no-pg]
#
#   --kind    what the project is; the pure core (domain crate, lifecycle brick, gate,
#             policy, proofs, fuzzing, benchmarks, mutation testing) is the same for all:
#               service  HTTP API: adapters (axum, Postgres or memory) + app   (default)
#               lib      the pure core only: a library crate
#               cli      a command-line tool: arguments and stdin in, stdout out, exit codes
#               worker   a background worker: tokio, bounded queues, single-writer shards
#               engine   a low-latency engine: binary frames, one writer, no locks
#   --name    name of the binary (default: the target directory's name)
#   --no-pg   service only: leave out Postgres/sqlx and keep orders in memory
#
# The result is a complete, compiling workspace with the gate, the lints, CI and the
# reference docs (docs/rust-kit/). Nothing is generated from memory: files are copied.
set -eu

KIT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/lib.sh
. "$KIT/scripts/lib.sh"
TARGET=""
NAME=""
PG=1
KIND=service

while [ $# -gt 0 ]; do
    case "$1" in
        --name) NAME="${2:-}"; shift 2 ;;
        --no-pg) PG=0; shift ;;
        --kind) KIND="${2:-}"; shift 2 ;;
        -h | --help) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "unknown option: $1" >&2; exit 2 ;;
        *) if [ -n "$TARGET" ]; then echo "unexpected argument: $1" >&2; exit 2; fi; TARGET="$1"; shift ;;
    esac
done

[ -n "$TARGET" ] || { echo "usage: scripts/new-project.sh <target-dir> [--kind service|lib|cli|worker|engine] [--name <binary-name>] [--no-pg]" >&2; exit 2; }
case "$KIND" in
    service) ;;
    lib | cli | worker | engine) PG=0 ;; # only the service talks to a database
    *) echo "unknown --kind: $KIND (service, lib, cli, worker or engine)" >&2; exit 2 ;;
esac
outside_kit "$KIT" "$TARGET" || exit 1
if [ -e "$TARGET" ] && [ -n "$(ls -A "$TARGET" 2>/dev/null)" ]; then
    echo "refusing to scaffold into a non-empty directory: $TARGET" >&2
    echo "for an existing project use scripts/adopt.sh instead" >&2
    exit 1
fi
[ -n "$NAME" ] || NAME="$(basename "$TARGET")"
case "$NAME" in
    [a-z]*) ;;
    *) echo "binary name must start with a lowercase letter: $NAME" >&2; exit 2 ;;
esac
case "$NAME" in
    *[!a-z0-9-]*) echo "binary name may contain only a-z, 0-9 and '-': $NAME" >&2; exit 2 ;;
esac

mkdir -p "$TARGET"
TARGET="$(cd "$TARGET" && pwd)"
cp -R "$KIT/template/." "$TARGET/"
rm -rf "${TARGET:?}/faces"
rm -rf "${TARGET:?}/target" "${TARGET:?}/fuzz/target" "${TARGET:?}/fuzz/corpus" "${TARGET:?}/fuzz/artifacts" \
    "${TARGET:?}/.gate-pass" "${TARGET:?}/.gate-run" "${TARGET:?}/.rust-gate-off"

# ── optional parts ───────────────────────────────────────────────────────────
strip_tree "$TARGET" "$PG"

if [ "$PG" -eq 0 ]; then
    rm -rf "${TARGET:?}/migrations" "${TARGET:?}/.sqlx" \
        "${TARGET:?}/crates/adapters/src/pg" "${TARGET:?}/crates/adapters/src/pg.rs" \
        "${TARGET:?}/crates/adapters/tests/pg_orders.rs"
    rmdir "$TARGET/crates/adapters/tests" 2>/dev/null || true
fi

# ── kind: the shared core stays, the face is replaced ──────────────────────────
strip_kinds "$TARGET/Cargo.toml" "$KIND"
if [ "$KIND" != "service" ]; then
    rm -rf "${TARGET:?}/crates/adapters" "${TARGET:?}/crates/app"
    if [ -d "$KIT/template/faces/$KIND" ]; then
        cp -R "$KIT/template/faces/$KIND/." "$TARGET/"
    fi
fi

# ── binary name ──────────────────────────────────────────────────────────────
if [ -f "$TARGET/crates/app/Cargo.toml" ]; then
    awk -v name="$NAME" '
        /^\[\[bin\]\]/ { in_bin = 1 }
        in_bin && /^name = / { print "name = \"" name "\""; in_bin = 0; next }
        { print }
    ' "$TARGET/crates/app/Cargo.toml" >"$TARGET/crates/app/Cargo.toml.kit-tmp"
    mv "$TARGET/crates/app/Cargo.toml.kit-tmp" "$TARGET/crates/app/Cargo.toml"
fi
if [ "$KIND" = "service" ]; then
    sed -e "s|^description = .*|description = \"The $NAME service: configuration, wiring and supervised shutdown.\"|" \
        "$TARGET/crates/app/Cargo.toml" >"$TARGET/crates/app/Cargo.toml.kit-tmp"
    mv "$TARGET/crates/app/Cargo.toml.kit-tmp" "$TARGET/crates/app/Cargo.toml"
fi

# The label older projects carry is kept for the service; the other kinds name themselves.
case "$KIND" in
    service) LABEL="new project, $([ "$PG" -eq 1 ] && echo postgres || echo "no postgres")" ;;
    *) LABEL="new project, $KIND" ;;
esac
install_docs "$KIT" "$TARGET" "$LABEL"
record_rules "$KIT" "$TARGET"
install_bricks "$KIT" "$TARGET"
install_agent_hooks "$KIT" "$TARGET"

cd "$TARGET"
chmod +x gate.sh
# Drop lock entries for crates that were stripped out, keeping every other pin.
if command -v cargo >/dev/null 2>&1; then
    cargo metadata --format-version 1 --offline >/dev/null 2>&1 ||
        cargo metadata --format-version 1 >/dev/null 2>&1 || true
fi
if command -v git >/dev/null 2>&1 && ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    git init -q .
fi
install_git_backstop "$KIT" "$TARGET" # before the lock: a folder of someone else's repository gets no pre-push hook
./gate.sh relock >/dev/null

cat <<EOF
Scaffolded $TARGET  (kind: $KIND, binary: $NAME, postgres: $([ "$PG" -eq 1 ] && echo yes || echo no))

Next:
  1. Read AGENTS.md — the working rules — before writing code.
  2. ./gate.sh doctor     # which verification tools are installed
  3. ./gate.sh            # must print GATE PASS before any change is called done
  4. Replace the example slice (files marked kit:example) with the real domain.
EOF
