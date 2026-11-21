#!/usr/bin/env bash
# Shared by new-project.sh and adopt.sh. Sourced, not run.

# Template files carry two kinds of markers (in //, # or -- comments):
#   kit:pg-begin … kit:pg-end   lines that exist only with Postgres
#   kit:nopg <code>             a commented-out line that replaces them without Postgres
strip_markers() { # strip_markers <file> <pg: 1|0>
    awk -v pg="$2" '
        /^[[:space:]]*(\/\/|#|--)[[:space:]]*kit:pg-begin[[:space:]]*$/ { if (!pg) skip = 1; next }
        /^[[:space:]]*(\/\/|#|--)[[:space:]]*kit:pg-end[[:space:]]*$/   { skip = 0; next }
        skip { next }
        /(\/\/|#|--) kit:nopg / { if (!pg) { sub(/(\/\/|#|--) kit:nopg /, ""); print } next }
        { print }
    ' "$1" >"$1.kit-tmp"
    cat "$1.kit-tmp" >"$1" # keeps the file mode
    rm -f "$1.kit-tmp"
}

strip_tree() { # strip_tree <dir> <pg: 1|0>
    find "$1" -type f \( -name '*.rs' -o -name '*.toml' -o -name '*.yml' -o -name '*.sql' \) \
        -not -path '*/.sqlx/*' | while IFS= read -r file; do
        if grep -q 'kit:\(pg-begin\|pg-end\|nopg \)' "$file"; then strip_markers "$file" "$2"; fi
    done
}

# The kit is the source of every project, not a place for one: a project inside it could
# not run its gate, and would travel with the kit wherever it is copied.
outside_kit() { # outside_kit <kit> <path, which need not exist yet>
    local kit dir="$2"
    kit="$(cd -P "$1" && pwd)"
    case "$dir" in /*) ;; *) dir="$PWD/$dir" ;; esac
    while [ ! -d "$dir" ]; do dir="$(dirname "$dir")"; done
    dir="$(cd -P "$dir" && pwd)"
    case "$dir/" in
        "$kit"/*)
            echo "refusing to work inside the kit folder ($kit): choose a directory outside it, for example ~/code/$(basename "$2")" >&2
            return 1
            ;;
    esac
}

# The reference pages, the kit version, and an untouched copy of the template's worked
# slice. The copy is documentation: it is not compiled, and it stays valid after the live
# slice in crates/ has been replaced by the real domain.
install_docs() { # install_docs <kit> <project> <variant label>
    local kit="${1:?}" project="${2:?}" docs="${2:?}/docs/rust-kit"
    mkdir -p "$docs"
    cp -R "$kit/references/." "$docs/"
    rm -rf "${docs:?}/example"
    mkdir -p "$docs/example"
    cp -R "$kit/template/crates" "$kit/template/migrations" "$docs/example/"
    mkdir -p "$docs/example/fuzz"
    cp -R "$kit/template/fuzz/fuzz_targets" "$docs/example/fuzz/"
    find "$docs/example" -name 'Cargo.toml' -delete # documentation, not a crate
    strip_tree "$docs/example" 1
    cat >"$docs/example/README.md" <<'NOTE'
# The worked slice, as shipped

Reference only: nothing here is compiled, linted or tested. It is the template's `orders`
slice (domain state machine, ports, HTTP handlers, Postgres repository, migration, tests,
fuzz target, benchmark) exactly as the kit ships it, kept so the patterns the pages cite
stay readable after the live code in `crates/` has become your own domain.
NOTE
    printf 'kit %s · %s · %s\n' "$(cat "$kit/VERSION" 2>/dev/null || echo unknown)" "$3" "$(date -u +%Y-%m-%d)" >"$docs/VERSION"
}

# Notes in the second line of docs/rust-kit/VERSION which of the kit's rules the project
# has seen: "rules <sum>" when its AGENTS.md is the kit's own, "offered <sum>" when it
# keeps its own and the kit's lies next to it as AGENTS.md.kit. update-project.sh reads
# this to tell a copy nobody edited (safe to replace) from one the owner changed (kept).
record_rules() { # record_rules <kit> <project>
    local rec="${2:?}/docs/rust-kit/VERSION" sum
    [ -f "$rec" ] || return 0
    sum="$(cksum <"$1/template/AGENTS.md" | awk '{ print $1 "-" $2 }')"
    sed -n '1p' "$rec" >"$rec.kit-tmp"
    if cmp -s "$1/template/AGENTS.md" "$2/AGENTS.md"; then
        printf 'rules %s\n' "$sum" >>"$rec.kit-tmp"
    elif cmp -s "$1/template/AGENTS.md" "$2/AGENTS.md.kit"; then
        printf 'offered %s\n' "$sum" >>"$rec.kit-tmp"
    fi
    cat "$rec.kit-tmp" >"$rec"
    rm -f "$rec.kit-tmp"
}

# The kit's bricks, vendored into a new project as ordinary workspace crates, so the project
# builds on its own and nothing points back at the kit. A brick is code the model uses and
# does not write: it was written and proven once.
install_bricks() { # install_bricks <kit> <project>
    local dst="${2:?}/crates/lifecycle"
    mkdir -p "$dst/src" "$dst/tests"
    cp "$1/bricks/lifecycle/src/lib.rs" "$dst/src/lib.rs"
    cp "$1/bricks/lifecycle/tests/intent.rs" "$dst/tests/intent.rs"
    cat >"$dst/Cargo.toml" <<'TOML'
[package]
name = "lifecycle"
description = "A lifecycle table in, a total state machine out: the kit's brick for payload-free state machines."
version.workspace = true
edition.workspace = true
rust-version.workspace = true
publish.workspace = true

[lints]
workspace = true
TOML
}

# The repository's own copy of the agent hooks, so enforcement travels with the code
# (cloud sessions, other machines, teammates), not only with one user's settings.
install_agent_hooks() { # install_agent_hooks <kit> <project>
    mkdir -p "$2/.claude/hooks"
    cp "$1/hooks/rust-guard.sh" "$2/.claude/hooks/rust-guard.sh"
    chmod +x "$2/.claude/hooks/rust-guard.sh"
}
