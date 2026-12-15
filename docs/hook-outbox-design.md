# Hook outbox: hooks stop waiting on the network (NOM-220)

> **Since the M13 switch-over (plugin 2.5.5) the TypeScript engine is gone from the tree.** Every `src/core/…`, `src/entries/…` and `src/qr/…` path below names that engine; read it at `2131024` (the last commit of `feat/2.5.5-rust-engine` before the switch-over) or at the `v2.5.4` tag.

Status: design for owner review. No code yet.
Parent: NOM-218 (plugin 2.5.4). Branch: `feat/2.5.4-hook-outbox`.

## Summary in plain English

Today every status hook uploads its update to the server while the agent waits.
On a slow network that wait hits the 2-second limit, and the update is handed to the background helper anyway.

The change:

- The hook writes its update to a small local file (the **outbox**) and exits.
- The background helper (the **watchdog**, already running) notices the file in about 25 ms and uploads it.
- The helper keeps its network connection open, so each upload is one round trip instead of three or four.
- "Needs you" updates, starts, finishes and session ends are never skipped.
- Plain "still working" updates are merged: if a newer one is waiting, the older one is skipped.
- If the helper is missing or stuck, the hook uploads directly, exactly as today.
- Approval holds (Allow/Deny, questions, plans) still wait for the phone. They must.
- **No server change is needed.** The server already ignores updates older than the one it has.

### Before and after

Hook "time to exit" is what the agent waits for on every tool call. Measured on the owner's Mac (29 Nov), 20 runs each, through the real `run.sh` wrapper and the built `plugin/dist/cc-status.mjs`, against a local fake server.

| Situation | Today (p50 / p90) | With the outbox |
| -- | -- | -- |
| Server answers in 0 ms | 30 / 32 ms | ~29 ms |
| Server answers in 300 ms | 342 / 343 ms | ~29 ms |
| Server slower than 2 s, or offline | 2040 / 2045 ms (timeout) | ~29 ms |
| Owner's real network, 28 Nov (JST) | 322 timeout streaks, each one a 2.0 s stall | no stall; the helper gets 5 s and a warm connection |
| Upload starts after the hook writes the update | at once, on a cold connection | 25 ms p50, 52 ms max (measured), on a warm connection |
| Phone on the same Wi-Fi (LAN) | ~100 ms | unchanged |

"~29 ms" is the hook with every step except the network (free mode, measured: 29 / 31 ms). The outbox write adds well under 1 ms.

**The ticket's "~5 ms" target is not reachable by the outbox alone.** Where the 29 ms goes:

| Part | Cost |
| -- | -- |
| Start Bun | 3 ms |
| Load the 160 KB hook bundle and read config | ~13 ms (16 ms total to the first early exit) |
| `ensureWatchdog` (pidfile, `ps`, hash of the 487 KB helper bundle) | ~4 ms |
| `run.sh` wrapper | ~3 ms |
| Everything else (`ps` forks at ~1.4 ms each, encryption, file writes) | ~6 ms |

Getting to 5 ms is a separate job. See open question 8.

---

## Words used in this document

- **Hook**: a short program the agent (Claude Code, Codex, Cursor, Devin, Antigravity) runs on each event. The agent waits for it to exit.
- **Watchdog** or **helper**: the long-running background process (`src/entries/cc-watchdog.ts`). It already re-sends failed updates.
- **Courier**: the new part of the watchdog that uploads outbox files.
- **Envelope**: the JSON body sent to `POST /v1/cc/event`: `{v:2, sessionId, op, prio, ts, blob, ...}`.
- **Blob**: the encrypted part of the envelope. The server cannot read it.
- **op**: `start`, `update`, `done` (turn finished) or `end` (session closed).
- **prio**: `1` means "needs you" (it buzzes the phone). `0` means everything else.
- **ts**: the time the hook made the update, in milliseconds. The server uses it to order updates.
- **Debt**: a marker on the session file that says "the server is behind, re-send". Today there are two: `updatePending` and `donePending`.
- **Sweep**: the watchdog's loop. It runs every 5 seconds (`POLL_MS`, `cc-watchdog.ts:74`).
- **2xx**: an HTTP answer that means "accepted".
- **Atomic write**: write a temp file, then rename it into place. A reader sees the old file or the new one, never half of one.
- **fs.watch**: asks macOS to tell a process when a folder changes. macOS delivers this through FSEvents.

---

## 1. What happens today (with file:line)

### 1.1 The Claude and Codex hook (`src/core/hook.ts`)

`runHook` (`hook.ts:892`) does, in order:

1. Reads config and the hook JSON (`hook.ts:898`).
2. Writes the phone-interrupt line to stdout if one is pending (`hook.ts:1008-1023`). The comment says the stop "can still lag by the event POST's 2-second timeout".
3. Plans the update: `planOp` gives op, prio and status (`hook.ts:258`, called at `hook.ts:1261`).
4. Builds and encrypts the envelope (`buildEnvelope`, `hook.ts:456`, called at `hook.ts:1319`). `ts` is `Date.now()`.
5. Starts the optional plan full-text upload (`postFullText`, `hook.ts:1328`). It only runs when a Codex plan was cut to fit.
6. Writes the session file **before** any upload (`trackSession`, `hook.ts:1346`). For a `done` it stamps `donePending: true` up front (`hook.ts:624`). For an `end` it deletes the file (`hook.ts:580-588`).
7. Makes sure the watchdog runs (`ensureWatchdog()`, `hook.ts:1387`).
8. Codex only: ends a "provisional" row the watchdog guessed earlier (`reconcileProvisional`, `hook.ts:777`, called at `hook.ts:1399`). This is a second blocking POST with a 2 s limit.
9. Free mode: no upload. A `done` is marked delivered (`hook.ts:1403-1406`).
10. **Uploads the envelope and waits**, with `AbortSignal.timeout(2000)` (`hook.ts:1409-1426`).
11. On a thrown error (timeout, offline): `markUpdatePendingAt` for start/update (`hook.ts:1432`), then `traceSendFailure` once per failure streak (`hook.ts:1433`, function at `hook.ts:748`).
12. On any answer: `applyTierFromResponse` (free-mode marker, `hook.ts:1440`, `shared.ts:271`).
13. On 2xx: write `last-send` (`hook.ts:1444`), reset gone strikes (`hook.ts:1445`), and for a `done` call `markDoneDelivered` (`hook.ts:1449`, function at `hook.ts:713`). **This is the only place a done is confirmed.**
14. On 404 or 410: one "gone" strike. Two in a row delete the local pairing (`hook.ts:1450-1460`).
15. On 409 (pairing still pending on one server location): `markUpdatePendingAt` (`hook.ts:1468`).
16. Waits for the full-text upload in `finally` (`hook.ts:1476`).

