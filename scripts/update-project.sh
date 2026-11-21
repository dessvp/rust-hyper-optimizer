#!/usr/bin/env bash
# update-project.sh — bring a project's copy of the kit's rules up to this kit.
#
#   scripts/update-project.sh <project-dir>            update what is out of date
#   scripts/update-project.sh <project-dir> --check    report only; exit 1 if out of date
#
# A project holds a copy of the working rules (AGENTS.md) and of the reference pages
# (docs/rust-kit/), taken when it was scaffolded or adopted. This replaces both with the
# kit's current ones. It never touches code, and never the gate's policy (gate.sh, lints,
# toolchain pin, deny.toml, hooks): moving policy is a deliberate change the owner makes.
#
#   AGENTS.md        replaced while it is still a version the kit shipped. One you have
#                    edited is kept, and the kit's is written next to it as AGENTS.md.kit
#                    for you to merge.
#   docs/rust-kit/   the kit's pages are replaced; files of your own there are left alone.
#
# Both are replaced only in a project that runs the kit's current gate.sh and toolchain
# pin: the rules describe that gate, and the pages are verified against that pin.
set -eu

KIT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/lib.sh
. "$KIT/scripts/lib.sh"
CHECK=0
ARG=""
for arg in "$@"; do
    case "$arg" in
        --check) CHECK=1 ;;
        -h | --help) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "unknown option: $arg" >&2; exit 2 ;;
        *) if [ -n "$ARG" ]; then echo "unexpected argument: $arg" >&2; exit 2; fi; ARG="$arg" ;;
    esac
done
[ -n "$ARG" ] || { echo "usage: scripts/update-project.sh <project-dir> [--check]" >&2; exit 2; }
[ -d "$ARG" ] || { echo "no such directory: $ARG" >&2; exit 1; }
outside_kit "$KIT" "$ARG" || exit 1
P="$(cd "$ARG" && pwd)"
if [ ! -f "$P/gate.sh" ]; then
    echo "$P is not under the gate (it has no gate.sh)." >&2
    echo "Use scripts/adopt.sh for an existing repository, scripts/new-project.sh for a new one." >&2
    exit 1
fi

T="$KIT/template"
REC="$P/docs/rust-kit/VERSION"
NOW="$(cat "$KIT/VERSION" 2>/dev/null || echo unknown)"
WAS="$(sed -n '1s/^kit \([^ ]*\) .*/\1/p' "$REC" 2>/dev/null || true)"
[ -n "$WAS" ] || WAS="unknown"
LABEL="$(sed -n '1s/^kit [^ ]* · \(.*\) · [0-9][0-9-]*$/\1/p' "$REC" 2>/dev/null || true)"
[ -n "$LABEL" ] || LABEL="updated"

sum() { cksum <"$1" | awk '{ print $1 "-" $2 }'; }
KITSUM="$(sum "$T/AGENTS.md")"
TAIL_HAVE="$(sed '1d' "$REC" 2>/dev/null || true)"

# The rules describe the gate they ship with, and the pages are verified against the
# toolchain pin, so both belong to a project that runs this kit's gate and pin.
OTHER=""
for f in gate.sh rust-toolchain.toml; do
    cmp -s "$T/$f" "$P/$f" || OTHER="$OTHER $f"
done
OTHER="${OTHER# }"

# The project's AGENTS.md is a version the kit shipped and nobody edited: the one noted
# when it was installed, or one found in the kit's own git history.
shipped() {
    local blob commit
    if [ "$TAIL_HAVE" = "rules $(sum "$P/AGENTS.md")" ]; then return 0; fi
    blob="$(git hash-object "$P/AGENTS.md" 2>/dev/null)" || return 1
    for commit in $(git -C "$KIT" log --format=%H -- template/AGENTS.md 2>/dev/null); do
        if [ "$(git -C "$KIT" rev-parse --verify -q "$commit:template/AGENTS.md" 2>/dev/null)" = "$blob" ]; then
            return 0
        fi
    done
    return 1
}

if [ ! -f "$P/AGENTS.md" ]; then
    RULES=missing
elif cmp -s "$T/AGENTS.md" "$P/AGENTS.md"; then
    RULES=current
elif [ -z "$OTHER" ] && shipped; then
    RULES=replace
else
    RULES=keep
fi

# The kit's pages as this project would get them today, to compare with what it has.
NEW="$(mktemp -d "${TMPDIR:-/tmp}/kit-update.XXXXXX")"
trap 'rm -rf "${NEW:?}"' EXIT
install_docs "$KIT" "$NEW" "$LABEL"

