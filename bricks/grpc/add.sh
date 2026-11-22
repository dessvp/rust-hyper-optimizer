#!/usr/bin/env bash
# bricks/grpc/add.sh <kit> <repo> — called by scripts/add-brick.sh grpc <repo>.
#
# Adds the generated `proto` crate (and the .proto it came from), the gRPC service and
# server module to the adapters crate, and their dependencies at the pins of
# docs/rust-kit/stack.md. Running it twice changes nothing the second time.
set -eu

KIT="$1"
REPO="$2"
BRICK="$KIT/bricks/grpc"
ADAPTERS="$REPO/crates/adapters"

[ -f "$ADAPTERS/src/http.rs" ] || { echo "grpc needs a service's adapters crate (crates/adapters)" >&2; exit 1; }
[ -d "$REPO/crates/lifecycle" ] || { echo "grpc needs the lifecycle brick in crates/lifecycle (every scaffold has it)" >&2; exit 1; }

copy_file() { # copy_file <from> <to>: never over a file that differs (the brick's goes to .kit)
    local from="$1" to="$2"
    if [ -e "$to" ]; then
        cmp -s "$from" "$to" && return 0
        cp "$from" "$to.kit"
        echo "kept     $to (it differs from the brick's; the brick's is at $to.kit)"
        return 0
    fi
    mkdir -p "$(dirname "$to")"
    cp "$from" "$to"
    echo "copied   $to"
}

# add_after <file> <anchor> <line>: once, right after the first exact anchor line.
add_after() {
    local file="$1" anchor="$2" line="$3"
    grep -qxF -- "$line" "$file" && return 0
    grep -qxF -- "$anchor" "$file" || { echo "cannot place \"$line\" in $file: no line \"$anchor\"" >&2; return 1; }
    awk -v anchor="$anchor" -v line="$line" '{ print } !done && $0 == anchor { print line; done = 1 }' \
        "$file" >"$file.brick-tmp"
    mv "$file.brick-tmp" "$file"
    echo "wired    $file: $line"
}

# The pin of a crate, as docs/rust-kit/stack.md (the kit's references/stack.md) lists it.
pin() { grep -E "^$1 = " "$KIT/references/stack.md" | head -1; }

copy_file "$BRICK/proto/lifecycle/v1/lifecycle.proto" "$REPO/proto/lifecycle/v1/lifecycle.proto"
copy_file "$BRICK/crates/proto/Cargo.toml" "$REPO/crates/proto/Cargo.toml"
copy_file "$BRICK/crates/proto/src/lib.rs" "$REPO/crates/proto/src/lib.rs"
copy_file "$BRICK/crates/proto/src/lifecycle.v1.rs" "$REPO/crates/proto/src/lifecycle.v1.rs"
copy_file "$BRICK/grpc.rs" "$ADAPTERS/src/grpc.rs"
add_after "$ADAPTERS/src/lib.rs" "pub mod http;" "pub mod grpc;"

ROOT="$REPO/Cargo.toml"
for crate in prost tonic-prost tonic; do
    line="$(pin "$crate")"
    [ -n "$line" ] || { echo "no pin for $crate in references/stack.md" >&2; exit 1; }
    grep -qE "^$crate = " "$ROOT" || add_after "$ROOT" "[workspace.dependencies]" "$line"
done
grep -qE '^proto = ' "$ROOT" || add_after "$ROOT" "[workspace.dependencies]" 'proto = { path = "crates/proto" }'
for dep in "proto.workspace = true" "tonic.workspace = true" 'lifecycle = { path = "../lifecycle" }'; do
    grep -qE "^${dep%% *}( |\.|=)" "$ADAPTERS/Cargo.toml" || add_after "$ADAPTERS/Cargo.toml" "[dependencies]" "$dep"
done

if grep -qE '^LINT_EXEMPT="([^"]* )?proto( [^"]*)?"' "$REPO/gate.sh"; then
    owner=""
else
    owner='
  0. OWNER ONLY: the generated crate carries an empty [lints] table, which the gate refuses
     until the crate is exempt. In gate.sh set LINT_EXEMPT="proto" (space separated, with
     any already listed), then run ./gate.sh relock. Until then the gate fails its arch step
     with "proto must inherit the workspace lints"; an agent stops there and asks.'
fi

cat <<EOF

grpc added. Next:$owner
  1. Implement lifecycle::Lifecycle and lifecycle::Transitions for the entity's store (the
     same store the HTTP lifecycle routes use), and serve adapters::grpc::serve on its own
     listener from app, with GrpcLimits (the module's docs show it).
  2. ./gate.sh — the brick's tests drive the service over a real socket for every state and
     event; the generated proto crate gets only the compiler's and clippy's defaults.
  To change the .proto, regenerate crates/proto/src/lifecycle.v1.rs (crates/proto/src/lib.rs
  says how; it needs protoc) and commit it.
EOF
