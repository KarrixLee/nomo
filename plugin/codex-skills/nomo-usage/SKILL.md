---
name: nomo-usage
description: Turn usage from this computer on or off — whether Nomo reads your AI usage limits on this computer and sends them to your phone. Use when the user asks to stop or resume sending usage limits to their phone, or asks whether this computer sends them.
---

Nomo reads your coding agents' usage limits (5-hour and weekly windows) on this computer and sends them to
the Nomo iPhone app, sealed end to end. This skill is the LOCAL switch for it on this computer, shared by
every agent here.

## Step 1 — resolve the plugin path

Skills get no `PLUGIN_ROOT`, so find it first. Run this exact command:

```
codex plugin list
```

It is a local, read-only command — no approval needed. In its output, find the row whose **PLUGIN**
column starts with `nomo@` and take that row's **PATH** column value as `<ROOT>`.

If no `nomo@…` row exists, the plugin isn't installed — tell the user to add the Nomo marketplace and
install the `nomo` plugin, then stop.

## Step 2 — read the text after `$nomo-usage`

Trim whitespace, lowercase it, and pick the matching sub-command. Anything empty or unrecognized →
treat as `status`.

- `off` → stop reading and sending usage from this computer.
- `on` → read and send usage from this computer again.
- `status` (or no argument) → report the current state.

## Step 3 — run it

Run this exact command with your chosen sub-command and relay its single output line to the user:

```
NOMOR="<ROOT>"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -n "$NOMOR" ] && [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" <on|off|status>; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage <on|off|status>; echo "Nomo could not find its installed files - reinstall the nomo plugin."; exit 1
```

It only flips a setting on this computer and returns at once. It does not unpair anything, and sessions
and approvals keep working.
