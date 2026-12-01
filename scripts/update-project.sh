#!/usr/bin/env bash
# update-project.sh — bring a project's copy of the kit's rules up to this kit.
#
#   scripts/update-project.sh <project-dir>            update what is out of date
#   scripts/update-project.sh <project-dir> --check    report only; exit 1 if out of date
#
# A project holds a copy of the working rules (AGENTS.md), of the reference pages
# (docs/rust-kit/) and of the gate's policy files, taken when it was scaffolded or adopted.
# This brings each up to the kit's current one. It never touches code.
#
#   policy files     (gate.sh, deny.toml, clippy.toml, rustfmt.toml, rust-toolchain.toml,
#                    .cargo/config.toml, the hooks) replaced while each is still a version
#                    the kit shipped, by the kit's git history; one the owner edited is kept.
#                    The policy is relocked only when its lock held before the update, so a
#                    change nobody locked is never blessed. Lint tables in Cargo.toml are
#                    the project's and are not touched.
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

# A project takes the kit as committed, never its working tree: a kit change still being
# written or tested reaches no project. A kit that is no git checkout is taken as it is.
SRC="$KIT"
if git -C "$KIT" rev-parse -q --verify HEAD >/dev/null 2>&1; then
    SRC="$(mktemp -d "${TMPDIR:-/tmp}/kit-committed.XXXXXX")"
    SRC_TMP="$SRC"
    trap 'rm -rf "${SRC_TMP:?}"' EXIT
    git -C "$KIT" archive HEAD | tar -x -C "$SRC" || { echo "could not read the kit's last commit" >&2; exit 1; }
fi
T="$SRC/template"
REC="$P/docs/rust-kit/VERSION"
NOW="$(cat "$SRC/VERSION" 2>/dev/null || echo unknown)"
WAS="$(sed -n '1s/^kit \([^ ]*\) .*/\1/p' "$REC" 2>/dev/null || true)"
[ -n "$WAS" ] || WAS="unknown"
LABEL="$(sed -n '1s/^kit [^ ]* · \(.*\) · [0-9][0-9-]*$/\1/p' "$REC" 2>/dev/null || true)"
[ -n "$LABEL" ] || LABEL="updated"

sum() { cksum <"$1" | awk '{ print $1 "-" $2 }'; }

# ── policy files: the kit's, unedited, follow the kit ───────────────────────────
POLICY_LIST="gate.sh deny.toml clippy.toml rustfmt.toml rust-toolchain.toml .cargo/config.toml .claude/settings.json .claude/hooks/rust-guard.sh .githooks/pre-push"
# Where the kit keeps each one: the template, or (the hook) the kit's own hooks.
kit_source() { if [ "$1" = ".claude/hooks/rust-guard.sh" ]; then echo "hooks/rust-guard.sh"; else echo "template/$1"; fi; }
# A kit file as a project gets it: as written, or rendered with or without Postgres (the
# scaffold and adoption strip `kit:pg-begin … kit:pg-end`), in the file named by $2.
render() { # render <source-file> <raw|1|0>[+fit] <out-file>
    cp "$1" "$3"
    if [ "${2%+fit}" != raw ]; then strip_markers "$3" "${2%+fit}"; fi
    # +fit: deny.toml with the bans dropped on crates the project held when the kit came (as
    # adoption does): its lock file at the commit that brought gate.sh, never today's, so a
    # banned crate taken up later stays banned.
    case "$2" in *+fit) fit_bans "$3" "$KIT_LOCK" ;; esac
}
KIT_LOCK="$(mktemp "${TMPDIR:-/tmp}/kit-lock.XXXXXX")"
CAME="$(git -C "$P" log --diff-filter=A --format=%H -- gate.sh 2>/dev/null | tail -1)"
if [ -z "$CAME" ] || ! git -C "$P" show "$CAME:./Cargo.lock" >"$KIT_LOCK" 2>/dev/null; then
    : >"$KIT_LOCK" # no record of what came before: nothing is fitted
