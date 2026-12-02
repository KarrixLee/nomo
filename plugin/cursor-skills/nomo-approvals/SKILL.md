---
name: nomo-approvals
description: Pause or resume Nomo phone approvals on this computer (whether shell commands wait for your iPhone)
disable-model-invocation: true
---

Read the text after `/nomo-approvals`, trimmed and lowercased:

- `off` (or "pause", "stop") → run the **off** command
- `on` (or "resume", "start") → run the **on** command
- anything else, or nothing → run the **status** command

Run the ONE matching command in the terminal, exactly as written (never put the user's own text into it),
and show its single output line verbatim:

- on:

```
NOMOR="__NOMO_ROOT__"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/cc-permission.mjs" on; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" cc-permission on; echo "Nomo could not find its installed files - re-run: bunx nomo-ai --cursor"; exit 1
```

- off:

```
NOMOR="__NOMO_ROOT__"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/cc-permission.mjs" off; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" cc-permission off; echo "Nomo could not find its installed files - re-run: bunx nomo-ai --cursor"; exit 1
```

- status:

```
NOMOR="__NOMO_ROOT__"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/cc-permission.mjs" status; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" cc-permission status; echo "Nomo could not find its installed files - re-run: bunx nomo-ai --cursor"; exit 1
```

It only flips a setting on this computer (no internet) and returns at once. Then say one of:

- on, or a status that says ON → "Phone approvals are on. If you turned on Nomo's phone approvals for
  Cursor, each shell command waits for Allow or Deny on your iPhone."
- off, or a status that says OFF → "Phone approvals are paused. Cursor will ask you on this computer
  instead. Type `/nomo-approvals on` to turn them back on."

The switch is shared by every coding agent on this computer that uses Nomo (Claude Code, Codex and others
too). It does not disconnect the phone. Cursor's phone approvals are off unless they were turned on for
Cursor in a terminal with `bunx nomo-ai --cursor --approvals on` (docs.nomo.gg/sessions/cursor); while they are off, this switch changes nothing in Cursor.
