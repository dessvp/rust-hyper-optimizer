#!/usr/bin/env bash
# eject.sh — take the kit out of a project, leaving the code. The owner's command.
#
#   scripts/eject.sh <project-dir>            list what would be removed or changed (nothing is touched)
#   scripts/eject.sh <project-dir> --apply    do it
#   scripts/eject.sh <project-dir> --apply --all
#                                             also remove the build settings the kit added
#
# The kit is a development aid: a project keeps its full scaffold, gate and lock while it is
# developed, and is ejected before it is merged where the kit does not go. Ejecting removes
# the gate and its records, the agent rules and hooks the kit added, docs/rust-kit/, the
# pre-push hook, the kit's lines in .gitignore and the kit's marker comments and metadata in
# the code. It keeps the code, Cargo.lock, the vendored crates (crates/lifecycle) and
# anything of the project's own: a file the kit placed is removed only when it is a version
# the kit has shipped (now or in its git history), and a file the owner changed is kept and named.
#
# Kept unless --all, because the code was built and checked with them: rust-toolchain.toml and
# .cargo/config.toml. Always kept, and named: the lint and profile tables in Cargo.toml (plain
# Cargo settings; removing them is an edit to the manifest the owner makes by hand).
#
# Commit before --apply: git then shows exactly what went, and can bring it back.
set -eu

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/lib.sh
. "$KIT/scripts/lib.sh"
T="$KIT/template"
APPLY=0
ALL=0
P=""
for arg in "$@"; do
    case "$arg" in
        --apply) APPLY=1 ;;
        --all) ALL=1 ;;
        -h | --help) sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "unknown option: $arg" >&2; exit 2 ;;
        *) P="$arg" ;;
    esac
done
[ -n "$P" ] || { echo "usage: scripts/eject.sh <project-dir> [--apply [--all]]" >&2; exit 2; }
[ -d "$P" ] || { echo "no such directory: $P" >&2; exit 1; }
outside_kit "$KIT" "$P" || exit 1
P="$(cd -P "$P" && pwd)"
if ! grep -q 'single definition of done' "$P/gate.sh" 2>/dev/null && [ ! -d "$P/docs/rust-kit" ]; then
    echo "$P has neither the kit's gate.sh nor docs/rust-kit/: nothing of the kit to eject." >&2
    exit 1
fi

REMOVE=""  # paths relative to $P, one per line
EDIT=""    # "path<TAB>what", one per line
KEEP=""    # "path<TAB>why", one per line
remove() { [ -e "$P/$1" ] && REMOVE="$REMOVE$1
"; return 0; }
edit() { EDIT="$EDIT$1	$2
"; }
keep() { KEEP="$KEEP$1	$2
"; }
first_line() { sed -n '1p' "$1" 2>/dev/null; }
# The kit's own copy of a file: byte for byte a version the kit has shipped (the current one,
# or any in the kit's git history, as update-project.sh reads it), as written or rendered
# with or without Postgres, or as adoption writes it. deny.toml is compared without its ban
# lines, which adoption fits to the project.
unbanned() { grep -vE '^[[:space:]]*(\{ *crate *= *"|# [^ ]+: in the dependency graph before the kit came)' "$1"; }
kit_file() { # kit_file <path in project> <path in the kit>
    local f="$P/$1" src="$2" commit form tmp ver found=1
    [ -f "$f" ] || return 1
    tmp="$(mktemp "${TMPDIR:-/tmp}/kit-eject.XXXXXX")"
    for commit in working $(git -C "$KIT" log --format=%H -- "$src" 2>/dev/null); do
        if [ "$commit" = working ]; then
            [ -f "$KIT/$src" ] || continue
            cp "$KIT/$src" "$tmp.ver"
        else
            git -C "$KIT" show "$commit:$src" >"$tmp.ver" 2>/dev/null || continue
        fi
        for form in raw 1 0 adopted; do
            case "$form" in
                raw) cp "$tmp.ver" "$tmp" ;;
                adopted) awk '/^#[[:space:]]*kit:pg-begin/ { s = 1; next } /^#[[:space:]]*kit:pg-end/ { s = 0; next } !s' "$tmp.ver" >"$tmp" ;;
                *) cp "$tmp.ver" "$tmp" && strip_markers "$tmp" "$form" ;;
            esac
            if cmp -s "$tmp" "$f" || { [ "${1##*/}" = deny.toml ] && cmp -s <(unbanned "$tmp") <(unbanned "$f"); }; then
                found=0
                break 2
            fi
        done
    done
    rm -f "$tmp" "$tmp.ver"
    return "$found"
}
opens_like() { [ -f "$P/$1" ] && [ "$(first_line "$P/$1")" = "$(first_line "$2")" ]; }
# A file the kit placed and the owner then changed is kept: the kit removes only its own.

