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
  `agent:"cursor"`, `detail:"Question waiting on your Mac"`. No `attentionKind`, no
  permission keys, never the question text. LAN frames read the same record (rank `needsAttention`).
- **Answered or closed:** a plain `working` update (no `detail`).
- **Async questions** (`params.runAsync: true`, the agent keeps working): no hand.
- **Purple wins:** nothing is raised or cleared while a `.hold` exists for the session.
- **App:** nothing to change. A needsAttention row already prints the blob's free-text `detail`
  ("Needs attention · Question waiting on your Mac" on the row, "NEED HELP · Question waiting on your
  Mac" in the island), and Cursor offers no controls.
