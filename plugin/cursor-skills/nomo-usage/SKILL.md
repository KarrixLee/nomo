---
name: nomo-usage
description: Turn usage from this computer on or off (whether Nomo sends your AI usage limits from here to your iPhone)
disable-model-invocation: true
---

Read the text after `/nomo-usage`, trimmed and lowercased:

- `off` (or "stop") → run the **off** command
- `on` (or "start") → run the **on** command
- anything else, or nothing → run the **status** command

Run the ONE matching command in the terminal, exactly as written (never put the user's own text into it),
and show its single output line verbatim:

- on:

```
NOMOR="__NOMO_ROOT__"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" on; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage on; echo "Nomo could not find its installed files - re-run: bunx nomo-ai --cursor"; exit 1
```

- off:

```
NOMOR="__NOMO_ROOT__"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" off; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage off; echo "Nomo could not find its installed files - re-run: bunx nomo-ai --cursor"; exit 1
```

- status:

```
NOMOR="__NOMO_ROOT__"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" status; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage status; echo "Nomo could not find its installed files - re-run: bunx nomo-ai --cursor"; exit 1
```

It only flips a setting on this computer and returns at once. The switch is shared by every coding agent
on this computer that uses Nomo. It does not disconnect the phone.