# ── the gate and its records ─────────────────────────────────────────────────
remove gate.sh
for f in .gate-lock .gate-baseline .gate-pass .gate-run; do remove "$f"; done

# ── policy the kit placed (a project's own file, kept by adoption, has a .kit beside it) ──
for f in clippy.toml deny.toml rustfmt.toml; do
    [ -e "$P/$f" ] || continue
    if kit_file "$f" "template/$f"; then
        remove "$f"
    else
        keep "$f" "not a version the kit shipped (the project's own, or edited)"
    fi
done
for f in rust-toolchain.toml .cargo/config.toml; do
    [ -e "$P/$f" ] || continue
    if kit_file "$f" "template/$f" || { [ "$f" = rust-toolchain.toml ] && opens_like "$f" "$T/$f"; }; then
        if [ "$ALL" -eq 1 ]; then remove "$f"; else keep "$f" "a build setting the code was checked with (--all removes it)"; fi
    else
        keep "$f" "not the kit's (the project's own, or edited)"
    fi
done
while IFS= read -r f; do
    [ -n "$f" ] && remove "${f#./}"
done <<EOF
$(cd "$P" && find . -path ./target -prune -o -path ./.git -prune -o -type f \( -name '*.kit' -o -name 'Cargo.lints.kit.toml' -o -name 'Cargo.profiles.kit.toml' \) -print 2>/dev/null)
EOF

# ── the agent rules and hooks ────────────────────────────────────────────────
RULES_KIT=0
if [ -f "$P/AGENTS.md" ]; then
    if grep -q '^rules ' "$P/docs/rust-kit/VERSION" 2>/dev/null || kit_file AGENTS.md template/AGENTS.md || opens_like AGENTS.md "$T/AGENTS.md"; then
        remove AGENTS.md
        RULES_KIT=1
    else
        keep AGENTS.md "the project's own rules (adoption kept them; the kit's were AGENTS.md.kit)"
    fi
fi
if [ -f "$P/CLAUDE.md" ]; then
    if kit_file CLAUDE.md template/CLAUDE.md; then
        remove CLAUDE.md
    elif [ "$RULES_KIT" -eq 1 ] && grep -qx '@AGENTS.md' "$P/CLAUDE.md"; then
        edit CLAUDE.md "the line @AGENTS.md (it pointed at the kit's rules)"
    fi
fi
remove .claude/hooks/rust-guard.sh
if [ -f "$P/.claude/settings.json" ] && command -v jq >/dev/null 2>&1; then
    if [ "$(jq '[.hooks // {} | .[] | .[] | .hooks[]? | select((.command // "") | contains("rust-guard.sh") | not)] | length' "$P/.claude/settings.json" 2>/dev/null)" = 0 ] &&
        [ "$(jq 'del(.hooks) | length' "$P/.claude/settings.json" 2>/dev/null)" = 0 ]; then
        remove .claude/settings.json
    elif grep -q 'rust-guard.sh' "$P/.claude/settings.json"; then
        edit .claude/settings.json "the hooks that run rust-guard.sh"
    fi
fi

# ── the backstop ─────────────────────────────────────────────────────────────
HOOKS_PATH=0
if [ -f "$P/.githooks/pre-push" ]; then
    if kit_file .githooks/pre-push template/.githooks/pre-push; then
        remove .githooks/pre-push
        if [ -d "$P/.git" ] && [ "$(git -C "$P" config --get core.hooksPath 2>/dev/null || true)" = .githooks ] &&
            [ -z "$(find "$P/.githooks" -type f ! -name pre-push 2>/dev/null)" ]; then
            HOOKS_PATH=1
            edit .git/config "core.hooksPath .githooks (git's own hooks folder is used again)"
        fi
    else
        keep .githooks/pre-push "not the kit's (edited)"
    fi
fi

# ── docs and ignore lines ────────────────────────────────────────────────────
remove docs/rust-kit
if [ -f "$P/.gitignore" ] && grep -qxE '/\.gate-(pass|run)' "$P/.gitignore"; then
    edit .gitignore "the lines /.gate-pass and /.gate-run"
fi

# ── marker comments and kit metadata in the code ─────────────────────────────
MARKED="$(cd "$P" && grep -rlE 'kit:(example|borrow)|^\[package\.metadata\.kit\]' \
    --include='*.rs' --include='*.toml' . 2>/dev/null | grep -vE '^\./(target|docs/rust-kit|\.git)/' | sed 's|^\./||' | sort || true)"
while IFS= read -r f; do
    [ -n "$f" ] && edit "$f" "kit markers: kit:example notes, kit:borrow tags, [package.metadata.kit]"
