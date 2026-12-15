---
description: Turn usage from this computer on or off — whether Nomo reads your AI usage limits here and sends them to your phone
---

Nomo reads your coding agents' usage limits (5-hour and weekly windows) on this computer and sends them to
the Nomo iPhone app, sealed end to end. This command is the LOCAL switch for it on this computer, shared
by every agent here.

## Read `$ARGUMENTS` first

Trim whitespace, lowercase it, and pick the matching sub-command. Anything empty or unrecognized →
treat as `status`.

- `off` → stop reading and sending usage from this computer.
- `on` → read and send usage from this computer again.
- `status` (or no argument) → report the current state.

## Run it

Run this exact command with your chosen sub-command substituted for the placeholder, and relay its
single output line to the user:

```
NOMOR="__NOMO_ROOT__"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" <on|off|status>; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage <on|off|status>; echo "Nomo could not find its installed files - re-run plugin/scripts/opencode-install.sh."; exit 1
```

Substitute only one of the three literal words `on`, `off`, `status` — never pass the user's raw text
through to the shell.

It does not unpair anything, and sessions and approvals keep working.
