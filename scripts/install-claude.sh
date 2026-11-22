#!/usr/bin/env bash
# install-claude.sh — make Claude Code enforce the kit on this machine, in every project.
#
#   scripts/install-claude.sh              install, or update after moving the kit
#   scripts/install-claude.sh --status     show what is installed and prove the guard answers
#   scripts/install-claude.sh --uninstall  remove everything this script added
#
# It changes these things under ~/.claude (or $CLAUDE_CONFIG_DIR):
#   skills/rust-hyper-optimizer   a link to this folder, so Claude finds the skill
#   settings.json                 five hooks that run hooks/rust-guard.sh (a backup of the
#                                 file as it was is kept until you uninstall)
#   CLAUDE.md                     one short marked block: the standing rule for Rust work
# and, through `claude mcp add --scope user`, registers hydra as an MCP server named `hydra`
# (skipped when the claude command is not on PATH or CLAUDE_CONFIG_DIR points elsewhere).
#
# Existing settings, hooks and CLAUDE.md content are preserved. Running it twice changes
# nothing the second time.
set -eu

KIT="$(cd -P "$(dirname "$0")/.." && pwd)"
CLAUDE_DIR="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
SETTINGS="$CLAUDE_DIR/settings.json"
BACKUP="$SETTINGS.bak-before-rust-guard"
MEMORY="$CLAUDE_DIR/CLAUDE.md"
LINK="$CLAUDE_DIR/skills/rust-hyper-optimizer"
MODE="${1:-install}"

command -v jq >/dev/null 2>&1 || { echo "jq is required: brew install jq | apt-get install jq" >&2; exit 1; }

# The command the hooks run. Through the skills link, so it survives moving the kit
# (re-run this script after a move); with $HOME unexpanded in the default location, so the
# settings file stays portable.
if [ "$CLAUDE_DIR" = "$HOME/.claude" ]; then
    GUARD='"$HOME/.claude/skills/rust-hyper-optimizer/hooks/rust-guard.sh"'
    SHOWN='~/.claude/skills/rust-hyper-optimizer'
else
    GUARD="\"$LINK/hooks/rust-guard.sh\""
    SHOWN="$LINK"
fi

BEGIN='<!-- rust-hyper-optimizer:begin (managed by install-claude.sh; edits here are overwritten) -->'
END='<!-- rust-hyper-optimizer:end -->'