Also blocking, rarer:

- `/clear` retires the old session with a blob-less `end` POST, 2 s limit (`retireLineageSession`, `hook.ts:840`).
- The Codex provisional `end` above (`hook.ts:801-806`).

### 1.2 The watchdog's re-send nets (`src/entries/cc-watchdog.ts`)

- It wakes every 5 s (`POLL_MS`). It has no faster way to learn about new debts.
- `correctPendingDone` (`cc-watchdog.ts:2969`) re-sends a `done` that has `donePending`.
  - Waits 4 s after the session file was written, in case the hook's own upload is still running (`PENDING_DONE_GRACE_MS`, `:2921`).
  - Gives each try 5 s (`PENDING_DONE_POST_TIMEOUT_MS`, `:2925`).
  - Tries every sweep 5 times, then on the shared back-off below, never giving up (`PENDING_DONE_FAST_ATTEMPTS`; D79, rust-engine-plan 5.6). Until NOM-246 it gave up after 5 tries.
- `correctPendingUpdate` (`cc-watchdog.ts:3145`) re-sends the session file's current state when it has `updatePending`.
  - Uses `ts = now` on purpose (comment at `:3076-3085`).
  - Shares one back-off clock for slow sends: 5 s, doubling to 60 s (`resendBackoffMs`, `:3101-3130`).
- Both are called from the sweep (`:3887` and `:3979`).
- All watchdog uploads go through `postEvent` (`cc-watchdog.ts:1069`). It sends the header `x-cc-role: watchdog` (`watchdogEventHeaders`, `:1015-1026`).

### 1.3 How the hook starts the watchdog (`src/core/shared.ts`)

- `ensureWatchdog` (`shared.ts:2033`) reads `watchdog.pid`, checks the pid is alive, runs `ps` to prove it is our watchdog, and hashes the helper bundle.
- It returns `true` only when a live watchdog of an acceptable build is confirmed.
- Otherwise it spawns a fresh one (detached) and returns `false`.
- It already runs on every hook today. Measured cost: ~4 ms.

### 1.4 LAN delivery to the phone

- **The hook never sends LAN frames.** The watchdog does.
- The watchdog's LAN listener serves the phone from the session files (`src/core/lan-frames.ts`).
- It notices file changes with `fs.watch` on the sessions folder, 100 ms debounce (`lan-frames.ts:71`, `:400`), and the 5 s sweep repairs anything missed.
- The design note at `lan-frames.ts:408-428` already rejected a hook-to-watchdog socket: "a hook that blocks on a wedged daemon delays the user's agent".
- Because the hook writes the session file (step 6) before it uploads, LAN timing does not depend on the upload at all.

### 1.5 The other producers

| Producer | Code | Uploads how | Does the agent wait? |
| -- | -- | -- | -- |
| Claude | `hook.ts` via `cc-status.ts` | inline, 2 s | **Yes**, every hook |
| Codex | `hook.ts` via `codex-status.ts` | inline, 2 s | **Yes**, every hook |
| Cursor | `core/cursor.ts:413` via `postOcEvent` | inline, 2 s | **Yes** on prompt and stop (comment at `cursor.ts:17-24`) |
| Devin | `core/devin.ts:290` via `postOcEvent` | inline, 2 s | **Yes** on prompt (comment at `devin.ts:22`) |
| Antigravity | `core/antigravity.ts:368` via `postOcEvent` | inline, 2 s | No: the wrapper returns after one line. The process still runs up to 4 s (`antigravity-status.ts`) |
| OpenCode | `opencode/plugin.ts:246` via `postOcEvent` | in-process send chain | No: resident plugin, sends are not awaited by the event stream |
| Codex notify backstop | `entries/codex-notify.ts:210` | inline, 2 s | No: Codex runs `notify` fire-and-forget |

`postOcEvent` (`opencode/state.ts:686`) does **not** mark `updatePending` on failure, and does not count gone strikes. So a failed Cursor, Devin or Antigravity update is simply lost today.

### 1.6 Holds that must stay blocking

- Claude `PermissionRequest`: `runPermissionHook` (`core/permission.ts:1966`). It talks to `/v1/cc/decision`, not `/v1/cc/event`.
  - When approvals are paused or the pairing is free, it calls `runHook` instead (`permission.ts:1999`). That path will use the outbox automatically.
- Claude `AskUserQuestion` and `ExitPlanMode`: the `PreToolUse` status hook only sends a prio-1 "needs you" update (`hook.ts:188`, `:267-274`). It does not hold. The hold is the `PermissionRequest`. So this update goes through the outbox, at the front of the line.
- Codex permission and question holds: `entries/codex-permission.ts` (same shared hold).
- Devin: `core/devin-approval.ts` (delegates to `runDevinHook` when not holding, `:388`).
- Antigravity: `core/antigravity-approval.ts`.
- None of the holds posts a `/v1/cc/event` update itself before holding. The hold's own card is posted to `/v1/cc/decision`.

### 1.7 What the trace log says (owner's Mac)

