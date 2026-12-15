---
name: usage
description: Turn usage from this computer on or off (whether Nomo sends your AI usage limits from here to your iPhone)
triggers:
  - user
---

Read the text after `/nomo:usage`, trimmed and lowercased:

- `off` (or "stop") → run the **off** command
- `on` (or "start") → run the **on** command
- anything else, or nothing → run the **status** command

Run the ONE matching command with the exec tool, exactly as written, and show its output verbatim:

- on:

```
/bin/sh -c 'NOMOS="$HOME/.config/cc-status/hook-shim.sh"; for NOMOR in "$HOME"/.local/share/devin/cli/plugins/cache/*nomo*/*/plugin; do [ -x "$NOMOR/scripts/run.sh" ] && [ -f "$NOMOR/dist/usage.mjs" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" on; done; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage on; echo "Nomo could not find its installed files - reinstall: devin plugins install KarrixLee/nomo"; exit 1'
```

- off:

```
/bin/sh -c 'NOMOS="$HOME/.config/cc-status/hook-shim.sh"; for NOMOR in "$HOME"/.local/share/devin/cli/plugins/cache/*nomo*/*/plugin; do [ -x "$NOMOR/scripts/run.sh" ] && [ -f "$NOMOR/dist/usage.mjs" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" off; done; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage off; echo "Nomo could not find its installed files - reinstall: devin plugins install KarrixLee/nomo"; exit 1'
```

- status:

```
/bin/sh -c 'NOMOS="$HOME/.config/cc-status/hook-shim.sh"; for NOMOR in "$HOME"/.local/share/devin/cli/plugins/cache/*nomo*/*/plugin; do [ -x "$NOMOR/scripts/run.sh" ] && [ -f "$NOMOR/dist/usage.mjs" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/usage.mjs" status; done; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" usage status; echo "Nomo could not find its installed files - reinstall: devin plugins install KarrixLee/nomo"; exit 1'
```

It only flips a setting on this computer and returns at once. The switch is shared by every coding agent
on this computer that uses Nomo. It does not disconnect the phone.
