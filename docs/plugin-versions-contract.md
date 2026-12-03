# Plugin versions per agent (plugin 2.5.3)

One computer can run a different Nomo plugin build per agent (for example Claude Code on 2.5.1 from a
lagging marketplace cache, OpenCode on 2.5.3). Versions are therefore tracked **per agent**, and a
feature is gated on the version of the integration that **owns the session** — never on whichever
watchdog happens to be running, and never on one per-computer number.

## What each POST carries

| POST | Sent by | New (append-only) | Unchanged |
|---|---|---|---|
| `POST /v1/cc/presence` | the watchdog, for every agent on the computer | body `agent` (`claude`, `codex`, `opencode`, `cursor`, `antigravity`, `devin`) + `pluginVersion` (that agent's integration version) | body `coding`, `waiting`; header `x-cc-version` (the watchdog's own version) |
| `POST /v1/cc/event` | each integration (hooks, resident plugins), and the watchdog on behalf of sessions | sealed blob key `pluginVersion` (the session's own integration version) | header `x-cc-version`; `agent` stays sealed in the blob, as today |
| decision cards (`POST /v1/cc/decision`) | the integration holding the prompt | sealed `pluginVersion` (same blob base) | everything else |

### Presence

- One `agent` + `pluginVersion` pair per POST (the server keeps each agent's for 7 days). The watchdog
  takes the agents in turn, one per heartbeat minute, so a computer with three agents reports all
  three within about three minutes.
- The version is read from the session records: each integration stamps `pluginVersion` on the
  records it writes (the highest one wins if two sessions of one agent disagree). The watchdog never
  reports its own version for another agent. An agent whose integration is older than 2.5.3 writes no
  version and is not reported (the app falls back to the legacy per-computer `pluginVersion`).
- **Older server safety:** a worker without per-agent versions rejects the new keys with 400. The
  plugin then resends the same POST at once without them, and leaves them off for 6 hours (in memory)
  before trying again. Presence never stops working.

### Sessions

- Every blob an integration seals carries `pluginVersion` = that integration's version, right after
  `sid` (optional, append-only: older apps ignore it).
- Blobs the watchdog rebuilds for a session (corrective done / needsAttention / working, title repair,
  LAN record frames) restate the **record's** `pluginVersion`, i.e. the session's integration — never
  the watchdog's. A record written by an older integration has none, and the rebuilt blob omits it.
- Heartbeats re-send the record's blob verbatim, so they carry the integration's version too.

## App and server

- App: gate per-agent features on the session blob's `pluginVersion` when present (OpenCode Reply,
  Interrupt, Deny with note: `controls` in the same blob, see `opencode-2x-remote-contract.md`), else
  on GET presence `pluginVersions[agent]`, else on the legacy `pluginVersion`.
- Server (api-status PR #132): stores `versions[agent]` from presence; GET adds
  `pluginVersions: {agent: version}`. The legacy `pluginVersion` (last `x-cc-version`) is unchanged.

## Codex hook trust (plugin 2.5.5, NOM-290)

Codex pauses Nomo's hooks after every update until the user re-trusts them in `/hooks`. The plugin
decides that exactly as Codex does (`engine/src/agents/codex/trust.rs`) and tells the phone.

- **Plugin → server:** every `POST /v1/cc/presence` carries the header
  `x-cc-codex-hooks: trusted | needs-retrust | untrusted | unknown` (after `x-cc-version`). A header, not
  a body key, so a worker that predates it ignores it. The clear-on-stop presence (the helper exiting)
  carries no header: it says nothing about Codex.
  - `needs-retrust`: Nomo's Codex hooks were trusted before and Codex now holds them for review.
  - `untrusted`: Nomo's Codex hooks are installed and enabled but were never trusted.
  - `trusted`: Codex runs every Nomo hook.
  - `unknown`: Nomo cannot tell exactly (no Codex, the Nomo Codex plugin off or not installed, a config
    or hash format it does not read). Never shown.
- **Freshness:** the helper re-reads the verdict every 5 s (a few `stat`s; the plugin folder is
  re-hashed only when `config.toml` or the active plugin folder changed, or every 10 min). A change goes
  out on the next presence at least 27 s after the previous one; otherwise presence repeats it every
  60 s. So the server sees a flip within about 30 s, both ways, while the helper runs (any agent session
  open, plus 30 min; Codex's `notify` backstop starts it after a Codex turn even while the hooks are paused).
- **Server (to build):** take the header only on presence, only those four literals (anything else or
  absent: no change, the same posture as `x-cc-approvals`). Store it on the pairing record on change only.
  Echo `codexHooks: "needs-retrust" | "untrusted"` per computer in `GET /v1/cc/sessions` and
  `GET /v1/cc/presence`; omit the key for `trusted`, `unknown`, or never reported. A stored value is kept
  when presence stops (the state does not heal by itself; the next helper run reports the truth).
- **App:** show the banner while `codexHooks == "needs-retrust"` ("Codex paused Nomo after an update ·
  Re-trust in Codex"); `untrusted` may get its own "Trust Nomo in Codex" wording. Key absent → nothing.

## Cursor questions (plugin 2.5.5, NOM-292)

Cursor's Questions panel fires no hook, so the helper reads Cursor's own `state.vscdb` read-only while a
Cursor session is live (`engine/src/agents/cursor_question.rs`). No new wire key:

- **Open question:** the ordinary `POST /v1/cc/event` `op:update prio:1`, blob `status:"needsAttention"`,
  `agent:"cursor"`, `detail:"Answer on your computer"`. No `attentionKind`, no
  permission keys, never the question text. LAN frames read the same record (rank `needsAttention`).
- **Answered or closed:** a plain `working` update (no `detail`).
- **Async questions** (`params.runAsync: true`, the agent keeps working): no hand.
- **Purple wins:** nothing is raised or cleared while a `.hold` exists for the session.
- **App:** nothing to change. A needsAttention row already prints the blob's free-text `detail`
  ("Needs attention · Answer on your computer" on the row, "NEED HELP · Answer on your computer" in
  the island), and Cursor offers no controls.

## Connection test ping (plugin 2.5.5, NOM-293)

The phone times the real phone → computer delivery through the cloud with a sealed command the helper only
acknowledges (`engine/src/helper/commands.rs`). No new server route: it reuses the command queue and the
existing `/v1/cc/pong` mailbox (`server/src/pong.ts`).

- **Phone → computer:** `POST /v1/cc/command` `{blob}` (app auth, as every command), the blob sealing
  EXACTLY `{"kind":"ping","ts":<epoch ms, the send time>,"nonce":"<1-64 chars, fresh per ping>"}`. No
  `sessionId`, no other key: anything else is refused as malformed. The same blob may also go over the LAN
  `command` op; the shared nonce means only the first copy is answered.
- **Checks:** the tag, `ts` inside [now − 120 s, now + 30 s], at most 10 answered pings per 60 s, the nonce
  never seen. A refused ping gets no answer.
- **Computer → phone:** `POST /v1/cc/pong` `{"blob": seal({"nonce", "recvAt", "via"})}` (PC auth), sent
  when the helper takes the ping: on the worker leg that is the helper's next event POST (a heartbeat or
  any session change), on the LAN at once. `recvAt` is the helper's epoch ms, `via` is `"relay"` or
  `"lan"`. The phone polls `GET /v1/cc/pong` (app auth) → `{blob}`, or 404 until there is one; the worker
  keeps only the latest pong, for 120 s.
- **Measure on the phone's clock only:** delivery = the moment the phone first sees the pong carrying its
  nonce − the moment it sent the ping. Never subtract `recvAt` from a phone time (two clocks; skew of
  seconds is normal). To split it, compare round trips the phone times itself: the `POST /v1/cc/command`
  round trip and a `GET /v1/cc/pong` round trip approximate the cloud legs; the rest is the wait for the
  computer's next contact. For the cloud number send the ping on the worker leg only: a LAN copy wins the
  race and the pong then says `via:"lan"`.
- **Which plugins answer:** 2.5.5 and later. An older helper refuses the kind (`bad-kind`, traced only) and
  never answers. Offer the test when the computer's legacy `pluginVersion` (or any `pluginVersions[agent]`)
  from `GET /v1/cc/presence` / the sessions response is 2.5.5 or later, else show "Update the plugin". The
  helper that answers may be an older copy still running, so treat no pong within 120 s as "no answer from
  the computer", not as a delivery time.
- **Free pairings:** no answer. A free pairing's helper sends no session events, so no command reaches it.

## Command socket (plugin 2.5.6, NOM-294)

The helper keeps one hibernating WebSocket to the worker so a phone command reaches the computer the
moment it is queued, instead of on the helper's next event POST (`engine/src/helper/cmd_socket.rs`,
`server/src/pairing-window.ts`). A faster leg, never the only one: the piggyback on watchdog event POSTs
is unchanged, so a dead socket only means 2.5.5's speed.

- **Route:** `GET /v1/cc/commands/ws`, `Upgrade: websocket`, PC auth (`x-cc-pairing`, `x-cc-auth`) plus
  `x-cc-version`. 101 opens it; 401 bad auth, 404 pairing gone (or a worker without the route), 409 not
  claimed, 403 suspended, 426 no Upgrade, 429 more than 6 upgrades a minute for this pairing, 503 the
  pairing's Durable Object is unavailable.
- **Down (worker → computer):** `{"t":"cmds","commands":[{"id","blob"}]}`: the piggyback's own `commands`
  array, sealed blobs only. Everything queued is pushed once when the socket opens, then each command as
  the phone queues it. A push does not consume: the row stays queued until it is acked, a watchdog POST
  takes it, or its 120 s TTL ends. The same command may arrive twice (socket and piggyback, or LAN): the
  helper runs it once (same id, or same sealed nonce).
- **Up (computer → worker):** `{"t":"ack","ids":[…]}` for the commands the helper took; `{"t":"ping"}`
  every 30 s, answered `{"t":"pong"}` by the runtime without waking the Durable Object. No pong within
  10 s → the helper reconnects.
- **Socket pong:** a worker that parks socket pongs sends `{"t":"hello","pong":1}` first on every socket.
  On such a socket the helper sends the connection-test pong as `{"t":"pong","blob":"<sealed>"}` instead
  of `POST /v1/cc/pong`; the worker stores it in the same row (same 1024-char cap, 30 a minute, 120 s,
  same `GET /v1/cc/pong`). No hello (an older worker), or no open socket: the POST, as before.
- **Decided wake-up (Allow/Deny over the socket):** when the phone's answer is stored, the worker sends
  `{"t":"decided","requestId":"…","blob":"…"}` on every open socket of the pairing; `blob` is the phone's
  still-sealed answer, the bytes the PC-authenticated decision GET returns (NOM-297). The helper puts it
  straight into its answer store, the one a LAN answer lands in. A frame without a usable blob (a worker
  from before NOM-297, or over the 3072-unit ceiling) falls back to one `GET /v1/cc/decision/<id>` with
  the PC auth (the hold's own request), whose `answered` blob goes into the same store. Hook
  holds (Claude Code, Codex, Cursor, OpenCode…) read it through their 300 ms loopback `answer-poll`; the
  in-helper Codex question relay wakes at once. Trace `{event:"socket-decided", requestId, via, result,
  status?, ms}`, `via` ∈ `frame | get`, `result` ∈ `stored | already | pending | timeout | network`. No hello flag: a helper without it
  ignores the frame and every hold keeps its 3 s poll, which stays the fallback either way. Phone answer →
  hook output about 0.3 s instead of up to 3.5 s. Needs the LAN listener's loopback (on whenever the pairing
  is not free, like the socket).
- **Close codes:** 4410 revoked or GC'd, 4403 suspended (the helper stops retrying until the pairing
  changes, as on a 401/403/404/410 upgrade answer); 4409 replaced by a newer socket of the same pairing
  (at most 2 per pairing). Anything else reconnects after a jittered back-off from 1 s doubling to 60 s.
- **When it is open:** while the helper runs (it exists while a session is live, plus its idle grace) and
  the computer is paired and not on the free tier. Closed on idle exit and on unpair.
- **App:** gate on plugin 2.5.6 or later (the computer's `pluginVersion` / `pluginVersions[agent]`).
  From 2.5.6 a cloud command lands in about one phone → worker round trip plus a push, so: time the
  connection-test ping on the worker leg only and show the number (expect well under a second); send
  Interrupt and Open on Mac (`focus-terminal`) on both legs (LAN and cloud), so both show without a live
  LAN link. Keep the 120 s "no answer" bound: a socket can be down (network
  change, backoff) and the ping then rides the next check-in, which is still a real (slow) delivery.
