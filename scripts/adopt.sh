#!/usr/bin/env bash
# adopt.sh — bring an existing Rust repository under the gate without rewriting it first.
#
#   scripts/adopt.sh <repo-dir> [--allow-dirty]
#
# Adds the gate, the lint policy, the supply-chain policy, CI and the working rules, then
# starts a lint ratchet at today's problem count: the gate passes as long as the count
# never goes up, and you burn it down to zero in steps (docs/rust-kit/refactor.md).
#
# Nothing of yours is overwritten. Where a file already exists the kit's version is
# written next to it as <name>.kit for you to merge.
#
# Commit the result before the first full ./gate.sh: a passing gate applies clippy's
# mechanical fixes and formats the whole repository, which is easier to review on its own.
set -eu

KIT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/lib.sh
. "$KIT/scripts/lib.sh"
ALLOW_DIRTY=0
REPO_ARG=""
for arg in "$@"; do
    case "$arg" in
        --allow-dirty) ALLOW_DIRTY=1 ;;
        -*) echo "unknown option: $arg" >&2; exit 2 ;;
        *) REPO_ARG="$arg" ;;
    esac
done
[ -n "$REPO_ARG" ] || { echo "usage: scripts/adopt.sh <repo-dir> [--allow-dirty]" >&2; exit 2; }
[ -f "$REPO_ARG/Cargo.toml" ] || { echo "no Cargo.toml in $REPO_ARG" >&2; exit 1; }
outside_kit "$KIT" "$REPO_ARG" || exit 1
REPO="$(cd "$REPO_ARG" && pwd)"

# Adoption should be one reviewable change, separate from work in progress.
if git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    # Only this folder counts: in a monorepo the rest of the repository is not ours to judge.
    if [ "$ALLOW_DIRTY" -eq 0 ] && [ -n "$(git -C "$REPO" status --porcelain -- . 2>/dev/null)" ]; then
        echo "$REPO has uncommitted changes: commit or stash them first (or pass --allow-dirty)." >&2
        exit 1
    fi
else
    echo "warning: $REPO is not a git repository, so the gate's automatic fixes and formatting cannot be reviewed or undone." >&2
fi
T="$KIT/template"
ADDED=""
MERGE=""

place() { # place <template-file> <path-in-repo>
    local dst="$REPO/$2"
    mkdir -p "$(dirname "$dst")"
    if [ ! -e "$dst" ]; then
        cp "$1" "$dst"
        ADDED="$ADDED $2"
    elif ! cmp -s "$1" "$dst"; then
        cp "$1" "$dst.kit"
        MERGE="$MERGE $2"
    fi
}

for f in rust-toolchain.toml rustfmt.toml clippy.toml deny.toml gate.sh AGENTS.md CLAUDE.md; do
    place "$T/$f" "$f"
done
# The kit's bans stop new dependencies; what the project already depended on stays its choice.
# (A deny.toml of the project's own, kept beside the kit's as deny.toml.kit, is left alone.)
if cmp -s "$T/deny.toml" "$REPO/deny.toml"; then
    (cd "$REPO" && [ -f Cargo.lock ] || cargo generate-lockfile >/dev/null 2>&1) || true
    fit_bans "$REPO/deny.toml" "$REPO/Cargo.lock"
fi
place "$T/.claude/settings.json" ".claude/settings.json"
chmod +x "$REPO/gate.sh"
install_agent_hooks "$KIT" "$REPO"
install_git_backstop "$KIT" "$REPO"
for ignored in /.gate-pass /.gate-run; do
    grep -qxF "$ignored" "$REPO/.gitignore" 2>/dev/null || printf '%s\n' "$ignored" >>"$REPO/.gitignore"
done

# .cargo/config.toml without the sqlx-offline section: an adopted repo may not have
# offline query data yet.
awk '
    /^#[[:space:]]*kit:pg-begin/ { skip = 1; next }
    /^#[[:space:]]*kit:pg-end/   { skip = 0; next }
    !skip
' "$T/.cargo/config.toml" >"$REPO/.cargo-config.kit-tmp"
place "$REPO/.cargo-config.kit-tmp" ".cargo/config.toml"
rm -f "$REPO/.cargo-config.kit-tmp"

install_docs "$KIT" "$REPO" "adopted"
record_rules "$KIT" "$REPO"

# ── lint and profile policy in the root manifest ─────────────────────────────
ROOT="$REPO/Cargo.toml"
lint_block() { awk '/^# ── Zero-escape lints/ { on = 1 } /^# ── Profiles/ { on = 0 } on' "$T/Cargo.toml"; }
profile_block() { awk '/^# ── Profiles/ { on = 1 } on' "$T/Cargo.toml"; }

WORKSPACE=0
grep -q '^\[workspace\]' "$ROOT" && WORKSPACE=1