From `~/.config/cc-status/session-trace.log` (it keeps only the newest 256 KB: 27 Nov 15:04 UTC to 29 Nov 09:57 UTC):

- `post-failed` streak openers: **322 on 28 Nov (JST)**, 16 so far on 29 Nov. Every one is a 2.0 s timeout.
  - By event: PostToolUse 145, PreToolUse 131, UserPromptSubmit 43, Stop 8, other 6.
  - A streak is logged once, so the real number of 2 s stalls is higher.
- Watchdog `pending-update` re-sends: 248, **all delivered (HTTP 200)** with a 5 s budget.
  - Upload time: p50 676 ms, p90 2150 ms, max 3665 ms.
  - **17.7% took longer than 2 s.** Under the hook's 2 s limit those would have failed too.
- Watchdog `pending-done` re-sends: 10, all delivered. p50 641 ms, p90 2141 ms.
- From a hook's failure to the watchdog's successful re-send: p50 5.3 s. The 5 s sweep is the floor.

What this means:

- The network is slow, not down. A 5 s budget delivers everything.
- The 2 s budget exists only because the agent is waiting. Move the wait out of the hook and the budget can grow.

---

## 2. The design

### 2.1 Outbox format and location (question 1)

- Folder: `~/.config/cc-status/outbox/` (follows `NOMO_CC_DIR`, like everything else). Mode `0700`.
- **One file per update.** Not one file per session.
  - Why: two hooks of the same session can run at the same time (parallel tools). One file per update means no hook ever reads and rewrites another hook's file. No locks.
  - The helper does the merging when it reads the folder.
- File name: `<writtenAt, 13 digits>-<hook pid>-<n>.json`.
  - `n` is a counter inside one process, for the rare process that writes two (the `/clear` retire plus the new update).
- Written with the existing `atomicWrite(path, data, 0o600)` (`shared.ts:2419`). Its temp file ends in `.tmp`, so the helper ignores it.
- It must **not** live in `sessions/`. Many readers parse every `.json` there as a session file.

File contents:

```json
{
  "v": 1,
  "sessionId": "5efbd417-…",
  "op": "update",
  "prio": 1,
  "pairingId": "…",
  "agent": "claude",
  "event": "PreToolUse",
  "version": "2.5.4",
  "writtenAt": 1795946246113,
  "body": { "v": 2, "sessionId": "5efbd417-…", "op": "update", "prio": 1, "ts": 1795946246111, "blob": "…" }
}
```

- `body` is the exact envelope the hook would have uploaded. The helper sends it byte for byte.
- `pairingId` is the pairing the blob was encrypted under. A frame from an old pairing is never sent under a new one.
- `version` is sent as `x-cc-version`.
- `event` is only for the trace.
- No secret is stored. The helper reads `pcSecret` from `config.json` when it sends.
- Size: at most ~3.5 KB (the blob is capped at 3072 characters by the server).

How each kind of update is treated:

| Update | Can it be skipped? | Why |
| -- | -- | -- |
| prio 1 "needs you" (`update`, prio 1) | **Never** | Its arrival is what buzzes the phone. A newer "working" update can arrive while a prompt is still open (parallel tools), so skipping it could lose the alert. |
| `start` | **Never** | Only a `start` can revive a session the server has marked ended. |
| `done` | **Never** | It drives "Task finished" and the turn's history. |
| `end` | **Never** | It is the only report that the session closed. |
| prio 0 `update` ("still working") | **Yes**, when a newer update of the same session is already waiting | Each update carries the whole session state, so the newest one says everything. |

### 2.2 Ordering (question 2)

**The sequence number already exists. It is `ts`.**

- The server orders every update of a session by `ts` (`isStaleCCEvent`, `server/src/cc.ts:245`):
  - a non-final update with `ts <=` the stored one is dropped;
  - a `done` or `end` is dropped only when strictly older.
- The hook sets `ts` when it builds the envelope. The courier never changes it.
- So an update that arrives late, or twice, is harmless. That is exactly what the ticket asks the server to do.
- **No server change is needed.** No new field. Old and new plugins and servers all keep working, because the wire bytes do not change.

One gap, which exists today too: if the Mac's clock jumps **backwards**, new updates carry a smaller `ts` and the server drops them until the clock catches up.

Proposed fix, plugin only (open question 4):

- Add an append-last field `lastEnvTs` to the session file.
- The hook stamps `ts = max(Date.now(), record.lastEnvTs + 1)` and writes `lastEnvTs` with the session file.
- Who increments it: the hook, once per update. Where it lives: the session file.
- Crash safety: the session file is written atomically, before the outbox file. A hook that dies before that write leaves no outbox file either. There is no separate counter file to corrupt.
- Two hooks of the same session at the same moment may get the same `ts`. The server already handles equal `ts` (it is the same as two hooks in the same millisecond today).

The courier sorts each session's files by `body.ts`, not by file name. File names use the raw clock, so they can be out of order after a clock jump.

### 2.3 Sending rules inside the courier

Per session:

1. Send oldest first, by `body.ts`.
2. **Merge**: a waiting prio 0 `update` is deleted unsent when a newer update of the same session is waiting or on its way.
3. **One at a time**: at most one update per session is on its way.
4. **One exception**: an important update (prio 1, `start`, `done`, `end`) does not wait behind a prio 0 `update` that is already on its way. It goes at once.
   - This is safe. The important update is newer. If the older one lands after it, the server drops the older one.
5. Nothing ever overtakes an important update that is on its way. Otherwise the server could drop it as older, and the buzz or the finish would be lost.

Across sessions:

- Sessions are independent. Each has its own line.
- On each wake-up the courier starts sessions whose next update is important first.
- No global limit. A Mac rarely has more than ten live sessions.

Example (slow network, one session): PostToolUse(working) is on its way. PreToolUse(working) and PostToolUse(working) arrive. Then AskUserQuestion(needs you) arrives.

