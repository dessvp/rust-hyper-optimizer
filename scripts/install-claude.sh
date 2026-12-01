#!/usr/bin/env bash
# install-claude.sh — register the kit's guard with Claude Code on this machine.
#
#   scripts/install-claude.sh              install, or update after moving the kit
#   scripts/install-claude.sh --status     show what is installed, where the kit applies,
#                                          and prove the guard answers
#   scripts/install-claude.sh --uninstall  remove everything the kit added
#
# The kit is opt-in. Installing changes nothing a session can observe: the guard applies
# only under the paths you enable with scripts/kit.sh, and is silent everywhere else.
#
# It changes one thing under ~/.claude (or $CLAUDE_CONFIG_DIR):
#   settings.json                 four hooks that run hooks/rust-guard.sh (a backup of the
#                                 file as it was is kept until you uninstall)
# It takes away what an older version of the kit put in every session: the block in
# CLAUDE.md, the link in skills/, and the `hydra` MCP server.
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

LIST_DIR="$CLAUDE_DIR/rust-guard"

# The command the hooks run: the guard in this folder (re-run this script after moving the
# kit), with $HOME unexpanded where the kit is under it, so the settings file stays portable.
case "$KIT" in
    "$HOME"/*) GUARD="\"\$HOME/${KIT#"$HOME"/}/hooks/rust-guard.sh\"" ;;
    *) GUARD="\"$KIT/hooks/rust-guard.sh\"" ;;
esac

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
    | .PreToolUse = ((.PreToolUse // []) + [{matcher: "Edit|Write|MultiEdit|NotebookEdit|Bash", hooks: [entry("pre"; 15)]}])
    | .PostToolUse = ((.PostToolUse // []) + [{matcher: "Bash", hooks: [entry("post"; 15)]}])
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

remove_block() {
    [ -f "$MEMORY" ] || return 0
    grep -qxF "$BEGIN" "$MEMORY" || return 0
    without_block >"$MEMORY.rust-guard-tmp"
    if [ -s "$MEMORY.rust-guard-tmp" ]; then mv "$MEMORY.rust-guard-tmp" "$MEMORY"; else rm -f "$MEMORY.rust-guard-tmp" "$MEMORY"; fi
}

# An installation from before the lean kit registered an MCP server named `hydra`: install
# and uninstall both take it away, so no session starts a tool the kit no longer has.
remove_old_mcp() {
    [ -z "${CLAUDE_CONFIG_DIR:-}" ] || return 0 # a sandboxed config (the tests): leave the real one alone
    command -v claude >/dev/null 2>&1 || return 0
    if claude mcp get hydra >/dev/null 2>&1; then
        claude mcp remove --scope user hydra >/dev/null 2>&1 && echo "ok       mcp         the old hydra server is no longer registered"
    fi
    return 0
}

remove_old_link() { # only a link this kit made; never a skills folder that holds other skills
    [ "$(link_state)" = "ok" ] && rm -f "$LINK"
    rmdir "$CLAUDE_DIR/skills" 2>/dev/null || true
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
    n="$(guard_entries)"
    if [ "$n" -eq 5 ]; then echo "ok       hooks       SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, Stop in $SETTINGS"
    elif [ "$n" -eq 4 ] && ! jq -e '.hooks.PostToolUse' "$SETTINGS" >/dev/null 2>&1; then
        echo "OLD      hooks       no PostToolUse hook in $SETTINGS: a shell command's change is told apart from another session's only at the next tool call (run the installer again)"; ok=1
    else echo "MISSING  hooks       $n of 5 guard hooks in $SETTINGS (run the installer again)"; ok=1; fi
    # What an older version of the kit put in every session.
    if grep -qxF "$BEGIN" "$MEMORY" 2>/dev/null; then
        echo "OLD      a standing rule from an older kit is in $MEMORY, read by every session (run the installer again)"; ok=1
    fi
    if [ "$(link_state)" = "ok" ]; then
        echo "OLD      $LINK lists the skill in every session (run the installer again)"; ok=1
    fi
    if jq -e '.disableAllHooks == true' "$SETTINGS" >/dev/null 2>&1; then
        echo "OFF      disableAllHooks is true in $SETTINGS: no hook runs"; ok=1
    fi
    # Prove the installed command answers. The one thing the guard does everywhere is keep
    # the list of enabled paths the owner's: a probe write to it must be denied.
    if [ "$n" -gt 0 ]; then
        answer="$(jq -cn --arg f "$LIST_DIR/enabled" '{tool_name: "Write", tool_input: {file_path: $f}, cwd: "/rust-guard-status-probe", session_id: "status"}' |
            RUST_GUARD=on sh -c "$(jq -r '.hooks.PreToolUse[] | .hooks[] | select(.command | contains("rust-guard.sh")) | .command' "$SETTINGS" | head -1)" 2>/dev/null || true)"
        if printf '%s' "$answer" | jq -e '.hookSpecificOutput.permissionDecision == "deny"' >/dev/null 2>&1; then
            echo "ok       guard answers (a probe write to the list of enabled paths was denied)"
        else
            echo "BROKEN   the installed hook command did not answer as expected"; ok=1
        fi
    fi
    echo "Where the kit applies (scripts/kit.sh enable <path> | disable <path> | off | on):"
    "$KIT/scripts/kit.sh" list | sed 's/^/         /'
    return $ok
}

case "$MODE" in
    install | --install)
        chmod +x "$KIT/hooks/rust-guard.sh" "$KIT/scripts/kit.sh"
        rewrite_settings "$JQ_INSTALL" backup
        # An older version of the kit reached every session through these two: take them away.
        remove_block
        remove_old_link
        remove_old_mcp
        status
        cat <<'EOF'

Installed. The kit is opt-in: it applies only under the paths you enable, and is silent
everywhere else. New sessions pick it up; a session that is already open may need restarting.
To apply it to a repository, a folder or a file:  scripts/kit.sh enable <path>
To stop applying it there:                        scripts/kit.sh disable <path>
To see where it applies:                          scripts/kit.sh list
To switch it off everywhere, and back on:         scripts/kit.sh off | scripts/kit.sh on
To remove it:                                     scripts/install-claude.sh --uninstall
EOF
        ;;
    --status | status)
        status
        ;;
    --uninstall | uninstall)
        [ -f "$SETTINGS" ] && rewrite_settings "$JQ_UNINSTALL"
        remove_block
        remove_old_mcp
        remove_old_link
        # Nothing of the kit stays behind: not the backup, not the list of enabled paths.
        rm -f "$BACKUP" "$LIST_DIR/enabled" "$LIST_DIR/off"
        rmdir "$LIST_DIR" 2>/dev/null || true
        echo "Removed the hooks, the list of enabled paths and the settings backup. Repositories keep their own gate."
        ;;
    *)
        sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
        exit 2
        ;;
esac