# Every file the kit ships is present and identical. Files only the project has are its own.
pages_current() {
    [ -d "$P/docs/rust-kit" ] || return 1
    if diff -rq -x VERSION "$NEW/docs/rust-kit" "$P/docs/rust-kit" 2>/dev/null |
        grep -vF "Only in $P/docs/rust-kit" | grep -q .; then
        return 1
    fi
    return 0
}

if pages_current && [ "$WAS" = "$NOW" ]; then
    PAGES=current
elif [ -z "$OTHER" ]; then
    PAGES=replace
else
    PAGES=keep
fi

# An edited AGENTS.md gets the kit's version alongside, once per version of the kit's rules.
SIDE=0
if [ "$RULES" = keep ]; then
    TAIL_WANT="offered $KITSUM"
    if ! cmp -s "$T/AGENTS.md" "$P/AGENTS.md.kit" && [ "$TAIL_HAVE" != "$TAIL_WANT" ]; then SIDE=1; fi
else
    TAIL_WANT="rules $KITSUM"
fi
NOTE=0
if [ "$PAGES" != replace ] && [ -f "$REC" ] && [ "$TAIL_HAVE" != "$TAIL_WANT" ]; then NOTE=1; fi

TODO=0
case "$RULES" in replace | missing) TODO=1 ;; esac
if [ "$PAGES" = replace ] || [ "$SIDE" -eq 1 ] || [ "$NOTE" -eq 1 ]; then TODO=1; fi

say() { printf '  %-15s %s\n' "$1" "$2"; }
would() { if [ "$CHECK" -eq 1 ]; then echo "out of date: would be $1"; else echo "$1"; fi; }

report() {
    case "$RULES" in
        current) say "AGENTS.md" "current" ;;
        replace) say "AGENTS.md" "$(would "replaced with the kit's")" ;;
        missing) say "AGENTS.md" "$(would "added")" ;;
        keep)
            if [ -n "$OTHER" ]; then
                why="this project's $OTHER is not the kit's, and the rules describe the kit's gate"
            else
                why="it is yours (edited here, or never the kit's)"
            fi
            if [ "$SIDE" -eq 1 ] && [ "$CHECK" -eq 1 ]; then
                say "AGENTS.md" "kept: $why. A run would write the kit's version to AGENTS.md.kit"
            elif [ -f "$P/AGENTS.md.kit" ]; then
                say "AGENTS.md" "kept: $why. The kit's version is in AGENTS.md.kit: merge what you want, then delete that file"
            else
                say "AGENTS.md" "kept: $why. The kit's current version was offered before"
            fi
            ;;
    esac
    case "$PAGES" in
        current) say "docs/rust-kit/" "current" ;;
        replace) say "docs/rust-kit/" "$(would "replaced with the kit's")" ;;
        keep) say "docs/rust-kit/" "kept: this project's $OTHER is not the kit's, and the pages are verified against the kit's gate and toolchain pin" ;;
    esac
    if [ -n "$OTHER" ]; then
        say "gate policy" "differs from the kit's ($OTHER); this script never changes it"
    else
        say "gate policy" "same gate and toolchain pin as the kit; not touched"
    fi
}

if [ "$TODO" -eq 0 ]; then
    if [ "$RULES" = current ] && [ "$PAGES" = current ]; then
        echo "$P is current with kit $NOW: nothing changed."
    else
        echo "$P: nothing to update from kit $NOW."
        report
    fi
    exit 0
fi

if [ "$CHECK" -eq 1 ]; then
    echo "$P  (has kit $WAS, this kit is $NOW)"
    report
    if [ "$NOTE" -eq 1 ]; then say "bookkeeping" "would note the AGENTS.md version in docs/rust-kit/VERSION"; fi
    echo "Run without --check to update."
    exit 1
fi

case "$RULES" in replace | missing) cp "$T/AGENTS.md" "$P/AGENTS.md" ;; esac
if [ "$SIDE" -eq 1 ]; then cp "$T/AGENTS.md" "$P/AGENTS.md.kit"; fi
if [ "$PAGES" = replace ]; then install_docs "$KIT" "$P" "$LABEL"; fi
if [ -f "$REC" ]; then
    { sed -n '1p' "$REC"; printf '%s\n' "$TAIL_WANT"; } >"$REC.kit-tmp"
    cat "$REC.kit-tmp" >"$REC"
    rm -f "$REC.kit-tmp"
fi

if [ "$PAGES" = replace ] || [ "$SIDE" -eq 1 ] || [ "$RULES" = replace ] || [ "$RULES" = missing ]; then
    echo "Updated $P  (kit $WAS → $NOW)"
else
    echo "$P: nothing to update from kit $NOW; noted in docs/rust-kit/VERSION which rules it holds."
fi
report