- The two waiting "working" updates are merged away.
- The "needs you" update leaves at once, without waiting.
- The server receives at most three uploads instead of four, and the phone buzzes as early as possible.

### 2.4 How the helper notices new files (question 3)

**Choice: `fs.watch` on the outbox folder, with the 5 s sweep as the safety net.**

- The courier calls `fs.watch(outboxDir)`. On any event it schedules one folder read on the next tick (several events from one write collapse into one read).
- Every sweep (5 s) also reads the folder. That repairs anything `fs.watch` missed.
- On start-up the courier reads the folder once, so files left by a previous helper are sent.
- If the watcher dies (folder deleted and re-made), the sweep re-creates it.

Measured on the owner's Mac (29 Nov, Bun, two processes, atomic rename, 400 files with 0-30 ms gaps, run twice):

| Way to notice | p50 | p90 | max | Missed |
| -- | -- | -- | -- | -- |
| `fs.watch` on the folder | 24-26 ms | 47 ms | 52 ms | 0 of 800 |
| `fs.watch` on one file the hook appends to | 8 ms | 21 ms | 47 ms | (events merged) |
| Unix socket "doorbell" (hook connects and writes one line) | <1 ms | <1 ms | 1 ms | 0 of 300 |

Target: an important update **starts uploading within 60 ms (p99) of the hook writing it**, so within about 90 ms of the hook firing.

Why `fs.watch` and not the socket:

- It adds nothing to the hook. The hook already writes a file.
- It is the same pattern the same daemon already uses for LAN (`lan-frames.ts:408-428`), for the same reasons.
- A socket adds a connect to every hook, a socket file to clean up, and a new way for a hook to hang on a stuck daemon.
- The 25 ms is small next to what the warm connection saves. A fresh process today pays DNS, TCP and TLS before its request: roughly two extra round trips. The trace shows round trips of hundreds of milliseconds on this network.
- If the stats (section 2.11) show the wait matters, the socket is a contained follow-up. See open question 2.

CPU and battery:

- `fs.watch` has no timer. macOS wakes the helper only when a file appears.
- No new polling. The 5 s sweep already exists.
- Per update the helper does one folder read, one small file read, one upload. Well under 1 ms of CPU.
- It removes work: each hook today does its own TLS handshake. The helper does one and keeps it.
- No new dependency. Memory change is negligible (relevant to NOM-218 part 3).

### 2.5 When the hook sends directly instead (question 4)

The hook writes to the outbox only when **all** of these are true. Otherwise it uploads directly, exactly as today (2 s limit, same bookkeeping).

1. The kill switch is off (section 2.8). One `stat`.
2. `ensureWatchdog` **confirmed** a live helper. It already runs; we use its answer instead of ignoring it.
   - A helper it just spawned does not count. The first hook after the helper's 30-minute idle exit uploads directly. That is one blocking upload per idle period.
3. That helper can drain the outbox: its pidfile version is 2.5.4 or newer.
   - This needs `ensureWatchdog` to also return the holder's version (a small change).
   - An unreadable version means "no".
   - An older 2.5.4 dev build of the helper has a different build stamp, so `ensureWatchdog` already replaces it.
4. The outbox is not stuck: no file in it is older than **15 s**. One `readdir`; the age comes from the file name, no `stat` needed.
   - 15 s is longer than the slowest normal case: a file can wait up to 5 s behind another upload, then take up to 5 s itself.
   - This is the safety net for a bug in the new code, or a helper whose event loop is stuck.
   - A file "from the future" (clock went backwards) does not count as stuck.
   - The first stuck detection in a streak writes one `outbox-stuck` trace line.
5. The folder has fewer than 200 files (a hard cap).
6. The outbox write succeeds. A full disk or a permission error makes it fail, and the hook uploads directly.

Extra cost for the hook: one `stat`, one `readdir`, one small atomic write. Well under 1 ms. The `ensureWatchdog` check is already paid today.

When the hook falls back while old files are still waiting, the server's `ts` rule keeps the newest state either way.

### 2.6 Where each piece of bookkeeping moves (question 5)

Move steps 10 to 15 of the hook (section 1.1) **verbatim** into one shared function, `deliverHookFrame(config, frame, timeoutMs)`, in a new `src/core/outbox.ts`.

- The courier calls it with a 5 s limit (the same value as `PENDING_UPDATE_POST_TIMEOUT_MS`).
- The hook's direct path calls it with 2 s, as today.
- One copy of the rules, two callers.

| Bookkeeping | Today | New home | Change |
| -- | -- | -- | -- |
| Headers | hook | `deliverHookFrame` | **No `x-cc-role` header.** See the warning below. |
| Free mode | hook, before upload | hook (no file written) **and** `deliverHookFrame` (a file written just before the flip is treated as delivered, as `postEvent` does) | none |
| `applyTierFromResponse` | hook | `deliverHookFrame` | none |
| `last-send` on 2xx | hook | `deliverHookFrame` | none |
| `resetGoneStrikes` on 2xx and on non-gone answers | hook | `deliverHookFrame` | none |
| `markDoneDelivered` on 2xx of a `done` | hook (the only place) | `deliverHookFrame` (still the only place for hook dones) | none |
| Gone strikes on 404/410, teardown at 2 | hook | `deliverHookFrame` | after a teardown the courier deletes all outbox files |
| 409 → `markUpdatePendingAt` | hook | `deliverHookFrame` | none |
| Timeout or network error → `markUpdatePendingAt` + `traceSendFailure` | hook | `deliverHookFrame` | trace line gains `by: "courier"` or `"hook"` and `queuedMs` |

**Warning: the courier must not reuse `postEvent`.** The server treats `x-cc-role: watchdog` as bookkeeping, not as a real event:

- it keeps the old `lastTs` instead of advancing it (`server/src/cc.ts:3283`);
- it refuses a watchdog `done` while an approval card is open, but accepts a hook `done` and settles the card (`cc.ts:2543`, `:3054`, `:3175`);
- it hands queued phone commands only to the watchdog (`cc.ts:2877`).