fi
# The form ($FORM: raw, 1 or 0) in which the project's copy is byte for byte a version the
# kit once shipped, by the kit's git history; fails when it is none of them.
FORM=""
shipped_file() {
    local src commit form scratch
    src="$(kit_source "$1")"
    scratch="$(mktemp "${TMPDIR:-/tmp}/kit-policy.XXXXXX")"
    # The kit's file as it is now counts too, committed or not.
    for commit in working $(git -C "$KIT" log --format=%H -- "$src" 2>/dev/null); do
        if [ "$commit" = working ]; then
            cp "$SRC/$src" "$scratch.src"
        else
            git -C "$KIT" show "$commit:$src" >"$scratch.src" 2>/dev/null || continue
        fi
        for form in raw 1 0 raw+fit 1+fit 0+fit; do
            render "$scratch.src" "$form" "$scratch"
            if cmp -s "$scratch" "$P/$1"; then
                FORM="$form"
                rm -f "$scratch" "$scratch.src"
                return 0
            fi
        done
    done
    rm -f "$scratch" "$scratch.src"
    return 1
}
POLICY_SYNC=""
POLICY_FORMS=""
POLICY_KEPT=""
for f in $POLICY_LIST; do
    src="$SRC/$(kit_source "$f")"
    [ -f "$src" ] && [ -f "$P/$f" ] || continue
    if shipped_file "$f"; then
        # deny.toml always fitted to what the project already holds (as adoption fits it).
        [ "$f" = deny.toml ] && FORM="${FORM%+fit}+fit"
        # Already the kit's current file, in the project's form: nothing to do.
        current="$(mktemp "${TMPDIR:-/tmp}/kit-policy.XXXXXX")"
        render "$src" "$FORM" "$current"
        if ! cmp -s "$current" "$P/$f"; then
            POLICY_SYNC="$POLICY_SYNC $f"
            POLICY_FORMS="$POLICY_FORMS $f=$FORM"
        fi
        rm -f "$current"
    else
        POLICY_KEPT="$POLICY_KEPT $f"
    fi
done
POLICY_SYNC="${POLICY_SYNC# }"
POLICY_KEPT="${POLICY_KEPT# }"

# ── lint lines: the kit's, at a value the kit once shipped, follow the kit ──────────
# `table<TAB>name<TAB>value` for every line of a file's lint tables, `workspace.` dropped
# (an adopted single crate has `[lints.rust]` where the template has `[workspace.lints.rust]`).
lint_lines() {
    awk '/^\[/ { t = $0; gsub(/[\[\]]/, "", t); sub(/^workspace\./, "", t); on = (t ~ /^lints\./); next }
         on && /^[A-Za-z_][A-Za-z0-9_-]* *=/ {
             name = $0; sub(/ *=.*/, "", name); value = $0; sub(/^[^=]*= */, "", value)
             print t "\t" name "\t" value }' "$1"
}
LINT_SYNC=""
if [ -f "$P/Cargo.toml" ]; then
    LINT_NOW="$(lint_lines "$T/Cargo.toml")"
    NEW_LINTS_TMP="$(mktemp "${TMPDIR:-/tmp}/kit-lints.XXXXXX")"
    LINT_HIST="$(for commit in $(git -C "$KIT" log --format=%H -- template/Cargo.toml 2>/dev/null); do
        if git -C "$KIT" show "$commit:template/Cargo.toml" >"$NEW_LINTS_TMP" 2>/dev/null; then
            lint_lines "$NEW_LINTS_TMP"
        fi
    done | sort -u)"
    rm -f "$NEW_LINTS_TMP"
    while IFS="$(printf '\t')" read -r table name value; do
        [ -n "$name" ] || continue
        now="$(printf '%s\n' "$LINT_NOW" | awk -F '\t' -v t="$table" -v n="$name" '$1 == t && $2 == n { print $3; exit }')"
        [ -n "$now" ] && [ "$now" != "$value" ] || continue
        # Still a value the kit shipped for this lint: nobody chose it here.
        if printf '%s\n' "$LINT_HIST" | grep -qxF "$table	$name	$value"; then
            LINT_SYNC="$LINT_SYNC
$table	$name	$value	$now"
        fi
    done <<EOF
$(lint_lines "$P/Cargo.toml")
EOF
fi
LINT_NAMES="$(printf '%s\n' "$LINT_SYNC" | awk -F '\t' 'NF { printf "%s%s = %s", (n++ ? ", " : ""), $2, $4 }')"

