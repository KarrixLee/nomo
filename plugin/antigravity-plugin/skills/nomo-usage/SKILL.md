---
name: nomo-usage
description: Turn usage from this computer on or off (whether Nomo sends your AI usage limits from this computer to your iPhone). Run ONLY when the user types /nomo-usage — never on your own.
---

**How to talk to the user.** Nomo users are often not technical. Reply in plain, friendly words,
one next step at a time. Never mention hooks, scripts, file paths, JSON, exit codes or the "watchdog".

**Antigravity may ask before running the command below.** That is expected: tell the user
"Antigravity will ask to run a Nomo command — please choose Allow." Run the command EXACTLY as
written — one line, nothing added before or after it, no `cd`, no extra flags — and never run
anything else. If it fails because a file is missing, tell the user: "Nomo's files seem to be
missing — please run the Nomo installer again: bunx nomo-ai --antigravity" and stop.

## Step 1 — what did the user ask for?

Read the text after `/nomo-usage`, trimmed and lowercased:

- `off` (or "stop") → use `off`
- `on` (or "start") → use `on`
- anything else, or nothing → use `status`

## Step 2 — run it

Run the ONE exact command for your choice:

- `on`:

```
{{nomo-command usage-on}}
```

- `off`:

```
{{nomo-command usage-off}}
```

- `status`:

```
{{nomo-command usage-status}}
```

It only flips a setting on this computer and returns at once.

## Step 3 — reply with exactly one of these

- After `on`, or a status that says ON:
  "✅ Usage from this computer is on. Your iPhone shows your usage limits from here."
- After `off`, or a status that says OFF:
  "⏸️ Usage from this computer is off. Type /nomo-usage on to turn it back on."

This switch is shared by every coding app on this computer that uses Nomo. It does not disconnect the
phone.