So a hook update relayed with the watchdog header would break finishing during a hold, and the history clocks. The courier sends exactly the hook's headers.

Failures and the existing nets (the ticket: "don't add a second retry system"):

- The courier tries each file **once**. Then it deletes the file.
- A failed `start` or `update` (prio 0 or 1) becomes `updatePending`, exactly as a failed hook does today. `correctPendingUpdate` then re-sends on the next sweep.
- A failed `done` keeps its `donePending`. `correctPendingDone` re-sends it. When the start failed too, the server has no row for the session and drops that watchdog `done` as a restatement; the shared done poster then sends a watchdog `start` first and the `done` again (D78, rust-engine-plan 5.6), for every net's done.
- A failed `end` has no net today: the session file is already gone. See open question 5.
- A file the courier deletes unsent (merged, too old, wrong pairing) is also handed to `markUpdatePendingAt`. That function only marks the session if the session file still holds that exact blob, so it never marks a newer state.

Stop the existing nets from racing the courier:

- `correctPendingDone` and `correctPendingUpdate` skip a session while the courier still has a file for it (waiting or on its way).
- This is an in-memory check: the courier and the nets live in the same process.
- `correctPendingDone` returns `"pending"` in that case, so it keeps owning the session and the idle-retire net stays off it (same reason as its hold gate, `cc-watchdog.ts:2992-2999`).

The courier also:

- reads `config.json` before each batch (a tiny read), so a re-pair or unpair takes effect at once;
- deletes, unsent, any file whose `pairingId` is not the current one (the existing reseal net re-sends the current state under the new key);
- deletes all files when the Mac is unpaired;
- stops when the watchdog loses ownership (`enforceWatchdogOwnership`, `cc-watchdog.ts:4502`), so two couriers never run for long;
- keeps the watchdog alive while files are waiting (it must not take the 30-minute idle exit with work left).

### 2.7 LAN delivery (question 6)

- Unchanged. The hook still writes the session file before anything else network-related, and the LAN feed reads the session file.
- LAN stays at ~100 ms (the existing debounce).
- The phone interrupt also gets faster: the stdout line is written first, and the hook no longer waits up to 2 s after it before exiting.
- The sealed LAN address hint rides only on watchdog uploads (`cc-watchdog.ts:1081`) and has its own "due" beat. Hook uploads never carried it, so nothing changes there.
- Optional later: the courier could poke the LAN feed right away instead of waiting for its 100 ms debounce. Not needed to stay "at least as fast as today".

### 2.8 Kill switch (question 8)

- A zero-byte file: `~/.config/cc-status/no-outbox`. Same pattern as the existing `no-hold` file (`shared.ts:197`).
- When present, hooks upload directly, exactly as today.
- The courier keeps draining any files already waiting, so turning the switch on never strands an update.
- Also an environment variable for tests and dev: `NOMO_OUTBOX=0` (off) and `NOMO_OUTBOX=force` (treat the helper as confirmed, for the integration test).
- `/nomo-cc:status` gains one line: `Outbox: on, 0 waiting` (or `off (no-outbox file)`, or `on, 3 waiting, oldest 12 s`).

### 2.9 Every producer (question 7)

| Producer | New behaviour | Still blocking |
| -- | -- | -- |
| Claude status hook | outbox | interrupt stdout line (no network) |
| Claude `PermissionRequest` | unchanged hold | **yes** |
| Claude `AskUserQuestion` / `ExitPlanMode` `PreToolUse` | prio 1 update through the outbox, front of the line | the hold is `PermissionRequest` |
| Claude `/clear` retire (`retireLineageSession`) | blob-less `end` through the outbox; the local file is still deleted at once | no |
| Codex status hook | outbox | interrupt is not a hook flag for Codex |
| Codex provisional `end` (`reconcileProvisional`) | the hook stops posting it; the watchdog's existing `reconcileProvisionalsSweep` already ends it within one sweep (~5 s). Trade-off: the phone may show the guessed row and the real row together for up to 5 s, once per Codex session | no |
| Codex permission / question holds | unchanged | **yes** |
| Cursor | outbox (replaces `postOcEvent` in `cursor.ts:413`) | no |
| Devin status | outbox (`devin.ts:290`) | interrupt stdout line |
| Devin `devin-approve` holds | unchanged | **yes** |
| Antigravity status | outbox (`antigravity.ts:368`) | reply / terminate stdout line |
| Antigravity `antigravity-approve` holds | unchanged | **yes** |
| OpenCode resident plugin | unchanged: already non-blocking, and its state machine needs the delivered answer | n/a |
| Codex `notify` backstop | unchanged: Codex does not wait for it | n/a |
| Plan full-text upload (`postFullText`) | unchanged in v1: rare (a cut Codex plan); still awaited by the hook | yes, only on that event |
| Pairing flush, `reset`, `unpair` | unchanged: user commands, not hooks | n/a |
| A hold's withdraw after a terminal answer (`local-answer`, 2.5.8) | a resolve frame first, then the hook waits up to 300 ms for the courier to claim it (see below) | no |