LOCK_NOTE=""
if { [ -n "$POLICY_SYNC" ] || [ -n "$LINT_NAMES" ]; } && [ "$CHECK" -eq 0 ]; then
    # The lock held before: the policy was the owner's as locked, and what changes now is
    # only the kit's own files moving to the kit's current ones.
    held=0
    if (cd "$P" && ./gate.sh arch 2>/dev/null | grep -q 'policy ok'); then held=1; fi
    for pair in $POLICY_FORMS; do
        f="${pair%=*}"
        render "$SRC/$(kit_source "$f")" "${pair##*=}" "$P/$f.kit-tmp"
        cat "$P/$f.kit-tmp" >"$P/$f" # keeps the file mode
        rm -f "$P/$f.kit-tmp"
    done
    if [ -n "$LINT_NAMES" ]; then
        printf '%s\n' "$LINT_SYNC" | awk -F '\t' 'NF { print }' >"$P/.kit-lints.tmp"
        awk -v changes="$P/.kit-lints.tmp" '
            BEGIN { FS = "\t"; while ((getline line < changes) > 0) { split(line, f, "\t"); want[f[1] "\t" f[2] "\t" f[3]] = f[4] } FS = " " }
            /^\[/ { t = $0; gsub(/[\[\]]/, "", t); sub(/^workspace\./, "", t); on = (t ~ /^lints\./); print; next }
            on && /^[A-Za-z_][A-Za-z0-9_-]* *=/ {
                name = $0; sub(/ *=.*/, "", name); value = $0; sub(/^[^=]*= */, "", value)
                key = t "\t" name "\t" value
                if (key in want) { print name " = " want[key]; next }
            }
            { print }' "$P/Cargo.toml" >"$P/Cargo.toml.kit-tmp"
        cat "$P/Cargo.toml.kit-tmp" >"$P/Cargo.toml"
        rm -f "$P/Cargo.toml.kit-tmp" "$P/.kit-lints.tmp"
    fi
    if [ "$held" -eq 1 ]; then
        (cd "$P" && ./gate.sh relock >/dev/null)
        LOCK_NOTE="relocked"
    else
        LOCK_NOTE="not relocked: the policy lock did not hold before this update, so the owner relocks"
    fi
fi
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
trap 'rm -rf "${NEW:?}" "${SRC_TMP:-$NEW}" "${KIT_LOCK:-$NEW}"' EXIT
install_docs "$SRC" "$NEW" "$LABEL"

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
if [ "$PAGES" = replace ] || [ "$SIDE" -eq 1 ] || [ "$NOTE" -eq 1 ] || [ -n "$POLICY_SYNC" ] || [ -n "$LINT_NAMES" ]; then TODO=1; fi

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
    if [ -n "$POLICY_SYNC" ]; then
        if [ "$CHECK" -eq 1 ]; then
            say "gate policy" "out of date: would be replaced with the kit's: $POLICY_SYNC"
        else
            say "gate policy" "replaced with the kit's: $POLICY_SYNC ($LOCK_NOTE)"
        fi
    fi
    if [ -n "$LINT_NAMES" ]; then
        if [ "$CHECK" -eq 1 ]; then
            say "lints" "out of date: would follow the kit: $LINT_NAMES"
        else
            say "lints" "follow the kit: $LINT_NAMES ($LOCK_NOTE)"
        fi
    fi
    if [ -n "$POLICY_KEPT" ]; then
        say "gate policy" "kept, edited here: $POLICY_KEPT"
    fi
    if [ -z "$POLICY_SYNC" ] && [ -z "$POLICY_KEPT" ] && [ -z "$LINT_NAMES" ]; then
        say "gate policy" "the kit's, current"
    fi
}

if [ "$TODO" -eq 0 ]; then
    if [ "$RULES" = current ] && [ "$PAGES" = current ] && [ -z "$POLICY_KEPT" ]; then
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
if [ "$PAGES" = replace ]; then install_docs "$SRC" "$P" "$LABEL"; fi
if [ -f "$REC" ]; then
    { sed -n '1p' "$REC"; printf '%s\n' "$TAIL_WANT"; } >"$REC.kit-tmp"
    cat "$REC.kit-tmp" >"$REC"
    rm -f "$REC.kit-tmp"
fi

if [ "$PAGES" = replace ] || [ "$SIDE" -eq 1 ] || [ "$RULES" = replace ] || [ "$RULES" = missing ] || [ -n "$POLICY_SYNC" ] || [ -n "$LINT_NAMES" ]; then
    echo "Updated $P  (kit $WAS → $NOW)"
else
    echo "$P: nothing to update from kit $NOW; noted in docs/rust-kit/VERSION which rules it holds."
fi
report
