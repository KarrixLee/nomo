#!/bin/sh
# nomo-hook — Claude Code's hook launcher on macOS and Linux (NOM-333). Shipped as plugin/bin/nomo-hook (the
# release workflow and tools/dev-bin.sh copy this file there, mode 755).
#
# ONE hooks.json FOR EVERY PLATFORM. plugin/hooks/hooks.json runs every hook in Claude Code's exec form,
# {"command": "${CLAUDE_PLUGIN_ROOT}/bin/nomo-hook", "args": ["<entry>"]}: no shell, the argv as written.
#   - macOS and Linux run THIS file (its #! line), which picks the engine for the machine.
#   - Windows never runs it: a spawned name with no extension is completed with .com/.exe there and the
#     bare name is never tried (libuv's search_path; Bun's which_win, the runtime Claude Code ships in), so
#     the same command starts bin/nomo-hook.exe, the Windows engine under the launcher's name (a byte copy of
#     nomo-windows-x86_64.exe). No Git Bash and no PowerShell are needed.
# Exec form arrived in Claude Code 2.1.139 (May 2026). An older one drops `args` and runs the command through
# `sh -c` with no argument: this file then runs cc-status, which handles every event (PermissionRequest
# included, as a status: it prints nothing, so the approval stays the terminal's own prompt), and Nomo keeps
# showing the session. There a root path with a space cannot work: `sh -c` splits it and the hook exits 127.
#
# SAME COST AS THE OLD sh -c LINE: one /bin/sh (the kernel starts it for the #! line, where Claude Code used to
# start `sh -c`), built-ins only, then `exec` into the engine. The clauses are the old line's, in its order:
#   1. the engine directly, once run.sh has seen it answer --version (its engine-ok stamp is newer than the
#      binary, NOM-250: a corrupt or foreign binary must never meet exec);
#   2. else run.sh, which asks it that once and records the answer (or stays silent for a hook);
#   3. else the version-stable shim, only while it is this user's own file (-O, NOM-266).
# The root is this file's own folder's parent, as $0 spells it: Claude Code substitutes ${CLAUDE_PLUGIN_ROOT}
# into the command as plain text, so $0 is exactly "<root>/bin/nomo-hook" and the engine-ok stamp is keyed on
# the same spelling run.sh uses. A root that is gone takes this file with it, so that case never reaches here:
# Claude Code reports a hook that cannot start as a non-blocking error, and it keeps a superseded version's
# folder after an update (marked .orphaned_at), so a running session's root stays put.
#
# EXIT 0 ON NOTHING FOUND, never an error and never a word on stderr: a hook must leave the agent alone.
[ "$#" -gt 0 ] || set -- cc-status
NOMOR=${0%/bin/nomo-hook}
NOMOS="$HOME/.config/cc-status/hook-shim.sh"
if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null
[ -x "$NOMOR/bin/$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok$NOMOR/bin/$NOMOB" -nt "$NOMOR/bin/$NOMOB" ] && exec "$NOMOR/bin/$NOMOB" "$@"
[ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$@"
[ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" "$@"
exit 0
