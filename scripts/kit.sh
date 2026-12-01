#!/usr/bin/env bash
# kit.sh — decide where the kit applies. The kit is opt-in: its hooks do something only
# under the paths listed here, and are silent everywhere else.
#
#   scripts/kit.sh enable <path>    apply the kit under <path>: a directory and everything
#                                   below it (a repository, or one folder of a monorepo),
#                                   or a single file. The path need not exist yet.
#                                   In a git repository it also covers the same path in
#                                   every git worktree of that repository.
#   scripts/kit.sh disable <path>   stop applying it there
#   scripts/kit.sh list             show the enabled paths and whether the kit is on
#   scripts/kit.sh off              switch the kit off everywhere, keeping the list
#   scripts/kit.sh on               switch it back on
#
# The list is one absolute path per line in ~/.claude/rust-guard/enabled (or under
# $CLAUDE_CONFIG_DIR). A missing or empty list means the kit applies nowhere. These are the
# owner's commands: the guard refuses them, and writes to the list, when Claude tries.
# A change takes effect at the next hook call; a session already open gets the rules at
# its next start.
set -eu

CLAUDE_DIR="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
DIR="$CLAUDE_DIR/rust-guard"
LIST="$DIR/enabled"
OFF="$DIR/off"

resolve() { # prints <path> absolute, with symbolic links resolved as far as it exists
    local path="$1" dir rest=""
    case "$path" in /*) ;; *) path="$PWD/$path" ;; esac
    path="${path%/}"
    dir="$path"
    while [ -n "$dir" ] && [ ! -d "$dir" ]; do
        rest="/${dir##*/}$rest"
        dir="${dir%/*}"
    done
    dir="$(cd -P "${dir:-/}" && pwd)"
    printf '%s%s\n' "${dir%/}" "$rest"
}
# The list names paths in a repository's main checkout; the guard applies each one to the
# same path in every linked git worktree of that repository. A path given inside a worktree
# is therefore stored as its path in the main checkout. NOTE says what was done.
NOTE=""
MAIN=""
main_checkout() { # MAIN = <resolved path> as it is in the main checkout
    local path="$1" dir="$1" top common
    while [ -n "$dir" ] && [ ! -d "$dir" ]; do dir="${dir%/*}"; done
    top="$(git -C "${dir:-/}" rev-parse --show-toplevel 2>/dev/null)" || top=""
    if [ -n "$top" ]; then
        top="$(cd -P "$top" && pwd)"
        common="$(cd "${dir:-/}" && cd -P "$(git rev-parse --git-common-dir)" && pwd)"
        case "$common" in
            */.git)
                if [ "${common%/.git}" != "$top" ]; then
                    path="${common%/.git}${path#"$top"}"
                    NOTE="  ($1 is in a git worktree of ${common%/.git}: the list names the path in the main checkout)"
                fi
                NOTE="$NOTE
  It applies to the same path in every git worktree of ${common%/.git}."
                ;;
        esac
    fi
    MAIN="$path"
}
entries() { [ -f "$LIST" ] && grep -E '^/.' "$LIST" || true; }
usage() { sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'; }

case "${1:-}" in
    enable)
        [ -n "${2:-}" ] || { usage >&2; exit 2; }
        path="$(resolve "$2")"
        [ -n "$path" ] || { echo "refusing to enable the whole machine (/): name a repository, a folder or a file" >&2; exit 2; }
        main_checkout "$path"
        path="$MAIN"
        mkdir -p "$DIR"
        if entries | grep -qxF "$path"; then
            echo "already enabled: $path"
        else
            printf '%s\n' "$path" >>"$LIST"
            echo "enabled: $path"
            [ -e "$path" ] || echo "  (it does not exist yet; the kit applies there once it does)"
        fi
        [ -z "$NOTE" ] || printf '%s\n' "$NOTE" | sed '/^$/d' 
        [ ! -e "$OFF" ] || echo "note: the kit is switched off everywhere; scripts/kit.sh on"
        grep -q 'rust-guard.sh' "$CLAUDE_DIR/settings.json" 2>/dev/null ||
            echo "note: the hooks are not registered yet; scripts/install-claude.sh"
        ;;
    disable)
        [ -n "${2:-}" ] || { usage >&2; exit 2; }
        main_checkout "$(resolve "$2")"
        path="$MAIN"
        if entries | grep -qxF "$path"; then
            entries | grep -vxF "$path" >"$LIST.tmp" || true
            mv "$LIST.tmp" "$LIST"
            echo "disabled: $path"
        else
            echo "not in the list: $path" >&2
            entries | sed 's/^/  enabled: /' >&2
            exit 1
        fi
        ;;
    list)
        if [ -e "$OFF" ]; then echo "The kit is OFF everywhere (scripts/kit.sh on). The list is kept:"; fi
        if [ -z "$(entries)" ]; then
            echo "No path is enabled: the kit applies nowhere."
        else
            entries | while IFS= read -r path; do
                if [ -e "$path" ]; then echo "enabled  $path"; else echo "enabled  $path  (does not exist yet)"; fi
            done
        fi
        ;;
    off)
        mkdir -p "$DIR"
        : >"$OFF"
        echo "The kit is off everywhere. The list of enabled paths is kept; scripts/kit.sh on brings it back."
        ;;
    on)
        rm -f "$OFF"
        echo "The kit is on, under the enabled paths:"
        "$0" list
        ;;
    *)
        usage >&2
        exit 2
        ;;
esac