if grep -qE '^\[(workspace\.)?lints(\.|\])' "$ROOT"; then
    lint_block >"$REPO/Cargo.lints.kit.toml"
    MERGE="$MERGE Cargo.toml[lints→Cargo.lints.kit.toml]"
elif [ "$WORKSPACE" -eq 1 ]; then
    { echo; lint_block; } >>"$ROOT"
    ADDED="$ADDED Cargo.toml[workspace.lints]"
else
    { echo; lint_block | sed 's/^\[workspace\.lints\./[lints./'; } >>"$ROOT"
    ADDED="$ADDED Cargo.toml[lints]"
fi

if grep -q '^\[profile\.' "$ROOT"; then
    profile_block >"$REPO/Cargo.profiles.kit.toml"
    MERGE="$MERGE Cargo.toml[profile→Cargo.profiles.kit.toml]"
else
    { echo; profile_block; } >>"$ROOT"
    ADDED="$ADDED Cargo.toml[profile]"
fi

# Every workspace member inherits the lints.
cd "$REPO"
if [ "$WORKSPACE" -eq 1 ] && command -v jq >/dev/null 2>&1; then
    cargo metadata --format-version 1 --no-deps 2>/dev/null |
        jq -r '.packages[].manifest_path' | while IFS= read -r manifest; do
        if ! grep -q '^\[lints' "$manifest"; then
            printf '\n[lints]\nworkspace = true\n' >>"$manifest"
            echo "  lints inherited: ${manifest#"$REPO"/}"
        elif ! awk '/^\[lints\]/ { on = 1; next } /^\[/ { on = 0 } on && /^workspace *= *true/ { found = 1 } END { exit !found }' "$manifest"; then
            # Its own table wins over the workspace's: the kit's lints never reach this crate,
            # and the gate's arch step fails until it inherits them.
            echo "note: ${manifest#"$REPO"/} keeps its own [lints], so the kit's lints do not apply to it." >&2
            echo "      Make it [lints] workspace = true (move what it sets into the root's [workspace.lints]); that is the owner's change." >&2
        fi
    done
fi

# Cargo's build output is never source. A repository that does not ignore it yet would show
# the whole of target/ as new files after the first gate run.
if ! grep -qE '^/?target/?$' "$REPO/.gitignore" 2>/dev/null; then
    printf '%s\n' /target >>"$REPO/.gitignore"
    ADDED="$ADDED .gitignore[/target]"
fi

# cargo deny refuses a crate that has no license and may be published, and its policy is the
# owner's: say so now, with the two ways out, rather than after the first full gate run.
if command -v jq >/dev/null 2>&1; then
    UNLICENSED="$(cargo metadata --format-version 1 --no-deps 2>/dev/null |
        jq -r '.packages[] | select(.license == null and .license_file == null and .publish != []) | .name' 2>/dev/null |
        tr '\n' ' ')"
    if [ -n "$UNLICENSED" ]; then
        echo "note: no license, and may be published: ${UNLICENSED}" >&2
        echo "      cargo deny (a full gate step) fails on these. Add license = \"<SPDX id>\" or publish = false to their Cargo.toml." >&2
    fi
fi

# The kit forbids `unsafe` in every target, tests and benches included, so code like a counting
# allocator in a bench stops compiling, and the gate's test step fails until it is moved. That
# is the owner's decision; say so now rather than at the first gate run.
UNSAFE_AT="$(grep -rlE '(^|[^a-zA-Z_"])unsafe[[:space:]]+(\{|fn|impl|trait|extern)' --include='*.rs' . 2>/dev/null |
    grep -vE '^\./(target|docs)/' | head -5 | tr '\n' ' ')"
if [ -n "$UNSAFE_AT" ]; then
    echo "note: unsafe code in: ${UNSAFE_AT}" >&2
    echo "      The kit forbids unsafe in every target, so these stop compiling and the gate's test step fails." >&2
    echo "      Remove it, or quarantine it in a crate of its own (docs/rust-kit/security.md, \"unsafe\")." >&2
fi

./gate.sh relock >/dev/null
echo "Adopted $REPO"
[ -n "$ADDED" ] && echo "  added:$ADDED"
[ -n "$MERGE" ] && echo "  yours kept, kit version alongside to merge:$MERGE"
echo
./gate.sh baseline
cat <<'EOF'

Next:
  1. Commit this adoption on its own. The first passing gate run applies clippy's
     mechanical fixes and formats the whole repository; commit that separately too.
  2. Read AGENTS.md and docs/rust-kit/refactor.md.
  3. ./gate.sh            # passes while the lint count never rises; other steps are strict
  4. Burn the list down one lint at a time:  GATE_LINT=<lint> ./gate.sh fast
EOF