# Every hook entry whose command mentions rust-guard.sh is ours; everything else is kept.
JQ_WITHOUT_GUARD='
def without_guard:
    (.hooks // {})
    | with_entries(.value |= (map(.hooks = ((.hooks // []) | map(select(((.command // "") | contains("rust-guard.sh")) | not))))
                              | map(select((.hooks | length) > 0))))
    | with_entries(select((.value | length) > 0));'

JQ_INSTALL="$JQ_WITHOUT_GUARD"'
def entry(mode; seconds): {type: "command", command: ($guard + " " + mode), timeout: seconds};
without_guard as $kept
| .hooks = ($kept
    | .SessionStart = ((.SessionStart // []) + [{hooks: [entry("session"; 15)]}])
    | .UserPromptSubmit = ((.UserPromptSubmit // []) + [{hooks: [entry("prompt"; 15)]}])
    | .PreToolUse = ((.PreToolUse // []) + [{matcher: "Edit|Write|MultiEdit|NotebookEdit|Bash|mcp__hydra__hydra_edit|mcp__hydra__hydra_rename|mcp__hydra__hydra_rewrite", hooks: [entry("pre"; 15)]}])
    | .PostToolUse = ((.PostToolUse // []) + [{matcher: "Edit|Write|MultiEdit|mcp__hydra__hydra_edit|mcp__hydra__hydra_rename|mcp__hydra__hydra_rewrite", hooks: [entry("post"; 120)]}])
    | .Stop = ((.Stop // []) + [{hooks: [entry("stop"; 60)]}]))'

JQ_UNINSTALL="$JQ_WITHOUT_GUARD"'
without_guard as $kept
| if ($kept | length) == 0 then del(.hooks) else .hooks = $kept end'

guard_entries() { jq -r '[.hooks // {} | .[] | .[] | .hooks[]? | select((.command // "") | contains("rust-guard.sh"))] | length' "$SETTINGS" 2>/dev/null || echo 0; }

rewrite_settings() { # rewrite_settings <jq program>
    local tmp="$SETTINGS.rust-guard-tmp"
    if [ -f "$SETTINGS" ]; then
        jq empty "$SETTINGS" 2>/dev/null || { echo "$SETTINGS is not valid JSON; fix it first. Nothing was changed." >&2; exit 1; }
    else
        mkdir -p "$CLAUDE_DIR"
        (umask 077 && printf '{}\n' >"$SETTINGS")
    fi
    jq --arg guard "$GUARD" "$1" "$SETTINGS" >"$tmp"
    jq empty "$tmp"
    if cmp -s "$tmp" "$SETTINGS"; then
        rm -f "$tmp"
        return 0
    fi
    # One copy of the settings as they were before the guard was first added. An update
    # never replaces it, and an uninstall removes it.
    if [ "${2:-}" = "backup" ] && [ "$(guard_entries)" -eq 0 ]; then
        cp -p "$SETTINGS" "$BACKUP"
    fi
    cat "$tmp" >"$SETTINGS" # keeps the file's permissions
    rm -f "$tmp"
}

without_block() { # the memory file minus our block
    [ -f "$MEMORY" ] || return 0
    awk -v begin="$BEGIN" -v end="$END" '
        $0 == begin { skip = 1; next }
        $0 == end   { skip = 0; next }
        !skip
    ' "$MEMORY" | awk 'NF { blank = 0; print; next } !blank++ { print }' # squeeze blank runs
}

write_block() {
    local body
    body="$(without_block)"
    {
        [ -n "$body" ] && printf '%s\n\n' "$body"
        cat <<EOF
$BEGIN
## Rust

All Rust work goes through the \`rust-hyper-optimizer\` skill, and hooks enforce it.

- New project: scaffold with \`$SHOWN/scripts/new-project.sh\`. Never hand-write a workspace or use \`cargo new\`.
- Existing repository without \`gate.sh\`: run \`$SHOWN/scripts/adopt.sh <repo>\` before changing code.
- Repository with \`gate.sh\`: its \`AGENTS.md\` is the contract. Work is done only when \`./gate.sh\` prints \`GATE PASS\`; report that line.
- hydra (MCP tools \`hydra_*\`, or \`$SHOWN/scripts/hydra\`) is the fast route in large repositories: \`map\`/\`outline\`/\`ctx\` to find code without reading files whole, \`edit\` to replace an item by name, \`rewrite\` for one change at every place, \`check\` after edits, \`test\` for the tests a change reaches (measured by \`hydra reach\`; answers say when they are not measured), \`gate\` for the gate, \`count\`/\`split\` for merge-request size.
- Merge requests: about 1,500–2,000 changed lines each; work larger than that is split into parts of that size, each passing the gate on its own (AGENTS.md, Merge requests). Larger only when the functionality cannot be split, and the description says why.
- The gate's policy files and \`./gate.sh relock\` / \`baseline\` are mine. When a rule or a hook blocks you, fix the code or ask me. Never work around it.
$END
EOF
    } >"$MEMORY.rust-guard-tmp"
    mv "$MEMORY.rust-guard-tmp" "$MEMORY"
}

remove_block() {
    [ -f "$MEMORY" ] || return 0
    grep -qxF "$BEGIN" "$MEMORY" || return 0
    without_block >"$MEMORY.rust-guard-tmp"
    if [ -s "$MEMORY.rust-guard-tmp" ]; then mv "$MEMORY.rust-guard-tmp" "$MEMORY"; else rm -f "$MEMORY.rust-guard-tmp" "$MEMORY"; fi
}

# hydra as an MCP server for every project: Claude Code starts it per session, it keeps the
# index in memory, and its tools answer in about a millisecond.
register_mcp() {
    [ -z "${CLAUDE_CONFIG_DIR:-}" ] || return 0 # a sandboxed config (the tests): leave the real one alone
    if ! command -v claude >/dev/null 2>&1; then
        echo "note     mcp         the claude command is not on PATH; to register hydra yourself:"
        echo "                     claude mcp add --scope user hydra -- \"$KIT/scripts/hydra\" mcp"
        return 0
    fi
    claude mcp remove --scope user hydra >/dev/null 2>&1 || true
    if claude mcp add --scope user hydra -- "$KIT/scripts/hydra" mcp >/dev/null 2>&1; then
        echo "ok       mcp         hydra registered for every project (claude mcp list)"
    else
        echo "note     mcp         claude mcp add failed; run it yourself: claude mcp add --scope user hydra -- \"$KIT/scripts/hydra\" mcp"
    fi
}

unregister_mcp() {
    [ -z "${CLAUDE_CONFIG_DIR:-}" ] || return 0
    command -v claude >/dev/null 2>&1 && claude mcp remove --scope user hydra >/dev/null 2>&1
    return 0
}

link_state() {
    if [ -L "$LINK" ]; then
        [ "$(cd -P "$LINK" 2>/dev/null && pwd)" = "$KIT" ] && echo ok || echo elsewhere
    elif [ -e "$LINK" ]; then
        echo blocked
    else
        echo missing
    fi
}

status() {
    local ok=0 n answer
    case "$(link_state)" in
        ok) echo "ok       skill link  $LINK -> $KIT" ;;
        elsewhere) echo "STALE    skill link points somewhere else; run scripts/install-claude.sh"; ok=1 ;;
        blocked) echo "BLOCKED  $LINK exists and is not a link"; ok=1 ;;
        missing) echo "MISSING  skill link $LINK"; ok=1 ;;
    esac
    n="$(guard_entries)"
    if [ "$n" -eq 5 ]; then echo "ok       hooks       SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, Stop in $SETTINGS"
    else echo "MISSING  hooks       $n of 5 guard hooks in $SETTINGS (run the installer again)"; ok=1; fi
    if grep -qxF "$BEGIN" "$MEMORY" 2>/dev/null; then echo "ok       standing rule in $MEMORY"
    else echo "MISSING  standing rule in $MEMORY"; ok=1; fi
    if jq -e '.disableAllHooks == true' "$SETTINGS" >/dev/null 2>&1; then
        echo "OFF      disableAllHooks is true in $SETTINGS: no hook runs"; ok=1
    fi
    # Prove the installed command answers: `cargo new` outside any gated repository must be denied.
    if [ "$n" -gt 0 ]; then
        answer="$(printf '%s' '{"tool_name":"Bash","tool_input":{"command":"cargo new probe"},"cwd":"/rust-guard-status-probe","session_id":"status"}' |
            RUST_GUARD=on sh -c "$(jq -r '.hooks.PreToolUse[] | .hooks[] | select(.command | contains("rust-guard.sh")) | .command' "$SETTINGS" | head -1)" 2>/dev/null || true)"
        if printf '%s' "$answer" | jq -e '.hookSpecificOutput.permissionDecision == "deny"' >/dev/null 2>&1; then
            echo "ok       guard answers (a probe 'cargo new' outside a gated repository was denied)"
        else
            echo "BROKEN   the installed hook command did not answer as expected"; ok=1
        fi
    fi
    return $ok
}

case "$MODE" in
    install | --install)
        mkdir -p "$CLAUDE_DIR/skills"
        case "$(link_state)" in
            blocked) echo "$LINK exists and is not a link. Move it away, then run this again." >&2; exit 1 ;;
            *) ln -sfn "$KIT" "$LINK" ;;
        esac
        chmod +x "$KIT/hooks/rust-guard.sh"
        rewrite_settings "$JQ_INSTALL" backup
        write_block
        register_mcp
        status
        cat <<'EOF'

Installed. New sessions pick it up; a session that is already open may need restarting.
To switch it off for one repository:  touch <repo>/.rust-gate-off
To switch it off for one command:     RUST_GUARD=off <command that starts claude>
To remove it:                         scripts/install-claude.sh --uninstall
EOF
        ;;
    --status | status)
        status
        ;;
    --uninstall | uninstall)
        [ -f "$SETTINGS" ] && rewrite_settings "$JQ_UNINSTALL"
        remove_block
        unregister_mcp
        [ "$(link_state)" = "ok" ] && rm -f "$LINK"
        # Nothing of the install stays behind: not the backup, not an empty skills folder.
        rm -f "$BACKUP"
        rmdir "$CLAUDE_DIR/skills" 2>/dev/null || true
        echo "Removed the hooks, the standing rule, the skill link and the settings backup. Repositories keep their own gate."
        ;;
    *)
        sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
        exit 2
        ;;
esac
