#!/usr/bin/env bash
# add-brick.sh — add one of the kit's optional bricks to a project under the gate.
#
#   scripts/add-brick.sh <brick> <repo-dir>
#   scripts/add-brick.sh --list
#
# A brick is code written and proven once in the kit (its tests come with it) that a project
# takes only when it needs it; nothing optional is scaffolded. Adding one copies its code to
# where it belongs, wires its module and its dependencies, and says what is left to do.
# Running it twice changes nothing the second time. Afterwards run ./gate.sh in the project.
#
#   http-lifecycle   HTTP routes for any `lifecycle!` entity: fire an event by name, what an
#                    entity accepts now, the machine itself (a service's adapters crate)
#   grpc             a gRPC face beside the HTTP one: a `proto` crate with generated code
#                    and a tonic server over the domain (a service)
set -eu

KIT="$(cd "$(dirname "$0")/.." && pwd)"

list() {
    sed -n '/^#   http-lifecycle/,/^set -eu/p' "$0" | sed '$d' | sed 's/^#//'
}

case "${1:-}" in
    --list | -l) list; exit 0 ;;
    '' | -*) echo "usage: scripts/add-brick.sh <brick> <repo-dir>   (--list for the bricks)" >&2; exit 2 ;;
esac
BRICK="$1"
REPO="${2:-}"
[ -n "$REPO" ] || { echo "usage: scripts/add-brick.sh <brick> <repo-dir>" >&2; exit 2; }
[ -d "$REPO" ] || { echo "no directory: $REPO" >&2; exit 1; }
REPO="$(cd "$REPO" && pwd)"
[ -x "$REPO/gate.sh" ] || {
    echo "$REPO is not under the gate: scaffold it (scripts/new-project.sh) or adopt it (scripts/adopt.sh) first" >&2
    exit 1
}

# add_line_after <file> <anchor line> <new line>: once, right after the first exact anchor.
add_line_after() {
    local file="$1" anchor="$2" line="$3"
    grep -qxF -- "$line" "$file" && return 0
    grep -qxF -- "$anchor" "$file" || {
        echo "cannot place \"$line\" in $file: its anchor \"$anchor\" is gone; add it by hand" >&2
        return 1
    }
    awk -v anchor="$anchor" -v line="$line" '
        { print }
        !done && $0 == anchor { print line; done = 1 }
    ' "$file" >"$file.brick-tmp"
    mv "$file.brick-tmp" "$file"
    echo "wired    $file: $line"
}

# add_dependency <Cargo.toml> <line>: under [dependencies], once.
add_dependency() {
    local manifest="$1" line="$2" name="${2%% *}"
    if grep -qE "^${name}( |\.|=)" "$manifest"; then return 0; fi
    awk -v line="$line" '
        { print }
        !done && $0 == "[dependencies]" { print line; done = 1 }
    ' "$manifest" >"$manifest.brick-tmp"
    mv "$manifest.brick-tmp" "$manifest"
    echo "added    $manifest: $line"
}

copy_file() { # copy_file <from> <to>: refuses to overwrite a file that was changed since
    local from="$1" to="$2"
    if [ -e "$to" ]; then
        if cmp -s "$from" "$to"; then return 0; fi
        echo "kept     $to (it differs from the brick's; the brick's is at $to.kit)"
        cp "$from" "$to.kit"
        return 0
    fi
    mkdir -p "$(dirname "$to")"
    cp "$from" "$to"
    echo "copied   $to"
}

case "$BRICK" in
    http-lifecycle)
        HTTP="$REPO/crates/adapters/src/http.rs"
        [ -f "$HTTP" ] || { echo "http-lifecycle needs a service's adapters crate (crates/adapters/src/http.rs)" >&2; exit 1; }
        [ -d "$REPO/crates/lifecycle" ] || { echo "http-lifecycle needs the lifecycle brick in crates/lifecycle (every scaffold has it)" >&2; exit 1; }
        copy_file "$KIT/bricks/http-lifecycle/lifecycle.rs" "$REPO/crates/adapters/src/http/lifecycle.rs"
        add_line_after "$HTTP" "mod extract;" "mod lifecycle;"
        add_line_after "$HTTP" "pub use self::auth::{ApiKey, WeakApiKey};" \
            "pub use self::lifecycle::{lifecycle_routes, transition_routes};"
        add_dependency "$REPO/crates/adapters/Cargo.toml" 'lifecycle = { path = "../lifecycle" }'
        cat <<EOF

http-lifecycle added. Next:
  1. Implement lifecycle::Lifecycle (and lifecycle::Transitions, when the entity's events
     carry no data) for the entity's store, and merge lifecycle_routes or transition_routes into the API router
     before its authentication layer (the module's docs show both).
  2. ./gate.sh — the brick's tests hold its routes to the table for every state and event.
EOF
        ;;
    grpc)
        "$KIT/bricks/grpc/add.sh" "$KIT" "$REPO"
        ;;
    *)
        echo "unknown brick: $BRICK" >&2
        list >&2
        exit 2
        ;;
esac
