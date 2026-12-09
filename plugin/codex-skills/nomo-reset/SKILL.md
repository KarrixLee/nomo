---
name: nomo-reset
description: Reset stuck Nomo session state — stop the watchdog and clear dead or phantom session rows from the iPhone app WITHOUT unpairing, and send the activity summary (heatmap and streak) now. Use when the user says Nomo sessions are stuck, ghost/phantom sessions won't go away, the Dynamic Island shows a session that ended long ago, or "reset Nomo" — but NOT when they want to disconnect their phone (that's nomo-unpair).
---

## Step 1 — resolve the plugin path

Skills get no `PLUGIN_ROOT`, so find it first. Run this exact command:

```
codex plugin list
```

It is a local, read-only command — no approval needed. In its output, find the row whose **PLUGIN**
column starts with `nomo@` and take that row's **PATH** column value as `<ROOT>`.

## Step 2 — reset

Network calls need sandbox escalation in Codex. **Request escalated/approved permissions up front**
(clearing a phantom row sends a best-effort "session ended" signal to the Nomo relay over HTTPS),
then run this exact command and show its output **verbatim** to the user. It usually returns in a few
seconds, but it can wait up to 30 s for Nomo Desktop or another reset to finish first: if your shell
tool takes a timeout, give it `timeout_ms` of at least 60000 (the default 10 s would kill it), and if
the tool hands control back while it still runs, wait for it to finish instead of running it again:

```
NOMOR="<ROOT>"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -n "$NOMOR" ] && [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/reset.mjs"; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" reset; echo "Nomo could not find its installed files - reinstall the nomo plugin."; exit 1
```

What it does (relay the printed summary):

- Stops the liveness watchdog if one is running (it verifies the pid really is the watchdog before
  killing anything, then removes the pidfile). The watchdog **restarts automatically on the next
  session event** — stopping it is always safe.
- Sweeps the local session records: every record whose process is dead (or that is a provisional
  placeholder) gets an "ended" signal sent to the phone so its row actually clears, then the record
  is deleted. Sessions whose process is still alive are left untouched.
- **Pairing and encryption keys are NOT touched** — the phone stays paired. If the user wants to
  disconnect entirely, that's the **nomo-unpair** skill instead.

It **exits 0** — "No watchdog running" / "No stale sessions to clear" are normal, successful
outcomes, not errors. The one exception: when Nomo Desktop or another reset holds the reset up for 30 s (it prints
"Waiting for … (up to 30 s)…" meanwhile), it prints a line starting "Nothing was reset:" and exits 1
without changing anything. Show that line to the user verbatim and follow it: it says what to quit
or wait for, and to run reset again.
