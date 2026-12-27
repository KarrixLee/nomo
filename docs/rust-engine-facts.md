# Rust engine: facts for builders (NOM-221)

> **Since the M13 switch-over (plugin 2.5.5) the TypeScript engine is gone from the tree.** Every `src/core/…`, `src/entries/…` and `src/qr/…` path below names that engine; read it at `2131024` (the last commit of `feat/2.5.5-rust-engine` before the switch-over) or at the `v2.5.4` tag.

Collected by reading the code on branch `feat/2.5.4-rust-engine` at `dd1fbd4`, the server in `/Users/karrix/api-status/server/src` and the app in `/Users/karrix/api-status/Shared` (29 Nov). It is reference material for `docs/rust-engine-plan.md` and `docs/rust-parity-checklist.md`: every file format, request, child process, key derivation, constant and module boundary, and for each area a list of "traps for a rewrite".

Each part was written from one slice of the code, so a few facts appear in more than one part. Where two parts disagree, the code wins; tell the architect.

Parts:

1. Wire contract (server and phone side)
2. Status hooks and shared foundation
3. Approval holds and the Codex bridge
4. Agent adapters, activity scanner, focus, presence
5. Outbox, courier, LAN, crypto, pairing, commands
6. Helper, first half (cc-watchdog.ts 1–2592)
7. Helper, second half (cc-watchdog.ts 2593–end)
8. Cursor, Antigravity, Devin, OpenCode, launch, install, packaging

---

# Part 1 — Wire contract (server and phone side)


All paths are relative to `/Users/karrix/api-status`. `S/` = `server/src/`. Line numbers checked with grep -n on 2026-11-29 (branch `dev`, c1970f8a).

General server facts that apply to every route below:
- Every response gets an `x-nomo-env` header (`S/app.ts:49-52`). Unmatched method → `405 {"error":"method not allowed"}` (`S/app.ts:173`). An uncaught throw → `500 "Internal Server Error"` as plain text (`S/app.ts:43-47`).
- Bodies are read with `request.json()`. A parse failure counts as a malformed body. The server does not check `content-type` (`S/cc.ts:948-950`, `S/pairing.ts:935-937`).
- KV is eventually consistent per colo, by up to ~60 s. The PairingWindow Durable Object (DO) is the strongly consistent side channel (`S/pairing.ts:341-405`).

---

### Routes the plugin calls

#### PC authentication (`requirePCAuth`, `S/pairing.ts:954-974`)

| Header | Rule |
|---|---|
| `x-cc-pairing` | Pairing id. The GET routes may use `?p=<id>` instead (`:957`). Missing → `401 {"error":"unauthorized"}`. Used verbatim as the KV key `cc:pair:<id>`, so a wrong id, a wrong case, or a revoked or GC'd pairing → `404 {"error":"not found"}` (`:959-960`). Ids are 32 lowercase hex (`S/pairing.ts:884-889`). |
| `x-cc-auth` | `pcSecret` as the raw header string. The server computes `sha256Hex(utf8(header))` and compares it in constant time with `pcAuthHash` (`:961-966`). Missing or wrong → `401 {"error":"unauthorized"}`. The plugin mints `pcSecret = b64url(24 random bytes)` and sends `pcAuthHash` at `/pair/start` (orientation: `nomo-rust-engine/src/entries/pair.ts:227,241`). |
| (state) | A pending record without `allowPending` → asks the DO's claimed marker. If there is no marker → `409 {"error":"pairing not claimed"}`, which is RETRYABLE and never a 404/410 (`:946-969`). If the marker says free, `suspended` is set in memory only. |
| side effect | Stamps `pcSeenAt` at most once per 6 h, best effort (`:972`, `:669-678`). |

The tier is the authoritative `cc:<id>:tier` key, merged over the record on read (`S/pairing.ts:310-338`). `rec.suspended === true` means "not Pro".

#### Plaintext telemetry headers

| Header | Accepted values | Effect |
|---|---|---|
| `x-cc-version` | `/^[0-9A-Za-z.+-]{1,64}$/` (`S/limits.ts:86-89`) | Persisted to `pairing.pluginVersion` only when it changes and only on a claimed record. Read on `/cc/event` (`S/cc.ts:2829-2832` → `S/pairing.ts:610-635`) and on `/pair/ack` (`S/pairing.ts:1339-1350`). Junk or absent → ignored, never a 4xx. |
| `x-cc-approvals` | exactly `"on"` / `"off"` (`S/cc.ts:2840-2843`) | Persisted as `approvalsPaused` (true for off), three-valued, only on change (`S/pairing.ts:645-663`). Anything else, including case variants → ignored. |
| `x-cc-role` | exactly `"watchdog"` (`S/cc.ts:2877`) | See the watchdog rules below. Any other value, or absent, means a hook (real event). Only `/cc/event` reads it. |

#### Route table (PC side)

| Method + path | Auth | Request body (validation) | Responses | Fields the plugin reads |
|---|---|---|---|---|
| `POST /v1/cc/event` (`S/app.ts:153,206`; handler `S/cc.ts:2771-3190`) | PC (claimed) + handler re-auth | Envelope, see "Envelope schema" below. Optional top-level `lanHint` string, honored only from a watchdog (`S/cc.ts:2909-2912`). | Checked in this order: 401/404/409 (auth) → `403 {"error":"entitlement suspended"}` (`:2786`) → `429 {"error":"rate limited"}`, 300/60 s per pairing (native `EVENT_RL`, KV fallback; `:2792`, `:2002-2026`, `server/wrangler.jsonc:122-124`) → `410 {"error":"gone"}` when the phone is dormant, which also deletes the pairing (`:2817-2820`) → `400 {"error":"bad event"}` (`:2853`) → 200. The 200 bodies are `{ok:true,pushed:bool,ended:bool}` (`:3189`) or `{ok:true,dropped:<reason>}` (`:3181`) or `{ok:true,dropped:"decision-pending",deferred:true}` (`:3057`) or `{ok:true,dropped:"decision-repost"}` (`:3125`). Drop reasons: `stale`, `unknown session`, `ended`, `watchdog-restatement`, `decision-pending`, `decision-repost`. | `commands:[{id,blob}]`, only when `x-cc-role: watchdog` and the queue is non-empty. Consume-once (`:2878-2883`, `S/command.ts:209-233`). The key is omitted otherwise. The plugin classifies delivery on the HTTP status alone (`S/cc.ts:2552-2554`). |
| `POST /v1/cc/decision` (`S/app.ts:243`; `S/decision.ts:769-949`) | PC (claimed) | The envelope fields plus `requestId` (`/^[A-Za-z0-9_-]{1,128}$/`, `S/decision.ts:176`) and `fallbackBlob` (non-empty string, ≤3072). The envelope must be `op:"update"`, `prio:1` (`:786-789`). `blob` is the sealed decisionPending frame; `fallbackBlob` is the plain needsAttention frame. | `429` (shares the EVENT_RL bucket, `:776`) → `403 suspended` (`:778`) → `400 {"error":"bad decision"}` (`:788`) → `409 {"error":"requestId in use"}` when the id is owned by another session (`:815`) → `200 {hold:true}` (`:816,937`) or `200 {hold:false,reason:"toggle-off"}` (`:948`) or `200 {hold:false,reason:"stale-session"}` (`:865,901,935`). | `hold`. The plugin only logs `reason`. A same-requestId retry from the same session → `{hold:true}` with no rewrite (`:791-817`). The response is sent BEFORE the APNs push, but AFTER the session store (`:854-937`). |
| `GET /v1/cc/decision/:requestId` (`S/app.ts:263`; `S/decision.ts:961-1016`) | PC first, then app (`S/app.ts:159-165`) | — | `403 suspended` → `404 {"error":"unknown"}` for a bad charset or a missing record (`:991,994`) → `429`: 90/60 s per (pairing, requestId) and 900/60 s per pairing (`:82-86`, `server/wrangler.jsonc:142-149`) → `200 {status:"pending"}` / `{status:"answered",answerBlob}` / `{status:"expired"}` / `{status:"superseded"}`. | `status`, `answerBlob`. A PC poll stamps `decpoll` and `sesspoll` liveness (`:1000-1011`). This poll IS the hold's heartbeat: more than 30 s of poll silence → the minute cron flips the hold to `expired` (`:30`, `:706-767`). |
| `POST /v1/cc/decision/resolve` (`S/app.ts:253`; `S/decision.ts:1024-1058`) | PC (claimed) | `{requestId}` | `403` → `400 {"error":"bad resolve"}` → `404 {"error":"unknown"}` → `200 {ok:true,status}`. Idempotent: a terminal record returns its current status. A pending record → `superseded`. | `status` |
| `POST /v1/cc/full` (`S/app.ts:218`; `S/fulltext.ts:85-114`) | PC (claimed) | `{v:2, sessionId (1-128 chars), what ∈ {"plan","permission-detail","activity"}, blob (1..1,400,000 chars)}`. `what:"activity"` requires `sessionId:"activity"` (`:45-55`, `:91-99`). | `400 {"error":"bad full-text"}` → `403 suspended`, but NOT for `activity` (`:103`) → `429`: 30/60 s per pairing, or 12/h for activity (`:64-72`, `:107-110`) → `200 {ok:true}`. TTL is 24 h, or 35 d for activity (`:37-40`). | — |
| `POST /v1/cc/presence` (`S/app.ts:228`; `S/presence.ts:70-100`) | PC (claimed) | STRICT: only the keys `coding` (array of strings, ≤8), `waiting` (bool), `agent` (string ≤64, optional), `pluginVersion` (string ≤64, optional). Any other key, or `null` for an optional, → 400 (`:57,78-84`). `coding` is filtered to `{claude,codex,opencode,cursor,antigravity,devin}` (`:42,90`). `pluginVersion` is stored only if it matches `/^\d+(\.\d+){0,3}$/` and `agent` is known (`:94-96`). | `409 {"error":"pairing not claimed"}` when this colo's record is still pending (`:76`) → `400 {"error":"bad presence"}` → `429` if under 25 s since the last write (`:52,89`) → `200 {ok:true,tier:"free"\|"pro"}` (`:99`). NOT gated on `suspended`. | `tier` |
| `GET /v1/cc/pair/status?p=<id>` (`S/app.ts:147-148,294`; `S/pairing.ts:1270-1297`) | PC with pending allowed. `x-cc-auth` header. CORS `*` for the file:// pairing page (`S/app.ts:135-147`). | — | `200 {state:"pending"}` or `200 {state:"claimed", phoneNonce, deviceNameEnc, phoneEphPub, path:"qr"\|"code", suspended:bool}`. A colo-stale pending record is answered from the DO claim signal (`:1274-1287`). After `ack`, `phoneNonce` and `deviceNameEnc` are ABSENT (`:1293-1296`, stripped at `:1309-1314`). | all |
| `POST /v1/cc/pair/ack` (`S/app.ts:149,296`; `S/pairing.ts:1333-1358`) | PC with pending allowed | none | `429` on PAIR_RL keyed `ack:<id>` (20/60 s, `:1338`) → `200 {ok:true}`. Strips the nonce material and folds `x-cc-version` into the same write. | — |
| `POST /v1/cc/pair/start` (`S/app.ts:286`; `S/pairing.ts:1020-1068`) | none, per-IP | `{pairingId: /^[0-9a-f]{32}$/, pcAuthHash: /^[0-9a-f]{64}$/, pcEphPub: base64url of 65 bytes with leading 0x04}` (`:1028`, `:884-926`) | `429 {"error":"rate limited"}`: native PAIR_RL 20/60 s per IP or IPv6 /64, plus KV 20/h (`:1024-1025`, `:149-153`) → `400 {"error":"bad body"}` → `409 {"error":"already claimed"\|"already started"\|"expired"}` (`:1033-1045`) → `429 {"error":"too many pending"}` above 5 live pending per IP (`:162,1058`) → `201 {ok:true,channel:<int>}` (`:1067`). | `channel` (4 digits, 1000-9999; fallback ≥10000, `:174-176,287`) |
| `POST /v1/cc/pair/revoke` (`S/app.ts:150,298`; `S/pairing.ts:1376-1389`) | PC (pending allowed) or app | none | `200 {ok:true}`. Double auth failure → 404 if either side saw 404, else 401. Deletes the record, every `cc:<id>:*` key and the DO, and ends the island first. | — |
| `GET /v1/cc/debug[?reset=activity]` (`S/app.ts:154,282`; `S/cc.ts:4545-4724`) | PC (claimed) | — | A diagnostic JSON snapshot, or `{ok:true,reset:"activity"}`. The current plugin does NOT call it (tools do). | — |
| `POST /v1/cc/pong` (`S/app.ts:223`; `S/pong.ts:36-55`) | PC | `{blob}` ≤1024 chars | 403 / 400 `bad pong` / 429 (30/60 s) / 503 / `200 {ok:true}`. Sealed plaintext `{nonce, recvAt, via:"relay"}` (`S/pong.ts:8-11`). NOT called by the current plugin (grep finds no caller). | — |
| `GET /v1/cc/commands/wait?after=N` (`S/app.ts:234`; `S/command.ts:239-252`) | PC (handler) | — | 403 / 503 / 429 / `200 {commands:[{id,seq,blob}],cursor}`. Long-polls up to 25 s. NOT called by the current plugin. | — |

#### Envelope schema (`parseCCEnvelope`, `S/cc.ts:170-203`)

| Key | Rule | Failure |
|---|---|---|
| `v` | must be `=== 2` (JSON `2` or `2.0` both parse to 2) | 400 |
| `sessionId` | string, 1-128 chars, no charset gate (`:167-168`) | 400 |
| `op` | `"start"\|"update"\|"done"\|"end"` (`:153,175`) | 400 |
| `prio` | `0` or `1` | 400 |
| `ts` | finite number > 0, epoch MILLISECONDS, ≤ worker now + 24 h (`:154,177-180`) | 400 |
| `blob` | if present: string ≤ 3072 chars (`:161,181`). Required and non-empty for start/update/done (`:182-183`). `null` → 400. | 400 |
| `startedAt` | optional finite number in ms. Junk is dropped silently (`:192`). | ignored |
| `attentionKind` | only `"userInput"` is kept (`:195`) | ignored |
| `requestId` | kept only if it matches `/^[A-Za-z0-9_-]{1,128}$/` (`:69,198`) | ignored |
| `parked` | only literal `true` (`:200`) | ignored |
| `lanHint` (top-level, not part of the envelope) | 1-2048 chars, `/^[A-Za-z0-9+/\-_]+={0,2}$/`, watchdog only (`S/pairing.ts:686-700`) | ignored |

---

### Ordering and state rules

- **Staleness, a single predicate** (`isStaleCCEvent`, `S/cc.ts:245-249`). The event is dropped if `existing && env.ts <= existing.lastTs`, except a terminal (`done`/`end`) frame, which drops only when `env.ts < lastTs` strictly. So an equal-ts `done` still lands after an `update`. The decision route (`S/decision.ts:358-364`) and the hook-done resolution (`S/decision.ts:681`) use the same predicate.
- **Planner** (`planCCEvent`, `S/cc.ts:254-298`):
  - `end` with a blob → a retained terminal tombstone, stored as `op:"done"` with `endedAtServerMs`.
  - `end` WITHOUT a blob → HARD DELETE of the record, its index and its mirror (`:262-266`, `:3360-3366`).
  - `end` for an unknown session with no blob → drop `"unknown session"`.
  - `blob: ""` on an `end` counts as blob-bearing (`retain: env.blob !== undefined`, `:266`). It stores an empty-blob tombstone, NOT a delete.
  - A retained tombstone can be revived ONLY by a newer `op:"start"`. Any other op → drop `"ended"` (`:285-287`).
- **startedAt**: the minimum of the stored value and a credible claim. A claim is credible if it is ≤ ts, ≤ worker now, and ≥ ts − 7 days (`:211-228`).
- **Worker-stamped fields**, set on every accepted start, update or done (`S/cc.ts:3287-3328`):
  - `lastSeenServerMs`: the worker clock.
  - `enteredAttentionAt`: stamped on the prio 0→1 edge and kept stable while prio stays 1. Cleared on prio 0 or on `done`.
  - `pendingSince`: stamped on the same edge. CARRIED across `done`. Cleared on a prio:0 non-done frame, on `end`, on a phone answer, or on hook-done resolution.
  - `turnStartedAtMs`: set to `envelope.ts` on start, or on an update after a done.
  - A done alert fires when a turn of ≥60 s finishes (`:757,3488-3496`).
  - Attention alerts go out at most 3 per episode, 5 min apart (`:749-750`).
- **Watchdog role** (`x-cc-role: watchdog`) ⇒ `realEvent:false`:
  1. The frame may change state, but `lastTs` stays frozen at the stored value. The exception is a terminal TRANSITION (stored non-done → incoming done/end), which advances it (`S/cc.ts:3209-3212,3283-3285,3349-3351`).
  2. A watchdog `done` for a session the worker does not have → drop `"watchdog-restatement"`. Never re-created (`:3263-3266`).
  3. It is the only caller that drains `commands` and the only one whose `lanHint` is stored (`:2877-2883,2909-2912`).
  4. During a pending hold, a watchdog `done` is refused AND parked for replay (see below). A hook `done` lands.
- **Decision-hold guard** (`S/cc.ts:3054-3060`; predicate `clobbersHeldDecisionBlob`, `:2543-2546`). It applies when the session has a PENDING decision with no stored answer (`hasPendingDecision`, `S/decision.ts:380-385`). In that case any `update` at prio 1 and any watchdog `done` are refused with a 200.
  - A refused `done` is parked in `cc:<pid>:defer` and replayed by the minute cron once the hold stops being pending. It is discarded after 15 min or if the row is gone (`S/cc.ts:2623-2769`).
  - A refused prio:1 update is discarded outright.
  - prio:0 updates, hook `done`, `start` and `end` always land.
- **Decision-repost guard** (`S/cc.ts:3121-3127`). Applies to an `update` with `prio:1` and `attentionKind !== "userInput"` whose session's active decision is answered or superseded (`expired` does NOT count, `S/decision.ts:561-571`). Such a frame → `{dropped:"decision-repost"}`, unless the envelope's `requestId` is present AND differs from the resolved one.
- **A hook `done` settles a pending hold**: a non-watchdog, non-stale `done` flips the session's pending decision to `superseded` and clears `pendingSince`, before the drive (`S/cc.ts:3175-3178`, `S/decision.ts:670-697`).
- **Held blob substitution**: while a hold is pending, worker→phone reads serve the hold's own copy of the decision blob (`cc:<pid>:decheld:<rid>`). The exception is a row that is `op:"done"`, or that is prio:0 with a real event since the hold (`effectiveBlob`, `S/cc.ts:352-375`).
- **Repeat-frame throttle depends on the exact blob BYTES**. `frameKey` = sessionId | op | prio | FNV hash of the blob string (`S/cc.ts:2074-2081`).
  - An identical frame is re-pushed at most once per 60 s (`:736`).
  - A changed frame at prio 0 is pushed at most once per 5 s (`:715`).
  - prio 1, done, start and end push immediately unless they are repeats.
  - So keep-alives MUST re-post the stored blob verbatim. A fresh seal (new IV) is a "new frame" every time and blows the ~40 pushes per 6 min APNs budget (`:719-735`).
- **Eviction** (`evictStale`, `S/cc.ts:1858-2000`; `isSessionStale`, `:1816-1827`):
  - A terminal row is evicted 1 h after its `lastTs`. A non-terminal row is evicted 1 h after `lastSeenServerMs` (`:661`).
  - Non-terminal rows are spared while the hold's hook is still polling (`sesspoll`, 2 h TTL, `:1086-1087`; `S/decision.ts:406`).
  - Per-pairing cap: `maxSessionsPerPairing`, default 20 (`S/limits.ts:50`). Shed order: terminal, then stale, then parked. A brand-new session over the cap with no dead weight is self-rejected silently (still a 200).
  - KV session TTL is 12 h (`:518`). Island terminal window 15 min (`:1540`). Primary live window 30 min (`:660`). Terminal debt grace 2 min (`:697`).
- **Other TTLs**:
  - Decision record 24 h; poll-silence expiry 30 s; eviction spare 2 min (`S/decision.ts:29-41`).
  - Commands: 120 s, newest 8 kept (`S/command.ts:67-72`).
  - Full text 24 h; activity 35 d.
  - Presence is "fresh" for 180 s (`S/presence.ts`).
  - `lanHint` is echoed for 24 h and re-stamped at most every 10 min (`S/pairing.ts:707,714`).

---

### Version gating

**Server.**
- There is NO minimum version and NO feature gate on `x-cc-version`. The server never rejects a request because of it.
- It validates loosely (`S/limits.ts:86-89`) and stores the last-writer value per COMPUTER (pairing), on change only (`S/pairing.ts:610-635`).
- It echoes that value to the phone: `pluginVersion` in `GET /cc/sessions` (`S/cc.ts:3931`) and in `GET /cc/presence` (`S/presence.ts:113`).
- Advertised latest version: `latestPluginVersion` / `latestPluginURL` from admin limits. Default `null`, strict `/^\d+(\.\d+){0,3}$/` (`S/limits.ts:52-53,97-100`). Served in sessions `limits` (`S/cc.ts:3953-3960`) and in the presence GET (`S/presence.ts:107-114`).
- Presence keeps a per-agent version map, but only for strict-numeric `pluginVersion` values from the presence body (`S/presence.ts:62-68,94-96`).

**App (the real gates; they decide features from the server-relayed `pluginVersion`).**
- `isPluginOutdated` (`api-status/ClaudeCode/ClaudeCodeSessionsClient.swift:884-908`):
  - Strips one leading `v`/`V`.
  - Strips everything from the first `+`.
  - Splits on `.`. Every component must be all digits, else the version is unparseable and the function returns false.
  - Missing trailing components count as 0. Compares left to right.
- `isKnownAtLeast(v, min)` (`:1032-1035`) requires `v` to be parseable and > 0. Junk → false, which hides default-deny features.

| Gate | Min | Default for unknown/junk | Cite |
|---|---|---|---|
| Rich decisions (`allow_always`, deny with message) | 1.2.0 | permissive | `:914-925` |
| Question answering | 1.3.0 | permissive | `:931-942` |
| `allow_mode`, answer extras, Codex `other` | 2.2.2 | DENY | `:948-966` |
| `interrupt-session` | 2.3.0 (Antigravity 2.3.5) | DENY | `:971-980` |
| Replies (`send-message`) | 2.3.5 (OpenCode: `controls` instead) | DENY | `:984-991` |
| "Update for activity" notice | 2.4.0 | no notice | `:995-1000` |
| "Update for presence" notice | 2.5.0 | no notice | `:1004-1009` |

**Rust must send** a plain dotted-numeric version such as `x-cc-version: 2.5.4`. `2.5.4+rust.1` is acceptable because the `+` part is stripped. `2.5.4-rust` or `0.0.0-dev` pass the server but switch OFF every default-deny feature on the phone. Every integration on one Mac writes the same per-computer field, so mixed engines make it flip; `presence.versions` is the per-agent copy.

---

### Crypto the phone expects

**One envelope everywhere** (`Shared/CCEnvelopeCrypto.swift:10-18,555-575`):
- AES-256-GCM with a random 12-byte IV and a 16-byte tag.
- Wire string = STANDARD base64, PADDED, of `iv ‖ ct ‖ tag`, opened with `AES.GCM.SealedBox(combined:)`.
- NO AAD anywhere. The phone decodes with `Data(base64Encoded:)` and no options, so it rejects url-safe characters, missing padding and whitespace (`:571,611,623`).
- The same opener serves session blobs, the LAN hint (`Shared/CCLanClient.swift:442`), the activity summary and full text (`api-status/ClaudeCode/ClaudeCodeSessionsClient.swift:1206,1236`), and the LAN outer seal (`Shared/CCLanClient.swift:751`).

**Keys** (no other derived keys exist; every payload not listed is sealed directly under K1, the stored `e2eKey`):

| Key | Derivation | Cite |
|---|---|---|
| codeIkm (code path only) | PBKDF2-HMAC-SHA256(password = utf8(words.join("-")), with NO channel; salt = utf8("nomo-pair-code-v2\|" + pairingId); 600,000 iterations; 32 bytes) | `api-status/ClaudeCode/PairingClient.swift:591-616` |
| K0 (ephemeral) | HKDF-SHA256(ikm = qrSecret (16 B) OR codeIkm (32 B), salt = phoneNonce (16 B), info = "nomo-cc-e2e-v1") → 32 B | `Shared/CCEnvelopeCrypto.swift:505,520-527` |
| K1 = `e2eKey` (durable) | Z = ECDH-P256(phonePriv, pcPub) as the raw 32-byte X coordinate; K1 = HKDF-SHA256(ikm = Z, salt = K0 (32 B), info = "nomo-cc-ratchet-v1\|" + pairingId) → 32 B | `Shared/CCEnvelopeCrypto.swift:538-551` |
| K_lan | HKDF-SHA256(ikm = K1, salt = EMPTY, info = "nomo-lan-v1\|" + pairingId) → 32 B | `Shared/CCLanClient.swift:363,415-422` |

Known-answer tests (KATs):
- `api-statusTests/cc-e2e-test-vectors.json` holds `hkdf`, `gcm` (5 vectors) and `lan`.
- The plugin's copy, `nomo-rust-engine/src/core/cc-e2e-test-vectors.json`, is a SUPERSET: it adds `ratchet` (6 words, codeIkm, k0, pkcs8 keys, Z, K1) and more `gcm` vectors, for example the question vector with `d`.
- The two files differ. The plugin copy is the one to port.
- The gcm vectors use a fixed IV. Reproducing ciphertext byte for byte also needs JS `JSON.stringify` key order; the phone itself is order-insensitive.

**Pairing key encodings.**
- Public keys: SEC1 uncompressed P-256 (65 bytes, `0x04 ‖ X ‖ Y`), base64url without padding. The server shape-checks them (`S/pairing.ts:918-926`); the phone uses `x963Representation` (`PairingClient.swift:222-225`).
- `phoneNonce`: base64url of 16 bytes (`S/pairing.ts:906-913`).
- Pairing-route base64url decoders on both sides tolerate padding (`S/pairing.ts:928-933`, `PairingClient.swift:637-643`).

**Session blob plaintext**, `CCBlobPlaintext` (`Shared/CCEnvelopeCrypto.swift:28-238`):
- Decoded with synthesized Codable and the default `JSONDecoder`. Unknown keys are ignored.
- REQUIRED non-null strings: `status`, `title`, `machine`, `label` (`:29-33`).
- Everything else is Optional and decoded with `decodeIfPresent`, so `null` and absent are both nil:
  - strings: `detail`, `agent` (absent means Claude), `model`, `permissionSummary`, `permissionRequestId`, `permissionToolName`, `permissionDetail`, `plan`, `dbg`, `folderKey`, `branch`, `sid`, `surface`, `permissionGrant`, `permissionProjectGrant`, `phase`, `retryReason`, `outcome`, `outcomeReason`;
  - `Double` (epoch SECONDS): `turnStartedAt`, `at`, `reconnecting`, `retryAt`;
  - `Int`: `permissionDetailOmitted`, `bgAgents`;
  - other types: `permissionQuestions` (array), `replies` (object of string to string), `diffSummary`, `diff`, `controls` (array of strings).
- ANY type error, or a missing required key, throws the whole decode. The row then becomes "Encrypted session" (`ClaudeCodeSessionsClient.swift:871,1447`).
- `sid`: if present it MUST equal the clear `sessionId` the blob is filed under (envelope, LAN frame or state row). A mismatch → unreadable (`CCEnvelopeCrypto.swift:631-639`).
- `permissionQuestions[]`: keys `q, h, m, o, d, p, x`, all optional (`:272-279`). `p` is `[String?]`, so null ELEMENTS are expected inside the array. Multi-select answers are joined with `", "` (`:359`).
- Wire discipline: "append-last, omitted when nil". Key order is irrelevant to the phone (`S/cc.ts:387-395`).

**Other sealed plaintexts the phone opens (plugin → phone).**
- **LAN hint** `{v:1, hosts:[string], port:int, lid:string, ts:number}`:
  - usable only if `v == 1`, `port > 0` and at least one non-blank host (at most 8 are probed);
  - `ts` may be in ms or s: values ≥ 1e11 are read as ms. It must be ≤ 24 h old, and the wire `lanHintAt` must also be ≤ 24 h old;
  - lenient per-field `try?` decode (`Shared/CCLanClient.swift:77-143,436-451`);
  - the server accepts a url-safe alphabet for the hint (`S/pairing.ts:693`), but the phone opens only standard padded base64.
- **Activity summary** (`sessionId:"activity"`, `what:"activity"`): `{v?, gen? (ms), tz?, days:[{d:"YYYY-MM-DD", a, s?, t?, b?, u?:[{m, i?, o?, cw?, cr?, r?}], q?:[[quarter, model, i, o, cw, cr, r]]}], mid?}`.
  - `days` is REQUIRED (an empty array is fine). It is what tells a summary apart from a substituted plan.
  - Each day needs `d` and `a`. Bad elements are dropped one at a time; wrong-typed optionals read as nil.
  - `b` = standard base64 of a 36-byte bitmap (288 five-minute slots). Only the popcount is used.
  - `q` = the row's tokens per UTC quarter hour: `quarter` = floor(Unix seconds / 900), `model` = position in the same row's `u`. A row is complete when its `q` adds up to its `u` per model; older apps ignore the key.
  - Counts are clamped to [0, 1e13] (`Shared/ActivityStore.swift:13-16,56-107,198-204,249`).
- **Full text** (`plan` / `permission-detail` via `/cc/full`): JSON `{sessionId, what, requestId?, content, complete}`.
  - `sessionId` and `what` must equal the request's values.
  - `requestId` must equal the hold's id for `permission-detail`, and must be ABSENT for `plan`.
  - `content` must be non-blank (`ClaudeCodeSessionsClient.swift:1185-1215`; `api-status/ClaudeCode/CCLanReads.swift:100-124`).
- **Content-state** (server → APNs → widget) is built by the server, not the plugin: `{blob, prio, startedAt (s), lastTs (s), enteredAttentionAt?, pid, sid, decisionState?, src?, heldRequestId?}` (`S/cc.ts:396-445`; Swift twin `Shared/ClaudeCodeActivity.swift:847-914`).

**Serialisation hazards:**
- Key order, `/` vs `\/`, and `\uXXXX` vs raw UTF-8 are all harmless to decoding. Both sides re-parse JSON; there is no signature or MAC over JSON text, and GCM covers the bytes as sealed.
- Harmful:
  - (a) `null` for a required string;
  - (b) a float such as `3.0` in an `Int` field (avoid; emit bare integers);
  - (c) a string or number where a bool is expected;
  - (d) any change in the serialized LENGTH, which interacts with the 3072-char blob cap;
  - (e) base64url or unpadded base64 in a sealed field.
- The phone itself encodes answers and commands with `.withoutEscapingSlashes` (`CCEnvelopeCrypto.swift:510-514`). `deviceNameEnc` uses the default `JSONEncoder` (escapes `/`) and seals a JSON STRING (`PairingClient.swift:622-627`). The PC must parse it as JSON-string-or-raw-UTF-8.

---

### Sealed messages phone -> computer

All are sealed under K1 with the standard envelope. The worker stores and relays them blind.

- **Decision answer**: POST `/v1/cc/decision/answer` `{requestId, blob}`. The blob is ≤ 3072 chars, checked by the phone (`Shared/CCDecisionClient.swift:96,190,205`) and by the server (`S/decision.ts:35,1113-1116`).
  - Plaintext `CCDecisionAnswer` (`CCEnvelopeCrypto.swift:385-420`):
    - `requestId` (must match the hold; it is the replay binding);
    - `decision ∈ allow|deny|allow_always|answer|allow_mode`;
    - `message?` (deny only, ≤500, trimmed by the plugin);
    - `ts` as an Int in epoch SECONDS;
    - `answers?` (positional `[String]`);
    - `mode?` (`acceptEdits|auto`);
    - `other?` and `notes?` (`[String?]`, positional, may contain nulls).
  - Absent optionals are omitted.
  - Server: the first phone write wins. The answer is stored in `decanswer:<rid>` (KV) and in the DO (`S/decision.ts:1127-1135`).
  - The PC gets it only through the poll's `answerBlob`, or over LAN op `answer` `{requestId, answerBlob}` with the same bytes (`Shared/CCAnswerRace.swift:48-49,164-167`). The Mac must dedupe per requestId.
- **Command**: POST `/v1/cc/command` `{blob}` ≤ 20,480 chars (`S/command.ts:80,151-153`).
  - Plaintext `CCCommandPayload` (`CCEnvelopeCrypto.swift:440-498`):
    - `kind ∈ focus-terminal | interrupt-session | send-message | cancel-message`;
    - `sessionId`;
    - `ts` as an Int in epoch MILLISECONDS;
    - `nonce`: 16 CSPRNG bytes, base64url without padding (22 chars);
    - `mid?` and `text?` for messages.
  - Freshness is enforced by the PC only: reject `ts` older than 120 s, and reject a nonce already seen (`:431-436`).
  - The worker queue row is `{id, blob, expiresAt}`. Delivered rows are `{id, blob}` only, with no expiry sent (`S/command.ts:43-55`). KV rows come first, then DO rows (`:209-220`).
  - The same blob may also arrive over LAN op `command` `{blob}`, so a duplicate is a no-op through the nonce set.
- **LAN (Mac listener `POST http://<host>:<port>/v1/lan`, plain HTTP)** (`Shared/CCLanClient.swift:18-47,714-765`):
  - Request body `{"p":"<b64>"}` sealed under K_lan.
  - Inner request: `{v:1, op, ts (ms Int), nonce (base64url 16 B), payload}`.
  - Reply: `200 {"p":...}` with inner `{v:1, reqNonce:<the request's nonce>, ts, payload:{ok:bool, err?, ...}}`. The phone requires `v` to read as Int 1 and `reqNonce` to match exactly; anything else is a failure (`:754-757`).
  - `400` with body `{}` = a blanket rejection (bad seal, stale ts, replayed nonce). Any other status = unreachable.
  - Every reply needs `payload.ok`. `ok:false` reads as "op not supported".
  - Ops:
    - `ping {}`;
    - `command {blob}`;
    - `answer {requestId, answerBlob}`;
    - `frames {sinceSeq:int, waitMs:int ≤ 25000}` → `{ok, seq:int, lid, frames:[{seq, sessionId, op, prio, ts (ms), blob?, agent?, attentionKind?}]}` (`api-status/ClaudeCode/CCLanFrames.swift:46-60,84-185`). This decode uses `try decodeIfPresent`, so ONE wrong-typed field drops the whole response;
    - `state {sinceSeq, waitMs}` → `{ok, seq, lid, at, complete, sessions:[{sessionId, ts, terminal, blob, agent?, startedAt?, why?, attentionKind?}]}` (`api-status/ClaudeCode/CCLanSnapshot.swift:45-50,74-210`; lenient);
    - `read {what, sessionId}` → `{ok, content, complete}`.
  - A response with no `lid` is discarded.
  - The PC-side windows are 120 s TTL and 30 s future skew (orientation: `nomo-rust-engine/src/core/lan-wire.ts:23-25`).

---

### Pairing

**QR** (`PairingClient.swift:5-7,419-457`):
- Format: `nomo://pair?v=1[&u=<b64url(utf8 workerURL)>]&p=<32 lowercase hex>&s=<b64url 16B qrSecret>&e=<b64url 65B pcEphPub>`.
- Scheme must be `nomo` and host `pair`. Unknown query parameters are ignored.
- `u` is omitted for the production default worker. If present it must decode to an http(s) URL, and it wins over the default.

**Code path:**
- The PC shows `<channel> w1 … w6` with BIP39 English words (`nomo-rust-engine/src/core/pair-code.ts:50-58`).
- The phone POSTs `/pair/resolve {channel:int}` → `{pairingId, pcEphPub}`. The channel mapping is burned on the first resolve and lives 600 s (`S/pairing.ts:1250-1265`).
- K0 comes from codeIkm. The phone claims with `path:"code"`.

**Flow:**
1. The PC mints `pairingId` (16 random bytes as hex), `pcSecret` (b64url of 24 bytes), `qrSecret` (16 bytes) and an ephemeral P-256 keypair, then POSTs `/pair/start` (`nomo-rust-engine/src/entries/pair.ts:226-244`).
2. The phone claims: `{pairingId, phoneNonce, phoneEphPub, appAuthHash, deviceId, deviceNameEnc (sealed under K1), path, deviceAuth?, free?, proProof?, attest?}`.
   - The claim publishes a DO claim signal (`S/pairing.ts:1081-1236`; DO `S/pairing-window.ts:122-143`). The claimed marker survives the ack.
3. The PC polls `/pair/status` (about every 3 s). The DO read times out at 2 s and degrades to pending (`S/pairing.ts:359-396`). On `claimed`:
   - pick qrSecret or codeIkm by `path`;
   - compute K0, then Z with `phoneEphPub`, then K1;
   - decrypt `deviceNameEnc` with K1 (the tamper gate);
   - persist K1;
   - POST `/pair/ack`.
4. `suspended:true` in status means a free pairing.

**Rate limits:**
- start, resolve and claim share native PAIR_RL: 20/60 s per IP or IPv6 /64 (`server/wrangler.jsonc:110,132-134`).
- start and resolve also share a KV budget of 20/h per IP (`S/pairing.ts:221-228`).
- At most 5 concurrent pending pairings per IP (`:245-265`).
- ack: 20/60 s per pairing.

**Pending vs claimed:**
- A pending record has a 600 s TTL. An idempotent same-hash re-start keeps the original window and is refused with less than 60 s left (`S/pairing.ts:130,1038-1045`).
- Session and write routes answer a pending pairing with a retryable 409 (`:946-969`).
- Persisting the version, approvals or LAN hint is claimed-only, so a pending TTL is never stripped (`:610-615,645-646,735`).

**What forces a re-pair** (the rewrite must never trigger these):
- (1) The plugin sees 2 CONSECUTIVE 404/410 responses on its hook POST and deletes its config (`S/pairing.ts:949-950`; orientation `nomo-rust-engine/src/core/shared.ts:199-226`). The server returns 404 for an unknown or revoked pairing id, or a wrong `x-cc-pairing`. It returns 410 when the phone has been dormant for more than 45 days (`S/pairing.ts:143,572-575`; `S/cc.ts:2817-2820`).
- (2) The orphan sweep deletes a claimed pairing that still carries `phoneNonce` more than 24 h after `createdAt`. The nonce is stripped only by `/pair/ack` or by any authed `/cc/event` (`healAckIfNeeded`, `S/pairing.ts:135,526-527,1368-1370`; `S/cc.ts:2809`). So a Rust engine that never acks and never posts loses the pairing.
- (3) A revoke from either side.
- (4) The pending window expires before the claim.
- (5) The PC loses or corrupts its local config. The plugin's `parseConfig` requires `url`, `pairingId`, `pcSecret` and `e2eKeyB64` (base64url of 32 bytes) and treats anything else as unpaired (orientation: `nomo-rust-engine/src/core/shared.ts:1399-1440`).
- These do NOT force a re-pair: 401, 403 "entitlement suspended" (cleared server-side when the subscription returns, with the same secret; `S/cc.ts:2784-2786`), 409, 429, 400 and 5xx.

**Downgrade path:**
- The server holds nothing version-bound per pairing except the `pluginVersion` telemetry string. The old plugin overwrites it on its next event.
- Until that happens, the phone may offer controls gated on the higher version.
- The old plugin needs `config.json`, mode 0600, with the same field names and encodings: `{url, pairingId, pcSecret, e2eKeyB64, machineName?}`.
- The pending-config fields (`qrSecret`, `codeIkm`, ephemeral pkcs8 key) matter only while a pairing is in flight.

**Tests that pin this:** `server/test/routing.test.ts` (the characterization suite), `pairing.test.ts`, `cc-lanhint.test.ts`, `cc-command.test.ts`, `cc-held-blob.test.ts`, `cc-fulltext.test.ts`, `presence.test.ts`, `api-statusTests/CCEnvelopeCryptoTests.swift`, `CCLanClientTests.swift`.

---

### Byte-compat risk list

1. **`null` where the server wants absence.** In Rust (serde), an `Option` without `skip_serializing_if` emits `"blob":null`, which gives `400 bad event` (`S/cc.ts:181`). Presence returns 400 on any `null` optional or any extra key (`S/presence.ts:57,78-84`). An `end` with `blob:""` becomes a retained empty tombstone instead of the intended hard delete (`S/cc.ts:262-266`).
2. **The base64 variant in sealed fields.** Blobs, `lanHint`, the activity `b` bitmap and full-text blobs must be standard PADDED base64. The phone opens with strict `Data(base64Encoded:)` (`Shared/CCEnvelopeCrypto.swift:571,623`; `Shared/CCLanClient.swift:442`; `Shared/ActivityStore.swift:249`). The server accepts a url-safe hint (`S/pairing.ts:693`), so this bug would be silent until the phone. Pairing fields are the opposite: they are base64url.
3. **Re-sealing keep-alives** instead of re-posting the stored blob verbatim. A fresh IV defeats `frameKey` (`S/cc.ts:2074-2081,736`), every heartbeat becomes an APNs push, iOS throttles the channel, and the background island freezes.
4. **`x-cc-role` discipline.**
   - Adding `watchdog` to hook POSTs freezes `lastTs` (`S/cc.ts:3283`), defers a real `done` during a hold (`:3054-3058`), drops `done` for unknown rows (`:3263`), and lets a non-reader consume commands (`:2878-2883`).
   - Omitting it on the watchdog means commands are never delivered, `lanHint` is never stored (`:2910`), and heartbeat replays count as real events.
5. **The `x-cc-version` string.** A suffix like `-rust` or `-dev` passes the server regex (`S/limits.ts:86`), but `isKnownAtLeast` fails and the phone hides interrupt, reply, allow_mode and answer extras (`api-status/ClaudeCode/ClaudeCodeSessionsClient.swift:948-991,1032-1035`). Presence `pluginVersion` must be strict numeric or it is ignored (`S/presence.ts:94`).
6. **Status classification.** 404/410 are "gone" strikes: two in a row → config deleted → re-pair. 409 `pairing not claimed` is retryable (`S/pairing.ts:946-969`). A pairing-id header with wrong case or whitespace → 404 (`:957-960`). A 200 with `dropped` is a success and must not be retried as a failure.
7. **JSON types inside sealed plaintext.**
   - Required `status`, `title`, `machine` and `label` must be non-null strings (`Shared/CCEnvelopeCrypto.swift:29-33`).
   - `Int` fields (`permissionDetailOmitted`, `bgAgents`, LAN `seq`/`prio`/`port`) must be bare integers, not `3.0`.
   - One type error blanks EVERY session on that computer ("Encrypted session"), or drops the whole LAN `frames` response (`api-status/ClaudeCode/CCLanFrames.swift:115-124`).
8. **Sealed `sid` must equal the clear `sessionId`** on the envelope, LAN frame or state row. A mismatch makes the row unopenable and fails every action gate (`Shared/CCEnvelopeCrypto.swift:631-639`; `ClaudeCodeSessionsClient.swift:1447`).
9. **Blob size budget.** The cap is 3072 base64 chars for envelope blobs, `fallbackBlob` and answers (`S/cc.ts:161`; `S/decision.ts:34-35`). The fit-to-frame logic must measure the final base64 length after serialization. A serializer that emits more bytes (escapes, nulls, float formatting) turns a fitting frame into `400 bad event` / `bad decision`, and a lost decision means an unanswerable hold.
10. **KDF and ECDH details.**
    - Z is the raw 32-byte X coordinate.
    - The K1 HKDF salt is the K0 bytes, with info `"nomo-cc-ratchet-v1|"+pairingId` (lowercase hex).
    - The K_lan salt is EMPTY.
    - The code path uses PBKDF2 with 600k iterations over `words.join("-")` (no channel), salt `"nomo-pair-code-v2|"+pid`.
    - Timestamp units also matter: envelope `ts` is ms (a seconds value is stale-dropped forever after any ms event, `S/cc.ts:245-249`); the answer `ts` is s; the command and LAN `ts` are ms.
    - Wrong values cause a tamper-gate pairing failure or silent undecryptable rows (`Shared/CCEnvelopeCrypto.swift:520-551`; `api-status/ClaudeCode/PairingClient.swift:591-616`; `Shared/CCLanClient.swift:415-422`). Port the plugin's superset `cc-e2e-test-vectors.json` (it includes the `ratchet` KAT); the app's copy does not include it.


---

# Part 2 — Status hooks and shared foundation


Repo `/Users/karrix/nomo-rust-engine`, paths relative to it. `CC_DIR` = `$NOMO_CC_DIR || $HOME/.config/cc-status` (src/core/shared.ts:124; note `||`: an empty NOMO_CC_DIR falls back; an unset HOME yields the literal `undefined/.config/cc-status`).

### Files on disk

| Path | Format | Mode / atomic | Writer | Readers | Lifetime |
|---|---|---|---|---|---|
| `CC_DIR/config.json` (completed) | JSON `{"url","pairingId","pcSecret","e2eKeyB64","machineName"?}` in that order (shared.ts:1805). e2eKeyB64 = base64url no padding, 32 bytes | 0600, atomic; chmod 0600 first (shared.ts:1801) | completePendingPairing (shared.ts:1732); pending form written by `pair` (other slice) | parseConfig/loadConfig (shared.ts:1411, :1444), parsePendingConfig (:1482) | until unpair / removeRevokedConfig (shared.ts:2496) |
| `CC_DIR/config.json` (pending) | `{url,pairingId,pcSecret,qrSecretB64,codeIkmB64?,pcEphPrivB64?,machineName?,createdAt?}`; pending iff no `e2eKeyB64` | 0600 (pair) | pair.ts | hook (stash gate, hook.ts:940), completePendingPairing | replaced on completion |
| `CC_DIR/sessions/<sessionId>.json` | SessionRecord JSON, see below | 0600, atomic | trackSessionAt (hook.ts:573); flushPendingStash (shared.ts:1683); patches: markDoneDeliveredAt/markUpdatePendingAt (outbox.ts), stampPermissionDetailFullAt (shared.ts:2151), settleDecisionHoldRecordAt (shared.ts:2310), watchdog | hook, notify, watchdog, LAN feed, reset, status | deleted on op end (hook.ts:590), lineage retire (hook.ts:813), provisional reconcile (hook.ts:770), watchdog reaps |
| `CC_DIR/sessions/<id>.hold` | `{"blob","at","pid","holdId"?,"requestId"?}` (shared.ts:2198) | 0600, atomic | permission hooks via writeDecisionHoldAt (shared.ts:2238) | hook sessionHoldIsLive (hook.ts:169), LAN feed, watchdog | unlinked by holder (compare-and-clear), and by trackSessionAt on op end (hook.ts:595) |
| `CC_DIR/sessions/<id>.interrupt` | `{"at":<epoch ms>}` | 0600, atomic | watchdog via writeInterruptFlagAt (shared.ts:2374) | Claude status hook (hook.ts:969) | cleared at turn boundaries (hook.ts:966) and op end (hook.ts:596); ignored after 3_600_000 ms; never swept otherwise |
| `CC_DIR/sessions/<id>.devin-allow` | Devin grants (devin-approval slice) | — | devin-approval | — | deleted by forgetAllDevinGrants on pairing completion (shared.ts:1818) |
| `CC_DIR/sessions/*.tmp` | atomicWrite temp `<path>.<pid>.<seq>.tmp` | as target | atomicWrite (shared.ts:2480) | readers skip non-`.json` | unlinked on failure |
| `CC_DIR/pending-event.json` | `{"sessionId","op","prio","blob":{plaintext},"stashedAt","pid"}` (hook.ts:546) | 0600, atomic | stashPendingEvent (hook.ts:552) | flushPendingStash (shared.ts:1629) | one-shot: deleted on flush; stale at ≥600_000 ms |
| `CC_DIR/pair.html` | pairing page | — | pair (other slice) | — | unlinked on completion (shared.ts:1850) |
| `CC_DIR/last-hook-<agent>` | epoch-ms decimal text | atomic, NO mode (umask) | runHook (hook.ts:887) | status-cmd | overwritten every hook |
| `CC_DIR/last-send` | epoch-ms text | atomic, no mode | outbox deliverHookFrame, codex-notify (codex-notify.ts:229) | status | removed by removeRevokedConfig |
| `CC_DIR/last-send-fail` | epoch-ms text | — | outbox traceSendFailure | status | — |
| `CC_DIR/gone-strikes` | small integer text | atomic, no mode | recordGoneStrike (shared.ts:2549) | readGoneStrikes (:2522) | reset = unlink (:2534) |
| `CC_DIR/no-hold` | zero-byte flag | — | approvals command | localApprovalsState (shared.ts:543) | user-toggled |
| `CC_DIR/free-mode` | epoch-ms text | atomic, no mode | markFreeMode (shared.ts:269) | isFreeMode(Sync) (:235/:241), lanBlockedByFreeMode (:254) | cleared on 2xx session route, unpair, revoke, completion with non-suspended claim |
| `CC_DIR/watchdog.pid` | `"<pid> <version>[ <build>]"` | atomic, no mode | watchdog claimSingleInstance (cc-watchdog.ts:4536) | ensureWatchdogStatus (shared.ts:2085), outbox, reset, status, opencode | released by owner (cc-watchdog.ts:4576), reset |
| `CC_DIR/session-trace.log` | one JSON object per line `{"ts","pid",...event}` | appendFileSync mode 0600 (on create) | traceSession (shared.ts:148) | humans/jq, triage | truncated to 0 once per process if > 262_144 bytes |
| `CC_DIR/short-command` | `1` / `0` | — | installer bin/nomo-ai.mjs | terminalCommand (terminal-command.ts:15) | — |
| `CC_DIR/outbox/…` | outbox slice | | sendHookFrame | courier | |
| `$CODEX_HOME|~/.codex/config.toml` | TOML; only top-level `notify = [..]` line rewritten | mode preserved (default 0600), atomic | repairNotifyWiring (notify-wire.ts:204) | Codex | — |
| `…/config.toml.bak-nomo` | first pre-change copy | same mode | repairNotifyWiring (notify-wire.ts:232) | — | never overwritten |
| `$CODEX_HOME/app-server-control/app-server-control.sock` | unix socket (probe only) | — | Codex daemon | codexAppServerSocketAvailable (shared.ts:734) | — |
| transcript (`transcript_path`) | JSONL; first 131_072 bytes read | read-only | — | getPrefix (hook.ts:909) | — |
| `<cwd>/…/.git`, `<gitDir>/HEAD` | git | read-only | — | resolveGitDir/branchFromHead (shared.ts:973/:999) | — |
| `~/.claude/sessions/<pid>.json` | CC's own session file | read-only (parsed here, read by LAN feed) | Claude Code | parseCcSessionFile (session-state.ts:140) | — |

#### SessionRecord — exact serialised order written by trackSessionAt (hook.ts:608-691)

Every key marked `?` is OMITTED (never null/empty) when unknown.

1. `pid` number — process.ppid of the hook (the agent process); fork alias keeps predecessor's pid (hook.ts:1300)
2. `machine` string — `config.machineName ?? hostname()` minus trailing `.local`
3. `label` string — folder display name (basename(cwd) or `"session"`), pinned
4. `folderKey`? string — 12 hex SHA-256 of absolute cwd, pinned
5. `cwd`? string — pinned absolute cwd (local only)
6. `gitDir`? string — cached git dir (local only)
7. `ts` number — Date.now() at write (epoch ms)
8. `transcript` string — `transcript_path` or `""` (fork alias keeps predecessor's)
9. `lastEvent` string — `"sessionStart"` when op start, else status (`working`/`needsAttention`/`done`)
10. `sentDone` boolean — op === "done"
11. `donePending`? `true` — only on op done
12. `op` `"start"|"update"|"done"` (end never written)
13. `prio` 0|1
14. `blob`? string — the sealed blob just sent
15. `agent`? string — omitted for claude
16. `pluginVersion` string — PLUGIN_VERSION (always)
17. `sessionStartedAt`? number (ms)
18. `turnStartedAt`? number (SECONDS)
19. `turnId`? string (Codex)
20. `title`? string — last non-empty
21. `model`? string — last non-empty
22. `pairingId`? string — pairing that sealed `blob`
23. `pendingPlanPicker`? `true`
24. `planPickerVerificationPending`? `true`
25. `planPickerPendingSince`? number (= `ts`) when 23 or 24
26. `dbg`? string (Codex)
27. `origin`? object `{hook_event_name, source?, agent_id?, agent_type?, cwd?, ppid, ppid_command?}` (hook.ts:70) — preserved from the existing record
28. `attentionKind`? `"userInput"`
29. `planFull`? string (≤262_144 code points)
30. `awaitingPrompt`? `true`
31. `lastEnvTs`? number (ms)

Fields NOT written by trackSessionAt (other writers patch them with `{...record, key}`, so a new key lands at the END of the JSON; an existing key keeps its slot): `provisional`, `tuiPid`, `tuiCwd`, `tuiStartedAt`, `doneAttempts`, `retiredAt` (watchdog); `updatePending` (outbox markUpdatePendingAt); `planPickerSettled` (watchdog); `permissionDetailFull` (stampPermissionDetailFullAt); `attentionStalledAt` (permission settle); `stoppedGeneration`, `ownerCheckedAt` (cursor). Interface declaration order (shared.ts:1128) differs from serialised order (e.g. `pluginVersion` is declared 2nd but serialised 16th).

APPEND-LAST rule (shared.ts:1290): a new optional field goes at the END of the interface AND at the END of trackSessionAt's literal; parsing is tolerant (plain JSON.parse). Order only matters for byte-identity/diffs — no reader depends on key order, but tests compare JSON.

Flushed-stash record (shared.ts:1683) order: `pid,machine,label,ts,lastEvent,sentDone,op,prio,blob,agent?,title?,model?,pairingId?` — no `transcript`, `pluginVersion`, folder keys, or `donePending`.

### Network

All bodies `JSON.stringify` (no whitespace). Headers listed in insertion order.

| Request | Where | Headers | Body | Timeout | Status handling |
|---|---|---|---|---|---|
| POST `<url>/v1/cc/event` (hook direct) | outbox.ts:352 via sendHookFrame (hook.ts:1358) | `content-type: application/json`, `x-cc-pairing: <pairingId>`, `x-cc-auth: <pcSecret>`, `x-cc-version: <sealing PLUGIN_VERSION>`, `x-cc-approvals: on|off` | envelope | 2000 ms | outbox.ts:323: 2xx → last-send, reset strikes, done delivered; 404/410 → strike, 2nd = teardown + stderr line; 409/429/5xx → retryable (updatePending for start/update); other → reset strikes; thrown → updatePending + post-failed trace; tier via applyTierFromResponse |
| POST `<url>/v1/cc/event` blob-less provisional end | hook.ts:757 | same 5 | `{"v":2,"sessionId":"codex-pid-<n>","op":"end","prio":0,"ts":<ms>}` | 2000 ms | delivered = `res.ok` → unlink provisional; no tier, no strikes; free mode → no request, unlink |
| `/clear` / companion retire end | hook.ts:809 via sendHookFrame (`queueBehindSession`) | as direct | `{"v":2,"sessionId","op":"end","prio":0,"ts"}` | 2000 ms | outbox semantics; local record unlinked regardless |
| POST `<url>/v1/cc/full` | shared.ts:503 | `content-type`, `x-cc-pairing`, `x-cc-auth`, `x-cc-version` (NO approvals) | `{"v":2,"sessionId","what":"plan"|"permission-detail","blob"}`; sealed `{sessionId,what,requestId?,content,complete}` | 5000 ms | only applyTierFromResponse; never retried |
| POST `<url>/v1/cc/event` (codex-notify) | codex-notify.ts:210 | 5 headers as above (x-cc-version = PLUGIN_VERSION) | envelope | 2000 ms | applyTier; 2xx → last-send + markDoneDelivered. No strike/teardown/updatePending |
| GET `<url>/v1/cc/pair/status?p=<pairingId>` | shared.ts:1743 | `x-cc-auth` | — | opts.fetchTimeoutMs (10_000 default; watchdog 2000) | throw→network, 404→gone, !ok→rejected, JSON body fields `state,phoneNonce,deviceNameEnc,path,phoneEphPub,suspended` |
| POST `<url>/v1/cc/pair/ack` | shared.ts:1824 | `x-cc-pairing`, `x-cc-auth`, `x-cc-version` | none | same | up to 3 tries, 1000 ms gap, retried only on throw |
| POST `<url>/v1/cc/event` (stash flush) | shared.ts:1662 | 5 headers | `{"v":2,"sessionId","op","prio","ts":<now>,"blob"}` | same | applyTier; stop on 2xx or free mode; retries up to ackAttempts |

`config.url` has ONE trailing `/` stripped at parse (shared.ts:1434). `x-cc-approvals` must be exactly `on` / `off` (worker literal-matches).

Sockets: only the 200 ms unix-connect probe of the Codex control socket (shared.ts:688); nothing is sent.

#### Envelope JSON (buildEnvelope, hook.ts:488-503)

`{"v":2,"sessionId":<string>,"op":"start|update|done|end","prio":0|1,"ts":<int ms>,"startedAt"?:<int ms>,"attentionKind"?:"userInput","blob":<base64>}`

- `ts` = nextEnvelopeTs (max(now, floor(lastEnvTs)+1)); codex-notify uses raw `Date.now()`.
- `startedAt` only if finite. `attentionKind` only codex PreToolUse `request_user_input` or override.
- hook SessionEnd = op end WITH blob (status done). Blob-less end = hard delete (retire/reconcile/reaper).

#### Plaintext blob JSON (buildBlob, hook.ts:428-449)

`{"status","title","machine","label","detail"?,"agent"?,"turnStartedAt"?,"model"?,"at"?,"folderKey"?,"branch"?,"sid"?,"pluginVersion",…extra,"plan"?,"dbg"?}`

- `title` always present (may be `""`); `machine`, `label` always present.
- `detail` sits after `label` (historic slot, not append-last).
- `agent` omitted for claude; literal otherwise.
- `turnStartedAt` epoch SECONDS; `at` epoch SECONDS = floor(envelope ts/1000).
- `model` (v0.8.5) sits after `turnStartedAt`, before `at`; omitted when empty. The "append-last model" rule means: new optional keys are added after the existing ones; `model` was appended after `turnStartedAt`, then `at`, `folderKey`, `branch`, `sid`, `pluginVersion` each appended after it in that order. Every producer (watchdog correctives, session-state buildStatePlaintext, codex-remote-input) must use the same slots.
- `sid` = session id (NOM-125) — the phone rejects a blob whose sid ≠ envelope sessionId.
- `pluginVersion` always present from the hook; rebuilt blobs use the RECORD's version (recordVersionField) and omit it if the record has none.
- `extra` (OpenCode/Antigravity) keys go after `pluginVersion`, before `plan`.
- `dbg` only for codex; first sacrifice.
- Pending stash blob: same function, `turnStartedAt` only for UserPromptSubmit, folder derived from cwd.

Truncation units:
- Blob fit: UTF-8 BYTES of `JSON.stringify(blob)` → `ceil((12+bytes+16)/3)*4 ≤ 3008` (shared.ts:298-302).
- `plan`: CODE POINTS (`Array.from`), cap 1800 including marker `"\n…"` (2 code points), binary search for longest fitting prefix (shared.ts:313).
- `dbg`: CODE POINTS, 200 (shared.ts:39, :402).
- `planFull`/full text: CODE POINTS, 262_144 incl. marker `"\n…[truncated]"` (shared.ts:427-449).
- `detail` (request_user_input / computer-use): CODE POINTS, 240 incl. `…` (adapter.ts:65, :97).
- `title`: UTF-16 CODE UNITS (`s.length`, `s.slice`) 80 + word-boundary back-off + `…` (adapter.ts:273, :279) — can split a surrogate pair.
- `branch`: UTF-16 code units, 60 (shared.ts:1012).
- `folderKey`: 12 hex chars.
- Transcript prefix: 131_072 BYTES, decoded UTF-8 (may end in a replacement char).

### Process / OS

stdout/exit contract:

| Entry | stdin | stdout | stderr | exit |
|---|---|---|---|---|
| cc-status (Claude, all events in plugin/hooks/hooks.json) | hook JSON | empty, EXCEPT phone interrupt on PreToolUse / PostToolUse / PostToolUseFailure when `sessions/<id>.interrupt` is fresh: exactly one line (below) + `\n` | empty, except the gone-teardown line from outbox.ts:393 | always 0 |
| cc-status restamped to codex, and codex-status | hook JSON | always empty (Codex adapter `interrupt:"app-server"`, adapter.ts:2479) | gone-teardown line only | 0 |
| codex-notify | none; payload = LAST argv | empty | empty | 0 |

Interrupt lines (hook.ts:207-223), byte-exact:
- PreToolUse: `{"continue":false,"stopReason":"Interrupted from Nomo","hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Interrupted from Nomo"}}`
- PostToolUse / PostToolUseFailure: `{"continue":false,"stopReason":"Interrupted from Nomo"}`

Claude Code acts on the line only after the hook exits; the event is then reported to the relay as a Stop/done. Hook manifest timeouts (not this slice): Claude PreCompact/Elicitation 10 s, PermissionRequest 86400 s; Codex status events 30 s, SessionEnd 3 s (plugin/hooks/codex-hooks.json) — codex-status.ts:13 still claims "SessionEnd is 8s" (stale comment).

Child processes (all `execFileSync`/`spawn` by bare name → PATH lookup):
- `ps -o ppid= -p <pid>` (shared.ts:2584), up to 12 hops; `ps -o args= -p <pid>` (shared.ts:2602); stdio `[ignore,pipe,ignore]`, sync.
- Watchdog spawn: `<runtime> [--config=/dev/null --env-file=/dev/null] <WATCHDOG_PATH>`, detached, stdio ignore, unref (shared.ts:2099-2104). Fence flags only when runtime basename matches `^bun`.
- `codex app-server daemon start` (shared.ts:758, :805), stdio ignore, SIGTERM at 8000 ms (watchdog use only).
Signals: SIGTERM to an outranked live watchdog, at most once per ensure call (shared.ts:2118); kill(pid,0) probes.

Env vars read: `NOMO_CC_DIR`, `HOME`, `NOMO_SKIP_WATCHDOG` (`"1"` disables spawn, shared.ts:2091), `NOMO_RUNTIME` (spawn runtime; no setter found in plugin/scripts), `CODEX_HOME`, `CURSOR_CONFIG_DIR`, `XDG_CONFIG_HOME`, `CURSOR_VERSION`, `DEVIN_PROJECT_DIR`, `CLAUDE_CODE_ENTRYPOINT` (adapter), `NOMO_NOTIFY_DEFER_MS` (codex-notify.ts:72, default 3000), `NOMO_OUTBOX` (outbox). Build define `__NOMO_VERSION__` → PLUGIN_VERSION else `0.0.0-dev`.
Pid/ancestry: hook pid identity = `process.ppid`; provisional match = ppid with ancestor fallback; companion broker = ppid argv must match `/(?:^|[\/\s"'])codex(?:\.exe)?(?:["']?)\s+app-server(?:$|\s)/`, then pid+ancestors argv vs `/(?:^|[\/\s"'=])app-server-broker\.mjs(?:$|[\s"'])/` or `/unix:\/\/[^\s"'<>]*\/cxc-[^/\s"'<>]+\/broker\.sock(?:$|[\s"'])/` (shared.ts:2629-2631).
Platform: no explicit darwin/linux branches in this slice; `isRealTty` encodes macOS `??`.

#### ensureWatchdog — interop contract (fact 4)

- Pidfile `CC_DIR/watchdog.pid` = `"<pid> <version>"` or `"<pid> <version> <build>"` (single spaces, no newline; shared.ts:1985). Old readers `parseInt(raw.trim(),10)` still get the pid; bare `<pid>` = version unknown = older.
- "Ours" (shared.ts:2021): `kill(pid,0)` alive (EPERM counts) AND (`ps -o args= -p <pid>` fails/empty OR output contains substring `cc-watchdog`, shared.ts:1890). A live pid whose argv lacks `cc-watchdog` is treated as a recycled pid: NOT signalled, a new watchdog is spawned beside it.
- Build stamp (shared.ts:1920): FNV-1a 32-bit over the raw bytes of `WATCHDOG_PATH` (the `cc-watchdog.mjs` next to the RUNNING bundle; fallback `../entries/cc-watchdog.ts`), `hash = 0x811c9dc5; hash ^= byte; hash = Math.imul(hash, 0x01000193)`, output `(hash >>> 0).toString(36)`. Unreadable → undefined → comparison falls back to version only.
- Decision (shared.ts:2105-2123): live holder with `version === mine` and builds not both-known-and-different → confirmed (no spawn). Different version and mine does NOT outrank (newer, equal-but-differently-spelled, or unparseable) → confirmed, no spawn. Otherwise SIGTERM holder once, then spawn. Absent/dead/recycled/garbage → spawn, no signal. Return `{confirmed, version?, pid?}`; spawn ⇒ `confirmed:false`.
- Outranking (shared.ts:1958): versionCore strips `+…` then `-…`, splits on `.`, all parts `^\d+$`; numeric compare with missing parts = 0; incumbent version absent ⇒ outranked.
- Watchdog side (cc-watchdog.ts:4516): backs off only if another live ps-verified holder is (same version AND same build) OR strictly newer; otherwise writes its pidfile with its own build. Per-sweep ownership (cc-watchdog.ts:4551) = pidfile pid === own pid AND version === own version (build NOT checked); a non-owner exits.
- Outbox (outbox.ts:41, :416): a hook may queue frames only for a confirmed holder whose version equals the hook's or is ≥ `2.5.4`.
- Upgrade/downgrade matrix: TS 2.5.3 hook vs Rust 2.5.4 helper → not outranked → left alone (good). Rust 2.5.4 hook vs TS 2.5.3 helper → outranks → SIGTERM + spawn (good). SAME version TS and Rust → both builds known and different (FNV of different files) → each side's hook evicts the other's helper on every event (flip-flop) unless the Rust helper's pidfile omits the build field or the stamps are made equal.

### Crypto

- Blob seal (crypto.ts:140-155): AES-256-GCM, 12-byte random IV, no AAD, plaintext = UTF-8 of `JSON.stringify(obj)`; wire = standard base64 (with `=` padding, `btoa`) of `iv ‖ ciphertext ‖ 16-byte tag`.
- Key: `config.e2eKeyB64` base64url (no padding) → 32 bytes (shared.ts:1428-1432).
- Pairing (shared.ts:1769-1785): ikm = qrSecret (16 B) or codeIkm (32 B, when `path:"code"`); K0 = deriveE2EKey(ikm, base64url phoneNonce); K1 = HKDF(ikm=ECDH(P-256 pcEphPriv pkcs8, phoneEphPub), salt=K0, info=`"nomo-cc-ratchet-v1|"+pairingId`) (crypto slice); deviceNameEnc = standard base64 `iv(12)‖ct‖tag` decrypted with K1 via `atob` (shared.ts:1559).
- folderKey = SHA-256(UTF-8 cwd) hex[0:12] (shared.ts:1065). Build stamp = FNV-1a (above; not security).
- Byte-affecting JSON rules: key order is insertion order; `undefined` values are dropped by JSON.stringify (postFullText `requestId`, stampPermissionDetailFull); integers print without `.0`; strings escaped per JSON.stringify (`/` not escaped, non-ASCII emitted raw, lone surrogates as `\udXXX`).

### Timers and constants

| Name | Value | Where |
|---|---|---|
| direct hook POST | 2000 ms | outbox.ts:61 (HOOK_POST_TIMEOUT_MS); reconcile hook.ts:761; notify codex-notify.ts:222 |
| FULL_TEXT_POST_TIMEOUT_MS | 5000 | shared.ts:467 |
| TITLE_SCAN_BYTES | 131_072 | hook.ts:333 |
| INTERRUPT_FLAG_MAX_AGE_MS | 3_600_000 | shared.ts:2367 |
| STATE_HOLD_MAX_AGE_MS (hold TTL) | 600_000 | session-state.ts:37 |
| SESSION_STATE_STALE_MS | 86_400_000 | session-state.ts:31 |
| CC_STATUS_MAX_AGE_MS / future skew / proc-start tol / idle grace | 600_000 / 5000 / 5000 / 3000 | session-state.ts:88/92/98/104 |
| FREE_MODE_TTL_MS | 900_000 | shared.ts:231 |
| GONE_STRIKE_LIMIT | 2 | shared.ts:206 |
| SESSION_TRACE_MAX_BYTES | 262_144 | shared.ts:143 |
| BLOB_FIT_CHARS | 3008 | shared.ts:298 |
| PLAN_BLOB_TEXT_MAX_CHARS / marker | 1800 / `"\n…"` | shared.ts:306-307 |
| DBG_BLOB_TEXT_MAX_CHARS | 200 | shared.ts:39 |
| RECORD_FULL_TEXT_MAX_CHARS / marker | 262_144 / `"\n…[truncated]"` | shared.ts:427/431 |
| FOLDER_KEY_HEX_CHARS | 12 | shared.ts:909 |
| BRANCH_MAX_CHARS | 60 | shared.ts:938 |
| GIT_DIR_WALK_MAX_DEPTH | 64 | shared.ts:944 |
| pidAncestors maxDepth | 12 | shared.ts:2578 |
| PENDING_STASH_STALE_MS | 600_000 | shared.ts:1621 |
| pairing poll timeout / ack attempts / ack gap | 10_000 / 3 / 1000 | shared.ts:1736-1738 |
| CODEX_SOCKET_PROBE_TIMEOUT_MS | 200 | shared.ts:678 |
| daemon start timeout / socket wait / poll | 8000 / 4000 / 250 | shared.ts:761-765 |
| DEFAULT_NOTIFY_DEFER_MS | 3000 | codex-notify.ts:68 |
| OUTBOX_MIN_HELPER_VERSION | "2.5.4" | outbox.ts:41 |
| INTERRUPT_STOP_REASON | "Interrupted from Nomo" | hook.ts:195 |

### Module shape

- `core/hook.ts` exports: `runHook`, `planOp`, `buildBlob`, `buildEnvelope`, `buildPendingStash`, `stashPendingEvent`, `trackSession`, `trackSessionAt`, `sessionOrigin`, `detailForHook`, `isPermissionNotification`, `yieldsToLiveHold`, `sessionHoldIsLive`, `interruptHookOutput`, `clearsInterruptFlag`, `interruptedEventInput`, `transcriptStartMs`, `INTERRUPT_STOP_REASON`, `OpPlan`; re-exports `SESSION_TRACE_PATH`, all of `./adapter`, and `markDoneDelivered*`/`markUpdatePendingAt`/`traceSendFailure` from outbox. Imported by: entries/cc-status.ts (`export *`), entries/codex-status.ts, entries/codex-notify.ts, and core/cursor.ts, core/devin.ts, core/antigravity.ts, core/permission.ts, opencode/plugin.ts (grep before cutting). shared.ts imports hook TYPE-only (`buildBlob` return type for PendingEventStash).
- `core/shared.ts` is inlined into all ten bundles; imports crypto only. Consumers: every entry and most cores. DI seams: `EnsureWatchdogDeps` (pidPath, readPidfile, killPid, spawnWatchdog, version, build, isAlive, commandOf), `WatchdogIdentityDeps`, `CompletePairingOpts` (fetchFn, timeouts, sleep, isAlive, ensureWatchdog, sessionsDir), `CodexDaemonStartDeps`, path params on strike/free-mode/revoke helpers, `*At(sessionsDir, …)` variants for record/hold/flag helpers, `postFullText(fetchFn, trace)`.
- `core/session-state.ts` pure; imports adapter + shared; consumed by lan-frames (and hook for `stateHoldLive`).
- `core/notify-wire.ts` pure except `repairNotifyWiring(deps:{tomlPath,home})`; used by hook (repair) and pair (wiring).
- `core/terminal-command.ts` → status-cmd, reset. `core/bounded-set.ts` → cc-watchdog, lan-listener. `core/icon-data.ts` → pair-page.
- `entries/codex-notify.ts` exports `synthStopInput`, `notifyFallbackTitle`, `runNotify(raw, deferMs, sleep)`.
- Hook calls into outbox: `nextEnvelopeTs` (hook.ts:1276), `sendHookFrame` (hook.ts:809, :1358). Into adapter: `adapterFor`, guards (`cursorHostInvocation`, `devinHostInvocation`, `findProvisionalForPid`), seams `title`, `model`, `interrupt`, `clearPredecessor`, `forkResumePredecessor`, `isChildSessionGhost`, `sessionCreationSuppression`, `isHeadlessInvocation`, `isDesktopInvocation`, `completedTurnWaitState/Evidence`.

### Traps for a rewrite

1. Watchdog identity is a SUBSTRING test on `ps` argv: `cc-watchdog` must appear in the Rust helper's command line (e.g. a `cc-watchdog` subcommand or argv0), or a 2.5.3 TS hook treats the live Rust helper as a recycled pid and spawns a second daemon WITHOUT signalling it (shared.ts:1890, :2027).
2. Same-version TS/Rust builds evict each other on every hook: the build stamp is FNV-1a of the file next to the running bundle, so a Rust helper's stamp can never match a TS hook's. Omit the build field (or make stamps agree) whenever versions are equal across runtimes; note watchdog ownership checks version only (cc-watchdog.ts:4551).
3. Version ordering is numeric per component with `+`/`-` suffixes stripped and absent = older; unparseable = never evict. A lexical compare breaks 2.10 vs 2.9.
4. Interrupt line must be the exact byte string plus one `\n`, written and flushed before exit, and EPIPE must not change the exit code (hook.ts:973). Nothing else may ever reach stdout (Claude parses stdout as one JSON document).
5. Envelope and blob key ORDER and OMISSION are a wire contract (byte-identical frames across producers; phone decoders). Omit unknown optionals entirely; never emit null or `""` (except `title`). Rust serde must preserve insertion order and skip `None`.
6. Number formatting: `ts`, `startedAt`, `lastEnvTs` are integer ms, `at`/`turnStartedAt` integer SECONDS. Emitting `1.0` or mixing units breaks the relay's ts ordering and the island timer.
7. Truncation units differ per field: blob fit by UTF-8 bytes, plan/dbg/fullText/detail by code points, title and branch by UTF-16 code units. Reproduce each exactly or the fit/preview text differs.
8. Order of side effects in runHook: liveness stamp and Codex notify repair BEFORE the pairing gate; interrupt before any suppression or network; record written (with lastEnvTs and pessimistic donePending) BEFORE the frame leaves; full-text upload started before the event send and awaited before exit.
9. Record is rebuilt WHOLE on every hook (that is how updatePending, permissionDetailFull, attentionStalledAt, awaitingPrompt expire). Patching instead of rebuilding keeps stale markers alive. Patch helpers (`{...record, key}`) must keep existing key slots and append new ones.
10. Guard evaluation order matters: Cursor/Devin before the stamp; session-id check before the stamp; companion broker (even for existing records) → /clear retire → fork alias → child ghost → adapter suppression → headless → desktop → clear-untitled. Retired-owner codex markers count as "no record".
11. `/clear` retire unlinks the predecessor record even if the end was not delivered, and must queue behind that session's outbox frames (a blob-less end is the relay's hard delete).
12. Free mode is fail-OPEN for sending (TTL 15 min; future-dated or malformed = Pro) but the LAN gate is sticky on file existence. Only a 403 whose body contains `entitlement suspended` marks it; any 2xx on a session route clears it.
13. Gone strikes are shared with the watchdog, unlocked, and only 404/410 count; everything else (including 401/403/409/5xx) RESETS the streak. codex-notify does not participate at all (no strike, no reset, no updatePending) and stamps `ts` with raw `Date.now()` instead of nextEnvelopeTs — current behaviour, decide deliberately.
14. `parseCcProcStart` must parse as UTC with explicit components; Date.parse-style local parsing shifts by the TZ offset and silently disables the CC-file rules.
15. notify-wire's cheap gate strips ALL backslashes before substring checks (doubly escaped embeds); without it the repair fights another installer on every SessionStart. The rewrite must keep the file's own mode (atomic rename does not inherit it) and write the `.bak-nomo` only once.


---

# Part 3 — Approval holds and the Codex bridge


Repo: `/Users/karrix/nomo-rust-engine`. `CC_DIR` = `$NOMO_CC_DIR` or `$HOME/.config/cc-status` (src/core/shared.ts:124).
The brief's "auto-approval of Nomo's own status commands (byte-exact)" is NOT in this slice: see src/core/devin-approval.ts:136/:178 and
src/core/antigravity-approval.ts:53. Claude/Codex holds have no own-command auto-allow.

### Files on disk

| Path | Format | Mode / write | Writer | Readers | Lifetime |
|---|---|---|---|---|---|
| `CC_DIR/no-hold` | zero-byte flag | 0600 atomicWrite | approvalsCommand `off` (src/core/permission.ts:2739) | runPermissionHook gate (:1998), localApprovalsState (shared.ts:543) for the Codex relay and the `x-cc-approvals` header | removed by `on` (:2744) |
| `CC_DIR/free-mode` | epoch-ms text | written elsewhere (markFreeMode) | applyTierFromResponse after every decision POST (shared.ts:287): 2xx → unlink, 403 + "entitlement suspended" → write | isFreeMode (15 min TTL, shared.ts:229-249) gate at :1998 and codex-remote-input.ts:329; postFullText skip | presence loop (other slice) |
| `CC_DIR/config.json` | pairing config | read-only here | — | loadConfig (shared.ts:1444): uses `url`, `pairingId`, `pcSecret`, `e2eKey`, `machineName?` | — |
| `CC_DIR/sessions/<sid>.json` | SessionRecord JSON | read; patched read-modify-write, 0600 atomic | stampPermissionDetailFull (`permissionDetailFull` key; shared.ts:2165), settleDecisionHoldRecordAt (shared.ts:2310) | readRecord: `ts` (freshness), `title`, `turnStartedAt`, `model`, folder fields, `permissionDetailFull`, `agent`, `sessionStartedAt`, `label`, `machine`, `folderKey` | session slice |
| `CC_DIR/sessions/<sid>.hold` | `{"blob","at","pid"[,"holdId"][,"requestId"]}` key order fixed; hook marker has `requestId` (append-last, NOM-165); Codex relay marker has none | 0600 atomicWrite (shared.ts:2238) | permission.ts:2470 (blob = card + `dbg`), codex-remote-input.ts:430 (blob = card, pid = watchdog) | LAN frames feed + watchdog prune (other slices), clearDecisionHoldAt | compare-and-clear in `finally` (shared.ts:2268); left behind on signal exit/SIGKILL (feed liveness/TTL + watchdog resolve cover it) |
| `CC_DIR/permission-trace.log` | JSONL `{"ts","pid",...event}` | appendFileSync mode 0600, sync, errors swallowed | permission.ts:749 | humans | truncated to 0 once per process if >262144 bytes (:757) |
| `CC_DIR/lan.json` | `{port,lid,createdAt}` | read-only here | watchdog LAN listener | loopback poller (permission.ts:1687) via parseLanState (lan-wire.ts:120) | — |
| transcript (`transcript_path`) | Claude JSONL | read last 64000 bytes per round | — | localAnswerProbe (:169) via readSuffix | — |
| Codex rollout (`transcript_path`) | `rollout-*.jsonl` under `realpath($CODEX_HOME/sessions)` | read first 1 MiB + last 8 MiB | — | loadCodexTurnPolicy (:274) | — |
| `/etc/codex/requirements.toml` | TOML (regex-parsed) | read | — | codexPromptUserRuleMatches (:321) | — |
| Write target `tool_input.file_path` | any | stat, then open O_RDONLY\|O_NONBLOCK only if regular ≤2 MiB; fstat re-check | — | readOverwrittenText (:1111) | — |
| `$CODEX_HOME/app-server-control/app-server-control.sock` | Unix socket | not opened by this slice (proxy child connects) | — | watchdog presence probe (shared.ts:670, other slice) | — |

### Network

#### Claude/Codex hook → worker (`config.url`)
- Common headers `x-cc-pairing: <pairingId>`, `x-cc-auth: <pcSecret>`, `x-cc-version: <PLUGIN_VERSION>` (permission.ts:2219). No `x-cc-approvals` on the hook's routes.
- `POST /v1/cc/decision` (+ `content-type: application/json`), body `{"v":2,"sessionId","requestId","op":"update","prio":1,"ts","blob","fallbackBlob"}`, timeout 6000 ms (:2261). Status handling: 2xx → JSON `{hold:boolean, reason?:string}` (unreadable = not held); any non-2xx = not held, never retried; throw → retry once after 1000 ms unless TimeoutError on a blocking agent. Every response → applyTierFromResponse.
- `GET /v1/cc/decision/{requestId}` (no content-type), timeout = adaptive budget (4000 ms seq 0/1, else 2000–8000 ms). 2xx JSON `{status:"pending"|"answered"|"expired"|"superseded"|…, answerBlob?}`. Non-2xx: 401/403/404/410 ×2 consecutive = give up; others transient. Throw = miss.
- `POST /v1/cc/decision/resolve` body `{"requestId"}`, timeout 3000 ms, result ignored (:2577). Sent only on local-answer, abandoned, stopped exits. NOT sent on answered/released/expired/superseded/give-up/signal.
- `POST /v1/cc/full` (via postFullText, shared.ts:493): headers as above + content-type; body `{"v":2,"sessionId","what":"permission-detail","blob"}`; blob seals `{sessionId, what, requestId, content, complete}`; timeout 5000 ms (shared.ts:467); started before the decision POST, awaited after round 1.
- Answer blob plaintext (phone-authored) `{requestId, decision:"allow"|"allow_always"|"allow_mode"|"deny"|"answer", message?, mode?, answers?:string[], other?:(string|null)[], notes?:(string|null)[]}`.

#### Hook → local LAN listener
- `POST http://127.0.0.1:<lan.json port>/v1/lan`, `content-type: application/json`, body `{"p": encryptBlob(K_lan, {v:1, op:"answer-poll", ts, nonce, payload:{requestId}})}`, timeout 250 ms, every 300 ms (permission.ts:1697). Reply 2xx `{p}` → `{reqNonce, payload:{status, answerBlob?}}`; reqNonce must equal the sent nonce.

#### Codex relay (in watchdog) → worker
- `POST /v1/cc/decision` headers content-type, pc headers, `x-cc-approvals: "on"`; body `{"v":2,"sessionId":<threadId>,"requestId","op":"update","prio":1,"ts","attentionKind":"userInput","blob","fallbackBlob"[,"startedAt"]}`; timeout 15000 ms + abort (codex-remote-input.ts:371). Same `ts` on retry.
- `GET /v1/cc/decision/{id}` pc headers, adaptive budget + abort.
- `POST /v1/cc/decision/resolve` `{"requestId"}`, 15000 ms (codex-remote-input.ts:262). Sent on: ambiguous POST (no response), unparseable 200, app-server delivery failure, exception after hold created, resolvedElsewhere() when a hold was created.

#### Hook stdout decision JSON (exit code always 0)
Claude envelope `{"hookSpecificOutput":H}`; Codex envelope `{"continue":true,"hookSpecificOutput":H}`. One line, trailing `\n`.
- allow: `H = {"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}`
- allow, ExitPlanMode: `"decision":{"behavior":"allow","updatedInput":<tool_input>}`
- deny: `"decision":{"behavior":"deny","message":"Denied from phone"}`; with phone message: `"message":<trim, ≤500 UTF-16 units>`
- allow_always (claude): `"decision":{"behavior":"allow"[,"updatedInput"],"updatedPermissions":[…session-scoped…]}`; codex → plain allow
- allow_mode (claude): `"updatedPermissions":[{"type":"setMode","mode":"acceptEdits"|"auto","destination":"session"}]`; codex → plain allow
- answer (AskUserQuestion): `"decision":{"behavior":"allow","updatedInput":{...tool_input,"answers":{<question text>:<label or "A, B" or typed text>}[,"annotations":{...}]}}`
- Stop (Antigravity dep only): deny with `stopReason`.
- Fall-through (print nothing, exit 0): every gate exit, hold:false, transport failure, released answer, mismatch, unknown verb ×3, expired/superseded, definitive, give-up, local answer, abandoned, signal, exception, unpaired.
- Codex question answers do NOT use stdout: they go to app-server as JSON-RPC response `{"id":<server id>,"result":{"answers":{<qid>:{"answers":[label, "user_note: …"?]}}}}`; deny = `turn/interrupt`.

#### Codex app-server (JSON-RPC over websocket over `codex app-server proxy` stdio)
- Transport: spawn `codex app-server proxy` (no `--sock` from the bridge); send HTTP/1.1 Upgrade (`Host: localhost`, `Sec-WebSocket-Version: 13`, 16-byte random key), require 101 + valid accept; masked client text frames; server frames unmasked text only; ping→pong; close echoed; 1 MiB message cap; 16 KiB handshake cap.
- Client → server requests: `initialize` (clientInfo `{name:"nomo",title:"Nomo Remote Input",version:PLUGIN_VERSION}`, capabilities `{experimentalApi:true,requestAttestation:false}`), then notification `initialized`; `thread/loaded/list {cursor,limit:100}`; `thread/resume {threadId}`; `thread/read {threadId,includeTurns:false}`; `turn/interrupt {threadId,turnId}`; `thread/list` (unused by bridge). Envelope `{method,id,params}` — no `jsonrpc` field. Ids are integers from 1 per client instance.
- Server → client consumed: request `item/tool/requestUserInput` `{threadId,turnId,itemId,questions[{id,header,question,isOther,isSecret,options|null}],autoResolutionMs?}`; notification `serverRequest/resolved {requestId,threadId}`. All other methods ignored.
- Timeouts: RPC 10000 ms; reconnect base 5000 ms (bridge) doubling to 300000 ms cap, 10 consecutive failures → park "stopped".

### Process / OS
- Entry contract: stdin = hook JSON (read fully); stdout = at most one decision line; exit 0 always; `--check` usage; `off|on|status` subcommands (src/entries/cc-permission.ts, codex-permission.ts).
- Host timeouts: Claude PermissionRequest 86400 s; Codex 3600 s (plugin/hooks/*.json).
- Env read: `CURSOR_VERSION` (defined ⇒ Cursor, adapter.ts:1011), `DEVIN_PROJECT_DIR` (adapter.ts:1025), `NOMO_CC_DIR`, `HOME`, `CODEX_HOME` (shared.ts:622). argv scanned for `test` / `*.test.ts` (lan-wire.ts:175) to disable live-state writes.
- Hook stdin fields read: session_id, tool_name, tool_input, agent_id, agent_type, transcript_path, permission_mode, turn_id (codex), permission_suggestions, cursor_version (presence).
- Signals: SIGTERM/SIGINT/SIGHUP handled → trace + exit(0) (finally skipped). uncaughtException/unhandledRejection → trace + exit(0). No parent-death detection for claude/codex.
- Child process: only `codex app-server proxy` (codex-proxy-transport.ts:68), PATH-resolved, stdio pipes; killed with default signal on finish; stderr tail 4096 chars kept for error text.
- `hostname()` minus `.local` when config.machineName absent; `process.pid` stamped into the marker and dbg.
- No platform branches in this slice.

### Crypto
- encryptBlob: AES-256-GCM, random 12-byte IV, output base64(IV ‖ ciphertext ‖ 16-byte tag), plaintext = `JSON.stringify(obj)` UTF-8 (crypto.ts:152). decryptBlob throws on tag failure (→ fail open).
- K_lan = HKDF-SHA256(ikm = e2eKey, salt = empty, info = `"nomo-lan-v1|" + pairingId`, 32 bytes) (crypto.ts:30, :85). Loopback nonce = base64url-no-pad of 16 random bytes.
- Sealed length = `ceil((12 + bytes + 16)/3)*4`; fit target 3008 chars (worker cap 3072) (shared.ts:298-302).
- Websocket accept = base64(SHA-1(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")).
- Key order of every sealed object matters to the iOS decoder (append-last discipline); see Traps.

### Timers and constants
| Name | Value | Where |
|---|---|---|
| POST_FIRST_CONTACT_TIMEOUT_MS | 6000 | permission.ts:111 |
| POST_MAX_ATTEMPTS / POST_RETRY_PAUSE_MS | 2 / 1000 | decision-poll.ts:147-149 |
| HOLD_RETRY_DELAY_MS / FRESH_SESSION_MS | 4000 / 60000 | permission.ts:195, :201 |
| POLL_INTERVAL_MS / POLL_JITTER_MAX_MS | 3000 / 500 | decision-poll.ts:26, :30 |
| POLL_FIRST_CONTACT_TIMEOUT_MS / POLL_TIMEOUT_MS / CEILING | 4000 / 2000 / 8000 | decision-poll.ts:91, :44, :50 |
| POLL_BUDGET_LATENCY_FACTOR / POLL_LATENCY_SAMPLES | 3 / 5 | decision-poll.ts:55, :60 |
| WORKER_DECISION_STALE_MS (mirror) | 30000 | decision-poll.ts:72 |
| MAX_CONSECUTIVE_MISSES | 100 | decision-poll.ts:165 |
| DEFINITIVE_POLL_STATUSES / MAX_DEFINITIVE_POLL_FAILURES | {401,403,404,410} / 2 | decision-poll.ts:173-176 |
| MAX_UNKNOWN_ANSWER_READS | 3 | permission.ts:208 |
| resolve POST timeout (hook) | 3000 | permission.ts:2579 |
| LOCAL_ANSWER_TAIL_BYTES | 64000 | permission.ts:155 |
| CODEX_POLICY_TAIL_BYTES / CODEX_ROLLOUT_HEAD_BYTES | 8 MiB / 1 MiB | permission.ts:213-214 |
| DENY_MESSAGE_MAX / ANSWER_MAX | 500 / 500 | permission.ts:370, :376 |
| GRANT_LITERAL_MAX / GRANT_MAX | 80 / 240 | permission.ts:469-470 |
| DIFF_CONTEXT_LINES / DIFF_MAX_EDITS / DIFF_MAX_WORK | 3 / 2000 / 4,000,000 | permission.ts:998-1004 |
| OVERWRITE_DIFF_MAX_BYTES | 2 MiB | permission.ts:1104 |
| DIFF_LINE_MAX / DIFF_PREVIEW_MAX_CHARS | 240 / 1400 | permission.ts:1184-1187 |
| QUESTION_TEXT_MAX / LABEL_MAX / DESCRIPTION_MAX / PREVIEW_MAX | 240 / 60 / 600 / 600 | permission.ts:1305-1322 |
| QUESTION_DESCRIPTION_LADDER | 400,280,200,160,120,80 | permission.ts:1318 |
| MAX_DETAIL_CHARS | 20000 | permission.ts:1427 |
| BLOB_FIT_CHARS | 3008 | shared.ts:298 |
| RECORD_FULL_TEXT_MAX_CHARS | 262144 | shared.ts:427 |
| FULL_TEXT_POST_TIMEOUT_MS | 5000 | shared.ts:467 |
| FREE_MODE_TTL_MS | 900000 | shared.ts:231 |
| TRACE_MAX_BYTES | 262144 | permission.ts:725 |
| LOOPBACK interval / timeout / max errors | 300 / 250 / 5 | permission.ts:1615-1621 |
| Entry flush bound | 1000 ms unref'd | cc-permission.ts:37 |
| Codex relay POST_TIMEOUT_MS | 15000 | codex-remote-input.ts:37 |
| Codex relay ANSWER_MAX | 500 | codex-remote-input.ts:38 |
| Bridge LOADED_PAGE_SIZE / RECONNECT_DELAY_MS | 100 / 5000 | codex-remote-input-bridge.ts:34-35 |
| Client defaults reconnect / max delay / attempts / RPC timeout | 1000 / 300000 / 10 / 10000 | codex-app-server-client.ts:160-163 |
| Proxy max buffer / handshake / frame header | 1 MiB / 16 KiB / 10 | codex-proxy-transport.ts:12-15 |
| renderableCodexUserInput question count | 1–3 | codex-user-input-shape.ts:32 |

### Module shape
- permission.ts exports used elsewhere: `runPermissionHook(deps, agent)` (entries; opencode, antigravity, devin adapters call it with deps), `approvalsCommand`, `POST_FIRST_CONTACT_TIMEOUT_MS`, `HOLD_BLOCKS_DIALOG`, `localAnswerProbe`, `NO_HOLD_PATH`/`BLOB_FIT_CHARS`/`sealedBlobChars` re-exports, `buildPermissionSummary`, `buildPermissionDetail`, `buildPermissionQuestions`, `fitPermissionDetail`, `capPermissionWireText`, `PERMISSION_QUESTION_LABEL_MAX`, `answerExtrasAccepted`, `extrasArray` (codex-remote-input), `isQuestionTool`, `OPENCODE_QUESTION_TOOL`, grant helpers (`grantEntry`, `joinGrant`, `tildePath`, `foldersGrant`, `claudeGrantText`, `sessionScopedSuggestions`), diff helpers (`parseV4APatch`, `buildPermissionDiff`, `fitPermissionDiff`, `OVERWRITE_DIFF_MAX_BYTES`), Codex policy helpers, `createLoopbackAnswerPoller`, `defaultWriteHold`, `TRACE_PATH`.
- `PermissionHookDeps` (permission.ts:1853) is the DI seam: fetchFn, readInput, loadConfigFn, readRecordFn, stampDetailFullFn, writeHoldFn, clearHoldFn, settleHoldRecordFn, holdPid, holdId, detail, grant, cardExtra, loadCodexTurnPolicyFn, codexRequirementsPath, sleep, emit, now, randomUUID, jitter, noHoldPath, freeModePath, delegate, pollIntervalMs, trace, lanStatePath, lanFetchFn, lanSleep, lanIntervalMs, readTailFn, deadlineAt, stopRequested, stopReason, abandoned. Claude/Codex entries set only `emit`.
- permission.ts imports: hook.ts (runHook, buildBlob), shared.ts, crypto.ts, adapter.ts (adapterFor, claudeTailPendingApproval, cursorHostInvocation, devinHostInvocation), decision-poll.ts, lan-wire.ts (deliberately not lan-listener).
- decision-poll.ts: pure constants + createPollBudget; imported by permission.ts and codex-remote-input.ts (and per its header the LAN listener's answer echo).
- codex-remote-input.ts exports `startCodexRemoteInput`, `codexAnswersFromPhone`, `resolveOnRelay` (also used by the watchdog's LAN answer echo). Deps seam `CodexRemoteInputDeps` (:54). Imports lan-listener's `lanAnswerStore` singleton (peek/waiter).
- codex-remote-input-bridge.ts: `CodexRemoteInputBridge` built by the watchdog bridge supervisor (src/entries/cc-watchdog.ts:4310-4321); options seam createClient / startRemoteInputFn / onError.
- codex-app-server-client.ts: `CodexAppServerClient` with injected transportFactory/timers/now; codex-proxy-transport.ts: `CodexProxyTransport` (spawnProxy/randomBytes seams), `CODEX_PROXY_STDOUT_ENDED` (matched by watchdog).
- codex-user-input-shape.ts: `renderableCodexUserInput`, used only by codex-remote-input.

### Traps for a rewrite
1. Key order is wire contract. `{...base, status:"decisionPending", …}` overrides `status` IN ITS ORIGINAL POSITION (JS spread), then appends the permission tail in frozen order; `permissionGrant` and cardExtra are moved to the very end by permissionFrame; Codex envelope must emit `continue` before `hookSpecificOutput`; allow_always key order is behavior, updatedInput, updatedPermissions; `destination:"session"` overwrites in place if present. A map type that sorts or reorders keys breaks iOS decoding and the "byte-identical frozen line" tests.
2. Fit arithmetic must match JSON.stringify byte counts exactly (UTF-8 of JS-escaped JSON: control chars as `\uXXXX`, `/` unescaped, non-ASCII raw). Caps count Unicode code points (Array.from), but the deny-message slice (500) and the summary command truncation (80) slice UTF-16 code units; `answer.length > 500` and `raw.length` checks are UTF-16 lengths too.
3. Fail-open is absolute: nothing but one decision line ever reaches stdout; every error path exits 0 silently. Trace never holds error messages (class + code + pos digits only).
4. Fresh POST ts must be strictly increasing within a hook (`max(now, last+1)`); the Codex relay intentionally reuses the same ts on its retry.
5. A TimeoutError on the decision POST is never retried for blocking agents; a fast failure is retried once; any HTTP status is final. The did-it-land probe runs only when no POST got a response.
6. Adaptive budget feeds only COMPLETED round trips (ok or not); throws must not inflate it; seq 0/1 use the 4 s floor; ceiling 8 s is bounded by the worker's 30 s staleness.
7. The release rule: a bare allow on AskUserQuestion (and `question` only for opencode) must emit NOTHING; partial/ambiguous/over-length answers must release, never slice or guess. Answer keys are the ORIGINAL question text; labels re-expanded from the 60-code-point capped form; whole-string match before splitting on commas.
8. Unknown verbs keep polling, but the same answered blob 3 times releases (answered records are terminal for 24 h).
9. Ordering on exit: settle the record BEFORE unlinking the marker, and only if the marker is still ours (pid, and holdId when both present). Signal handlers call exit inside the handler, so `finally` does not run — the marker's `requestId` exists so the watchdog can retire the card.
10. Before failing open on a terminal worker status, consult the LAN answer once (hook: loopback settle(); relay: in-process store) — the LAN answer's own resolve echo is what makes the worker say `superseded`.
11. The LAN loopback ticker must never delay or reorder the worker poll; it races the unchanged sleep, delivers at most one answer, and gives up after 5 errors with one trace line.
12. Local-answer latch: never release on the first read; unreadable transcript never releases; only AskUserQuestion/ExitPlanMode for claude.
13. Write-diff file read must not block on FIFOs/devices (stat, O_NONBLOCK open, fstat re-check) and must reject non-UTF-8/NUL; Myers caps keep it bounded.
14. Large stdout lines (ExitPlanMode echo) must be fully flushed before exit; the TS fix exits from the write callback with a 1 s bound.
15. App-server: identities are connection-epoch scoped; answers are validated against exact labels unless isOther/options null; interrupt attribution is marked BEFORE sending; `serverRequest/resolved` for another thread must not clear a live request; proxy error string `Codex app-server proxy stdout ended` is matched by substring elsewhere.


---

# Part 4 — Agent adapters, activity scanner, focus, presence


Paths relative to /Users/karrix/nomo-rust-engine. `CC_DIR` = `$NOMO_CC_DIR` or `$HOME/.config/cc-status` (src/core/shared.ts:124).

### Files on disk

#### Written by this slice (all under CC_DIR, all via shared `atomicWrite` = write `<path>.<pid>.<seq>.tmp` with mode, then rename; shared.ts:2473)

| File | Format | Mode | Writer | Readers / lifetime |
|---|---|---|---|---|
| `activity-days.json` | JSON, key order: `{"v":1,"lastUpload":<ms>,"lastHash":"<sha1 hex>","lastPairing":"<pairingId>","lastVersion":"<PLUGIN_VERSION>","tz":"<IANA>","days":[…]}`; each day `{"d":"YYYY-MM-DD","a":"claude|codex|opencode|devin|antigravity","s":<int>,"t":<int>,"b":"<base64 of 36 bytes = 48 chars>","u":{"<model>":{"i","o","cw","cr","r"?}}, then ONLY for hot rows "k":[h12…],"ss":[h12…],"ko":{"<h12>":[o,r] or o}}`. The Rust engine adds, each only when it has something: header `"nextUploadSec":<3600..21599>` after `lastVersion`; per hot row `"q":[[quarter,model,i,o,cw,cr,r],…]` (sorted) and `"kq":{"<h12>":<quarter>}` (a Claude reply's first quarter hour, kept about 2 h). Older engines ignore and drop them. | 0600 | serializeState activity.ts:192, saved activity.ts:664-667 (days FIRST, then cursor) | parseState activity.ts:200. Rows > 400 days deleted, < 40 days frozen (k/ss/ko/q/kq dropped) by freeze activity.ts:183. Never deleted as a whole. |
| `activity-cursor.json` | JSON object `{ "<abs path>": {"ino":<num>,"offset":<bytes>,"cx"?:{"sid":"<uuid>","m"?:"<model>","sub"?:1,"parent"?:"<id>","fork"?:"<id>","skip"?:1}} }` (Rust engine: also `"rec"?`, the usage record still waiting for its `token_count`, and `"total"?`, the last row's running total); antigravity entries `{"ino":<num>,"offset":0,"fp":"<size>:<mtimeMs>:<walSize|0>:<walMtimeMs|0>"}` | 0600 | runActivityCycle save activity.ts:666 | Entries for paths not seen in a scan are deleted (activity.ts:599). Corrupt → `{}`. Correctness never depends on it (dedupe). |
| `machine-id` (next to activity-days.json: `${dirname(daysPath)}/machine-id`) | bare lowercase v4 UUID text, no newline | 0600 | loadMachineId activity.ts:72 | Re-generated when missing/invalid. Survives unpair/re-pair. |
| `free-mode` | epoch-ms text | default (atomicWrite without mode) | markFreeMode shared.ts:269 called from presence.ts:137; cleared (unlink) presence.ts:138 | other slices (isFreeMode, TTL 15 min). |

#### Read by this slice

| Source | Path pattern | What is read |
|---|---|---|
| Claude transcript (hook seams) | `transcript_path` from stdin | 128 KiB tail for ai-title (adapter.ts:170), 64 KiB tail for model (adapter.ts:386); head prefix supplied by hook slice. Lines: `{"type":"ai-title","aiTitle"}`, `{"type":"user","isMeta"?, "message":{"content": string or [{type:"text",text}]}}`, `{"type":"assistant","isSidechain"?,"message":{"model","content":[{type:"tool_use",id,name}]}}`, user `tool_result` parts `{type:"tool_result",tool_use_id}`. |
| Claude transcripts (activity) | every `*.jsonl` (recursive) under `$HOME/.claude/projects`, `$HOME/.config/claude/projects`, each `CLAUDE_CONFIG_DIR` entry `/projects`, and `$HOME/Library/Application Support/Claude/local-agent-mode-sessions/**/.claude/projects` (activity.ts:430) | assistant: `timestamp`, `sessionId`, `requestId`, `message.id`, `message.model`, `message.usage.{input_tokens,output_tokens,cache_creation_input_tokens,cache_read_input_tokens,output_tokens_details.thinking_tokens}`; user: `type`, `userType=="external"`, `isMeta`, `isSidechain`, `isCompactSummary`, `uuid`, `message.content` (text looked at only for NON_PROMPT prefixes). Raw-line pre-filters are the NO-SPACE forms `"type":"assistant"`, `"type":"user"`, `"userType":"external"`. |
| Codex session index | `$CODEX_HOME/session_index.jsonl` (CODEX_HOME non-empty else `$HOME/.codex`, shared.ts:622) | 128 KiB tail; rows `{"id","thread_name","updated_at"}`. |
| Codex rollouts | `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl` (+ `archived_sessions/**` and `.jsonl.zst` for activity) | session_meta `payload.{cwd,originator,source,forked_from_id,source.subagent.thread_spawn.parent_thread_id}`; turn_context `payload.model`; event_msg payload.type ∈ task_started(turn_id)/task_complete/turn_aborted/user_message(message)/exec_approval_request/apply_patch_approval_request/exec_command_end/patch_apply_end/agent_message(message, phase)/token_count(info.last_token_usage.{input_tokens,cached_input_tokens,output_tokens,reasoning_output_tokens,cache_write_input_tokens}, info.total_token_usage.total_tokens); response_item payload.type ∈ function_call(name, arguments JSON string)/function_call_output/custom_tool_call_output/message(role, phase, content[{type:"output_text",text}]). Tail sizes: 8 KiB turn state/interrupt/pending (watchdog), 64 KiB plan picker + model, 64 KiB head for session_meta. |
| Codex config | `$CODEX_HOME/config.toml` | root-section `model = …` only. |
| Codex SQLite | `$CODEX_HOME/state_5.sqlite` table `threads(id, rollout_path, created_at[s], tokens_used, model, source)`; `$CODEX_HOME/thread_history_1.sqlite` table `thread_turns(thread_id, turn_id, started_at[s])` | via openReadOnly (activity.ts:520, :537). |
| OpenCode SQLite | `${XDG_DATA_HOME or $HOME/.local/share}/opencode/opencode.db`: `message(id, session_id, time_created[ms], data JSON{role, modelID, time.completed, tokens{input,output,reasoning,cache{read,write}}})` + `session(id, parent_id)`; `session_message(id, session_id, time_created[ms], type, data JSON{model.id, time.completed, tokens…})` + `session_v2(id, parent_id)` | activity.ts:577-578 |
| Devin SQLite | activity: `${XDG_DATA_HOME or $HOME/.local/share}/devin/cli/sessions.db`; adapter seams: `$HOME/.local/share/devin/cli/sessions.db` (no XDG!) | tables `sessions(id, hidden, model, title, working_directory, main_chain_id)`, `message_nodes(row_id, session_id, node_id, created_at[s], chat_message JSON)`. |
| Antigravity SQLite | activity: `$HOME/.gemini/{antigravity,antigravity-cli,antigravity-ide}/conversations/<uuid>.db` tables `steps(idx, step_type, metadata BLOB)`, `trajectory_metadata_blob(data BLOB)`, `gen_metadata(idx, data BLOB)` (protobuf). Adapter: `$HOME/.gemini/{antigravity,antigravity-cli}/conversation_summaries.db` table `conversation_summaries(conversation_id PK, title, status, last_modified_time, last_user_input_time, not_fully_idle)`; transcripts `<dir>/brain/<id>/…` first line `{"type":"USER_INPUT","content"}` (16 KiB head). | |
| Cursor SQLite | darwin `$HOME/Library/Application Support/Cursor/User/globalStorage/state.vscdb`; win32 `%APPDATA%/Cursor/…`; else `${XDG_CONFIG_HOME or $HOME/.config}/Cursor/…`; table `cursorDiskKV(key, value)` key `composerData:<conversation_id>`, only `$.name` extracted in SQL. | adapter.ts:2590, :2619 |
| Session records | `CC_DIR/sessions/*.json` (presence) | `op`, `lastEvent`, `agent`, `pluginVersion`. Watchdog-passed SessionRecord fields used by locate/discovery: `pid`, `tuiPid`, `retiredAt`, `agent`, `transcript`, `origin.cwd`, `sessionStartedAt`, `title`, `provisional`, `ts`, `lastEvent`. |
| Temp copies | `$TMPDIR/nomo-sql-XXXXXX/c.db(+-wal)` (adapter.ts:2661), `$TMPDIR/nomo-agy-XXXXXX/c.db(+-wal)` (adapter.ts:2790), `$TMPDIR/nomo-ro-XXXXXX/db.sqlite(+-wal)` (activity.ts:414) | always removed (`rmSync recursive force`) in finally / on close. -shm never copied. |

#### Activity incremental-scan algorithm (old files must be read unchanged)
1. Load state (parseState) and cursor (JSON or `{}`) — activity.ts:660-662.
2. For each JSONL: `stat`; reuse cursor entry iff `prev.ino === st.ino && st.size >= prev.offset` (else `{ino, offset:0, cx:{sid: prev.cx.sid}}` if prev had cx). Non-zst: stream `[offset, size-1]` in 2 MiB chunks, split on byte 0x0A, keep partial tail in a Buffer carry, `offset = byte after last newline`. Lines decoded UTF-8, empty lines skipped, `\r` not stripped. zst: if same and `offset === size` skip, else decompress whole, feed all lines, `offset = compressed size` (activity.ts:344-374).
3. Cursor key = path string as listed (`<root>/<relative>`); Claude realpath only dedupes across roots.
4. Each event → addEvent: day/minute via pinned tz; dedupe on `h12(id)` = first 12 chars of standard base64(sha1(id)) in the row's `k` set, also checked on ±1 calendar-day rows (string date arithmetic via Date.UTC). Claude repeats grow output/reasoning via `ko`.
5. Event ids: `cc:<message.id>:<requestId>` | `cc:<sessionId>:<timestamp>` | `cc:u:<uuid>` | `cc:u:<sid>:<timestamp>` | `cx:t:<turn_id>` | `cx:t:<sid>:<timestamp>` | `cx:u:<sid>:<total_tokens>` | `cx:th:<thread id>` | `oc:<message id>` | `dv:<request_id>` | `dv:u:<message_id>` | `dv:u:<sid>:<row_id>` | `ag:<uuid>:<gen idx>` | `ag:t:<uuid>:<step idx>`. Session ids are hashed with h12 into `ss`.
6. SQLite readers re-query with `since = now − 40 d` once any row exists for that agent, else 0 (full history). Codex/Devin compare against SECONDS, OpenCode against MILLISECONDS; Antigravity is fingerprint-gated, not time-bounded.
7. Every 256 MiB read → save (days then cursor). End: prune cursor of unseen paths; freeze; upload; save.
   Quarter hours (Rust engine only): the same event also adds its tokens to `q` at its UTC quarter hour; a Claude reply's growth goes to its FIRST line's quarter (`kq`), or the growing line's when unknown. None for a guessed time: `cx:th:` (the thread's start) and an `ag:` generation dated by its conversation's start. `u` is never computed from `q`.
8. Day bucketing: zone = `state.tz` (pinned at first state creation; old files without tz adopt current zone once). 5-minute slot index = floor(minuteOfDay/5), 288 bits MSB-first in 36 bytes.

### Network

- **Activity upload** (activity.ts:621-631): `POST ${config.url}/v1/cc/full`; headers exactly `content-type: application/json`, `x-cc-pairing: <config.pairingId>`, `x-cc-auth: <config.pcSecret>`, `x-cc-version: <PLUGIN_VERSION>`; body `JSON.stringify({v:2, sessionId:"activity", what:"activity", blob})`; `AbortSignal.timeout(15000)`. `res.ok` → success; anything else / throw → not sent, state untouched. No tier/free-mode handling on this route.
  - Plaintext payload (activity.ts:222-232): `{"v":1,"gen":<now ms>,"tz":"<IANA>","days":[{"d","a","s","t","b","u":[{"m","i","o","cw","cr","r"?}]}],"mid"?}` — days sorted by `d` then `a`; `u` entries in object insertion order of models; trimmed oldest-first while `JSON.stringify(days).length > 900000`.
  - Rust engine: a hot day also carries `q` after `u`. `q` gets the room the day rows leave and never less than 300 000 characters, newest rows first, a row whole or not at all; then the oldest days are dropped as above.
  - Rust engine: a 2xx answer may carry `nextUploadSec`: clamped to 3600..21600, anything else = 21600, stored. Under 6 h an upload goes with the hourly kick nearest that time, also with unchanged rows.
- **Presence** (presence.ts:110-121): `POST ${config.url}/v1/cc/presence`; same four headers; body `{"coding":[…],"waiting":<bool>}` plus `"agent","pluginVersion"` (appended after) unless refused; `AbortSignal.timeout(5000)`. Status handling: 2xx → `tier` from JSON body ("free"/"pro"/other→null); 400 when version keys were sent → refuse version keys for 6 h (module-level variable, in-memory) and resend once immediately without them; 403 + body contains `entitlement suspended` → "free"; 410 → "gone"; 404 with JSON `{"error":"not found"}` → "gone"; 404 otherwise, 409, 429, 5xx, network → null.
- No sockets in this slice.

### Process / OS

| Command (exact argv) | Where | Exec | Parse |
|---|---|---|---|
| `ps -axo pid=,tty=,args=` | adapter.ts:1517 (runPs: discovery + codex locate), terminal-focus.ts:487 (herdr client scan, 4 s timeout) | promisified execFile, PATH `ps`, no timeout in adapter | `^\s*(\d+)\s+(\S+)\s+(.*)$` per line (terminal-focus uses `.+` and splits on `\r?\n`). |
| `ps -p <pid> -o lstart=` | adapter.ts:1546 (discovery startedAt) | execFile | `Date.parse(stdout.trim())` — local-time "Wed Jul 30 02:14:07 2026"; NaN → undefined. |
| `ps -o lstart= -p <pid>` | adapter.ts:1667 (locate start-time) | execFile | same. |
| `ps -o tty= -p <pid>` | adapter.ts:1655, terminal-focus.ts:429 | execFile | trimmed; "" → undefined. Real tty = not "", "??", "?", "-" (shared.ts:2570). |
| `ps -o ppid= -p <pid>` (loop ≤12, stop at ≤1 or cycle) | shared.ts:2578 pidAncestors | execFileSync, stderr ignored | parseInt. |
| `ps -o args= -p <pid>` | shared.ts:2600 pidCommand | execFileSync | trimmed; "" → undefined. |
| `lsof -a -p <pid> -Fn` | adapter.ts:1193 | execFile | first `n…` line whose basename is `rollout-*.jsonl`. |
| `lsof -a -p <pid> -d cwd -Fn` | adapter.ts:1525 | execFile | first line starting `n` → path. |
| `/usr/bin/sqlite3` (darwin, if exists) else `sqlite3` with `-init <os.devNull> -batch -noheader -list [-readonly] <db> <sql>` | adapter.ts:2647-2649 | execFileSync, timeout 300 ms, maxBuffer 65 536, stdio [ignore, pipe, ignore], env passed (default process.env) | whole stdout whitespace-collapsed. Copy fallback drops `-readonly`; last resort target `file:<encodeURIComponent per segment>?immutable=1` with `-readonly`. |
| same bin with `-init <devNull> -batch -noheader -list -separator \t <tmp copy> <sql>` | adapter.ts:2795-2797 (antigravity run states) | execFileSync, timeout 300 ms, maxBuffer 1 048 576 | split `\n` then `\t`: id, status, mod ms, input ms, nfi. |
| `osascript -e <script>` | terminal-focus.ts:422 | execFile, timeout 4000 ms | stdout trimmed; "ok"/"none". |
| `herdr pane list` / `herdr tab focus <tab_id>` | terminal-focus.ts:455, :476 | execFile, timeout 4000 ms, PATH | JSON `result.panes[]`; tab focus: exit code only. |

- Signals: `process.kill(pid, 0)` liveness only (shared.ts:2557; EPERM = alive). No signals sent by this slice.
- Env vars read: `HOME`; `NOMO_CC_DIR`; `CODEX_HOME`; `CURSOR_CONFIG_DIR`; `XDG_CONFIG_HOME` (cursor db non-darwin); `APPDATA` (win32); `XDG_DATA_HOME` (activity opencode/devin roots); `CLAUDE_CONFIG_DIR` (comma-separated, activity only); `CLAUDE_CODE_ENTRYPOINT` (`claude-desktop` = desktop; read at adapter.ts:2358, :2369); `CURSOR_VERSION` (presence = Cursor host); `DEVIN_PROJECT_DIR` (Devin host); `TZ` indirectly via Intl.
- Platform branches: terminal focus is darwin-only (terminal-focus.ts:521); sqlite3 absolute path only on darwin (adapter.ts:2647, :2793); cursor db dir darwin/win32/else (adapter.ts:2592-2594); `ps -axo`/`lstart` are BSD-style (also accepted by procps); claudeRoots probes the macOS agent-mode path on every platform (harmless when absent); win32 `ps` absent → pidAncestors/pidCommand return nothing (entrypoint env is the only desktop signal there).
- Runtime-dependent: `zlib.zstdDecompressSync` (Node ≥22.15/23.8; Bun) gates `.jsonl.zst`; `bun:sqlite` vs `node:sqlite` (Node ≥22.5) gates every SQLite reader in activity (adapter's lookups use the sqlite3 CLI instead).
- Host contract: none of these modules write stdout. Cursor/Devin host detection makes the Claude entries exit silently (enforced in hook.ts/permission.ts).

### Crypto

- Activity blob: `encryptBlob(config.e2eKey, payload)` (crypto.ts:152): AES-256-GCM, random 12-byte IV, plaintext = `JSON.stringify(payload)` (key order matters for the phone only via field names, but the hash below depends on bytes), output `base64(iv || ciphertext || 16-byte tag)`.
- `h12(s)` = `sha1(s)` → standard base64 (`+/`, padded) → first 12 chars (activity.ts:97). Stored ids in `k`/`ss`/`ko` keys depend on this exact encoding.
- `payloadHash` = sha1 hex of `JSON.stringify(payload.days)` after trimming (activity.ts:604); compared with `lastHash` from the file, so a port must serialize days byte-identically (key order `d,a,s,t,b,u[,q]` and `m,i,o,cw,cr[,r]`, JS number formatting) or it will re-upload once (harmless but breaks "unchanged rows skip").
- Machine id: `crypto.randomUUID()` v4.

### Timers and constants

| Name | Value | Where |
|---|---|---|
| USER_INPUT_DETAIL_MAX | 240 code points | adapter.ts:65 |
| TITLE_TAIL_BYTES / INDEX_SCAN_BYTES | 128 KiB | adapter.ts:170, :219 |
| TITLE_MAX | 80 (+ "…" ≤81) | adapter.ts:273 |
| ai-title cap | slice(0,80), no ellipsis | adapter.ts:145 |
| MODEL_TAIL_BYTES | 64 KiB | adapter.ts:386 |
| CODEX_ROLLOUT_IDLE_SILENCE_MS | 30 000 | adapter.ts:1148 |
| TURN_STATE_TAIL_BYTES | 8 KiB | adapter.ts:1169 |
| PLAN_PICKER_TAIL_BYTES / ROLLOUT_META_HEAD_BYTES | 64 KiB | adapter.ts:1173, :1240 |
| ROLLOUT_SCAN_MAX_DAYS / MAX_HEADS | 10 day dirs / 40 heads | adapter.ts:1234-1235 |
| CURSOR_TITLE_REPAIR_MS | 120 000 | adapter.ts:2600 |
| CURSOR_TITLE_TIMEOUT_MS (all sqlite3 runs) | 300 ms | adapter.ts:2602 |
| model caps (cursor/antigravity/devin) | 80 | adapter.ts:2584, :2721, :2905 |
| antigravity first-prompt head | 16 384 B | adapter.ts:2843 |
| HOT_DAYS / MAX_DAYS | 40 / 400 | activity.ts:51-52 |
| UPLOAD_EVERY_MS (Rust: UPLOAD_EVERY_SEC, 1 h to 6 h as the relay asks) / REFRESH_EVERY_MS | 6 h / 7 d | activity.ts:54, :56 |
| CHUNK / SAVE_EVERY_BYTES | 2 MiB / 256 MiB | activity.ts:57-58 |
| MAX_PAYLOAD_CHARS | 900 000 | activity.ts:59 |
| QUARTERS_SHARE_CHARS (`q`'s least share of it) | 300 000 | Rust engine, activity/state.rs |
| scan yield | 5 ms per chunk | activity.ts:339 |
| zone cache cap | 50 000 entries | activity.ts:114 |
| activity loop | kick hourly, re-pair tick 60 s | activity.ts:699 |
| upload timeout | 15 s | activity.ts:630 |
| OSASCRIPT_TIMEOUT_MS / HERDR_TIMEOUT_MS | 4000 / 4000 | terminal-focus.ts:38-39 |
| PRESENCE_EVERY_MS / CHECK_MS / MIN_GAP_MS | 60 000 / 5 000 / 27 000 | presence.ts:18-25 |
| MAX_CODING | 8 | presence.ts:27 |
| PRESENCE_VERSION_REPROBE_MS | 6 h | presence.ts:72 |
| presence timeout | 5 s | presence.ts:120 |

### Module shape

- adapter.ts imports only shared.ts leaf helpers and terminal-focus.ts (`ancestryContainsHerdr`, `owningTerminalApp`). Re-exported wholesale by hook.ts (`export * from "./adapter"`, hook.ts:45).
- Importers: cc-watchdog.ts (adapterFor, allAdapters, antigravityRunStatus, codexAdapter, codexTurnActiveFromTail, devinRejectedAt, devinSessionsDb, DiscoveredSession, LocateTuiReason; focusTerminalForPid; startActivityLoop; startPresenceLoop; re-exports claudeTailPendingApproval/codexLastTurnEvent/codexTailPendingApproval/hasInterruptMarker/lastTurnLine), hook.ts (adapterFor, tool maps, COMPUTER_USE_ACCESS_TOOL, computerUseAccessDetail, cursor/devinHostInvocation, findProvisionalForPid, requestUserInputDetail), permission.ts (adapterFor, claudeTailPendingApproval, host predicates), session-state.ts (adapterFor), status-cmd.ts (the six adapters), codex-notify.ts (cleanPromptTitle, codexAdapter), codex-remote-input.ts (codexAdapter, requestUserInputDetail), cursor.ts (cursorAdapter, cursorChatTitle, cursorHostInvocation, cursorModel), antigravity.ts (antigravityChatTitle, antigravityFirstPrompt, antigravityModel), antigravity-approval.ts (antigravityDataDirFor, antigravityDataDirs), devin.ts (devinAdapter, devinSessionMeta), reset.ts (runActivityCycle).
- activity.ts ↔ activity-devin.ts / activity-antigravity.ts: devin imports `openReadOnly` from activity (cycle broken for antigravity by passing `open` in).
- DI seams: `CodexTurnProbeDeps` (rolloutOf, cwdOf, rolloutForCwd, readTail, mtimeOf, now), `CodexPlanPickerProbeDeps` (+isAlive), `CodexDiscoverDeps` (ps, cwdOf, startedAtOf, turnActive), `LocateTuiDeps` (ps, cwdOf, startTimeOf, ttyOf, ancestorsOf, commandOf, readHead, note), `CodexInternalGhostDeps` (statOf, rolloutExists), `FocusDeps` (platform, ttyOf, ancestorsOf, commandOf, osascript, context, execFile, trace), `CycleDeps` (config, roots, daysPath, cursorPath, now, fetchFn, scan, midPath, force), `PresenceLoopDeps` (load, read, send, onResult, now, schedule), env params on cursorChatTitle/devinSessionMeta/devinRejectedAt/claudeRoots, db path params.

### Traps for a rewrite

1. **ID strings and h12 are on-disk identity.** Every event id format (facts §5) and `h12` = base64(sha1)[0:12] must be byte-identical, or the first Rust scan double-counts every hot day already in activity-days.json.
2. **`ko` has three historical shapes**: absent (2.3.6), bare number (2.4.x–2.5.1, output only), `[o, r]` (current; never longer, older engines read any other length as no baseline, which is why `kq` is its own key). grow() treats absent/number as "this line is the baseline" (activity.ts:169-174). Neighbour-day lookup (±1 calendar day) must stay or midnight-straddling messages double count.
3. **Pinned tz, not the current zone**: days bucket in `state.tz`; a file without tz adopts the current zone once; an unknown zone string is ignored. JS uses Intl/ICU — Rust needs an IANA tz db (chrono-tz) with identical DST rules; the quarter-hour cache relies on all offsets being multiples of 15 min.
4. **JSON serialization bytes**: `payloadHash` hashes `JSON.stringify(days)`; JS emits object keys in insertion order except integer-like keys first (a model literally named "123" would sort first). Numbers: JS prints integers without `.0`; float token counts never occur but `mtimeMs` in antigravity `fp` is a float formatted by JS (mismatch only costs a re-read).
5. **Inode precision**: `ino` is a JS double; inodes > 2^53 are already rounded in old cursor files. A u64 equality check would see "changed" every scan (full re-read, deduped but slow). Compare as f64 or accept.
6. **cx:th vs cx:u**: the codex backfill emits `cx:th:<id>` only for rollouts the runtime cannot read; the "already counted" check looks for `cx:u:<id>:<tokens_used>`. A Rust engine that can read `.zst` where the old one could not will add `cx:u` events on top of old `cx:th` rows for the same thread (double count). Decide and test explicitly (BS-AD-41).
7. **Units differ per source**: Codex threads/turns and Devin `created_at` are SECONDS; OpenCode `time_created` is MILLISECONDS; Devin assistant ts is ISO via Date.parse; Antigravity protobuf Timestamp {s, nanos}.
8. **Claude pre-filters are no-space substrings** (`"type":"assistant"`, `"userType":"external"`): a line written with spaces is skipped by the old engine; matching more lines in Rust changes totals vs ccusage parity.
9. **Ordering guards in claudeHeadlessInvocation**: ring markers → fork/reply pair → desktop allow-list (entrypoint only reaches here) → launcher substrings → headless tokens. Moving the entrypoint or desktop check earlier resurrects desktop spare-ring phantoms.
10. **Interrupt marker must be parsed, never substring-matched** (tool_result quoting it caused false done). Same for request_user_input/approval scans: decisive-marker reverse scans must skip byte-sliced first lines silently.
11. **Truncation units**: truncateOnWord / ai-title slice count UTF-16 code units; clipDetail counts code points (Array.from). `.trim()`/`\s` are JS Unicode whitespace semantics.
12. **`Date.parse` of `ps lstart`** ("Wed Jul 30 02:14:07 2026", local time, locale-dependent) — V8/JSC accept it; a Rust parser must use local time and fail to "unknown" (which fails OPEN for retired-owner checks and refuses for locate tie-breaks).
13. **sqlite3 CLI hygiene**: `-init /dev/null` (blocks ~/.sqliterc), absolute `/usr/bin/sqlite3` on macOS (cwd is the workspace), ids validated before splicing (no bound params), 300 ms budget, never open the original for writing; WAL without -shm → copy db+wal, never `immutable=1` first (misses WAL rows — NOM-96). Cursor's DB is never copied.
14. **openReadOnly mode order**: with a `-wal` present only `mode=ro` (then copy); immutable only when no WAL. Rust (rusqlite) must replicate or it reads stale snapshots.
15. **Focus invariants**: herdr before tty gate; tty gate exempt only for `ttyless` owners; nearest ancestor wins; `/Code Helper` anchored; Claude desktop match is case-sensitive `/Claude.app/Contents/`; AppleScript strings byte-exact; bundle id and tty path validated before interpolation; "none" degrades to activate; any tie in locate returns nothing.


---

# Part 5 — Outbox, courier, LAN, crypto, pairing, commands


Repo /Users/karrix/nomo-rust-engine, branch feat/2.5.4-rust-engine. `CC_DIR` = `$NOMO_CC_DIR` or `$HOME/.config/cc-status` (src/core/shared.ts:124). All `atomicWrite` = `mkdir -p dirname` (no mode) + write `<path>.<pid>.<seq>.tmp` (mode applied to the temp) + rename; temp unlinked on failure (src/core/shared.ts:2473).

### Files on disk

| Path | Format | Mode | Atomic | Writer | Readers | Lifetime |
|---|---|---|---|---|---|---|
| `CC_DIR/outbox/` | dir | 0700 | — | writeOutboxFrame (outbox.ts:179), courier start/scan (courier.ts:310,485) | courier, outboxRoute, outboxStatus, sessionFrameFiles | permanent |
| `outbox/<13-digit writtenAt>-<pid>-<n>.json` | JSON `{"v":1,"sessionId","op","prio","pairingId","agent","event","version","writtenAt","body"}` (key order as written, outbox.ts:562); `body` = envelope `{v:2,sessionId,op,prio,ts,blob?,…}` | 0600 | yes | writeOutboxFrame (outbox.ts:177) | courier (parse once, cached by name), outboxRoute (only files past 15 s), dropSessionFrames | deleted after one attempt; expired 10 min; unknown format 24 h |
| `outbox/<…>.held.json` | same frame, a failed retryable `end` | 0600 (rename keeps it) | rename | courier (courier.ts:410) | courier | retried ≤ 1/5 s on back-off clock; expired 1 h after writtenAt; superseded by any newer frame |
| `outbox/<13d>-….tmp` | atomicWrite temp | 0600 | — | atomicWrite | courier deletes if name-age > 60 s | — |
| `CC_DIR/outbox-locks/<sha1(sessionId)[0:24]>.lock` | text `<pid> <16-hex token>` | 0600 | hard-link of a temp | createSessionLocks (session-lock.ts:135) | other couriers (readLock), survey | released after send; broken when owner dead or mtime ≥ 30 s; dir 0700 |
| `outbox-locks/<lock>.<pid>.<token>.tmp`, `<lock>.<pid>.<breaker>.broken` | transient | 0600 / — | — | session-lock.ts:135,73 | survey deletes non-lock files > 60 s | — |
| `CC_DIR/no-outbox` | zero-byte flag | any | — | user (`touch`) | outboxRoute, outboxStatus | survives re-pair |
| `CC_DIR/outbox-fallbacks` | text, one reason per line (`switch|no-helper|old-helper|stuck|full|write-failed`) | 0600 on create | append (not atomic) | noteFallback (outbox.ts:492), capped 16 384 B | courier readFallbacks (rename to `outbox-fallbacks.<pid>.reading`, read, unlink) | drained each stats line |
| `CC_DIR/outbox-stuck` | text: writtenAt (ms) of oldest stuck frame reported | 0600 | yes | traceStuckOnce (outbox.ts:485) | same | never deleted |
| `CC_DIR/last-send` | text epoch ms | default (no mode passed → 0666&~umask) | yes | deliverHookFrame 2xx (outbox.ts:378) | traceSendFailure, status-cmd | deleted by unpair / removeRevokedConfig |
| `CC_DIR/last-send-fail` | text epoch ms (streak opener) | default | yes | traceSendFailure (outbox.ts:255) | same | never cleared |
| `CC_DIR/gone-strikes` | text integer | default | yes | recordGoneStrike (shared.ts:2549) | same | deleted on 2xx / non-gone answer / teardown |
| `CC_DIR/free-mode` | text epoch ms; fresh < 15 min = free for sending; ANY existence blocks LAN | default | yes | applyTierFromResponse, completePendingPairing | isFreeMode, lanBlockedByFreeMode, status | deleted on 2xx, unpair, re-pair, teardown |
| `CC_DIR/no-hold` | zero-byte flag (approvals paused) | 0600 | yes | approvalsCommand off (permission.ts:2739) | localApprovalsState → `x-cc-approvals`, status | deleted by `on` |
| `CC_DIR/config.json` (completed) | `{"url","pairingId","pcSecret","e2eKeyB64","machineName"?}` | 0600 (chmod before rewrite) | yes | completePendingPairing (shared.ts:1805) | everything; courier per batch | deleted by unpair / teardown |
| `CC_DIR/config.json` (pending) | `{"url","pairingId","pcSecret","qrSecretB64","pcEphPrivB64","codeIkmB64"?,"createdAt"}` | 0600 | yes | pairStart (pair.ts:300) | pair wait, watchdog self-heal, unpair, status | replaced on completion; deleted on expiry/gone |
| `CC_DIR/pair.html` | self-contained HTML (holds QR secret, code, pcSecret) | 0600 | yes | pairStart (pair.ts:341) | browser | deleted at next pairStart start, on completion, expiry, unpair |
| `CC_DIR/pending-event.json` | stash `{sessionId,op,prio,blob(plaintext obj),stashedAt,pid?}` (written by hook slice) | — | — | hook | flushPendingStash | deleted after flush always |
| `CC_DIR/lan.json` | `{"port","lid","createdAt"}` | 0600 | yes | LAN bind (lan-listener.ts:692,720) | listener bind, permission hook (loopback discovery) | rewritten every bind with a new lid |
| `CC_DIR/sessions/<id>.json` | session record (hook slice) | 0600 | yes | hook; RMW by markDoneDeliveredAt/markUpdatePendingAt (fields `donePending`, `updatePending`, `lastEnvTs`, `blob`, `op`, `prio`, `ts`, `pid`, `pairingId`, `agent`, `attentionKind`, `planFull`, `permissionDetailFull`, `retiredAt`, `provisional`, `tuiPid`) | frame store, readFull, reset, status | reset deletes cleared ones |
| `CC_DIR/sessions/<id>.hold` | DecisionHold `{blob,at,pid,…}` (permission slice) | — | — | permission hook | lan-frames reconcile | — |
| `CC_DIR/sessions/*.devin-allow` | Devin grants | — | — | devin slice | — | deleted by unpair, reset, pairing completion |
| `CC_DIR/watchdog.pid` | `<pid> <version> <build>` (parseInt-compatible) | — | — | watchdog | ensureDrainerAfterWrite, status, reset | reset deletes |
| `CC_DIR/session-trace.log` | JSONL `{"ts","pid",…event}`; truncated to 0 once per process when > 256 KB | 0600 on create | append | traceSession (shared.ts:148) | status-cmd LAN readout | — |
| `CC_DIR/short-command` | `1` / `0` | — | — | installer | terminalCommand | — |
| `$HOME/.claude/sessions/<pid>.json` | Claude Code's own file (read-only) | — | — | Claude Code | lan-frames v2 (lan-frames.ts:94, 582) | — |
| `$CODEX_HOME/config.toml` (+ `.bak-nomo`) | TOML `notify` line | preserved (default 0600) | yes | wireNotify (pair.ts:546) | status | backup written once |

### Network

All requests use global `fetch` + `AbortSignal.timeout`.

| Request | Headers | Body | Timeout | Status handling |
|---|---|---|---|---|
| `POST {url}/v1/cc/event` (hook frame, direct or courier) | `content-type: application/json`, `x-cc-pairing`, `x-cc-auth: <pcSecret>`, `x-cc-version: <frame.version>`, `x-cc-approvals: on|off`. NEVER `x-cc-role`. | `JSON.stringify(frame.body)` | 2000 hook / 5000 courier | see TR-21..TR-25 (outbox.ts:323) |
| `POST {url}/v1/cc/event` (reset end, stash flush) | same set, version = PLUGIN_VERSION | reset: `{"v":2,"sessionId","op":"end","prio":0,"ts"}`; flush: `{"v":2,sessionId,op,prio,ts,blob}` | 2000 reset / 10 000 flush | reset: 2xx counted; flush: applyTier, retry ≤ 3 on throw or non-2xx unless free |
| watchdog `/cc/event` (other slice) gains `"lanHint":"<sealed>"` as last key when the publisher returns one (cc-watchdog.ts:1107) | watchdog headers | — | — | settle(delivered) |
| `POST {worker}/v1/cc/pair/start` | `content-type: application/json` | `{"pairingId","pcAuthHash","pcEphPub"}` | 10 000 | 429 / 409 / !ok / throw → exit 1 lines; 2xx body `{channel?}` |
| `GET {url}/v1/cc/pair/status?p={pairingId}` | `x-cc-auth` | — | 10 000 (CLI) | 404 gone; !ok rejected; JSON `{state,phoneNonce,deviceNameEnc,path,phoneEphPub,suspended}` |
| `POST {url}/v1/cc/pair/ack` | `x-cc-pairing`, `x-cc-auth`, `x-cc-version` | none | 10 000 | ≤ 3 tries, 1 s apart, only on throw |
| `POST {url}/v1/cc/pair/revoke` | `x-cc-pairing`, `x-cc-auth` (no content-type) | none | 10 000 (pair re-pair) / 5 000 (unpair) | pair: ignored; unpair: 2xx / 404 / other / throw lines |
| `POST {url}/v1/cc/decision/resolve` (LAN answer echo, codex-remote-input.ts:262) | PC auth | blob-free | — | errors traced only; 5 s delay first |
| Pair page (browser) `GET {worker}/v1/cc/pair/status?p=…` | `x-cc-auth` | — | every 3 s | 404 → expired; `state:"claimed"` → success |

#### LAN socket (inside the watchdog)

- Server: `node:http` `createServer` (lan-listener.ts:619); works identically under Bun and Node ≥ 18. `Bun.serve` deliberately not used. Listen `0.0.0.0` (IPv4 only — IPv6 addresses are still advertised in the hint), port from `lan.json` else 0 (ephemeral). `keepAliveTimeout 5000`, `requestTimeout 10000`, `timeout 0`, headersTimeout default 60 000. Server unref'd. Bind errors → degraded, never fatal. Started only after the single-instance claim (cc-watchdog.ts:4659).
- No handshake: the phone opens every link with `ping`. Discovery is the sealed host hint via the worker (no Bonjour).
- Request: `POST /v1/lan` (query ignored), body `{"p":"<std base64 iv12‖ct‖tag16, AES-256-GCM under K_lan>"}`, ≤ 65 536 bytes (Content-Length and streamed).
- Inner request plaintext: `{"v":1,"op":"<≤32 chars>","ts":<ms>,"nonce":"<≤64 chars; phone sends b64url of 16 B = 22 chars>","payload":{…}}`.
- Freshness: `ts ≤ now+30 000` and `now−ts ≤ 120 000`. Replay: outer nonce set, 512 FIFO, in-memory (lost on restart), cleared on re-key. Order: method → path → body size → JSON → shape → unpaired → decrypt → envelope → stale → replay → remember → op.
- Success: 200 `{"p":"<sealed>"}`; response plaintext `{"v":1,"reqNonce":"<request nonce>","ts":<now>,"payload":{…}}`. Rejection: 400 `{}`. Both with `content-type: application/json`, `cache-control: no-store`.
- Ops and sealed payloads:
  - `ping` `{}` → `{"ok":true}`
  - `command` `{"blob":"<e2eKey-sealed CCCommandPayload, 1..20480 chars>"}` → `{"ok":true}`; blob goes to watchdog `drainCommands` as id `lan:<outer nonce>` (inner payload `{kind,sessionId,ts,nonce,mid?,text?}`; kinds focus-terminal, interrupt-session, send-message, cancel-message).
  - `answer` `{"requestId":"^[A-Za-z0-9_-]{1,128}$","answerBlob":"1..3072 chars"}` → `{"ok":true}` (first writer wins; echo after 5 s).
  - `answer-poll` `{"requestId"}` (loopback only, else bad-op) → `{"status":"pending"}` | `{"status":"answered","answerBlob"}`.
  - `frames` `{"sinceSeq":int≥0,"waitMs":0..25000}` → `{"ok":true,"seq","lid","frames":[{"seq","sessionId","op","prio","ts","blob","agent"?,"attentionKind"?}]}`.
  - `state` same request → `{"ok":true,"seq","lid","at","complete","sessions":[{"sessionId","ts","terminal","blob","agent"?,"startedAt"?,"attentionKind"?,"why"}]}`.
  - `read` `{"what":"plan"|"permission-detail","sessionId"}` → `{"ok":true,"content","complete"}` | `{"ok":false,"err":"not-found"}`.
  - unknown op → `{"ok":false,"err":"bad-op"}`.
- Sealed host hint (worker-borne): plaintext `{"v":1,"hosts":["IPv4…","IPv6…"],"port","lid","ts"}` sealed under **e2eKey** (std base64), ≤ 2048 chars (hosts trimmed from the end), attached as `lanHint`.
- Loopback client: the permission hook reads `lan.json` and polls `answer-poll` (permission slice, permission.ts:1811).

### Process / OS

- Spawns: `ps -o command= -p <pid>` (reset.ts:72, execFileSync, PATH); `ps -o lstart= -p <pid>` (lan-frames.ts:388, execFile, PATH, output parsed with local-time `Date.parse`); `open <path>` darwin / `xdg-open <path>` linux, detached, stdio ignored, unref (pair.ts:115); ensureWatchdog spawn `<NOMO_RUNTIME or execPath> <runtimeArgs> cc-watchdog.mjs` detached (shared.ts:2100) — called by pairStart, flush, ensureDrainerAfterWrite.
- Signals: reset SIGTERM (`process.kill(pid)`) only after ps identity contains `cc-watchdog`; `kill(pid,0)` liveness (EPERM = alive) everywhere.
- Env: `NOMO_CC_DIR` (state root), `HOME`, `NOMO_OUTBOX` (`0` off, `force` skip helper checks), `NOMO_WORKER_URL` (default `https://api.nomo.gg`), `NOMO_NO_OPEN=1` (no browser), `NOMO_RUNTIME`, `NOMO_SKIP_WATCHDOG=1`, `CODEX_HOME` (via codexHome()).
- Platform branches: browser opener only darwin/linux (others print the path). fs.watch semantics are macOS FSEvents-lossy; sweep repairs.
- Argv/exit contracts (entries run as `run.sh <dist>/<entry>.mjs …` or `hook-shim.sh <entry> …`):
  - `pair.mjs [--show-code]` → 0 ok, 1 start failure. `pair.mjs wait [--timeout <s>]` → 0 paired / already / soft timeout, 1 otherwise. `pair.mjs wire-notify [<root>]` → 0/1. `--check` prints usage (pair.ts:571) and exits 0. Uncaught throws (e.g. disk full on config write) are not caught → non-zero exit with a runtime stack trace.
  - `unpair.mjs` → 0 (`--check` usage). `reset.mjs` → 0. `status-cmd.mjs [agent] [--plain]` → 0. `cc-permission.mjs on|off|status` / `codex-permission.mjs …` → 0.
  - Outputs are plain sequential `console.log` lines, no ANSI. pair never prints QR art, `nomo://` URLs or code words except `--show-code`'s code line.
- Slash-command / skill text the agent matches on (plugin/commands, codex-skills, cursor-skills, devin-skills, opencode-commands, antigravity-plugin skills): `Pairing page opened in your browser.`, `Open this file in a browser: <path>`, `The one-time code is hidden for privacy — …`, `Paired with … ✓` / `Paired ✓`, failure lines containing `Pairing window expired` / `expired or was removed`, `Codex notify backstop wired…` / `already wired — no change`, `Couldn't safely parse the existing notify line…`; status lines beginning `!` (problem) and `→` (fix); `NOT PAIRED`. Status argv agent names: Claude passes `claude`, Codex `codex`, OpenCode `opencode`, Cursor `cursor`, Devin `devin`, Antigravity `antigravity --plain` (and `antigravity` for verbose). Pair wait bounds: Claude no timeout (background run), Codex/Cursor/Devin/Antigravity `--timeout 60`, OpenCode `--timeout 100`. Approvals arg `on|off|status` (empty/unknown → status, decided by the agent). Every skill's fallback chain: `run.sh` under the plugin root, else `$HOME/.config/cc-status/hook-shim.sh <entry>` (entry names `pair`, `unpair`, `reset`, `status-cmd`, `cc-permission`, `codex-permission`, `opencode-update`), else `echo "Nomo could not find its installed files - …"; exit 1`.

#### Exact command output

- pair start success (default): `Pairing page opened in your browser.` | `Open this file in a browser: <path>`; `This expires in 10 minutes. Keep this session open — the next step waits for your phone.`; with code: `The one-time code is hidden for privacy — click "Tap to reveal code" on the pairing page. If you can't open a browser, re-run with --show-code to read it in the terminal instead.` Preceded (re-pair) by `Revoking the previous pairing (pairing <8>…) before starting fresh.`
- pair `--show-code`: `One-time code: <channel>-w1-w2-w3-w4-w5-w6 · expires in 10 min` / `No browser page was opened (--show-code). Enter the code in the Nomo app: Sessions → "Pair a Computer" → "Enter code".`
- pair start errors: `Could not reach the worker at <url> — check your network and try again.` / `Too many pairing attempts from this network — wait an hour and try again.` / `Pairing id collision with an existing pairing — just run pair again.` / `The worker rejected the pairing request (HTTP <n>) — try again.`
- pair wait: `No pairing in progress — run /nomo-cc:pair first.` / `This machine is already paired ✓` / `Waiting for your phone to scan the QR…` / `Paired with <name> ✓` / `Paired ✓` / `Pairing window expired (10 minutes) with no phone claiming it — run /nomo-cc:pair again when ready.` / `The pairing expired or was removed before a phone claimed it — run /nomo-cc:pair again.` / `The phone's response could not be decrypted — the QR may have been tampered with. Run /nomo-cc:pair again.` / `The worker rejected the status poll (HTTP <n>) — run /nomo-cc:pair again.` / `Still waiting for the scan — pairing completes automatically in the background once you scan; check with the status command.`
- unpair, reset, approvals: see checklist TR-138..TR-144, TR-153 (verbatim strings).
- status: header `Nomo <PLUGIN_VERSION> · <Claude Code|Codex|OpenCode|Cursor|Antigravity|Devin>`; rows padded to column 14 (status-cmd.ts:165-169); row set and wording in TR-146..TR-152. Agent command table (status-cmd.ts:142): claude `/nomo-cc:pair`, `/nomo-cc:approvals on`, `/nomo-cc:status`; codex `$nomo-pair`, `$nomo-approvals on`, `$nomo-status`; opencode/antigravity/devin(hooks) `/nomo-pair`, `/nomo-approvals on`, `/nomo-status`; cursor approvals `/nomo-cc:approvals on (in Claude Code — Cursor sessions are read-only)`; Devin plugin-only `/nomo:pair`, `/nomo:approvals on`, `/nomo:status`. `--check` usage strings at pair.ts:571, unpair.ts:110, reset.ts:195, status-cmd.ts:967, cc-permission.ts:13.

### Crypto

| Item | Algorithm / layout | API today | Source |
|---|---|---|---|
| Blob seal | AES-256-GCM, key 32 B raw, IV 12 B random (`crypto.getRandomValues`), tag 16 B, **no AAD**; combined `iv‖ciphertext‖tag`; output **standard base64 with padding** (`btoa`) | `crypto.subtle.encrypt` | crypto.ts:140,152 |
| Blob open | `atob` (forgiving: strips ASCII whitespace, padding optional), iv = bytes[0..12], rest = ct‖tag; JSON.parse of `TextDecoder` (non-fatal, invalid UTF-8 → U+FFFD) | `crypto.subtle.decrypt` | crypto.ts:166 |
| Plaintext bytes | UTF-8 of `JSON.stringify(obj)` (JS key insertion order, non-ASCII raw, lone surrogates escaped `\udXXX`) | TextEncoder | crypto.ts:142 |
| b64url | std base64 with `+`→`-`, `/`→`_`, `=` stripped; decode maps back, re-pads, `atob` (accepts std chars and `=` too) | — | crypto.ts:48,53 |
| K0 (E2E bootstrap) | HKDF-SHA256(ikm = qrSecret 16 B or codeIkm 32 B, salt = phoneNonce (b64url-decoded, length unchecked; vector 16 B), info = ASCII `nomo-cc-e2e-v1`) → 32 B | `subtle.deriveBits` HKDF | crypto.ts:60 |
| codeIkm | PBKDF2-HMAC-SHA256(password = UTF-8 `w1-w2-w3-w4-w5-w6`, salt = UTF-8 `nomo-pair-code-v2|<pairingId>`, 600 000 iters, 32 B); channel NOT included | `node:crypto.pbkdf2` | pair-code.ts:65 |
| Code words | 6 × BIP39 English; index = big-endian u16 of 2 random bytes, rejection if ≥ 65536 (never), `% 2048` → low 11 bits; 66 bits total | `crypto.getRandomValues` | pair-code.ts:36 |
| Ephemeral keys | P-256 ECDH; private exported **pkcs8 DER** (WebCrypto form with embedded public key, ~138 B, base64 starts `MIGHAgEAMBMG…`), persisted as `pcEphPrivB64` (b64url); public **SEC1 uncompressed raw 65 B** (`0x04‖X‖Y`) sent as `pcEphPub` / QR `e=` (b64url, 87 chars); phone's `phoneEphPub` b64url raw | `subtle.generateKey/exportKey("pkcs8"|"raw")` | crypto.ts:104 |
| Z | ECDH x-coordinate, 32 B | `subtle.deriveBits({name:"ECDH"},…,256)` | crypto.ts:130 |
| K1 (durable e2eKey) | HKDF-SHA256(ikm = Z, salt = K0, info = ASCII `nomo-cc-ratchet-v1|<pairingId>`) → 32 B; stored `e2eKeyB64` = b64url(K1) | subtle HKDF | crypto.ts:122 |
| Tamper gate | open `deviceNameEnc` (std base64 GCM) under K1 | subtle decrypt | shared.ts:1559 |
| K_lan | HKDF-SHA256(ikm = e2eKey, salt = **empty** (zero-length → HashLen zero block), info = ASCII `nomo-lan-v1|<pairingId>`) → 32 B | subtle HKDF | crypto.ts:85 |
| pcAuthHash | lowercase hex SHA-256 of UTF-8 pcSecret | `subtle.digest` | crypto.ts:176 |
| Identifiers | pairingId = 32 lowercase hex (16 random B); pcSecret = b64url(24 B) = 32 chars; qrSecret 16 B → `s=` 22 chars; lid = `crypto.randomUUID()` (fallback b64url(16 B)); lock token = 8 random B hex (`node:crypto.randomBytes`); lock name = `node:crypto` sha1 hex[0:24] | — | pair.ts:226; lan-listener.ts:347; session-lock.ts:26,81 |
| QR deep link | `nomo://pair?v=1[&u=<b64url(UTF-8 worker URL)>]&p=<pairingId>&s=<b64url(qrSecret)>&e=<b64url(pub65)>`; `u` omitted iff URL === `https://api.nomo.gg` | — | pair.ts:152 |
| LAN envelope | outer `{"p": sealBlob(K_lan, inner)}`; hint sealed under e2eKey | — | lan-listener.ts:597, 893 |
| Watchdog build stamp | FNV-1a 32-bit over bundle bytes, base-36 | — | shared.ts:1920 |

Byte/key-order requirements: outbox `body` must round-trip byte-identically (JSON.parse → JSON.stringify keeps insertion order and integer formatting); lan-frames change signature is `JSON.stringify(content)` (in-memory only); the cached hint ciphertext must be re-sent byte-identically on a refresh (worker string-compares it). Nothing else requires canonical JSON across processes.

Test vectors for a Rust port (src/core/cc-e2e-test-vectors.json): `hkdf` (qrSecret 16×0x01, phoneNonce 16×0x02 → `256a40cc…fe22`); `gcm[7]` (key + fixed-IV blobs + plaintexts incl. CJK/emoji and question payloads; IV of vector 0 = 00..0b); `ratchet` (pairingId, 6 words `ocean sunset mango river atlas cabin`, phoneNonce, codeIkmHex, k0Hex, dPC/dPh pkcs8 base64 **without padding**, qpc/qph raw hex, zHex, k1Hex); `lan` (e2eKey = hkdf output, info string, lanKeyHex `7a682e7a…e0ea`, request/response envelopes with plaintexts). QR: src/qr/qr-fixtures.json (`short` L v2 mask 0, `pairUrl` L v7 mask 2, `pairUrlQ` Q v10 mask 2; matrices from qrcode@1.5.4 with mask pinned). Also ISO HELLO WORLD RS vector in qr.test.ts:46. Wordlist sha256 `2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda` (wordlist.ts:5).

### Timers and constants

| Name | Value | Source |
|---|---|---|
| OUTBOX_FRAME_VERSION | 1 | outbox.ts:36 |
| OUTBOX_MAX_FILES | 200 | outbox.ts:38 |
| OUTBOX_MIN_HELPER_VERSION | "2.5.4" | outbox.ts:41 |
| FALLBACK_LOG_MAX_BYTES | 16 384 | outbox.ts:43 |
| HOOK_POST_TIMEOUT_MS | 2000 | outbox.ts:61 |
| COURIER_POST_TIMEOUT_MS / HELD_RETRY_GAP_MS | 5000 / 5000 | outbox.ts:64-65 |
| OUTBOX_STUCK_MS | 15 000 | outbox.ts:66 |
| LOCK_STALE_MS | 30 000 | outbox.ts:67 |
| OUTBOX_TMP_MAX_MS | 60 000 | outbox.ts:68 |
| OUTBOX_EXPIRE_MS / OUTBOX_STATS_EVERY_MS | 600 000 / 600 000 | outbox.ts:69-70 |
| OUTBOX_HELD_END_MAX_MS | 3 600 000 | outbox.ts:71 |
| OUTBOX_UNKNOWN_MAX_MS | 86 400 000 | outbox.ts:72 |
| SAMPLE_CAP (stats) | 2000 | courier.ts:227 |
| GONE_STRIKE_LIMIT | 2 | shared.ts:206 |
| FREE_MODE_TTL_MS | 900 000 | shared.ts:231 |
| SESSION_TRACE_MAX_BYTES | 262 144 | shared.ts:143 |
| LAN_TTL_MS / LAN_FUTURE_SKEW_MS | 120 000 / 30 000 | lan-wire.ts:23,25 |
| LAN_NONCE_MAX_CHARS | 64 | lan-wire.ts:28 |
| LAN_ANSWER_BLOB_MAX_CHARS / LAN_COMMAND_BLOB_MAX_CHARS | 3072 / 20 480 | lan-wire.ts:37,43 |
| LAN_FRAMES_WAIT_MAX_MS | 25 000 | lan-wire.ts:49 |
| LAN_BODY_MAX_BYTES | 65 536 | lan-listener.ts:145 |
| LAN_SEEN_NONCES_MAX | 512 | lan-listener.ts:151 |
| LAN_KEEPALIVE_MS / LAN_REQUEST_TIMEOUT_MS | 5000 / 10 000 | lan-listener.ts:153-154 |
| LAN_ANSWER_TTL_MS / LAN_ANSWER_STORE_MAX | 120 000 / 64 | lan-listener.ts:158,162 |
| LAN_HINT_REFRESH_MS / LAN_HINT_MAX_CHARS / LAN_HOSTS_CACHE_MS | 300 000 / 2048 / 5000 | lan-listener.ts:799,802,805 |
| LAN_FRAME_RETIRE_GRACE_MS | 60 000 | lan-frames.ts:67 |
| LAN_FRAMES_WATCH_DEBOUNCE_MS | 100 | lan-frames.ts:71 |
| LAN_FRAMES_WAITERS_MAX | 4 (per feed) | lan-frames.ts:75 |
| LAN_FRAME_SESSION_STALE_MS | 86 400 000 | lan-frames.ts:79 |
| LAN_HOLD_MAX_AGE_MS | 600 000 | lan-frames.ts:85 |
| LAN_STATE_SESSIONS_MAX | 20 | lan-frames.ts:91 |
| CC_CAPABILITY_LATCH_SWEEPS | 5 | lan-frames.ts:101 |
| LAN_ANSWER_ECHO_DELAY_MS | 5000 | cc-watchdog.ts:1777 |
| COMMAND_TTL_MS / COMMAND_FUTURE_SKEW_MS | 120 000 / 30 000 | cc-watchdog.ts:1218,1223 |
| COMMAND_BUFFER_MAX / EXECUTED_COMMAND_IDS_MAX / SEEN_NONCES_MAX | 32 / 64 / 512 | cc-watchdog.ts:1204-1214 |
| pair POLL_INTERVAL_MS / MAX_WAIT_MS / FETCH_TIMEOUT_MS | 3000 / 600 000 / 10 000 | pair.ts:51-55 |
| ACK_ATTEMPTS / ACK_RETRY_DELAY_MS | 3 / 1000 | pair.ts:60-61 |
| PENDING_STASH_STALE_MS | 600 000 | shared.ts:1621 |
| PBKDF2_ITERATIONS / CODE_KEY_LEN / CODE_WORD_COUNT | 600 000 / 32 / 6 | pair-code.ts:26-29 |
| unpair revoke timeout | 5000 | unpair.ts:59 |
| reset end timeout / post-SIGTERM wait | 2000 / 20 × 50 ms | reset.ts:118,102 |
| status VALUE_COL / CODEX_PLUGIN_HOOK_COUNT / HOOK_STALE_MS / HOOK_ACTIVITY_WINDOW_MS | 14 / 10 / 600 000 / 604 800 000 | status-cmd.ts:165,54,299,302 |
| Pair page poll / countdown tick / copy flash | 3000 / 250 / 1500 ms | pair-page.ts:136,348,323 |
| QR quiet zone / SVG pixel size | 4 modules / 512 | qr-svg.ts:33-34 |

### Module shape

- `core/outbox.ts` exports: constants above, `outboxPaths`, `parseOutboxFrame`, `parseOutboxName`, `heldName`, `plainName`, `writeOutboxFrame`, `nextEnvelopeTs`, `markDoneDeliveredAt`, `markDoneDelivered`, `markUpdatePendingAt`, `traceSendFailure`, `hookEventHeaders`, `retryableStatus`, `deliverHookFrame`, `helperCanDrain`, `outboxRoute`, `noteFallback`, `sessionFrameFiles`, `dropSessionFrames`, `sendHookFrame`, `outboxStatus`. Seam: `OutboxEnv {dir,sessionsDir,fetch,trace,now,mode,ensureHelper}`. Importers: core/hook.ts (sendHookFrame, nextEnvelopeTs, markers), core/cursor.ts:423, core/devin.ts:301, core/antigravity.ts:378 (`deps.send ?? sendHookFrame`), core/courier.ts, core/session-lock.ts, entries/reset.ts, entries/status-cmd.ts, cc-watchdog (markers/traceSendFailure — other slice). Bundled into every hook entry, so no courier logic lives there.
- `core/courier.ts` exports `planOutbox`, `isImportant`, `createCourier` (deps `CourierDeps` = OutboxEnv + `loadConfig`, `retryAllowed`, `noteRetry`, `heldRetryGapMs`, `timeoutMs`, `watch`, `statsEveryMs`). Only importer: entries/cc-watchdog.ts:66 (and tools/bench-hook.ts).
- `core/session-lock.ts` exports `sessionLockPath`, `breakLock`, `createSessionLocks(lockDir,{trace})`. Importer: courier.
- `core/lan-wire.ts` (pure contract) imported by lan-listener (re-exports all of it), lan-frames, permission.ts (loopback client). `core/lan-listener.ts` exports `createLanListener` (deps: onCommand, onAnswer, answers, frames, remoteAddress, host, statePath, now, trace, newListenerId), `createLanAnswerStore`, `lanAnswerStore` (singleton shared with codex-remote-input.ts:8), `createLanHintPublisher`, `lanHostAddresses`, constants. Importer: cc-watchdog.ts:48. `core/lan-frames.ts` exports `createLanFrameStore` (deps sessionsDir, isAlive, now, retireGraceMs, debounceMs, maxWaiters, watchDir, ccSessionsDir, procStartedAt), `lanFrameContent`, `lanHoldLive`, `lanFrameSessionLive`, constants; depends on core/session-state.ts (computeSessionState, parseCcSessionFile — other slice) and shared (DECISION_HOLD_SUFFIX, pickCarriedKeys, recordFullTextIsComplete).
- `core/crypto.ts` (WebCrypto + atob/btoa only) is imported by hook, permission, watchdog, shared, pair, lan-*. `core/pair-code.ts` + `core/wordlist.ts`: pair.ts only (+ tests). `core/pair-page.ts`: pair.ts. `qr/qr-svg.ts` → `qr/qr.ts`: pair.ts.
- Pairing completion (`completePendingPairing`, `parseConfig`, `parsePendingConfig`, `decryptDeviceName`, stash flush) lives in core/shared.ts and is shared by `pair wait` and the watchdog self-heal.
- Entries: pair.ts (`pairStart`, `pairWait`, `wireNotify`, `buildPairURL`, `bytesToHex`, `DEFAULT_WORKER_URL`; deps `PairDeps`), unpair.ts (`unpair`, `UnpairDeps`), reset.ts (`reset`, `classifyResetSession`, `ResetDeps`), status-cmd.ts (`statusCmd`, `parseLanTrace`, `renderLanTrace`, `humanAge`, `hooksAppearStale`, `parseCodexPluginState`, `countCodexHookEvents`, `runtimeFloorWarning`, `plainStatusLines`, `plainAge`, `parseAudience`; deps `StatusDeps`). Approvals: core/permission.ts:2735 via entries/cc-permission.ts (and codex-permission).

### Traps for a rewrite

1. **Never send `x-cc-role` on a hook frame.** The courier relays HOOK events late; the server treats `x-cc-role: watchdog` as bookkeeping (keeps old lastTs, refuses a done over an open approval card). `x-cc-version` must be the version stored in the frame (an older hook's frame keeps its own version), not the helper's.
2. **`x-cc-approvals` is literal lowercase `on`/`off`**; anything else is silently ignored by the worker.
3. **Courier order key is `body.ts`, not the file name.** Names use the raw clock; ties break by writtenAt, then name string. A blob-less `end` (hard delete) never overtakes an in-flight frame; an important frame never overtakes an important one.
4. **Delete (or hold) the frame file before releasing the session lock**, and re-stat the file after acquiring it. Lock creation must be complete-on-appear (temp + hard link), not O_EXCL-then-write.
5. **Unpaired vs unknown config in the courier**: ENOENT deletes every frame; a half-written/unparseable config.json deletes nothing.
6. **Blob-keyed debt marks**: markDoneDeliveredAt / markUpdatePendingAt act only when the record still holds the frame's exact blob; merged/superseded drops must never mark `updatePending`.
7. **Base64 leniency**: `atob`/`fromB64url` accept missing padding, embedded ASCII whitespace, and (in fromB64url) mixed std/url alphabets; config `e2eKeyB64` written with std padding still parses. Encoders differ by field: blobs/hints/deviceNameEnc = std padded; pairingId hex; everything in config and the QR = b64url unpadded. Vector pkcs8 strings are std base64 without padding.
8. **K_lan uses an EMPTY HKDF salt**, K0 uses phoneNonce as salt, K1 uses K0 as salt; info strings are `nomo-cc-e2e-v1`, `nomo-lan-v1|<id>`, `nomo-cc-ratchet-v1|<id>` with no separator beyond `|`. No AAD anywhere. The persisted ephemeral private key is WebCrypto pkcs8 (with embedded public key); a mid-pairing upgrade means Rust must import the TS-written pkcs8.
9. **LAN rejections must be indistinguishable**: always 400 with body `{}` (and the same two headers); the outer nonce is consumed even when the payload is later rejected; an authenticated unknown op is a SEALED 200 `bad-op`, and off-loopback `answer-poll` must look exactly like an unknown op.
10. **Port reused, lid never reused**: every bind mints a new lid and rewrites lan.json; reusing a lid breaks the phone's v2 `complete` seeding. Listener binds IPv4 `0.0.0.0` only.
11. **Frame-store stamps**: a changed state whose ts did not advance must be served at `prev.ts + 1`; an unchanged state must not bump the counter (or every reconcile wakes all long-polls). `since`/`states` coerce a cursor above the counter to 0; a complete `state` answer is never held once the map has had content.
12. **Hold-time / UTF-16 lengths**: blob/nonce/op/id caps (3072, 20 480, 64, 32, 128) are JS `string.length` (UTF-16 code units); for base64/ASCII they equal bytes, but `op`, `lid` and `why.slice(0,16)` are code-unit based.
13. **Pair start ordering**: /pair/start BEFORE revoking the old pairing (a failed start must not unpair a healthy machine); pending config written before the page opens; stale pair.html deleted first. The production QR (165-byte URL) overflows level Q and silently renders at level L v8 — the logo overlay sizing assumes L; a Rust QR must reproduce the same fallback and matrix (fixtures pin only L v2/v7 and Q v10).
14. **Ack retries only on a throw**; any HTTP answer ends the loop. `wait` re-reads config.json at the top of every iteration so a watchdog self-heal is reported as success (`Paired ✓` without a name).
15. **Re-pair drops `machineName`**: pairStart's pending config never carries the old `machineName`, so completion writes none (existing behaviour, keep or fix deliberately). Also `last-send`, `gone-strikes`, `last-send-fail`, `free-mode` are written without an explicit mode (umask default), unlike everything else (0600).
16. **Test-only argv sniffing** (`lanRunningUnderTest`: any argv equal to `test` or ending `.test.ts`) disables LAN traces and the frame store's real directories; do not port that heuristic — replace with an explicit seam.
17. `renderQR` (terminal half-block) is dead in production; the brief's "print QR and exit" does not match the code: the QR exists only inside `pair.html`.


---

# Part 6 — Helper, first half (cc-watchdog.ts 1–2592)


`CC_DIR` = `$NOMO_CC_DIR` or `$HOME/.config/cc-status` (core/shared.ts:124). `SESSIONS_DIR` = `<CC_DIR>/sessions`.

### Files on disk

| Path | Format | Mode / atomic | Written by (this slice) | Read by (this slice) | Lifetime |
|---|---|---|---|---|---|
| `<SESSIONS_DIR>/<sessionId>.json` | SessionRecord JSON (field order irrelevant on disk; JSON.stringify of a spread). Fields this slice reads: `pid, tuiPid, ts, op, prio, lastEvent, sentDone, blob, pairingId, agent, transcript, title, machine, label, model, turnStartedAt, sessionStartedAt, folderKey, cwd, gitDir, pluginVersion, planFull, attentionKind, turnId, provisional, retiredAt, tuiCwd, tuiStartedAt, origin.{cwd,ppid_command}, doneAttempts, donePending, pendingPlanPicker, planPickerVerificationPending, planPickerPendingSince, planPickerSettled, dbg`. Writing a key as `undefined` DROPS it (JSON.stringify) — used to clear markers. | 0600, atomicWrite (temp `<path>.<pid>.<seq>.tmp` + rename, core/shared.ts:2473) | settlePendingPlanPickerDone :556/:577, correctResolvedPlanPicker :663/:719, correctPlanPickerVerification :881/:921, publishReplyReceipts :1487, discoverLiveSessions :1964/:1996 (provisional `codex-pid-<n>.json`), correctInterrupt :2302/:2324/:2333, correctPendingApproval :2436, correctIdleProvisional :2495 | readRecordAt :161, readAllRecordEntries :1829 (only names ending `.json`) | Hook-owned; deleted by the reap in sweep (watchdog-b) or by reconcileProvisionalsSweep :2048 (`unlink`, errors ignored) |
| `<SESSIONS_DIR>/<sessionId>.hold` | DecisionHold JSON `{blob, at, pid, …}` (core) | 0600 atomic when resealed | publishReplyReceipts :1477 (reseal card with `replies`, only if blob/at/pid unchanged) | decisionHoldIsLive :2110, releaseFocusedTuiUserInputHold :1383, publishReplyReceipts :1468/:1475 | Hook-owned (`finally` clears); stale ones pruned by watchdog-b |
| `<SESSIONS_DIR>/<sessionId>.interrupt` (claude, devin, …) / `.agy-interrupt` (antigravity) / adapter-specific suffix (opencode) | `{"at":<epoch ms>}` | 0600 atomic (core writeInterruptFlagAt shared.ts:2374; write errors swallowed) | interruptSession :1428 | — (hooks consume) | Hook-owned |
| Reply receipts / inbox (antigravity, opencode) | core/antigravity-inbox format | core | drainCommands `writeReceipt(dir,id,mid,"x")` :1626; handleReplyCommand (core) | `receiptOf` :1625, `readReceipts` :1467 | core |
| `<CC_DIR>/session-trace.log` | one JSON line per event `{ts, pid, ...event}` | append, 0600; truncated to 0 once per process if >256 KiB (core/shared.ts:148) | traceFocus :1332, tracePicker :499 (fixed shape `event:"plan-picker"`, core :172) | — | Local only |
| `<CC_DIR>/free-mode` | epoch-ms text | atomic (core markFreeMode) | postEvent via applyTierFromResponse :1117 (2xx deletes, 403 `entitlement suspended` writes) | postEvent isFreeMode :1096 (fresh < 15 min), lanConfigFor :1069 (existence = blocked) | Cleared only by a "pro" answer |
| `<CC_DIR>/no-hold` | flag file (existence) | — | — | localApprovalsState (core :543) → header `x-cc-approvals` | User toggle |
| `$HOME/.local/share/devin/cli/sessions.db` (+ `-wal`) | SQLite | read-only | — | devinDbMtimeMs :2190 (stat mtime), devinRejectedAt (core) | Devin-owned |
| Transcript / rollout files (`record.transcript`) | JSONL | read-only | — | readSuffix last 8192 bytes (:2274, :2404); adapter classifiers | Agent-owned |

### Network

**POST `${config.url}/v1/cc/event`** — postEvent :1090
- Headers (watchdogEventHeaders :1036, this exact set): `content-type: application/json`, `x-cc-pairing: <config.pairingId>`, `x-cc-auth: <config.pcSecret>`, `x-cc-version: <PLUGIN_VERSION>`, `x-cc-approvals: on|off`, `x-cc-role: watchdog`. Only this POSTer may send `x-cc-role` (worker attaches queued commands only to such requests and consumes them).
- Body: the v2 envelope; `lanHint` appended as the last key when the publisher hands one out.
- Timeout: 2000 ms default (`POST_TIMEOUT_MS` :1074); callers may pass `timeoutMs` (heartbeat stale beat uses 5000, watchdog-b).
- Status → outcome (:1020): 2xx delivered; 404/410 revoked; all else failed. Thrown fetch → failed (`detail.error` "timeout" if `TimeoutError`, else "network").
- Side effects: tier marker (2xx clear, 403+`entitlement suspended` set); on delivered parse JSON body for `commands`; settle the LAN hint (published only on delivered).
- Free mode (fresh marker): no request; returns delivered.
- Envelopes sent from this slice (clear JSON, key order as built):
  - end: `{v:2, sessionId, op:"end", prio:0, ts, [startedAt], [at]}` — no blob (:287)
  - done: `{v:2, sessionId, op:"done", prio:0, ts, blob, [startedAt]}` (:361)
  - needsAttention: `{v:2, sessionId, op:"update", prio:1, ts, [attentionKind:"userInput"], blob, [startedAt]}` (:416)
  - working: `{v:2, sessionId, op:"update", prio:0, ts, blob, [startedAt]}` (:460)
  - heartbeat: `{v:2, sessionId, op: rec.op ?? "update", prio: rec.prio ?? 0, ts, blob: rec.blob, [startedAt], [attentionKind]}` (:997)
  - provisional: `{v:2, sessionId:"codex-pid-<n>", op:"start"|"done", prio:0, ts, blob}` (:1885)
- Response `commands` shape: `{"ok":true, …, "commands":[{"id":"<opaque>","blob":"<sealed>"}]}`; key omitted when empty; max 8 taken per response.

**POST `${config.url}/v1/cc/decision/resolve`** — via core resolveOnRelay (codex-remote-input.ts:262), called from acceptLanAnswer :1792 (after 5000 ms) and releaseFocusedTuiUserInputHold :1414 (fire-and-forget). Headers content-type, x-cc-pairing, x-cc-auth, x-cc-version (no x-cc-role, no x-cc-approvals). Body `{"requestId":"…"}`. Every failure swallowed; never a gone strike.

**LAN listener** (core/lan-listener) — this slice only provides sinks: `acceptLanCommand` (pushes `{id:"lan:"+nonce, blob}` into the shared buffer and drains immediately) and `acceptLanAnswer`. Listener handle `activeLanListener` :1058 feeds the hint publisher's address.

**Codex app-server bridge** — `interruptSession` calls `activeCodexInterrupt(threadId=sessionId, turnId=record.turnId)` (set by run() :4654 to `bridges.interruptTurn`). Results `sent|unavailable|failed`.

### Process / OS

- No child processes spawned directly in lines 1-2592. Indirect: adapter discovery/locate (`ps -axo pid=,tty=,args=`, `ps -p <pid> -o lstart=`, `lsof -a -p <pid> -d cwd -Fn`, core/adapter.ts:1517-1667, PATH-resolved execFile), terminal focus (osascript, core/terminal-focus), devin `sqlite3` (core), git HEAD reads for `branch` (core sessionBranch/resolveGitDir).
- Signals: `process.kill(pid, 0)` liveness only (core pidAlive; EPERM ⇒ alive).
- `os.hostname()` with `/\.local$/` stripped, unless `config.machineName` (:1821).
- Env: `NOMO_CC_DIR`, `HOME` (via core). `process.argv` sniffing: any arg `"test"` or ending `.test.ts` disables default trace writes (:498, :1331) and, through `lanRunningUnderTest()`, the default hold reader (:1383, :2110), interrupt-flag writer (:1428) and reply dir (:1618).
- Contract: nothing on stdout; every error swallowed (file header :25).

### Crypto

- All blobs: `encryptBlob(config.e2eKey, plaintextObject)` / `decryptBlob` (core/crypto): AES-256-GCM, 12-byte IV, 16-byte tag, standard padded base64 of iv‖ct‖tag, plaintext = JSON.stringify(object) (key order = insertion order, so builder order is the byte contract).
- Phone→Mac command plaintext: `{"kind","sessionId","ts" (epoch MS),"nonce", ["mid"], ["text"]}` sealed by the phone under e2eKey; the GCM tag is the authenticity check; validation order in drainCommands (WDA-58).
- Synthetic LAN answer from Open-on-Mac: `{requestId, decision:"allow", ts: floor(now/1000)}` (epoch SECONDS) (:1408).
- Blob size budget: appendFittedPlanAndDebug (core/shared.ts:397) keeps the sealed blob ≤ `BLOB_FIT_CHARS = 3008` base64 chars; `dbg` dropped first, then `plan` truncated.

Blob plaintext key orders built here (optional keys omitted when absent, never null/empty):
- done (:322): `status, title, machine, label, agent, turnStartedAt, model, at, folderKey, branch, sid, pluginVersion, <the record's outcome, outcomeReason, stopCode, resetAt, approvals (Codex)>, <opencode carried: controls, outcome, outcomeReason, stopCode, resetAt, bgAgents, replies>, surface, plan, dbg`
- needsAttention (:381): `status, title, machine, label, detail, agent, turnStartedAt, model, at, folderKey, branch, sid, pluginVersion, <carried: controls, replies>, surface, plan, dbg`
- working (:434): `status, title, machine, label, agent, turnStartedAt, model, at (always), folderKey, branch, sid, pluginVersion, <carried: controls, phase, retryAt, retryReason, replies>, surface, plan, dbg`
- provisional (:1864): `status, title, machine, label, agent, at, folderKey, branch, sid, dbg`
- `dbg` (codex only): `"<ver> ev:<e> cls:<c> mk:<m> dq:<d>(<disp>) ttl:<t> by:wd"` (core formatPlanPickerDebug :48) + optional ` cxbridge:down`.

### Timers and constants

| Name | Value | Line |
|---|---|---|
| POLL_MS | 5000 | :76 |
| PAIRING_TTL_MS | 600_000 | :80 |
| SESSION_STALE_MS | 86_400_000 | :84 |
| IDLE_GRACE_MS | 1_800_000 | :90 |
| HEARTBEAT_AFTER_MS | 300_000 | :106 |
| CODEX_TUI_SESSION_START_SKEW_MS | 30_000 | :586 |
| CODEX_TUI_SESSION_START_FUTURE_SLOP_MS | 2_000 | :587 |
| PLAN_PICKER_VERIFY_MAX_MS | 30_000 | :749 |
| PLAN_PICKER_PENDING_MAX_MS | 3_600_000 | :753 |
| PLAN_PICKER_RECENT_DONE_MS | 1_800_000 | :757 |
| POST_TIMEOUT_MS | 2000 | :1074 |
| COMMANDS_PER_RESPONSE_MAX | 8 | :1202 |
| COMMAND_BUFFER_MAX | 32 | :1204 |
| EXECUTED_COMMAND_IDS_MAX | 64 | :1207 |
| SEEN_NONCES_MAX | 512 | :1214 |
| COMMAND_TTL_MS | 120_000 | :1218 |
| COMMAND_FUTURE_SKEW_MS | 30_000 | :1223 |
| LAN_COMMAND_ID_PREFIX | "lan:" | :1720 |
| LAN_ANSWER_ECHO_DELAY_MS | 5_000 | :1777 |
| INTERRUPT_TAIL_BYTES | 8192 | :2133 |
| WORKING_STALE_MS | 20_000 | :2136 |
| INTERRUPT_DONE_MAX_ATTEMPTS | 5 | :2143 |
| DEVIN_REJECT_SETTLE_S | 3 (seconds) | :2199 |
| CLAUDE_IDLE_REAP_MS | 1_800_000 | :2539 |
| CLAUDE_AWAITING_PROMPT_REAP_MS | 20_000 | :2564 |
| CLAUDE_IDLE_REAP_MAX_ATTEMPTS | 5 | :2575 |
| (core) STATE_HOLD_MAX_AGE_MS | 600_000 | core/session-state.ts:37 |
| (core) FREE_MODE_TTL_MS | 900_000 | core/shared.ts:231 |

Module-global state (process lifetime, never persisted): `heartbeatAt` :111, `doneAttemptsMem` :124, `activeLanListener` :1058, `lanHintPublisher` :1062, `commandBuffer` :1226, `executedCommandIds` :1228, `seenCommandNonces` :1230, `drainChain` :1706.

### Module shape

- No production module imports `cc-watchdog.ts`; it is a standalone entry (dist `cc-watchdog.mjs`, name FROZEN, build.ts:79). Importers are tests only: WT, AIT, AT, CT, CST, OIT, src/core/courier.test.ts, src/core/outbox.test.ts.
- Re-exports core parsers for old importers: `claudeTailPendingApproval, codexLastTurnEvent, codexTailPendingApproval, hasInterruptMarker, lastTurnLine` (:72).
- Symbols (exported or file-local) used by watchdog-b in the same file: `effectiveDoneAttempts, noteDoneAttempt, clearDoneAttempts, readRecordAt, recordMovedSince, isDoneState, pendingDoneSettleWrite, pendingDoneRetryWrite, classifySession, locateCodexOwnedTui, startedAtField, attentionKindField, buildEndEnvelope, buildDoneEnvelope, buildHeartbeatEnvelope, postEvent, lanConfigFor, lanHintPublisher, traceFocus, decisionHoldIsLive, DecisionHoldGateDeps, recordAgent, readAllRecords, publishReplyReceipts, correctPlanPickerVerification, correctResolvedPlanPicker, correctInterrupt, correctPendingApproval, correctIdleProvisional, PLAN_PICKER_PENDING_MAX_MS, CLAUDE_* constants`; run() uses `reconcileProvisionalsSweep, discoverLiveSessions, enqueueDrainCommands, acceptLanCommand, acceptLanAnswer, lanConfigFor, POLL_MS, PAIRING_TTL_MS, IDLE_GRACE_MS`.
- This slice uses watchdog-b symbols: `codexBridgeIsDown` (:4269), `activeCodexInterrupt` (:4194).
- Dependency-injection seams (`deps`): PlanPickerResolutionDeps :464, PlanPickerVerificationDeps :792, DrainCommandsDeps :1338, DiscoverDeps :1944, SweepReconcileDeps :2031, DecisionHoldGateDeps :2091, InterruptDeps :2175, PendingApprovalDeps :2369, publishReplyReceipts deps :1463, acceptLanAnswer deps :1783, postEvent `opts.freeModePath/timeoutMs/detail` :1091. `correctIdleProvisional` has none.
- Core calls (inventoried by other slices): crypto encrypt/decryptBlob; adapter `adapterFor/allAdapters/codexAdapter` seams (`discoverLive, locateTuiPid, detectInterrupt, tailShowsPendingApproval, tailPendingAttentionDetail, tailPendingAttentionKind, pidTurnActive, completedTurnWaitState, completedTurnWaitEvidence, blobAgentFields, ambientPlan, interrupt, interruptFlagSuffix`), `devinRejectedAt, devinSessionsDb`; shared `atomicWrite, readSuffix, sessionBranch, resolveGitDir, sidField, recordVersionField, carriedSessionKeys, appendFittedPlanAndDebug, formatPlanPickerDebug, appendCodexBridgeMarker, isFreeMode, applyTierFromResponse, lanBlockedByFreeMode, localApprovalsState, readDecisionHoldAt, decisionHoldFileName, writeInterruptFlagAt, traceSession, tracePlanPickerDecision, pidAlive, PLUGIN_VERSION`; session-state `stateHoldLive`; antigravity-inbox `antigravitySurface, handleReplyCommand, readReceipts, receiptOf, replyMessageId, writeReceipt`; lan-listener `createLanHintPublisher, lanAnswerStore`; lan-wire `lanRunningUnderTest`; codex-remote-input `resolveOnRelay`; terminal-focus `focusTerminalForPid`; bounded-set `rememberBounded` (insert then evict oldest while size > max).

### Traps for a rewrite

1. **Blob key order is the byte contract.** Plaintext is `JSON.stringify` of an insertion-ordered object; done/attention/working/provisional orders (see Crypto) must match hook.ts buildBlob exactly (`detail` after `label`; `at` after `model`; `folderKey, branch, sid, pluginVersion` then carried keys, `surface`, `plan`, `dbg` last). JS spread semantics: an overwritten key keeps its FIRST position. Optional keys are omitted, never null/"".
2. **`undefined` drops a key on write.** Record rewrites clear markers by spreading `key: undefined` (donePending, doneAttempts, planPicker*, attentionKind in correctPendingApproval). A port that serializes null instead changes every reader's truthiness checks (`=== true`, `typeof === "number"`).
3. **Write-before-POST ordering in the Plan-picker nets** (:556, :719, :921): the record is persisted first so a replaced watchdog sees the new state; then POST; then clear only `donePending` if the blob still matches. Reversing it reintroduces the F12 phone/local divergence.
4. **Two clocks in settlePendingPlanPickerDone** (:522, :541): blob `at` frozen at floor(snapshot.ts/1000) but record `ts` restamped to now. Dropping the restamp made the TTL-settled done born retire-eligible (deleted ~47 s later).
5. **Convergence latch** `planPickerSettled` (:774): without it verify ⇄ resolve flip forever (738 POSTs/48 min).
6. **Stale-snapshot guard is not uniform.** Plan-picker nets re-read and compare `ts/lastEvent/op` (+turnId, markers); `pendingDone*Write` helpers encode a matrix; correctInterrupt, correctPendingApproval and correctIdleProvisional wrote the sweep SNAPSHOT spread with no re-read in TypeScript; the Rust engine deliberately changed that (NOM-383): they re-read through `record_unmoved_at` and write nothing over a moved or deleted record. `pendingDoneRetryWrite` is gone in Rust (NOM-384): the done-debt net's failed try counts in its own `sessions/<id>.done-attempts` file (keyed by the record's `ts`) and never rewrites the record, and its delivered settle writes nothing when the re-read finds no record (TypeScript wrote the settled snapshot, resurrecting a row a `SessionEnd` deleted). Port the exact per-net behaviour otherwise.
7. **Retry bound = max(disk, memory)** (:128): the in-memory mirror must survive failing writes; on a capped pin whose write FAILED, memory is NOT cleared (:2303-2308).
8. **Command validation order and remember-before-work** (:1536-1606): id remembered before decrypt; nonce remembered after freshness; both check-then-insert with no await between (two racing drains → one executor). Bounded sets evict oldest-first (insertion order). `ts` is epoch MILLISECONDS; the synthetic Open-on-Mac answer `ts` is SECONDS.
9. **Hold gate fails OPEN** (:2117) and requires holder pid alive + `at` within 600 s; for the interrupt net it is read only AFTER an interrupt is confirmed and returns `uncorrected` (not `pending`) so the waiting heartbeat continues.
10. **classifySession check order** (:221-241): malformed → codex retired marker (before staleness) → 24 h stale → antigravity CLI keep → owner pid (codex `tuiPid` wins). `kill(pid,0)` EPERM = alive.
11. **NOM-173**: discovery persists the provisional record on every POST outcome except `revoked` (:1995); a timed-out start often landed.
12. **readSuffix byte slicing** (core/shared.ts:2448): last 8192 BYTES decoded as UTF-8 — a split multibyte char becomes U+FFFD and a partial first line must just fail JSON parse and be skipped (adapters rely on this).
13. **Free mode returns `delivered` without sending** (:1096), so callers delete/settle records; but the LAN gate uses marker EXISTENCE (even expired), while event sending uses the 15-min freshness — two different predicates on the same file.
14. **attentionKind placement differs by envelope**: before `blob` in buildNeedsAttentionEnvelope (:420), after `startedAt` in the heartbeat (:999); it is emitted on attention only for `agent==="codex"`.
15. **`detail.error` keys off the JS `TimeoutError` name** from AbortSignal.timeout (:1134); the trace vocabulary (`timeout|network`) is what diagnostics grep for.


---

# Part 7 — Helper, second half (cc-watchdog.ts 2593–end)


All cites are `src/entries/cc-watchdog.ts:<line>` unless another path is given. `CC_DIR` =
`$NOMO_CC_DIR` or `$HOME/.config/cc-status` (src/core/shared.ts:124).

### Files on disk

| Path | Format | Mode / atomic | Written by (this slice) | Read by | Lifetime |
|---|---|---|---|---|---|
| `CC_DIR/sessions/<id>.json` | session record JSON (`SessionRecord`, core/shared). Fields this slice WRITES: `lastEvent`, `sentDone`, `op`, `doneAttempts` (number or removed), `awaitingPrompt` (removed), `donePending` (removed), `updatePending` (removed), `blob`, `pairingId`, `title`, `tuiPid`. Rewrites are `{...record, …}` spreads, so existing keys keep their original position and new keys append; `undefined` drops the key in JSON.stringify. | 0600, `atomicWrite` (temp `<path>.<pid>.<seq>.tmp` + rename, core/shared.ts:2473) | correctIdleOnce :2864, :2895, :2904; correctPendingDone :3063, :3092, :3102; correctPendingUpdate :3208, :3224; resealForPairing :3282; retireDoneStale :3442; repairTitle :3600 | sweep :3886 (raw `readFile` + JSON.parse), `readRecordAt` :161, settle tick :2682 | deleted by `unlink` in sweep :4106 and retire :3452 |
| `CC_DIR/sessions/<id>.json` (retired Codex owner marker) | exactly `{"pid":tuiPid,"machine":…,"label":…,"ts":…,"agent":"codex","tuiPid":tuiPid,"retiredAt":now}` (machine/label omitted if undefined) | 0600 atomic | retireDoneStale :3442-3450 | classifySession (slice A :226), discovery (slice A) | kept while the TUI lives; deleted silently by the sweep when the TUI dies; a real hook rewrites it whole |
| `CC_DIR/sessions/<id>.hold` | decision-hold marker `{blob, at, pid, requestId?}` (core/shared `readDecisionHoldAt`) | — | unlinked by pruneStaleDecisionHolds :3806 | `decisionHoldIsLive` (slice A :2103), prune :3804 | removed when holder dead / unreadable / no pid |
| `CC_DIR/watchdog.pid` | text `"<pid> <version>[ <build>]"` single spaces (core/shared.ts:1982); parse splits on whitespace (:1989) | `atomicWrite` with NO mode (process umask) | claimSingleInstance :4536 | claim :4524, `isRightfulWatchdogOwner` :4554 every cycle, `successorHoldsPidfile` :4571, hooks' ensureWatchdog (core) | unlinked only when its pid is ours: idle exit :4816, finally :4836, SIGTERM/SIGINT :4854 |
| `CC_DIR/config.json` | pairing config (core `loadConfig` / `loadPendingConfig`) | — | deleted by removePendingConfig :4599; by `removeRevokedConfig` (core/shared.ts:2496) on teardown :4764 | loadConfig each cycle :4718; loadPendingConfig :4777 | — |
| `CC_DIR/pair.html` | pairing page (holds QR secret) | — | deleted with pending config :4605 | — | — |
| `CC_DIR/gone-strikes` | integer text | atomic (core) | via `recordGoneStrike` / `resetGoneStrikes` / `removeRevokedConfig` (core) from :4126, :4141, :4708 | same | shared with hooks |
| `CC_DIR/free-mode`, `CC_DIR/last-send` | core markers | — | deleted by `removeRevokedConfig` on teardown | `isFreeMode` in settleGoneStrikes :4141; `lanConfigFor` | — |
| `CC_DIR/session-trace.log` | JSON lines `{ts, pid, ...event}` (core/shared.ts:148), 0600, append, truncated once per process if >256 KiB | append | traceFocus :1326 / traceSession | humans | — |
| `CC_DIR/outbox/` | hook frames | — | courier (core/courier) `scan`/`dropAll`/`drainForExit` | courier | dropped on teardown |
| Devin grants beside a record | core | — | `forgetDevinGrants(path)` after every record delete :3453, :4110 | — | — |
| `record.transcript` | Claude JSONL / Codex rollout / agy path | read-only | — | stat mtime (:2594); Codex: last 8 KiB + stat (:2831-2832); title: first 128 KiB (:3570) | — |
| `$CODEX_HOME/app-server-control/app-server-control.sock` (default `~/.codex/…`) | unix socket | — | — | probe by connect each paired cycle (core/shared.ts:670, :734) | — |
| Antigravity data dir / DB, reply receipts, nudge and stop flags in SESSIONS_DIR | core | — | — | antigravityRunStatus, nudgedRecently, readReceipts, antigravityStopRequested, sweepStrandedReplies | — |

### Network

All HTTP from this slice's nets goes through `postEvent` (slice A :1090): `POST {config.url}/v1/cc/event`,
headers from `watchdogEventHeaders` (:1036): `content-type: application/json`, `x-cc-pairing`, `x-cc-auth`,
`x-cc-version`, `x-cc-approvals`, `x-cc-role: watchdog`; body = envelope JSON (+ optional `lanHint`);
`AbortSignal.timeout(timeoutMs ?? 2000)`. 2xx → delivered (and commands in the body are buffered); 404/410 →
revoked; anything else / throw → failed. Free mode short-circuits to "delivered" with NO request.

| Sender | Envelope | Timeout | 2xx | fail | 404/410 |
|---|---|---|---|---|---|
| idle reap :2881 | `buildDoneEnvelope`: `{v:2, sessionId, op:"done", …, ts: now, blob}` blob `at = floor(record.ts/1000)` | 2000 | pin done | doneAttempts+1, cap 5 → local pin | sweep revoked |
| pending done :3076 | same, `at` frozen or omitted | 5000 | settle | doneAttempts+1, cap 5 → drop debt | revoked |
| pending update :3205 | `buildHeartbeatEnvelope` of fresh record: `{v:2, sessionId, op, prio, ts: now, blob (verbatim), startedAt?, attentionKind?}` | 5000 | clear `updatePending`; back-off reset | back-off doubles | revoked (back-off untouched) |
| reseal :3266 | `buildTitleRepairEnvelope` sealed under current key, `at = floor(ts/1000)` | 5000 | restamp blob+pairingId | back-off | revoked |
| retire :3423 | `{v:2, sessionId, op:"end", prio:0, ts, startedAt?, at}` no blob | 2000 | delete / marker ("retired") | delete / marker ("retired-offline") | keep record, revoked |
| title repair :3594 | `buildTitleRepairEnvelope`, envelope `ts = Date.now()`, blob `at = floor(that now/1000)` | 2000 | write title+blob+pairingId | nothing | revoked |
| stale heartbeat :4049 | `buildHeartbeatEnvelope(…, Date.now(), pairingId, held)` | 5000, back-off gated | throttle set | nothing mutated, back-off | revoked |
| waiting / greet beat :4049 | same | 2000 | throttle(s) set / greet claimed | nothing | revoked |
| dead-pid end :4082 | `{v:2, sessionId, op:"end", prio:0, ts, startedAt?}` | 2000 | delete | keep, retry | revoked |
| stale (24 h) end :4099 | same | 2000 | delete | delete anyway | revoked |

Other requests started here but owned by core: hold-card resolve `resolveOnRelay(config, requestId)`
(:3867, core/codex-remote-input.ts:262, fire-and-forget); pending-pairing completion
`completePendingPairing(pending, config.json, {fetchTimeoutMs:2000, ackAttempts:1})` (:4620); presence loop
(:4705, core/presence); activity upload (:4698, core/activity); courier uploads (:4670, core/courier).

Sockets opened here (owned by core): LAN listener `createLanListener` (:4659, core/lan-listener; port
persisted in `lan.json`), bound only after the pidfile claim; Codex bridge connects via
`codex app-server proxy` (core/codex-remote-input-bridge) only while the control socket accepts connects.

### Process / OS

- Entry gate `import.meta.main` (:4843). No stdout/stderr ever; exit code ALWAYS 0 (`process.exit(0)` :4867,
  signal path :4857). `unhandledRejection` swallowed (:4848).
- Signals handled: SIGTERM, SIGINT → release pidfile, bridge shutdown, LAN stop, exit(0) after 250 ms (unref'd
  timer) (:4853-4861). Signals SENT: none by this slice (core's startCodexAppServerDaemon SIGTERMs its own
  child on its 8 s timeout).
- Children: `codex app-server daemon start` (PATH, stdio ignore) via `startCodexAppServerDaemon`
  (core/shared.ts:758, :797), at most once per 300 s while paired and the socket is absent; `codex app-server
  proxy` via the bridge (core). `ps -o args= -p <pid>` (PATH, execFileSync) for pidfile holder identity
  (core/shared.ts:2602). Codex TUI location (`locateCodexOwnedTui` :247 → adapter locateTuiPid) may scan the
  process table (core/adapter).
- Liveness: `process.kill(pid, 0)`; EPERM = alive (core/shared.ts:2557).
- Env read: `NOMO_CC_DIR`, `HOME` (CC_DIR), `CODEX_HOME` (socket path, core). argv is read by
  `lanRunningUnderTest` (core/lan-wire.ts:175) and `traceFocus` (:1331): any arg `test` or `*.test.ts` turns
  off prune, hold reads, stranded-reply resume, daemon start and trace output.
- Platform branches: none in this slice.

### Crypto

- Reseal and title repair seal a fresh blob with `encryptBlob(config.e2eKey, plaintext)` (:3525, core/crypto:
  AES-256-GCM, iv 12 + ct + tag 16, padded base64). Plaintext key order is load-bearing for byte parity with
  the hook (WDB-43): `status, title, machine, label, <adapter blobAgentFields>, turnStartedAt?, model?, at?,
  folderKey?, branch?, sid?, version?, <carried OpenCode keys>`, then plan/dbg appended by
  `appendFittedPlanAndDebug`. Codex `dbg` gets `cxbridge:down` appended while the daemon is down.
- Heartbeat / pending-update re-send the stored blob verbatim; they refuse a blob whose record `pairingId`
  differs from the current one (key-rotation guard, slice A :996).

### Timers and constants

| Name | Value | Line |
|---|---|---|
| POLL_MS | 5000 | :76 |
| PAIRING_TTL_MS | 600_000 | :80 |
| SESSION_STALE_MS | 86_400_000 | :84 |
| IDLE_GRACE_MS | 1_800_000 | :90 |
| HEARTBEAT_AFTER_MS | 300_000 | :106 |
| CLAUDE_IDLE_REAP_MS | 1_800_000 | :2539 |
| CLAUDE_AWAITING_PROMPT_REAP_MS | 20_000 | :2564 |
| CLAUDE_IDLE_REAP_MAX_ATTEMPTS | 5 | :2575 |
| ANTIGRAVITY_SETTLE_GRACE_MS | 10_000 | :2617 |
| ANTIGRAVITY_TURN_INPUT_SLACK_MS | 5_000 | :2650 |
| ANTIGRAVITY_SETTLE_TICK_MS | 10_000 | :2667 |
| PENDING_DONE_FAST_ATTEMPTS (was PENDING_DONE_MAX_ATTEMPTS; D79: no cap, the back-off after it) | 5 | `correctPendingDone` |
| PENDING_DONE_GRACE_MS | 4000 | :2942 |
| PENDING_DONE_POST_TIMEOUT_MS | 5000 | :2946 |
| PENDING_UPDATE_POST_TIMEOUT_MS | 5000 | :3140 |
| RESEND_BACKOFF_MAX_MS | 60_000 (back-off 5,10,20,40,60 s) | :3144 |
| RETIRE_AFTER_MS | PLAN_PICKER_PENDING_MAX_MS (3_600_000, :753) + 900_000 = 4_500_000 | :3325 |
| TITLE_REPAIR_HEAD_BYTES | 131_072 | :3481 |
| Codex idle-reap rollout tail | 8 KiB | :2831 |
| WAITING_HEARTBEAT_AFTER_MS | 5_000 | :3666 |
| BRIDGE_OP_DEADLINE_MS | 15_000 | :4204 |
| PLAN_PICKER_STATUS_QUERY_DEADLINE_MS | 2_000 | :4206 |
| BRIDGE_REARM_MS | 600_000 | :4228 |
| BRIDGE_DAEMON_START_COOLDOWN_MS | 300_000 | :4254 |
| signal exit delay | 250 ms | :4857 |
| default POST timeout (slice A) | 2000 | :1074 |
| GONE_STRIKE_LIMIT (core) | 2 | core/shared.ts:206 |
| Cross-repo: worker DONE_ALERT_MIN_TURN_MS | 60_000 (must exceed 20+5+5×5 s) | comment :2547 |

### Module shape

Exports defined in this slice: `isClaudeIdleReapEligible`, `ANTIGRAVITY_SETTLE_GRACE_MS`,
`antigravityRunSettled`, `antigravityTurnContinuing`, `ANTIGRAVITY_SETTLE_TICK_MS`, `antigravitySettleTick`,
`antigravityOwnerGone`, `IdleReapDeps`, `correctIdleClaude`, `PENDING_DONE_GRACE_MS`,
`PENDING_DONE_POST_TIMEOUT_MS`, `shouldPendingDoneCheck`, `courierOwns`, `PendingDoneDeps`,
`correctPendingDone`, `PENDING_UPDATE_POST_TIMEOUT_MS`, `RESEND_BACKOFF_MAX_MS`, `resendBackoffMs`,
`resendAllowed`, `noteResend`, `resetResendBackoff`, `shouldPendingUpdateCheck`, `correctPendingUpdate`,
`shouldReseal`, `resealForPairing`, `RETIRE_AFTER_MS`, `isRetireEligible`, `RetireDeps`, `retireDoneStale`,
`buildTitleRepairEnvelope`, `shouldRepairTitle`, `titleRepairedRecord`, `repairTitle`, `shouldHeartbeat`,
`WAITING_HEARTBEAT_AFTER_MS`, `isWaitingSession`, `shouldWaitingHeartbeat`, `shouldGreetHeartbeat`,
`HeartbeatKind`, `heartbeatKind`, `PruneHoldsDeps`, `pruneStaleDecisionHolds`, `SweepResult`,
`goneStrikeShouldTeardown`, `settleGoneStrikes`, `withDeadline`, `setCodexBridgeDown`, `codexBridgeIsDown`,
`RemoteInputBridgeLike`, `DaemonDownCause`, `BridgeSupervisorDeps`, `createBridgeSupervisor`,
`WatchdogOwnershipDeps`, `isRightfulWatchdogOwner`, `enforceWatchdogOwnership`, `successorHoldsPidfile`,
`pendingPairingExpired`. Not exported: `sweep`, `run`, `claimSingleInstance`, `releaseSingleInstance`,
`selfHealPairing`, `removePendingConfig`, `idleReapAgeEligible`, `statusFromRecord`.

Importers outside this file: tests only, plus `codexBridgeIsDown` used inside this file by the slice-A blob
builders; `courierOwns`/`correctPendingDone`/`correctPendingUpdate` are imported by core/courier.test.ts and
core/outbox.integration.test.ts; `successorHoldsPidfile` by core/outbox.test.ts. Production code in core does
NOT import cc-watchdog (it is a leaf entry).

DI seams: `IdleReapDeps` (:2725), `PendingDoneDeps` (:2976, shared by pending-update and reseal),
`RetireDeps` (:3345), repairTitle `deps.post/resolve` (:3558), `PruneHoldsDeps` (:3787), `SweepDeps`
(:3852, only threadWaitState), `BridgeSupervisorDeps` (:4289), `WatchdogOwnershipDeps` (:4540),
antigravitySettleTick `{dir, now, reap}` (:2673). `run()` has NO seams.

Module-level mutable state (all reset only by process restart): `heartbeatAt` (:111), `doneAttemptsMem`
(:124), `idleReapInFlight` (:2781), `activeCourier` (:2967), `resendBackoff` (:3152), `greetedPairingId`
(:3731), `waitingBeatAt` (:3838), `activeBridgeShutdown` (:4189), `activeCodexInterrupt` (:4194),
`activeLanShutdown` (:4199), `codexBridgeDown` (:4261), `activeLanListener` (:1058, slice A).

### Sweep order

#### `run()` startup (once)

1. `claimSingleInstance()` — lose → return → `process.exit(0)` (:4634, :4867).
2. `fallbackDeadline = Date.now() + PAIRING_TTL_MS` (:4638); `lastActiveMs = Date.now()` (:4642).
3. `createBridgeSupervisor({onError → trace "bridge"})` (:4648); publish `activeBridgeShutdown`, `activeCodexInterrupt` (:4653-4654).
4. `createLanListener({onCommand: acceptLanCommand, onAnswer})`; `activeLanListener = lan` (:4659-4665). Bind is async, off-stack.
5. `createCourier({retryAllowed: resendAllowed, noteRetry: noteResend})`; `activeCourier`; `await courier.start()` (:4670-4672).
6. Define `stopLan` / `shutdown`; `activeLanShutdown = stopLan` (:4677-4685).
7. Antigravity settle `setInterval(10_000)`, unref'd (:4690-4695).
8. `startActivityLoop()` — scan now, then hourly (:4698).
9. `startPresenceLoop({onResult})` — on change else 60 s (:4705-4710).

#### One loop iteration (`while (true)` :4713)

1. `enforceWatchdogOwnership(shutdown)` — not owner → return (:4717).
2. `config = await loadConfig()`; `tickConfig = config` (:4718-4719).
3. `courier.ensureWatching(); await courier.scan()` (:4723-4724).
4. `await bridges.sync(config)` (:4729).
5. `setCodexBridgeDown(bridges.daemonDown)` (:4734).
6. `lan.sync(lanConfigFor(config))` (:4740).
7. If paired: `await reconcileProvisionalsSweep(config)` then `await discoverLiveSessions(config)` (:4745-4748).
8. `result = await sweep(config, {threadWaitState})` (:4749) — inside:
   1. `readdir(SESSIONS_DIR)` (:3859); `now = Date.now()` (:3863).
   2. `pruneStaleDecisionHolds(files, paired ? {resolveCard} : {})` (:3867).
   3. `pairingIsNew`, `lanConfig` computed (:3875, :3879).
   4. Per `*.json` file in readdir order: parse (:3886) → `classifySession` (:3890) →
      - keep + codex retired marker → remaining++ (:3894);
      - keep + antigravity → stranded-reply resume (+ receipts publish) (:3899-3910), then continues below;
      - keep (paired): plan verification (:3916) → pending done (:3935) → retire (:3944) → remaining++ (:3952) → idle provisional (:3959) → resolved plan picker (:3965) → interrupt (:3977) → pending approval (:3989) → idle reap (:3998) → title repair (:4012) → reseal (:4022) → pending update (:4028) → heartbeat (:4033-4064);
      - keep (unpaired): only remaining++ (:3952);
      - end/stale + courier owns → remaining++ (:4073);
      - end (paired) → end POST; non-2xx keeps file (:4077-4092);
      - stale (paired) → end POST, delete anyway (:4093-4102);
      - then delete path: heartbeatAt/doneAttempts drop, unlink, forgetDevinGrants (:4103-4110).
      Any "revoked" → return `{revoked:true}` immediately.
   5. Claim greet if delivered (:4114); return (:4115).
9. If paired: `await enqueueDrainCommands(config)` (:4755).
10. `strikes = await settleGoneStrikes(result.revoked || presenceGone, …)`; `presenceGone = false` (:4758-4759).
11. teardown → `removeRevokedConfig()`, `courier.dropAll()`, return (:4760-4767).
12. retry or revoked → sleep 5 s, continue (:4768-4772).
13. Unpaired: no pending → return; expired → removePendingConfig, return; selfHeal stop → return; cleanup → remove, return; else sleep 5 s, continue (:4774-4799).
14. `outboxPending = courier.pending()`; activity refresh (:4803-4804); if nothing for ≥ IDLE_GRACE_MS → `releaseSingleInstance()`, `await courier.drainForExit()`, `idleExit = true`, return (:4805-4821). Rust engine: before the release, one last activity scan and an upload of what changed; the loop keeps running while it does (at most 2 min).
15. `await sleep(POLL_MS)` (:4822).

#### Timers outside the loop

- Antigravity settle tick every 10 s (:4690) — runs concurrently with the sweep (guarded per session by `idleReapInFlight`).
- Activity loop hourly (core/activity), presence loop 60 s / on change (core/presence), courier `fs.watch` (core/courier), LAN listener requests (core/lan-listener → `acceptLanCommand` → `enqueueDrainCommands`, serialized with the sweep's drain).

#### Exit triggers (all exit code 0, no output)

| Trigger | Line | Pidfile |
|---|---|---|
| lost claim at start | :4634 | untouched |
| ownership lost at cycle start | :4717 | released only if still ours (it isn't) |
| gone-strike teardown | :4766 | released in finally |
| unpaired, nothing pending | :4783 | released in finally |
| pending expired / selfHeal stop / cleanup | :4789, :4792, :4795 | released in finally |
| idle grace elapsed | :4819 | released BEFORE outbox drain, again in finally |
| SIGTERM/SIGINT | :4853 | released in handler; exit after 250 ms |
| any throw out of run() | :4864 | released in finally |

#### finally (:4824-4840)

clearInterval → stopActivity → `stopPresence(() => idleExit && !successorHoldsPidfile())` (started, not awaited)
→ `shutdown()` (bridge teardown, LAN stop, courier stop) → clear `active*` handles → `releaseSingleInstance()`
→ `await presenceStopped` (≤5 s).

#### Can it run exactly one sweep and exit?

No. There is no flag, env var or argv for a single sweep; `sweep` and `run` are not exported. The only
natural one-cycle exit is the UNPAIRED path with no pending config (:4783): one sweep runs (dead/stale/malformed
records are deleted with no POST) and the helper exits. Paired, a black-box harness can end it after the first
cycle only by removing/rewriting `watchdog.pid` (exit at the next cycle top, ≤ 5 s + work) or by SIGTERM
(250 ms). For a test seam `run()` would need: a poll interval override (POLL_MS, :76, used at :4770/:4797/:4822);
an idle-exit override (IDLE_GRACE_MS :90) or a max-cycles/"once" switch; a settle-tick interval (:2667);
an injectable clock for the per-sweep `now` (:3863) and every in-memory throttle (heartbeat 5 min, waiting
5 s, back-off, bridge cooldown 300 s / re-arm 600 s, PAIRING fallback deadline :4638); and a way to disable or
redirect the codex daemon spawn (PATH today) and presence/activity loops (they hit the same relay URL).

### Traps for a rewrite

1. Net ORDER inside a keep row is the guardrail (WDB-60): pending-done owning a row must stop retire and
   every corrective; a "pending" (not delivered) verdict still owns the row; retire must not run while the
   courier owns the session; a retired row must NOT increment `remaining`.
2. Stale-snapshot re-reads before POST and before write in every net; the idle reap treats a missing record
   as moved (never resurrect), while pending-done treats an unreadable re-read as "write the snapshot".
   Different rules per net — copy them exactly.
3. Frozen `at` vs now `ts`: corrective dones and retire ends carry blob/envelope `at = floor(record.ts/1000)`
   (epoch SECONDS, floor) while envelope `ts` is now (ms). Title repair uses `at = floor(now/1000)` and
   `ts = now` (NOT record.ts+1). Pending-update resends use `ts = now`.
4. Retry bound = max(persisted `doneAttempts`, in-memory count); memory bumped BEFORE the disk write, and
   cleared only when the pin/settle write landed — so a read-only disk still caps at 5.
5. `RETIRE_AFTER_MS` must be derived (plan-picker TTL + 15 min), never a literal 1 h.
6. One pairing-wide back-off shared by pending-update, reseal, stale heartbeat AND courier held-end retries;
   revoked never feeds it; waiting/greet beats never touch it.
7. Greet claimed only after a greet 2xx; with no sessions it stays unclaimed; LAN-hint `due` also forces it.
8. `delivered` (strike reset) counts only real 2xx; free-mode "delivered" must not reset strikes; presence
   gone counts as a strike, presence success resets.
9. Pidfile: claim compares version AND build stamp (and "higher version wins"), but the per-cycle owner check
   compares only pid + version. Release only when the pid is ours. Idle exit releases BEFORE draining the outbox
   (race with hooks that re-check the pidfile after writing a frame).
10. Antigravity: settle tick and sweep can reap the same session concurrently — the in-flight set is what
    prevents a double done. Antigravity done write also stores the new blob (others don't).
11. Codex idle reap: only the 30-min clock (never the 20 s awaiting-prompt clock), live correlated TUI, and an
    exact rollout read where ANY IO error means "not idle" (opposite of the transcript-mtime veto, where a
    stat error means "eligible").
12. Bridge: never await bridge IO on the sweep path; detach with a 15 s deadline; daemon-start cooldown is
    stamped at launch, shared by both down signals; the start is PATH `codex` — tests must isolate PATH.
13. The `bun test` argv switch (`test` / `*.test.ts`) silently disables prune, hold reads, stranded replies,
    daemon start and tracing; a Rust port should make this an explicit test flag, not argv sniffing.
14. Record rewrites via object spread keep the original key order and drop `undefined` keys; retired marker has
    a fixed 7-key order. Readers parse JSON, so order is not believed load-bearing for records, but the blob
    plaintext order (title repair/reseal) is.
15. Heartbeat failure mutates nothing (not even the throttle); a null heartbeat envelope (no blob / old pairing)
    is silently skipped, while pending-update with a null envelope DROPS the debt.


---

# Part 8 — Cursor, Antigravity, Devin, OpenCode, launch, install, packaging


Paths relative to /Users/karrix/nomo-rust-engine (branch feat/2.5.4-rust-engine). Each section is grouped by sub-area.

### Files on disk

#### Launch, shim, manifests, build

- `${NOMO_CC_DIR:-$HOME/.config/cc-status}/` — state dir; run.sh `mkdir -p` + `chmod 700` before installing the shim (plugin/scripts/run.sh:156). CC_DIR in TS: `process.env.NOMO_CC_DIR || $HOME/.config/cc-status`, no XDG branch (src/core/shared.ts:124; mirrored by run.sh:198-200).
- `…/runtime` — one line: absolute runtime path, or `NONE:<epoch-seconds>` negative sentinel (TTL 3600 s). Mode 0600, atomic temp `<path>.$$` + `mv -f`. Writer: run.sh `write_cache` (plugin/scripts/run.sh:205). Readers: run.sh:207; OpenCode `resolveRuntime` (src/opencode/v2.ts:360). Never deleted; self-heals.
- `…/hook-shim.sh` — byte copy of `<root>/scripts/hook-shim.sh`, mode 0700, atomic. Writers: run.sh upkeep (plugin/scripts/run.sh:159); `pair wire-notify` ensureNotifyProgram, only when missing (src/entries/pair.ts:501, atomicWrite 0o700 at :508). Readers: every manifest/command fallback, Codex `notify` in config.toml. Path hard-coded as `$HOME/.config/cc-status/hook-shim.sh` in manifests, commands, notify-wire.ts:35 (ignores NOMO_CC_DIR).
- `…/hook-shim.stamp` — `"<NOMO_SHIM_REV> <absolute plugin root>\n"`; FIELD ORDER FROZEN (root last so spaces survive `read -r rev root`). Mode 0600, atomic, written AFTER the shim (plugin/scripts/run.sh:160). Reader: run.sh:127, hook-shim.sh:94-97 (hook-shim reads `$HOME/.config/cc-status/hook-shim.stamp`, not NOMO_CC_DIR).
- `…/watchdog.pid` — `"<pid> <version>[ <build>]"` (space separated; build = FNV-1a-32 of WATCHDOG_PATH bytes, base36; omitted when unknown, which is the pre-stamp 2-field form). Parsed with `trim().split(/\s+/)`, parseInt-compatible for old readers (src/core/shared.ts:1982, :1989). Written by the watchdog with atomicWrite (src/entries/cc-watchdog.ts:4536), removed by it on exit only if it still owns it (:4578-4579).
- `~/.codex/config.toml` (`$CODEX_HOME/config.toml` if set, src/core/shared.ts:622) — top-level `notify = [...]` line rewritten by pair wire-notify / SessionStart repair; backup `config.toml.bak-nomo` (plugin/codex-skills/nomo-pair/SKILL.md:105-109; src/core/notify-wire.ts:141).
- Host plugin caches read by the shim scan (never written by nomo): `~/.codex/plugins/cache/<marketplace>/nomo/<version>/`, `~/.claude/plugins/cache/<marketplace>/nomo-cc/<version>/`; `.orphaned_at` marker inside a superseded Codex version dir (plugin/scripts/hook-shim.sh:136-149).
- Dev-only: codex-install.sh creates symlinks `~/.codex/plugins/cache/nomo/nomo/<old>` → `<latest>` (plugin/scripts/codex-install.sh:41-46).

#### Installer (nomo-ai)

- `~/.nomo/` — git checkout, created by `git clone` (bin/nomo-ai.mjs:49, :417); updated by pull/fetch; never deleted.
- `~/.claude/plugins/cache/<mp>/nomo-cc[/<ver>]` — read: existence (bin/nomo-ai.mjs:456), version roots (bin/nomo-ai.mjs:1249-1256).
- `~/.codex/plugins/cache/<mp>/nomo[/<ver>]`, `<ver>/.orphaned_at` — read (bin/nomo-ai.mjs:497, :1249-1256).
- `~/.codex/config.toml` — line-scanned for `[marketplaces.<name>]` `source_type` (bin/nomo-ai.mjs:314).
- `${CURSOR_CONFIG_DIR:-~/.cursor}/hooks.json`, `~/.gemini/config/hooks.json`, `~/.config/devin/config.json` — read for markers (bin/nomo-ai.mjs:591, :638, :685).
- `~/.local/share/devin/cli/plugins/lock.json` — JSON `{resolved:[{name}]}` read (bin/nomo-ai.mjs:258).
- `${XDG_CONFIG_HOME:-~/.config}/opencode/` — `plugins/nomo.js`, legacy `plugin/nomo.js`, `commands/nomo-*.md` deleted on uninstall when marked; empty `plugin/` rmdir'd (bin/nomo-ai.mjs:1123-1146).
- `${NOMO_CC_DIR:-~/.config/cc-status}/config.json` — read by isPaired (bin/nomo-ai.mjs:1425).
- `${NOMO_CC_DIR:-~/.config/cc-status}/hook-shim.stamp` — read, format `<shim-rev> <absolute plugin root>` (bin/nomo-ai.mjs:1245; writer is hook-shim.sh, which uses `$HOME/.config/cc-status` without NOMO_CC_DIR, plugin/scripts/hook-shim.sh:94).
- `${NOMO_CC_DIR:-~/.config/cc-status}/short-command` — written `1\n` or `0\n`, plain writeFileSync (not atomic), default mode, dir mkdir -p, errors ignored, only when Nomo is installed and not dry run (bin/nomo-ai.mjs:1621-1626). Reader: src/core/terminal-command.ts:9, :15 (status-cmd, reset, pair output).
- `<real nomo on PATH>/../package.json` — read for name/version (bin/nomo-ai.mjs:1333).

#### Cursor

- `<CC_DIR>/last-hook-cursor` (CC_DIR = `$NOMO_CC_DIR` or `$HOME/.config/cc-status`, src/core/shared.ts:124): epoch-ms decimal text, NO trailing newline, written on every Cursor-host invocation before any gate (src/core/cursor.ts:319). Atomic (shared `atomicWrite`: temp `<path>.<pid>.<seq>.tmp` + rename, src/core/shared.ts:2473-2488), NO explicit mode (umask default, unlike the 0600 files). Reader: status-cmd through `cursorAdapter.hookStampPath()` (src/core/adapter.ts:2705; src/entries/status-cmd.ts:479). Overwritten forever, never deleted.
- `<CC_DIR>/cursor-ignored/<id>`: one EMPTY file per background-agent session id, mode 0600, atomic (src/core/cursor.ts:273, 277). Dir created by `mkdir -p` with default mode. Pruned when mtime is older than 86_400_000 ms, but only during a later background-agent event (src/core/cursor.ts:278-282). Reader: `isIgnored`, existence only (src/core/cursor.ts:285-288).
- `<CC_DIR>/sessions/<id>.json`: written by shared `trackSessionAt` (src/core/cursor.ts:398-403), then patched by a Cursor read-modify-write `JSON.stringify({...written, stoppedGeneration, ownerCheckedAt})`, mode 0600, atomic (src/core/cursor.ts:407-413). Cursor-specific contents: `agent:"cursor"`; `pid` = owner pid or 1; `origin {hook_event_name, cwd?, ppid}`; `turnId` = the prompt's generation; `turnStartedAt` in SECONDS; `sessionStartedAt` in ms; `lastEnvTs`. `stoppedGeneration` and `ownerCheckedAt` (CURSOR ONLY, src/core/shared.ts:1352-1362) sit AFTER `lastEnvTs` (the "APPENDED LAST" key, src/core/shared.ts:1363) because the patch spreads and then appends them. JSON.stringify drops undefined keys, so "absent" is how the marker is cleared. Deleted when op is `end` (trackSessionAt).
- `<CC_DIR>/outbox/*.json`: one frame per send when a helper is confirmed; `event` = the row's origin hook_event_name (src/core/cursor.ts:422; src/core/outbox.ts:562-565). The format belongs to the outbox slice.
- `<CC_DIR>/config.json`: read via `loadConfig()` (src/core/cursor.ts:334). Uses `machineName`, `e2eKey`, `pairingId`, `url`.
- Session trace log (`traceSession`, src/core/shared.ts:148): `create` / `retire` lines (src/core/cursor.ts:415-416).
- Cursor desktop state DB, read-only through `sqlite3 -readonly`: darwin `$HOME/Library/Application Support/Cursor/User/globalStorage/state.vscdb`, win32 `$APPDATA/...`, else `${XDG_CONFIG_HOME:-$HOME/.config}/Cursor/User/globalStorage/state.vscdb` (src/core/adapter.ts:2590-2595). Table `cursorDiskKV`, key `composerData:<conversation_id>`, JSON value with a string `name` (src/core/adapter.ts:2604-2607). Never copied, never written (src/core/adapter.ts:2636-2638).
- `<CURSOR_DIR>/hooks.json` (CURSOR_DIR = `$CURSOR_CONFIG_DIR` or `~/.cursor`, plugin/scripts/cursor-install.mjs:95-96): shared with other tools. Merged, written only when the data changes, as 2-space JSON plus `\n` (plugin/scripts/cursor-install.mjs:176). Written THROUGH a live symlink to its realpath (plugin/scripts/cursor-install.mjs:133). Mode copied from the original via an explicit chmod; a new file gets the umask default (plugin/scripts/cursor-install.mjs:176-177). Temp file `<target>.<pid>.tmp` in the same directory, always removed (plugin/scripts/cursor-install.mjs:174, 185-187). Shape: `{version:1, hooks:{<event>:[{command, timeout}]}}`. `version` is added only when missing.
- `<CURSOR_DIR>/skills/nomo-{pair,reset,status,unpair}/SKILL.md`: source text with `__NOMO_ROOT__` replaced by ROOT, then `trimEnd()` + `\n\n<!-- nomo-cursor-install -->\n` (the ownership marker). Default mode (plugin/scripts/cursor-install.mjs:243-251). Uninstall deletes only `nomo-*` files that carry the marker, then rmdirs the folder if it is empty (plugin/scripts/cursor-install.mjs:253-263).
- `$HOME/.config/cc-status/hook-shim.sh`: hard-coded fallback in every skill command (plugin/cursor-skills/nomo-status/SKILL.md:10 and the others). Not written by this slice (run.sh writes it, plugin/scripts/run.sh:121-162).
- `~/.nomo/` git checkout: the install source. `~/.nomo/plugin` is ROOT (bin/nomo-ai.mjs:49, 245).

#### Antigravity

- `<CC_DIR>/last-hook-antigravity` (CC_DIR = `$NOMO_CC_DIR` or `$HOME/.config/cc-status`): text epoch ms, atomic (shared `atomicWrite`, default mode), written by `runAntigravityHook` on every valid-id run before the pairing gate (src/core/antigravity.ts:246; path from src/core/shared.ts:866). Reader: status-cmd.
- `<CC_DIR>/sessions/<conv>.json`: the session record, written through shared `trackSessionAt` with agent `"antigravity"`, pid, origin `{hook_event_name, cwd?, ppid}` (src/core/antigravity.ts:364). Format owned by the shared slice.
- `<sessions>/<conv>.agy-interrupt`: phone Stop flag, JSON `{"at":<ms>}`, 0600 atomic, written by the helper (shared `writeInterruptFlagAt`, src/core/shared.ts:2374); fresh if `now - at <= 3_600_000`; deleted by the hook on a consuming sync PostInvocation (src/core/antigravity.ts:264), on every Stop event (src/core/antigravity.ts:269), on a new turn over a done row (src/core/antigravity.ts:279), and when stale by the sync-PostInvocation prune (src/core/antigravity.ts:155). Read by the approval hook (src/core/antigravity-approval.ts:333), the wrapper glob (plugin/scripts/antigravity-hook.sh:53) and the helper settle tick.
- `<sessions>/<conv>.<mid>.agy-inbox`: one queued phone message, JSON `{"mid","text","ts"}` (that key order, JSON.stringify), 0600 atomic (src/core/antigravity-inbox.ts:127). Writer: helper via `handleReplyCommand`/`enqueueReply`; consumer: sync PreInvocation (`takeReplies`), helper resume, OpenCode resident plugin (src/opencode/remote.ts:22). Deleted after 24 h by mtime (src/core/antigravity-inbox.ts:168).
- `<sessions>/<conv>.<mid>.agy-inbox.<pid>.take` / `.<pid>.cancel`: transient rename-claims (src/core/antigravity-inbox.ts:141, src/core/antigravity-inbox.ts:158); leftovers pruned after 24 h (src/core/antigravity-inbox.ts:173).
- `<sessions>/<conv>.<mid>.agy-reply`: receipt, one ASCII letter `q|w|d|r|c|x`, 0600 atomic (src/core/antigravity-inbox.ts:86). Ordered by mtime; beyond 16 per conv, final ones older than 1 h are deleted on read (src/core/antigravity-inbox.ts:100); all pruned after 24 h.
- `<sessions>/<conv>.agy-nudge`: text epoch ms of the last Stop-continue, 0600 atomic (src/core/antigravity-inbox.ts:182); deleted on inject (src/core/antigravity-inbox.ts:184); pruned after 24 h.
- `<sessions>/<conv>.agy-resume`: text pid of the agy Nomo started, 0600 atomic (src/core/antigravity-inbox.ts:291); deleted by the sweep when that pid is dead (src/core/antigravity-inbox.ts:322); pruned after 24 h.
- `<sessions>/agy-retry-<sha256 hex of conv + "\0" + key>`: text epoch ms, mode 0600 via `writeFile` (NOT atomic), dir created 0700 (src/core/antigravity-approval.ts:270, src/core/antigravity-approval.ts:277, src/core/antigravity-approval.ts:283). Consumed (unlinked) on first take; expired ones swept on each new write. No `.json` suffix so session readers skip it.
- `<sessions>/<conv>.hold` and related decision-hold files: written by shared `runPermissionHook` during an approval hold (not this slice).
- `${TMPDIR:-/tmp}/nomo-agy-ev.XXXXXX` (umask 077) + FIFO `<that>.out`: status wrapper payload copy and sync pipe; removed by the bundle subshell / wrapper (plugin/scripts/antigravity-hook.sh:26, plugin/scripts/antigravity-hook.sh:36).
- `${TMPDIR:-/tmp}/nomo-agy.XXXXXX`: approval wrapper output capture, removed after read or in the trap (plugin/scripts/antigravity-approve.sh:15).
- `~/.gemini/config/hooks.json`: top-level object of named blocks; Nomo owns key `"nomo"` only; written `JSON.stringify(doc, null, 2) + "\n"` via `<target>.<pid>.tmp` + rename, original mode preserved, through a symlink to its real target; write skipped when data unchanged (plugin/scripts/antigravity-install.mjs:177). Block key order: enabled, SessionStart, PreInvocation, PostInvocation, Stop, PostToolUse, PreToolUse (plugin/scripts/antigravity-install.mjs:149).
- `~/.gemini/config/plugins/nomo/`: copy of plugin/antigravity-plugin with expanded SKILL.md files plus marker `.installed-by-nomo`; swapped in via `<dest>.<pid>.tmp` / `<dest>.<pid>.old` (plugin/scripts/antigravity-install.mjs:78, plugin/scripts/antigravity-install.mjs:89).
- Read only: `~/.gemini/antigravity{,-cli}/settings.json` `permissions.{allow,ask,deny}` (src/core/antigravity-approval.ts:102); `~/.gemini/antigravity{,-cli}/conversation_summaries.db` (title, via adapter src/core/adapter.ts:2757); transcript first 16 KB (src/core/adapter.ts:2840); `~/.gemini/{config,antigravity-cli,antigravity}/plugins/*/plugin.json` and `.claude-plugin/plugin.json` (nomo-cc detection, plugin/scripts/antigravity-install.mjs:129); `<NOMO_CC_DIR or ~/.config/cc-status>/config.json` `e2eKeyB64` (plugin/scripts/antigravity-install.mjs:193).
- Not written ever: `~/.gemini/antigravity-cli/` (runtime data; comment plugin/scripts/antigravity-install.mjs:10), `permissionOverrides` (src/core/antigravity-approval.ts:28).

#### Devin

- `<CC_DIR>/last-hook-devin` (CC_DIR = `$NOMO_CC_DIR` or `$HOME/.config/cc-status`, src/core/shared.ts:124): text `String(Date.now())`, no newline, atomic (temp `<path>.<pid>.<seq>.tmp` + rename, default umask mode), written by `runDevinHook` on every Devin invocation after the `DEVIN_PROJECT_DIR` check and before every other gate (src/core/devin.ts:225; path from src/core/shared.ts:866). Readers: status-cmd hooks row (src/entries/status-cmd.ts:487). Never cleaned.
- `<CC_DIR>/sessions/<id>.json`: the session record. Written/unlinked only through shared `trackSessionAt` (src/core/devin.ts:286-291) with agent `"devin"`, `transcript: ""`, `turnId` = prompt_id, `pid` = owner pid or 1, `origin` `{hook_event_name, cwd?, ppid}` on create, `lastEnvTs` = the envelope ts (APPEND-LAST parameter). Read by `readRecord` (src/core/devin.ts:248). `op:end` unlinks it.
- `<CC_DIR>/sessions/<id>.interrupt`: JSON `{"at":<ms>}`, written by the watchdog (shared `writeInterruptFlagAt`, src/core/shared.ts:2374, mode 0600). Devin reads it on PostToolUse (fresh if `now - at <= 3_600_000`, src/core/shared.ts:2367, 2386) and unlinks it on prompt/Stop/SessionEnd (src/core/devin.ts:235-236). Not consumed on read.
- `<CC_DIR>/sessions/<id>.devin-allow`: Devin Always-allow grants. JSON array (compact `JSON.stringify`, no newline) of `{tool, prefix?}` or `{tool, exact?}` objects, key order `tool` then `prefix`/`exact` (dedupe compares JSON.stringify text, src/core/devin-approval.ts:273). Atomic, mode 0600 (src/core/devin-approval.ts:274). Read-modify-write, no lock (src/core/devin-approval.ts:269-275). Deleted by SessionEnd (src/core/devin.ts:238), watchdog row retirement `forgetDevinGrants` (src/entries/cc-watchdog.ts:3453, 4110), unpair/reset `forgetAllDevinGrants` (src/entries/unpair.ts:63, src/entries/reset.ts:173) and new pairing (src/core/shared.ts:1818). Suffix constant src/core/shared.ts:2408 (not `.json` so record scanners skip it).
- `~/.config/devin/config.json` (Devin's user config; installer only). Merged under `"hooks"`; written `JSON.stringify(next, null, 2) + "\n"`, top-level and foreign key order preserved, via `<target>.<pid>.tmp` + rename through a live symlink; mode = original's bits (new file 0600, chmod'ed), dir created 0700 (plugin/scripts/devin-install.mjs:309-340). Read by Devin, by `devinPluginStandsDown` (text scan, src/core/devin.ts:164), status-cmd (src/entries/status-cmd.ts:482-485) and bin/nomo-ai.mjs (`includes("devin-status.mjs")`, bin/nomo-ai.mjs:685). Hooks never write it.
- `~/.config/devin/config.json.nomo-backup`: byte copy of a JSONC original before the comment-stripping rewrite, mode = original's (plugin/scripts/devin-install.mjs:327-331). Path built from the link path, not the realpath target. Overwritten on each JSONC rewrite; never removed.
- `~/.config/devin/skills/nomo-<name>/SKILL.md` (name ∈ approvals, pair, reset, status, unpair): generated text ending `\n\n<!-- nomo-devin-install -->\n` (marker = `SKILL_MARK`, "never change it without a migration", plugin/scripts/devin-install.mjs:202-203). Written with plain `writeFileSync` (not atomic, default mode), only when different (plugin/scripts/devin-install.mjs:226-244). Uninstall removes only marked files + rmdir (plugin/scripts/devin-install.mjs:246-257).
- `~/.local/share/devin/cli/plugins/lock.json` (Devin's, read only): `resolved[].name === "nomo"` means the native plugin is installed (src/core/devin.ts:142-153; plugin/scripts/devin-install.mjs:99-110; bin/nomo-ai.mjs:256-263).
- `~/.local/share/devin/cli/sessions.db` (Devin's, read only via adapter `devinSessionMeta`, src/core/adapter.ts:2883, 2890): `select json_object('t',title,'m',model,'w',working_directory) from sessions where id='<id>'`; id must match `^[A-Za-z0-9_-]{1,128}$`; title ending `...` ignored; model sliced to 80.
- Repo files the plugin route reads: `.devin-plugin/plugin.json`, repo-root `hooks.json`, `plugin/devin-skills/*/SKILL.md`, `plugin/assets/icon.png`.
- Plugin cache layout assumed by skills: `$HOME/.local/share/devin/cli/plugins/cache/*nomo*/*/plugin` (plugin/devin-skills/status/SKILL.md:11; src/core/devin-approval.ts:133; plugin/scripts/devin-install.mjs:205).

#### OpenCode

- `<CC_DIR>/config.json` — read once per `server()` call via `loadConfig()` (src/opencode/plugin.ts:255). Null → plugin inert for the process lifetime. `CC_DIR = NOMO_CC_DIR || $HOME/.config/cc-status`, fixed at module load (src/core/shared.ts:124).
- `<CC_DIR>/sessions/<sessionID>.json` — written per frame by `trackSession` BEFORE the POST (src/opencode/plugin.ts:232-238). OpenCode-specific values: `agent "opencode"`, `transcript ""`, `pid = process.pid` (the OpenCode server — the watchdog reaps on its death), `origin {hook_event_name:"opencode", cwd?, ppid}` (src/opencode/plugin.ts:268), `planFull` = whole capped todo list (src/opencode/plugin.ts:224). Record format/atomicity owned by core (hook.ts:702).
- `<CC_DIR>/last-hook-opencode` — epoch-ms text, atomicWrite on every frame after the record (src/opencode/plugin.ts:245); read by status-cmd as proof the resident plugin loaded.
- `<CC_DIR>/last-send` — epoch-ms text after a 2xx event POST (src/opencode/state.ts:706).
- `<CC_DIR>/free-mode` — read by `isFreeMode()` (src/opencode/state.ts:690), written/cleared by `applyTierFromResponse` (src/opencode/state.ts:704) (core-owned).
- `<CC_DIR>/no-hold` — read by `localApprovalsState()` for the `x-cc-approvals` header (src/opencode/state.ts:699) and by the hold's no-hold check inside `runPermissionHook` (src/opencode/approvals.ts:469).
- `<CC_DIR>/permission-trace.log` — append-only JSON lines `{ts, pid, agent:"opencode", ...event}`, created mode 0600, truncated to 0 once per process if > 256 KiB (src/opencode/approvals.ts:357-370). Shared with the Claude/Codex holds' trace. Events written here: `oc-hold-threw`, `oc-no-reply`, `oc-replied` (src/opencode/approvals.ts:472-491), `oc-interrupt`, `reply` (src/opencode/remote.ts:72-101), plus everything `runPermissionHook` traces through the injected sink.
- `<CC_DIR>/watchdog.pid` — read (sync) by the 2.x idle guard (src/opencode/plugin.ts:134). Format `"<pid> <version> [<build>]"` parsed by `parseWatchdogPidfile` (src/core/shared.ts:1989).
- `<CC_DIR>/runtime` — run.sh's runtime cache, read by `resolveRuntime` (src/opencode/v2.ts:366); `NONE:<epoch>` is a negative-cache sentinel, not a path (src/opencode/v2.ts:367-369).
- `<CC_DIR>/sessions/<sid>.<mid>.agy-inbox` — phone reply written by the watchdog; claimed by rename to `…agy-inbox.<pid>.take` then unlinked inside `takeReplies` (src/core/antigravity-inbox.ts:137-152), called from src/opencode/remote.ts:84. Content `{"mid","text","ts"}`.
- `<CC_DIR>/sessions/<sid>.<mid>.agy-reply` — receipt, one char `q|d|x` (`d`/`x` written by the plugin, src/opencode/remote.ts:100; mode 0600, atomic, core). Read back by `readReceipts` for the blob's `replies` (src/opencode/plugin.ts:178).
- `<CC_DIR>/sessions/<sid>.oc-interrupt` — `{"at": <epoch ms>}` written by the watchdog; read then UNLINKED before acting (src/opencode/remote.ts:66-70); stale after 120 000 ms.
- `.hold` marker per granted hold — written via `defaultWriteHold()` with `holdId = requestId` (src/opencode/approvals.ts:457-460); format owned by core permission.ts.
- `~/.config/opencode/plugins/nomo.js` (or `${XDG_CONFIG_HOME}/opencode/…`, or `$PWD/.opencode/plugins/nomo.js` with `--project`) — the stub, written by plugin/scripts/opencode-install.sh:102-106; exact bytes `// nomo-opencode-install — regenerate with <ROOT>/scripts/opencode-install.sh\nexport { default } from "<ROOT>/dist/opencode.js";\n`. Not atomic (shell redirect). Read by opencode-update (src/entries/opencode-update.ts:124) and status-cmd via `opencodeStubTarget`.
- `<config>/plugin/nomo.js` — legacy (pre-631f3f2) stub; removed by the installer only if it contains `dist/opencode.js` (plugin/scripts/opencode-install.sh:120-125). Still READ as a candidate by opencode-update (src/entries/opencode-update.ts:109 via `opencodeStubPaths`, src/core/shared.ts:880-884; project form at :114).
- `<config>/commands/nomo-{approvals,pair,reset,status,unpair,update}.md` — generated from plugin/opencode-commands/*.md with `__NOMO_ROOT__` → ROOT and `\n\n<!-- nomo-opencode-install -->\n` appended (plugin/scripts/opencode-install.sh:127-147). Marker string is frozen ("Never change it without a migration", :37-39).
- `<repo>/plugin/.claude-plugin/plugin.json` — `version` read from the working tree and from `git show <upstream>:…` by opencode-update (src/entries/opencode-update.ts:38, :197, :280).
- The plugin never writes the session record's transcript, never reads OpenCode's `opencode.db`.

### Network

#### Installer (nomo-ai)

- No HTTP from nomo-ai itself. Indirect: `git clone/fetch/pull` against `https://github.com/KarrixLee/nomo.git` (bin/nomo-ai.mjs:43, :375, :394, :417); host CLIs `claude`/`codex` marketplace commands; `opencode-update.mjs --dry-run` fetch in preflight, also under `--dry-run` (bin/nomo-ai.mjs:715-719, :754); npm/bun registry for the global install. Prints `https://docs.nomo.gg` (bin/nomo-ai.mjs:1484).

#### Cursor

- Only one request kind, through shared `sendHookFrame`: direct upload `POST <config.url>/v1/cc/event` (src/core/outbox.ts:352), or an outbox file for the watchdog courier (src/core/cursor.ts:417-423). Body is the envelope `{v:2, sessionId, op, prio, ts, blob}` (src/core/hook.ts:488). Headers belong to the outbox slice.
- The direct upload is AWAITED with a 2 s timeout and is not detached, so Cursor's prompt submit can wait up to about 2 s (src/core/cursor.ts:17-24; README.md:375-377).
- Status handling is delegated: `done` counts as delivered only on 2xx; a failed update leaves `updatePending`; a failed done leaves `donePending`; 404/410 adds a gone strike (src/core/cursor.ts:419-421).
- `sessionStart`, throttled tool events, unpaired runs and non-Cursor payloads make NO request (src/core/cursor.ts:323-335, 256).
- Installer: no network. Skill commands start `pair` / `unpair` / `reset` / `status-cmd`, which use the network (other slices; plugin/cursor-skills/nomo-pair/SKILL.md:8-9).

#### Antigravity

- No direct HTTP in this slice. Status frames go through shared `sendHookFrame` (outbox or direct upload; src/core/antigravity.ts:378). Done confirmed only on 2xx; 404/410 counted as gone strike (comment src/core/antigravity.ts:374).
- Approval holds go through shared `runPermissionHook(…, "antigravity")` (src/core/antigravity-approval.ts:358). Tests show the endpoints it uses: `POST /v1/cc/decision` (response `{hold:boolean}`), `GET /v1/cc/decision/<requestId>` (status pending / expired / answered + `answerBlob`), `POST /v1/cc/decision/resolve` (card withdrawn on stop/abandon), `POST /v1/cc/full`, `POST /v1/cc/event` (src/core/antigravity-approval.test.ts:206, src/core/antigravity-approval.test.ts:503).
- Phone→Mac reply commands (`send-message`, `cancel-message`) arrive at the helper over LAN and relay and pass the shared command gates (decrypt, shape, 120 s freshness, nonce replay, known session, batch dedup) before `handleReplyCommand` (comment src/core/antigravity-inbox.ts:5).

#### Devin

- Status frames: no HTTP in this slice directly; `sendHookFrame` (src/core/outbox.ts:556) either writes the outbox or does one direct `POST <url>/v1/cc/event` (src/core/outbox.ts:352), 2 s, with deliverHookFrame bookkeeping. Devin passes meta `{agent:"devin", event:<hook_event_name>, helper?}` (src/core/devin.ts:300).
- Approval hold: all HTTP inside shared `runPermissionHook` (agent "devin"): `POST /v1/cc/decision` (src/core/permission.ts:2261), `GET /v1/cc/decision/<requestId>` (src/core/permission.ts:2333), `POST /v1/cc/decision/resolve` to withdraw (src/core/permission.ts:2577). Devin passes `grant` (card `permissionGrant`) and `deadlineAt`.
- Devin-specific relay facts relied on: `HOLD_BLOCKS_DIALOG.devin = true` (src/core/permission.ts:134); a WORKING settle claims an untouched record (an `update` or a start-only `start`, ts ≤ holdAt) for antigravity/devin/codex, and every working settle leaves `updatePending` debt (NOM-246 H8, both engines; src/core/permission.ts settleHeldRecord, src/core/shared.ts settleDecisionHoldRecordAt).
- Unpaired → zero network on both hooks (src/core/devin.ts:245-246; src/core/devin-approval.ts:373 + runPermissionHook's own config gate).
- Installer: no network.

#### OpenCode

- `POST {config.url}/v1/cc/event` (src/opencode/state.ts:692-703): headers `content-type: application/json`, `x-cc-pairing: config.pairingId`, `x-cc-auth: config.pcSecret`, `x-cc-version: PLUGIN_VERSION`, `x-cc-approvals: "on"|"off"`; body `JSON.stringify(envelope)` (envelope from `buildEnvelope`); timeout 2000 ms. 2xx → delivered; non-2xx → undelivered, no gone-strike handling; throw → undelivered. Skipped (reported delivered) in free mode (src/opencode/state.ts:690). `applyTierFromResponse` runs on every response (src/opencode/state.ts:704).
- `POST {config.url}/v1/cc/decision/resolve` (src/opencode/approvals.ts:518-528): headers content-type, x-cc-pairing, x-cc-auth, x-cc-version (NO x-cc-approvals); body `{"requestId": "<uuid>"}`; 2000 ms; response ignored, errors swallowed.
- Full-text upload: `postFullText(config, sid, "plan", text)` (src/opencode/plugin.ts:231) — no-op when nothing was cut; route owned by core (README lists `/v1/cc/full`).
- Decision hold traffic (`/v1/cc/decision`, poll `/v1/cc/decision/<id>` every 3 s, LAN loopback) is entirely inside `runPermissionHook` (src/opencode/approvals.ts:446-470), with `fetchFn` passed through.
- OpenCode reply (1.x) via the in-process client: `client._client.post({url: "/permission/<id>/reply", body: {reply: "once"|"always"|"reject", message?}})`, `{url: "/question/<id>/reply", body: {answers: string[][]}}`, `{url: "/question/<id>/reject"}` (no body key) (src/opencode/approvals.ts:319-333). Status from `res.response.status`; missing → throw.
- OpenCode reply fallback (only when the client has no `_client.post`): `fetch(new URL(path, serverUrl), {method:"POST", headers?: {"content-type":"application/json"}, body?: JSON})`, 2000 ms (src/opencode/approvals.ts:335-346). `serverUrl` is a fake `http://localhost:4096` in TUI sessions.
- OpenCode 2.x in-process calls (no network): `ctx.permission.reply({sessionID, requestID, decision, message?})` (src/opencode/v2.ts:296), `ctx.session.prompt({sessionID, text, delivery:"steer", id:"msg_nomo_<mid>"})` (src/opencode/remote.ts:91), `ctx.session.interrupt({sessionID})` → `{interrupted}` (src/opencode/remote.ts:76), `ctx.session.get({sessionID})` → Info or `{data: Info}` (src/opencode/plugin.ts:510-514), `ctx.event.subscribe({types, signal})` (src/opencode/plugin.ts:561).
- opencode-update: `git fetch --quiet` is the one network call (src/entries/opencode-update.ts:251); remote must match `REMOTE_IS_OURS` = `^(https://github.com/|ssh://git@github.com/|git@github.com:)KarrixLee/nomo(\.git)?/?$`i (src/core/shared.ts:902).
- No sockets are opened by the plugin itself.

### Process / OS

#### Launch, shim, manifests, build

- Host → hook contract (Claude/Codex/Devin manifests): hook JSON on stdin, passed through run.sh untouched to the runtime (`exec`); status hooks must exit 0 and print nothing; manifests end in `exit 0` (plugin/hooks/hooks.json:4). Devin approve lines force exit 0 after a non-exec run (hooks.json:19, :63).
- run.sh exec chain: `exec bun --config=/dev/null --env-file=/dev/null <args>` or `exec node <args>` (plugin/scripts/run.sh:172-180). Runtime discovery spawns: `command -v` (builtin), `cat` on the cache (:208), `date +%s` (:220, :278), `perl -e '<fork/setpgrp/alarm 5/kill KILL -pgid>' -- "$SHELL" -ilc '<probe>'` piped to `sed -n 's/^NOMORT://p' | tail -n 1` (:265-267), or the same without perl (:269). All PATH-resolved except `$SHELL`.
- hook-shim.sh is fork-free except the final `exec` and, for codex-notify, one background subshell running `run.sh <mjs> <payload>` plus `command -v` and `exec` of the chained program (plugin/scripts/hook-shim.sh:64-78).
- Helper spawn: `spawn(runtime, runtimeArgs(runtime, [WATCHDOG_PATH]), { detached: true, stdio: "ignore" }).unref()`; runtime = `$NOMO_RUNTIME` || `process.execPath` (src/core/shared.ts:2099-2103). OpenCode has its own spawnWatchdog with a resolved runtime because execPath there is OpenCode's binary (src/opencode/plugin.ts:80-92, src/opencode/v2.ts:360).
- Signals: SIGTERM to an outranked/stale-build live watchdog before spawning (src/core/shared.ts:2118).
- Env vars read in this slice: `HOME` (all scripts; shim exits 0 without it), `NOMO_CC_DIR` (run.sh only), `SHELL` (probe), `PATH`, `CLAUDE_PLUGIN_ROOT` (Claude hooks/commands), `PLUGIN_ROOT` (Codex hooks), `DEVIN_PLUGIN_ROOT` / `PLUGIN_ROOT` (Devin root hooks.json), `CODEX_HOME` (notify-wire via codexHome), `NOMO_RUNTIME` (helper runtime override; never set by run.sh), `NOMO_SKIP_WATCHDOG=1` (tests: no spawn, src/core/shared.ts:2091).
- `ps` command-line identity for the watchdog: substring `cc-watchdog` (src/core/shared.ts:1889). If the helper becomes `<root>/bin/nomo <sub>`, the subcommand name must still contain `cc-watchdog` or every older plugin build on the machine (hooks of other agents, OpenCode resident plugin) will treat the live helper as a recycled pid and spawn another.

#### Installer (nomo-ai)

- Spawns (all spawnSync, PATH-resolved by bare name unless noted): `bun --version` timeout 5000 (bin/nomo-ai.mjs:190); `git -C ~/.nomo remote get-url origin | symbolic-ref --short -q HEAD | describe --tags --always` captured (bin/nomo-ai.mjs:215); git clone/fetch/checkout/pull via run() (stdio inherit); `claude …`, `codex …` via run(); process.execPath launches (see Launch map); `bun add|remove -g nomo-ai` / `npm install|uninstall -g nomo-ai` with stdio ignore (bin/nomo-ai.mjs:1398); `bun pm bin -g` / `npm prefix -g` timeout 5000 (bin/nomo-ai.mjs:1354-1355); run.sh by absolute path (bin/nomo-ai.mjs:1291).
- Env read: PATH, HOME (via os.homedir), NO_COLOR, FORCE_COLOR (bin/nomo-ai.mjs:151-152), npm_config_user_agent (bin/nomo-ai.mjs:75, :1346), CURSOR_CONFIG_DIR (bin/nomo-ai.mjs:246), XDG_CONFIG_HOME (bin/nomo-ai.mjs:530, :1123), NOMO_CC_DIR (bin/nomo-ai.mjs:1214), CI (bin/nomo-ai.mjs:1433). argv[1] basename (bin/nomo-ai.mjs:72).
- Signals: SIGINT listener during picker (finish "interrupt") (bin/nomo-ai.mjs:993) and a no-op one during runPair (bin/nomo-ai.mjs:1455-1456); `resize` listener (SIGWINCH) during picker (bin/nomo-ai.mjs:992). Raw mode on stdin during picker (bin/nomo-ai.mjs:1001).
- stdout: progress, plans, summary; stderr: usage errors, failure report, "not installed" line, uninstall failures.
- Exit codes: 0/1/2/130 and child passthrough (see checklist AG-44).

#### Cursor

- Host contract: stdin = Cursor event JSON; stdout and stderr stay empty; exit 0 always (src/entries/cursor-status.ts:5-7, 12-19; src/core/cursor.ts:10-15). Registered on no permission event. `beforeSubmitPrompt` could block via `continue:false`, but printing nothing keeps it inert (src/core/cursor.ts:14-15; plugin/scripts/cursor-install.mjs:50-55).
- Children (owner lookup, only on row creation or the 10-min retry): `ps -o ppid= -p <pid>` per ancestor, depth ≤ 12, stop at ppid ≤ 1 (src/core/shared.ts:2578-2594); `ps -o args= -p <pid>` for `process.ppid` and each ancestor (src/core/shared.ts:2600-2608). Both use `execFileSync("ps")` with a PATH lookup and stderr ignored (src/core/cursor.ts:176-182).
- `realpathSync(argv0)` only for an absolute argv0, only used to accept the `agent` alias (src/core/cursor.ts:178-181).
- `process.kill(pid, 0)` liveness: EPERM counts as alive (src/core/shared.ts:2557-2564; src/core/cursor.ts:378).
- sqlite3 child for the chat title: `/usr/bin/sqlite3` on darwin if present, else PATH `sqlite3`. argv `-init <devNull> -batch -noheader -list -readonly <db> <sql>`, timeout 300 ms, maxBuffer 65_536, stdio `["ignore","pipe","ignore"]`, env passed through (src/core/adapter.ts:2647-2649). Run only on non-throttled tool and stop frames (src/core/cursor.ts:361).
- `ensureWatchdogStatus()` may spawn the detached watchdog; `NOMO_SKIP_WATCHDOG=1` disables that (src/core/shared.ts:2085-2091; src/core/cursor.ts:417).
- `process.ppid` goes into `origin.ppid` on row creation (src/core/cursor.ts:396).
- Env read by the hook: `CURSOR_VERSION` (presence only, src/core/adapter.ts:1014), `NOMO_CC_DIR`, `HOME`, `XDG_CONFIG_HOME`, `APPDATA` (state DB path), `NOMO_SKIP_WATCHDOG`, `CURSOR_CONFIG_DIR` (cursorHome, status side, src/core/shared.ts:630-633).
- Env read by the installer: `CURSOR_CONFIG_DIR` (`||`, so empty means default) `NOMO_CURSOR_INSTALL_TEST_PAUSE_MS` (plugin/scripts/cursor-install.mjs:95, 179), and the test seam `NOMO_CURSOR_INSTALL_TEST_GATE` (every attempt waits for the test's go; BS-AG-153). Home comes from `os.homedir()`.
- Installer exit codes: 0 on success or `--help`; 1 on every refusal, unknown argument or unexpected error. Messages are `cursor-install: …` on stderr, results on stdout (plugin/scripts/cursor-install.mjs:79-93, 267-293).

#### Antigravity

- Status entry argv: `<runtime> dist/antigravity-status.mjs <EventName>`; event from `process.argv[2]` (src/entries/antigravity-status.ts:21). stdout: nothing, or exactly one line on a sync run (terminate / injectSteps / continue / empty). Exit 0 always; hard cap 4 s (src/entries/antigravity-status.ts:12).
- Approve entry argv: `<runtime> dist/antigravity-approve.mjs`; stdout exactly one decision line + `\n`, exit 0 (src/entries/antigravity-approve.ts:12). SIGTERM handler: mark terminated, hard exit after 10 s (src/entries/antigravity-approve.ts:23).
- Env read: `NOMO_AGY_SYNC` ("1" = sync run, src/entries/antigravity-status.ts:22); `NOMO_HOOK_PPID` (owner pid, src/core/antigravity.ts:117); `NOMO_AGY_BIN` (agy override, src/core/antigravity-inbox.ts:224); `PATH`, `HOME` (agyBinary, src/core/antigravity-inbox.ts:225); `NOMO_CC_DIR`, `HOME`, `TMPDIR` (wrappers plugin/scripts/antigravity-hook.sh:22, plugin/scripts/antigravity-hook.sh:26; installer plugin/scripts/antigravity-install.mjs:193); `NOMO_AGY_GUARD_S` (approve guard seconds, default 86280, plugin/scripts/antigravity-approve.sh:13); `HOME` for data dirs (src/core/adapter.ts:2728).
- Child processes: `agy --conversation <conv> --print=<text>` via `spawn` (no shell), cwd = record cwd, detached, stdio ignore, env inherited, unref'd (src/core/antigravity-inbox.ts:233). Binary absolute from NOMO_AGY_BIN / absolute PATH entry / `$HOME/.local/bin/agy`.
- `ps -o ppid= -p <pid>` and `ps -o args= -p <pid>` (PATH `ps`, execFileSync) only when NOMO_HOOK_PPID is unusable (src/core/antigravity.ts:128 → src/core/shared.ts:2584, src/core/shared.ts:2602).
- `kill(pid, 0)` liveness (src/core/shared.ts:2557). No signals are ever sent to agy/Antigravity (SIGINT makes agy exit; src/core/antigravity.ts:19).
- Wrappers: `antigravity-hook.sh` spawns `run.sh` in background (detached or on a FIFO), uses `mktemp`, `mkfifo`, `grep -qF`, `cat`, `rm` (plugin/scripts/antigravity-hook.sh:21). `antigravity-approve.sh` spawns `run.sh` in background, a guard subshell (`sleep 1` loop, `kill -0`, `kill -9`), traps TERM INT HUP (plugin/scripts/antigravity-approve.sh:21).
- Abandon signal for approve: `process.ppid` changes from the value at module load (reparented after the wrapper is SIGKILLed) (src/core/antigravity-approval.ts:318).
- Host contract (Antigravity): every status handler must print a JSON object and exit 0; the wrapper prints `{}` itself (plugin/scripts/antigravity-hook.sh:4). PreToolUse is fail-closed: `{}`, non-zero exit, garbage or timeout BLOCK the tool, so the approve wrapper always prints one of `{"decision":"allow"}`, `{"decision":"auto_approve"}`, `{"decision":"deny","reason":"…"}` (plugin/scripts/antigravity-approve.sh:6).
- Installer: `node plugin/scripts/antigravity-install.mjs [--uninstall] [--verbose]`; exit 0 success, 1 on refusal/error with `antigravity-install: …` on stderr (plugin/scripts/antigravity-install.mjs:50).

#### Devin

- Host contract, status hook: stdin = one Devin hook JSON; stdout empty except the interrupt line `{"continue":false,"stopReason":"Interrupted from Nomo"}\n` on PostToolUse; exit 0 always (src/entries/devin-status.ts:14-22; src/core/devin.ts:202, 206-211).
- Host contract, approve hook: stdout at most one line `{"decision":"approve"}` or `{"decision":"block","reason":"…"}`; nothing = Devin's own prompt (fail-open); exit 0 always (src/entries/devin-approve.ts:12-21; src/core/devin-approval.ts:16-23).
- Env read: `DEVIN_PROJECT_DIR` (presence = Devin is calling; non-empty value = cwd) (src/core/devin.ts:220, 259; src/core/devin-approval.ts:364, 367); `NOMO_DEVIN_CONFIG` (test seam for the config path) (src/core/devin.ts:161); `HOME` (src/core/devin.ts:142; src/core/shared.ts:651); `DEVIN_PLUGIN_ROOT`, `PLUGIN_ROOT` (shell, plugin hooks: hooks.json:7 etc.); `NOMO_DEVIN_INSTALL_TEST_PAUSE_MS` (installer seam, plugin/scripts/devin-install.mjs:323); `NOMO_SKIP_WATCHDOG`, `NOMO_CC_DIR` (shared).
- argv read: `--via=devin-plugin` anywhere in `process.argv` (src/core/devin.ts:125, 163).
- Children: `ps -o ppid= -p <pid>` (up to 12 hops) and `ps -o args= -p <pid>` per ancestor, `execFileSync("ps")` PATH-resolved, only when the record has no pid (src/core/devin.ts:177-180, 266-271; src/core/shared.ts:2584, 2602). `sqlite3` via adapter on non-prompt frames (src/core/adapter.ts:2647). `ensureWatchdogStatus` may spawn the watchdog (src/core/devin.ts:295).
- Owner rule: nearest ancestor whose first argv token's basename is `devin` (`/(^|\/)devin$/`, src/core/devin.ts:167, 173-175) — in practice `devin acp`. Unknown → pid 1 (`CURSOR_UNKNOWN_OWNER_PID`, src/core/cursor.ts:110).
- Signals: approve entry handles SIGTERM/SIGHUP (mark terminated, hard exit after 10 s) (src/entries/devin-approve.ts:25-30). Devin gives up by SIGKILLing the hook's DIRECT child (the `sh` because of `; exit 0`); detected as `process.ppid !== parentAtStart` (src/core/devin-approval.ts:29-33, 357-358).
- stdout EPIPE: status hook resolves on stream 'error' instead of exiting 1 (src/core/devin.ts:204-211). Approve entry exits from the write callback with a 1 s fallback (src/entries/devin-approve.ts:12-16).
- Installer: `node plugin/scripts/devin-install.mjs [--uninstall] [--verbose] [-h|--help]`; stdout lines prefixed `devin-install: `; refusals to stderr + exit 1 (plugin/scripts/devin-install.mjs:261-264, 342-398). Uses `os.homedir()` (plugin/scripts/devin-install.mjs:99, 207, 353). Spawns nothing.

#### OpenCode

- Watchdog spawn: `spawn(runtime, runtimeArgs(runtime, [WATCHDOG_PATH]), {detached: true, stdio: "ignore"}).unref()` (src/opencode/plugin.ts:92). `runtime` is an ABSOLUTE path from `resolveRuntime` (src/opencode/v2.ts:362-386); `runtimeArgs` prepends `--config=/dev/null --env-file=/dev/null` when the basename starts with `bun` (src/core/shared.ts:340-342). `WATCHDOG_PATH` = `<dir of the bundle>/cc-watchdog.mjs` if it exists, else `../entries/cc-watchdog.ts` (src/core/shared.ts:574-576). Never `process.execPath` (OpenCode's own binary) (src/opencode/plugin.ts:79-85).
- `ensureWatchdog({spawnWatchdog})` (src/opencode/plugin.ts:116) — core: pidfile, identity check (forks `ps`, hashes bundle), SIGTERM of an outranked incumbent, spawn. Guarded so it only runs when a runtime resolves (src/opencode/plugin.ts:115-117).
- `kill(pid, 0)` via `pidAlive` in `ocWatchdogServesUs` (src/opencode/v2.ts:354-357).
- `execFile("lsof", ["-nP","-a","-p",String(process.pid),"-iTCP","-FnT"], {timeout: 2000})` — PATH-resolved (src/opencode/plugin.ts:148).
- Env read: `NOMO_RUNTIME`, `PATH` (absolute entries only, split on `path.delimiter`), `HOME` (src/opencode/v2.ts:363-380); `NOMO_CC_DIR`/`HOME` via CC_DIR; `XDG_CONFIG_HOME`/`HOME` via `opencodeStubPaths` (src/core/shared.ts:882); `process.argv` (`serve`, `--stdio`) (src/opencode/plugin.ts:160-161); `process.pid`, `process.ppid` (src/opencode/plugin.ts:237, :268).
- Contract with OpenCode: never print to stdout/stderr, never read stdin, never install `process.on(...)` handlers, never block the event loop, never throw out of `server`/`setup`/hooks (src/opencode/plugin.ts:1-14, src/opencode/approvals.ts:23-31). The hold's `readInput`, `emit`, `delegate`, `trace` are always injected (src/opencode/approvals.ts:446-469).
- opencode-update: `spawnSync("git", ["-C", dir, ...args], {encoding: "utf8"})` PATH-resolved, spawn error → status 127 (src/entries/opencode-update.ts:77-81); `spawnSync(<root>/plugin/scripts/opencode-install.sh, ["--project"]?, {stdio: "inherit", cwd})` (src/entries/opencode-update.ts:330-332). Output via `console.log`; exit 0 (current/updated) or 1 (refused/failed) (src/entries/opencode-update.ts:297-342); `--check` prints usage, exit 0; `--dry-run`/`-n` exit 1 iff blocked (src/entries/opencode-update.ts:346-359).
- opencode-install.sh: bash, `set -euo pipefail`; exit 0 ok, 1 error (stderr `opencode-install: …`), 2 unknown argument (plugin/scripts/opencode-install.sh:35, :55, :60).
- Commands: `exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/<entry>.mjs" …` else `exec "$HOME/.config/cc-status/hook-shim.sh" <entry> …` else exit 1 (plugin/opencode-commands/*.md, e.g. nomo-status.md:8).

### Crypto

#### Cursor

- Nothing Cursor-specific. The blob is sealed by shared `buildEnvelope` with `config.e2eKey` (src/core/cursor.ts:386-390). The input passed in is the allow-listed `{session_id, cwd?}`, so only those fields plus explicit arguments reach the plaintext (src/core/cursor.ts:383, 387).

#### Antigravity

- Retry ticket filename: SHA-256 hex of UTF-8 `"<conv>\0<canonical key>"` (src/core/antigravity-approval.ts:272). Canonical key = recursive key-sorted JSON with JS `JSON.stringify` for scalars, `undefined` → `null` (src/core/antigravity-approval.ts:258). Only compared against tickets the same engine wrote within 90 s.
- Blob sealing is shared `buildEnvelope` with the pairing `e2eKey`; this slice adds append-last extra keys `surface` then `replies` (src/core/antigravity.ts:360).

#### Devin

- No crypto in this slice. Frames are sealed by shared `buildEnvelope` with `config.e2eKey` (src/core/devin.ts:278-282); cards and answers by `runPermissionHook`. The blob input is allow-listed to `{session_id, cwd?, hook_event_name}` (src/core/devin.ts:279).

#### OpenCode

- No crypto in the slice itself. Blobs are sealed by core `buildEnvelope` → `encryptBlob(config.e2eKey, plaintext)` (src/core/hook.ts:460-498, called at src/opencode/plugin.ts:208-214).
- Byte-affecting inputs the plugin controls: the order of the 2.x extra keys (controls, phase, retryAt, retryReason, outcome, outcomeReason, stopCode, resetAt, bgAgents, replies — src/opencode/plugin.ts:179-188; doc docs/opencode-2x-remote-contract.md:132-136), sealed after base keys and before the fitted plan; card tail `permissionProjectGrant` then `controls` (src/opencode/approvals.ts:416-418). On 1.x `extraFields`/`cardExtra` are undefined so blobs are byte-identical to pre-2.5.3.
- Decision id: `crypto.randomUUID()` (global WebCrypto) (src/opencode/plugin.ts:335).

### Timers and constants

#### Launch, shim, manifests, build

- `NEGATIVE_CACHE_TTL=3600` s (plugin/scripts/run.sh:201).
- Login-shell probe deadline 5 s (perl `alarm(5)`, plugin/scripts/run.sh:265); unbounded without perl.
- `NOMO_SHIM_REV=4` (plugin/scripts/run.sh:88). History: rev 2 v1.7.9 argv forward + notify fan-out; rev 3 v2.1.22 `opencode-update` whitelisted; rev 4 v2.3.4 marketplace scan removed (NOM-134) (run.sh:78-87).
- Hook timeouts: Claude PermissionRequest 86400, PreCompact 10, Elicitation 10 (plugin/hooks/hooks.json:19, :34, :40); Codex 30 default, PermissionRequest 3600, SessionEnd 3, Interrupt 3 (plugin/hooks/codex-hooks.json:6, :36, :50, :71); Devin plugin status 10, approve 86400 (hooks.json:8, :20).
- Codex pair skill `pair wait --timeout 60` (plugin/codex-skills/nomo-pair/SKILL.md:89).

#### Installer (nomo-ai)

- `escapeCodeTimeout: 50` ms (bin/nomo-ai.mjs:841).
- spawn timeouts 5000 ms: bun --version, bun pm bin -g, npm prefix -g (bin/nomo-ai.mjs:190, :1354-1355). No timeout on git, host CLIs, installer scripts, updater, run.sh.
- Banner: CORAL [222,152,131], PERI [150,158,240], SWEEP_DIM 0.78, TAGLINE `Nomo plugin installer`, min columns 25 (bin/nomo-ai.mjs:1071-1077, :1099).
- fit width `max(cols − 2, 8)`, cols default 80 (bin/nomo-ai.mjs:897, :909). Help pad `CMD.length + 12` (bin/nomo-ai.mjs:79).
- REPO `KarrixLee/nomo`, CLONE_URL, CHECKOUT `~/.nomo` (bin/nomo-ai.mjs:42-49).

#### Cursor

- `CURSOR_KEEPALIVE_MS = 15_000`: tool-event throttle against `record.ts` (src/core/cursor.ts:188, 256).
- `CURSOR_OWNER_RETRY_MS = 600_000`: negative-cache window for an owner that was not found (src/core/cursor.ts:115, 374-375).
- `CURSOR_UNKNOWN_OWNER_PID = 1` (src/core/cursor.ts:110).
- `IGNORED_TTL_MS = 86_400_000`: background-agent marker prune age (src/core/cursor.ts:274).
- `SAFE_ID` allows up to 128 chars (src/core/cursor.ts:75). The chat-title id regex `^[A-Za-z0-9_-]{1,128}$` is stricter (src/core/adapter.ts:2621).
- Direct upload timeout 2 s (comment src/core/cursor.ts:19; implemented in outbox).
- Cursor hook `timeout: 10` seconds, the ceiling Cursor enforces (plugin/scripts/cursor-install.mjs:60-62).
- Installer retry: 5 attempts (plugin/scripts/cursor-install.mjs:164).
- `CURSOR_TITLE_TIMEOUT_MS = 300` (src/core/adapter.ts:2602); a healthy lookup takes about 15 ms (src/core/adapter.ts:2601).
- `CURSOR_TITLE_REPAIR_MS = 120_000`, the watchdog title-repair window (src/core/adapter.ts:2600, 2711).
- sqlite maxBuffer 65_536 (src/core/adapter.ts:2649).
- Title cap 80 UTF-16 units + "…" (src/core/adapter.ts:273-285). Model cap 80 (src/core/adapter.ts:2584).
- pidAncestors depth 12 (src/core/shared.ts:2578).
- Watchdog idle reap 30 min, then done → retired after about 1 h (comments src/core/cursor.ts:105-107; plugin/cursor-skills/nomo-reset/SKILL.md:26-27; test constant src/core/cursor.test.ts:662).
- Skill pair wait `--timeout 60` (plugin/cursor-skills/nomo-pair/SKILL.md:57).

#### Antigravity

- `ANTIGRAVITY_KEEPALIVE_MS` 15_000 (src/core/antigravity.ts:167).
- `ANTIGRAVITY_INTERRUPT_MAX_AGE_MS` 3_600_000; suffix `.agy-interrupt` (src/core/antigravity.ts:140, src/core/antigravity.ts:143).
- `ANTIGRAVITY_TERMINATE` `{"terminationBehavior":"terminate"}`; `ANTIGRAVITY_STOP_REASON` `Stopped from phone` (src/core/antigravity.ts:133, src/core/antigravity.ts:135).
- Status entry `HARD_CAP_MS` 4_000 (src/entries/antigravity-status.ts:12); hooks.json status timeout 10 s (plugin/scripts/antigravity-install.mjs:42).
- `ANTIGRAVITY_APPROVAL_TIMEOUT_S` 86_400; `ANTIGRAVITY_HOLD_DEADLINE_MS` 85_800_000; `ANTIGRAVITY_ENTRY_CAP_MS` 86_100_000 (src/core/antigravity-approval.ts:84); shell guard 86_280 s (plugin/scripts/antigravity-approve.sh:13); installer `APPROVAL_TIMEOUT` 86400 (plugin/scripts/antigravity-install.mjs:48).
- Approve entry: write-callback backstop 1_000 ms; SIGTERM hard exit 10_000 ms (src/entries/antigravity-approve.ts:13, src/entries/antigravity-approve.ts:25).
- `ANTIGRAVITY_RETRY_PASS_MS` 90_000; ignored retry args BypassSandbox, toolSummary, WaitMsBeforeAsync (src/core/antigravity-approval.ts:253, src/core/antigravity-approval.ts:256).
- `ANTIGRAVITY_FALLBACK` `{"decision":"allow"}`; `ANTIGRAVITY_STOP_DENY` `{"decision":"deny","reason":"Stopped from phone"}`; default deny reason `Denied from phone` (src/core/antigravity-approval.ts:63, src/core/antigravity-approval.ts:322, src/core/antigravity-approval.ts:238).
- `REPLY_TEXT_MAX_CHARS` 4000; `REPLY_RECEIPTS_MAX` 16; `REPLY_PHONE_GIVE_UP_MS` 3_600_000; `REPLY_INBOX_MAX_AGE_MS` 86_400_000; `REPLY_NUDGE_WINDOW_MS` 60_000; `ANTIGRAVITY_REPLY_NUDGE` text (src/core/antigravity-inbox.ts:40).
- Mid regex `^[A-Za-z0-9_-]{8,64}$` (src/core/antigravity-inbox.ts:58); conversationId regex `^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$` (src/core/antigravity.ts:77); SQL id regex `^[A-Za-z0-9-]{1,128}$` (src/core/adapter.ts:2751, `AG_SQL_SAFE_ID`).
- Title read bound 300 ms per DB (`CURSOR_TITLE_TIMEOUT_MS`, src/core/adapter.ts:2602); first-prompt prefix 16_384 bytes (src/core/adapter.ts:2843); model cap 80 chars (src/core/adapter.ts:2721).
- `CURSOR_UNKNOWN_OWNER_PID` 1 (src/core/cursor.ts:110).

#### Devin

- `CURSOR_KEEPALIVE_MS` = 15 000 ms (PostToolUse keep-alive) (src/core/cursor.ts:188; used src/core/devin.ts:100).
- `INTERRUPT_FLAG_MAX_AGE_MS` = 3 600 000 ms (src/core/shared.ts:2367).
- `DEVIN_APPROVAL_TIMEOUT_S` = 86 400 (src/core/devin-approval.ts:67) = installer `APPROVAL_TIMEOUT` (plugin/scripts/devin-install.mjs:52), pinned by test.
- `DEVIN_HOLD_DEADLINE_MS` = 85 800 000 (T−600 s) (src/core/devin-approval.ts:68).
- `DEVIN_ENTRY_CAP_MS` = 86 100 000 (T−300 s) (src/core/devin-approval.ts:69; src/entries/devin-approve.ts:21).
- Status hook timeout `STATUS_TIMEOUT` = 10 s (plugin/scripts/devin-install.mjs:54; hooks.json:8).
- Approve entry: write-callback fallback exit 1 000 ms; signal hard exit 10 000 ms (src/entries/devin-approve.ts:14, 28).
- `DEVIN_ANSWER_REASON_MAX` = 2000 (UTF-16 units, `.length`) (src/core/devin-approval.ts:291).
- `SAFE_ID` `^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$` (src/core/devin.ts:69; src/core/devin-approval.ts:82).
- `CURSOR_UNKNOWN_OWNER_PID` = 1 (src/core/cursor.ts:110). `pidAncestors` maxDepth 12 (src/core/shared.ts:2578).
- Installer `updateConfig` attempts = 5 (plugin/scripts/devin-install.mjs:310).
- Strings: `DEVIN_ASK_TOOL` "ask_user_question" (src/core/devin.ts:57); `DEVIN_QUESTION_CARD_TOOL` "AskUserQuestion" (src/core/devin-approval.ts:86); `INTERRUPT_STOP_REASON` "Interrupted from Nomo" (src/core/hook.ts:195); default deny reason "Denied from phone" (src/core/devin-approval.ts:334); `QUESTION_DENIED` (src/core/devin-approval.ts:292); `SKILL_MARK` "nomo-devin-install" (plugin/scripts/devin-install.mjs:203); `DEVIN_HOOK_MARKER` "devin-status.mjs" (src/core/shared.ts:655).

#### OpenCode

- `WATCHDOG_TRUST_MS = 60_000` (src/opencode/plugin.ts:101).
- `WATCHDOG_GUARD_MS = 15_000`, setInterval, unref'd, 2.x only (src/opencode/plugin.ts:122, :131-139).
- lsof timeout 2000 ms (src/opencode/plugin.ts:148).
- `ocWatchClients` interval default 10_000 ms; close after 2 consecutive zero-window polls (10–20 s) (src/opencode/v2.ts:342-344).
- 2.x stream resubscribe delay 1000 ms (src/opencode/plugin.ts:565).
- Remote pump interval 1000 ms (src/opencode/remote.ts:108).
- `OC_INTERRUPT_MAX_AGE_MS = 120_000` (src/opencode/remote.ts:27).
- Event POST timeout 2000 ms (src/opencode/state.ts:702); resolve POST 2000 ms (src/opencode/approvals.ts:527); serverUrl reply fetch 2000 ms (src/opencode/approvals.ts:343).
- `TRACE_MAX_BYTES = 256 * 1024` (src/opencode/approvals.ts:357); trace error message cap 200 chars (src/opencode/approvals.ts:490).
- `TODO_CONTENT_MAX_CHARS = 120` code points per todo item (src/opencode/state.ts:151).
- `outcomeReason` cap 160 (159 + "…") (src/opencode/v2.ts:49).
- `retryAt = ceil(at_ms / 1000)` (src/opencode/v2.ts:196); `turnStartedAt = floor(now / 1000)` (src/opencode/state.ts:639).
- `DONE_KEY = "done"` (src/opencode/state.ts:415).
- `OC_PLAIN_DENY_MESSAGE = "Denied from phone"` (src/opencode/approvals.ts:234).
- Message id prefix `msg_nomo_` (src/opencode/remote.ts:47); OpenCode session id prefix `ses` (src/opencode/remote.ts:51).
- Hold poll cadence (3 s), card budgets (3072 sealed, 1800 plan) are core constants referenced in comments (src/opencode/plugin.ts:204-206, src/opencode/approvals.ts:17).

### Module shape

#### Launch, shim, manifests, build

- `runtimeArgs(runtime, args)` (src/core/shared.ts:340) — TS twin of run.sh `nomo_exec`; used by ensureWatchdogStatus (shared.ts:2103) and OpenCode spawnWatchdog (src/opencode/plugin.ts:92).
- `WATCHDOG_PATH` (src/core/shared.ts:574) — computed at module load from `import.meta.url`: sibling `cc-watchdog.mjs`, else `../entries/cc-watchdog.ts`. Because shared.ts is inlined into every bundle, the helper must be a sibling file of whichever bundle is running.
- `ensureWatchdog` / `ensureWatchdogStatus(deps)` (src/core/shared.ts:2068, :2085) — DI seams: `pidPath`, `readPidfile`, `killPid`, `spawnWatchdog`, `version`, `build`, plus identity deps.
- `PLUGIN_VERSION` (src/core/shared.ts:31), `watchdogBuildStamp` (:1920), `watchdogVersionOutranks` (:1958), `versionCore` (:1971), `formatWatchdogPidfile` (:1982), `parseWatchdogPidfile` (:1989), `isWatchdogCommand` (:1889).
- notify wiring: `nomoNotifyProgram`, `NOMO_NOTIFY_ENTRY="codex-notify"`, `wireNotifyArray`, `repairNotifyWiring` (src/core/notify-wire.ts:29, :34, :106, :204), called from pair.ts wireNotify (:515) and hook.ts SessionStart (:901).

#### Installer (nomo-ai)

- Single hand-written, unbundled ES module, zero dependencies, no exports; runs `main()` via top-level await on import (bin/nomo-ai.mjs:1637). Tests drive it as a subprocess (src/core/nomo-ai.test.ts:10-12). Typechecked separately (tsconfig.bin.json).
- Deliberate twins (file ships alone, cannot import): runtimeFloorWarning ↔ src/entries/status-cmd.ts:450; REMOTE_IS_OURS ↔ src/core/shared.ts:902 (pinned by opencode-update.test.ts › bin/nomo-ai.mjs and src/core/shared.ts agree on REMOTE_IS_OURS); isPaired ↔ parseConfig src/core/shared.ts:1411; devinPluginInstalled ↔ plugin/scripts/devin-install.mjs:103; installedRoots/versionNewer ↔ hook-shim.sh step (b) and nomo_newer (plugin/scripts/hook-shim.sh:105, :137-146).
- Calls out to plugin/scripts/opencode-install.sh, cursor-install.mjs, antigravity-install.mjs, devin-install.mjs, plugin/dist/opencode-update.mjs (`--global`, `--dry-run`), and installed copies' scripts/run.sh + dist/{pair,status-cmd,reset,unpair}.mjs.
- Other tests that execute it: src/core/cursor-install.test.ts › "bunx nomo-ai --cursor".

#### Cursor

- src/core/cursor.ts exports: `CursorEventKind`, `cursorEventKind`, `cursorSessionIds`, `isCursorInvocation`, `CURSOR_UNKNOWN_OWNER_PID`, `CURSOR_OWNER_RETRY_MS`, `cursorOwnerPid`, `CURSOR_KEEPALIVE_MS`, `CursorPlan`, `planCursor`, `CURSOR_IGNORED_DIR`, `CursorHookDeps`, `runCursorHook` (src/core/cursor.ts:42-309).
- Importers: src/entries/cursor-status.ts:10 (`runCursorHook`); src/core/devin.ts:37 (`CURSOR_KEEPALIVE_MS`, `CURSOR_UNKNOWN_OWNER_PID`); src/core/antigravity.ts:42 (`CURSOR_UNKNOWN_OWNER_PID`). The Devin and Antigravity producers reuse Cursor constants.
- Imports from other modules: adapter.ts (`cursorAdapter`, `cursorChatTitle`, `cursorHostInvocation`, `cursorModel`); hook.ts (`buildEnvelope`, `OpPlan`, `trackSessionAt`); shared.ts (`atomicWrite`, `CC_DIR`, `Config`, `ensureWatchdogStatus`, `folderIdentity`, `lastHookPath`, `loadConfig`, `pidAlive`, `pidAncestors`, `pidCommand`, `readRecord`, `SESSIONS_DIR`, `SessionRecord`, `traceSession`, `WatchdogStatus`); outbox.ts (`nextEnvelopeTs`, `SendHookFrameMeta`, `sendHookFrame`) (src/core/cursor.ts:30-39). It does NOT use `runHook` / `planOp`, and touches nothing in hook.ts beyond those imports (src/core/cursor.ts:3-8).
- DI seams (`CursorHookDeps`, src/core/cursor.ts:291-306): `config`, `sessionsDir`, `ignoredDir`, `stampPath`, `now`, `env`, `ownerPid`, `chatTitle`, `send`, `ensureWatchdog`, `trace`. `cursorOwnerPid(chain, resolve)` is pure, with `resolve` injected (src/core/cursor.ts:163-166). `cursorChatTitle(id, db, env)` takes the db path and env (src/core/adapter.ts:2619).
- Cursor pieces in other modules: `cursorAdapter`, reached via `adapterFor("cursor")` by the watchdog rebuild and title repair and by the LAN rollup (src/core/adapter.ts:2697, 3002); `cursorHome`, `CURSOR_HOOK_MARKER` (src/core/shared.ts:630, 637); status-cmd Cursor section (src/entries/status-cmd.ts:477-479, 835-838); `parseAudience("cursor")` (src/entries/status-cmd.ts:958-963); the Claude entries stand down on `cursorHostInvocation` (src/core/adapter.ts:1009).
- The installer is a standalone zero-dependency `.mjs` that runs on import (plugin/scripts/cursor-install.mjs:34). It is called by bin/nomo-ai.mjs:608 (install) and bin/nomo-ai.mjs:1184 (`--uninstall`).

#### Antigravity

- src/core/antigravity.ts exports: `AntigravityEventKind`, `ANTIGRAVITY_EVENTS`, `antigravityEventKind`, `antigravitySessionId`, `antigravityCwd`, `antigravityOwnerPid`, `antigravityHookParent`, `ANTIGRAVITY_TERMINATE`, `ANTIGRAVITY_STOP_REASON`, `ANTIGRAVITY_INTERRUPT_MAX_AGE_MS`, `ANTIGRAVITY_INTERRUPT_SUFFIX`, `antigravityStopRequested`, `pruneStaleAntigravityStops`, `ANTIGRAVITY_KEEPALIVE_MS`, `AntigravityPlan`, `planAntigravity`, `AntigravityHookDeps`, `runAntigravityHook`. Imported by src/entries/antigravity-status.ts:9, src/core/antigravity-approval.ts:38, src/entries/cc-watchdog.ts:42 (`antigravityStopRequested`).
- src/core/antigravity.ts depends on: adapter (`antigravityChatTitle`, `antigravityFirstPrompt`, `antigravityModel`), antigravity-inbox, cursor (`CURSOR_UNKNOWN_OWNER_PID`), hook (`buildEnvelope`, `OpPlan`, `trackSessionAt`), shared (atomicWrite, flag helpers, lastHookPath, loadConfig, pid helpers, readRecord, SESSIONS_DIR, traceSession, ensureWatchdogStatus, folderIdentity), outbox (`nextEnvelopeTs`, `sendHookFrame`) (src/core/antigravity.ts:34).
- `AntigravityHookDeps` seams: config, sessionsDir, stampPath, now, ownerPid, chatTitle, firstPrompt, send, ensureWatchdog, trace, emit, canTerminate (src/core/antigravity.ts:207).
- src/core/antigravity-approval.ts exports: `ANTIGRAVITY_PLUGIN_ROOT`, `isNomoSkillCommand`, `nomoProtectedDirs`, `ANTIGRAVITY_FALLBACK`, `ANTIGRAVITY_APPROVAL_MATCHER`, `ANTIGRAVITY_APPROVAL_TIMEOUT_S`, `ANTIGRAVITY_HOLD_DEADLINE_MS`, `ANTIGRAVITY_ENTRY_CAP_MS`, `AntigravityPermissionRules`, `loadAntigravityRules`, `commandWords`, `AntigravityApprovalRequest`, `antigravityApprovalRequest`, `antigravityDecision`, `ANTIGRAVITY_RETRY_PASS_MS`, `antigravityRetryKey`, `rememberAntigravityAllow`, `takeAntigravityAllow`, `AntigravityApprovalDeps`, `markAntigravityApprovalTerminated`, `ANTIGRAVITY_STOP_DENY`, `runAntigravityApproval`. Imported only by src/entries/antigravity-approve.ts:6. Imports plugin/scripts/antigravity-skill-command.mjs (bundled into dist) and shared `runPermissionHook` (src/core/permission.ts:1966).
- `AntigravityApprovalDeps` seams: retryDir, hold (PermissionHookDeps: fetchFn, loadConfigFn, now, sleep, noHoldPath, readRecordFn, …), rules, run, stopRequested, abandoned, pluginRoot (src/core/antigravity-approval.ts:299).
- src/core/antigravity-inbox.ts exports: suffix constants, REPLY_* constants, `ANTIGRAVITY_REPLY_NUDGE`, `ReplyReceipt`, `QueuedReply`, `replyMessageId`, `replyText`, `writeReceipt`, `receiptOf`, `readReceipts`, `enqueueReply`, `hasQueuedReplies`, `takeReplies`, `cancelReply`, `pruneStaleReplies`, `nudgedRecently`, `markNudged`, `clearNudge`, `antigravitySurface`, `replyRoute`, `agyBinary`, `spawnAgyResume`, `ANTIGRAVITY_RESUME_SUFFIX`, `confirmResume`, `resumeWithQueued`, `sweepStrandedReplies`, `ReplyCommandResult`, `ReplyCommandDeps`, `handleReplyCommand`. Imported by src/core/antigravity.ts:38, src/entries/cc-watchdog.ts:36 (surface, handleReplyCommand, nudgedRecently, readReceipts, receiptOf, replyMessageId, sweepStrandedReplies, writeReceipt), src/opencode/plugin.ts:27 (readReceipts), src/opencode/remote.ts:22 (inbox suffix, takeReplies, writeReceipt). The inbox is SHARED with OpenCode 2.x replies (src/core/antigravity-inbox.ts:209).
- plugin/scripts/antigravity-skill-command.mjs (+ .d.mts types) exports `SKILL_COMMANDS`, `SAFE_SKILL_COMMANDS`, `skillCommand`, `expandSkillTemplate`; used by the installer (plugin/scripts/antigravity-install.mjs:33) and the approval hook (src/core/antigravity-approval.ts:36).
- Out of slice but Antigravity-specific (inventory elsewhere): helper settle tick and reply plumbing in src/entries/cc-watchdog.ts (`antigravityRunSettled`, `antigravitySettleTick`, `antigravityTurnContinuing` at src/entries/cc-watchdog.ts:2633, src/entries/cc-watchdog.ts:2672, src/entries/cc-watchdog.ts:2656, classifySession keep for CLI rows at src/entries/cc-watchdog.ts:236, `publishReplyReceipts`, stranded sweep at src/entries/cc-watchdog.ts:3901); `antigravityRunStatus` (src/core/adapter.ts:2826); status-cmd Antigravity rows (src/entries/status-cmd.ts:850); activity heatmap reader src/core/activity-antigravity.ts (+ activity-antigravity.test.ts); installer leg in bin/nomo-ai.mjs:622.

#### Devin

- src/core/devin.ts exports: `DevinEventKind`, `DEVIN_ASK_TOOL`, `devinEventKind`, `DevinPlan`, `planDevin`, `DEVIN_INSTALLER_COMMAND`, `DEVIN_PLUGIN_FLAG`, `devinInstallerActive`, `devinPluginLockPath`, `devinPluginInstalled`, `devinPluginStandsDown`, `devinOwnerPid`, `DevinHookDeps`, `DEVIN_INTERRUPT_LINE`, `runDevinHook`. Imported by src/entries/devin-status.ts:12, src/entries/devin-approve.ts:7, src/core/devin-approval.ts:63, src/entries/status-cmd.ts:27.
- src/core/devin-approval.ts exports: the three timeout constants, `devinQuestionInput`, `devinPermissionStdin`, `DEVIN_QUESTION_CARD_TOOL`, `DEVIN_PLUGIN_ROOT`, `isNomoLifecycleCommand`, `isDevinSkillCommand`, `DevinGrant`, `devinGrantFor`, `devinGrantText`, `devinGrantMatches`, `DEVIN_ANSWER_REASON_MAX`, `devinDecision`, `DevinApprovalDeps`, `markDevinApprovalTerminated`, `runDevinApproval`. Imported only by src/entries/devin-approve.ts:8 (and tests).
- Shared calls and what they rely on: `buildEnvelope`, `trackSessionAt`, `INTERRUPT_STOP_REASON`, `OpPlan` (src/core/hook.ts); `atomicWrite`, `clearInterruptFlagAt`, `interruptFlagSetAt`, `devinConfigDir`, `devinGrantsPath`, `ensureWatchdogStatus`, `folderIdentity`, `lastHookPath`, `loadConfig`, `pidAlive`, `pidAncestors`, `pidCommand`, `readRecord`, `SESSIONS_DIR`, `traceSession` (src/core/shared.ts); `nextEnvelopeTs`, `sendHookFrame` (src/core/outbox.ts); `CURSOR_KEEPALIVE_MS`, `CURSOR_UNKNOWN_OWNER_PID` (src/core/cursor.ts); `devinAdapter.title` (first prompt → `displayTitleFromUserText`), `devinSessionMeta` (src/core/adapter.ts:2890, 2944); `runPermissionHook`, `grantEntry`, `PermissionHookDeps` (src/core/permission.ts:1966, 473, 1853).
- Devin pieces owned by other slices but Devin-specific (cross-check in the merge): `devinHostInvocation` makes Claude hooks stand down inside Devin (src/core/adapter.ts:1025); `devinRejectedAt` + watchdog `devinTurnRejected` settle a turn the user rejected at Devin's own prompt (src/core/adapter.ts:2920; src/entries/cc-watchdog.ts:2201-2269); `devinAdapter` (interrupt "hook-flag", answerExtras, titleRepair within `CURSOR_TITLE_REPAIR_MS` 120 000, no allowMode, not in `allAdapters`) (src/core/adapter.ts:2944-2964); status-cmd Devin row incl. "both installed — plugin idle" (src/entries/status-cmd.ts:864-872); nomo-ai Devin leg (bin/nomo-ai.mjs:660-707).
- DI seams: `DevinHookDeps` (config, sessionsDir, stampPath, now, env, ownerPid, sessionMeta, send, ensureWatchdog, trace, print) (src/core/devin.ts:183-199); `DevinApprovalDeps` (hold, run, delegate, abandoned, env, sessionsDir, pluginRoot) (src/core/devin-approval.ts:339-352); `devinInstallerActive(text, exists)`, `devinPluginStandsDown(argv, configPath)`, `isDevinSkillCommand(cmd, root)`.
- plugin/scripts/devin-install.mjs exports (imported by tests, src/test/devin-e2e.ts:106): `APPROVAL_TIMEOUT`, `OWNED`, `devinHooks`, `devinPluginHooks`, `devinPluginLock`, `devinPluginInstalled`, `stripJsonc`, `mergeHooks`, `removeHooks`, `SKILL_MARK`, `devinSkillsDir`, `userSkill`, `updateConfig`. Zero dependencies, plain node ≥ 18, no build (plugin/scripts/devin-install.mjs:38).
- Twins kept in sync by tests, not by import: `OWNED` ≡ `DEVIN_INSTALLER_COMMAND`; installer `devinPluginInstalled` ≡ TS one ≡ bin/nomo-ai.mjs copy (the last is NOT test-pinned); `PLUGIN_CACHE_GLOB` in two files; `devinSkillCommand` ≡ the skill markdown bytes.
- Manual harness (not run by `bun test`): src/test/devin-e2e.ts (real Devin CLI; modes allow/deny/abandon/interrupt/question).

#### OpenCode

- src/opencode/plugin.ts: default export only `{id: "nomo", server, setup}` (src/opencode/plugin.ts:578). Imported by nothing in src except tests (src/opencode/v2.test.ts:3, src/test/opencode-plugin-driver.ts:27). Entry for build pass 2 (build.ts:110).
- src/opencode/state.ts exports: `OcFrame`, `OcSessionState`, `OcPrompt`, `OcState`, `newOcState`, `ocRootSession`, `isDefaultOcTitle`, `ocTodoMarkdown`, `ocModelFromMessage`, `reduceOcEvent`, `ocEndFrames`, `ocForgetStatusFrame`, `ocAttentionFrame`, `ocUnattendedRoots`, `ocCloseUnattended`, `ocPromptAsked`, `ocPromptHeld`, `ocRowHeld`, `ocPromptResolved`, `ocPromptsEndedBy`, `ocPromptFrame`, `postOcEvent` — used by plugin.ts (src/opencode/plugin.ts:37-40).
- src/opencode/approvals.ts exports: `OcDecisionRequest`, `OcReply`, `ocDecisionRequest`, `ocGrantText`, `ocResolvedRequestId`, `ocAnswers`, `ocReplyFor`, `OcPoster`, `OcVia`, `ocPost`, `ocTrace`, `OcApprovalOptions`, `OcApprovalResult`, `runOcApproval`, `ocResolveOnRelay` — used by plugin.ts (src/opencode/plugin.ts:33-35).
- src/opencode/v2.ts exports: `ocErrorReason`, `OC_V2_EVENT_TYPES`, `ocV2Scope`, `ocV1Backfill`, `ocV1Events`, `ocV2Client`, `ocClientCount`, `ocWatchClients`, `ocWatchdogServesUs`, `resolveRuntime` — used by plugin.ts (src/opencode/plugin.ts:41-43).
- src/opencode/remote.ts exports: `OC_INTERRUPT_SUFFIX`, `OC_INTERRUPT_MAX_AGE_MS`, `OcRemoteDeps`, `ocMessageId`, `ocRemoteTick`, `ocWatchRemote` — used by plugin.ts (src/opencode/plugin.ts:36). The suffix `.oc-interrupt` mirrors `opencodeAdapter.interruptFlagSuffix` on the watchdog side (src/opencode/remote.ts:24).
- src/entries/opencode-update.ts exports `UpdateDeps`, `UpdateCheck`, `checkUpdate`, `opencodeUpdate`; runs main under `import.meta.main` (src/entries/opencode-update.ts:346). Bundled as dist/opencode-update.mjs (build.ts:84).
- DI seams: `ocPost(client, serverUrl, fetchFn)`; `runOcApproval` options `fetchFn`, `trace`, `runHold`, `noHoldPath`; `ocResolveOnRelay(config, id, fetchFn)`; `reduceOcEvent(state, event, now)` and frame helpers take `now`; `ocWatchClients({count, pending, close, intervalMs})`; `OcRemoteDeps.now`; `ocWatchdogServesUs(raw, alive, version)`; `resolveRuntime(env, ccDir)`; `UpdateDeps {print, stubPaths, cwd, global, self, git}`. plugin.ts itself has no DI: `server`/`setup` read globals.

### Launch map

#### Launch, shim, manifests, build

Every way an engine entry is executed today. "Root" = installed plugin dir (`…/plugin` in the repo).

1. **Claude Code hooks** — held by the Claude plugin cache copy of `plugin/hooks/hooks.json` (14 events). Command (all events; entry `cc-status`, or `cc-permission` for PermissionRequest):
   `NOMOR="${CLAUDE_PLUGIN_ROOT}"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -n "$NOMOR" ] && [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/cc-status.mjs"; [ -x "$NOMOS" ] && exec "$NOMOS" cc-status; exit 0` (plugin/hooks/hooks.json:4).
   `${CLAUDE_PLUGIN_ROOT}` is expanded by the host at run time to the version-pinned cache dir; the shim path is fixed. To become `<root>/bin/nomo cc-status`: change the test to `-x "$NOMOR/bin/nomo"` and the exec to `exec "$NOMOR/bin/nomo" cc-status`; Claude hooks need no user trust, so editing them is free per release. The shim fallback stays as is, but the shim's own launch logic must learn the binary (see 8).
2. **Codex hooks** — held by the Codex cache copy of `plugin/hooks/codex-hooks.json` (10 events; `codex-status`, or `codex-permission` for PermissionRequest), same template with `${PLUGIN_ROOT}` (plugin/hooks/codex-hooks.json:6, :36). `${PLUGIN_ROOT}` is resolved ONCE by the long-lived `codex app-server` daemon and kept for days (plugin/scripts/hook-shim.sh:4-13), so it often names a deleted version dir — the shim fallback is the real path in that case. CONSTRAINT: Codex hooks are inert until the user trusts each entry via `/hooks`; any change to a command string forces re-trust of that entry (README.md:322-324; plugin/codex-skills/nomo-pair/SKILL.md step 5). Changing the strings to `bin/nomo` would make every Codex user re-trust 10 hooks and break mirroring until they do. Keeping the strings byte-identical means `<root>/scripts/run.sh` and `<root>/dist/codex-status.mjs` / `codex-permission.mjs` must keep existing in new releases (run.sh is tested `-x`; the .mjs is only an argument to run.sh, but the shim tests its existence with `-f`).
3. **Codex `notify`** — held in `~/.codex/config.toml`: `notify = ["<HOME>/.config/cc-status/hook-shim.sh", "codex-notify"]` or `[…, "codex-notify", "--", <orig prog>, <orig args…>]`; Codex appends one JSON arg (src/core/notify-wire.ts:34, :106). Absolute, version-stable, written once at pairing and only re-touched by SessionStart repair (src/core/hook.ts:901). Legacy configs (≤1.7.8) may still hold `["<old root>/scripts/notify-chain.sh", "<old root>/dist/codex-notify.mjs", …]` until repaired (plugin/scripts/notify-chain.sh:19-21). Must keep working unchanged: the shim must keep accepting `codex-notify` with this argv forever.
4. **Claude slash commands** (`plugin/commands/*.md`, run by the model via Bash): same template with `${CLAUDE_PLUGIN_ROOT}`, ending `echo "Nomo could not find its installed files - reinstall the nomo plugin."; exit 1`.
   - approvals.md:25 → `cc-permission <on|off|status>`
   - status.md:8 → `status-cmd claude`
   - pair.md:36 → `pair`; pair.md:42 → `pair --show-code`; pair.md:82 → `pair wait`
   - reset.md:8 → `reset`; unpair.md:8 → `unpair`
   Shipped inside the plugin, so they change freely per release.
5. **Codex skills** (`plugin/codex-skills/*/SKILL.md`): `<ROOT>` = PATH column of `codex plugin list` row starting `nomo@` (resolved by the model at run time, plugin/codex-skills/nomo-status/SKILL.md:11); template `NOMOR="<ROOT>"; …`.
   - nomo-approvals/SKILL.md:43 → `codex-permission <on|off|status>`
   - nomo-status/SKILL.md:22 → `status-cmd codex`
   - nomo-pair/SKILL.md:54 → `pair`; :60 → `pair --show-code`; :89 → `pair wait --timeout 60`; :112 → `pair wire-notify "<ROOT>"`
   - nomo-reset/SKILL.md:25 → `reset`; nomo-unpair/SKILL.md:24 → `unpair`
   Shipped in the plugin; skills are not trust-gated, so they change freely.
6. **Devin native plugin** (`devin plugins install KarrixLee/nomo`; plugin root = repo root): root `hooks.json`:
   `R="${DEVIN_PLUGIN_ROOT:-${PLUGIN_ROOT:-}}"; [ -n "$R" ] && [ -f "$R/plugin/scripts/run.sh" ] && exec /bin/sh "$R/plugin/scripts/run.sh" "$R/plugin/dist/devin-status.mjs" --via=devin-plugin; exit 0` (hooks.json:7) and the non-exec approve form for `devin-approve.mjs` (hooks.json:19, :63). Root resolved at run time; no shim. Generated from `devinPluginHooks()` in plugin/scripts/devin-install.mjs (asserted by src/core/devin-install.test.ts › native Devin plugin). Change = edit both together.
7. **Helper (cc-watchdog)** — spawned by `ensureWatchdogStatus` from any hook bundle or command (`<runtime> [--config=/dev/null --env-file=/dev/null] <dir of running bundle>/cc-watchdog.mjs`, detached; src/core/shared.ts:2099-2103), by codex-notify (src/entries/codex-notify.ts:202), the outbox fallback (src/core/outbox.ts:604) and the OpenCode plugin (src/opencode/plugin.ts:89-92, :116). Path is resolved at load time from the running bundle's own location (absolute, inside the version-pinned root). Under `bin/nomo` it would be `<root>/bin/nomo cc-watchdog`; the pidfile version/build handoff and the `ps` substring `cc-watchdog` must stay compatible with older JS builds still installed for other agents (src/core/shared.ts:1889, :2107-2118). The build stamp hashes the file at WATCHDOG_PATH — for a single binary it would hash the whole binary.
8. **hook-shim.sh** (installed at `$HOME/.config/cc-status/hook-shim.sh`): whitelist `cc-status|cc-permission|cc-watchdog|codex-status|codex-permission|codex-notify|pair|unpair|reset|status-cmd|opencode-update` (plugin/scripts/hook-shim.sh:44). Launch: `exec <root>/scripts/run.sh <root>/dist/<entry>.mjs "$@"` after testing `-x <root>/scripts/run.sh` and `-f <root>/dist/<entry>.mjs` (:83-90). Roots from the stamp, then the newest cache version dir. Installed copies are refreshed only when a run.sh with a higher NOMO_SHIM_REV runs from a live root (plugin/scripts/run.sh:134). Changing the shim to launch `bin/nomo` requires a rev bump, AND older installed shims (rev ≤4) will keep requiring `dist/<entry>.mjs` + `scripts/run.sh` in the candidate root — a Codex-only user whose daemon root is stale never runs a live run.sh, so the old shim is what runs after the upgrade. New releases therefore must keep `scripts/run.sh` and `dist/<entry>.mjs` (at least as stubs) for all 11 whitelisted entries.
9. **codex-install.sh** (developer tool, not shipped to users' flow): runs `codex plugin add nomo@nomo` then symlinks vanished version dirs (plugin/scripts/codex-install.sh:25-47). Spawns no dist bundle.
10. Other hosts (Cursor `~/.cursor/hooks.json`, Antigravity `~/.gemini/config/hooks.json` via antigravity-hook.sh/antigravity-approve.sh, Devin `~/.config/devin/config.json`, OpenCode stub `~/.config/opencode/plugins/nomo.js` + `/nomo-*` commands, Cursor/Devin/Antigravity skills, nomo-ai installer) — see their own sections below; they address `~/.nomo/plugin/...` by absolute path and do not use the shim (build.ts:85-98).

#### Installer (nomo-ai)

- bin/nomo-ai.mjs:539 — `run(process.execPath, ["<HOME>/.nomo/plugin/dist/opencode-update.mjs", "--global"], { cwd: homedir() })`. Absolute path to the checkout (stable, not version-pinned); runtime = whatever runs the installer.
- bin/nomo-ai.mjs:754 — `spawnSync(process.execPath, [".../opencode-update.mjs", "--global", "--dry-run"], { encoding: "utf8", cwd: homedir() })`, output captured.
- bin/nomo-ai.mjs:555 — `run("<HOME>/.nomo/plugin/scripts/opencode-install.sh", [])`, executed directly (exec bit + `#!/bin/bash`, plugin/scripts/opencode-install.sh:1).
- bin/nomo-ai.mjs:608 / :654 / :702 — `run(process.execPath, ["<HOME>/.nomo/plugin/scripts/{cursor,antigravity,devin}-install.mjs"])`.
- bin/nomo-ai.mjs:1184 — `run(process.execPath, ["<HOME>/.nomo/plugin/scripts/<id>-install.mjs", "--uninstall"])`.
- bin/nomo-ai.mjs:1291 — `spawnSync("<root>/scripts/run.sh", ["<root>/dist/<entry>.mjs", ...args], { stdio: "inherit" })`, root resolved at run time on every invocation (bin/nomo-ai.mjs:1269-1275); may be a version-pinned cache dir (`~/.claude/plugins/cache/<mp>/nomo-cc/<ver>`), the stamp root, or `~/.nomo/plugin`. Entries: `pair`, `status-cmd`, `reset`, `unpair`; extra argv `wait`, `wire-notify`, `--show-code`.
- Display-only command lines (not executed as shown): plan rows `node <HOME>/.nomo/plugin/scripts/<agent>-install.mjs` (bin/nomo-ai.mjs:577, :629, :673) — say `node` although execution uses process.execPath; `<HOME>/.nomo/plugin/scripts/opencode-install.sh` (bin/nomo-ai.mjs:521); hints `<execPath> <script>` (bin/nomo-ai.mjs:613, :656, :704), `<script> --force` (bin/nomo-ai.mjs:560), `node <checkout>/plugin/scripts/<id>-install.mjs --uninstall` (bin/nomo-ai.mjs:1180), USAGE `node ~/.nomo/plugin/scripts/<agent>-install.mjs --uninstall` (bin/nomo-ai.mjs:129).
- nomo-ai writes NO command line into any agent config itself; the installer scripts it launches do. Its only write is `short-command` (and OpenCode uninstall deletes files).
- If entries became `<plugin root>/bin/nomo <subcommand>`:
  - installedEntry's usability test (`scripts/run.sh` AND `dist/<entry>.mjs` exist, bin/nomo-ai.mjs:1270-1271) and its launch `[run.sh, [dist/<entry>.mjs]]` (bin/nomo-ai.mjs:1274) would need a `bin/nomo` probe; an old npm `nomo-ai` would keep requiring `dist/<entry>.mjs`, so new copies without dist would read as "not installed" (exit 1) to older installers, and older copies must still be launchable by a new installer.
  - COMMANDS entry names (`status` → `status-cmd`, bin/nomo-ai.mjs:1209) become subcommand names.
  - installed() markers grep for bundle names in host configs: `cursor-status.mjs` (bin/nomo-ai.mjs:591), `antigravity-hook.sh` (bin/nomo-ai.mjs:638), `devin-status.mjs` (bin/nomo-ai.mjs:685); new command lines without those strings make existing installs read as fresh (plan row and summary change; legs still run).
  - OpenCode installed() = `dist/opencode-update.mjs` exists (bin/nomo-ai.mjs:533), and the update runs it with process.execPath (bin/nomo-ai.mjs:539, :754).
  - The installer scripts (`*-install.mjs`) are launched with process.execPath; nomo-ai itself is a node script (`#!/usr/bin/env node`, bin/nomo-ai.mjs:1), so node or bun is still required to run the installer.
  - `pluginVersion` reads `.claude-plugin/plugin.json` / `.codex-plugin/plugin.json` (bin/nomo-ai.mjs:1217-1225) for tie-break; unchanged only if manifests stay.

#### Cursor

- Hook command, written into `<CURSOR_DIR>/hooks.json` for 8 events, each `{command, timeout:10}`: `'<ROOT>/scripts/run.sh' '<ROOT>/dist/cursor-status.mjs'` (plugin/scripts/cursor-install.mjs:56-64). ROOT = the installer script's directory + `/..` as node resolves it (symlinks resolved), normally `~/.nomo/plugin` (plugin/scripts/cursor-install.mjs:44; bin/nomo-ai.mjs:245). Cursor holds it in the user-level hooks.json read by both the desktop app and `cursor-agent`, and re-reads it only on restart (plugin/scripts/cursor-install.mjs:287; README.md:620-624).
- The path is ABSOLUTE but NOT version-pinned: it points into a user-owned git checkout that is updated in place by `git pull`, so it never moves on update (plugin/scripts/cursor-install.mjs:30-32). The JS runtime is resolved AT RUN TIME by run.sh: PATH bun, then PATH node, then fixed candidates, then a cached path, then a login-shell probe. bun gets `--config=/dev/null --env-file=/dev/null` (plugin/scripts/run.sh:172-191, 200-275).
- Side effect: run.sh launched as `<ROOT>/scripts/run.sh` also runs hook-shim upkeep with `nomo_root=~/.nomo/plugin`. It may install `~/.config/cc-status/hook-shim.sh` and a stamp recording that root when no shim exists (plugin/scripts/run.sh:114-162). Its version tie-break compares root basenames, and "plugin" parses as 0 (plugin/scripts/run.sh:148).
- No hook-shim indirection for the hook itself. cursor-status.ts is not on the shim whitelist (build.ts:85-88; plugin/scripts/hook-shim.sh:43-44).
- Skill commands (ROOT baked in at install; shim path resolved at run time from `$HOME`). Each one is a single shell line: `NOMOR="<ROOT>"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/<E>.mjs" <ARGS>; [ -x "$NOMOS" ] && exec "$NOMOS" <E> <ARGS>; echo "Nomo could not find its installed files - re-run: bunx nomo-ai --cursor"; exit 1`
  - /nomo-pair browser: E=`pair`, no ARGS (plugin/cursor-skills/nomo-pair/SKILL.md:33)
  - /nomo-pair code: `pair --show-code` (plugin/cursor-skills/nomo-pair/SKILL.md:39)
  - /nomo-pair step 2: `pair wait --timeout 60` (plugin/cursor-skills/nomo-pair/SKILL.md:57)
  - /nomo-status: `status-cmd cursor` (plugin/cursor-skills/nomo-status/SKILL.md:10)
  - /nomo-reset: `reset` (plugin/cursor-skills/nomo-reset/SKILL.md:10)
  - /nomo-unpair: `unpair` (plugin/cursor-skills/nomo-unpair/SKILL.md:10)
  - The host model runs these in Cursor's terminal; they are not hooks. The shim fallback depends on the shim whitelist (plugin/scripts/hook-shim.sh:44: pair|unpair|reset|status-cmd).
- What would change if the entry became `<ROOT>/bin/nomo <subcommand>`:
  - OWNED regex and COMMAND (plugin/scripts/cursor-install.mjs:64, 68). The new installer must still recognise the OLD `run.sh … cursor-status.mjs` shape as ours. Otherwise a re-install appends a second entry per event (double reporting, with the old one running whatever JS is left in the checkout), and uninstall leaves the old entries behind.
  - Preflight `existsSync(BUNDLE)` / `existsSync(RUN)` and the stdout line `8 events run <BUNDLE>` (plugin/scripts/cursor-install.mjs:105-106, 284).
  - "Installed" detection is a substring search for `cursor-status.mjs` in two places: `CURSOR_HOOK_MARKER` for status-cmd (src/core/shared.ts:637; src/entries/status-cmd.ts:835) and nomo-ai's `installed()` (bin/nomo-ai.mjs:591). Both would report "not installed" for a new-shape command unless they are updated. The fixtures at src/core/cursor.test.ts:695 and src/core/cursor-install.test.ts:86 also encode the old shape.
  - Skills test `[ -x "$NOMOR/scripts/run.sh" ]` and run `dist/<E>.mjs`, and would need `$NOMOR/bin/nomo <E> <ARGS>`. The shim fallback and its whitelist are keyed by the same entry names.
  - The checkout ships committed JS (`plugin/dist`, README.md:61-62). A native `bin/nomo` is per OS and arch, so the `~/.nomo` git-checkout distribution (clone/pull) would have to carry or fetch the right binary.
  - Dropping run.sh also drops runtime resolution, the bun `--config/--env-file` guard and the shim upkeep. The binary must itself avoid loading cwd config, keep stdout empty and exit 0, and finish within the 10 s Cursor timeout.
  - The path still has to be quoted (ROOT may contain spaces), and the ROOT character refusal still applies.
  - If an update deletes `dist/cursor-status.mjs` before the installer is re-run, existing old-shape entries make run.sh exec a missing file, so the hook exits non-zero inside Cursor.

#### Antigravity

- hooks.json (`~/.gemini/config/hooks.json`, block `"nomo"`, held by Antigravity desktop app/IDE and `agy` CLI), written by plugin/scripts/antigravity-install.mjs:146:
  - SessionStart / PreInvocation / PostInvocation / Stop (flat list), timeout 10: `[ -x '<ROOT>/scripts/antigravity-hook.sh' ] && exec '<ROOT>/scripts/antigravity-hook.sh' <Event> || printf '%s\n' '{}'` (plugin/scripts/antigravity-install.mjs:148).
  - PostToolUse: `[{"matcher":"*","hooks":[ same handler with PostToolUse ]}]` (plugin/scripts/antigravity-install.mjs:152).
  - PreToolUse: `[{"matcher":"^(run_command|write_file|write_to_file|edit_file|replace_file_content|multi_replace_file_content)$","hooks":[{"type":"command","command":"[ -x '<ROOT>/scripts/antigravity-approve.sh' ] && exec '<ROOT>/scripts/antigravity-approve.sh' || printf '%s\\n' '{\"decision\":\"allow\"}'","timeout":86400}]}]` (plugin/scripts/antigravity-install.mjs:153). `\n` in the shell text is a literal backslash-n (JSON `\\n`).
  - `<ROOT>` = absolute plugin dir of the checkout the installer ran from (`resolve(dirname(installer), "..")`, plugin/scripts/antigravity-install.mjs:35), normally `~/.nomo/plugin`. Written once at install time, NOT version-pinned (the checkout is updated in place by `git pull`). Single-quoted, so the installer refuses `'"$\` backtick CR LF in it (plugin/scripts/antigravity-install.mjs:208).
- antigravity-hook.sh execs (resolved at run time relative to `$0`): detached `NOMO_HOOK_PPID=$PPID "$d/run.sh" "$d/../dist/antigravity-status.mjs" "$1"` (plugin/scripts/antigravity-hook.sh:29); sync `NOMO_AGY_SYNC=1 NOMO_HOOK_PPID=$PPID "$d/run.sh" "$d/../dist/antigravity-status.mjs" "$1"` (plugin/scripts/antigravity-hook.sh:38). run.sh resolves bun, else node (plugin/scripts/run.sh).
- antigravity-approve.sh execs: `"$d/run.sh" "$d/../dist/antigravity-approve.mjs" <&3 >"$tmp"` (plugin/scripts/antigravity-approve.sh:23).
- Skills (copied to `~/.gemini/config/plugins/nomo/skills/*/SKILL.md`, held by the agent as text; the agent runs the line through its own run_command tool, which goes through Nomo's PreToolUse hook). Commands after expansion, R = ROOT (plugin/scripts/antigravity-skill-command.mjs:9):
  - nomo-status: `'R/scripts/run.sh' 'R/dist/status-cmd.mjs' antigravity --plain`; verbose: `'R/scripts/run.sh' 'R/dist/status-cmd.mjs' antigravity`.
  - nomo-approvals: `'R/scripts/run.sh' 'R/dist/cc-permission.mjs' on` / `… off` / `… status`.
  - nomo-pair: `'R/scripts/run.sh' 'R/dist/pair.mjs'`; `… 'R/dist/pair.mjs' --show-code`; `… 'R/dist/pair.mjs' wait --timeout 60`.
  - nomo-reset: `'R/scripts/run.sh' 'R/dist/reset.mjs'`.
  - nomo-unpair: `'R/scripts/run.sh' 'R/dist/unpair.mjs'`.
  - Auto-approved by the approval hook when paired: status, status-verbose, approvals-status, approvals-on (plugin/scripts/antigravity-skill-command.mjs:26).
- If the entry became `<plugin root>/bin/nomo <subcommand>`:
  - hooks.json need not change if the two `.sh` wrappers stay and only their exec lines change (hooks.json names the wrappers, not the `.mjs`).
  - The installer's refusal `dist/antigravity-{status,approve}.mjs is missing` (plugin/scripts/antigravity-install.mjs:209) must change.
  - `SKILL_COMMANDS` / `skillCommand` must change, and that changes BOTH the SKILL.md text and the approval hook's byte-for-byte recognition. Already-installed SKILL.md copies keep the old `run.sh … dist/*.mjs` lines until the installer re-runs: they still work (if `run.sh` and `dist` remain), but they would no longer auto-approve and would put a card on the phone.
  - `ANTIGRAVITY_PLUGIN_ROOT` is "parent of the running file's dir" (src/core/antigravity-approval.ts:45). `<root>/bin/nomo` gives the same root; a binary elsewhere does not, which breaks both skill recognition and the protected-dirs check.
  - Install detection keys on the substring `antigravity-hook.sh` in hooks.json (`ANTIGRAVITY_HOOK_MARKER`, src/core/shared.ts:646; bin/nomo-ai.mjs:638). Renaming the wrapper breaks status/installer detection.

#### Devin

- Installer route, written into `~/.config/devin/config.json` `"hooks"` by plugin/scripts/devin-install.mjs:63-76 (ROOT = the plugin dir beside the running script, `resolve(dirname(script), "..")`, plugin/scripts/devin-install.mjs:48; normally `~/.nomo/plugin`):
  - UserPromptSubmit, PostToolUse, Stop, SessionEnd: `'<ROOT>/scripts/run.sh' '<ROOT>/dist/devin-status.mjs'`, timeout 10.
  - PreToolUse (matcher `^ask_user_question$`) and PermissionRequest: `'<ROOT>/scripts/run.sh' '<ROOT>/dist/devin-approve.mjs'; exit 0`, timeout 86400.
  - Absolute, not version-pinned: the checkout IS the version; a `git pull` of `~/.nomo` swaps the bundles under the same path. Held by Devin's config.json; Devin runs the string through a shell (single quotes; ROOT may not contain `'"$\` backtick or newline, plugin/scripts/devin-install.mjs:377-379). `run.sh` is executed directly (needs its x bit).
- Plugin route, repo-root `hooks.json` (equals `devinPluginHooks()`, plugin/scripts/devin-install.mjs:83-96):
  - status: `R="${DEVIN_PLUGIN_ROOT:-${PLUGIN_ROOT:-}}"; [ -n "$R" ] && [ -f "$R/plugin/scripts/run.sh" ] && exec /bin/sh "$R/plugin/scripts/run.sh" "$R/plugin/dist/devin-status.mjs" --via=devin-plugin; exit 0` (hooks.json:7, 30, 41, 52), timeout 10.
  - approve: same without `exec`, bundle `devin-approve.mjs` (hooks.json:19, 63), timeout 86400.
  - Root resolved at run time from Devin's env (repo root = plugin root); `run.sh` run via `/bin/sh` (no x bit needed). Version = whatever Devin's plugin cache holds.
- `.devin-plugin/plugin.json` (.devin-plugin/plugin.json:1-14): name `nomo`, version `2.5.4`, `platforms ["local"]`, `skills "plugin/devin-skills"`, logo `plugin/assets/icon.png`, no hooks key. Held by Devin's plugin system (`devin plugins install KarrixLee/nomo`).
- Skills (plugin form, `/nomo:*`), each runs `/bin/sh -c 'NOMOS="$HOME/.config/cc-status/hook-shim.sh"; for NOMOR in "$HOME"/.local/share/devin/cli/plugins/cache/*nomo*/*/plugin; do [ -x "$NOMOR/scripts/run.sh" ] && [ -f "$NOMOR/dist/<E>.mjs" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/<E>.mjs" <ARGS>; done; [ -x "$NOMOS" ] && exec "$NOMOS" <E> <ARGS>; echo "Nomo could not find its installed files - reinstall: devin plugins install KarrixLee/nomo"; exit 1'`:
  - status: E=`status-cmd`, ARGS=`devin` (plugin/devin-skills/status/SKILL.md:11).
  - approvals: E=`cc-permission`, ARGS=`on` / `off` / `status` (plugin/devin-skills/approvals/SKILL.md:19, 25, 31).
  - pair: E=`pair`, ARGS=(none) / `--show-code` / `wait --timeout 60` (plugin/devin-skills/pair/SKILL.md:34, 40, 58).
  - reset: E=`reset`, no args (plugin/devin-skills/reset/SKILL.md:11).
  - unpair: E=`unpair`, no args (plugin/devin-skills/unpair/SKILL.md:11).
  - Installer form (`/nomo-*`, `~/.config/devin/skills/nomo-<n>/SKILL.md`): identical except the loop is `for NOMOR in "<ROOT>"` and the message says `re-run: bunx nomo-ai --devin` (plugin/scripts/devin-install.mjs:211-219). Absolute ROOT baked at install time.
  - Glob order: with several cached versions the shell's lexical glob order decides which copy runs (first with run.sh + the dist file).
- If the entry became `<plugin root>/bin/nomo <subcommand>` instead of `run.sh dist/<entry>.mjs`:
  - `devinHooks`, `devinPluginHooks`, root `hooks.json`, `OWNED` and `DEVIN_INSTALLER_COMMAND` change; OWNED must still recognise the OLD form, or existing users' entries turn foreign (re-install duplicates them, uninstall leaves them, stand-down stops seeing a live install).
  - `devinInstallerActive` tests `<root>scripts/run.sh` existence; status-cmd and bin/nomo-ai detect via substring `devin-status.mjs` (`DEVIN_HOOK_MARKER`) — all need the new marker plus the old one.
  - The approval command must keep `; exit 0` (shell stays the direct child) and not `exec`.
  - The 9 skill commands, `devinSkillCommand`, `PLUGIN_CACHE_GLOB` and the test that expects 9 commands / 3 safe change together; `userSkill`'s guard only fires when a skill mentions `dist/`, so a new skill without `dist/` and without the glob passes silently.
  - `DEVIN_PLUGIN_ROOT` = parent of the executable's directory still lands on the plugin root for `<root>/bin/nomo`, but must not be canonicalised differently from the installer's ROOT.
  - Skills fall back to `hook-shim.sh <entry> <args>`; the shim is kept installed by `run.sh` upkeep, so dropping `run.sh` from Devin hooks removes one source of shim refreshes.
  - `isNomoLifecycleCommand` already matches `…/nomo pair|unpair|reset|uninstall` and `/.nomo/` paths; the `(pair|unpair|reset)\.mjs` pattern would no longer be the one that catches skill commands.

#### OpenCode

- Stub: `<config>/plugins/nomo.js` = `// nomo-opencode-install — regenerate with <ROOT>/scripts/opencode-install.sh` + `export { default } from "<ROOT>/dist/opencode.js";` (plugin/scripts/opencode-install.sh:105-106). ROOT = canonical absolute plugin dir (`pwd -P`, :65), so the stub names a checkout path, not a version; `git pull` upgrades it in place. Held by OpenCode, which `import()`s it once at server start (no hot reload).
- dist/opencode.js then resolves at RUN TIME, relative to its own `import.meta.url`: `WATCHDOG_PATH` → `<ROOT>/dist/cc-watchdog.mjs` (src/core/shared.ts:574-576). The runtime that launches it is resolved at run time (src/opencode/v2.ts:362).
- Commands (absolute ROOT baked in at install time; `$HOME/.config/cc-status/hook-shim.sh` resolved at run time as the fallback):
  - nomo-approvals: `exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/cc-permission.mjs" <on|off|status>` / `exec "$NOMOS" cc-permission <on|off|status>` (plugin/opencode-commands/nomo-approvals.md:30).
  - nomo-pair: `"$NOMOR/dist/pair.mjs"` / `pair` (nomo-pair.md:32); with `--show-code` (:38); `pair.mjs wait --timeout 100` / `pair wait --timeout 100` (:68).
  - nomo-reset: `"$NOMOR/dist/reset.mjs"` / `reset` (nomo-reset.md:8).
  - nomo-status: `"$NOMOR/dist/status-cmd.mjs" opencode` / `status-cmd opencode` (nomo-status.md:8).
  - nomo-unpair: `"$NOMOR/dist/unpair.mjs"` / `unpair` (nomo-unpair.md:8).
  - nomo-update: `"$NOMOR/dist/opencode-update.mjs"` / `opencode-update` (nomo-update.md:8). The shim whitelist includes `opencode-update` (plugin/scripts/hook-shim.sh:44; run.sh rev 3 note at plugin/scripts/run.sh:83).
  - Each ends with `echo "Nomo could not find its installed files - re-run plugin/scripts/opencode-install.sh."; exit 1`.
- opencode-install.sh: run by the user, by `opencode-update` (`<root>/plugin/scripts/opencode-install.sh`, src/entries/opencode-update.ts:330) and by bin/nomo-ai.mjs (`${CHECKOUT}/plugin/scripts/opencode-install.sh`, bin/nomo-ai.mjs:521, :544).
- opencode-update: run by `/nomo-update` (above) and by bin/nomo-ai.mjs as `<CHECKOUT>/plugin/dist/opencode-update.mjs --global` (bin/nomo-ai.mjs:235-240), which also uses `existsSync(UPDATE_ENTRY)` as "installed" (bin/nomo-ai.mjs:533).
- If entries became `<plugin root>/bin/nomo <subcommand>`:
  - The six templates change their first branch to `exec "$NOMOR/bin/nomo" <subcommand> <args>`; the baked-root and `grep -qF "$ROOT"` check still work (plugin/scripts/opencode-install.sh:144).
  - The stub must still point at a JS module (`dist/opencode.js`): OpenCode imports only `.ts/.js`. The installer's `[ -f "$BUNDLE" ]` check (:77) and stub-ownership pattern `dist/opencode\.js` (:103, :121), opencode-update's target rule `endsWith("/plugin/dist/opencode.js")` + `dirname(dirname(target))` (src/entries/opencode-update.ts:134, :171), `opencodeStubTarget` (src/core/shared.ts:892) and nomo-ai uninstall's ownership regex (bin/nomo-ai.mjs:1129) all assume that layout.
  - The plugin's helper spawn (src/opencode/plugin.ts:89-93) and `resolveRuntime` would be replaced by spawning the binary; the 2.5.3 "no runtime → never evict" guard (src/opencode/plugin.ts:115-117) must keep an equivalent "can I start the replacement" test.
  - bin/nomo-ai.mjs `UPDATE_ENTRY`/`UPDATE_ARGS` (bin/nomo-ai.mjs:235-240) and the shim whitelist (`opencode-update`, plugin/scripts/hook-shim.sh:44) name the .mjs entry.
  - Already-installed command files keep the old `run.sh dist/*.mjs` line until the installer re-runs; `/nomo-update` re-runs it after the pull (src/entries/opencode-update.ts:328-332), but a checkout pulled by hand keeps stale command files, so dist/*.mjs (or the shim fallback) must stay valid for a transition.

### Install and update flows

#### Launch, shim, manifests, build

- **Claude Code**: marketplace `.claude-plugin/marketplace.json` → plugin `nomo-cc`, `source: "./plugin"` (git clone of the default branch; .claude-plugin/marketplace.json:10-11). Installed into a version-pinned cache `~/.claude/plugins/cache/<marketplace>/nomo-cc/<version>/`; Claude keeps every version it has seen (plugin/scripts/run.sh:135-136). Updates only via `claude plugin update nomo-cc@nomo` unless the marketplace `autoUpdate` flag is on (off by default) (README.md:570-572). Nomo writes nothing into `~/.claude` (README.md:263-264).
- **Codex**: marketplace `.agents/plugins/marketplace.json` → plugin `nomo`, `source: "./plugin"`. Cache `~/.codex/plugins/cache/<marketplace>/nomo/<version>/`; Codex deletes or marks (`.orphaned_at`) the previous version on update (plugin/scripts/hook-shim.sh:4-6, :144-146; plugin/scripts/codex-install.sh:4-7). With a `local` marketplace (`source_type` in config.toml) Codex reads the plugin live from the path; with `git`, `codex plugin marketplace upgrade <marketplace>` refreshes (README.md:580-583). Hooks need `/hooks` trust once; changed lines re-prompt.
- **Devin plugin**: `devin plugins install KarrixLee/nomo`, root = repo root, hooks from root `hooks.json`, skills `plugin/devin-skills` (.devin-plugin/plugin.json:13).
- **What ships**: `plugin/` is delivered as a git checkout (marketplace clone, or `~/.nomo` for the installer route); `plugin/dist/` is COMMITTED (17 files: 16 `.mjs` + `opencode.js`), 3.3 MB (`du -sh plugin/dist`), and there is no build, CI or download step at install time (build.ts:9-11; README.md:733-735). The npm package `nomo-ai` ships only `bin/` + package.json/README/LICENSE (package.json:10-12; README.md:751-752) — no plugin code.
- **Where a native binary could live**: every host receives exactly the committed tree under `plugin/` (Claude/Codex cache copies of `./plugin`; Devin and `~/.nomo` get the whole repo). With no install-time step for the marketplace hosts, per-platform binaries would have to be committed inside `plugin/` (e.g. one per OS/arch) or fetched on first run by something that already runs (run.sh / installer). Nothing today builds or downloads at install time.

#### Installer (nomo-ai)

General
- `nomo-ai` is a bootstrapper, not a package manager: it drives each host's own command and never writes into `~/.claude` or `~/.codex` (bin/nomo-ai.mjs:4-10). No postinstall hook on purpose (bin/nomo-ai.mjs:12-14). Loud on failure, unlike hooks (bin/nomo-ai.mjs:16-18).
- The npm tarball ships only `bin/` (+ package.json, README, LICENSE): package.json `"files": ["bin/"]`; README.md:680, README.md:751-752. It contains NO plugin code. Plugin files come from (a) the host marketplaces for Claude Code/Codex, which read the GitHub repo `KarrixLee/nomo` default branch, or (b) a shallow `git clone` of `https://github.com/KarrixLee/nomo.git` into `~/.nomo` for OpenCode/Cursor/Antigravity/Devin (bin/nomo-ai.mjs:42-49, :407-418). The clone exists because the OpenCode stub re-exports an ABSOLUTE path that must outlive a bunx/npx cache and must not be a host's version-pinned cache (bin/nomo-ai.mjs:44-48).
- Nothing is BUILT at install time: `plugin/dist/*.mjs` is committed and used as cloned (README.md:733-735). Downloads at install time: the `nomo-ai` npm package itself (bunx/npx); the git clone/fetch/pull of the repo; the host marketplaces' own fetches; the global `nomo-ai` npm/bun install for the short command (bin/nomo-ai.mjs:1345-1349); the OpenCode updater's fetch (bin/nomo-ai.mjs:754).
- Agent order (picker numbering 1-6, install order, summary order): claude, codex, opencode, cursor, antigravity, devin (bin/nomo-ai.mjs:438-708).
- Detection (`detect`) = binary on PATH or config dir exists; installed state (`installed`) read once in preflight (bin/nomo-ai.mjs:721-722). Under `--all`, undetected cursor/antigravity/devin are skipped (bin/nomo-ai.mjs:587, :635, :680, :1555-1558).

Claude Code
- Detect: `claude` on PATH or `~/.claude` (bin/nomo-ai.mjs:455).
- Existing install: any `~/.claude/plugins/cache/<marketplace>/nomo-cc` dir (bin/nomo-ai.mjs:456, :285-291).
- Fresh install argv: `claude plugin marketplace add KarrixLee/nomo`, then `claude plugin install nomo-cc@nomo -y` (bin/nomo-ai.mjs:468-470). `-y` needed when not a TTY (bin/nomo-ai.mjs:466-467).
- Update: runs nothing; prints `claude plugin update nomo-cc@nomo` (bin/nomo-ai.mjs:62-64, :458). Rationale: re-running `marketplace add` would repoint a user-repointed marketplace; third-party marketplaces do not auto-update (bin/nomo-ai.mjs:28-32, :53-58).
- Uninstall: prints `claude plugin uninstall nomo-cc@nomo`, runs nothing (bin/nomo-ai.mjs:454, :1171-1176).
- In-agent pair: `/nomo-cc:pair in Claude Code` (bin/nomo-ai.mjs:453).

Codex
- Detect: `codex` on PATH or `~/.codex` (bin/nomo-ai.mjs:496). `CODEX_HOME` is not honoured.
- Existing install: any `~/.codex/plugins/cache/<marketplace>/nomo`; the marketplace dir name is returned and quoted (bin/nomo-ai.mjs:497, :281-283).
- Fresh install argv: `codex plugin marketplace add KarrixLee/nomo`, then `codex plugin add nomo@nomo` (bin/nomo-ai.mjs:507-509). Hints say Codex >= 0.142 (not checked) (bin/nomo-ai.mjs:503, :511).
- Update: runs nothing; row gated on `~/.codex/config.toml` `[marketplaces.<name>] source_type`: `git` → print `codex plugin marketplace upgrade <name>`; `local` → explain nothing to run; other/unreadable → `already installed` (bin/nomo-ai.mjs:311-330, :731-743).
- After install the user must trust hooks via `/hooks` in Codex (bin/nomo-ai.mjs:485-493).
- Uninstall: prints `codex plugin remove nomo@nomo` (bin/nomo-ai.mjs:495).
- `nomo pair` additionally runs `pair wire-notify` when Codex cache exists (bin/nomo-ai.mjs:1302-1304).
- Note: `plugin/scripts/codex-install.sh` exists but nomo-ai never calls it.

OpenCode
- Detect: `opencode` on PATH or `${XDG_CONFIG_HOME:-~/.config}/opencode` (bin/nomo-ai.mjs:528-530).
- Existing install = `~/.nomo/plugin/dist/opencode-update.mjs` exists (bin/nomo-ai.mjs:235, :533).
- Fresh (or `--ref`): ensureCheckout (clone/pull/pin `~/.nomo`), then exec `~/.nomo/plugin/scripts/opencode-install.sh` with no args (bin/nomo-ai.mjs:544-562). That script writes the stub `~/.config/opencode/plugins/nomo.js` and `/nomo-*` commands (internals: other inventory).
- Update (installed, no `--ref`): `<process.execPath> ~/.nomo/plugin/dist/opencode-update.mjs --global`, cwd `$HOME` — the same code `/nomo-update` runs (bin/nomo-ai.mjs:236-241, :538-543). Preflight runs the same with `--dry-run` to print the verdict (bin/nomo-ai.mjs:754).
- Uninstall: in-process file deletion, no script (bin/nomo-ai.mjs:1122-1149).
- Pairing must precede the restart (bin/nomo-ai.mjs:523-525, :1414-1418).

Cursor
- Detect: `cursor-agent` or `cursor` on PATH, or `${CURSOR_CONFIG_DIR:-~/.cursor}` (bin/nomo-ai.mjs:246, :582).
- Existing install = `<cursorDir>/hooks.json` contains `cursor-status.mjs` (bin/nomo-ai.mjs:589-595).
- Install and update are the same: ensureCheckout, then `<process.execPath> ~/.nomo/plugin/scripts/cursor-install.mjs` (bin/nomo-ai.mjs:596-616).
- Uninstall: `<process.execPath> ~/.nomo/plugin/scripts/cursor-install.mjs --uninstall` (bin/nomo-ai.mjs:581, :1184).

Antigravity
- Detect: `agy` on PATH or `~/.gemini/config` (bin/nomo-ai.mjs:249, :634).
- Existing install = `~/.gemini/config/hooks.json` contains `antigravity-hook.sh` (bin/nomo-ai.mjs:636-642).
- Install/update: ensureCheckout, then `<process.execPath> ~/.nomo/plugin/scripts/antigravity-install.mjs` (bin/nomo-ai.mjs:643-658).
- Uninstall: same script with `--uninstall` (bin/nomo-ai.mjs:633, :1184).

Devin
- Detect: `devin` on PATH or `~/.config/devin` (bin/nomo-ai.mjs:252, :679).
- Existing install: `"plugin"` if `~/.local/share/devin/cli/plugins/lock.json` `.resolved[]` has `name === "nomo"` (native `devin plugins install KarrixLee/nomo`), else true if `~/.config/devin/config.json` contains `devin-status.mjs` (bin/nomo-ai.mjs:256-263, :682-689).
- Native plugin present: nothing installed, no clone (bin/nomo-ai.mjs:691). Else ensureCheckout, then `<process.execPath> ~/.nomo/plugin/scripts/devin-install.mjs` (bin/nomo-ai.mjs:692-705).
- Uninstall: same script with `--uninstall` (bin/nomo-ai.mjs:678, :1184); native plugin removal is `devin plugins remove nomo`, only printed in USAGE (bin/nomo-ai.mjs:134).

~/.nomo checkout (ensureCheckout, bin/nomo-ai.mjs:351-429)
- Requires `git` on PATH. Existing `.git`: origin must match REMOTE_IS_OURS (bin/nomo-ai.mjs:223). Branch → `git -C ~/.nomo pull --ff-only`. Detached without `--ref` → refuse. With `--ref`: `git -C ~/.nomo fetch --depth 1 origin <REF>` + `git -C ~/.nomo checkout --detach FETCH_HEAD`. Missing → `git clone --depth 1 [--branch <REF>] https://github.com/KarrixLee/nomo.git ~/.nomo` + (with REF) `git -C ~/.nomo checkout --detach HEAD`. Non-git dir → refuse.
- Never deleted by nomo-ai (no uninstall path removes `~/.nomo`).

Subcommands
- `pair` / `pair code` / `status` / `reset` / `unpair` run the INSTALLED copy's `dist/<entry>.mjs` through its `scripts/run.sh`, choosing the highest version among the hook-shim stamp root, `~/.nomo/plugin`, and Codex/Claude cache version dirs (bin/nomo-ai.mjs:1207-1308). `pair` = `pair` then `pair wait` (+ `pair wire-notify` for Codex).
- `uninstall` = `--uninstall`; requires agent flag (bin/nomo-ai.mjs:1499, :1152-1157).
- No `update` subcommand; update is a re-run of the bare installer.

Short `nomo` command
- package.json `bin`: `nomo-ai` and `nomo` both → `bin/nomo-ai.mjs`. After a successful install (unless `--no-global`) runs `bun add -g nomo-ai` or `npm install -g nomo-ai` with stdio ignored (bin/nomo-ai.mjs:1345-1349, :1381-1409). Records `short-command` (bin/nomo-ai.mjs:1621-1626).

Runtime floor
- Warn-only CVE-2026-111497 check: bun < 1.4.4, node 22.x < 22.23.4 (bin/nomo-ai.mjs:175-195, :1531-1536). Not run for uninstall or subcommands.

#### Cursor

- Install (`node <ROOT>/scripts/cursor-install.mjs`): parse args → preflight (ROOT chars, bundle, run.sh, CURSOR_DIR exists) → claimSkills (checks only) → updateHooks(mergeInstall) → writeSkills → stdout summary (plugin/scripts/cursor-install.mjs:84-110, 275-289). Every refusal happens before the first write. hooks.json is written first.
- Detecting an existing install: entries are recognised per entry by `isOurs` (any checkout root via backreference, only on the 8 events, only `command`/`timeout` keys). Entries from another root are replaced (moved checkout). An unchanged document is not rewritten and prints "(already up to date)" (plugin/scripts/cursor-install.mjs:65-77, 192-205, 167, 283). Skills count as ours if the SKILL.md contains `nomo-cursor-install`; a foreign same-named skill needs `--force` (plugin/scripts/cursor-install.mjs:223, 232-234).
- Concurrency: optimistic re-read before rename, up to 5 attempts, no lock (plugin/scripts/cursor-install.mjs:155-190).
- Uninstall (`--uninstall`): hooks are changed only if `existsSync(HOOKS)`; mergeUninstall removes only our entries, and deletes an event only when our removal emptied it. `version` and `hooks` stay. Skills: `nomo-*` with the marker are removed and their folder rmdir'd best-effort. Pairing is untouched (plugin/scripts/cursor-install.mjs:207-214, 253-274). Front door: `nomo uninstall --cursor` runs `<execPath> ~/.nomo/plugin/scripts/cursor-install.mjs --uninstall` (bin/nomo-ai.mjs:1171-1184; README.md:82-85, 98).
- Front door install/update (`bunx nomo-ai [--cursor]`): detect = `cursor-agent` or `cursor` on PATH, or CURSOR_DIR exists; skipped under `--all` when not detected (bin/nomo-ai.mjs:582-587). installed = hooks.json text includes `cursor-status.mjs` (bin/nomo-ai.mjs:589-595). `ensureCheckout`: requires git; refuses a foreign `origin`; `git pull --ff-only` on a branch; `fetch --depth 1 origin <ref>` + `checkout --detach FETCH_HEAD` with `--ref`; refuses a detached pin without `--ref`; fresh `git clone --depth 1 [--branch ref] https://github.com/KarrixLee/nomo.git ~/.nomo` (bin/nomo-ai.mjs:351-420). It then always re-runs `process.execPath cursor-install.mjs` (bin/nomo-ai.mjs:596-616).
- How updates reach Cursor: hooks.json addresses `~/.nomo/plugin/dist/cursor-status.mjs` directly, and `plugin/dist` is committed. So the `git pull` alone changes the code the NEXT hook runs, with no Cursor restart. Re-running the installer matters only when events, command or skills change, and those need a Cursor restart (README.md:631, 683-685; plugin/scripts/cursor-install.mjs:287).

#### Antigravity

- Install (plugin/scripts/antigravity-install.mjs:206):
  1. Refuse on an unsafe ROOT, missing dist bundles, missing wrapper scripts, missing `~/.gemini/config`, or an unmarked `plugins/nomo` (all before any write).
  2. Rewrite the whole `"nomo"` block in hooks.json, creating the file if absent and writing only if the data changed.
  3. Copy and swap in the plugin folder with skills expanded for ROOT plus the marker.
  4. Print a plain message (pair or status hint).
  5. Warn about an imported `nomo-cc` plugin.
- Existing install detection: in the installer, only the marker file for the plugin folder (plugin/scripts/antigravity-install.mjs:83); hooks.json is always rewritten idempotently. bin/nomo-ai.mjs counts it installed when hooks.json contains `antigravity-hook.sh` (bin/nomo-ai.mjs:638).
- Uninstall (`--uninstall`): delete `doc.nomo` if hooks.json exists, and delete the plugin folder only if marked; the nomo-cc warning still runs (plugin/scripts/antigravity-install.mjs:198). `nomo uninstall --antigravity` runs this script (bin/nomo-ai.mjs:633 `uninstallScript`).
- Updates: there is no self-update in this slice. `bunx nomo-ai --antigravity` clones or updates the `~/.nomo` checkout and re-runs `node antigravity-install.mjs` (bin/nomo-ai.mjs:624, bin/nomo-ai.mjs:654). Because hooks.json and skills point into the checkout by absolute path, a `git pull` of `~/.nomo` changes running code at once; dist bundles are committed (`git ls-files plugin/dist/antigravity-*.mjs`).
- The installer never spawns dist/*.mjs; it only checks that they exist (plugin/scripts/antigravity-install.mjs:209). It needs plain node ≥ 18 and has no dependencies besides antigravity-skill-command.mjs.

#### Devin

- `node plugin/scripts/devin-install.mjs` (install): parse args → plugin in lock.json? print "already installed as a Devin plugin — nothing to do", exit 0 → ROOT char check → require `dist/devin-status.mjs`, `dist/devin-approve.mjs`, `scripts/run.sh` → `updateConfig(CONFIG, mergeHooks)` → `installSkills(ROOT)` → result line, skipped-skill lines, comments line, `--verbose` lines (plugin/scripts/devin-install.mjs:342-397). No spawn of dist/*.mjs; existence checks only.
- Detection of an existing install: entries whose every command matches OWNED for any checkout root are replaced in place (moved checkout handled); stale ours on events no longer registered are dropped (plugin/scripts/devin-install.mjs:156-182). Skills: marked files are ours, unmarked same-named are the user's (skipped).
- `--uninstall`: `removeHooks` only if config.json exists, then `uninstallSkills()`; messages; never deletes `config.json.nomo-backup` or the checkout (plugin/scripts/devin-install.mjs:359-367).
- bin/nomo-ai.mjs Devin leg: detect `onPath("devin") || ~/.config/devin exists`; installed = `"plugin"` if lock.json lists nomo, else config.json contains `devin-status.mjs`; install = `ensureCheckout` (git clone --depth 1 [--branch REF] into `~/.nomo`, or fetch/ff an existing checkout proven ours) then `process.execPath ~/.nomo/plugin/scripts/devin-install.mjs`; plugin-installed → no-op row; uninstall = `<execPath> devin-install.mjs --uninstall` (bin/nomo-ai.mjs:251-264, 351-381, 660-707, 1171-1184).
- Updates reaching Devin: installer route — hooks name absolute paths into `~/.nomo/plugin`, so updating the checkout updates every next hook run; config.json is rewritten only if the command strings change; skills are regenerated only when the installer re-runs. Plugin route — Devin's own plugin update; `R` is read at run time.
- Both installed: the installer refuses to add hooks when the plugin is present; if hooks were added first, plugin copies stand down at run time (src/core/devin.ts:159-165).

#### OpenCode

- Install (plugin/scripts/opencode-install.sh): resolve ROOT (:65); reject unquotable paths (:71-73); require dist/opencode.js and opencode-commands/ (:77-78); pick config dir (global XDG or `--project` → `$PWD/.opencode`, :80-85); claim + write + verify the stub (:102-113); remove the legacy `plugin/nomo.js` stub if ours (:120-125); generate each command with baked root + marker, verify root present (:127-149); print summary and "restart OpenCode … then run /nomo-status — or /nomo-pair" (:151-159). Existing-install detection = ownership markers (`dist/opencode\.js` in the stub, `nomo-opencode-install` in commands); a foreign file blocks unless `--force` (:87-100). Idempotent re-run.
- Uninstall: not in this slice's files — `nomo uninstall --opencode` in bin/nomo-ai.mjs removes the stub and marker-carrying command files only, then asks for an OpenCode restart (`opencode service restart` for the 2.x background service) (README.md:85-88; bin/nomo-ai.mjs:1116-1135).
- Update (src/entries/opencode-update.ts): find the stub (global, then project unless `--global`) → its absolute target → `git rev-parse --show-toplevel` → origin must be KarrixLee/nomo on github.com → read local manifest version → refuse detached/dirty/no-upstream → `git fetch --quiet` → ancestor checks → `git show <up>:plugin/.claude-plugin/plugin.json` → if behind: `git merge --ff-only <up>`, re-run the installer (with `--project` for project scope), print restart advice (:99-342). The checkout IS the version; OpenCode itself is never updated by Nomo, and the running server keeps the old copy until restart (:340).
- bin/nomo-ai.mjs keeps a durable `~/.nomo` clone (README.md:261, :590-592) and calls opencode-update `--global` and opencode-install.sh (bin/nomo-ai.mjs:235-240, :521-545). Deliberately no npm-resolved plugin: OpenCode's `Npm.add` caches `@latest` forever (README.md:590-592).

### Platforms

#### Launch, shim, manifests, build

- README: "Developed and tested on macOS and Linux. Windows is untested … treat it as unsupported." (README.md:28-29). "All run unmodified under bun and node ≥ 18" (README.md:707-708). package.json `engines.node >=18` (package.json:13-15). Runtime floor warning: bun < 1.4.4 and Node 22 < 22.23.4 (CVE-2026-111497) — warning only (README.md:524-526).
- run.sh: POSIX `/bin/sh`; fixed candidates are Homebrew arm64 (`/opt/homebrew/bin`), Homebrew x64 / manual (`/usr/local/bin`), Linux distro node (`/usr/bin/node`) (plugin/scripts/run.sh:182-188); "macOS ships no timeout(1), so perl carries the deadline" (:253); uses `/dev/null` in bun flags (:174). No Windows branch.
- hook-shim.sh / notify-chain.sh: POSIX sh, globbing, no platform branch. Devin root hooks.json calls `/bin/sh` explicitly. codex-install.sh is bash with process substitution and `sort -V` (plugin/scripts/codex-install.sh:1, :22, :28).
- `.devin-plugin/plugin.json` `"platforms": ["local"]` (:12).
- Platform branches elsewhere (other slices, listed for the architect): pair browser open `open` (darwin) / `xdg-open` (linux) / none (src/entries/pair.ts:112); terminal focus no-op off darwin (src/core/terminal-focus.ts:521); Cursor state DB path darwin `~/Library/Application Support`, win32 `%APPDATA%`, else `$XDG_CONFIG_HOME|~/.config` (src/core/adapter.ts:2592-2594); `/usr/bin/sqlite3` preferred on darwin (src/core/adapter.ts:2647, :2793); `ps -axo` / `lsof` process scans (src/core/adapter.ts:1193, :1515, :1525).

#### Installer (nomo-ai)

- No `process.platform` branch anywhere in bin/nomo-ai.mjs; no `os`/`cpu` fields in package.json.
- POSIX assumptions: PATH split on `:` (bin/nomo-ai.mjs:161, :1323); basename via `split("/")` (bin/nomo-ai.mjs:72); version-dir basename via `lastIndexOf("/")` (bin/nomo-ai.mjs:1272); stamp root must start with `/` (bin/nomo-ai.mjs:1245); `endsWith("/node_modules/.bin")` and `endsWith("/bin/nomo-ai.mjs")` (bin/nomo-ai.mjs:1324, :1334); executes `run.sh` and `opencode-install.sh` directly (bin/nomo-ai.mjs:555, :1291).
- Shebang `#!/usr/bin/env node` (bin/nomo-ai.mjs:1); package.json `"engines": { "node": ">=18" }` (not enforced at runtime).
- Terminal-emulator assumption: paint assumes the emulator reflows on resize (Terminal.app, iTerm2, VS Code, Ghostty, vte, Windows Terminal); xterm clips (bin/nomo-ai.mjs:905-907).
- `opencode service restart` hint for OpenCode 2.x background service (bin/nomo-ai.mjs:1147).

#### Cursor

- macOS app owner match: `/…/Cursor.app/Contents/MacOS/Cursor` (src/core/cursor.ts:117-122).
- Linux app owner match: argv0 basename `cursor` / `Cursor` (src/core/cursor.ts:144-148).
- CLI layout `…/cursor-agent/versions/<ver>/<binary>` and the `agent` alias, both platform-neutral (src/core/cursor.ts:123-141).
- `ps -o ppid=` / `ps -o args=` assume a POSIX `ps` (src/core/shared.ts:2584, 2602).
- State DB path branches on darwin / win32 / else (src/core/adapter.ts:2592-2594). sqlite3 is `/usr/bin/sqlite3` only on darwin (src/core/adapter.ts:2647). Title lookup verified on macOS only (src/core/adapter.ts:2605). The CLI keeps its chats elsewhere, so a CLI chat never gets a name (src/core/adapter.ts:2610-2611; README.md:627-628).
- The test note says macOS resolves `~` for sqlite rc from the passwd entry, not `$HOME` (src/core/cursor.test.ts:771-772).
- Installer: POSIX paths. The `\` refusal rejects Windows-style ROOTs; run.sh is `/bin/sh`; skills are POSIX sh (plugin/scripts/cursor-install.mjs:101; plugin/scripts/run.sh:1).
- Runtime: bun or node >= 18 (src/entries/cursor-status.ts:8; plugin/scripts/cursor-install.mjs:34). The system sqlite3 is used because `bun:sqlite` and `node:sqlite` (22.5+) differ (src/core/adapter.ts:2609-2610).

#### Antigravity

- Owner detection matches the macOS app path `/…/Antigravity.app/Contents/MacOS/Antigravity` or an exe basename `antigravity` (Linux-style) and `agy` (src/core/antigravity.ts:105).
- Machine name strips a trailing `.local` (macOS Bonjour hostname) (src/core/antigravity.ts:319).
- Path handling assumes POSIX: `/`-absolute workspace check (src/core/antigravity.ts:91), `file://` URL pathname, `lastIndexOf("/")` basenames (src/core/antigravity.ts:100, src/core/antigravity-approval.ts:128), path segment matching `/.gemini/antigravity-cli/brain/` (src/core/antigravity-inbox.ts:191). `agyBinary` uses `path.delimiter` (src/core/antigravity-inbox.ts:225).
- Wrappers are POSIX `/bin/sh` (mktemp, mkfifo, `kill -0`, traps) (plugin/scripts/antigravity-hook.sh:1, plugin/scripts/antigravity-approve.sh:1). No win32 branch anywhere in this slice.
- Title/run-status sqlite reads prefer `/usr/bin/sqlite3` on darwin (src/core/adapter.ts:2647; adapter slice).
- Entries must run on bun AND node ≥ 18 (no `Bun.*` APIs) (src/entries/antigravity-status.ts:7, src/entries/antigravity-approve.ts:4); the installer is plain node ≥ 18 (plugin/scripts/antigravity-install.mjs:25).

#### Devin

- `.devin-plugin/plugin.json:12` — `"platforms": ["local"]` (Devin local only; never Devin cloud sessions; README.md:666).
- No `process.platform` branch in this slice. POSIX-only assumptions: `/bin/sh` in hooks and skills (hooks.json:7; plugin/devin-skills/*/SKILL.md), single-quote shell quoting of ROOT (plugin/scripts/devin-install.mjs:64-66), `ps -o` flags (src/core/shared.ts:2584, 2602), reparent-on-parent-death detection (src/core/devin-approval.ts:357-358), file modes 0600/0700 (plugin/scripts/devin-install.mjs:316, 320-322; src/core/devin-approval.ts:274).
- Darwin branch relied on: `/usr/bin/sqlite3` preferred on darwin for sessions.db (src/core/adapter.ts:2647).
- `.local` hostname suffix stripping is a macOS convention (src/core/devin.ts:258).
- Entries must run on bun AND node ≥ 18, no `Bun.*` (src/entries/devin-status.ts:10; src/entries/devin-approve.ts:5); installer plain node ≥ 18 (plugin/scripts/devin-install.mjs:38).

#### OpenCode

- `os.hostname().replace(/\.local$/, "")` — macOS mDNS suffix (src/opencode/plugin.ts:263).
- `lsof -nP -a -p <pid> -iTCP -FnT` — present on macOS/Linux; missing or failing → undefined → never closes rows (src/opencode/plugin.ts:148, src/opencode/v2.ts:307-308). Parser handles IPv6 `[…]:port` by taking text after the last `:` (src/opencode/v2.ts:318).
- Runtime candidates are macOS/Linux paths (`/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`, `~/.bun/bin`); PATH split uses `path.delimiter` and only absolute entries (src/opencode/v2.ts:376-384). `runtimeArgs` passes `/dev/null` (POSIX) to bun (src/core/shared.ts:341).
- No win32 branches anywhere in the slice. opencode-install.sh requires bash, `pwd -P`, `sed -n 's|…|\1|p'`, `grep -q/-qF` (portable BSD/GNU) (plugin/scripts/opencode-install.sh:65, :111, :144).
- Config dir: `${XDG_CONFIG_HOME:-$HOME/.config}/opencode` matches OpenCode's xdg-basedir (plugin/scripts/opencode-install.sh:84, src/core/shared.ts:882).
- OpenCode 2.x "standalone" (`serve --stdio`) vs shared service (`serve`, `serve --service`) changes liveness and enables the window watcher (src/opencode/plugin.ts:154-162).

### OpenCode plugin

#### OpenCode

Imports from src/core/* (each `file:line` of the import):
- src/opencode/plugin.ts:27 `readReceipts` (core/antigravity-inbox) — `{mid: state}` receipts for a session, sealed as the 2.x blob key `replies` (src/opencode/plugin.ts:178).
- src/opencode/plugin.ts:28 `buildEnvelope` (core/hook) — builds blob plaintext + seals + envelope `{v, sessionId, op, prio, ts, startedAt?, blob…}` (src/opencode/plugin.ts:208); relies on its `planOverride`, `onBlobPlaintext` tee, `detailOverride` and `extraFields` append-last parameters.
- src/opencode/plugin.ts:28 `markDoneDelivered` (core/hook re-export of core/outbox) — clears the record's done debt after a 2xx done (src/opencode/plugin.ts:247).
- src/opencode/plugin.ts:28 `trackSession` (core/hook) — writes the session record (src/opencode/plugin.ts:232).
- src/opencode/plugin.ts:30 `atomicWrite` — last-hook stamp (src/opencode/plugin.ts:245).
- src/opencode/plugin.ts:30 `Config` (type), `ensureWatchdog` (src/opencode/plugin.ts:116), `folderIdentity` (src/opencode/plugin.ts:267), `FolderIdentity` (type), `fullTextForRecord` (src/opencode/plugin.ts:224, :231).
- src/opencode/plugin.ts:31 `lastHookPath("opencode")` (src/opencode/plugin.ts:245), `loadConfig` (src/opencode/plugin.ts:255), `postFullText` (src/opencode/plugin.ts:231), `runtimeArgs` (src/opencode/plugin.ts:92), `SessionOrigin` (type), `SESSIONS_DIR` (src/opencode/plugin.ts:178, :548), `WATCHDOG_PATH` (src/opencode/plugin.ts:92), `WATCHDOG_PID_PATH` (src/opencode/plugin.ts:134).
- src/opencode/state.ts:18 `atomicWrite` (last-send, :706), `CCOp`/`CCStatus`/`Config` (types), `isFreeMode` (:690), `LAST_SEND_PATH` (:706), `localApprovalsState` (:699), `applyTierFromResponse` (:704), `PLUGIN_VERSION` (:698).
- src/opencode/approvals.ts:35 types `AgentKind`, `Config`; :36 `PLUGIN_VERSION` (resolve header, :524); :38 `defaultWriteHold` (:460), `foldersGrant` (:195), `grantEntry` (:193-194), `joinGrant` (:194), `OPENCODE_QUESTION_TOOL` (:172), `runPermissionHook` (:446), `TRACE_PATH` (:363-366) (all core/permission); :40 type `PermissionHookDeps`.
- src/opencode/v2.ts:39 `CC_DIR` (runtime cache path, :366), `parseWatchdogPidfile` (:356), `pidAlive` (:354), `PLUGIN_VERSION` (:354), `watchdogVersionOutranks` (:357).
- src/opencode/remote.ts:22 `ANTIGRAVITY_INBOX_SUFFIX` (:62), `takeReplies` (:84), `writeReceipt` (:100) (core/antigravity-inbox).
- src/entries/opencode-update.ts:32 `opencodeStubPaths` (:109), `opencodeStubTarget` (:130), `REMOTE_IS_OURS` (:186).
- The plugin deliberately does NOT import any entry (Bun collapses `import.meta.main`, importing an entry runs it — src/opencode/state.ts:676-680) nor core/codex-remote-input (would bundle node:http + app-server client — src/opencode/approvals.ts:511-513). The whole of these core modules is inlined into dist/opencode.js by the build (build.ts:149-158).

In-memory state (per `server()` instance, lost on restart):
- `OcState` (src/opencode/state.ts:95-111): `sessions` (startedAt, announced, title, model, working, turnStartedAt, lastStatusFrame skip key, plan markdown, agent, agentFromMessage latch, closed), `children` (subagent → parent), `prompts` (request id → {sessionID, messageID, callID, held}), `running` (2.x busy subagents), `v2`.
- `holds` Map opencode request id → decision id (src/opencode/plugin.ts:294); send `chain` promise (src/opencode/plugin.ts:277).
- setup(): `sessions` (permission requestID → sessionID), `known`/`foreign` session sets, `republish` fn, AbortController (src/opencode/plugin.ts:477-504).
- Module-level: `watchdogTrustedUntil` (src/opencode/plugin.ts:104), trace `rotated` flag (src/opencode/approvals.ts:358).
On disk: only the per-frame outputs listed under Files on disk (record, last-hook-opencode, last-send, receipts, trace, hold marker). Nothing of `OcState` is persisted; a reloaded plugin re-learns sessions by adoption (first busy → `update`, 2.x via `ctx.session.get` backfill).

How it posts events: per OpenCode event → reducer frame → global chain → `send()`: buildEnvelope (seal in-process with the pairing key), write record (pid = OpenCode pid), ensure watchdog (TTL'd), stamp last-hook-opencode, `POST /v1/cc/event` directly from the OpenCode process (NOT via the hook outbox/courier — free mode, Cursor/Antigravity/Devin use core/outbox's sendHookFrame instead, src/opencode/state.ts:687-689), markDoneDelivered / retract skip key, await plan full-text upload (src/opencode/plugin.ts:197-251).

How it holds approvals: `permission.asked`/`question.asked` → `ocDecisionRequest` → `runOcApproval` builds a synthetic `PermissionRequest` hook stdin and runs core `runPermissionHook(deps, "opencode")` in-process with injected seams (readInput, emit, randomUUID=requestId, holdId=requestId, writeHoldFn, trace=ocTrace, delegate, cardExtra, detail, grant) (src/opencode/approvals.ts:431-470). The single emitted decision line is translated by `ocReplyFor` into an OpenCode reply posted over the client (1.x) or `ctx.permission.reply` via the `ocV2Client` shim (2.x) (src/opencode/v2.ts:284-301). Resolution elsewhere (Mac answer, cascades, tool completion, dispose) → `POST /v1/cc/decision/resolve` (src/opencode/approvals.ts:514-530). 2.x questions (forms) are never held (src/opencode/plugin.ts:333, :496).

Remote control (2.x, remote.ts): the watchdog authenticates phone `send-message`/`interrupt-session` commands and leaves files (`.agy-inbox` + `.agy-reply` q receipt; `.oc-interrupt`); the plugin polls SESSIONS_DIR every 1 s, claims files for sessions it owns, calls `ctx.session.prompt` (steer, `msg_nomo_<mid>`) / `ctx.session.interrupt`, writes `d`/`x` receipts, and repaints the row so `replies` reaches the phone (src/opencode/remote.ts:54-117; contract docs/opencode-2x-remote-contract.md:36-68).

How it starts the helper: `spawn(<absolute runtime>, [--config=/dev/null, --env-file=/dev/null (bun only)], <plugin root>/dist/cc-watchdog.mjs)`, detached, stdio ignore, unref (src/opencode/plugin.ts:89-93). Runtime order: `$NOMO_RUNTIME` → `<CC_DIR>/runtime` → bun/node on absolute PATH entries → `~/.bun/bin/bun`, `/opt/homebrew/bin/bun`, `/usr/local/bin/bun`, `/opt/homebrew/bin/node`, `/usr/local/bin/node`, `/usr/bin/node` (src/opencode/v2.ts:362-386). Triggered per frame (60 s trust) and, on 2.x, by the 15 s idle guard whenever the live daemon is older than this plugin (highest-version-wins).

What it needs from the engine at run time:
- The pairing config (url, pairingId, pcSecret, e2eKey, machineName) and the free-mode / no-hold flags.
- Envelope building and sealing byte-compatible with the hooks (base keys, sid, folder identity, plan fitting to the 3072/1800 budgets, detail override, append-last extra keys).
- The session-record format and writer (pid, origin, planFull, done debt), which the watchdog reads to heartbeat, reap, rebuild correctives and serve LAN.
- The full decision-hold machine (card build incl. `permissionGrant`/`permissionDetail`/`permissionProjectGrant`/`controls`, POST, 3 s poll, LAN loopback, `.hold` marker with holdId, settle re-seal, gone caps, no-hold delegate) returning one decision line.
- The watchdog binary/bundle path, version-outranks rule, pidfile format, and the identity/evict/spawn routine.
- The reply inbox/receipt file protocol and the `.oc-interrupt` flag written by the watchdog.
- The trace log path/format shared with permission holds.

Smallest engine capability set (what a JS plugin inside OpenCode must be able to ask the engine for):
1. `paired?` + machine/folder identity: load config; resolve folder identity for a directory.
2. `send frame`: given {sessionId, op, prio, status, title, model, plan, detail, startedAt, turnStartedAt, extraFields, pid, origin} → seal envelope, write session record (with planFull), upload overflow full text, POST `/v1/cc/event` with the five headers, handle free mode / tier, clear done debt on 2xx; return delivered true/false.
3. `hold decision`: given a synthetic PermissionRequest {session_id, cwd, tool_name, tool_input} + {requestId/holdId, detail, grant, cardExtra} → run the hold without touching the caller's stdin/stdout/signals; return {decisionLine | none, granted}; plus a "no-hold" outcome the plugin can paint.
4. `resolve decision`: POST `/v1/cc/decision/resolve {requestId}`.
5. `ensure helper`: start (or verify) the watchdog at this engine's version, evicting older ones, without needing a JS runtime; plus a cheap "is the live helper ≥ my version" check.
6. `remote inbox`: list/claim queued replies and interrupt flags for a session; write `d`/`x` receipts; read receipts for the blob.
7. `trace`: append one line to permission-trace.log.
The plugin keeps (and must keep) in JS: the OpenCode event parsing/translation (v2.ts), the reducer and prompt registry (state.ts), the send chain and hold registry, the OpenCode reply transport (`client._client.post` / `ctx.permission.reply`), `ctx.session.prompt/interrupt`, and the lsof window watcher — these need OpenCode's in-process objects.

### Version strings

#### Launch, shim, manifests, build

- Manifests (all `2.5.4`): plugin/.claude-plugin/plugin.json:4 (SOURCE OF TRUTH), plugin/.codex-plugin/plugin.json:3, .claude-plugin/marketplace.json:13, .agents/plugins/marketplace.json:11, package.json:3, .devin-plugin/plugin.json:4. `plugin/antigravity-plugin/plugin.json` has no version. Cross-checked by build.ts:34-61 (throws before cleaning dist).
- `PLUGIN_VERSION` = build-time define `__NOMO_VERSION__` (build.ts:136, :157) else `"0.0.0-dev"` (src/core/shared.ts:31).
- `x-cc-version` header = PLUGIN_VERSION on relay requests (src/core/shared.ts:507, :1664, :1826; src/core/hook.ts:759; src/core/outbox.ts:273; src/core/presence.ts:114; src/core/activity.ts:627; src/core/permission.ts:2219; src/entries/reset.ts:116; src/entries/codex-notify.ts:216; src/entries/cc-watchdog.ts:1041; src/core/codex-remote-input.ts:270, :336; src/opencode/state.ts:698; src/opencode/approvals.ts:524).
- Sealed blob / session record `pluginVersion` (per-agent integration version, append-only after `sid`) (docs/plugin-versions-contract.md:31-35; src/core/shared.ts:388). Presence body `agent` + `pluginVersion`, one agent per heartbeat minute; 400 from an old worker → resend without the keys and suppress them for 6 h in memory (docs/plugin-versions-contract.md:18-27).
- Pidfile `<pid> <version>[ <build>]`; compared numerically by `watchdogVersionOutranks` (src/core/shared.ts:1958); same-version rebuild detected by FNV-1a build stamp (:1920).
- `NOMO_SHIM_REV=4` and `hook-shim.stamp` `"<rev> <root>"` (plugin/scripts/run.sh:88, :160); shim and run.sh compare version-dir basenames with `nomo_newer` (plugin/scripts/run.sh:94, plugin/scripts/hook-shim.sh:105).
- Version-dir names in host caches are the version (`…/nomo/<version>/`) — the shim's ordering depends on that.
- RELEASE.md is a plan for npm publishing of `nomo-ai`, not a pipeline (RELEASE.md:3). Steps it prescribes: merge release to `main` first, tag `v<version>` (annotated) (RELEASE.md:46-65); first publish `bun publish --tag next`, verify `bunx nomo-ai@next --dry-run --all` then a real run, then `npm dist-tag add nomo-ai@<v> latest` (:187-192); pre-publish checklist: clean tree, `bun build.ts`, `git diff --exit-code plugin/dist`, `bun test`, `npm pack --dry-run` (exactly LICENSE, README.md, bin/nomo-ai.mjs, package.json), install the tarball globally and run `nomo-ai --version && nomo-ai --dry-run --all`, `npm whoami`, `bun publish --dry-run`, `bun publish` (:206-230). Open decision D2 recommends dropping package.json from VERSION_MANIFESTS (not done: build.ts:39 still has it). README "Releasing": the six manifests move together; OpenCode has no manifest (its checkout is its version); npm publish manual (README.md:737-752). docs/plugin-versions-contract.md: versions are tracked per agent; features gate on the session's own integration version.

#### Installer (nomo-ai)

- package.json `"version": "2.5.4"`; read at module load from `<dir of real script>/../package.json` (bin/nomo-ai.mjs:66-68). Used in USAGE header (bin/nomo-ai.mjs:81), banner (bin/nomo-ai.mjs:1100, :1104), `--version` (bin/nomo-ai.mjs:1523), and shortCommandState ours-vs-old by strict string equality `pkg.version === VERSION` (bin/nomo-ai.mjs:1335).
- build.ts refuses to build unless package.json's version equals the plugin manifests (build.ts:39, README.md:749-750).
- Runtime floor thresholds: bun 1.4.4, node 22.23.4 (22.x only) (bin/nomo-ai.mjs:180-181); parse strips `v`, splits `/[.+-]/`, needs 3 integers (bin/nomo-ai.mjs:176-177). `bun --version` output (bin/nomo-ai.mjs:190-192).
- Plugin copy version: `.claude-plugin/plugin.json` then `.codex-plugin/plugin.json` `version` string; fallback root basename (bin/nomo-ai.mjs:1217-1225, :1272). Compare `versionNewer`: suffix after `-`/`+` stripped, numeric components, non-digit → 0, at least 3 compared, equal → release > prerelease (bin/nomo-ai.mjs:1229-1234) — twin of hook-shim.sh `nomo_newer` (plugin/scripts/hook-shim.sh:105).
- hostHasNomo deliberately reports no version (bin/nomo-ai.mjs:277-279).
- Comment-only: opencode-update.mjs present from 2.1.22 (bin/nomo-ai.mjs:232); Codex >= 0.142 in hints (bin/nomo-ai.mjs:503, :511).

#### Cursor

- `cursor_version` payload key and `CURSOR_VERSION` env: presence only, never parsed or compared (src/core/adapter.ts:1014-1015). Fixture value `"2026.08.11-e8db854"` (src/core/cursor.test.ts:39).
- hooks.json `"version": 1`: added only when the key is missing, never compared or rewritten (plugin/scripts/cursor-install.mjs:17, 128, 193).
- CLI path segment `versions/<ver>`: matched as `[^/]+`, not compared (src/core/cursor.ts:124).
- "Verified on Cursor 3.24 (macOS)" for the state-DB schema (src/core/adapter.ts:2605).
- Runtime floors: node >= 18 (src/entries/cursor-status.ts:8; plugin/scripts/cursor-install.mjs:34); `node:sqlite` only from 22.5 (src/core/adapter.ts:2610).
- Outbox frames carry `version: PLUGIN_VERSION` (src/core/outbox.ts:564). The Cursor path does no version compare.
- run.sh's shim tie-break compares the basename of ROOT as semver; for the `~/.nomo/plugin` root that is "plugin", which parses as 0 (plugin/scripts/run.sh:94-108, 148).
- No version compare exists in src/core/cursor.ts or plugin/scripts/cursor-install.mjs.

#### Antigravity

- plugin/antigravity-plugin/plugin.json:2 — `$schema` `https://antigravity.google/schemas/v1/plugin.json`; no `version` field.
- Host versions noted in comments (behaviour verified against them, not compared at run time): `agy 1.4.8` (src/core/antigravity.ts:15, src/core/antigravity-approval.ts:8, src/core/antigravity-approval.ts:21, src/core/antigravity-approval.ts:66, src/core/antigravity-inbox.ts:12), "verified 2026-10" (src/core/antigravity.ts:112), app `2.25` / agy `1.4.8` (src/core/adapter.ts:2725), agy 1.4.9 (test comments src/core/antigravity.test.ts:721, src/core/antigravity.test.ts:785).
- `node >= 18` (src/entries/antigravity-status.ts:7, src/entries/antigravity-approve.ts:4, plugin/scripts/antigravity-install.mjs:25).
- OpenCode 2.x / `2.5.3` route note (src/core/antigravity-inbox.ts:206).
- No runtime version compare in this slice. The watchdog/helper version handshake happens inside shared `ensureWatchdogStatus` (`WatchdogStatus.version`, src/core/antigravity.ts:372).

#### Devin

- `.devin-plugin/plugin.json:4` — `"version": "2.5.4"`; build refuses when it disagrees with plugin/.claude-plugin/plugin.json (build.ts:32-41, 55-59).
- Devin versions in comments only (no runtime compare): wire verified against devin 3000.11.234 (src/core/devin.ts:26; src/core/devin-approval.ts:16); docs/devin-spike-2026-11-07.md referenced.
- `nextEnvelopeTs` is a monotonic ts compare, not a version (src/core/devin.ts:277).
- No other version compares in this slice; `PLUGIN_VERSION` appears only in tests (src/core/devin.test.ts:138).

#### OpenCode

- `PLUGIN_VERSION` = build define `__NOMO_VERSION__` (build.ts:157, src/core/shared.ts:31; `"0.0.0-dev"` unbundled) — sent as `x-cc-version` on event and resolve POSTs (src/opencode/state.ts:698, src/opencode/approvals.ts:524); compared to the watchdog pidfile version with `watchdogVersionOutranks` (numeric dotted core, `+`/`-` suffix dropped; incumbent without version → outranked) in `ocWatchdogServesUs` (src/opencode/v2.ts:353-358, src/core/shared.ts:1958-1976).
- build.ts refuses unless six manifests agree with plugin/.claude-plugin/plugin.json (build.ts:34-61); OpenCode has no manifest of its own (README.md:749).
- opencode-update compares manifest version STRINGS only (`to === from`, `to !== from`) for wording; the update decision itself is git ancestry, not version order (src/entries/opencode-update.ts:264-294, :339).
- Contract/version facts in comments: OpenCode 1.18.15 (verified 1.x shape, src/opencode/plugin.ts:45, src/opencode/approvals.ts:302), 2.4.1 (2.x context/events, src/opencode/plugin.ts:446, src/opencode/v2.ts:9), v2.3.0 (background subagents, src/opencode/state.ts:104-105), plugin 2.5.3 (honest states, controls, remote; docs/opencode-2x-remote-contract.md:1, :32), legacy stub commit 631f3f2 (plugin/scripts/opencode-install.sh:115).
- Hold card: on 2.x `permissionGrant` is always "" so older apps (< 2.5.3) hide Always; `permissionProjectGrant` is read only by 2.5.3+ apps (src/opencode/v2.ts:233-238).

### Traps for a rewrite

#### Launch, shim, manifests, build

1. Codex hook command strings are trust-gated and kept byte-stable (README.md:322-324). Any edit forces every Codex user to re-trust in `/hooks`; until then Codex sessions stop mirroring and approvals fall back to the terminal.
2. Installed hook-shim copies (rev ≤4) only launch a root that has an executable `scripts/run.sh` AND `dist/<entry>.mjs` (plugin/scripts/hook-shim.sh:85-86, :147-149). A Codex daemon with a stale root never runs a fresh run.sh, so the shim never upgrades for it. Removing `scripts/run.sh` or any `dist/<entry>.mjs` of the 11 whitelisted entries from a release silently kills those hooks and the Codex notify backstop.
3. `~/.codex/config.toml` `notify` names `$HOME/.config/cc-status/hook-shim.sh codex-notify` by absolute path and is effectively permanent; the shim path, the `codex-notify` entry name and the argv contract (payload last, optional `--` chain) are frozen.
4. NOMO_CC_DIR is honoured by run.sh and TS but NOT by hook-shim.sh (stamp) or the manifests/commands/notify-wire (shim path) — plugin/scripts/hook-shim.sh:94, src/core/notify-wire.ts:35. Black-box tests must use a temp HOME, not only NOMO_CC_DIR.
5. Watchdog identity = `ps` command line containing `cc-watchdog` (src/core/shared.ts:1889); pidfile `<pid> <version>[ <build>]` parsed by older builds with parseInt. Older JS builds of other agents' integrations stay installed side by side and run the same eviction rules; a renamed helper or different pidfile format starts a spawn/evict loop.
6. Version ordering everywhere is numeric with prerelease/build stripped; `0.0.0-dev` is lowest; unparseable → do nothing (src/core/shared.ts:1958; plugin/scripts/run.sh:94). Lexical compare gets 1.7.10 vs 1.7.9 wrong.
7. The bun fence flags `--config=/dev/null --env-file=/dev/null` apply to ANY runtime whose basename starts with `bun` (plugin/scripts/run.sh:173; src/core/shared.ts:341); the cwd must never change. A Rust binary avoids bun, but anything it spawns via a JS runtime (OpenCode helper path, legacy) must keep the flags.
8. Fail-silent contract: every hook path exits 0 with no stdout/stderr when unpaired, runtime-less, or unresolvable (run.sh:283, hook-shim.sh:165, manifests `exit 0`); commands instead print `Nomo could not find its installed files - reinstall the nomo plugin.` and exit 1.
9. Devin approve hooks run without `exec` and then `exit 0` — the host never sees the bundle's exit status, only its stdout (hooks.json:19, :63).
10. Stamp write order: shim first, stamp second; stamp format rev-then-root (plugin/scripts/run.sh:157-160). The root recorded is derived from `$0`, never from the host env var.
11. `NOMO_RUNTIME` is documented as "the run.sh shim's resolved interpreter" (src/core/shared.ts:2055) but run.sh never exports it; the helper inherits `process.execPath`.
12. The runtime negative cache makes a runtime-less machine skip ALL hooks for up to an hour after the first miss (plugin/scripts/run.sh:224) — a native binary removes the need, but the file may still exist and be read by older run.sh copies.

#### Installer (nomo-ai)

- AGENTS array order is load-bearing: picker numbers, digit shortcuts, install order, "What's left" order, `done[0].pair` (bin/nomo-ai.mjs:438, :987, :1472).
- Claude/Codex "update" must run NOTHING (only print); re-running `marketplace add` repoints user marketplaces (bin/nomo-ai.mjs:28-32, :458, :499).
- Codex source_type scan: section header compared after trim, exact `[marketplaces.<name>]` or quoted form; first `source_type` in section wins; unknown ≠ local (bin/nomo-ai.mjs:318-329, :733-742).
- `--ref` clone must detach even for branches, and a detached checkout without `--ref` must be refused — this is how pins persist (bin/nomo-ai.mjs:384-391, :411-418).
- REMOTE_IS_OURS anchored both ends, case-insensitive, three URL spellings; must stay byte-identical with shared.ts (test-enforced).
- versionNewer: prerelease ordering, non-numeric → 0, ties keep the FIRST root (stamp > ~/.nomo > codex cache > claude cache); version fallback is directory basename (so `~/.nomo/plugin` without a manifest reads as 0.0.0) (bin/nomo-ai.mjs:1229-1234, :1272-1273).
- Stamp path is read from NOMO_CC_DIR here but hook-shim writes/reads `$HOME/.config/cc-status`; and this scan only covers `nomo`/`nomo-cc` plugin dirs while hook-shim scans `cache/*/*/*/` (bin/nomo-ai.mjs:1245, :1249; plugin/scripts/hook-shim.sh:94, :137-138).
- Codex wire-notify after pair re-checks the cache live (installed() call), not the preflight STATUS — Codex installed in the same run counts (bin/nomo-ai.mjs:1302).
- `process.exitCode` + return, never `process.exit()`: piped output must flush (bin/nomo-ai.mjs:1488-1492). Ctrl-C in raw mode is byte `\x03`; must exit 130 (bin/nomo-ai.mjs:979, :1575-1578).
- `ask()` must resolve on EOF/close or node exits 13 after a successful install (bin/nomo-ai.mjs:1360-1376); fallback readline needs `terminal: false` (bin/nomo-ai.mjs:1027-1032).
- shortCommandState must never execute a foreign `nomo`; skips `node_modules/.bin`; first PATH hit decides; `old` triggers reinstall (bin/nomo-ai.mjs:1322-1341, :1385-1395). CMD/help wording depends on it at module load (bin/nomo-ai.mjs:77).
- Preflight's OpenCode check runs under `--dry-run` and makes a network fetch; it is skipped when agents are named without `--opencode` or `--ref` is set (bin/nomo-ai.mjs:748).
- `run()` display joins argv with single spaces, unquoted (paths with spaces print ambiguously); tests assert on these strings, e.g. `would run: npm install -g nomo-ai` (bin/nomo-ai.mjs:200-202).
- Plan rows say `node <script>` while execution uses process.execPath (bin/nomo-ai.mjs:577 vs :608); a port that "fixes" one changes test-visible output.
- Stale texts that tests do not cover: the no-agent error's "Looked for" list omits devin (bin/nomo-ai.mjs:1547); `refCaveat` comment says "The two" but four are pinned (bin/nomo-ai.mjs:799-800).

#### Cursor

- The host predicate checks PRESENCE: the `cursor_version` key with any value (null, "", 7) or `CURSOR_VERSION` set to "". It must stay byte-identical to the Claude entries' stand-down check, or some payload would be reported by nobody (src/core/adapter.ts:1011-1016; src/core/cursor.test.ts:153-166).
- Order inside runCursorHook matters: host check → stamp → kind/ids → background mark (before the pairing check) → sessionStart return → config → record lookup → foreign-agent guard → plan → ignore check (only when there is no record) → owner → envelope → record → patch → trace → send (src/core/cursor.ts:309-423). The record is written BEFORE the send.
- Event-name lookup: a present but unknown `hook_event_name` gives undefined, with NO shape fallback. The shape fallback order is prompt, reason, tool_name, status (src/core/cursor.ts:63-71). `hookEventName` (camelCase) is read for classifying only; `origin` reads only `hook_event_name` and otherwise stores the kind ("prompt") (src/core/cursor.ts:394).
- The outbox frame's `event` is the row's ORIGIN event (usually "beforeSubmitPrompt") for every later frame, because `origin = record?.origin ?? …` (src/core/cursor.ts:393, 422).
- Units differ: `turnStartedAt` is in seconds (`Math.floor(now/1000)`); `record.ts`, `ownerCheckedAt`, `sessionStartedAt` and the stamp are in ms (src/core/cursor.ts:237, 256, 319, 365).
- `stopSeen` is `typeof stoppedGeneration === "string"`, so an empty string still means a stop was seen. Clearing the marker means DELETING the key: a prompt drops it because trackSessionAt rebuilds the record and the patch passes undefined, which JSON.stringify omits (src/core/cursor.ts:245, 407-411). Writing `null` instead would break planCursor.
- The patch is a non-locked read-modify-write after trackSessionAt and runs only when one of the two keys is defined. Both keys land at the END of the record object (src/core/cursor.ts:408-412).
- The tool keep-alive throttle reads `record.ts`, which shared helpers stamp at write time (not the envelope ts). The chat-title lookup must stay AFTER the null-plan return so throttled events cost nothing (src/core/cursor.ts:256, 351, 361).
- Two different id regexes: SAFE_ID permits `.` after the first char (filename), while the SQL-splice regex forbids `.` (src/core/cursor.ts:75; src/core/adapter.ts:2621).
- Owner detection works on argv0, cut at the first whitespace (`split(/\s/, 1)`). The macOS app regex is the only one that tolerates spaces, and it rejects ` /`, which would start a second absolute argument. JS regex lookahead `(?:(?! \/).)*` has no RE2 equivalent, so the Rust `regex` crate needs a rewrite of this match (src/core/cursor.ts:122, 130).
- Title truncation and the model cap count UTF-16 code units (`slice(0, 80)`, `length`). A char-based Rust port gives different titles for non-BMP text (src/core/adapter.ts:279-284, 2584).
- Installer ownership is a regex with a backreference (`\1`, same root). The Rust `regex` crate does not support backreferences (plugin/scripts/cursor-install.mjs:68). "Present" when appending means `command === COMMAND` regardless of extra keys, while removal requires isOurs. The two tests are deliberately different (plugin/scripts/cursor-install.mjs:198, 203).
- The installer's no-op test compares `JSON.stringify(JSON.parse(before))` with `JSON.stringify(doc)`. That comparison is key-order sensitive and follows JS number formatting. Output is `JSON.stringify(doc, null, 2) + "\n"`, which keeps insertion order. A serde port must preserve map order (`preserve_order`) and JS number and escape formatting, or it will rewrite files it should leave alone and reorder foreign keys (plugin/scripts/cursor-install.mjs:167, 176).
- `writeSkills` uses a function replacer so a `$&` in the path is not expanded. The ROOT character refusal (`' " $ \ \``) also blocks every Windows path, because those contain `\` (plugin/scripts/cursor-install.mjs:101, 247).

#### Antigravity

- One-line stdout race: on a sync run the wrapper reads only the FIRST line from a FIFO and returns. The engine must print the answer (or an empty line) BEFORE the title read and the POST, and must never print a second line (src/core/antigravity.ts:253, src/core/antigravity.ts:310). A buffered stdout that is flushed only at exit breaks the "Antigravity never waits on the network" guarantee.
- Byte-exact wire shapes validated by sh globs: the terminate line, `{"injectSteps":[{"userMessage":"…"}]}` and `{"decision":"continue","reason":"…"}` must match exactly, with no spaces and the keys in that order (plugin/scripts/antigravity-hook.sh:43); approve lines likewise (plugin/scripts/antigravity-approve.sh:43). Any serializer whitespace or key reordering turns every answer into `{}` or `{"decision":"allow"}`.
- injectSteps text escaping must be JSON.stringify-compatible. The wrapper glob accepts anything between the quotes, but Antigravity parses it. A text containing U+2028/U+2029 or non-ASCII is emitted raw by JS. Deny reasons are escaped the same way.
- Consume only on sync runs: a detached run must never take a reply or clear a stop flag on PostInvocation (src/core/antigravity.ts:262, src/core/antigravity.ts:289). Exception: Stop and new-turn flag clearing run on detached runs too (src/core/antigravity.ts:269, src/core/antigravity.ts:279).
- Ordering inside one hook: stop check first (before pairing), `stopPendingAtStop` read before the Stop branch clears it, the `d` receipt only AFTER the inject line is written, receipts `w` BEFORE the agy spawn, receipt `q` BEFORE the inbox file (src/core/antigravity.ts:260, src/core/antigravity.ts:295, src/core/antigravity-inbox.ts:126, src/core/antigravity-inbox.ts:288).
- Uses `eventName` (argv) and not `kind` for PostInvocation/PreInvocation/Stop branches. A hand run with no argv never terminates, injects or continues (src/core/antigravity.ts:262, src/core/antigravity.ts:289, src/core/antigravity.ts:301).
- Skill-command recognition is byte-for-byte against `'<root>/scripts/run.sh' '<root>/dist/<x>.mjs' <args>`, with root = the bundle's own location + `..` (src/core/antigravity-approval.ts:45, plugin/scripts/antigravity-skill-command.mjs:34). If the Rust binary changes the root, or the installer template changes while old SKILL.md copies remain, the commands silently become phone cards.
- JS-specific semantics in rule matching: `regex:` rules use JS RegExp syntax and an uncompilable pattern counts as "matches" (src/core/antigravity-approval.ts:143). A Rust regex engine accepts and rejects different patterns (lookbehind, backrefs), which changes which calls stay local. `\s` split and `trim()` use JS Unicode whitespace.
- String length in UTF-16 units: `replyText` caps `.length <= 4000` (src/core/antigravity-inbox.ts:66). Counting chars or bytes in Rust changes which messages are refused.
- Receipt map key order: `readReceipts` builds a JS object oldest-first by mtime (src/core/antigravity-inbox.ts:114). JS puts integer-like keys first (an all-digit mid of 8–10 digits below 2^32−1), so the blob order differs from insertion order for such mids. `takeReplies` sorts ties with `localeCompare`, not byte order (src/core/antigravity-inbox.ts:151).
- `replies`/`surface` are APPEND-LAST blob keys and are omitted (not empty) when absent (src/core/antigravity.ts:360). Older phones depend on key positions.
- Sessions dir parity: the sh wrapper computes `${NOMO_CC_DIR:-$HOME/.config/cc-status}/sessions` itself (plugin/scripts/antigravity-hook.sh:22). It must stay identical to the engine's sessions dir, or sync triggers never fire.
- Retry ticket window is `0 <= now-at < 90_000` on take but sweep deletes `!(now-at < 90_000)` (src/core/antigravity-approval.ts:281, src/core/antigravity-approval.ts:293). Ticket written non-atomically with `writeFile` mode 0600.
- `agyBinary` fallback `join(HOME ?? "", ".local/bin/agy")` becomes a RELATIVE path when HOME is unset (src/core/antigravity-inbox.ts:226).
- Installer data-equality check uses `JSON.stringify(JSON.parse(before)) === JSON.stringify(doc)`, so key order counts (plugin/scripts/antigravity-install.mjs:180). Foreign blocks must round-trip with their key order kept, and number formatting must follow JS (e.g. `1.0` → `1`).

#### Devin

- Byte-exact skill commands: `isDevinSkillCommand` rebuilds the 3 safe commands and compares to the skill markdown bytes and to the installer's `"<root>"` form; `<root>` is `DEVIN_PLUGIN_ROOT` from the bundle's own location (src/core/devin-approval.ts:129, 169-184). The code does not call realpath, but Node and Bun report the main module's path already resolved, and the installer that wrote the skill files also ran from its real path, so in practice the root IS the real path. The Rust binary must therefore canonicalise `current_exe()` (macOS returns the path as invoked) before taking the grandparent (M5, `cli.rs::plugin_root`; proven by BS-AG-198 and BS-AG-258). A different spelling silently sends /nomo-status to the phone. Only one trailing `\n` is forgiven.
- `; exit 0` and no `exec` on the approval command are load-bearing: abandonment = parent-pid change after Devin SIGKILLs the shell (plugin/scripts/devin-install.mjs:66, 85-91; src/core/devin-approval.ts:357-358). Capture the parent pid at process start, not lazily.
- Order inside `runDevinHook`: JSON-object check → DEVIN_PROJECT_DIR presence → liveness stamp → kind/id gates → flag clear / grants delete / interrupt print → pairing gate → foreign-record gate (src/core/devin.ts:216-249). The interrupt line must print even unpaired and before any network; the stamp must be written for unregistered events and unsafe ids.
- `DEVIN_PROJECT_DIR=""` counts as "Devin is calling" (`!== undefined`) but gives no cwd (src/core/devin.ts:220, 259). Rust `env::var` returning Ok("") must be treated the same; unset ≠ empty.
- Interrupted PostToolUse is planned as `stop` with hook_event_name "Stop" (src/core/devin.ts:252, 275); the flag stays on disk; the second parallel tool must print again but send no frame (done row, `donePending` false).
- The approve hook's paused-approvals delegate runs the STATUS producer on the RAW Devin payload, in the approve process (src/core/devin-approval.ts:388): a PermissionRequest/PreToolUse ask frame (needsAttention prio 1) and a liveness stamp come from the approve binary too.
- Grant matching re-checks `nameGrantable` on the request, so old name grants for non-inert tools match nothing (src/core/devin-approval.ts:254). The lifecycle check includes `workdir` and runs on the quote/backslash-stripped lowercased text (src/core/devin-approval.ts:162, 380-381). Name split is on the first ASCII space only (`split(" ", 1)`), so a tab-separated command fails PLAIN_COMMAND and becomes exact.
- Regex dialect: PLAIN_COMMAND's class `[^;&|\`$<>(){}\n]`, NOMO_LIFECYCLE's `\b`/`\w` are ASCII in JS (no `u` flag); Rust `regex` makes `\b`/`\w` Unicode by default — use `(?-u)` to keep matches identical.
- `DEVIN_ANSWER_REASON_MAX` compares JS `.length` (UTF-16 code units) (src/core/devin-approval.ts:309); `String(a)` stringifies non-string answers (arrays → comma-joined without spaces).
- JSON key order is part of the bytes: decision lines `{"decision":…,"reason":…}`; the Claude-shaped stdin `session_id, cwd?, hook_event_name, tool_name, tool_input`; question objects `question, header?, options, multiSelect`; grant objects `tool` then `prefix|exact` (dedupe by stringify) (src/core/devin-approval.ts:93-100, 116-122, 273).
- `devinInstallerActive` scans every JSON string literal in the raw TEXT with `/"((?:[^"\\]|\\.)*)"/g` and `JSON.parse` of each (src/core/devin.ts:132-134): it also matches keys and quoted text inside comments; a commented-out command still counts; the `exists` check is on `<root>scripts/run.sh` (root includes its trailing slash).
- Installer config writes must keep foreign key order and the original's mode, rewrite only when `JSON.stringify(parsed) !== JSON.stringify(next)` (JS insertion order; `structuredClone` keeps it), re-read before rename and retry (plugin/scripts/devin-install.mjs:309-340). `JSON.stringify(…, null, 2)` formatting (e.g. `[]`, `{}`, number forms) must be reproduced exactly or every run rewrites the file.
- `devinConfigDir()` uses `${process.env.HOME}` with no fallback → literally `undefined/.config/devin` when HOME is unset (src/core/shared.ts:651); `devinPluginLockPath` uses `?? ""` (src/core/devin.ts:142). Reads fail closed (plugin copy runs).
- Installed-detection is inconsistent by design: stand-down uses the OWNED regex + live run.sh; status-cmd's "installed" and bin/nomo-ai's use the substring `devin-status.mjs` (src/entries/status-cmd.ts:866; bin/nomo-ai.mjs:685). Changing the hook command shape breaks all three differently.

#### OpenCode

- The default export must stay the ONLY export, and the module must do nothing at import (legacy loader TypeError on named exports; a failed import is cached for the server's life) (src/opencode/plugin.ts:9-17, :578).
- Never let shared hold code install process handlers or touch stdin/stdout: trace, readInput, emit, delegate are always injected (src/opencode/approvals.ts:23-31, :446-469). Any engine call made from the plugin must likewise not block the OpenCode event loop.
- Reply over `client._client.post`, never over `serverUrl` (fake `localhost:4096` in TUI); the serverUrl fetch is a structural fallback only, never a retry (src/opencode/approvals.ts:290-312).
- Field-name trap: asked events use `properties.id`, replied/rejected use `properties.requestID` (src/opencode/approvals.ts:199-205). 2.x `form.replied/cancelled` use `data.id` (src/opencode/v2.ts:267-270).
- `holdId = requestId` is required because all OpenCode holds share one pid (src/opencode/approvals.ts:451-457).
- Skip key is cached at PLAN time and must be retracted on every undelivered/unsealable frame, or the island freezes for the rest of the turn (src/opencode/state.ts:341-344, src/opencode/plugin.ts:217, :249). Done is re-owed the same way (src/opencode/state.ts:389-392).
- Repaint and planned working frames are decided at SEND time inside the chain, not at enqueue time; a working frame must never replace a held card (src/opencode/plugin.ts:302-322).
- Done frame must be built before clearing `turnStartedAt` (src/opencode/state.ts:395-401, :411).
- `statusKey` is `JSON.stringify` of an array — `undefined` becomes `null`, and phase/retryAt are appended only when set (src/opencode/state.ts:418-421); a port must produce the same equality, not necessarily the same bytes.
- Truncation units differ: todo items cut by CODE POINTS (`Array.from`, src/opencode/state.ts:169); `outcomeReason` cut by UTF-16 units (`slice(0,159)` + "…", src/opencode/v2.ts:49); trace message by UTF-16 `slice(0,200)` (src/opencode/approvals.ts:490).
- 2.x permission translation must send `always: []` and `save` (presence of `save` = 2.x), and map action `question` to `question_permission`, `shell` to `bash` (src/opencode/v2.ts:134-138, :233-240).
- Remote pump: unlink the interrupt flag BEFORE calling interrupt; message id `msg_nomo_<mid>` is deterministic; a `Conflict` error means delivered; inbox session id is the prefix before the FIRST `.` (src/opencode/remote.ts:62, :69-70, :91-96). The duplicate path writes two trace lines (`duplicate` then `delivered`) (src/opencode/remote.ts:97, :101).
- Never call ensureWatchdog when no runtime can start the replacement (the 2.5.3 eviction churn) (src/opencode/plugin.ts:112-117).
- 2.x stream must not be awaited in `setup`, and translated events are dispatched without await (src/opencode/plugin.ts:464-467, :541-543).
- The 1.x path must stay byte-identical: no `controls`/extra keys/cardExtra when `input.controls` is undefined (src/opencode/plugin.ts:170, :177, src/opencode/approvals.ts:414-418).
- Test-name trap: src/opencode/state.test.ts:201 "session.status {idle} sends nothing — session.idle is the authoritative done" passes only because `startedRoot()` already sent done; `session.status {idle}` DOES finish a turn (src/opencode/state.ts:311; src/opencode/state.test.ts:718).
- `--check` on opencode-update prints usage and exits 0 without checking (src/entries/opencode-update.ts:347-350); `--dry-run`/`-n` is the read-only check.


