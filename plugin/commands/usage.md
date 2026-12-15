---
description: Turn usage from this computer on or off — whether Nomo reads your AI usage limits here and sends them to your phone
argument-hint: [on|off|status]
---

Nomo reads your coding agents' usage limits (5-hour and weekly windows) on this computer and sends them to
the Nomo iPhone app, sealed end to end. This command is the LOCAL switch for it on this computer.

## Read `$ARGUMENTS` first

Trim whitespace, lowercase it, and pick the matching sub-command. Anything empty or unrecognized →
treat as `status`.

- `off` → stop reading and sending usage from this computer.
- `on` → read and send usage from this computer again.
- `status` (or no argument) → report the current state.

## Run it

Run this exact command with your chosen sub-command and relay its single output line to the user:

```
NOMOR="${CLAUDE_PLUGIN_ROOT}"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -n "$NOMOR" ] && [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" <on|off|status>; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage <on|off|status>; echo "Nomo could not find its installed files - reinstall the nomo plugin."; exit 1
```

Notes to relay:

- This is a per-computer switch shared by every agent here. It does not unpair anything, and sessions and
  approvals keep working.
- With it off, the phone gets one empty list from this computer, then nothing.