**Resolve frames (2.5.8, `engine/src/outbox/resolve.rs`).** Claude Code on Windows kills the permission hook right
after a terminal No, before its own `POST /v1/cc/decision/resolve` lands. So the first thing a hold does on a
terminal answer is write `{"v":2,"kind":"resolve","requestId","pairingId","version","writtenAt"}` into `outbox/`
(same name, mode and atomic write as a frame). The courier claims it by deleting it and sends the hook's own
resolve (its version, the pairing's auth) on the warm connection, tracing `outbox-resolve`; `outbox-stats` counts
them as `resolves`. The hook gives a live, resolve-capable helper up to 300 ms, looking every 15 ms, then takes the
file back (deletes it) if it is still there and resolves directly; a file already gone is the courier's (`withdraw` `skipped:
"courier"`). Deleting is the claim on both sides, so one resolve goes out in the normal case: two at once could both find
the worker's record pending and push the phone twice. `v` 2 keeps a courier that predates it from touching the
file. With no helper the hook takes the frame back at once (a `no-helper` fallback line). A failed courier
resolve is not retried: a killed hook's `.hold` marker sends the helper's hold prune after it, and the worker's
30 s poll-liveness expiry is the last net. A resolve frame older than 30 s goes unsent (`expired`). A frame the
courier will not send (unpaired, another pairing) is never deleted while its hook may still take it back (10 s,
past the longest grace), so to the hook "gone" always means "sent"; the teardown's drop-all skips them too. At
most 8 resolves are on their way at once. The hold prune asks the courier first: it leaves the marker of a card
the courier is resolving for the next sweep, and clears the marker of one the worker answered for the courier
in the last minute without a second POST. "One resolve" holds in the normal case: on a file system without
POSIX delete (a Windows scanner holding the file), the hook cannot tell a claim from a lock and resolves too,
which the worker absorbs. **Any change to a resolve frame's fields needs a new `v` or `kind`**: a courier
leaves a format it does not know alone, which is what lets the hook read "gone" as "sent".

Side effect: Cursor, Devin and Antigravity gain the `updatePending` debt and gone-strike handling they lack today, because they now go through `deliverHookFrame`.

One small shared entry point for all of them, in `core/outbox.ts`:

```ts
// Writes the frame to the outbox when the helper can take it; otherwise delivers it directly.
sendHookFrame(config, envelope, meta: { agent, event }, deps?): Promise<void>
```

Producers pass the same test seams they pass today (`deps.post` becomes `deps.send`).

### 2.10 Failure modes (question 9)

| What goes wrong | What happens | Result |
| -- | -- | -- |
| Helper crashes mid-upload | The file is deleted only after an attempt ends, so it is still there. The next helper reads the folder on start-up and sends it again. | Sent at least once. A duplicate is harmless (the server drops equal-or-older `ts`; a repeated `done` is a restatement). |
| Helper crashes, no new helper yet | The next hook's `ensureWatchdog` spawns one and, because nothing was confirmed, that hook uploads directly. | No stall beyond today's. |
| Two helpers at once | The pidfile lock normally prevents it. If it happens, both may send a file. | Duplicates only; harmless as above. No claim protocol needed. |
| Helper alive but stuck | Files age past 15 s. Hooks see that and upload directly. | Degrades to today's behaviour. |
| `fs.watch` misses an event | The 5 s sweep reads the folder. The next hook's stuck check is the second net. | Delay up to 5 s for that file. Measured misses: 0 of 800. |
| Disk full | The outbox write fails. The hook uploads directly. | Today's behaviour. |
| Clock jumps backwards | With `lastEnvTs` (section 2.2), `ts` keeps rising. Files are sorted by `ts`, not by name. A "future" file name never counts as stuck. | Correct order. (Without the fix: frames are dropped until the clock catches up, as today.) |
| Clock jumps forwards | Files look old, so a few hooks may upload directly for up to 15 s. A `ts` more than 24 h ahead is refused by the server (`cc.ts:180`), as today. | Harmless. |
| Mac sleeps with files waiting | macOS delivers the folder event on wake, or the sweep finds the files. A failed first try becomes a debt with back-off. | Same as today, minus the 2 s stalls. |
| Hook killed mid-write | The write is atomic. At worst a `.tmp` file is left. The courier ignores `.tmp` files and deletes ones older than 60 s. | Nothing half-written is ever sent. |
| Hook killed after the session file but before the outbox file | The update is not queued. The session file is current, so the LAN feed is right; the next hook or heartbeat updates the server. A `done` keeps `donePending`. | Same as a hook killed mid-upload today. |
| Re-pair while files wait | Files carry `pairingId`. Mismatches are deleted unsent. The reseal net sends the current state under the new key. | No undecryptable rows. |
| Server says the pairing is gone | Shared strike counter; teardown at 2; the courier deletes all files. | Same rule as today. |
| Free mode flips while files wait | `deliverHookFrame` sees free mode and treats the file as delivered (a `done` is settled). | Nothing leaves the Mac, as today. |
| Outbox left by an older plugin version | None exists: the outbox is new in 2.5.4. | n/a |
| Downgrade to 2.5.3, then upgrade again | 2.5.3 ignores the folder. On upgrade the courier deletes files older than 10 minutes unsent (handing them to the debt check) and sends the rest. | No stale state is replayed. |
| A future outbox format (`v: 2`) | The courier only handles versions it knows and leaves others alone. Unknown files older than 24 h are deleted. The newest build always owns the helper (`ensureWatchdog` rule). | Bounded, no wrong sends. |
| Courier bug drops a file | A dropped `done` still has `donePending`; a dropped update is caught by the next hook, the 5-min heartbeat, or the waiting heartbeat for a "needs you" row (`WAITING_HEARTBEAT_AFTER_MS`, `cc-watchdog.ts:3618`). | Self-heals. The kill switch turns the outbox off. |

### 2.11 What gets measured

- One trace line `outbox-stats` every 10 minutes while there was traffic (not per update: the trace file is only 256 KB):
  - files written, sent, merged, failed, deleted unsent;
  - wait from write to upload start: p50, p90, max;
  - upload time: p50, p90;
  - direct-upload fallbacks, by reason (`switch`, `no-helper`, `old-helper`, `stuck`, `write-failed`).
- `post-failed` lines keep their name and gain `by` and `queuedMs`.
- The baseline script (section 4) becomes `tools/bench-hook.ts`, so before and after are measured the same way.

---

## 3. Test plan (question 10)

All with `bun test`. Every test uses a temp `NOMO_CC_DIR`. None touches `~/.config/cc-status`.

### 3.1 Unit tests

`core/outbox.ts`, the planner (a pure function: files and in-flight set in, "send" and "delete" lists out):

- prio 0 update followed by a newer update of the same session: the older is deleted.
- prio 1, `start`, `done`, `end`: never deleted by a newer update.
- Order inside a session follows `body.ts`, even when file names disagree (clock jump).
- An important update starts while a prio 0 update is on its way.
- Nothing starts while an important update is on its way.
- Sessions with an important next update come first.
- Wrong `pairingId`: deleted unsent. Unpaired: everything deleted.
- Older than 10 minutes: deleted unsent and handed to the debt check.
- `.tmp` files ignored; old ones cleaned.
- Unknown `v`: left alone.

`deliverHookFrame` (with a fake `fetch`):

- 2xx: `last-send` written, strikes reset, `markDoneDelivered` for a `done`, free-mode marker cleared.
- 404, then 404: teardown on the second.
- 409: `updatePending` set.
- Timeout: `updatePending` set and one `post-failed` line per streak.
- 403 "entitlement suspended": free mode marked.
- Free mode: no `fetch` at all; a `done` is settled.
- **Headers: no `x-cc-role`.** This test guards the biggest risk.
- The body sent equals the file's `body`, byte for byte.

Hook routing (`sendHookFrame`):

- Kill switch on: direct upload, no file.
- Helper not confirmed / version too old / unreadable: direct upload.
- A file older than 15 s present: direct upload, one `outbox-stuck` line.
- Outbox write throws: direct upload.
- Happy path: one file written (0600), **no `fetch` call**.
- Phone interrupt: the stdout line is still printed before exit.

Watchdog gating:

- `correctPendingDone` and `correctPendingUpdate` do nothing while the courier owns the session, and resume after.

Monotonic `ts`:

- With `lastEnvTs` in the future (clock went back), the new `ts` is `lastEnvTs + 1`.

### 3.2 Integration test

Real hook entries as child processes, a real courier in the test process, a fake server.

- The fake server implements the real ordering rule (the four lines of `isStaleCCEvent`) and keeps the final stored state per session.
- It can be told to delay, to fail with 503, or to time out.
- Hooks run with `NOMO_CC_DIR=<temp>` and `NOMO_OUTBOX=force`.

Scenarios and checks:

1. **Order**: SessionStart, UserPromptSubmit, 5 × (PreToolUse, PostToolUse), Stop, SessionEnd. The server's final state is the `end`. `start` arrives first. `done` arrives before `end`.
2. **Merging**: same sequence with a 500 ms server delay. The plain updates collapse to a few uploads (assert fewer than 6). The final state is still correct.
3. **Never skipped**: an AskUserQuestion PreToolUse (prio 1) in the middle always reaches the server, and it leaves within 100 ms of being written even while a slow prio 0 upload is on its way.
4. **Fallback**: no courier running (and no `force`): hooks upload directly and still exit under 2.1 s with a 2.5 s server delay. A file older than 15 s also causes direct upload.
5. **Failures go to the old nets**: server returns 503. The session file gets `updatePending` (update) or keeps `donePending` (done). Then the server recovers and calling `correctPendingUpdate` / `correctPendingDone` delivers.
6. **Hook speed**: with a 2.5 s server delay, every hook exits in under 60 ms.
7. **Headers**: the fake server records that no request carried `x-cc-role`.

### 3.3 Phone test cases (Linear)

To be written as Linear test cases and run by the owner. Per the house rule, ask before any phone test.

Set-up: throttle the Mac with Network Link Conditioner ("Very Bad Network" or "3G").

1. **Approval first on bad Wi-Fi**: start a turn with many tool calls, then trigger a permission prompt. The Allow/Deny card appears on the phone promptly. The terminal shows no 2 s pauses between tools.
2. **Question on bad Wi-Fi**: trigger AskUserQuestion. The phone buzzes. Answer at the terminal. The row goes back to working.
3. **Session ends on bad Wi-Fi**: let a turn finish: the row shows done and "Task finished" arrives. Then `/exit`: the row retires.
4. **Offline and back**: Wi-Fi off for 60 s mid-turn, keep working, Wi-Fi on. The phone catches up to the newest state within about 10 s. The finish arrives.
5. **Kill switch**: `touch ~/.config/cc-status/no-outbox`. Hooks behave as before (slow on bad Wi-Fi). Remove the file: fast again.
6. **Helper killed mid-turn**: kill the watchdog pid. The next hook restarts it. Nothing is lost.
7. **LAN on**: phone on the same Wi-Fi with the LAN fast path. Updates still appear in about 100 ms.
8. **Other agents**: one turn each in Codex, Cursor, Devin and Antigravity. The row appears, and the finish arrives.

---

## 4. Baseline measurement (how the numbers above were made)

Script: `/private/tmp/claude-501/-Users-karrix-api-status/5efbd417-01d3-41e8-a1d1-ded84d1da92a/scratchpad/outbox-baseline/harness.ts` (scratch; to become `tools/bench-hook.ts`).

Sandbox, so nothing real is touched and no real server is contacted:

- `HOME` and `NOMO_CC_DIR` point at a scratch folder with a fake `config.json` whose `url` is a local `Bun.serve` server that waits 0, 300 or 2500 ms.
- `NOMO_RUNTIME=/usr/bin/true`, so any watchdog spawn does nothing.
- A fake process named `fake-cc-watchdog.mjs` holds the scratch pidfile, stamped with the real version and build, so `ensureWatchdog` takes its normal "already running" path (pidfile, `ps`, hash).
- A session file is created first (SessionStart, UserPromptSubmit), so the timed hooks see the normal steady state.

Results (ms, 20 runs; 12 for the 2500 ms rows):

| Run | p50 | p90 | max |
| -- | -- | -- | -- |
| bare `bun -e ''` | 3 | 4 | 4 |
| PreToolUse, server 0 ms | 30 | 32 | 32 |
| PostToolUse, server 0 ms | 30 | 31 | 34 |
| PreToolUse, server 300 ms | 342 | 343 | 344 |
| PostToolUse, server 300 ms | 340 | 343 | 344 |
| PreToolUse, server 2500 ms | 2040 | 2042 | 2042 |
| PostToolUse, server 2500 ms | 2040 | 2045 | 2060 |
| PreToolUse, free mode (no network) | 29 | 31 | 33 |
| PostToolUse, free mode (no network) | 29 | 30 | 31 |
| free mode, `ensureWatchdog` skipped | 25 | 26 | 26 |
| free mode, `bun` direct (no `run.sh`) | 26 | 27 | 31 |
| bundle start, load, config read, early exit | 16 | | |

Trace numbers: section 1.7. The trace script is `trace-summary.ts` and `jst.ts` in the same scratch folder. The `fs.watch` numbers come from `watch-bench.ts` and `bell-bench.ts` there.

---

## 5. Rollout (question 11)

1. Build behind the `no-outbox` switch.
2. Before: the harness numbers above, plus the trace (322 stalls on 28 Nov).
3. Owner dogfoods for two days with the outbox on. Read the `outbox-stats` lines.
4. Pass bar:
   - hook exit stays near 29 ms with a 2.5 s server delay (harness);
   - no `post-failed` from hooks;
   - courier write-to-upload wait p90 under 60 ms;
   - courier upload failures far below today's stalls (the 5 s budget delivered 248 of 248 re-sends);
   - phone test cases 1 to 8 pass.
5. Ship in 2.5.4 with the outbox on by default and the switch documented (open question 3).
6. After: re-run the harness and compare `post-failed` per day.

Build order, for whoever builds it:

1. `core/outbox.ts`: frame write, planner, `deliverHookFrame` (moved verbatim from `hook.ts:1408-1469`), `sendHookFrame`.
2. `hook.ts`: call `sendHookFrame`; `retireLineageSession` enqueues; stop posting the provisional `end`.
3. `ensureWatchdog` returns the confirmed holder's version.
4. Courier in `cc-watchdog.ts` `run()`: watcher, start-up read, per-sweep read, ownership stop, idle-exit guard, stats.
5. Gate `correctPendingDone` / `correctPendingUpdate` on "courier owns this session".
6. Cursor, Devin, Antigravity call `sendHookFrame`.
7. `lastEnvTs` (if approved), status line, tests, bench script.

---

## 6. The three biggest risks

1. **Sending hook updates as the watchdog.** The server treats `x-cc-role: watchdog` as bookkeeping. Reusing `postEvent` would silently break finishing while an approval card is open, and the history clocks. Guard: a separate `deliverHookFrame` with the hook's headers, and a test that fails if the header appears.
2. **A stuck or buggy courier strands updates.** The hook exits trusting the helper. Guards: the hook's 15 s stuck check (falls back to direct), the 5 s sweep read, the existing debts for `done` and failed updates, `outbox-stats`, and the kill switch.
3. **Losing an important update to ordering.** A "needs you" or `done` overtaken by a newer update is dropped by the server as older, so the buzz or the finish never shows. The existing nets could also double-send while the courier still owns a session. Guards: the "nothing overtakes an important update" rule, the in-memory "courier owns" gate, and the integration test with a fake server that applies the real ordering rule.

---

## 7. Open questions for the owner

1. **Skip an outdated "needs you" update?** If a newer update of the same session is already waiting, should the older prio 1 still be sent?
   - Recommendation: **yes, always send it.** It costs one extra upload. Its arrival is what buzzes the phone, and with parallel tools a newer "working" update can arrive while the prompt is still open.
2. **`fs.watch` (~25 ms) or a socket doorbell (<1 ms)?**
   - Recommendation: **`fs.watch` now.** No hook cost and no new way to hang. Switch to a socket only if `outbox-stats` shows the write-to-upload wait p90 above 60 ms.
3. **On by default in 2.5.4?**
   - Recommendation: **on**, after two days of dogfood that meet the pass bar in section 5. Keep the `no-outbox` switch.
4. **Fix the backwards-clock gap now (`lastEnvTs`)?** It exists today too.
   - Recommendation: **yes.** About ten lines, one append-last field, plugin only.
5. **Retry a failed `end`?** Today a failed `end` is lost. The dead-pid reap later sends a blob-less `end` (which deletes the row instead of keeping it as history), and the server evicts after an hour.
   - Recommendation: **keep the `end` file on failure and retry it on the existing shared back-off clock, for at most 1 hour.** It is the only update with no existing net. Or keep today's behaviour if you want zero new retry logic.
6. **Give Cursor, Devin and Antigravity the debt handling they lack?** It comes free with `deliverHookFrame`.
   - Recommendation: **yes.**
7. **Leave OpenCode and the Codex `notify` backstop inline?** No agent waits on them.
   - Recommendation: **yes, leave them.**
8. **The 5 ms target.** The outbox gets hooks to ~29 ms whatever the network. The rest is local: loading the 160 KB bundle (~13 ms), `ensureWatchdog` (~4 ms), `run.sh` (~3 ms), `ps` forks (~1.4 ms each).
   - Recommendation: **accept ~29 ms for NOM-220, and open a follow-up** (only call `ps` when needed, cache the helper check, a smaller hook bundle).
9. **Leave the plan full-text upload in the hook?** It only runs for a cut Codex plan.
   - Recommendation: **yes for v1.**
10. **Kill switch as a file (`no-outbox`) or a `config.json` key?**
    - Recommendation: **the file.** One `stat`, survives a re-pair (pairing rewrites `config.json`), same as `no-hold`. No new slash command.
11. **Adjacent bug found:** `buildHeartbeatEnvelope` (`cc-watchdog.ts:976`) drops `attentionKind`. A re-sent Codex question then loses its `"userInput"` mark, and the server may drop it as a stale repeat (`server/src/cc.ts`, decision-repost guard). This affects today's re-sends too.
    - Recommendation: **fix it in its own small change**, not inside NOM-220.