done <<EOF
$MARKED
EOF
if [ -f "$P/Cargo.toml" ] && grep -qE '^\[(workspace\.)?lints' "$P/Cargo.toml"; then
    keep "Cargo.toml" "its lint and profile tables (plain Cargo settings the code was written against; remove them by hand if wanted)"
fi
[ -d "$P/crates/lifecycle" ] && keep crates/lifecycle "the vendored lifecycle crate: code the project builds on"

# ── report, or do it ─────────────────────────────────────────────────────────
say() { # say <heading> <lines>
    [ -n "$2" ] || return 0
    echo "$1"
    printf '%s' "$2" | awk -F'\t' 'NF { if (NF > 1) printf "  %-32s %s\n", $1, $2; else printf "  %s\n", $1 }'
}
if [ "$APPLY" -eq 0 ]; then
    echo "Dry run in $P: nothing is changed. Run with --apply to do it."
    say "Would remove:" "$REMOVE"
    say "Would change:" "$EDIT"
    say "Would keep:" "$KEEP"
    exit 0
fi

strip_code_markers() { # the kit's marker comments and metadata, out of one file
    awk '
        function flush() { if (held != "") { print held; held = "" } }
        # A //! kit:example note runs to the end of its paragraph; the blank //! before it goes too.
        /^[[:space:]]*\/\/![[:space:]]*kit:example/ { held = ""; in_note = 1; next }
        in_note && /^[[:space:]]*\/\/![[:space:]]*[^[:space:]]/ { next }
        { in_note = 0 }
        /^[[:space:]]*#[[:space:]]*kit:example[[:space:]]*$/ { next }
        /^\[package\.metadata\.kit\][[:space:]]*$/ { flush(); in_meta = 1; next }
        in_meta && /^[[:space:]]*$/ { in_meta = 0; next }
        in_meta && /^\[/ { in_meta = 0 }
        in_meta { next }
        { sub(/kit:borrow[[:space:]]+/, "") }
        /^[[:space:]]*\/\/![[:space:]]*$/ { flush(); held = $0; next }
        { flush(); print }
        END { flush() }
    ' "$1" >"$1.eject-tmp"
    cat "$1.eject-tmp" >"$1"
    rm -f "$1.eject-tmp"
}

while IFS= read -r f; do
    [ -n "$f" ] && rm -rf "${P:?}/$f"
done <<EOF
$REMOVE
EOF
while IFS="$(printf '\t')" read -r f _what; do
    [ -n "$f" ] || continue
    case "$f" in
        CLAUDE.md)
            grep -vx '@AGENTS.md' "$P/CLAUDE.md" >"$P/CLAUDE.md.eject-tmp" || true
            if grep -q '[^[:space:]]' "$P/CLAUDE.md.eject-tmp"; then cat "$P/CLAUDE.md.eject-tmp" >"$P/CLAUDE.md"; else rm -f "$P/CLAUDE.md"; fi
            rm -f "$P/CLAUDE.md.eject-tmp"
            ;;
        .claude/settings.json)
            jq '(.hooks // {}) |= (with_entries(.value |= (map(.hooks = ((.hooks // []) | map(select(((.command // "") | contains("rust-guard.sh")) | not)))) | map(select((.hooks | length) > 0)))) | with_entries(select((.value | length) > 0)))
                | if (.hooks | length) == 0 then del(.hooks) else . end' "$P/.claude/settings.json" >"$P/.claude/settings.json.eject-tmp"
            cat "$P/.claude/settings.json.eject-tmp" >"$P/.claude/settings.json"
            rm -f "$P/.claude/settings.json.eject-tmp"
            ;;
        .git/config) [ "$HOOKS_PATH" -eq 1 ] && git -C "$P" config --unset core.hooksPath ;;
        .gitignore)
            grep -vxE '/\.gate-(pass|run)' "$P/.gitignore" >"$P/.gitignore.eject-tmp" || true
            cat "$P/.gitignore.eject-tmp" >"$P/.gitignore"
            rm -f "$P/.gitignore.eject-tmp"
            ;;
        *) strip_code_markers "$P/$f" ;;
    esac
done <<EOF
$EDIT
EOF
# Folders the kit made and that are now empty.
for d in .claude/hooks .claude .githooks docs .cargo; do
    rmdir "$P/$d" 2>/dev/null || true
done
echo "Ejected the kit from $P."
say "Removed:" "$REMOVE"
say "Changed:" "$EDIT"
say "Kept:" "$KEEP"
cat <<'EOF'

Next: build and test the project the way its new home does, review the diff, and commit it.
If this folder is enabled for the kit's hooks, disable it: scripts/kit.sh disable <path>
EOF
