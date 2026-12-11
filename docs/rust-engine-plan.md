# Rust engine: plan for owner review (NOM-221)

> **Since the M13 switch-over (plugin 2.5.5) the TypeScript engine is gone from the tree.** Every `src/core/…`, `src/entries/…` and `src/qr/…` path below names that engine; read it at `2131024` (the last commit of `feat/2.5.5-rust-engine` before the switch-over) or at the `v2.5.4` tag.

Status: plan, plus the M0 spike (toolchain, `engine/` skeleton, a do-nothing `nomo`, the hook floor). Nothing here is decided until the owner approves section 10.
Parent: NOM-218. Branch: `feat/2.5.4-rust-engine` (based on `feat/2.5.4-hook-outbox`).
Companions: `docs/rust-parity-checklist.md` (1,232 jobs the engine does today; the release gate) and `docs/rust-engine-facts.md` (file formats, wire contract, constants and traps, collected for builders).

---

## 1. Summary in plain English

### What this is

Today the plugin's engine is TypeScript run by Bun or Node: 16 small programs in `plugin/dist/*.mjs` (the hooks, the background helper `cc-watchdog`, and the commands). This plan replaces all of them with **one Rust program**, `nomo`, in one release. The TypeScript engine is deleted in the same commit.

Two things stay as they are, because they cannot move:

- **The OpenCode plugin** (`dist/opencode.js`) runs inside OpenCode, so it stays JavaScript. It stops carrying its own copy of the engine and asks the Rust program to do the work (section 3.9).
- **The installers** (`bunx nomo-ai`, `cursor-install.mjs`, `devin-install.mjs`, `antigravity-install.mjs`, `opencode-install.sh`) run under Node or a shell by nature. They are not the engine and are not rewritten.

### What changes for users

- Hooks get faster and the helper uses less memory. Nothing else should be noticeable.
- No re-pair. Same files under `~/.config/cc-status/`. Same messages to the server. The phone app needs no update.
- A Mac no longer needs Bun or Node for Claude, Codex, Cursor, Devin or Antigravity hooks. (OpenCode users and anyone running `bunx nomo-ai` still have one.)
- **Codex re-trust: the same one step every update already asks for** (Codex hashes the whole plugin). Hook lines now start the binary directly (Q1 option B, owner-approved in NOM-245); every older holder still lands on the binary (section 4.1).
- Going back to 2.5.3 keeps pairing and all state.

### What changes for releases

- A release now includes **three compiled files** (macOS universal, Linux x64, Linux arm64), about 10–14 MB in total, committed under `plugin/bin/`. They are built by CI, never by hand.
- The macOS file must be **signed with a Developer ID certificate and notarised** by Apple. This needs the owner's Apple developer account once (certificate + an App Store Connect API key in CI secrets).
- `bun build.ts` still exists, but only builds `dist/opencode.js` and the small forwarding files (section 4.2).
- A Rust toolchain is needed to build. Installed on the owner's Mac on 29 Nov (rustc 1.100.1 with both macOS targets, in `~/.cargo`, shell files untouched) and pinned in `rust-toolchain.toml` (M0).

### Measured today (owner's Mac, 29 Nov, M3 Max, macOS 27.0.1, Bun 1.4.4)

| What | Number | How |
| -- | -- | -- |
| Helper memory (footprint) | **43 MB** | `top -l 1 -pid 2063 -stats mem` |
| Helper memory (RSS) | **174 MB** (178,304 KB) | `ps -o rss= -p 2063`, uptime 4 h 09 m, 27 threads, 0.0% CPU |
| Status hook, outbox on | **29–32 ms** p50, 33 ms p90 | `bun tools/bench-hook.ts`, 20 runs per row, through `run.sh` |
| Status hook, outbox off, relay 2.5 s | 2,040–2,049 ms | same |
| Bare `bun -e ''` | 4.6 ms p50 | 30 spawns from Python |
| Bare `/bin/sh -c :` | 3.3 ms p50 | same |
| Bare `/usr/bin/true` | 2.1 ms p50 | same (this is the cost of starting any process, measured this way) |
| `ps -axo pid=,ppid=,command=` | 36 ms p50 | same (the whole process table) |

Two things to know about these numbers:

- **The ticket's "54 MB" and today's "43 MB" are the same kind of number** (footprint, what Activity Monitor shows). RSS is 174 MB. RSS counts shared and compressed pages, so the plan tracks both, measured the same way before and after.
- **`/usr/bin/true` costs 2.1 ms in this harness** (Python `subprocess`), and 1.0 ms in the Bun harness below. Compare rows only within one harness.

### Measured in M0 (owner's Mac, 29 Nov, same machine, Bun harness)

A do-nothing `nomo` (reads stdin to the end, exits 0; release profile of section 3.4) and the planned `run.sh` tail (section 4.1) in a scratch plugin root. `bun tools/bench-spike.ts --runs 40`: spawned and timed exactly like `bench-hook.ts` (hook JSON on stdin, wall time to exit), rows interleaved, 40 runs each, two full runs agreeing within 0.15 ms. Today's hook from `bun tools/bench-hook.ts --runs 40` in the same session.

| What | p50 | p90 |
| -- | -- | -- |
| `/usr/bin/true` (floor: starting any process) | 1.0 ms | 1.1 ms |
| `/bin/sh -c :` | 3.4 ms | 3.8 ms |
| `bun -e ''` | 3.7 ms | 4.0 ms |
| **(a) `nomo cc-status` direct** | **1.7 ms** | **1.9 ms** |
| **(b) scratch `run.sh` `…/dist/cc-status.mjs` → `nomo`** | **5.4–5.6 ms** | **6.0–6.2 ms** |
| (b′) same, with the bare entry name `cc-status` | 5.4–5.5 ms | 6.1–6.2 ms |
| **(c) today's TypeScript hook through `run.sh`** (outbox on, relay 0 ms) | **31 ms** | **32 ms** |
| Diagnostic: the tail alone, no hook-shim upkeep block | 4.9 ms | 5.4 ms |
| Diagnostic: `/bin/dash -c :` | 1.1 ms | 1.2 ms |
| Diagnostic: (b) run by `/bin/dash` instead of `/bin/sh` | 2.8 ms | 3.1 ms |

Compiled sizes (release profile, nothing linked but `std`): arm64 **286 KB**, x86_64 **280 KB**, universal (`lipo`) **581 KB**. These are the floor; the real engine's size is measured in M2 and M11.

What the numbers say:

- **The Rust program costs 0.7 ms over the process floor.** Target "within 1 ms of `/usr/bin/true`" holds with room for the real work.
- **(b) is above 5 ms, and the reason is `/bin/sh` itself, not the tail or the binary.** On macOS `/bin/sh` is a small launcher that re-executes `/var/select/sh`, which is bash: two `exec`s and a bash start, 3.4 ms. `dash` does the same job in 1.1 ms. The hook-shim upkeep block adds about 0.5 ms, the `exec` into `nomo` about 1.7 ms. Today's TypeScript hook pays the same 3.4 ms inside its 31 ms.
- `run.sh` cannot pick a faster shell for itself: its `#!/bin/sh` line (and Devin's explicit `/bin/sh run.sh`) has already started bash before the first line runs, and `/bin/dash` is not on every Linux. The only ways under 3 ms end to end are a hook command line that starts the binary directly (Q1 option B, a Codex re-trust) or a `#!/bin/dash` line on macOS only, which needs a per-platform `run.sh`. Neither is worth it for 2.7 ms against today's 31 ms; the revised targets below keep Q1 option A.

### Targets

| What | Today | Target | Stretch |
| -- | -- | -- | -- |
| Status hook through `run.sh`, p50 | 29–32 ms (31 ms in M0) | **≤ 7 ms** (revised in M0, was ≤ 6 ms) | ≤ 6 ms |
| Status hook through `run.sh`, p90 | 33 ms (32 ms in M0) | **≤ 9 ms** (revised in M0, was ≤ 8 ms) | |
| Rust program alone (no `run.sh`), p50 | n/a (spike: 1.7 ms) | **≤ 3 ms** (within 1 ms of `/usr/bin/true`) | |
| Helper footprint after 4 h | 43 MB | **≤ 12 MB** | ≤ 8 MB |
| Helper RSS after 4 h | 174 MB | **≤ 25 MB** | ≤ 15 MB |
| Helper idle CPU | 0.0% | 0.0% | |
| Size of each compiled file | n/a (spike: 0.29 MB); M8 (30 Nov): arm64 4.63 MB, x86_64 5.17 MB | ≤ 6 MB arm64, ≤ 6.5 MB x86_64 (owner, 2 Dec, NOM-244: the growth since M8 is features, about 0.8 MiB of our own code across M9–M12, spread over about 16k functions; every behaviour-neutral cut is already in; regex behaviour kept) | ≤ 3.5 MB |

**File size, measured in M8 (30 Nov, release build, stripped).** With the activity scanner the engine was arm64 5.19 MB and x86_64 5.71 MB, over the old ≤ 5 MB per architecture. Two cuts that change no behaviour brought it to **arm64 4.63 MB, x86_64 5.17 MB** (`cargo bloat`: the bundled SQLite C code is the largest single item, ~0.88 MB of code):

- **SQLite compile options** (`engine/.cargo/config.toml`, `LIBSQLITE3_FLAGS`, −319 KB arm64): FTS3/FTS5, R-tree, dbstat, STAT4, soundex, column metadata and extension loading are compiled out. No query of ours uses any of them; JSON stays (`json_extract`/`json_object` in the Devin and Cursor lookups), and the read-only, `immutable=1` and copy-fallback opens are untouched. STAT4 can only change a query plan, never a result. Checked: `cargo test`, the activity and agent-database cases, and a fresh scan of the owner's data byte-identical to the build without the cuts.
- **Dependencies built for size** (`[profile.release.package."*"] opt-level = "z"`, −274 KB arm64): our crate, serde/serde_json, ruzstd and every crypto/TLS crate stay at `"s"`. A global `"z"` would have saved 847 KB but cost the activity scan +32% CPU, so it was not taken; this split showed no change in the hook bench or in the scan's CPU time.

Not taken: cutting Unicode from user `regex:` rules (−231 KB; would change D23 behaviour; the owner kept regex behaviour and set x86_64 to ≤ 6 MB instead), extra `SQLITE_OMIT_*` options (17 KB more, and SQLite warns they may not work with the amalgamation), `SQLITE_OMIT_AUTOINIT` (breaks rusqlite, which never calls `sqlite3_initialize`).

**Why the hook target moved (M0).** The do-nothing binary through the new `run.sh` tail is already 5.4–5.6 ms p50 and 6.0–6.2 ms p90, because macOS `/bin/sh` (bash behind a launcher) costs 3.4 ms before `run.sh`'s first line. The old ≤ 6 ms target left about 0.5 ms for the real work (read config, seal, write the record and the outbox file, check the helper's pidfile), which is too tight to be a pass/fail line. ≤ 7 ms p50 / ≤ 9 ms p90 leaves about 1.5 ms for that work and is still 4–5 times faster than today. The Rust-alone target is unchanged.

### Risks, in one line each (detail in section 9)

1. The checklist has 1,232 jobs. A port that misses a guard fails silently in the field. The behaviour suite and the replay test exist to catch this.
2. The sealed data must stay readable by the phone, byte for byte in places (key order, base64 flavour, integer formatting).
3. During an update, old TypeScript hooks and the new Rust helper run side by side. They must recognise each other or they evict each other in a loop.
4. macOS may show new permission prompts (Local Network, Automation, firewall) because the program asking is now `nomo`, not `bun`.
5. Compiled files in git grow the repository by about 5–6 MB per release. Codex `git` marketplaces clone the full history on add and on every upgrade (M0), so they pay it; Claude Code clones depth 1 and does not.

### Effort by phase (rough)

"Agent-days" means one Opus builder agent working a full day with review. Several milestones run in parallel, so calendar time is shorter.

| Phase | Milestones | Agent-days | Calendar (3–4 builders) |
| -- | -- | -- | -- |
| A. Decide and measure | M0 | 1–2 | 1–2 days |
| B. Write the behaviour suite against TypeScript | M1 | 7–10 | 3–4 days |
| C. Rust foundation | M2 | 3–4 | 2 days |
| D. Hooks and holds | M3, M4, M5 | 12–15 | 4–5 days |
| E. Helper | M6, M7, M8 | 15–19 | 5–6 days |
| F. Commands, OpenCode bridge, packaging | M9, M10, M11 | 10–13 | 4 days |
| G. Parity gate, replay, shadow run, owner dogfood | M12 | 4–6 | 5–7 days (3 of them dogfood) |
| H. Switch-over commit, upgrade test, PR | M13 | 1–2 | 1–2 days |
| **Total** | | **53–71** | **about 4–5 weeks** |

**Recommendation: this does not fit inside 2.5.4.** The outbox and token fixes are ready; the Rust engine is a month of work plus dogfood. Under the owner's all-or-nothing rule it should move whole to its own release (Q3).

---

## 2. Rules this plan follows

From the owner (not negotiable):

1. Complete rewrite in one release, one binary. The TypeScript engine is deleted in the same commit. No TypeScript fallback.
2. "Works nicely": one obvious place per job, honest names, easy to debug at 3 am, idiomatic Rust.
3. No risky workarounds for Codex hook trust.
4. Users notice nothing but speed and memory. Frozen: pairing, every file under `~/.config/cc-status/`, the wire protocol. Rollback to 2.5.3 keeps pairing.
5. The final PR is never merged by an agent.

Added by this plan:

6. **The suite comes first.** Every behaviour case passes against the TypeScript engine before the Rust equivalent is written.
7. **Port the behaviour, not the bugs list.** Where today's behaviour looks wrong, the Rust engine still copies it, unless it is listed in section 5.6 ("Deliberate differences") and the owner approved it.
8. **No argv sniffing for tests.** Today `lanRunningUnderTest()` turns features off when any argument is `test` or ends in `.test.ts` (`src/core/lan-wire.ts:175`). Rust has explicit, documented test switches instead (section 6.3).

---

## 3. Architecture

### 3.1 One binary, dispatched by the frozen entry names

The first argument is the entry name. The names are the ones that already exist as `dist/<name>.mjs` and in the `hook-shim.sh` whitelist (`plugin/scripts/hook-shim.sh:44`). They are already the stable public interface, so nothing is renamed.

```
nomo cc-status                      Claude status hook (JSON on stdin)
nomo cc-permission [on|off|status]  Claude approval hold; with an argument, the approvals switch
nomo codex-status                   Codex status hook
nomo codex-permission [on|off|status]
nomo codex-notify [-- prog args…] <json>   Codex notify backstop (payload is the last argument)
nomo cursor-status                  Cursor hook
nomo antigravity-status <Event>     Antigravity status hook
nomo antigravity-approve            Antigravity approval hold
nomo devin-status [--via=devin-plugin]
nomo devin-approve
nomo cc-watchdog [--sweep-once]     the background helper
nomo pair [--show-code] | pair wait [--timeout s] | pair wire-notify [root]
nomo unpair | reset | status-cmd [agent] [--plain]
nomo opencode-update [--global] [--dry-run]
nomo opencode-bridge                long-lived child of the OpenCode plugin (section 3.9)
nomo --version | --check
```

- `main.rs` holds one `match` on that name and nothing else. No argument-parsing crate: a dozen arms and a handful of flags do not need one, and it keeps start-up small.
- **The helper's entry must stay `cc-watchdog`.** Older hooks decide whether a pid is our helper by checking that its `ps` command line contains the text `cc-watchdog` (`src/core/shared.ts:1890`). With `nomo cc-watchdog` that stays true. Any other name starts an eviction loop (risk 3).
- Unknown entry: exit 0 in silence (the hook contract). `--check` prints usage and exits 0, as each entry does today.

### 3.2 Crate layout, mapped to today's files

One crate, `engine/` at the repository root (`engine/Cargo.toml`). One crate is enough: a workspace would add ceremony with no second consumer.

| Rust module (`engine/src/…`) | Job | Today's TypeScript |
| -- | -- | -- |
| `main.rs`, `cli.rs` | argv dispatch, the entry table | 16 files in `src/entries/` (each one a 20–40 line `main`) |
| `base/paths.rs` | `CC_DIR`, every file path, env overrides | `core/shared.ts` (paths) |
| `base/fsx.rs` | atomic write (temp + rename, mode), read prefix/suffix by bytes | `shared.ts` `atomicWrite`, `readSuffix` |
| `base/config.rs` | `config.json` parse/write, pending vs completed | `shared.ts` `parseConfig`, `loadConfig`, `parsePendingConfig` |
| `base/json.rs` | ordered JSON maps, "omit when absent", patch-in-place helpers | JS object spread semantics, everywhere |
| `base/jsstr.rs` | JavaScript string rules: UTF-16 length and slice, code-point caps, JS `trim` | `.length`, `.slice`, `Array.from` uses, everywhere |
| `base/trace.rs` | `session-trace.log`, `permission-trace.log`, 256 KB cap | `shared.ts` `traceSession`, `permission.ts:749` |
| `base/version.rs` | `PLUGIN_VERSION`, numeric version compare, build stamp | `shared.ts` `versionCore`, `watchdogVersionOutranks` |
| `base/tier.rs` | free-mode marker, gone strikes, `no-hold`, `no-outbox` | `shared.ts:199-302`, `:2522-2549` |
| `base/procs.rs` (+ `procs/macos.rs`, `procs/linux.rs`) | one process: argv, parent, tty, start time, cwd, open files; liveness | `ps`/`lsof` calls in `shared.ts:2578-2602`, `adapter.ts:1193-1667`, `lan-frames.ts:388` |
| `crypto/` (`blob.rs`, `kdf.rs`, `pairing.rs`, `b64.rs`) | AES-256-GCM blobs, HKDF, PBKDF2, ECDH P-256, base64 flavours | `core/crypto.ts`, `core/pair-code.ts` |
| `wire/envelope.rs`, `wire/blob.rs` | envelope JSON, blob plaintext in frozen key order, fit to 3,008 chars | `hook.ts` `buildEnvelope`, `buildBlob`; `shared.ts:298-449` |
| `wire/relay.rs` | the one HTTP client: headers, timeouts, status classes, tier marker | every `fetch` call; `outbox.ts:273`, `cc-watchdog.ts:1036-1134` |
| `session/record.rs` | session record read/write/patch | `hook.ts` `trackSessionAt`, `shared.ts:2131-2310` |
| `session/marker.rs` | `.hold`, `.interrupt`, `.devin-allow`, reply inbox and receipt files | `shared.ts:2198-2408`, `antigravity-inbox.ts` |
| `session/state.rs` | display-state machine for LAN v2 | `core/session-state.ts` |
| `session/folder.rs` | `folderKey`, git dir, branch | `shared.ts:909-1065` |
| `agents/mod.rs` | `Agent` enum and the `AgentAdapter` trait (six implementations) | `core/adapter.ts` `AgentAdapter`, `adapterFor` |
| `agents/claude.rs` | titles, model, interrupt marker, headless/desktop/daemon detection | `adapter.ts` (Claude parts) |
| `agents/codex/` (`rollout.rs`, `plan_picker.rs`, `discover.rs`, `locate.rs`, `ghost.rs`) | Codex rollouts, turn state, discovery, TUI locate | `adapter.ts` (Codex parts) |
| `agents/cursor.rs` | Cursor hook pipeline, owner pid, ignore markers | `core/cursor.ts`, `adapter.ts:2584-2705` |
| `agents/antigravity/` (`hook.rs`, `approval.rs`, `inbox.rs`) | Antigravity status, approval, phone replies | `core/antigravity*.ts` |
| `agents/devin/` (`hook.rs`, `approval.rs`) | Devin status, approval, grants | `core/devin*.ts` |
| `hook/` (`run.rs`, `plan.rs`, `guards.rs`, `interrupt.rs`, `stash.rs`) | the Claude/Codex status pipeline | `core/hook.ts` |
| `hook/notify.rs`, `hook/notify_wire.rs` | Codex notify backstop; `config.toml` notify line | `entries/codex-notify.ts`, `core/notify-wire.ts` |
| `hold/` (`run.rs`, `card.rs`, `diff.rs`, `questions.rs`, `grant.rs`, `poll.rs`, `emit.rs`, `loopback.rs`, `local_answer.rs`, `codex_policy.rs`, `approvals.rs`) | the blocking approval hold | `core/permission.ts`, `core/decision-poll.ts` |
| `outbox/` (`frame.rs`, `route.rs`, `deliver.rs`, `planner.rs`, `courier.rs`, `locks.rs`) | outbox, courier, session locks | `core/outbox.ts`, `core/courier.ts`, `core/session-lock.ts` |
| `helper/run.rs`, `helper/ownership.rs` | lifecycle, pidfile, idle exit, signals | `cc-watchdog.ts:4502-4868` |
| `helper/sweep.rs` | one pass, in the fixed order | `cc-watchdog.ts:3852-4115` |
| `helper/nets/` (one file per net: `pending_done`, `pending_update`, `reseal`, `retire`, `idle_reap`, `interrupt`, `pending_approval`, `plan_picker`, `provisional`, `title_repair`, `heartbeat`, `hold_prune`, `antigravity_settle`) | each corrective and re-send net | `cc-watchdog.ts:464-3838` |
| `helper/discover.rs`, `helper/commands.rs`, `helper/post.rs`, `helper/pairing_heal.rs` | live-session discovery, phone commands, watchdog-role posting, pending-pairing self-heal | `cc-watchdog.ts:1036-2060`, `:4599-4620` |
| `lan/` (`listener.rs`, `ops.rs`, `frames.rs`, `answers.rs`, `hint.rs`, `wire.rs`) | LAN listener, frame store, answer store, sealed host hint | `core/lan-listener.ts`, `lan-frames.ts`, `lan-wire.ts` |
| `codex_bridge/` (`transport.rs`, `client.rs`, `bridge.rs`, `remote_input.rs`, `supervisor.rs`, `shape.rs`) | Codex app-server over `codex app-server proxy`, question relay | `core/codex-proxy-transport.ts`, `codex-app-server-client.ts`, `codex-remote-input*.ts`, `codex-user-input-shape.ts`, `cc-watchdog.ts:4189-4330` |
| `activity/` (`state.rs`, `scan.rs`, `claude.rs`, `codex.rs`, `opencode.rs`, `devin.rs`, `antigravity.rs`, `sqlite.rs`, `upload.rs`) | token and activity scanner | `core/activity*.ts`, SQLite helpers in `adapter.ts:2609-2924` |
| `presence.rs` | presence ping | `core/presence.ts` |
| `focus.rs` | "Open on Mac" | `core/terminal-focus.ts` |
| `commands/` (`pair.rs`, `pair_page.rs`, `pair_code.rs`, `wordlist.rs`, `qr.rs`, `unpair.rs`, `reset.rs`, `status.rs`, `opencode_update.rs`) | the user commands | `entries/pair.ts`, `unpair.ts`, `reset.ts`, `status-cmd.ts`, `opencode-update.ts`, `core/pair-*.ts`, `qr/` |
| `opencode_bridge.rs` | serves the OpenCode plugin over stdio | replaces the core code inlined into `dist/opencode.js` |

Rules for builders:

- **A hook never loads what it does not use.** The status hook's normal path (read stdin, plan, seal, write record, write outbox file, exit) builds no HTTP client, starts no async runtime, compiles no regular expression it does not need. This is what makes the 1 ms budget possible.
- **Adapter logic lives in `agents/`,** not as `if agent == codex` branches in `hook/` or `helper/`. Same rule as today (`project_plugin_adapter_layout`).
- **Every JSON written to disk or sealed goes through `base/json.rs`.** No `#[derive(Serialize)]` on a struct with `Option` fields unless every one has `skip_serializing_if`. A `null` where the server expects absence is a 400 (`server/src/cc.ts:181`).

### 3.3 Async runtime: Tokio, single-threaded, helper and holds only

- **Choice: `tokio` with the current-thread runtime** (`rt`, `net`, `time`, `process`, `signal`, `io-util`, `fs` off).
- **Why Tokio:** the helper is many small I/O jobs at once (5 s sweep, outbox watcher, uploads on a warm connection, LAN requests, the Codex bridge child, timers). That is what an async runtime is for, and Tokio is the ordinary choice with the best library support.
- **Why single-threaded:** the TypeScript helper is single-threaded, and its correctness depends on it. Examples: "the courier owns this session" is an in-memory check with no lock (`cc-watchdog.ts:2967`); command dedupe is check-then-insert with no `await` between (`cc-watchdog.ts:1536-1606`). One thread keeps those rules true without adding locks. It also keeps memory low.
- **Where it is not used:** the status hooks are plain synchronous code. Only when a hook must upload directly (no helper, kill switch, stuck outbox) does it build a small runtime for that one request.
- Blocking work in the helper (SQLite reads, the activity scan, `osascript`) runs on `spawn_blocking` so the sweep is never held up.

### 3.4 Crate choices

| Need | Crate | Why this one |
| -- | -- | -- |
| HTTP client | `reqwest` (no default features; `rustls-tls-webpki-roots` only) | The standard client. HTTP/1.1 keep-alive gives the courier its warm connection; HTTP/2 was dropped in M2 (about 265 KB of binary for a few small POSTs a minute; owner decision, NOM-227), and request bodies are the exact JSON text the engine built, so no `json` feature. Bundled Mozilla roots match what Bun does today (it does not read the system keychain either). Honours `HTTPS_PROXY` like Bun's `fetch`. |
| TLS | `rustls` with the `aws-lc-rs` provider and `prefer-post-quantum` (via reqwest; `ring` until 2.5.6) | No OpenSSL to cross-compile or link. aws-lc-rs has the hybrid post-quantum `X25519MLKEM768` key exchange, which `ring` lacks (NOM-300). |
| LAN server | `hyper` 1 + `hyper-util` (already pulled in by reqwest) | The listener is one route, `POST /v1/lan`, plain HTTP. A web framework would be more code than the handler. |
| WebSocket to Codex | hand-written framing (M7, `codex_bridge/transport.rs`) over the child's stdio, with `sha1` for the accept key | Today's transport is a hand-written WebSocket client over `codex app-server proxy` stdin/stdout (`codex-proxy-transport.ts`). M7 ported it as hand-written framing instead of `tungstenite`, because the exact handshake bytes, caps (1 MiB / 16 KiB) and error texts the supervisor matches need our own code. Fuzzed (`codex_ws_frames`, `codex_jsonrpc`). |
| AES-256-GCM | `aes-gcm` (RustCrypto) | 12-byte IV, 16-byte tag, no AAD: exactly today's layout. |
| HKDF / SHA-256 / SHA-1 / PBKDF2 | `hkdf`, `sha2`, `sha1`, `pbkdf2` (RustCrypto) | Same algorithms as WebCrypto and `node:crypto` today. SHA-1 is only for lock names, activity ids and the WebSocket accept key. |
| ECDH P-256 | `p256` (RustCrypto, `ecdh` + `pkcs8`) | The pending pairing stores the private key on disk as PKCS#8 (`pcEphPrivB64`), and a pairing started by the TypeScript `pair` may be completed by the Rust helper. `ring` cannot import or export an ECDH private key, so it is ruled out. |
| Randomness | `getrandom` | OS randomness, as `crypto.getRandomValues` today. |
| Base64 | `base64` | Explicit engines per field: standard padded for sealed blobs, URL-safe unpadded for config and QR, lenient decode where JS `atob` is lenient today. |
| JSON | `serde_json` with `preserve_order` | Key order is a contract (section 5.3). `preserve_order` keeps insertion order like a JS object. |
| SQLite | `rusqlite` with `bundled` | Today there are two ways (Bun/Node's built-in module in `activity.ts:383`, the `sqlite3` command line in `adapter.ts:2647`). Rust has one. `bundled` avoids depending on a system library on Linux. Opened read-only, with today's WAL rules (copy `db` + `-wal`, `immutable=1` only when no WAL). |
| zstd (Codex `.jsonl.zst`) | `ruzstd` (decoder only, pure Rust) | Read-only use; no C library. |
| Time zones | `jiff` (system tz database) | Day buckets use the IANA zone pinned in `activity-days.json`. `jiff` reads the OS database, so no 1 MB table in the binary. |
| File watching | `kqueue` (macOS), `notify` (Linux, Windows) | `base/watch.rs`: on macOS one kqueue watch on the folder (plus one per file for CC's in-place `~/.claude/sessions/<pid>.json`), opened `O_NOFOLLOW`/`O_EVTONLY` and refused unless it is our own directory; inotify on Linux; `ReadDirectoryChangesW` on Windows (NOM-343), refused for a link or junction (`fsx::dir_id`), with the parent folder watched too only to see the folder itself go (Windows reports nothing about a watched folder's own deletion). The watch only rings: the reader re-reads the folder with its own guards. Replaces `fs.watch` on `outbox/` and `sessions/`. The 5 s sweep stays as the safety net, as today. Not FSEvents: linking it made dyld load CoreFoundation and ~700 libraries at every hook start, +1.25 ms per hook (NOM-244); `tests/startup_libraries.rs` keeps it out. |
| Regular expressions | `regex`; `fancy-regex` only for user-written Antigravity `regex:` rules | Our own patterns are simple; the few that use look-ahead or back-references today are rewritten by hand (listed in the checklist: AG rows for Cursor owner detection, Devin lifecycle). User rules are JavaScript syntax, so they need the closer dialect. |
| Process info | `libproc` on macOS (parent, tty, start time, cwd, open files), plus `libc` for the ONE audited `sysctl(KERN_PROCARGS2)` call that reads argv (section 3.8); `/proc` on Linux | Replaces `ps` and `lsof` child processes. One `ps -p` costs about 1.4 ms and the full table 36 ms; the hook cannot afford either. |
| Signals, setsid | `libc` (via Tokio where async) | Detach the helper, handle SIGTERM/SIGINT/SIGHUP. |

Not used, on purpose: `clap` (section 3.1), `anyhow` in library code (errors are small enums; hooks swallow them at one place), `chrono`, `sysinfo` on macOS and Linux (heavy, slow start; Windows uses it for process facts only, section 3.8), `openssl`, `prost` (the Antigravity protobuf reader is a 60-line varint walk today and stays one).

Release profile: `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`. `panic = "abort"` plus a panic hook that writes one trace line and exits 0 keeps the "hooks never fail loudly" contract.

### 3.5 Hook pipeline (per agent)

Same order of side effects as today. The order is the contract; the checklist rows HK-01…153 and the AG rows for Cursor, Devin and Antigravity carry every guard.

1. Read stdin to the end. Bad JSON: exit 0, silent.
2. Stand down if another host is calling (Cursor and Devin run Claude-shaped hooks).
3. Write the liveness stamp `last-hook-<agent>`. Codex: repair the notify line.
4. No completed pairing: stash the event if a pairing is pending; exit 0.
5. Phone interrupt: print the exact line and continue (Claude, Devin); Antigravity prints its answer line first of all.
6. Session-creation guards, in today's order (companion broker, `/clear` retire, fork alias, child ghost, adapter suppression, headless, desktop, clear-untitled).
7. Plan the op (`start`/`update`/`done`/`end`, prio, status), build and seal the blob, build the envelope with a rising `ts`.
8. Write the session record **before** anything is sent.
9. `ensure_helper()`: read `watchdog.pid`, check the pid is alive and is ours, compare version and build; spawn `nomo cc-watchdog` (detached, own session, stdio closed) when needed. No child process is used for the check.
10. Hand the frame to the outbox, or upload directly when the outbox rules say so.
11. Exit 0. stdout carries nothing except the interrupt or decision line.

### 3.6 Approval holds

`hold/run.rs` is one state machine used by five callers: Claude, Codex, Devin, Antigravity entries, and the OpenCode bridge. It keeps today's structure: gates → card → `POST /v1/cc/decision` → poll `GET /v1/cc/decision/:id` (3 s + jitter, adaptive timeout) with the LAN loopback poller racing it → one decision line on stdout, or nothing.

- It runs on a current-thread Tokio runtime (two timers and two sockets at once).
- Fail-open is absolute: any error, timeout, signal or panic exits 0 with empty stdout.
- Large stdout lines (an `ExitPlanMode` echo) are written and flushed fully before exit.

### 3.7 The helper (`nomo cc-watchdog`)

`helper/run.rs` mirrors `run()` step for step (start-up order, loop order and exit triggers are in the checklist under "run() lifecycle and process contract" and in `docs/rust-engine-facts.md`, "Sweep order"):

- Start: claim the pidfile → Codex bridge supervisor → LAN listener → courier → Antigravity settle tick (10 s) → activity loop (hourly) → presence loop (60 s or on change).
- Loop, every 5 s: ownership check → load config → courier scan → bridge sync → LAN sync → provisional reconcile → discovery → **sweep** → drain commands → gone-strike gate → unpaired handling → idle exit after 30 minutes.
- The sweep visits each record and runs the nets **in the fixed order** (plan verification → pending done → retire → idle provisional → resolved plan picker → interrupt → pending approval → idle reap → title repair → reseal → pending update → heartbeat). The order is the guardrail; `helper/sweep.rs` is the only place it is written.
- Every exit is code 0 with no output.
- In-memory state that is module-global today (back-off clock, heartbeat throttles, nonce sets, command buffer) lives in one `HelperState` struct owned by the run loop. No statics.
- `--sweep-once`: load config, run one loop iteration, drain the courier, exit. It is a test seam and a 3 am debugging tool. The TypeScript helper gains the same flag in M1 so the suite can drive both.

### 3.8 Discovery and process facts without `ps`

`base/procs.rs` exposes one function, `process(pid) -> Option<Proc>` with `{pid, ppid, args (argv joined by single spaces, as `ps -o args=` prints it), tty, started_at, cwd, open_files}` and `all_processes()`.

- macOS: `sysctl(KERN_PROC_PID)` and `proc_pidinfo` through `libproc` for parent, tty, start time, uid, cwd and open files. argv comes from `sysctl(KERN_PROCARGS2)` in `base/procs/macos_argv.rs`, **the engine's only `unsafe`** (owner decision, NOM-227; RUST-STYLE section 4): one isolated, audited, Miri-checked and fuzzed module, one private function with one FFI call, nowhere else. No vetted crate offers it (`libproc` has no argv call, the `sysctl` crate cannot address the pid-suffixed name, `sysinfo` drops empty arguments and reads environment strings as argv). The buffer is exactly `kern.argmax + 4` (a shorter one makes XNU return the TAIL of the area, a longer one is EINVAL); only `argc` strings are taken, the environment is never read. The kernel answers only for our own effective uid: another user's process or a zombie has no command line (D10), and there is no `/bin/ps` fallback.
- The cheap facts (`Proc`: pid, ppid, tty, start, real and effective uid, zombie) are one kernel call per process; the command line, cwd and open files are separate calls a caller makes only when it needs them.
- Linux: `/proc/<pid>/{cmdline,stat,cwd,fd}`.
- Windows (NOM-321 part A): `sysinfo` (`system` feature only, a Windows-only dependency) for alive, start time, owner (same SID as us or not) and the command line (`CommandLineToArgvW` arguments joined by single spaces), one pid per call, refreshing only the fields read; its FFI stays inside the crate, so ours stays `deny(unsafe_code)`. Since NOM-374 (owner decision 2026-12-11, the third audited `unsafe`, RUST-STYLE section 4) one pid is read directly in `base/procs/windows_direct.rs` (one open, no table snapshot) and the command line is split by our own port of `CommandLineToArgvW`'s rules (`base/procs/windows_cmdline.rs`, so shell32 never loads); sysinfo keeps the whole-table reads. A process we may not read (another user's, elevated, protected) is alive with unknown facts, never dead. `terminate` is a hard stop (`taskkill /F`), only a fallback after a grace period. Part B adds the parent chain (with the parent's start time: Windows keeps a dead parent's pid on the child), the process list and the working directory.
- The helper's Codex discovery runs every sweep, and its matcher requires a controlling terminal, so it reads argv only for processes that have one (`terminal_command_lines`: `proc_pidinfo(PROC_PIDTBSDINFO)` on macOS, `stat` on Linux, before any argv read). Measured on the owner's Mac (NOM-246): 44 of ~1,190 processes, a scan of ~0.8 ms instead of ~14.6 ms. Liveness (`alive`) is the `kill(pid, 0)` probe itself, not a `KERN_PROC_PID` read (~0.6 µs vs ~14 µs per record per sweep).
- Session records are parsed once per file version, not once per read (`base/parsed_files.rs`, NOM-246): reconcile, the sweep and the Antigravity settle tick share one cache in `HelperState`, presence keeps its own. Each use re-`lstat`s the file and compares (dev, inode, size, mtime ns, ctime ns), taken from the open fd before and after the read; any difference or `stat` error is a fresh read, and a version younger than 2 s is never kept (coarse file clocks). Pruned to each listing. Measured at 200 idle records: 0.375% → 0.112% CPU (18.8 → 5.6 ms per sweep).
- Every matcher (headless, daemon ring, desktop, Codex TUI, Cursor owner, watchdog identity) runs on the same joined string as today, so the patterns port unchanged.
- M2 includes a check that, for every process on the owner's Mac, the kernel facts equal `ps` and, for every process of our own uid, the kernel argv string equals `ps -o args=` (UTF-8 locale; non-ASCII arguments per D9).
- `lstart` parsing (`Date.parse` of a locale string) goes away: the start time comes from the kernel in seconds. Tolerances that exist today (5 s) stay.

### 3.9 The OpenCode plugin talks to the engine through a bridge

Today `dist/opencode.js` inlines `core/hook`, `core/shared`, `core/permission`, `core/crypto` and `core/antigravity-inbox` (247 KB). If it kept them, the TypeScript engine would not be deleted, and every job would have two homes.

**Design:** the plugin starts one child, `nomo opencode-bridge`, and talks JSON lines over its stdin/stdout. The plugin keeps what needs OpenCode's in-process objects: event parsing and translation (`v2.ts`), the session reducer and prompt registry (`state.ts`), the send chain, the reply transport (`client._client.post`, `ctx.permission.reply`), `ctx.session.prompt/interrupt`, and the `lsof` window watcher. Everything else is asked of the bridge. As built in M10 (`engine/src/opencode_bridge/proto.rs` is the one written copy of the protocol; `src/opencode/bridge.ts` the plugin's side):

| Request (plugin → bridge) | Reply | Replaces |
| -- | -- | -- |
| `hello {id, proto, pid, ppid, version, controls?}` | `{id, proto, paired, machine?, version}`, or `{id, error:"proto", supported}` and exit | `loadConfig`, `PLUGIN_VERSION`; `controls` (2.x only) turns on the reply/interrupt watch and the idle guard |
| `send {id, dir?, frame, extra?}` | `{id, delivered, sealed}` | `folderIdentity`, `buildEnvelope`, `trackSession`, `postFullText`, `postOcEvent`, `markDoneDelivered`, liveness stamp, `ensureWatchdog`, `readReceipts` |
| `hold {id, requestId, input, detail?, grant?, cardExtra?}` | `{id, line, granted, delegated}` when the hold ends | `runPermissionHook` in-process |
| `cancel {requestId}` | — | abort a running hold (it withdraws its card, `line: null`) |
| `resolve {id, requestId}` | `{id, ok}` | `POST /v1/cc/decision/resolve` |
| `receipt {id, sessionId, mid, state}` | `{id, ok}` | `writeReceipt` (`d` or `x`) |
| `take {id, sessionId}` | `{id, interrupt, replies: [{mid, text}]}` | `takeReplies` and the `.oc-interrupt` unlink, now only for a session an instance claimed |
| `trace {event}` | — | `ocTrace` (a flat object of scalars) |

| Event (bridge → plugin) | Meaning | Replaces |
| -- | -- | -- |
| `pending {sessionId}` | the phone left a reply or an interrupt for one of this server's sessions (its record: agent `opencode`, `pid` = the server's); NOTHING is taken yet | the 1 s `SESSIONS_DIR` poll |
| `helper {ok}` | the idle guard's verdict changed (informational; the guard itself runs in the bridge) | the 15 s idle guard |

- **One bridge per OpenCode server, shared by its plugin instances.** OpenCode 2.x's background service hosts every directory with one plugin instance each in one process; they share the module and so the child. `hello` therefore says who the SERVER is (its pid is the record's `pid`, its ppid the record's `origin.ppid`), not a directory; each `send` names its instance's directory (`dir`), whose folder identity the bridge resolves once and caches (64 directories). Events are offered to each instance until one owns the session. (Changed in M10: the first draft had `hello {cwd}` and a separate `folder {dir}` request, which cannot serve two directories on one bridge; `folder` was folded into `send`.)
- **Answers come in order, work runs concurrently.** Sends and receipts are served in arrival order on the bridge's one loop (so a receipt is on disk before the frame that republishes it is sealed); a send's POST, a resolve and every hold run beside it, so a slow relay never holds up a hold. Holds run `hold::run::run_hold` on their own threads under the plugin's request id (the plugin mints it, to `resolve` the card later), at most 64 at once.
- **Protocol version.** A plugin stays in OpenCode's memory for the server's life while the binary on disk can be updated (or downgraded) under it, so `hello` names the protocol the plugin speaks (`proto`, 1 today). The bridge serves every version it lists (`PROTOCOLS` in `proto.rs`; a newer bridge keeps the older ones) and answers in the plugin's (`proto` echoed). Any other, or none, is answered `{id, error:"proto", supported:[…]}`, traced once (`oc-proto` in `permission-trace.log`), and the bridge exits. The plugin likewise refuses an answer in another protocol (and traces it through that bridge). Either way the plugin fails open for good: no Nomo for that OpenCode until it restarts (no respawn, every instance inert), and OpenCode's own prompts keep working. Every later request assumes the hello's protocol. (Added at review, M10; BS-AG-708 pins both directions.)
- **Signals.** SIGTERM, SIGINT and SIGHUP are handled for the bridge's whole life (once a hold has run, tokio's registry owns them, so leaving them to their default actions would make the bridge ignore them). On one, every running hold ends fail-open — no answer is written, so no reply is posted and OpenCode's own prompt stays — its card is withdrawn (`/v1/cc/decision/resolve`, all at once, 3 s cap, as a signalled hook hold does, NOM-234), and the bridge exits 0 (BS-AG-709).
- **Typed and bounded.** Every line is parsed into a typed request (1 MiB per line either way, in UTF-8 bytes on both sides: the plugin never writes a longer one, and a longer one that carries an `id` before the cut is answered `bad-request`, NOM-259; closed op, status, prio, control and receipt sets; a v4-shaped request id; `extra` and `cardExtra` as typed key sets; a trace event as at most 32 scalars). A malformed request with an `id` is answered `{id, error:"bad-request"}`, one without is dropped. Fuzzed (`opencode_bridge`).
- **The claim rule (NOM-257, NOM-258).** Nothing the phone left leaves the disk until a plugin instance has claimed its session. The bridge announces `pending` each second for every session whose record is this server's (on disk, so a restarted bridge knows idle sessions too); the instance that owns the session answers `take`, and only then does the bridge consume (the interrupt flag first, so nothing re-fires; a stale or unsupported one is traced and dropped) and hand everything over in the answer. An announcement nobody claims leaves the files where the helper put them.
- **Failure.** If the bridge dies, the plugin restarts it once per event and on a timer of its own (1 s after the death, doubling to 60 s while it keeps dying; NOM-257: an idle session sends no events, and its phone commands wait on a live bridge); running holds fail open (no reply is posted, OpenCode's own prompt stays). A non-hold request unanswered for 15 s means a wedged bridge: the plugin kills it and fails the call open. Stdin EOF ends the bridge after its in-flight sends and resolves (at most 10 s); running holds are abandoned and their markers pruned by the helper.
- **Launch.** The plugin is in-process JavaScript, so it starts its root's engine itself, with no shell in between (NOM-245): `<root>/bin/nomo-<platform> opencode-bridge`, the platform picked by `run.sh`'s rule (`/System/Library/CoreServices` → `nomo-darwin`; Linux `/proc/sys/kernel/arch` → `nomo-linux-<arch>`). A root with no runnable binary (missing or not executable: an older layout), or `NOMO_ENGINE=ts` (the TypeScript twin `src/entries/opencode-bridge.ts`, until M13), uses `<root>/scripts/run.sh <root>/dist/opencode-bridge.mjs`, which runs whichever engine that tree has (BS-AG-710, -711). `NOMO_TEST_OPENCODE_BRIDGE=<binary>` (test seam; an absolute path only) runs `<binary> opencode-bridge` instead. The bridge does not leave the plugin's process group (it ends with its stdin), and its argv never contains `cc-watchdog`, so it is never mistaken for the helper.
- The bridge is one small process per OpenCode server (target under 5 MB; measured in M10, see the PR).
- The bundle that stays in OpenCode carries no engine: BS-AG-702 fails if `dist/opencode.js` ever contains `crypto.subtle`, `fetch(`, a relay route or the pairing key again (247 KB before M10, 50 KB after).

This is the one part of the plan that is a redesign, not a port. It gets its own milestone (M10) and its own cases.

### 3.10 What stays shell

| File | Change |
| -- | -- |
| `plugin/scripts/run.sh` | Keeps the hook-shim upkeep block unchanged. The runtime-resolution half (lines 164–283: PATH probe, fixed candidates, `runtime` cache, login-shell probe, Bun flags) is deleted. New tail: turn `$1` into an entry name, pick the binary, `exec` it (section 4.1). |
| `plugin/scripts/hook-shim.sh` | Unchanged under Q1 option A (rev stays 4). |
| `plugin/scripts/antigravity-hook.sh`, `antigravity-approve.sh` | Unchanged: they call `run.sh` beside them. |
| `plugin/scripts/notify-chain.sh` | Unchanged (legacy path for configs written by ≤ 1.7.8). |
| Installers and skills | Unchanged under Q1 option A. |

---

## 4. Launching, packaging, platforms, signing

### 4.1 How hooks reach the binary

Every launch today has the same shape: **`<root>/scripts/run.sh <root>/dist/<entry>.mjs [args]`**. That string, or a fallback to `hook-shim.sh <entry>`, is held in places a release cannot rewrite:

| Holder | Who can change it | Version-pinned? |
| -- | -- | -- |
| Claude `hooks.json` (14 events) | ships in the plugin | resolved per session |
| Codex `codex-hooks.json` (10 events) | ships in the plugin, **but each line is trust-gated** | resolved once by a daemon that lives for days |
| Codex `notify` in `~/.codex/config.toml` | written at pairing; names `hook-shim.sh codex-notify` | stable path |
| Installed `hook-shim.sh` (rev ≤ 4) in `~/.config/cc-status/` | only a newer `run.sh` that actually runs | checks `-x scripts/run.sh` **and** `-f dist/<entry>.mjs` |
| Cursor `~/.cursor/hooks.json` | only `cursor-install.mjs` re-run | absolute path into `~/.nomo/plugin` |
| Devin `~/.config/devin/config.json`, root `hooks.json` | only `devin-install.mjs` re-run / plugin update | absolute or run-time |
| Antigravity `~/.gemini/config/hooks.json` → wrappers | wrappers ship in the plugin | absolute path to the wrappers |
| Skills and slash commands (Claude, Codex, Cursor, Devin, Antigravity, OpenCode) | some ship in the plugin, some are copies in user config | mixed |
| `nomo-ai` on npm (older copies, global installs) | the user | runs `run.sh dist/<entry>.mjs` and `node dist/opencode-update.mjs` |
| Antigravity and Devin auto-approval of Nomo's own status command | compared **byte for byte** with `'<root>/scripts/run.sh' '<root>/dist/status-cmd.mjs' …` | — |

Consequence: **in the first Rust release, `scripts/run.sh` must exist and `dist/<entry>.mjs` must exist for every entry, whatever else we choose.** A Codex-only user whose daemon holds a stale plugin path falls through to the installed rev-4 shim, which refuses a plugin folder without `dist/<entry>.mjs`. Without those files that user's hooks die silently until the daemon restarts, which is the eight-day-outage class from `reference_plugin_version_pinned_paths`.

So the design (option B, owner-approved 30 Nov in NOM-245, "just make sure it works nicely") is: **hook lines start the binary directly, and every older path still lands on it.**

**The platform pick.** One rule, written the same way everywhere a hook line, wrapper or shim picks the binary. It uses shell built-ins only, so it costs no fork:

```sh
if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null
```

- macOS: the universal `nomo-darwin`.
- Linux: `/proc/sys/kernel/arch` holds exactly what `uname -m` prints (`x86_64`, `aarch64`), so the file name needs no mapping. The file exists from Linux 6.1 (Dec 2022).
- On an older kernel, `read` fails and the name stays `nomo-linux-`, which never exists. The line then takes its `run.sh` clause, which forks `uname -m` once (today's cost, about 0.5 ms). It never goes silent.
- Rejected:
  - a `bin/nomo` link made at first run: writing into the plugin folder changes Codex's content hash (trust) and persists a version-pinned path;
  - per-platform manifests: every host takes one manifest per plugin;
  - `$HOSTTYPE`: bash only, and Debian's `/bin/sh` is dash.

**The new hook line** (Claude, 14 events; Codex, 10 events, with `${PLUGIN_ROOT}`) is today's line with one clause in front:

```sh
NOMOR="${CLAUDE_PLUGIN_ROOT}"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; <platform pick>; [ -n "$NOMOR" ] && [ -x "$NOMOR/bin/$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok$NOMOR/bin/$NOMOB" -nt "$NOMOR/bin/$NOMOB" ] && exec "$NOMOR/bin/$NOMOB" cc-status; [ -n "$NOMOR" ] && [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/cc-status.mjs"; [ -x "$NOMOS" ] && exec "$NOMOS" cc-status; exit 0
```

**Ask before exec (NOM-250).** `exec` cannot fail softly. A binary that is there and executable but cannot start (an interrupted write, another machine's build, a proxy's error page saved in its place) exits 126 with an error on stderr on every event, and a text file is run as a shell script (ENOEXEC) and exits 2, which blocks a PreToolUse hook. So the direct clause runs only while the stamp `~/.config/cc-status/engine-ok<root>/bin/<name>` is newer than the binary: one `-nt` test, no fork. Otherwise the line takes its `run.sh` clause, and `run.sh` asks `--version` first: a version writes the stamp and execs, anything else is the no-engine answer (a hook exits 0 in silence). A replaced binary is newer than its stamp and is asked again. The stamp lives in the state folder, never in the plugin folder (Codex's content hash, as for the rejected `bin/nomo` link above). The shim, the Devin plugin lines and the Cursor/Devin installer lines carry the same test (shim rev 7). Since the first launch of a new binary passes through `run.sh`, its shim upkeep asks `--dev-build` before an install, the engine's rule for a developer's build.

The `run.sh` clause keeps the old path spelling on purpose. Every substring marker that looks for `cc-status.mjs`, `codex-status.mjs`, `cursor-status.mjs` or `devin-status.mjs` (in `status-cmd`, `nomo-ai` and the installers) keeps matching both the old and the new lines without a change.

**Every holder in the table above:**

| Holder | After this release | Why it keeps working |
| -- | -- | -- |
| Claude `hooks.json` | new line | binary → `run.sh` (no binary for this system) → shim |
| Codex `codex-hooks.json`, live daemon | new line | same |
| Codex daemon holding an OLD line and a deleted root | old line, unchanged | `-x run.sh` fails → installed shim → stamp or cache scan → newest root |
| Codex daemon holding a NEW line and a deleted root (the next update) | | `-x bin/…` and `-x run.sh` fail → shim, as above |
| Codex `notify` in `config.toml` | unchanged (`hook-shim.sh codex-notify`) | the shim launches either layout (below) |
| Installed shim, rev ≤ 4 | refreshed to rev 6 by the next engine start | until then it checks `-x run.sh` and `-f dist/<entry>.mjs`, both still shipped, and runs `run.sh <path>` → binary |
| Installed shim, rev 6 | new | launches a root's `bin/nomo-<platform> <entry>` when present, else `run.sh dist/<entry>.mjs` (a 2.5.4 root: downgrade) |
| Cursor `~/.cursor/hooks.json` | the installer writes the new shape on its next run | old lines run `run.sh <path>` → binary; the installer's ownership check accepts both shapes, so a re-install replaces an old line instead of adding a second one |
| Devin `~/.config/devin/config.json` | same as Cursor | same. The approval line keeps its shell as the hold's parent (no `exec`; Devin SIGKILLs that shell). The "one install wins" check (TypeScript `devinInstallerActive`, Rust `installer_active`) accepts both shapes |
| Devin root `hooks.json` (native plugin) | new line, binary first | the old `[ -f run.sh ] && exec /bin/sh run.sh …` clause stays as the fallback, byte for byte, so a copy without exec bits still runs |
| Antigravity `~/.gemini/config/hooks.json` | unchanged (names the wrappers) | the wrappers, which ship in the plugin, start the binary directly and fall back to `run.sh` |
| Skills and slash commands (all agents, shipped and copied) | unchanged, byte for byte | they run `run.sh dist/<entry>.mjs` → binary. A command saves nothing worth a change, and the copies in user config keep matching |
| Devin and Antigravity auto-approval of Nomo's own commands | unchanged | they compare against the skill command strings, which did not change. So the old and the new form are the same form, and both tables still match byte for byte |
| `nomo-ai` (old copies too) | unchanged launch | `run.sh dist/<entry>.mjs` → binary. `node dist/opencode-update.mjs` → forwarding file → `run.sh` → binary |
| Direct `node dist/<entry>.mjs` | | forwarding file |

**Shim upkeep moves into the engine.** Today `run.sh` keeps `hook-shim.sh` installed and its stamp current. A hook that no longer passes through `run.sh` would never install the shim on a fresh machine, and the next update would bring back the silent stale-daemon outage. So every start of `nomo <entry>` runs the same check `run.sh` runs (`hook/shim_upkeep.rs`), with the same rules:

- Invoked as `<absolute root>/bin/nomo-<platform>` (argv[0], the twin of run.sh's `$0`), or skipped.
- The stamp is `"<rev> <root>"`.
- Install when the shim is missing, the recorded rev is older or junk, or the recorded root is gone or strictly older.
- The shim is written first (0700), then the stamp (0600), both atomically, in a 0700 folder.
- No write when nothing changed. Cost: one open and read of the stamp and one or two stats.
- `run.sh` keeps its own copy of the block for the paths that still pass through it. `NOMO_SHIM_REV` is 6 in both, and a case pins them equal.
- **A developer's build skips it.** `tools/dev-bin.sh` builds with `NOMO_DEV_BUILD=1`, which `engine/build.rs` bakes in; `build-release.sh` and the release workflow never set it, and the workflow checks `nomo --dev-build` exits 1.
  - Why: a dev binary run by hand from a checkout would otherwise point the user's real stamp at that checkout. The real Codex `notify` and every shim fallback would then run a dev build.
  - Why not a path rule: no path can tell a dev checkout from `~/.nomo`, which is a full clone with `engine/` inside.
  - `NOMO_DEV_UPKEEP=1` turns the check back on for the behaviour suite's sandboxes.
  - The cases: BS-NEW-105 (a dev build writes nothing) and BS-NEW-106 (a release build keeps the shim current with no opt-in).

**`run.sh` stays the launcher for everything that still names it.** It accepts both spellings of its first argument:

- an entry name (`cc-status`);
- the old path form (`…/dist/cc-status.mjs`), which it reduces to the name with shell built-ins.

Then it runs the platform pick (with a `uname -m` fork only where the kernel file is missing) and does:

- `exec "$root/bin/nomo-<platform>" "$entry" "$@"` when that file is executable and has answered `--version` (asked when its `engine-ok` stamp is missing or older than the file, NOM-250).
- When the binary is missing:
  - hooks exit 0 in silence;
  - commands (`pair`, `unpair`, `reset`, `status-cmd`, `opencode-update`, and the `on|off|status` switch of a permission entry) print `Nomo has no engine for this system (<os> <arch>).` and exit 1.
- When the binary is present but cannot run, commands print a `!` problem line and a `→` fix line instead (`→ Reinstall the plugin.` when it is executable but did not answer).

**Until M13 (the switch-over), `run.sh` carried one transition block.** `NOMO_ENGINE=ts` (set by the behaviour suite under ts) or no binary on an unset `NOMO_ENGINE` ran the TypeScript bundle exactly as before. `NOMO_ENGINE=rust` never did. M13 deleted the block (2 Dec, `release/2.5.5`), and the no-binary answer above is now the only one.

**`dist/<entry>.mjs` become forwarding files** (17 files: the 16 TypeScript entries plus `opencode-bridge`, all generated from one template; since M13 `bun build.ts` writes them, and the `--forwarding <dir>` option the suite used before is gone).

- Run through `run.sh`, they are never executed, only named.
- Run directly by a JavaScript runtime (old `nomo-ai` does `node dist/opencode-update.mjs`), the file `spawnSync`s `../scripts/run.sh <its own name> <args>` with inherited stdio and exits with its status.
- They contain no engine logic. They are a forwarding address, kept until the old holders have aged out: rev ≤ 4 shims, old hook lines in Codex daemons, Cursor/Devin installs not yet re-run, and old `nomo-ai`.

### 4.2 Do the hook command lines change? (Codex re-trust)

**Yes (option B, NOM-245).** Option A (keep every line byte-identical) was recommended only to spare Codex users a re-trust. That reason is gone: Codex keys hook trust on a hash of the whole plugin, so every update already asks for re-trust (`reference_codex_retrust_every_update`). Changing the lines adds no step for Codex users, and the release notes keep the line the 2.5.4 changelog already has ("Open Codex, type `/hooks`, approve the Nomo entries").

- **Gain:** each hook skips one shell start and `run.sh` itself (measured in M11, section 7: 4–5 ms per hook on macOS).
- **Cost, all in this release:**
  - three manifests;
  - the two Antigravity wrappers;
  - the Cursor and Devin installer lines, and their ownership checks;
  - the Devin "one install wins" check in both engines;
  - the shim's launch rule (rev 6);
  - shim upkeep in the engine.
- **Skills, slash commands and the two auto-approval tables do not change** (see the table in 4.1).
- **Claude:** the hook lines are not trust-gated, so nothing is asked.
- **Cursor, Devin (installer route):** old lines keep working, and the speed-up arrives when the installer runs again (`bunx nomo-ai` re-runs it).
- **Devin plugin and Antigravity:** the speed-up arrives with the plugin update itself.

### 4.3 Supported platforms and the build matrix

Verified from the repository: "Developed and tested on **macOS** and **Linux**. **Windows is untested** … treat it as unsupported" (`README.md:28-29`). Every script is POSIX `sh`; there is no Windows branch anywhere; installers refuse paths containing `\`.

| Target | File in `plugin/bin/` | Built on | Notes |
| -- | -- | -- | -- |
| `aarch64-apple-darwin` + `x86_64-apple-darwin` | `nomo-darwin` (universal, `lipo`) | GitHub Actions `macos-latest` builds; signing runs on two legs, `macos-latest` and `macos-15-intel`, and the arm64 leg's file wins if both finish (macos-14 is retired) | Deployment target macOS 12. Signed and notarised. |
| `x86_64-unknown-linux-musl` | `nomo-linux-x86_64` | `ubuntu-latest` with `cargo-zigbuild` | Static: no glibc version to match. |
| `aarch64-unknown-linux-musl` | `nomo-linux-aarch64` | same | Static. |

- The names after `nomo-linux-` are exactly what `uname -m` prints, so `run.sh` needs no mapping table.
- Windows: not built. Same support statement as today.
- A machine with no matching file behaves like an unpaired one (silent hooks, a clear line from commands and from `status-cmd`).

### 4.4 Where the binaries live and how users get them

Every host receives exactly the committed tree: Claude and Codex copy `./plugin` from a marketplace clone into a version-pinned cache; Devin and the installer route use a `git clone --depth 1` of the whole repository in `~/.nomo`. **Nothing is built or downloaded at install time today**, and `plugin/dist/` (3.3 MB of JavaScript) is committed for that reason (`README.md:733-735`).

**Design: commit the three files under `plugin/bin/`, at release time only.**

- Feature branches and `dev` do not carry them (`plugin/bin/` is in `.gitignore`; developers run `cargo build` and `tools/dev-bin.sh` copies the result in).
- The release workflow builds from the release commit, signs, notarises, writes `plugin/bin/SHA256SUMS`, and commits the four files to `release/<ver>` with `git add -f`.
- A CI check on every branch other than `release/*` and `main` fails if `plugin/bin/nomo-*` is in a diff, so a 4 MB file never slips into a feature commit.
- `nomo-ai` and `status-cmd` report a missing or non-executable binary plainly.

Cost: about 10–14 MB per release in the working tree and about 5–6 MB per release in git history (binaries compress to roughly half and do not delta). At 30 releases a year that is about 170 MB a year. This is Q2.

Who pays the history, measured in M0 (29 Nov):

- **Claude Code: depth 1.** Every GitHub marketplace in `~/.claude/plugins/marketplaces/` and every git plugin source in `~/.claude/plugins/cache/temp_git_*` on the owner's Mac is a shallow, single-branch clone (`.git/shallow` present, `rev-list --count` = 1), including marketplaces updated many times. Only the current tree is downloaded, so history never costs a Claude user anything.
- **Codex (codex-cli 0.172.0), `git` marketplace: full history, every time.** Observed with `GIT_TRACE` in a throwaway `CODEX_HOME`: `codex plugin marketplace add KarrixLee/nomo` runs a plain `git clone <url>` (no depth, no filter, all branches and tags), and `codex plugin marketplace upgrade` runs a fresh `git clone -- <url>` again. Today that is 569 commits, an 8.5 MiB pack. Every binary ever committed on any branch or tag is downloaded on each add and each upgrade, forever.
- **Codex with `--sparse`: history blobs are never downloaded.** `codex plugin marketplace add KarrixLee/nomo --sparse .agents --sparse plugin` runs `git clone --filter=blob:none --no-checkout` plus a sparse checkout: a 1.95 MiB pack today, and old binaries are not fetched. (Not yet checked: that `codex plugin add` installs correctly from a sparse marketplace.)
- **Codex `local` marketplace** (the common case per `README.md`, pointing at `~/.nomo`) and the **installer route** (`~/.nomo`, `git clone --depth 1`): depth 1, no history cost.

Rejected: downloading the binary on first run from GitHub Releases. It adds a network dependency and a second trust story to a plugin whose README promises "the only network peer is the relay"; it fails on offline or firewalled machines (the owner's rule: no machine needs a fallback); and the first hooks after an update would be lost while it downloads.

### 4.5 Apple signing and notarisation

Why it is required, not optional: an unsigned or ad-hoc-signed helper that listens on the LAN port triggers the macOS firewall prompt (Developer ID-signed software is allowed automatically; today the listener is `bun`, signed by its vendor). A stable Developer ID identity also lets macOS remember privacy grants across updates, where an ad-hoc signature changes with every build.

Steps, run by the release workflow on the macOS runner (script: `tools/sign-macos.sh`):

1. Build both architectures; `lipo -create -output nomo-darwin …`.
2. `codesign --sign "Developer ID Application: <name> (<team id>)" --identifier gg.nomo.engine --options runtime --timestamp nomo-darwin`. No entitlements are needed (no JIT, no unsigned memory).
3. `ditto -c -k --keepParent nomo-darwin nomo-darwin.zip`.
4. `xcrun notarytool submit nomo-darwin.zip --key <AuthKey.p8> --key-id … --issuer … --wait`.
5. A bare executable cannot be stapled. Gatekeeper looks the ticket up online the first time; files that arrive by `git clone` carry no quarantine flag and are not checked at all. The zip is discarded.
6. Verify: `codesign --verify --strict --verbose=2 nomo-darwin`, `codesign -dv --verbose=4` shows the Team ID and `flags=0x10000(runtime)`, and `xcrun notarytool log` is clean.
7. Sign **after** `lipo`, and never modify the file afterwards (no `strip`, no `chmod` beyond `+x`).

Needed from the owner once: a "Developer ID Application" certificate exported as `.p12`, and an App Store Connect API key, both as GitHub Actions secrets on the `nomo` repository (protected to `release/*`). The repository is public, so the workflow must never run on pull requests from forks.

Linux files are not signed; `SHA256SUMS` is committed beside them and `status-cmd` can print the hash.

### 4.6 What `build.ts` becomes

- Still reads the seven manifests and refuses to build on disagreement.
- Pass 1: write the 17 forwarding files from one template (`bun build.ts --forwarding <dir>` in M11; the only pass besides opencode.js since M13). Each marks its call `NOMO_FORWARDED=1`, so `run.sh` can never hand it back to a JavaScript runtime (section 4.1).
- Pass 2: bundle `src/opencode/plugin.ts` to `dist/opencode.js`.
- **Built in M11, differently from first planned:**
  - `engine/VERSION` is written by `engine/build-release.sh` (and `tools/dev-bin.sh`) around each build and removed afterwards, not by `build.ts`. A lasting file would make `cargo test` report the plugin version, and its vectors pin `0.0.0-dev`.
  - The build stamp is the FNV-1a of the engine's sources, lock file and pinned toolchain (`engine/build.rs`, M2), not of `git rev-parse HEAD`. So two checkouts of one commit agree, and a dirty tree needs no flag.
  - `NOMO_DEV_BUILD=1` (`tools/dev-bin.sh` only) marks a developer's build (section 4.1).

---

## 5. Compatibility

### 5.1 Every file on disk

`CC_DIR` = `$NOMO_CC_DIR` if non-empty, else `$HOME/.config/cc-status` (no XDG branch; `shared.ts:124`). All formats below are **frozen**. "Atomic" = write `<path>.<pid>.<seq>.tmp`, then rename (`shared.ts:2473`).

| Path (under `CC_DIR` unless noted) | Format | Mode | Written by today |
| -- | -- | -- | -- |
| `config.json` (completed) | `{"url","pairingId","pcSecret","e2eKeyB64","machineName"?}`; key is base64url, no padding | 0600, atomic | `completePendingPairing` `shared.ts:1805` |
| `config.json` (pending) | `{"url","pairingId","pcSecret","qrSecretB64","pcEphPrivB64","codeIkmB64"?,"createdAt"}`; pending iff no `e2eKeyB64`; private key is WebCrypto PKCS#8 | 0600, atomic | `pairStart` `entries/pair.ts:300` |
| `pair.html` | self-contained page with the QR | 0600, atomic | `pair.ts:341` |
| `pair-qr.svg` | legacy leftover (July); never written now | — | leave alone |
| `pending-event.json` | `{"sessionId","op","prio","blob":{plaintext},"stashedAt","pid"}` | 0600, atomic | `stashPendingEvent` `hook.ts:552` |
| `sessions/<id>.json` | session record, 31 keys in a fixed order plus patch-appended keys (full list: `docs/rust-engine-facts.md`, "SessionRecord") | 0600, atomic | `trackSessionAt` `hook.ts:573`; patches in `outbox.ts`, `shared.ts:2151/2310`, `cc-watchdog.ts`, `cursor.ts:407` |
| `sessions/codex-pid-<n>.json` | provisional record | 0600, atomic | `discoverLiveSessions` `cc-watchdog.ts:1964` |
| `sessions/<id>.hold` | `{"blob","at","pid","holdId"?,"requestId"?}` | 0600, atomic | `writeDecisionHoldAt` `shared.ts:2238` |
| `sessions/<id>.interrupt`, `.agy-interrupt`, `.oc-interrupt` | `{"at":<ms>}` | 0600, atomic | `writeInterruptFlagAt` `shared.ts:2374` |
| `sessions/<id>.devin-allow` | JSON array of `{tool, prefix?}` / `{tool, exact?}` | 0600, atomic | `devin-approval.ts:274` |
| `sessions/<conv>.<mid>.agy-inbox` (+ `.<pid>.take`, `.<pid>.cancel`) | `{"mid","text","ts"}` | 0600, atomic | `antigravity-inbox.ts:127` |
| `sessions/<conv>.<mid>.agy-reply` | one letter `q|w|d|r|c|x` | 0600, atomic | `antigravity-inbox.ts:86` |
| `sessions/<conv>.agy-nudge`, `.agy-resume` | epoch ms text / pid text | 0600, atomic | `antigravity-inbox.ts:182`, `:291` |
| `sessions/agy-retry-<sha256>` | epoch ms text | 0600, **not** atomic | `antigravity-approval.ts:283` |
| `cursor-ignored/<id>` | empty file | 0600, atomic | `cursor.ts:277` |
| `outbox/<13 digits>-<pid>-<n>.json`, `….held.json` | `{"v":1,"sessionId","op","prio","pairingId","agent","event","version","writtenAt","body"}` | 0600, atomic; dir 0700 | `writeOutboxFrame` `outbox.ts:177`; held by `courier.ts:410` |
| `outbox-locks/<sha1(sessionId)[0:24]>.lock` | `<pid> <16 hex>` | 0600, temp + hard link; dir 0700 | `session-lock.ts:135` |
| `outbox-fallbacks` | one reason per line, capped 16,384 bytes | 0600, append | `outbox.ts:492` |
| `outbox-stuck` | epoch ms text | 0600, atomic | `outbox.ts:485` |
| `no-outbox`, `no-hold` | zero-byte flags | any / 0600 | user; `permission.ts:2739` |
| `watchdog.pid` | `<pid> <version>[ <build>]`, no newline | umask default, atomic | `cc-watchdog.ts:4536` |
| `lan.json` | `{"port","lid","createdAt"}` | 0600, atomic | `lan-listener.ts:692` |
| `activity-days.json` | `{"v":1,"lastUpload","lastHash","lastPairing","lastVersion","tz","days":[…]}` | 0600, atomic | `activity.ts:664` |
| `activity-cursor.json` | `{"<path>":{"ino","offset","cx"?,"fp"?}}` | 0600, atomic | `activity.ts:666` |
| `machine-id` | lowercase v4 UUID, no newline | 0600, atomic | `activity.ts:72` |
| `free-mode`, `gone-strikes`, `last-send`, `last-send-fail`, `last-hook-<agent>` | small text (epoch ms or an integer) | **umask default**, atomic | `shared.ts:269`, `:2549`; `outbox.ts:378`, `:255`; `hook.ts:887` |
| `session-trace.log`, `permission-trace.log` | JSON lines `{"ts","pid",…}`; truncated once per process above 262,144 bytes | 0600, append | `shared.ts:148`; `permission.ts:749` |
| `hook-shim.sh`, `hook-shim.stamp` | script copy; `<rev> <root>` | 0700 / 0600 | `run.sh:159-160` (stays shell) |
| `runtime` | cached JS runtime path or `NONE:<s>` | 0600 | old `run.sh` only. **No longer written or read.** Left on disk for a downgrade. |
| `short-command` | `1` / `0` | default | `bin/nomo-ai.mjs:1621` (stays JS) |
| `cloud.json`, `cloud-back/`, `cloud-pair.html`, `command-cursor.json`, `handoff.log`, `parked/` | seen on the owner's Mac; **not written by anything in this branch** (cloud-box experiments) | — | the Rust engine never touches unknown files |
| `~/.codex/config.toml` (+ `config.toml.bak-nomo`) | only the top-level `notify = […]` line | original mode kept | `notify-wire.ts:204`, `pair.ts:546` |

Rules that make old files readable and new files acceptable to 2.5.3:

- **No new files and no new record keys in this release.** (If a later milestone finds it needs one, it is append-last and goes to the owner.)
- Records are read with a tolerant parser and rewritten **keeping unknown keys and their order**. Patches keep an existing key in its slot and append new keys at the end, exactly as `{...record, key}` does.
- Clearing a marker means **removing the key**, never writing `null` (readers test `=== true` and `typeof === "number"`).
- Files written with the umask default today stay that way (do not "fix" them to 0600 silently; it is listed in 5.6 as an option).
- Readers skip anything in `sessions/` that does not end in `.json`.

### 5.2 Wire: routes, headers, status handling

The full contract with server line numbers is in `docs/rust-engine-facts.md`, part "Wire contract". The rules a port most easily breaks:

| Rule | Where the server enforces it |
| -- | -- |
| Hook frames (direct or via the courier) send `content-type`, `x-cc-pairing`, `x-cc-auth`, `x-cc-version`, `x-cc-approvals`. **Never `x-cc-role`.** `x-cc-version` is the version stored in the outbox frame, not the helper's. | `server/src/cc.ts:2877`, `:3054`, `:3283` |
| Only the helper's own posts send `x-cc-role: watchdog`. Without it, phone commands are never delivered and the LAN hint is never stored. | `cc.ts:2877-2912` |
| `x-cc-approvals` is exactly `on` or `off`. | `cc.ts:2840` |
| `x-cc-version` is plain dotted numbers (`2.5.4`). A suffix such as `-rust` passes the server but makes the phone hide interrupt, reply and `allow_mode`. | `ClaudeCodeSessionsClient.swift:948-1035` |
| Absent means absent. `"blob":null` is a 400. A blob-less `end` deletes the row; `"blob":""` keeps an empty one. Presence rejects any extra key or `null`. | `cc.ts:181`, `:262`; `presence.ts:57` |
| Keep-alives re-post the **stored** blob byte for byte. A fresh seal is a new frame and burns the push budget. | `cc.ts:2074`, `:736` |
| 404 and 410 are "gone" strikes: two in a row delete the local pairing. 409, 429, 401, 403, 5xx never do. A 200 with `dropped` is success. | `pairing.ts:946-969` |
| `ts` is epoch **milliseconds** and must rise per session. `at` and `turnStartedAt` inside the blob are epoch **seconds**. Decision-answer `ts` is seconds; command and LAN `ts` are milliseconds. | `cc.ts:245` |
| The decision poll is the hold's heartbeat: 30 s of silence expires the hold. | `decision.ts:30`, `:706` |

### 5.3 Crypto and bytes

| Item | Exact rule |
| -- | -- |
| Blob | AES-256-GCM, random 12-byte IV, 16-byte tag, **no AAD**; wire = **standard base64 with padding** of `iv ‖ ciphertext ‖ tag`. The phone's decoder rejects URL-safe or unpadded input (`CCEnvelopeCrypto.swift:571`). |
| Plaintext | UTF-8 of the JSON text. No whitespace. Keys in insertion order. Non-ASCII raw. `/` not escaped. Integers without `.0`. |
| K0 | HKDF-SHA256(ikm = qrSecret 16 B or codeIkm 32 B, salt = phoneNonce, info = `nomo-cc-e2e-v1`) → 32 B |
| codeIkm | PBKDF2-HMAC-SHA256(`w1-w2-w3-w4-w5-w6`, salt `nomo-pair-code-v2|<pairingId>`, 600,000 rounds, 32 B) |
| K1 (the stored key) | HKDF-SHA256(ikm = ECDH P-256 shared X coordinate, salt = K0, info = `nomo-cc-ratchet-v1|<pairingId>`) → 32 B |
| K_lan | HKDF-SHA256(ikm = K1, salt = **empty**, info = `nomo-lan-v1|<pairingId>`) → 32 B |
| Keys on the wire | public: SEC1 uncompressed 65 bytes, base64url unpadded; private on disk: PKCS#8 DER as WebCrypto writes it, base64url |
| Decoding leniency | where JS `atob` is used today, accept missing padding and embedded ASCII whitespace; `fromB64url` also accepts the standard alphabet |
| Key order | **A contract.** The phone ignores order, but (a) the fit-to-3,008 arithmetic depends on the exact bytes, (b) tests and the repeat-frame throttle compare bytes, (c) `payloadHash` for activity hashes the JSON text. Blob order: `status, title, machine, label, detail?, agent?, turnStartedAt?, model?, at?, folderKey?, branch?, sid?, pluginVersion, <extra>, surface?, plan?, dbg?`. Envelope order: `v, sessionId, op, prio, ts, startedAt?, attentionKind?, blob` (heartbeat and needs-attention variants differ; see the checklist, "Envelope / blob builders"). |
| Truncation units | Differ per field and are copied exactly: blob fit by UTF-8 bytes; `plan`, `dbg`, `detail`, full text by code points; `title`, `branch`, deny message, model by UTF-16 units. `base/jsstr.rs` has one function per rule. |
| Test vectors | `src/core/cc-e2e-test-vectors.json` (HKDF, 7 GCM vectors with fixed IVs, the ratchet with PKCS#8 keys, LAN) and `src/qr/qr-fixtures.json` move to `spec/vectors/` and are loaded by Rust unit tests. The plugin's file is a superset of the app's copy. |

**Future message types need AAD (owner, with the app team).** Today every blob in both directions is sealed under the one pairing key with no AAD, so nothing in the ciphertext says which way it went or what it is: a compromised relay can hand the Mac back a blob the Mac sealed. The wire is frozen, so the existing types stay as they are and the Mac side separates them by shape instead (D84: a closed phone-answer schema; LAN requests and responses disjoint). Any NEW message type must bind its direction and type as AES-GCM additional data (for example `nomo-cc|<v>|<mac→phone or phone→mac>|<type>`), agreed with the iOS app before either side ships it, so a blob can never open as another type even with identical fields.

### 5.4 Version strings

- `PLUGIN_VERSION` comes from `plugin/.claude-plugin/plugin.json` through `build.ts` → `engine/VERSION` → `build.rs`. Unbuilt development runs report `0.0.0-dev` as today (the lowest version, so a dev build never evicts an installed helper).
- Sent as `x-cc-version`, sealed as `pluginVersion` in blobs, written in session records, the pidfile and outbox frames, and printed by `status-cmd`. No `+rust` suffix anywhere.
- Version compare is numeric per component, `+…` and `-…` stripped, unparseable means "do nothing" (`shared.ts:1958`). `NOMO_SHIM_REV` is 5 (option B, section 4.1): the rev-6 shim launches both layouts.

### 5.5 Update, mixed versions, and downgrade

Mixed versions are normal, not an edge case: Claude's plugin and Codex's plugin update separately; a Claude session started before the update keeps running the old plugin folder until it ends; the Codex daemon keeps old command lines for days.

| Situation | What happens | Why it works |
| -- | -- | -- |
| 2.5.3 TypeScript hook, Rust helper running | The hook reads `watchdog.pid`, sees a live pid whose command line contains `cc-watchdog`, version newer than its own → leaves it alone. | `shared.ts:2112`; helper entry name kept |
| Rust hook, 2.5.3 TypeScript helper running | Rust outranks it → SIGTERM, spawn `nomo cc-watchdog`. The old helper releases the pidfile on its normal shutdown path. | same rule, other direction |
| Session running across the update | Its old hooks keep writing records in the same format; the Rust helper reads them, heartbeats, reaps. Its `done` keeps `donePending` until delivered by either side. | file formats frozen |
| Approval hold open across the update | The old hold process keeps polling with its own code; the Rust helper sees its `.hold` marker (same format) and leaves the row alone. | `.hold` format frozen |
| Outbox files left by a TypeScript 2.5.4 hook | The Rust courier sends them; frame format `v:1` is unchanged. | section 5.1 |
| Pairing started by TypeScript `pair`, completed by the Rust helper (or the reverse) | Pending config carries the PKCS#8 private key; both sides import it. | `p256` + `pkcs8`; covered by a cross-engine case |
| Codex daemon with a stale plugin path | Old line: falls to the installed shim (rev 4 until the first engine start refreshes it, or a stray dev rev 5) → newest plugin folder → `run.sh dist/codex-status.mjs` (rev 4) or `bin/nomo-<platform> codex-status` (rev 6) → Rust. New line: the same, after `-x bin/…` and `-x run.sh` both fail. | forwarding files exist; `run.sh` accepts the path form; the engine keeps the shim current (4.1) |
| Old npm `nomo-ai` runs `node dist/opencode-update.mjs` | The forwarding file relays to `run.sh opencode-update`. | section 4.1 |
| Old plugin folders left in Claude's cache | Harmless; they still run their own JavaScript if a live session points at them. | nothing shared but `CC_DIR` |
| **Downgrade to 2.5.4** (TypeScript, shim rev 4) | Its `run.sh` never moves the installed rev-6 shim backwards. The rev-6 shim launches a 2.5.4 root through `run.sh dist/<entry>.mjs` (that root has no `bin/`). Its hook lines are the old ones. Same as the 2.5.3 row otherwise. | the rev-6 shim launches both layouts; rev only moves forward |
| **Downgrade to 2.5.4, Cursor and Devin installed by `nomo-ai`** (owner decision 1 Dec, NOM-231: keep the fast lines, document the recipe) | **Rollback recipe:** (1) `bunx nomo-ai@2.5.5 uninstall --cursor --devin` while `~/.nomo` is still 2.5.5 (nomo-ai runs `~/.nomo`'s installers; the agent flags are required); (2) install 2.5.4, whose installers then add one line each. **Without step 1** (known limitation): 2.5.4's installer does not recognise 2.5.5's direct line as Nomo's, adds its own beside it, and every Cursor/Devin hook fires twice; one Devin approval shows two cards. 2.5.4's own `--uninstall` leaves the direct line too. | 2.5.4's ownership check (`OWNED`) matches only its own `'<root>/scripts/run.sh' '<root>/dist/…'` shape; 2.5.5's matches both (`OWNED_DIRECT`). Proven by `tools/upgrade-test` (item 8, and the raw path asserted as expected) and BS-AG-806 |
| **Downgrade to 2.5.3** | 2.5.3 hooks find the Rust helper alive and newer and leave it; it keeps working on the same files until its 30-minute idle exit, then 2.5.3 spawns its own. `/nomo-cc:reset` forces it at once. Pairing, records, activity files are untouched. 2.5.3 ignores `outbox/`. The `runtime` cache file is still there for old `run.sh`. | no format change; shim rev unchanged |
| Same version, TypeScript and Rust (only on a developer Mac with a 2.5.4 TypeScript checkout wired) | Build stamps differ, so each side's hook would evict the other's helper on every event. | **Rule for M12:** the shadow run uses its own `NOMO_CC_DIR`; the owner's dogfood starts with `reset` and no TypeScript 2.5.4 checkout wired to any agent. |

### 5.6 Deliberate differences (need the owner's yes; default is "copy today's behaviour")

| # | Today | Proposed in Rust | Why |
| -- | -- | -- | -- |
| D1 | Cutting a title at 80 UTF-16 units can split an emoji, and `JSON.parse` keeps an unpaired surrogate escape (`\ud800`) from hook stdin or a state file; the sealed or rewritten JSON then carries a lone `\udXXX` escape. | The half character becomes U+FFFD (one UTF-16 unit, so lengths and fits stay TypeScript's); input with one is read, never refused. Owner decision (NOM-227). | Rust strings cannot hold half a character; the phone may fail to decode such a blob today. |
| D2 | `ps`, `lsof` and `sqlite3` are child processes; behaviour depends on `PATH`. | Kernel calls and a built-in SQLite. | Speed, and no `PATH` dependence. Matchers see the same strings. |
| D3 | Test mode is detected by sniffing argv for `test`. | Explicit switches (section 6.3). | Honest, and cannot fire by accident in production. |
| D4 | A Codex `.jsonl.zst` rollout is unreadable on old Node, and the scanner back-fills such threads from SQLite as `cx:th:<id>`. | Rust can always read `.zst`. For a thread that already has a `cx:th` row in `activity-days.json`, keep that row and skip the rollout's token events. | Otherwise those threads count twice after the switch (AD row for BS-AD-41). Approved; implemented in M8 (`activity/codex.rs`, proven by BS-AD-400). Ceiling: only a HOT row's `cx:th` id can be seen, so a thread backfilled on a day that has since frozen (40 days) and still writing new token events would count those once more. |
| D5 | The hook hashes the 487 KB helper bundle on every event to get the build stamp. | A stamp baked in at compile time. | Same purpose, no read. |
| D6 | `renderQR` (terminal QR) exists but is never called. | Not ported. | Dead code. |
| D7 | `codex-status.ts:13` says "SessionEnd is 8s"; the manifest says 3 s. Stale strings like this. | Comments are rewritten, behaviour unchanged. | — |
| D11 | `JSON.parse` reads `1e400` as `Infinity`, which a `typeof x === "number"` check alone accepts. | Read as absent (and rewritten as `null`, which is what `JSON.stringify(Infinity)` writes, so record rewrites stay identical). Every finiteness check refuses it either way. | No representable value; only a hand-edited or corrupt file can contain one (review S1, NOM-227). |
| D13 | Hook stdin is read whole, whatever its size. | An event larger than 16 MiB is read to the end into a sink (the agent never blocks or sees EPIPE) and ignored: exit 0, silent. Approval holds (M4) read stdin the same way: an oversized PermissionRequest is drained, the hold steps aside (`exit/bad-stdin`, `error:"RangeError"`) and the agent's own dialog appears. | Bounded memory on the hook path (review S8, NOM-227). Real events are kilobytes; a `tool_input` with a large edit reaches a few MB. |
| D14 | A session id is used as a file name as given: an id with `/`, `..` or an absolute path would write (or delete) a record outside `sessions/`. | Session and conversation ids are parsed once at the boundary (non-empty, ≤ 128 bytes like the server, no `/`, no NUL, not `.`/`..`); an event with any other id writes nothing and sends nothing. An approval hold (M4) treats such an id as absent: `exit/no-session-id`, no card, no marker, no record write. | Security (review B1, NOM-227). The relay already refuses ids over 128; no real agent id contains `/`. |
| D15 | `parseConfig` accepts any string as `pairingId`, which is then sent in `x-cc-pairing` and spliced into the `/pair/status?p=` query. | Only 32 lowercase hex (what `pair` mints); any other id reads as unpaired. | A value that reaches a URL query and a header is validated once (review N4, NOM-227). No real config has another shape. |
| D12 | `TOOL_DETAIL[toolName]` is a plain-object lookup: a tool named `__proto__` seals `"detail":{}` (and `constructor`, `toString`… a function, dropped), and a non-string `detail` blanks every session on the phone ("Encrypted session"). | Closed tables: such a name has no detail, like any unknown tool. | Owner decision (NOM-227). |
| D8 | Bun's `fetch` follows HTTP redirects, carrying `x-cc-auth` (the pairing secret) to whatever host a redirect names. | Redirects are not followed: a 3xx is an answer (classified as rejected). | Owner decision (NOM-227). The relay never redirects; a redirect is a misconfiguration or an attack. |
| D16 | State files (`config.json`, session records, markers) are read through a symlink, and a FIFO or device in their place is opened (a FIFO blocks the hook). | Opened with `O_NOFOLLOW` and `O_NONBLOCK`, and only a regular file is read: a symlink or any other file type reads as absent (a dotfile manager that symlinks `config.json` therefore reads as unpaired). The rule never bends, but the user is told why (owner, NOM-236): `status-cmd` (every agent's status skill) says `config.json is a link. For your security, Nomo only reads a real file here. Replace the link with the file itself (cp -L), then run status again.` (or `… is not a regular file … Remove it, then …`) in place of the "run pair" hint, and `pair` prints the same sentence ending `run pair again. Nothing was changed.` and exits 1 rather than silently replacing the link with a file. A state folder the guard refuses (D93) is explained in the same words. Hooks stay silent. BS-NEW-129. Repository files the engine only reads (`.git`, `HEAD`) still follow links, as `git` does. | Security (review S6, NOM-227 / NOM-235): `~/.config/cc-status` holds the pairing secret, and a planted link must not redirect a read or a rewrite. No install of ours creates a link there. |
| D17 | With an empty `argv[0]` (`exec -a ""`), `ps` skips argv[0]'s NUL as padding, shifts every argument by one and prints the first ENVIRONMENT string as the last argument (seen live: `SECRETX=hunter2`), which TypeScript then matched on and stored (`origin.ppid_command`). | argv[0] is read at the kernel's aligned offset (`round_up(len(exec_path)+1, 8)`, measured on every readable process), padding must be all NUL, any other layout reads as no command line. The environment is never returned. | Security (re-review blocker, NOM-227). Identical to `ps` whenever argv[0] is non-empty (checked over the whole process table). |
| D9 | A non-ASCII argument reaches the matchers as `ps` printed it, which depends on the locale of whoever ran the hook: `M-x` escapes in the C locale, wide characters (CJK, emoji) mangled into raw wchar bytes in a UTF-8 locale. | The kernel bytes, decoded as UTF-8 with replacement characters. ASCII arguments, and `ps`'s escapes for control characters, are byte-identical. | Owner decision (NOM-227). The matchers only look for ASCII patterns; the true text is the same in every environment. |
| D10 | `ps` is setuid root, so the TypeScript engine could read the command line of any user's process. | The kernel answers only for our own effective uid: another user's process (and a zombie) has no command line, and a helper pidfile held by another uid counts as absent. | Owner decision (NOM-227). Nothing the engine matches runs as another user, and there is no `/bin/ps` fallback to fork on the hook path. |
| D18 | An approval hold's SIGTERM/SIGINT/SIGHUP wakes only the poll loop's between-rounds sleep (`wakeHold`). The fresh-session re-ask wait (~4 s) and the decision POST's retry pause (~1 s) are plain sleeps, so a signal landing in them is noticed only when they end: the hold withdraws its card and exits about 4 s late (BS-HD-61 (a) takes ~4 s). | A signal wakes every wait of the hold at once (`hold/run.rs` `Signals::sleep`); the next step sees the signal and takes the same abandoned exit (no second card, the first one withdrawn). In-flight polls are NOT cut short (a poll already carrying the phone's Allow still lands and becomes the abandoned exit, as BS-HD-61 (b) requires). Proven by `engine/tests/hold_signal.rs`, and end to end at production cadence by BS-NEW-127 (the hold is gone within 2 s of the signal, not after the 4 s wait; NOM-236). Proposed by M4 (NOM-228); needs the owner's yes. The first card POST races the signal as well: one landing while it connects aborts it (`posted` `error:"AbortError"`) and the abandoned exit withdraws whatever the attempt may have put up (TypeScript let that POST finish, held, and withdrew at the loop's first check, `seq:1`). Every `signalledNow()` check reads the signal handler's own flag (`signal_hook::flag`), so a signal that lands in the synchronous stretch between the stdin read and the card POST always means no card (BS-HD-400; rust/hold-signal-gap). | The agent killed the hook because nobody wants the decision any more: holding its process 4 s longer only delays the card's withdrawal and keeps a dead approval on the phone. Same exit, same lines, sooner. |
| D19 | `MODE_GRANT[s.mode]` in the Always-allow grant text is a plain-object lookup, like D12's `TOOL_DETAIL`: a `setMode` suggestion whose mode is `toString`, `constructor` or `__proto__` yields a function or the prototype instead of `similar`; `toString` puts the function's SOURCE TEXT into the sealed `permissionGrant`. | Closed tables (`hold/grant.rs` `mode_grant`): any mode outside `acceptEdits`/`plan`/`auto` is `similar`, like any other unknown mode. | The same class of bug D12 closed; no agent sends such a mode, and a card must never carry engine source. Proposed by M4 (NOM-228). |
| D20 | The answer line echoes `{...toolInput, answers, annotations: {...toolInput.annotations, ...ours}}`. When the agent's `annotations` is a string or an array (never, in Claude Code's schema), the spread copies it as indexed characters/elements (`{"0":"a","1":"b",…}`) into the echoed annotations. | Only an object `annotations` is merged; any other value is treated as absent (ours alone are written). | No real input has it, and the indexed copy would be rejected by Claude Code's strict schema anyway. Proposed by M4 (NOM-228). |
| D21 | The Codex prompt-user gate reads `requirements.toml` (`/etc/codex/requirements.toml`, or `NOMO_CODEX_REQUIREMENTS_PATH`) whole, whatever its size, and scans it with regular expressions. | Read at most 1 MiB; a larger file reads as "no rule" (TypeScript's behaviour for an absent file: the phone card is offered). | Bounded memory and scan time on every Codex permission prompt (RUST-STYLE 6: size-limited parsing). The file is an admin's handful of rules; 1 MiB is far past any real one. Proposed by M4 (NOM-228). |
| D22 | Antigravity's approval hook looks its tool up with `agyTool in CARD_TOOL`, which also finds inherited names (`constructor`, `toString`, `__proto__`…): such a tool name passes the gate with a function or the prototype as its "card", and with a path argument it would reach the phone as a garbled card. | A closed table (`agents/antigravity/approval.rs` `CARD_TOOLS`): any other name is no tool and gets the fallback `{"decision":"allow"}` at once. | Same rule as D12 and D19 (M5, NOM-228). No real Antigravity tool has such a name. |
| D23 | A user-written `regex:` permission rule (Antigravity settings.json, deny/ask side) is compiled by JavaScript's `RegExp`. | Compiled by `fancy-regex`, the closest dialect available (look-around and back-references work). Small dialect differences remain (`\d`/`\w` are Unicode, a few patterns compile in one and not the other); a pattern that does not compile still counts as matching (the safe reading), and a match only ever means "no opinion". | No JavaScript engine in the binary (plan 3.4). The only effect of a difference is a phone card versus Antigravity's own prompt, never an approval (M5). |
| D24 | Antigravity's `file://` workspace path goes through the WHATWG URL parser (`new URL(uri).pathname`): a non-ASCII host is converted by IDNA, and a Windows drive letter in the host position is special-cased. | The file-scheme path rules that change a decoded path (tabs/newlines dropped, `localhost` and valid hosts discarded, `\` as a separator, dot segments incl. `%2e`, percent-decoding with the same failures) are implemented; a non-ASCII host reads as no workspace, and a drive-letter host is an ordinary host. | Neither reaches a real macOS/Linux workspace path; the 29 vector rows (`m5-agy-hook.json`) pin everything else (M5). |
| D25 | The agent-database lookups run `sqlite3` with a 300 ms `execFileSync` timeout covering the whole process (start, open, query). | The 300 ms budget bounds the query (a progress handler interrupts it); opening the file and, for Antigravity/Devin only, the copy fallback are not counted. A WAL database with no `-shm` is still refused read-only exactly as the CLI did (Cursor: no title; Antigravity/Devin: the private copy is read). | Part of D2 (built-in SQLite). The copy is of a small summaries/sessions DB, never Cursor's state.vscdb (M5). |
| D26 | `transcriptStartMs` reads a session's start with `Date.parse`, which also accepts the JS engine's legacy date formats and reads a date-time with no offset as LOCAL time. | Only the ECMAScript date-time string format is read: a date alone (UTC), or a date-time with `Z` or a `±HH:mm` offset (any number of fraction digits, the first three kept). Anything else reads as unknown, and the envelope omits `startedAt` as it does today for an unreadable head. | No time-zone database on the hook path, and no second date parser. Claude transcripts and Codex rollouts always stamp `…Z`; the replay differential over a synthesised day (486 events) showed no difference. |
| D27 | The Codex notify self-repair and the Codex model lookup read `$CODEX_HOME/config.toml` whole, whatever its size. | A `config.toml` larger than 4 MiB is not read: the repair reports "unchanged" and the model falls through to unknown, exactly as for a missing file. | Bounded memory on the hook path (like D13). A real `config.toml` is a few KB. |
| D28 | The status hook stamps `last-hook-<agent>` (and, for Codex, may repair the notify line) before it looks at whether the session id is usable as a file name. | An event whose session id D14 refuses returns BEFORE the liveness stamp: nothing at all is written (D14's "writes nothing"). An empty or missing id behaves as today (no stamp in either engine). | One rule for an unusable id: it touches nothing. Only a hand-made payload carries such an id (no real agent id contains `/`), so `status`'s "hooks are firing" signal is unchanged for real sessions. |
| D29 | The helper's per-session in-memory maps (`heartbeatAt`, `doneAttemptsMem`) drop an entry only when the SWEEP deletes that record; a record removed by a hook, `reset` or `unpair` keeps its entry until the process exits. | After every sweep the maps keep only sessions whose file the sweep listed (`HelperState::prune_to`). A session file that disappears and later reappears under the same id starts with no heartbeat throttle and no retry memory. | RUST-STYLE §1 bounded memory: every helper map has a stated bound (here, the files on disk). Only a record deleted behind the helper's back and recreated with the same id within one helper lifetime can see the difference (one earlier heartbeat). Proposed by M6 (NOM-229). |
| D30 | The Antigravity settle tick is a `setInterval` that runs concurrently with the sweep (the idle reap's in-flight set keeps the two from double-posting one session), and a LAN command is drained concurrently with whatever the sweep is awaiting. | The helper is one task: the settle tick runs in the loop's pause between sweeps (when its 10 s deadline has passed), and a LAN command is served the moment it arrives during the pause, or during a sweep before the next record and right before a record's file is removed (so a command for a session the sweep is ending still finds it, as TypeScript's concurrent drain does). | No shared mutable state across tasks (plan 3.3, RUST-STYLE §1). Only timing differs: a settle tick or a LAN tap can wait for the record (or sweep) in hand, which takes milliseconds with a healthy relay and at most one POST budget otherwise. BS-AD-65 and BS-AG-216 prove the record-removal point: with commands served only after each kept record they fail (a LAN focus or reply for a session the first sweep is ending answers `unknown-session`). Proposed by M6 (NOM-229). |
| D31 | A gone (404/410) answer always records a strike against the pairing it was sent for, even when that pairing was torn down a moment earlier (the courier's uploads run beside the sweep; with two frames in flight, a third late 410 writes `gone-strikes` again for a pairing whose `config.json` is already deleted). Whether the stray file survives depends on async interleaving. | A gone answer for a pairing `config.json` no longer holds records nothing: the courier ignores late answers for a pairing it tore down, and the loop's strike gate skips a pairing the config no longer names. | The pairing and its strikes are gone; a stray strike file outlives it (BS-TR-98 expects none, and passes under TypeScript only by timing). Proposed by M6 (NOM-229). |
| D32 | The stale-`.hold` prune reads and unlinks any `<x>.hold` in `sessions/`, and probes the holder with `kill(pid, 0)`, which succeeds for pid 0 and negative pids (so such a marker is kept forever). | A stem that is not a file-safe session id (D14) is skipped; a non-integer or non-positive holder pid counts as dead, so its marker is removed. | No path is built from an unvalidated name, and a marker no real holder can own does not live forever. No hook writes either. Proposed by M6 (NOM-229). |
| D33 | A corrupt fractional `doneAttempts` (`4.5`) is compared and written back with JavaScript float arithmetic (`5.5`). | The persisted count is floored into a whole number (0 up) before it is compared and bumped. | The cap is reached after the same number of POSTs; only a hand-corrupted record's stored text differs. The helper only ever writes whole numbers. Proposed by M6 (NOM-229). |
| D34 | The phone-command drain reads every `sessions/*.json` once per drain and accepts a command for any file that parses as JSON, even a non-object. | It reads the one named record per command (`sessions/<id>.json`); a record that is not a JSON object answers `unknown-session`. | Less I/O, no snapshot drift between commands; only a corrupt record file can tell the difference. Proposed by M6 (NOM-229). |
| D35 | Phone replies: `writeReceipt` swallows its error, so a reply can sit queued with no receipt; the resumed `agy` is detached with Node's `detached: true` (`setsid`); a queued reply with a fractional `ts` keeps it. | A reply whose receipt cannot be written is not queued at all (the handler answers `malformed`, and the phone re-sends until it sees a receipt); `agy` is started in its own process group (`process_group(0)`: `setsid` in the child would need `unsafe`); a fractional queued `ts` (only a hand edit) re-queues as 0. | The phone re-sends until a receipt exists, so queueing without one only strands a message; the helper has no controlling terminal, so the group/session distinction is invisible. Proposed by M6 (NOM-229). |
| D36 | The courier `fs.watch`es `outbox/` even when it is a link or another user's folder, writes its lock temp file through a link planted at `<lock>.<pid>.<token>.tmp`, reads a moved lock file whole in `breakLock`, and reads `config.json` through a link. | It watches only a trusted outbox (`outbox_dir_problem` none); the lock temp file is opened `O_NOFOLLOW` (a planted link refuses: the courier sends unlocked and traces `outbox-lock-unavailable` once); a lock file over 256 bytes reads as unreadable (treated as the judged dead lock); a linked `config.json` reads as "unknown" (frames kept, nothing sent), the base layer's NOM-235 rule. | Never write or follow through a planted link; hostile files are read with limits (RUST-STYLE §6). No install of ours creates any of these. Proposed by M6 (NOM-229). |
| D37 | The courier's parsed-frame cache by file name is unbounded. | Pruned to the latest folder listing every scan and capped at 256 names; past the cap a frame is re-read each scan (its `written` stat may over-count). | Bounded memory (RUST-STYLE §1). Hooks stop queueing at 200 files, so only a planted flood reaches the cap. Proposed by M6 (NOM-229). |
| D38 | The helper's one-time greet beat (a fresh pairing, or a LAN hint the worker has not seen) is sent for the first kept session a sweep reaches, whether or not the courier still owns that session. The greet re-sends the record's blob under a NEWER `ts`, so when it beats the courier's frame the relay drops the hook's own frame as stale. Under TypeScript the frame usually lands first only because a TypeScript hook takes ~50 ms; a Rust hook takes ~10 ms, so the greet would win far more often (BS-TR-134 failed one run in three). | The greet stands down while the courier still OWNS the session, and retries at the next sweep (it is claimed only on delivery, so it is delayed, never lost). "Owns" means either (a) the courier's state as of its last scan, which runs right before every sweep (`Courier::owns` / TS `courier.owns`): a plain frame of the session is waiting to start, a frame of it is in flight, or another live courier held its lock at that scan; or (b) `outbox/` holds a frame file of the session right now, plain or held (`session_frame_files` / TS `sessionFrameFiles`), because a hook may have queued one after that scan; or (c, NOM-246) the session's record FILE was modified within the last `PENDING_DONE_GRACE_MS` (4 s), read live at the greet (`heartbeat::record_written_recently` / TS `recordWrittenRecently`): a hook writes its record before its frame (3.5 step 8), so a sweep landing between the two saw a record and no frame, (a) and (b) both passed, and the greet beat the hook's own start (pressure round 3 re-run, TypeScript, the first session; Rust has the same gap, record write → `ensure_helper` → frame write). The 4 s is the undelivered-done net's grace, the hook's own send budget including the direct-POST fallback, so both helper sends whose role decides what the phone shows wait out a hook by one rule; the live mtime (not the sweep's snapshot, not the record's `ts`) also covers a hook that rewrote the record after the sweep listed it. Other beats (stale, waiting) are unchanged. Implemented in BOTH engines on the 2.5.5 line (`src/entries/cc-watchdog.ts` `greetStandsDown`; `release/2.5.4` untouched). | Proposed by M6, architect-approved; the owner reviews. Without it a real hook frame is dropped as stale in normal use. Proven by BS-TR-400, which fails in both engines with the stand-down removed, and BS-TR-410 for (c) (the courier gates' `sweep` point lands the sweep between the record and the frame; fails in both engines without the freshness check). BS-WDB-21 still covers the greet reaching a session that has no courier frame. NOM-346 (Rust): the claim is per pairing but each hold-off is judged per record, so in the sweep that claimed the pairing a session held off while another was greeted was never greeted; it now stays owed until its greet lands, as does one whose greet POST failed (`Beat::Failed`), unless a stale or waiting beat (the same blob) landed instead; a record with nothing to send is never owed (`sweep::GreetLedger`, BS-WDB-424, fails without it). With (c), TypeScript's courier lost gone strikes to its own concurrent uploads (BS-TR-98 had passed only because the greet added a gone answer); `recordGoneStrike` is now serialised within a process. |
| D39 | `recordGoneStrike` is an unlocked read-modify-write. Gone answers come from several processes at once (hooks, the courier's parallel uploads, the helper's sweep); one that lands AFTER another process's second strike tore the pairing down writes `gone-strikes` back as `{pairingId: <the torn-down pairing>, n: 1}`. The stray file outlives its pairing in the state folder, where every other file of that pairing is gone and the next pairing's config will sit beside it (NOM-241's stamp keeps it from counting there, but it is a dead pairing's state left behind; shipped in 2.5.4; caught by BS-TR-13 under load). | Only the current pairing's strikes persist: no strike is written unless `config.json` still names the pairing, and after the write `config.json` is checked again; if the teardown claimed it meanwhile, the strike just written is removed (only while the file still names that pairing). No lock is needed because the teardown renames `config.json` away BEFORE it removes the strike file. Implemented in BOTH engines on the 2.5.5 line (`base/tier.rs` `record_gone_strike`; `shared.ts` `recordGoneStrike`; `release/2.5.4` untouched). D31's guards (courier, loop) stay. | Visible only as that leftover file, which no longer appears: a teardown leaves no file of the dead pairing behind, whichever process answers last. (`status` does not read the strike file; nothing else changes.) Two posters striking at once may still lose an increment (unchanged; it only delays a teardown by one event). Proven by BS-TR-401 (a gone answer held at the relay until another hook's second strike has torn the pairing down), which fails in both engines with the unlocked write restored. BS-HK-68 changes with it: A's late gone answer after B's config landed now records nothing (A's file stays at `n:1`, inert for B) where it wrote `{A, n:2}` (checklist line for BS-HK-68 to be updated by the coordinator). Proposed by M6, architect-requested; the owner reviews. |
| D40 | `acceptLanAnswer`'s `echo-failed` trace can never fire, because `resolveOnRelay` swallows every error. | Built (owner's yes, NOM-236): when the delayed `/v1/cc/decision/resolve` echo gets NO RESPONSE (connection refused, reset, timeout), the helper traces `{event:"lan",result:"echo-failed",requestId}` once. Any HTTP answer, 404/410 included (the normal "already gone" when the phone's own leg won), is a response and writes nothing. Still fail open, never retried, never a gone strike. TypeScript unchanged: 2.5.5 deletes it. | A diagnostic: a split-brain row (live Allow/Deny on an answered prompt) now leaves a trace line naming the request. `lan/ops.rs` `spawn_echo`; `a_failed_echo_is_traced_once_and_never_fails_the_response`, BS-NEW-130 (BS-WDA-21 holds both engines to no line on a 404). Proposed by M7. |
| D41 | node's listener has a 5 s idle keep-alive, a 10 s whole-request ceiling and a 60 s headers timeout. | hyper has one header-read timer, set to 5 s, covering the idle gap and the request head; the body read is bounded at 10 s, and a slow body gets `400 {}` traced `body-size` (node sent 408). | hyper has no separate knobs; the stricter bound is the safer side. Proposed by M7. |
| D42 | The frame feed accepts any `<x>.json` name, serves an unknown `op` string verbatim and a fractional `ts` as is, and falls back to a b64url lid. | A name that is not a valid session id is skipped, an unknown op is served as `update`, `ts` is floored, and the lid is always a UUID v4. | Only hand-made files differ; NOM-235 boundary. Proposed by M7. |
| D43 | An app-server message nested to any depth is parsed. | Deeper than 128 levels reads as invalid JSON: the connection drops and reconnects with back-off. | Stack safety. Proposed by M7. |
| D44 | The pending `request_user_input` map is unbounded. | At most 256 per connection; extra prompts are reported and dropped, failing open (the Mac picker keeps them). | Bounded memory. Proposed by M7. |
| D45 | `listThreads` (`thread/list`) and `resumeThread`'s extra-params merge exist. | Not ported. | Dead code: no production caller (ledger row 1422). Proposed by M7. |
| D46 | `stop()` during an in-flight connect waits for the open to settle. | The open is dropped at once, which stops its child. | Prompt teardown; no case observes it. Proposed by M7. |
| D47 | A `sessions/*.json` whose content is `null` makes every presence check throw, so no presence POST ever goes out: no tier refresh and no gone strikes. | A non-object record is skipped. | One corrupt file should not silence the tier and revoke signal. Proposed by M7. |
| D48 | `computeSessionState` uses a raw, possibly fractional `record.ts`. | Floored to whole milliseconds, like every Rust record reader. | One time type throughout. Proposed by M7. |
| D49 | `--sweep-once`'s gone-strike gate races presence's at-start ping; TypeScript's slower iteration usually lets the ping answer first. | `--sweep-once` waits for presence's first answer before the gate, bounded by its 5 s timeout; the long-running helper is unchanged. | Makes the one-shot test and debug run deterministic (BS-AD-80). Proposed by M7. |
| D50 | `parseState` / the cursor parse keep whatever shape a hand-edited or corrupt `activity-days.json` / `activity-cursor.json` holds: a row with a number for `d`, a `u` that is a string, `ko` as an array, `k` holding numbers, a cursor that is an array. Some of these make a later `addEvent` throw (a string `u` in strict mode) and the agent's reader stops for that scan; an array `cursor` silently loses every entry on save. | Shapes no writer of these files ever produced are normalised on load: a row whose `d` or `a` is not a string, or that is not an object, is dropped (a `null` row still reads the whole file as empty, as today); a non-string `b` is an empty bitmap; a non-object `u` is `{}` and a non-number count in it is 0 (keys written `i,o,cw,cr[,r]`); non-string `k`/`ss` entries are dropped, a non-array `ss` is empty, a non-object `ko` is `{}`; a `ko` value other than `[o, r]` or a number is kept as its JSON text and reads as "no baseline"; a non-object cursor is `{}`, a non-object entry or a `cx` without a string `sid` is dropped. The `cx` keys are written in one order (`sid, fork, skip, sub, parent, m`, TypeScript's for a rollout read from its first line). A model literally named `__proto__` is an ordinary key (D12's rule). The upload's day sort is by bytes, `localeCompare` only differs for agent names outside lowercase ASCII (none exist). | Only a hand-edited or corrupt file reaches any of this; the typed state is what keeps the scan to a few MB (NOM-224). Proposed by M8 (NOM-229). |
| D51 | An event dated before year 1000 makes `addDays` call `toISOString` on an invalid date: the RangeError stops that agent's reader for the rest of the scan. One past year 9999 is bucketed under a malformed day (`+010000-01`…). | An event whose local date is outside years 1000–9999 is refused (not counted), like one outside `Date`'s range. | Only a hand-made transcript has such a time; no file can make a reader stop counting. Proposed by M8 (NOM-229). |
| D52 | Activity times go through `Date.parse`, which also takes the JS engine's legacy formats and reads a date-time with no offset as local time; a non-string value is `String()`-ed first. A SQLite id that is a number reaches `createHash().update(number)`, which throws and stops the reader. | D26's rule for every activity time (Claude and Codex `timestamp`, Devin `started_generation_at`/`created_at`): only the ECMAScript format, else unknown (the event is skipped, as an unparseable one is today). A non-text SQLite id counts by its printed form. | Real agents always write `…Z` ISO times and text ids; the real-data differential (owner's Mac, 30 Nov) found no event that differs. Proposed by M8 (NOM-229). |
| D53 | A transcript line is held in memory whole however long it is; a `.jsonl.zst` is decompressed into memory whole; a recursive listing walks any tree (it ends only on `ELOOP` or an error). | A line over 64 MiB is skipped (and consumed); a `.jsonl.zst` is streamed (decoded once to check it, again to feed it: a corrupt file still feeds nothing), with libzstd's default 128 MiB window limit; a listing past 200 000 folders or 2 000 000 entries counts as failed (no files, like any other listing error). | Bounded memory (RUST-STYLE 1, 6): a planted giant line or tree cannot balloon the helper. Real lines are a few MB, real trees a few thousand entries. Proposed by M8 (NOM-229). |
| D54 | `db.all()` loads a whole table before any row is counted, so a read error part-way (a corrupt page) drops the table's every row for that scan. | Rows are streamed: the rows read before the error count. Also, the `immutable=1` fallback opens a percent-encoded URI (TypeScript spliced the raw path, so a path with `%`, `?` or `#` named another file). | Memory (an OpenCode `data` column is never all in memory at once) and correctness; counting is idempotent, so the next scan reads the same rows again. Proposed by M8 (NOM-229). |
| D55 | `activity-days.json` is read whatever its size. | A file over 1 GiB is not loaded and the cycle does nothing that hour (it is never replaced by an empty state). State files follow D16 (a link at `activity-days.json` reads as absent). | A real file is a few MB (2.3 MB on the owner's Mac); a giant one is corrupt or planted, and starting over would overwrite the history. Proposed by M8 (NOM-229). |
| D56 | The pairing page's CSP `connect-src` is `new URL(workerURL).origin`; a worker URL the WHATWG parser refuses throws there, after the pending config is written, and `pair` dies with a stack trace. | Such a URL gets `connect-src 'none'` (the page's live status poll is then blocked; the QR and code still work). | Cannot happen in practice: `/pair/start` already succeeded against the same URL. Proposed by M9 (NOM-230). |
| D57 | `status-cmd` counts a session record that does not read or parse as an object (`null`, a number, an unreadable file) as Claude's, although its comment says such a record is attributed "to nobody"; and it reads the agent files (hooks.json, config.toml, Devin config and lock, the OpenCode stub), the session trace and the records whole. | Copied as is for the attribution (owner: count it for nobody, or fix the comment). Reads are bounded: agent files and the trace at 4 MiB, records at 16 MiB; a larger file reads as absent (state files also refuse links, D16). | Only a corrupt or planted file differs. Proposed by M9 (NOM-230). |
| D58 | `opencode-update` reads the OpenCode stub and the checkout's `plugin.json` whole, through a link, whatever their size; a FIFO in the stub's place blocks the command. | Both are read up to 1 MiB, still following links: a stub over the limit reads as "exists but is not a Nomo stub", a manifest over it as "no readable manifest"; a stub that is not a regular file is skipped like an unreadable one. | Bounded memory on files a stranger can write; a real stub is two lines. Proposed by M9 (NOM-230). |
| D59 | Where a command dies of an uncaught exception (`pair wait` given a 2xx `/pair/status` answer that is not JSON; `pair` unable to write `config.json` or `pair.html`, or a worker URL too long for a v10 QR), Bun prints a stack trace on stderr and exits 1. | The same exit 1 and the same stdout, with one plain stderr line (`nomo pair: <what failed>`) instead of the stack. | A user-facing command should not dump a stack. Proposed by M9 (NOM-230). |
| D60 | `reset` keeps a session record whose `pid` is 0 or negative: `process.kill(0, 0)` addresses our own process group and `kill(-1, 0)` every process we may signal, so `pidAlive` says live and the record survives every reset (the panic button never clears it). | Built (owner's yes, NOM-236): a pid of 0 or below is no process, so `reset` clears the record, like D32's hold markers (`commands/reset.rs` `js_pid_alive`). TypeScript unchanged: 2.5.5 deletes it. | Only a hand-made or corrupt record has such a pid, and `reset` is the panic button for exactly such rows. `the_sweep_clears_corrupt_pidless_provisional_and_dead`, BS-NEW-131. Proposed by M9 (NOM-230). |
| D61 | `reset` reads `watchdog.pid` and every session record whole; `pair`'s `/pair/start` and `pair wait`'s `/pair/status` answers are read whole. | `watchdog.pid` up to 4 KiB (larger: a stale pidfile, removed, nothing killed) and records up to 4 MiB (larger: corrupt, cleared); a relay answer over 1 MiB is a transport failure (`Could not reach the worker …` / a network retry), the relay client's existing cap. | Bounded memory; real files are bytes to a few KB. Proposed by M9 (NOM-230). |
| D65 | An OpenCode approval hold runs inside the OpenCode server, so its `.hold` marker's `pid` (and the marker blob's `dbg` breadcrumb) is the OpenCode server's pid. | The hold runs in `opencode-bridge`: the marker's `pid` is the bridge's. The session record's `pid` stays the OpenCode server's (`hello.pid`). | The marker then dies with the process that can finish the hold: if the bridge dies, its holds are gone and the helper's stale-hold prune removes their markers. Proposed by M10 (NOM-230). |
| D66 | An unpaired OpenCode costs one `config.json` read at start-up. | The plugin starts the bridge once to ask (`hello`); unpaired, the bridge exits at once and the plugin stays inert. | The plugin carries no engine, so it cannot read the pairing itself. One short process start per OpenCode server start (measured 4.4 ms p50 for the binary's unpaired hello round trip; `run.sh` adds its usual floor, section 1). Proposed by M10. |
| D67 | The 2.x phone reply/interrupt pump (1 s) runs in the plugin and treats a session it has never seen as its own after one `ctx.session.get` lookup (`owns()` adopts it). | The bridge announces the files of every session whose record is its server's (agent `opencode`, `pid` = the server's), and consumes them only when the plugin instance that knows the session claims it (`take`); a session first met through a phone command is not adopted. A restarted bridge knows the same sessions from their records, idle ones included. | Ownership must be settled before anything is consumed (two servers, or two folders of one server, share the folder), and only the plugin knows which instance a session is. The phone can only command rows that frames opened (which wrote their records), and it re-sends a message until it sees a receipt. Proposed by M10; the claim rule and record ownership after review (NOM-257, NOM-258). |
| D68 | After a tick that delivered phone replies, the row is repainted once per session (`published`). | The row is repainted after each reply's receipt. | Replies arrive as one event each. Two replies within the same second cost one extra frame. Proposed by M10. |
| D69 | The OpenCode hold uses the pairing read when OpenCode started (`ctx.config`), and the plugin's trace sink rotates `permission-trace.log` once per OpenCode process. | The shared hold reads `config.json` when it starts (like every hook's hold), and rotates the trace once per hold (like every hook); the bridge's own lines rotate once per bridge. | One hold, one code path (`run_hold`). A pairing redone while OpenCode runs is used by the next hold instead of the old key; the trace stays under its 256 KiB cap either way. Proposed by M10. |
| D70 | The plugin's in-memory sets (known sessions, holds) are unbounded, and anything it hands the engine is in-process. | Bridge lines are at most 1 MiB; at most 64 holds run at once (more answer fail-open at once: OpenCode's own prompt); 4,096 owned sessions, 64 directories. A trace event from the plugin is written only if it is a flat object of at most 32 scalars. | Bounded memory and typed, size-limited parsing of every bridge message (RUST-STYLE 1 and 6). Real use is a handful of each. Proposed by M10. |
| D71 | The card resolve (`POST /v1/cc/decision/resolve`) from the plugin sends `content-type` first, then the three pairing headers. | The bridge uses the hold's resolve request: `x-cc-pairing, x-cc-auth, x-cc-version, content-type`. | One request builder per route. HTTP header order carries no meaning and the worker reads the same four headers. Proposed by M10. |
| D72 | With no client seam, the plugin replies to OpenCode's `serverUrl` with `fetch` (2 s abort). | It replies with `node:http(s)` (`POST`, the same JSON body and `content-type`, a bodyless reject without one, destroyed after 2 s). | The bundle that stays inside OpenCode carries no `fetch(` at all (BS-AG-702), so it can never grow a relay request back. The fallback is only taken when OpenCode's SDK has no `_client` seam. Proposed by M10. |
| D75 | `run.sh`'s shim upkeep reads `hook-shim.stamp` through a symbolic link, and `-x` follows a linked shim. | The engine's twin of that upkeep (`hook/shim_upkeep.rs`, plan 4.1) reads the stamp as a state file (D16): a link, or anything but a regular file, reads as no stamp. The install then replaces the link itself with a real file (atomic rename), never writing through it. A dev build (`NOMO_DEV_BUILD`) skips the upkeep unless `NOMO_DEV_UPKEEP=1`. | State-folder rule (RUST-STYLE 6). No install of ours creates a link there. The dev gate keeps a hand-run dev binary from taking over the user's real stamp. Proposed by M11 (NOM-245). |
| D76 | `run.sh` resolves a JavaScript runtime (PATH, fixed paths, the `runtime` cache, a login-shell probe, a negative cache) for every launch. | In the engine tree, `run.sh` execs `bin/nomo-<platform>` and resolves no runtime. The resolution lives on only in its TRANSITION block (the TypeScript engine, `NOMO_ENGINE=ts` or no binary), which M13 deletes, so BS-AG-01…08 run under ts only. Without a binary, a hook exits 0 in silence; a command prints `Nomo has no engine for this system (<os> <arch>).` (exit 1), or a `!`/`→` pair when the file is there but cannot run. | Plan 4.1: there is no JavaScript engine to start. The `runtime` cache file stays on disk for old `run.sh` copies (5.5). Proposed by M11 (NOM-245). |
| D77 | The undelivered-done net stands down while the courier owns the session as of its last scan (`courierOwns`) and for a 4 s grace after the record's `ts`; it does not look at `outbox/`. A hook's done frame queued after that scan is beaten by the net's own done, sent with a NEWER `ts`, and the relay drops the hook's frame as stale. Seen in the Rust engine under pressure (NOM-246: 1 in ~740 Codex `Stop`s, the net re-sent 8 ms after the hook wrote its frame); TypeScript's slower sweep did not show it in the same run, but has the same gap. | The net uses the same live owner check as the greet beat (D38), one shared function in both engines (`helper/nets/mod.rs` `courier_owns_now`; `cc-watchdog.ts` `courierOwnsNow`): the courier's last-scan state OR a frame file of the session in `outbox/` right now. Implemented in BOTH engines on the 2.5.5 line. | Visible only as the hook's done no longer being dropped as stale (the phone gets the hook's own done frame, not the helper's rebuild). Proven by BS-TR-403 (the hook's done frame lands after the courier's pre-sweep scan and before the sweep), which fails in both engines with the live check removed. Deliberately limited to the greet and the done net: those are the sends where the role decides what the phone shows (a done frame's role decides the phone's "Task finished"); the update-debt net and the retire/reap gates keep the last-scan check. Proposed by M6, architect-requested; the owner reviews. |
| D78 | Every net re-sends a done as a watchdog `op:"done"` and acts on any 2xx as delivered. When the relay has NO row for the session, the worker answers `{dropped:"watchdog-restatement"}` (no resurrection from bookkeeping, `cc.ts` `driveCCEnvelopeCore`) and the turn is lost for good. That happens when the hook's start failed too: the done record replaces the record that carried the start's `updatePending`, so only the done debt is left, and the watchdog done for an unknown session is dropped. A settle of a working row whose start never landed loses it the same way. Antigravity is hit hardest: its keep-alive throttle (15 s) makes a short turn just a start and a done, and it has no end frame to fall back on (NOM-246 pressure round 3, relay 503 for 30 s: 14 Rust and 15 TypeScript Antigravity sessions never reached the relay; every one of them got exactly one 200, the dropped watchdog done). | ONE shared poster for every net's watchdog done (the undelivered-done net, the idle reap and with it the Antigravity settle tick, the interrupt net, the plan-picker settle and the idle-provisional corrective): on a 2xx whose body says `dropped:"watchdog-restatement"`, it introduces the session first, a watchdog `op:"start"` with a fresh working blob (a watchdog start for an unknown id is discovery, which the worker accepts), then the same done again with a `ts` strictly above the start's. The net acts on the LAST POST's outcome, with its own settle, retry and caps. One `reintroduce` trace line for the pair. The nets' owner checks (D38, D77) run before the done is built, unchanged. Implemented in BOTH engines on the 2.5.5 line (`helper/post.rs` `post_done`, `PostDetail::restated`; `cc-watchdog.ts` `postWatchdogDone`, `PostDetail.restated`). | Visible: an Antigravity (or any) session whose start and done both failed now appears on the phone once the relay recovers, and ends done. The done is a working → done transition, the same frame a Claude done re-send is, so "Task finished" behaves as it does for Claude. Two extra POSTs, only when the worker says it has no row. Proven by BS-WDB-410 (done net) and BS-WDB-413 (settle tick), which fail in both engines without the re-introduction, and BS-WDB-411 (a relay that holds the row gets no second start); pressure round 3 re-run: 0 Antigravity sessions missing from the relay in either engine. Cases whose done or settle assumes the relay holds the row now seed it (BS-WDB-01/02/03/07/08/09/34/40/43/46/57/62, BS-WDA-23/25/26/30/35/36/47/62/63, BS-AD-08/09/33/54, BS-AG-353); their assertions are unchanged. Proposed by the NOM-246 fix (finding 4); the shared poster is the architect's call; the owner reviews. |
| D79 | The undelivered-done net re-posts a done debt at most 5 times (`PENDING_DONE_MAX_ATTEMPTS`, one per sweep, about 25 s), then drops the debt and pins the record settled. A relay outage longer than that right after a Stop leaves the relay on the turn's last working state: the phone shows "working" until the idle-done retire 75 minutes later, for every agent (NOM-246 pressure round 3: 1 TypeScript Antigravity row; 4 and 1 in the first re-runs). Claude, Codex, Cursor and Devin hid it in the bench only through their end frames. | After `PENDING_DONE_FAST_ATTEMPTS` (5, one per sweep) the debt is kept and each further try waits for the shared resend back-off (the update-debt net's clock and code: 5 s doubling to 60 s, pairing-wide; each slow try feeds it and its trace line carries `backoffMs`; as amended by NOM-264, a slow try also waits out its own doubling on its own count, and feeds the shared clock only with a delivery or a failure that says the relay cannot be reached: no answer, a 5xx, 401, 403, 408 or 429, never a 4xx refusal of its own frame, which used to close the window on every try and starve the stale heartbeats of every session listed after it, BS-NEW-2643). Never capped: the open debt keeps the retire off the row, and the 24 h stale path is the final bound. Implemented in BOTH engines on the 2.5.5 line (`pending_done.rs`, `correctPendingDone`). | Visible: a 30 s (or longer) relay outage right after a Stop no longer leaves the phone "working" for 75 min; the row ends done once the relay is back, for every agent. A dead pairing costs at most one done per minute per pairing. BS-WDB-09, BS-WDB-40 and BS-WDB-53 change from the cap to this rule (each still proves the per-sweep fast tries, the back-off spacing, the watchdog role, and BS-WDB-40 the 24 h bound); BS-WDB-412 (a 30 s outage after an Antigravity Stop) fails with the cap restored, in both engines. The interrupt and idle-reap caps are unchanged (their done is a guess at a state, not a debt). Architect's call (NOM-246); the owner reviews. |
| D80 | On a re-pair the frame store is re-pointed synchronously inside `sync()` and a pass in flight judges the rest of its records against the NEW pairing; a `frames`/`state` long-poll held from before the re-pair is woken later with the new pairing's map (opaque blobs, but the new pairing's session ids and timestamps) and answered under the OLD key it authenticated with. | Every query carries the pairing generation of the key it was authenticated under, and the store answers it only for its own generation: the store catches up with a pending re-point before answering anything, a pass planned under the previous pairing is dropped and re-run (same outcome as TypeScript's recompute), and a held poll from before the re-point is answered at once with an empty slice. `read` reads under the request's own pairing. | NOM-235 boundary: nothing of one pairing is ever served under the other's key, in either direction (the BS-TR-35 failure was the forward direction; BS-TR-501 pins it). Only a phone holding a just-revoked key can tell the difference. Proposed in the LAN re-key fix (M7 follow-up). |
| D81 | The LAN listener accepts any peer and any number of connections; a keep-alive connection that sends junk stays open, and every rejected request writes one trace line (security review F1: one unauthenticated client held 400 connections and grew the trace ~650 KB/s). | (1) **Local peers only:** loopback, RFC 1918 (home routers; the iPhone hotspot's 172.20.10/28), link-local 169.254/16 (a cable or ad-hoc link without DHCP), the shared/CGNAT 100.64/10 (some carrier hotspots, and Tailscale-style overlays whose addresses the host hint advertises), IPv6 ULA and link-local, and ANY address on a subnet this computer is attached to (campus and office networks that hand out public addresses on the LAN; the interface list is read only for such a peer). Anything else is closed unread. (2) **Caps taken before a byte is read:** 64 loopback connections (the holds' `answer-poll`), 64 network connections and 8 per network address. Over the per-address cap the connection is closed unread. A FULL class budget first evicts its oldest connection that has never carried an authenticated request (seal opened, fresh, not a replay; traced `{event:"lan",result:"drop",why:"evicted"}`) and admits the newcomer; only a budget full of authenticated connections closes the newcomer unread (NOM-264: the caps alone let one device with 8 addresses, or any local process on loopback, hold every place with idle connections renewed every 5 s, keeping the phone's and the holds' connections out). (3) Every `400` carries `connection: close`. (4) Rejections and dropped connections share a budget of 20 trace lines per minute (`{event:"lan",result:"reject"|"drop",why}`), then one `{event:"lan",result:"reject-summary",rejected,dropped}` per window, written by the next event or the listener's minute tick. | Disk, descriptors and memory are bounded with no key needed (`lan/guard.rs`; `a_junk_flood_is_capped_closed_and_never_grows_the_trace`, BS-NEW-122), and a stranger who cannot authenticate can no longer keep the phone or a hold out by filling a budget: it only ever pushes out other unauthenticated connections, while the phone's long-polls and each hold's poll connection authenticate on their first request and keep their place (`eight_addresses_cannot_hold_every_network_place`, `idle_loopback_connections_give_way_to_a_hold`, BS-NEW-2645). The caps still hold first, so every bound above is unchanged. Residue: a flood that opens a whole budget of new connections inside the few milliseconds between the phone's connect and its first request opening can evict that one fresh connection; the phone's next request reconnects and the relay leg never stops (reserving places for an address that recently authenticated would close it). Peer filter trade-off, owner please confirm: a phone and Mac on DIFFERENT public subnets of one routed network (a campus with separate Wi-Fi and wired ranges) lose the LAN fast path and fall back to the relay, which is the LAN design's normal failure mode; a peer that can only reach the port across the internet (a Mac with a public address and no firewall) is refused. The trace's first 20 lines a minute still name each reason, so the behaviour cases (BS-TR-30..33) and a field diagnosis read the same. Security review F1. |
| D82 | The LAN outer-nonce replay set holds 512 nonces, first in first out, shared with the holds' loopback `answer-poll` (~3.3/s per hold), which churns it faster than the 150 s window: a replay could be accepted while still fresh. | Each nonce is kept until `ts + 120 s + 30 s` (no copy of its envelope can pass the freshness check after that), in two windows of 4,096 live nonces each, one for the phone and one for loopback; a nonce is checked against both. A full window REFUSES the new request (`why:"replay-full"`) instead of forgetting a live nonce. A hold's loopback `answer-poll` is fresh for only 10 s (+2 s future skew; the op exists only on loopback, sealed by a process on this machine as it goes out and checked against the same clock), so its nonce is kept 12 s (NOM-253: kept 150 s, nine holds polling together filled the loopback window in ~137 s, every poll was then refused as `replay-full`, each hold's LAN leg retired after five, and a LAN answer was lost whenever the worker leg missed it too). The 64 holds the loopback budget admits (D81) keep at most 64 × 40 = 2,560 live nonces, so the window never fills and neither the 4,096 bound nor the no-eviction rule changes. Phone ops keep 120 s + 30 s. Holds of every engine seal `ts` with the current clock, so mixed versions are unaffected. | A replay inside the window is always refused (`a_replay_is_refused_after_heavy_answer_poll_churn`). The holds never fill it (`the_most_holds_the_listener_admits_never_fill_the_loopback_window`, which fails with the 150 s keep; `an_answer_poll_is_fresh_for_ten_seconds_and_a_phone_op_for_two_minutes`). This is a tightening: a loopback poll older than 10 s, which no hold sends, is now `stale`. Only an authenticated, fresh envelope reaches the window, so only a key holder can fill it. The outer window still starts empty when the helper restarts (as in TypeScript), but no longer when the same key comes back after a sweep without a LAN config (unpaired or free mode for a moment): the set belongs to the key and is reused (NOM-265, `a_replay_is_refused_after_the_same_key_goes_away_and_comes_back`); a replay through it after a restart reaches only ops with no effect, because the one op with an effect, `command`, is refused by its inner nonce, now kept on disk (D85). No start-time floor on `ts`: it would break BS-TR-32 and every phone whose clock runs behind. Security review F5. |
| D83 | A trace file is emptied above 256 KiB once per process: bounded only because hooks are short-lived; the helper (days long) and its writers (sweep, courier, LAN listener, Codex supervisor) only append. | Every trace write checks the open file's size (the `fstat` the append already made) and empties it first when above 256 KiB. | No path can grow a trace without end (`a_long_lived_writer_never_grows_the_file_past_the_cap`). A hook sees exactly what it saw before. Security review F1. |
| D84 | A decrypted phone answer is read leniently: unknown keys are ignored, so the only thing that stops a Mac-sealed blob (a full-text upload carries the live hold's `requestId`) from being decided, if a compromised relay replays it as the answer, is that it has no `decision`. The LAN listener and the hold's loopback reader tell a request from a response only by which keys they require. | A phone answer is a CLOSED schema: `requestId, decision, message, ts, answers, mode, other, notes` (iOS `CCDecisionAnswer`, every schema version). An opened object with any other key is not an answer: the hold traces `answer-foreign` and releases (the agent asks on the computer), the Codex relay reports "not a phone answer". A LAN envelope carrying `reqNonce` is not a request; a loopback reply carrying `nonce` or `op` is not a reply. | Domain separation the frozen wire cannot add with AAD (plan 5.3). Every Mac-sealed message carries a key outside the set. A new phone field must be added to the set in the release that reads it (the phone sends newer fields only to a plugin that advertises them). `only_a_phone_shaped_answer_is_an_answer`, BS-NEW-120. Security review F6. |
| D85 | The phone-command nonce set (`seenCommandNonces`, 512, first in first out) lives in memory: a helper restart empties it, so a command captured on the Wi-Fi or re-delivered by a compromised relay could run a second time in the 150 s after a restart (security review F5, the restart gap). | `<CC_DIR>/command-nonces.json` (0600, atomic): `{"v":1,"nonces":{"<sha256 hex of the nonce>":<expiry ms>}}`, each kept until `ts + 120 s + 30 s`. Loaded at helper start with expired entries dropped; a missing, oversized, linked or unparseable file starts empty with one `{event:"command-nonces",result:"empty",why:"absent"\|"corrupt"}` trace line and never stops the helper. At most 512 live nonces; a full set refuses (`replay`, `why:"full"`). The set is saved BEFORE the command acts; a set that cannot be saved refuses the command (`why:"unsaved"`). TypeScript is unchanged: 2.5.5 deletes it. | A command can never run twice, restart or not (BS-NEW-123; `helper/command_nonces.rs` tests; fuzz target `command_nonces`). Rewritten once per accepted command, about 45 KB at most; commands are user taps, so nothing touches a hook or an idle sweep. Hashed, so the file holds nothing a command carried. |
| D86 | Programs are run by bare name (`codex`, `osascript`, `herdr`, `git`, `xdg-open`, `open`) through `execvp`, which reads an empty or relative `PATH` entry against the current folder, and the helper inherits the spawning hook's folder: the agent's project. | One resolver (`base/program.rs`): the first executable regular file on an ABSOLUTE `PATH` entry, else the spawn fails as before (`ENOENT`). `agy` uses it too; macOS `open` is `/usr/bin/open`. `osascript` is not pinned to `/usr/bin` because the behaviour suite substitutes it on `PATH`. The helper's first action is to move into its own state folder (`/` if that is missing), after anchoring a relative `NOMO_CC_DIR`. | A repository cannot plant a program the helper runs (BS-NEW-121; `relative_and_empty_path_entries_are_never_searched`). Hooks and holds run no program by name. Security review F3. |
| D87 | Antigravity's exact-retry ticket (a phone Allow on a shell card) ignores `BypassSandbox`: for 90 s the same command re-sent unsandboxed is auto-approved with no card. | The sandbox switch is part of the ticket key, in BOTH engines (TypeScript fixed on the same line, dist rebuilt): an approval covers only the escalation it was given; the unsandboxed retry gets its own card. | A prompt-injected model could otherwise turn an approved sandboxed run into an unsandboxed one the user never saw. The pass now only covers an identical re-send. The card does not say "outside the sandbox" (open question for the app team: the model's `toolSummary` is the only caption today). BS-AG-197. Security review F4. |
| D88 | `atomicWrite` creates a missing parent folder with the umask (0755 by default), so a state folder a hook made before `run.sh` first ran its `chmod 700` was world-listable. | Every folder `fsx::atomic_write` (and Cursor's ignore markers) creates is 0700; an existing folder keeps its mode. A state folder that existed when the process started (`fsx::keep_state_root`, set by the entry guard and Nomo Desktop) is never created again: only folders below it are, so one removed under a running helper, hook or Desktop (an uninstall, the user's delete, a swap) stays gone and the next write fails `NotFound` (BS-NEW-128). Desktop's keeper then watches the folder's parent, so the `nomo pair` that makes it again wakes it at once, with no polling. | RUST-STYLE 6: "0600 files in a 0700 folder", now true by construction. Security review I1. |
| D89 | An unpaired LAN listener refuses before any AES work, so its `unpaired` 400 is measurably faster than a `decrypt` 400. | While unpaired the body is opened under a random throwaway key first, so both rejections cost the same AES-GCM work. | The opaque 400 hides "no pairing here" in its timing too. A microsecond per rejection. Security review I4. |
| D90 | The LAN hint's host list is whatever `os.networkInterfaces()` returns: the runtime (libuv `uv__ifaddr_exclude`, Bun's node:os the same) lists an address only when its interface is UP and RUNNING, and calls it `internal` by the interface's IFF_LOOPBACK flag. The rule lives in the runtime, not in our code. | The same rule, written out (`lan/hint.rs` `advertisable`, unit-tested with down, up-not-running, running-not-up and loopback-alias entries) over `getifaddrs(3)` through `nix` (`net` feature only), which hands back each entry's flags. `if-addrs` is gone. | `if-addrs` exposes no flags, so the hint advertised a down interface's address (a Linux runner's `docker0`, 172.17.0.1; BS-TR-44) and judged loopback by the address (a `lo0` alias like 10.200.10.1 would have been advertised). `if-addrs` 0.15's `is_oper_up` is IFF_RUNNING alone, which still lists a macOS `utun` that is RUNNING but admin-down. No behaviour difference from TypeScript; the row records where the rule now lives. |
| D91 | A new helper writes its pidfile over a live outranked helper at once; the hook SIGTERMs that helper in the same breath. | The takeover waits until the outranked helper has released the pidfile or died, at most 1 s (`TAKEOVER_WAIT`, polled every 5 ms), then claims; a holder that never lets go is taken over at the bound, as before. | Every shipped release (`releaseSingleInstance`, frozen in 2.5.3) reads the pidfile, then unlinks it if it names itself: two steps. The Rust helper starts in about a millisecond, so its claim could land between the two and be unlinked, and the new helper then left as ownerless at its first iteration: no helper at all until the next hook (BS-NEW-03, 1 in 6 Linux runs; deterministic with a 30 ms gap put into the 2.5.3 release). Node's tens of milliseconds of start-up hid it in TypeScript. The wait is normally a few milliseconds, because every signal handler releases first. |
| D92 | On SIGTERM/SIGINT the handler releases the pidfile and stops the bridge and the LAN listener at once, and the iteration in flight runs on until the 250 ms exit timer (or the next ownership check) ends the process: a POST the relay already answered still gets its record written. | The helper used to drop its loop at the signal, mid-await, losing that write. Now: if the loop is waiting in its pause (nothing in flight) it is dropped at once as before; otherwise it runs on until it reaches the pause, at most 250 ms after the signal, and only then are the services stopped and the pidfile released; the exit is still 250 ms after the signal at the earliest. | BS-WDB-02, 1 of 3 runs on Intel CI: the case SIGTERMs the helper once the relay has the done, and the done was delivered while the record stayed `op:"start"` with `awaitingPrompt`, so the next helper sends it again. The case now answers that done 100 ms late, so the stop always lands mid-POST. The release and LAN stop wait for the work in flight, not just the write, because a successor waits for the release (D91) and then rebinds the persisted LAN port. |
| D93 | The ownership and link guard (`outboxDirProblem`, NOM-235) covers only `outbox/` and `outbox-locks/`. Everything else in `~/.config/cc-status` (the trace appends, the permission trace, session records, hold markers, the pidfile, the command-nonce file, the hook shim) is used whoever owns the folder, and a folder in it that is a link is followed: a hook or helper run as root (an agent under `sudo` that keeps HOME) writes wherever such a link points, into a folder its user can swap at will. | ONE GUARD, applied by `cli::run` before any entry reads or writes there (`StatePaths::guard` → `fsx::secure_own_dir`): the state root, then `sessions/` and `cursor-ignored/`, must each be a real folder (opened `O_DIRECTORY\|O_NOFOLLOW`, then `fstat` on that descriptor) owned by the process's uid (`Seams::state_uid`: `NOMO_TEST_UID`, else `getuid()`). Below it every open already refuses a link at its last component (D16 reads, `O_NOFOLLOW` appends, `O_EXCL` temps renamed over the name; `pair`/`unpair`'s `config.json` read now joins them, and the shim upkeep no longer `chmod`s the folder by name). ON A VIOLATION NO ENTRY USES THE FOLDER: a hook drains stdin, prints nothing and exits 0, so the agent behaves as if Nomo were unpaired (an approval hook gives no opinion and the agent asks on the computer; Antigravity's wrapper still gets its one fallback line); `cc-watchdog` and `opencode-bridge` exit at once; `pair`, `unpair`, `reset`, `status-cmd`, `opencode-update` and the approvals switch print `Nomo can't use <folder>: <why>. Nothing was changed.` and exit 1. Nothing is traced (the trace lives in the folder that failed). The helper, which lives for days, re-checks at the top of every iteration, with its pidfile: the folder must still pass the guard and still be the folder it started in (`fsx::dir_id`), else it stops as an ownerless helper. `outbox/` and `outbox-locks/` keep their own guard, whose answer is a direct upload (TR-154). TypeScript unchanged: 2.5.5 deletes it. | Security (NOM-236, the M12 gate that missed it): a root process never writes into a folder its user can swap, and no read or write in the state tree goes through a link. Behaviour change: under `sudo claude` with HOME kept, the phone no longer sees that session (TypeScript uploaded it directly); the user's own sessions are unaffected. Cost: one `lstat` per folder, three per entry (measured on the owner's Mac: 2.3-3.1 µs per start, against 31-37 µs when each folder took an `open`+`fstat`+`close`, so a folder is opened only to tighten it), the same per helper iteration. A relative state root (`NOMO_CC_DIR=rel`, testing only) is refused the same way (`state:relative`): it would name a folder in the agent's project. `run.sh` skips its shim upkeep and both atomic-write helpers when the state folder is a link, so it never `chmod`s a link's target or writes into it (BS-NEW-135); the guard's folder list stays three. NOM-266: both spell the root the same way, trailing slashes stripped once (`lstat("<link>/")` resolves the link, so `NOMO_CC_DIR=<link>/` used to pass the link check), and `run.sh` refuses a relative root as the engine does (BS-NEW-283). `run.sh` makes its `engine-ok<root>/bin/` stamp folders one level at a time, each a real folder of ours, never `mkdir -p` through a link planted at any level (BS-NEW-284), and its `--version` probe has a 10 s limit (a watcher subshell's `sleep`, as POSIX sh has no built-in timer; BS-NEW-286). A folder another user owns is explained as what it usually is, a leftover of an earlier run under `sudo`, with `sudo chown -R "$USER" <folder>` as the remedy (BS-NEW-280), and a log file of another user's in the folder is replaced, never silently skipped, even root's 0600 one that cannot be opened at all (an `lstat` of the name says whose it is; a link or FIFO is never touched) (`a_foreign_log_is_replaced_not_skipped`, `an_unopenable_foreign_log_is_replaced`). Ceiling: see D97. BS-NEW-124, BS-NEW-128 (BS-TR-66's and BS-TR-67's foreign-owner steps expect this under rust); `secure_own_dir_refuses_links_files_and_strangers_and_tightens_ours`, `the_guard_checks_the_root_then_its_folders_and_tightens_them`, `a_state_folder_swapped_under_the_helper_is_not_kept`. |
| D94 | A state folder of ours that other users can enter is used as it is. With umask 002 it is group-writable, and on macOS every local user is in `staff`, so anyone could replace an entry. `run.sh`'s `chmod 700` runs only when it (re)installs the hook shim. | The guard (D93) tightens the root, `sessions/` and `cursor-ignored/` to 0700 when any group or other bit is set, with `fchmod` on the descriptor it opened (a swapped name is never chmodded, a link never followed), root first, before anything is read, and the entry carries on. A folder it cannot tighten counts as unreadable (D93). Files keep their modes (plan 5.1 lists the umask ones), because no other user can open or swap a file inside a 0700 folder. TypeScript unchanged: 2.5.5 deletes it. | Tighten rather than refuse: a user with umask 002 keeps working, and once the root is 0700 the `staff` group cannot reach any entry, let alone swap one. Nothing is traced (the new mode is visible on disk). The helper's per-iteration guard (D93) re-tightens a folder loosened while it runs. BS-NEW-125; `secure_own_dir_refuses_links_files_and_strangers_and_tightens_ours`. |
| D95 | The activity listing (`listFiles`: `readdir(dir, {recursive: true})`) follows links inside the Claude and Codex roots (under Bun a loop's `ELOOP` drops the whole root), and `scanFile` decodes a whole `.jsonl.zst` with `zstdDecompressSync` on the helper's event loop. | `scan::list_files` walks breadth first through real folders only: a link inside a root is listed by name and never walked into (the root itself may be reached through a link, the deliberate case of a linked Claude `projects` folder); a link to a FILE with a matching name is still read through, regular files only, as TypeScript did, because skipping it would drop a user's linked transcript; D53's caps (200,000 folders, 2,000,000 entries) still empty the listing. A `.zst` rollout is decoded streamed and to at most `MAX_ZST_DECODED_BYTES` (256 MiB, the fork-parent read's cap, now one `scan::Capped` reader for both): past it the file feeds nothing, like a corrupt one, and is recorded in the cursor at its size, so later cycles skip it until it is rewritten (another size or inode) instead of decoding up to the cap every hour. Every decoder caps the window a frame may reserve at `MAX_ZST_WINDOW_BYTES` (8 MiB; ruzstd's default is 128 MiB): the 273 real Codex rollouts on the owner's Mac use at most 2 MiB (zstd's default level), and 8 MiB still covers zstd levels up to 19. Both run inside the activity cycle, which runs on `spawn_blocking`, one cycle at a time (`helper/services.rs` `spawn_cycle`), never on the helper's loop. TypeScript unchanged: 2.5.5 deletes it. | A planted link can no longer walk the scan out of the agent's folder or round a loop, and a few KB of zstd cannot buy unbounded decode time; LAN answers and approvals never wait on a scan. Real data is counted as before (the owner's data: identical `activity-days.json` from both engines, `compare-ccusage` unchanged). A transcript reachable only through a link inside a projects folder no longer counts, as BS-AD-57 already required for agent-mode roots. BS-NEW-126; `listing_is_breadth_first_never_walks_a_link_and_fails_whole`, `a_zst_rollout_is_decoded_only_up_to_the_cap`, `a_frame_asking_for_a_window_past_the_cap_feeds_nothing`. |
| D96 | `status-cmd` never looks at how many Nomo lines an agent's config holds. Re-running 2.5.4's Cursor or Devin installer after 2.5.5's adds 2.5.4's line beside 2.5.5's (2.5.4 knows only its own shape), so every hook on that event fires twice and a Devin approval shows two phone cards; nothing says so. | (1) `status-cmd` adds a problem to the Cursor or Devin section when one event of `~/.cursor/hooks.json` or Devin's `config.json` holds more than one Nomo entry, of either shape: `! Nomo's hooks are installed twice in <agent> — …`, with `→ run bunx nomo-ai --ref main --<agent> (it keeps one), then restart …` and the docs anchor `sessions/troubleshooting#hooks-installed-twice` (`--ref main`: after a roll-back `~/.nomo` may still be the 2.5.4 checkout, whose installer adds the line instead of removing it). An entry counts only when the installer calls it its own (`isOurs`: the same command rules, and for Cursor no key but `command` and `timeout`), so the fix always removes what was counted. The rules live once in `agents/installer_lines.rs` (the Devin stand-down's matcher moved there). (2) `cursor-install.mjs` now also drops a second copy of today's own line (it already dropped other roots and 2.5.4's shape); `devin-install.mjs` already kept one. Covered for every shape that leaves two lines: 2.5.4's run.sh line beside 2.5.5's direct line, two direct lines, two run.sh lines. Antigravity is not checked: its installer owns one named block, which cannot appear twice. | NOM-247. The phone sees the symptom whatever runs on the Mac (the app dedupes the cards); this is the Mac half for 2.5.5 and later. A Devin config with comments (JSONC) reads as no duplicate (ceiling noted in code; the installer writes strict JSON). BS-NEW-132, BS-NEW-133; `installer_lines` unit tests; fuzz target `agent_files`. |
| D97 | (No TypeScript counterpart: TypeScript has no whole-folder guard.) | KNOWN LIMIT, not fixed in 2.5.5: the guard checks the folders by name at an entry's start (and each helper iteration), and every later open is again by path. A folder swapped between the check and a use is not caught by the check, and `outbox_dir_problem` likewise `lstat`s by name (with `uid: None` on the paths that only ask about links). Reaching the state folder at all takes write access to its parent (`~/.config`) or being root; a hook lives milliseconds, and the helper is bounded to one sweep by D93's folder identity check. | Security read F3. The upgrade path: open the root once (`O_DIRECTORY\|O_NOFOLLOW`), keep the descriptor, and make every state-file open relative to it (`openat`, through `rustix::fs`, already a dependency), so a swapped name can never redirect an open. That rewrites every state-file access, so it is a later release's work. |
| D98 | A state file is read, and the trace appended to, whoever owns it; the installed hook shim counts when `[ -x ]` says so (through a link) and its stamp matches. So a folder that was open to other users (umask 002: group-writable, and every macOS user is in `staff`) may hold another user's regular `config.json` (their url and key: events sealed to their phone, their phone answering the prompts) or their `hook-shim.sh` with a matching stamp, and tightening the folder afterwards (D94) locks the plant in. | (1) Every state read (D16) and the trace and fallback-log appends also require the file to be owned by this process's effective uid: one compare on the `fstat` already made (`fsx::open_regular`, `fsx::is_own_regular`). Another user's file reads as absent: `config.json` means unpaired, and `status-cmd`/`pair` say `config.json belongs to another user: it was put there while the folder was open to other users. For your security, Nomo only reads a file you own. Remove it, then pair this computer again.`; a record or marker is absent; a trace is not appended. (2) The shim counts only as a regular executable file of ours (`lstat`, owner, execute bit). (3) When the guard tightens a folder that was WRITABLE by others, it writes one `{event:"state-guard",result:"tightened",folder,from:"0775"}` line per folder, the `folder-was-open` record (`<folder> <old mode>` lines, 0600), and reinstalls the shim whatever the stamp says; `status-cmd` then shows `Folder  was open to other users (state 0775); Nomo has made it private (0700).` and `For your security, pair this computer again: a file another user put there while it was open could still be theirs.`, until `pair` writes a fresh key of ours and deletes the record. A folder that was only readable by others (0755) is tightened silently: nobody could have put anything in it. The helper's per-iteration guard does the same when a folder is loosened while it runs. TypeScript unchanged: 2.5.5 deletes it. | Security read F1 (NOM-236). NOM-266 closed the residual: the hook lines' fallback is now `[ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS"`, so a shim that is not this user's file (followed through a link, as `-O` does) never runs; the lines changed in 2.5.5 anyway (NOM-250), so the Codex re-trust this costs is the one users already face. A forced reinstall that cannot go ahead (a dev build, no HOME, an argv[0] naming no plugin root, a root without `hook-shim.sh`, a failed write) removes a shim or stamp that is not a regular file of ours instead of keeping it, and so does every start. The NOM-266 re-read closed the rest: every slash command and skill (Claude, OpenCode, Codex, Cursor, Devin) now tests `[ -O "$NOMOS" ]` too (BS-NEW-287; the Devin approval matcher accepts the new safe lines and, until the installer runs again, the ones written before), and the shim (rev 8) reads only a stamp of ours and runs only a plugin copy whose `scripts/run.sh` is a regular file of ours, so a newer foreign copy in the cache never shadows ours (BS-NEW-288; the stamp test is pinned by text, as no test can make another user's file with chosen content without admin rights). BS-NEW-285; `a_forced_reinstall_that_cannot_run_removes_a_shim_that_is_not_ours`. macOS ACLs are not checked (mode bits only): an ACL entry granting another user write access to the folder goes unseen. BS-NEW-134, BS-NEW-129; `a_state_file_another_user_owns_is_not_read`, `the_guard_checks_the_root_then_its_folders_and_tightens_them`, the shim upkeep's install test. |
| D99 | (No TypeScript counterpart: TypeScript has no whole-folder guard.) | D-ROW ONLY, not fixed in 2.5.5 (NOM-266): `cli::enter_state_folder` tightens a folder that was writable by others (`fsx::secure_own_dir`'s `fchmod`) and only afterwards writes the evidence (`record_opened`: the `state-guard` trace line and the `folder-was-open` record) and forces the shim reinstall. An entry killed between the two (SIGKILL, a host timeout) leaves a 0700 folder with no record: the next start finds it private, so `status-cmd` never says to pair again and the reinstall is not forced. | Kept: the window is a few microseconds on a path that runs once per loosened folder, and what it loses is advice, not protection: the folder is private from that moment, every state read still refuses another user's file (D98), every start removes a shim or stamp that is not ours (NOM-266), and the hook lines run only a shim of ours. A fix would write the record before the `fchmod` (and delete it if the tighten fails), at the cost of a record for a tighten that never happened; not worth it for 2.5.5. |
| D100 | (No TypeScript counterpart: TypeScript let any hook rewrite any row.) | D-ROW ONLY, not fixed in 2.5.5 (NOM-266 re-read): the cross-agent refusal (`track_session_at`, the entries' own checks, the OpenCode bridge's `send` included; BS-NEW-281, BS-NEW-2821) protects a row that EXISTS. A hook naming an id no row uses yet creates it as its own agent, so the first writer of an id owns it, and the real agent's hooks for that id are then refused as another agent's: that session never shows on the phone until the squatting row ends or is reaped. | Kept: squatting an id takes knowing it before its agent's first hook, and every agent's ids are unguessable (Claude and Codex UUIDs, OpenCode `ses_…`, Devin and Antigravity their own) except to a process that already runs as this user and could write the state folder anyway. What it costs is one session's visibility, never another agent's data: the refused hooks send nothing, rewrite nothing, delete nothing. The upgrade path: tie an id to its agent by something only that agent's hook knows (its transcript path, or the host's pid), and let the row's real owner reclaim it. |
| D101 | (No TypeScript counterpart: TypeScript had no connection budget.) | D-ROW ONLY, not fixed in 2.5.5 (NOM-266 re-read): the LAN admission's eviction (D81, NOM-264) pushes out the oldest connection that has not authenticated yet. A peer that opens connections fast enough to refill a whole budget between a newcomer's connect and its first sealed request (thousands a second from local addresses) keeps evicting every fresh connection, the phone's and the holds' included, before it can authenticate. | Kept: the churn needs a sustained flood of thousands of connections a second from an address that passes the local-peer filter; the per-address cap (8) means it needs many addresses on the network, or loopback (a local process, which could reach the state folder anyway). What it costs is the LAN fast path: the phone's and the holds' relay legs never stop, so no answer is lost, only slower. Connections that already authenticated are never evicted. The upgrade path (D81's residue): reserve a few places in each budget for addresses that authenticated recently, so a flood from other addresses can never evict the phone's next connection. |
| D102 | (TypeScript the same: its replay set lived in memory.) | D-ROW ONLY, not fixed in 2.5.5 (NOM-266 re-read): the LAN outer-nonce replay set (D82) still lives in memory, so a helper restart empties it, and an envelope captured on the Wi-Fi could be replayed to the new helper within its 150 s freshness window. | Kept, harmless: the only LAN op with an effect is `command`, and its inner nonce is checked against the on-disk set that survives a restart (D85), so the replay is refused there; every other op (`ping`, the long-polls, an `answer-poll`) only reads, and its answer is sealed to the phone's key. Persisting the outer set would cost a disk write per LAN request, the hold's 3 a second polls included (D82), for no protection D85 does not already give. |

Not changed, though they look odd (listed so nobody "fixes" them): re-pair drops `machineName`; `last-send`/`free-mode`/`gone-strikes` use the umask mode; the LAN listener binds IPv4 only but advertises IPv6 hosts; `codex-notify` stamps `ts` with the raw clock and takes no part in gone strikes; the free-mode file means two different things to sending (15-minute TTL) and to LAN (existence).

---

## 6. Testing

### 6.1 Layers

| Layer | What it proves | Size | Runs against |
| -- | -- | -- | -- |
| **Behaviour suite** (`spec/behaviour/`) | The engine as a black box: stdin, env, files in; stdout, exit code, files, relay requests, socket frames out. | 658 cases already specified in the checklist, plus about 40 new ones for launch and mixed versions | TypeScript first, then Rust, **identical files** |
| **Golden vectors** (`spec/vectors/*.json`) | Pure functions: `planOp`, blob and envelope builders, fit arithmetic, title and model extraction, version compare, pidfile parse, outbox planner, courier ordering, session-state machine, card/diff/question builders, activity line parsers, QR matrices, crypto. | one JSON file per function family: `{input, expected}` rows | generated **from** the TypeScript functions, checked by a TS test until deletion, loaded by Rust `#[test]`s forever |
| **Rust unit tests** | Internal rules that have no outside view (in-memory back-off, nonce sets, retry caps). | the 100 checklist rows marked `UNIT-ONLY` | Rust |
| **Replay differential** (`tools/replay/`) | Real inputs from the owner's Mac give the same outputs in both engines. | days of recorded hooks | both, side by side |
| **Shadow run** | The Rust helper behaves on a real machine. | owner's Mac | Rust, isolated |
| **Upgrade test** | NOM-218's checklist. | 8 items, twice | real update from 2.5.3 |

### 6.2 The behaviour suite

- **Language-neutral means:** a case never imports engine code. It prepares a temp `HOME` and `NOMO_CC_DIR`, runs a command line, and looks at what came out.
- **Runner:** `bun test` (Bun stays a development tool anyway, for the OpenCode plugin and the installer tests). One adapter decides how an entry is started:
  - `NOMO_ENGINE=ts` → `plugin/scripts/run.sh plugin/dist/<entry>.mjs` from the TypeScript build;
  - `NOMO_ENGINE=rust` → `plugin/scripts/run.sh <entry>` with the Rust binary in `plugin/bin/`. Until run.sh learns entry names (M11) the harness execs `plugin/bin/nomo-<platform> <entry>` directly.
  - **The M2 contract:** `nomo --entries` prints the entry names the binary implements, one per line, and a name is added only when that entry passes its cases. Under rust a case runs only when every entry it uses is listed (the harness reads the names from the case, or from its `{ entries }` option); otherwise it is skipped and its title says which entry is missing. No binary or an empty list skips every case. The M0 spike already answers `--entries` with an empty list.
- **Harness** (`spec/harness/`, about 600 lines, no engine imports):
  - `sandbox()` — temp HOME, `CC_DIR`, a paired `config.json` with a fixed test key and `machineName`, cleanup that kills every child it started.
  - `relay()` — a fake server on `127.0.0.1` that implements the real ordering rule (`isStaleCCEvent`), records every request with headers, and can delay, fail, time out, return `commands`, answer decision polls and pairing routes.
  - `phone` — seals answers, commands and LAN requests, opens blobs. It has **its own** 60 lines of WebCrypto, so it survives the deletion of `src/core/crypto.ts`.
  - `proc()` — starts a real process with a chosen argv (`exec -a`) and parent chain, for every case that depends on who launched the hook. This works for both engines (TypeScript reads it through `ps`, Rust through the kernel) and needs no fake `ps`.
  - `codexAppServer()` — a fake `codex` on `PATH` whose `app-server proxy` speaks the WebSocket handshake and scripted JSON-RPC.
  - Fixture builders for transcripts, rollouts and the five SQLite databases (the harness uses `bun:sqlite` to create them).
- **Comparing outputs:** sealed blobs are opened and compared as JSON **text** (order matters); `ts` fields are checked for order and range, not equality; random ids are matched by pattern.
- **Case ids** are the ones in the checklist (`BS-HK-17`, `BS-WDB-03`, …). A case file names its id in the test title, and `tools/checklist-coverage.ts` fails if a checklist row cites a case that does not exist or does not pass.

### 6.3 Seams the suite needs (added to TypeScript in M1, built into Rust from the start)

Each one is small, documented in the README's development section, and inert unless set.

| Seam | Purpose | Notes |
| -- | -- | -- |
| `cc-watchdog --sweep-once` | Run one loop iteration and exit. | Also useful by hand at 3 am. |
| `NOMO_TEST_NOW_MS=<n>` | "Now" starts at `<n>` for one process, then advances in real time (a frozen clock would hang deadline loops). | For TTL cases (30-minute reap, 75-minute retire, 24-hour stale) without waiting. Most cases use back-dated fixture files instead and do not need it. |
| `NOMO_POLL_MS`, `NOMO_IDLE_GRACE_MS` | Shorten the 5 s sweep and the 30-minute idle exit. | Lifecycle cases. |
| `NOMO_NO_SERVICES=lan,bridge,activity,presence` | Start the helper without the named services. | Replaces argv sniffing. |
| `NOMO_HOLD_POLL_MS=<ms>` | A hold's 3 s decision poll; its 500 ms jitter, 4 s re-ask and 1 s POST retry pause scale with it (also the Codex relay's poll). | Hold cases (BS-HD-17/18/21/32/33). Added in M1. |
| `NOMO_TIME_SCALE=<0..1>` | Multiplies the helper's background intervals: presence 5/60/27 s, activity kick and re-pair tick, LAN answer echo 5 s, Antigravity settle tick 10 s, Codex reconnect back-off (5 s base, 300 s cap). | BS-AD-38/51, BS-WDA-21, BS-WDB-33, BS-HD-55. Added in M1. |
| `NOMO_CODEX_REQUIREMENTS_PATH=<path>` | The Codex `requirements.toml` the prompt-user gate reads (default `/etc/codex/requirements.toml`). | BS-HD-14. Added in M1. |
| `NOMO_TEST_HOLD_GATE=<file>` | An approval hold about to POST its first card creates `<file>` and waits while it exists (at most 10 s). | BS-HD-400: lands a signal between the stdin read and the card. TypeScript waits asynchronously; Rust blocks, because that stretch is synchronous in the Rust hold. |
| `NOMO_TEST_ACTIVITY_GATES=<dir>` | A helper's activity cycle pauses at its start (on its blocking thread) while `<dir>/cycle` exists, with `<dir>/cycle.waiting` on disk until the cycle ends (at most 10 s). | BS-WDB-423 (NOM-261): a cycle held across a SIGTERM. Rust only (2.5.5 line). |
| `NOMO_TEST_LOCALTIME=<file>`, `NOMO_TEST_TIMEZONE_FILE=<file>` | Stand-ins for `/etc/localtime` and `/etc/timezone` when the activity zone is read with `TZ` unset. | BS-AD-420 (NOM-262): a regular-file localtime without touching the machine. Rust only (2.5.5 line). |
| `NOMO_TEST_PANIC=<entry>` | That entry panics at once, so the suite sees the panic hook turn a crash into one `panic` trace line, exit 0 and empty stdout. One environment lookup per start; inert unless set. | BS-NEW-14 (rust only). Added in M9 (`cli.rs` `panic_if_asked`). |
| Existing: `NOMO_CC_DIR`, `NOMO_WORKER_URL`, `NOMO_SKIP_WATCHDOG`, `NOMO_OUTBOX`, `NOMO_NO_OPEN`, `NOMO_NOTIFY_DEFER_MS`, `CODEX_HOME`, `CURSOR_CONFIG_DIR`, `XDG_*`, `CLAUDE_CONFIG_DIR` | unchanged | `NOMO_RUNTIME` disappears; cases that used it to stub the helper spawn use `NOMO_SKIP_WATCHDOG=1` or a real stub process named `cc-watchdog`. |

**The seams stay in release builds, and cross no boundary (security review I5).** Every seam above is read from the process environment (or argv) of the engine's own process. Only something that already runs as the user can set it: the agent that launches the hook, the user's shell, or launchd for that user. Anything that can set those can already change `HOME`, `PATH` or `NOMO_CC_DIR` and run code as the user, so a seam grants nothing new: no seam is reachable from the network, the relay, the phone or a file in the project folder. They are inert unless set, and the release binary keeps them so the behaviour suite runs against exactly what ships.

Scaling seams shorten waits only. Request timeouts and age gates (24 h stale, 30 min idle reap, 6 h upload) never scale; cases back-date fixture files for those. The full list with defaults lives in `src/core/test-seams.ts` (and in Rust in the module that mirrors it).

Note: `hook-shim.sh` and the manifests hard-code `$HOME/.config/cc-status`, so launch cases set a temp `HOME`, not only `NOMO_CC_DIR`.

### 6.4 Reusing the existing 2,718 tests

The tests are the best written record of intent, but only five files start real processes; the rest call functions with injected dependencies. They cannot run against Rust as they are. M1 produces a **test ledger**, `spec/test-ledger.csv`, with one row per existing test:

| Class | Meaning | Becomes |
| -- | -- | -- |
| **B** | The behaviour is visible from outside a process. | a behaviour case (most already have an id in the checklist) |
| **V** | A pure function with an input and an output. | rows in a vector file |
| **R** | An internal rule with no outside view. | a Rust unit test, written by hand from the TS test |
| **K** | Tests code that stays (installers, `hook-shim.sh`, `run.sh` upkeep, OpenCode plugin). | kept as is |
| **D** | Tests TypeScript plumbing only (a `deps` seam, a Bun quirk). | dropped, with the reason written in the row |

A first guess, to be replaced by the ledger's real counts: installer, shell and OpenCode tests are **K** (OpenCode's are adapted to a fake bridge in M10); the rest split roughly 40% **B**, 45% **V**, 12% **R**, 3% **D**. The ledger is reviewed by the owner before M2 starts, because class **D** is where intent can be lost.

The checklist marks 161 jobs with **no test today** (`NONE`). Each of those gets its behaviour case or vector written in M1, against TypeScript, before it is ported.

### 6.5 Replay differential

1. **Capture** (owner's Mac, opt-in by `touch ~/.config/cc-status/capture`): `run.sh` in the development checkout appends each hook's entry name, stdin, the relevant environment variables, parent argv and a timestamp to `~/.config/cc-status/capture/<day>.jsonl` (0600). It costs one `tee` per hook, exists only in the dev checkout, and is removed before the switch-over commit. The capture holds prompts and file paths in the clear, so it never leaves the Mac.
2. **Replay** (`tools/replay/run.ts`): for each recorded event, in order, run both engines in two sandboxes that start from identical copies of `sessions/`, with a test key and the recording relay.
3. **Diff**: stdout, exit code, session records, outbox frames and relay bodies (blobs opened), with clocks normalised. Any difference is a failed case with the event attached.
4. The same tool runs `cc-watchdog --sweep-once` in both engines over a snapshot of the real `sessions/` directory and diffs the requests.
5. Activity: both scanners run over the real `~/.claude`, `~/.codex`, OpenCode, Devin and Antigravity data (read-only) into two temp `CC_DIR`s; `activity-days.json` must be equal, and `tools/compare-ccusage.ts` must still match to the token.

### 6.6 Shadow run, then dogfood

- **Shadow (2 days):** the Rust helper runs on the owner's Mac with `NOMO_CC_DIR=~/.config/cc-status-shadow`, a copy of the real pairing replaced by a test pairing against a local recording relay, LAN on a different port. It reads the real agent data. Checked: memory after 4 h and 24 h, CPU, no crash, no macOS prompt it should not show.
- **Dogfood (at least 3 days):** `reset`, then the owner's real agents run the Rust engine from a dev install at a version above any TypeScript build on the machine. `session-trace.log` and `outbox-stats` are read daily. Pass bar: no `post-failed` from hooks, no stuck rows, approvals answered from the phone in every agent, heatmap numbers unchanged, targets in section 7 met.

### 6.7 Upgrade test (NOM-218), with the checks that prove each line

Run once in a sandbox (a VM or a second user account with a 2.5.3 install and a test pairing) and once on the owner's Mac as a real update.

| NOM-218 item | Proof |
| -- | -- |
| Pairing survives | `config.json` byte-identical before and after; the phone shows the computer; first event returns 200. |
| A session running across the update | Start a Claude turn on 2.5.3, update mid-turn, finish: the phone shows working → done; record has no `donePending`. |
| Approvals work right after | One approval each in Claude, Codex, Devin, Antigravity while the 2.5.3 helper is still alive, and one after the Rust helper took over (`watchdog.pid` version and `ps` checked). |
| Token history kept | `activity-days.json`: rows older than 40 days byte-identical; `tz` unchanged; hot rows equal to the replay result. |
| Codex re-trust | Option A: `codex` shows no trust prompt and `/hooks` lists the 10 entries as trusted. Option B: the prompt appears once and the release notes say so. |
| macOS doesn't block anything | On Apple silicon and on an Intel Mac: first hook runs; no Gatekeeper, firewall, Local Network or Automation dialog. `codesign --verify --strict` output recorded. |
| Old files are read | Every file in 5.1 present from 2.5.3 is parsed without rewrite-on-read; `status-cmd` output is the same lines. |
| Downgrade | Reinstall 2.5.3: paired, hooks deliver, helper hands over within 30 minutes or at `reset`. |
| Added: Codex daemon with a stale path | Update without restarting the daemon: the next Codex hook still delivers. |
| Added: Linux | Same list on Ubuntu x64 (and arm64 if a machine is available). |

---

## 7. Measuring memory and speed

All numbers are taken the same way before (TypeScript, section 1) and after, on the owner's Mac, and written into the PR.

| Metric | Method | Pass |
| -- | -- | -- |
| Hook time through `run.sh` | `tools/bench-hook.ts` (already sandboxed), extended with `NOMO_ENGINE`; 40 runs per row; rows: outbox on, kill switch on with relay at 0 / 300 / 2,500 ms | p50 ≤ 7 ms, p90 ≤ 9 ms with the outbox on (revised in M0; the do-nothing floor is 5.4–5.6 / 6.0–6.2 ms) |
| Binary alone | same script calling `plugin/bin/nomo-darwin cc-status` directly, and `/usr/bin/true` as the floor in the same run (`tools/bench-spike.ts` does this today) | within 1 ms of the floor (spike: 0.7 ms) |
| Hold start-up | time from process start to the `POST /v1/cc/decision` reaching the fake relay | ≤ 10 ms |
| Helper footprint | `top -l 1 -pid <pid> -stats mem` at start, 10 min, 4 h, 24 h | ≤ 12 MB at 4 h; no growth from 4 h to 24 h beyond 1 MB |
| Helper RSS | `ps -o rss= -p <pid>` at the same times | ≤ 25 MB at 4 h |
| Helper CPU | `ps -o %cpu=,time=` over 24 h | CPU time ≤ today's for the same day |
| Wake-ups | `top -l 2 -pid <pid> -stats idlew` | not higher than today |
| Courier latency | `outbox-stats` trace lines | wait p90 ≤ 60 ms (the outbox design's bar) |
| File size | `ls -l plugin/bin` (stripped release build; M8 measured arm64 4.63 MB, x86_64 5.17 MB with the SQLite options and the per-package `opt-level`, section 1) | ≤ 6 MB arm64, ≤ 6.5 MB x86_64 (owner, 2 Dec, NOM-244: the growth since M8 is features, about 0.8 MiB of our own code across M9–M12, spread over about 16k functions; every behaviour-neutral cut is already in; regex behaviour kept) |
| Activity scan | wall time of a full rescan of the owner's data with an empty cursor | not slower than today |

M0 measured a do-nothing Rust binary through `run.sh` first: 5.4–5.6 ms p50, above 5 ms, so the hook target was revised to p50 ≤ 7 ms / p90 ≤ 9 ms (section 1, "Why the hook target moved").

---

## 8. Build plan

Each milestone is one or more Opus builder agents in their own worktree (`feedback_agents_separate_worktree`), with a reviewer agent, and ends with the listed checks green. Nothing merges to a release branch until M13. Builders never weaken a behaviour case to make it pass; a disagreement between the case and the TypeScript engine goes to the architect.

**Rust style (owner rule, 30 Nov): do it the best way first, not the shortcut.** Every builder reads `engine/RUST-STYLE.md` before writing Rust, and every reviewer checks against its checklist. The rules: borrow instead of cloning to quiet the borrow checker, errors as values (no unwrap/expect/panic), newtypes and enums instead of bare strings and numbers, no shared-lock-by-default, bounded caches, no `unsafe`. `[lints]` in `engine/Cargo.toml` makes Clippy enforce the mechanical half, so `cargo clippy -- -D warnings` fails on `redundant_clone`, `unwrap_used`, `println!` and similar. A shortcut is allowed only as a written decision: `#[expect(..., reason = "...")]`.

**Security gate (owner, 30 Nov: "security also a trust from user measure"):** no security property is traded for speed. `engine/RUST-STYLE.md` §6 lists the rules: byte-compatible audited crypto, constant-time secret compares, zeroized keys, no secrets in logs or `Debug`, typed and size-limited parsing of every input (above all LAN), file modes as today, no new endpoints, `cargo deny` and `cargo audit` in CI, fuzzing of every parser a stranger can reach, and signed, notarised CI builds. M12 adds an **independent security review** of the whole engine (fresh reviewer, code only) plus a clean fuzz run. A finding there blocks release like a failing case.

Order: M0 → M1 → M2 → (M3, M4, M5 in parallel) → (M6, M7, M8 in parallel; M6 needs M3's record and envelope code) → (M9, M10, M11 in parallel) → M12 → M13.

### M0. Decisions, toolchain, spike

- **Scope:** owner answers section 10. Install Rust (`rustup`, stable, pinned in `rust-toolchain.toml`) with both macOS targets. A ten-line `nomo` that reads stdin and exits; the new `run.sh` tail; time it with `bench-hook.ts`. One signing and notarisation dry run of that binary. Check how Claude and Codex clone a marketplace (full or shallow) to size Q2.
- **Files:** `engine/` skeleton, `rust-toolchain.toml`, `tools/sign-macos.sh`, a throwaway `run.sh` copy in a scratch directory.
- **Done when:** hook floor measured and written into this document; a notarised test binary runs on the owner's Mac with no prompt; decisions recorded in NOM-221.
- **Status (29 Nov):** toolchain pinned; `engine/` skeleton with every module of section 3.2 as an empty file; spike `nomo` built; hook floor measured (section 1, "Measured in M0") and the target revised; marketplace clone depth checked (section 4.4). `tools/sign-macos.sh` is written and checked as far as an ad-hoc signature (it correctly stops at the Developer ID check); the notarised run waits for the owner's certificate and API key, so it may move to M11.

### M1. Behaviour suite, vectors and ledger, all against TypeScript

- **Scope:** the harness (6.2); the seams (6.3) added to the TypeScript engine; all 658 specified cases plus the launch and mixed-version cases; vector generators and vector files; the test ledger; `tools/checklist-coverage.ts`.
- **Split:** seven builders, one per checklist part (HK, HD, AD, TR, WDA, WDB, AG), plus one for the harness, who starts a day earlier.
- **Files:** `spec/harness/*`, `spec/behaviour/<part>/*.test.ts`, `spec/vectors/*.json`, `spec/gen-vectors.ts`, `spec/test-ledger.csv`, small edits in `src/entries/cc-watchdog.ts`, `src/core/lan-wire.ts`, `src/core/shared.ts` for the seams.
- **Done when:** `NOMO_ENGINE=ts bun test spec/` is green three times in a row (no flakes); every checklist row cites a passing case, a vector file or `UNIT-ONLY`; the 161 `NONE` rows have a case or vector; the existing 2,718 tests still pass; the owner has read the class-D rows of the ledger.
- **Note:** this milestone lands on the 2.5.4 TypeScript line and is useful even if the Rust work stops.

### M2. Rust foundation

- **Scope:** `main.rs`/`cli.rs` (every entry exits 0; `--entries` lists only entries that pass their cases, see 6.2), `base/*`, `crypto/*`, `wire/envelope.rs`, `wire/blob.rs`, `wire/relay.rs`, `session/record.rs`, `session/marker.rs`, `session/folder.rs`, `base/procs.rs`.
- **Tests:** all crypto, blob, envelope, fit, version, pidfile, config and record vectors pass in Rust. The `procs` comparison against `ps` passes on the owner's Mac and in Linux CI. A cross-engine case: Rust opens a blob TypeScript sealed and the reverse; Rust reads and rewrites every fixture record with no byte change.
- **Done when:** `cargo test` green on macOS and Linux; `cargo clippy -- -D warnings`; binary under 2 MB at this stage.

### M3. Claude and Codex status hooks

- **Scope:** `hook/*`, `agents/claude.rs`, `agents/codex/*` (the parts hooks use), `outbox/frame.rs`, `outbox/route.rs`, `outbox/deliver.rs`, `ensure_helper`, `hook/notify.rs`, `hook/notify_wire.rs`.
- **Checklist:** HK-01…153, AD rows for titles, model, interrupt, host/headless/desktop classification, TR rows for the outbox hook side.
- **Done when:** `BS-HK-*`, the hook-side `BS-TR-*` and the matching `BS-AD-*` pass with `NOMO_ENGINE=rust`; `bench-hook` meets the target; replay of one captured day shows no difference for `cc-status`, `codex-status`, `codex-notify`.

### M4. Approval holds

- **Scope:** `hold/*`, the `on|off|status` switch, the Codex policy reader, the write-diff builder.
- **Checklist:** HD rows from "Entries" through "approvalsCommand" (the hook side; the Codex relay, bridge, client and transport are M7).
- **Done when:** `BS-HD-01…` for holds pass in Rust, including SIGTERM, parent death, closed stdout, and the large-line flush case; a mixed case passes where a TypeScript helper serves the LAN loopback to a Rust hold.

### M5. Cursor, Devin, Antigravity

- **Scope:** `agents/cursor.rs`, `agents/devin/*`, `agents/antigravity/*`, the SQLite title lookups in `activity/sqlite.rs`.
- **Checklist:** the AG rows for these three agents' hooks and holds (not their installers), AD rows for agent-database lookups.
- **Done when:** the matching `BS-AG-*` pass in Rust, including the byte-exact Antigravity answer lines through the unchanged wrappers and the byte-exact own-command auto-approval for Devin and Antigravity.

### M6. Helper core

- **Scope:** `helper/*`, `outbox/planner.rs`, `outbox/courier.rs`, `outbox/locks.rs`, discovery, phone command drain, pending-pairing self-heal, ownership and pidfile, idle exit.
- **Checklist:** WDA and WDB rows except the bridge supervisor and the LAN sinks, TR rows for courier and locks.
- **Done when:** `BS-WDA-*`, `BS-WDB-*`, courier `BS-TR-*` pass in Rust; the sweep differential over a snapshot of the owner's `sessions/` is empty; the mixed-version cases of section 5.5 pass in both directions.

### M7. Helper services

- **Scope:** `lan/*`, `codex_bridge/*`, `presence.rs`, `focus.rs`.
- **Checklist:** TR rows for LAN, HD rows for the Codex relay, bridge, client and transport, AD rows for presence and terminal focus.
- **Done when:** LAN cases pass with the harness phone (sealed ping, command, answer, frames long-poll, state, read, every rejection returning the same `400 {}`); bridge cases pass against the fake app-server; a manual check on the owner's Mac that "Open on Mac" focuses Ghostty, iTerm and Terminal (asked first; `feedback_no_phone_testing_without_ask`).

### M8. Activity scanner

- **Scope:** `activity/*`.
- **Checklist:** AD rows "Activity — …".
- **Done when:** activity cases pass; the differential over the owner's real data gives an identical `activity-days.json`; `compare-ccusage` matches to the token; a scan started from the owner's existing `activity-days.json` and `activity-cursor.json` adds nothing twice.

### M9. Commands

- **Scope:** `commands/*` (`pair`, `pair wait`, `pair wire-notify`, the pair page, QR, code words, `unpair`, `reset`, `status-cmd`, `opencode-update`).
- **Checklist:** TR rows for commands, AG rows for `/nomo-update`.
- **Done when:** command cases pass with output compared line for line (skills match on these strings); the QR matrices equal the fixtures, including the level-L fallback for the production URL (a new fixture pins it); a pairing started in one engine completes in the other.

### M10. OpenCode bridge

- **Scope:** `opencode_bridge.rs`; `src/opencode/*` rewritten to use the bridge and to import nothing from `src/core`; its tests moved onto a fake bridge; new end-to-end cases that drive the real `dist/opencode.js` (with `src/test/opencode-plugin-driver.ts`) against the real binary.
- **Checklist:** AG rows for the OpenCode plugin.
- **Done when:** `src/opencode/*.test.ts` pass; the end-to-end cases produce the same relay requests and the same OpenCode replies as the TypeScript build did in M1; 1.x and 2.x paths both covered; `dist/opencode.js` contains no `crypto.subtle` and no `fetch(`.

### M11. Packaging and release tooling

- **Scope:** the `run.sh` tail; forwarding files; `build.ts`; `.gitignore` and the CI guard for `plugin/bin`; the GitHub Actions workflow (build matrix, sign, notarise, checksums, commit to `release/*`); `status-cmd` rows for "engine: <path> <version> <signature>"; `nomo-ai` message for a missing binary; README sections (Runtime and launch, Files on your computer, Building, Releasing, security notes: `feedback_readme_security_updates`); `RELEASE.md`; the docs changelog text. Option B (NOM-245): the manifest, installer, wrapper and shim changes, and shim upkeep in the engine (section 4.1); skills stay byte-identical.
- **Release builds go through `engine/build-release.sh`** (review N2, NOM-227): it remaps the builder's cargo, rustup and repository paths. A plain `cargo build --release` embeds them in the binary (panic locations and dependency paths name the builder's home folder); stable Rust has no `trim-paths` yet. The CI workflow calls the script, never `cargo build` directly, and a check greps the shipped binary for `/Users/` and `/home/`.
- **Checklist:** AG rows for launcher, shim, manifests, build, versions.
- **Done when:** launch cases pass for every holder in section 4.1 (both argument spellings, rev-4 shim, stale stamp, direct `node dist/x.mjs`); `hook-shim.test.ts` and `nomo-ai.test.ts` pass, extended to cover both line shapes (option B); a release dry run on a scratch branch produces signed, notarised files whose hashes match `SHA256SUMS`.
- **Status (1 Dec, branch `rust/m11-packaging`):**
  - Option B is built (sections 4.1, 4.2), with shim rev 6 and the dev-build gate.
  - Forwarding files, the `run.sh` tail, the Engine row in `status-cmd`, and the `nomo-ai` engine warning are done.
  - `ci.yml` covers fmt, clippy and tests on macOS and Linux; `cargo deny` and `cargo audit`; the plugin/bin guard; and the launch cases on native Linux x86_64 and aarch64.
  - `release.yml` is written and reviewed for fork-PR safety. A local release dry run on a scratch branch built all three files, with clean path checks, `SHA256SUMS` and a `git add -f` commit, and was never pushed.
  - The notarised run waits for the owner's six secrets (RELEASE.md, "Engine binaries").
  - Bench (section 7): Claude 40.1 → 12.4 (behind `run.sh`) → 7.5 ms p50 (direct); D75, D76.

### M12. Parity gate

- **Scope:** run everything; fix what it finds; no new features.
- **Done when, all of:**
  - every checklist row is ticked: its Rust code is merged and its case, vector or unit test passes;
  - `NOMO_ENGINE=rust bun test spec/` green on macOS arm64, macOS x64 and Linux x64, three runs each;
  - replay differential over at least three captured days: zero unexplained differences;
  - shadow run and dogfood (6.6) pass;
  - section 7 targets met, numbers in the PR;
  - the upgrade test (6.7) passes in the sandbox.
- **Status (1 Dec, branch `rust/m12-gate`; the owner's Mac, M3 Max, AC power, `powermode 0`, other agents running, load 4-17):**
  - **Checklist (follow-up, same day):** 1273 rows ticked, 10 n/a for rust, 1 open: NEW-19, pending the first real release (the signing half needs the owner's Developer ID and notary secrets; the build half is proven by the release-build dry run). From three fresh sequential rust runs (996 pass, 104 skip, 0 fail each) and `cargo test` (632 passed). The 32 UNIT-ONLY rows each cite new Rust tests (each shown to fail under a mutation); every one of the 96 `spec/vectors/` files is now loaded by a Rust test, except `full-text-open` (TR-159, n/a: the phone's opener, kept in TypeScript only as the NOM-239 test oracle). `truncate-utf16` carries a generator-set `d1` field on its four straddling rows (D1, U+FFFD), which Rust asserts. n/a rows: AG-01/03/04/05/06 (ts-only, D76), AG-38, AG-380, AG-423, TR-118 (D6), TR-159. Rows skipped inside loaders, with reasons in the tests: 4 `codexTuiCandidates` (the kernel reads the tty, plan 3.8) and 4 `fitPermissionDetail` rows whose base has no hold head (no production caller builds that frame).
  - **macOS arm64:** `NOMO_ENGINE=rust bun test spec/` green 6 of 6 sequential runs (996 pass, 104 skip, 0 fail; the skips are the 8 ts-only cases and the TypeScript vector-drift checks).
  - **macOS x86_64 and Linux x86_64** (`ci.yml` job `spec-gate`: three sequential runs for a pull request or a `[spec-gate]` commit, one for a plain feat push; macOS arm64 runs there too since 1 Dec): fixed on the way, from the runs' evidence: three host dependencies (BS-AG-65 and the runner's old node, BS-AD-30's macOS-only fixture path, the focus cases now `platforms: ["darwin"]`), two harness races (BS-AG-209, the relay's `delayMs`), one Rust test race (`procs_vs_ps`). After them **macOS x86_64 is green 3 of 3** (run 46569433881: 996 pass, 104 skip, 0 fail each). Linux x86_64 is 979 pass, 1 fail in 2 of 3 runs (BS-TR-44) and 978 / 2 in the other (BS-TR-44, BS-TR-39). Still red on Linux: **BS-TR-44, an engine difference** — the LAN hint advertises the addresses of interfaces that are down (the runner's `docker0`, 172.17.0.1); Node's `os.networkInterfaces()` (libuv) lists only interfaces that are UP and RUNNING, and `if-addrs` 0.13 exposes no flags. Intermittent on Linux: BS-TR-39 (2 of 6 runs: the first sweep reaps the dead row before the LAN frame store's first pass serves it as terminal; the LAN key arrives with that sweep, so the sweep gate cannot order them) and BS-NEW-03 (1 of 6). BS-TR-44 failed once on Intel because the runner had no advertisable address at that moment.
  - **Fuzz:** all 29 targets, 600 s each, no crash, about 70 million inputs.
  - **`cargo deny check`, `cargo audit`** (engine and fuzz lockfiles): clean.
  - **Section 7:**
    - Hook through the real hook line (`tools/bench-agents.ts`, release build, 40 runs, two runs agreeing, none discarded): Claude 7.0 / 7.6–8.8 ms (p50 / p90), Codex 7.3–7.4 / 8.2–8.4, Cursor 6.4–6.5 / 7.0–7.4, Devin 6.2–6.3 / 7.2, Antigravity's wrapper 15.4 / 16.4–17.1 (it answers `{}` and detaches the engine; TypeScript's wrapper is 14.5). TypeScript 2.5.4: 30–42 ms. Codex is 0.3–0.4 ms over the ≤ 7 ms p50 line; every p90 is under 9 ms.
    - Binary alone (`tools/bench-hook.ts`, two runs): 3.2 ms p50, 3.7 ms p90, against a 0.9 ms `/usr/bin/true` floor. Target ≤ 3 ms and within 1 ms of the floor: missed by 0.2 ms and 1.3 ms.
    - Helper (`tools/pressure`, 31-minute rounds): footprint 2.5 → 3.3 MB (3.5 MB with every agent), RSS 5.6–5.7 MB, 3 threads; idle CPU 0.09–0.11% against TypeScript's 0.16–0.26% in the same windows. The 4 h and 24 h readings belong to the shadow run.
    - File sizes (stripped release, `engine/build-release.sh`): arm64 5,584,176 bytes (5.58 MB, 5.33 MiB), x86_64 6,205,344 bytes (6.21 MB, 5.92 MiB), universal 11,793,712. arm64 is over the ≤ 5 MB line in either unit; x86_64 is over ≤ 6 MB in MB, under it in MiB (M8: 4.63 / 5.17). Not cut here (no new features); NOM-244 decides.
  - **Pressure test** (`tools/pressure/run.ts`, both engines side by side): steady and mixed pass; the pressure round passes every queue check (25k–27k hooks at 80–84/s, 0 lost, 0 unexplained duplicates or stale drops, outbox drained 3 s after recovery, 713 sessions end in the same state in both engines; Rust hook p50 3–4 ms, p99 ≤ 9.3 ms against TypeScript's 20–36 / 29–105 ms). The storm fails one hold, in both engines: a Devin hold killed mid-hold on a row whose only frame was its prompt (`op: start`) leaves the phone row on needsAttention. The settle refuses a non-`update` record and leaves no `updatePending` debt, so nothing re-sends the row; TypeScript passed only because its greet beat timed out against the slowed relay and kept repeating.

### M13. Switch-over

- **One commit** on the release branch that: deletes `src/core/`, `src/entries/`, `src/qr/`, their tests, the TypeScript-only seams and the capture hook; shrinks `build.ts`; replaces `plugin/dist/*.mjs` with forwarding files; switches `run.sh`; updates `package.json` scripts, `tsconfig`, README. The Rust engine itself is already in the tree from earlier commits and is not part of this diff.
- Then: release workflow adds the binaries; upgrade test on the owner's Mac; open the PR with the numbers, the checklist state and the list of deliberate differences. **Stop. The owner reviews and merges.**
- **Done when:** the PR is open, CI green, and nothing else has been touched.
- **Status (2 Dec, branch `release/2.5.5` from `feat/2.5.5-rust-engine` at `2131024`):**
  - Two commits: the 2.5.5 version bump, then the switch-over. The switch-over deletes `src/core/`, `src/entries/` and `src/qr/` (115 files), the vector generators, the TypeScript drift checks, the replay capture and differential, and the dev tools that drove TypeScript. The class K tests (installers, wrappers, manifests) move to `test/`.
  - `build.ts` writes the 17 forwarding files (the 16 entries plus `opencode-bridge`) and `opencode.js`. `run.sh` has no TRANSITION block. The spec harness is Rust only.
  - The golden vectors are frozen fixtures now: `bun spec/gen-vectors.ts --check` checks their shape and that a Rust test loads each one. `spec/m2-cross-engine.ts` is plain WebCrypto. The QR fixtures moved to `spec/fixtures/`.
  - Retired: the ts-only cases BS-AG-01…08. AG-01/03/04/05/06 are n/a for Rust with the reason, and AG-02 keeps BS-NEW-27. The source half of BS-AG-39 is now the Rust test `unstamped_build_reports_the_dev_sentinel`.
  - Checks:
    - checklist 1284 of 1284 rows covered;
    - cargo fmt, clippy, test, deny and audit clean;
    - `bun test test/ src/`: 369 pass;
    - `bun build.ts` reproduces `plugin/dist`;
    - tsc clean;
    - the behaviour suite (`bun tools/spec-run.ts`): green after BS-AG-38/39 were adapted.
  - Then: the release workflow adds the binaries; the upgrade check on the owner's Mac; the owner reviews and merges.

---

## 9. Risks

| # | Risk | How likely | Guard |
| -- | -- | -- | -- |
| 1 | **A silent behaviour gap.** 1,232 jobs, 161 with no test today, many of them a guard added after a field incident. Hooks fail silently by design, so a missed guard shows up as "the phone is wrong sometimes". | High without the gate | M1 before any Rust; checklist coverage tool; replay over real days; dogfood. |
| 2 | **Bytes the phone or server reject.** `null` for absent, the wrong base64 flavour, `1.0` for `1`, a different key order changing the 3,008 fit, re-sealing a heartbeat. One bad type blanks every session on the computer. | Medium | Vectors from TypeScript; cross-engine seal/open cases; the fake relay validates like the real one; one JSON module. |
| 3 | **Old and new evict each other.** Helper identity is the text `cc-watchdog` in `ps`; versions decide ownership; equal versions with different build stamps flip-flop. | Medium | Entry name kept; mixed-version cases in both directions; dogfood rule in 5.5. |
| 4 | **macOS prompts.** A new signed identity may trigger Local Network, Automation (`osascript` for Open on Mac) or firewall dialogs once. | Medium | Developer ID signing; M0 dry run; checked on macOS 14, 15 and the owner's 27; if one prompt is unavoidable it is documented before release. |
| 5 | **Repository growth** from committed binaries (about 170 MB a year at today's release pace). | Certain | Release-only commits; size budget per file; Q2 fallback is a separate distribution repository. |
| 6 | **The OpenCode bridge is new design.** A resident plugin talking to a child over stdio has failure modes the in-process version does not (child dies, pipe stalls). | Medium | Own milestone; restart-once rule; fail-open holds; end-to-end cases on both OpenCode generations. |
| 7 | **Activity double counting** on the first Rust scan (id strings, `h12`, `ko` shapes, pinned time zone, `.zst`). The heatmap and streak are visible to every user. | Medium | Differential on real data; D4 decided explicitly; a scan from the owner's live files must add zero. |
| 8 | **JavaScript semantics** that have no Rust default: UTF-16 lengths, `Date.parse`, regex look-ahead, integer-like object keys sorting first, `trim`. | Medium | `base/jsstr.rs`; vectors with non-BMP text; hand-rewritten patterns each with a vector file. |
| 9 | **Process facts differ from `ps`.** A matcher that worked on `ps` output misses on kernel argv (truncation, encoding). | Low–medium | M2 comparison over every live process; real process trees in the suite. |
| 10 | **Schedule.** 53–71 agent-days is large; pressure to cut the suite is where quality is lost. | Medium | M1 is useful on its own; no milestone is "done" without its checks; the all-or-nothing rule moves the release, not the bar. |
| 11 | **Signing secrets on a public repository.** | Low | Environment-protected secrets, workflow limited to `release/*`, never on fork PRs. Alternative: sign on the owner's Mac. |
| 12 | **Linux coverage.** No Linux machine is in the owner's daily use. | Medium | CI runs the whole suite on Linux x64; arm64 at least builds and runs the hook cases under emulation. |

---

## 10. Open questions for the owner

Each has a recommendation. Q1–Q4 block M0; the rest can be answered by the milestone named.

**Q1. Hook command lines: keep them (A) or change them now (B)?** (section 4.2)
**Decided 30 Nov: B** (NOM-245, implemented in M11; section 4.1). Original recommendation: **A.** No Codex re-trust, no installer or skill changes, the smallest possible switch-over. The forwarding files are needed either way. Open a follow-up to tidy the lines at the next unavoidable re-trust.

**Q2. Commit the compiled files in the plugin repository?** (section 4.4)
Recommendation: **yes, at release only, built by CI.** It is how `dist/` already works, needs no network, and is transparent. M0 found Claude Code clones depth 1 (no history cost) but a Codex `git` marketplace clones the full history on add and on every upgrade, so those users pay about 5–6 MB more per release, for good. Cheapest mitigation: make the documented Codex `git` install use `--sparse .agents --sparse plugin` (a blobless clone that never fetches old binaries; confirm in M11 that the plugin installs from it). If that does not hold, move the binaries to a distribution-only repository whose history is reset each release.

**Q3. Which release?**
Recommendation: **not 2.5.4.** Ship 2.5.4 with the token fixes and the outbox (TypeScript). The Rust engine is its own release about a month later, and M1 (the suite) can land in 2.5.4's line straight away. Pick the version number per `feedback_plugin_version_matches_app`.

**Q4. Install the Rust toolchain on the owner's Mac, and provide the Apple signing material?**
Toolchain: done 29 Nov. Signing material: still needed (what exactly is in the header of `tools/sign-macos.sh`). Recommendation: **yes to both.** `rustup` (user-level, no sudo) with `aarch64-apple-darwin` and `x86_64-apple-darwin`; a Developer ID Application certificate and an App Store Connect API key as protected CI secrets. If the owner prefers not to put the certificate in CI, the alternative is `tools/sign-macos.sh` run locally at release.

**Q5. OpenCode: bridge (section 3.9) or keep its TypeScript core?**
Recommendation: **bridge.** Keeping the core means the TypeScript engine is not deleted and every crypto and hold rule lives twice. Decide before M10.

**Q6. Replace `ps`, `lsof` and `sqlite3` child processes with kernel calls and built-in SQLite (D2)?**
Recommendation: **yes.** It is most of the hook speed-up besides Bun itself, and removes a `PATH` dependence. Proven by the M2 comparison.

**Q7. The capture hook for replay (section 6.5): acceptable on the owner's Mac for a few days?**
Recommendation: **yes**, dev checkout only, opt-in by a flag file, data stays local in a 0600 folder and is deleted after M12.

**Q8. Deliberate differences D1 and D4.**
Recommendation: **accept both.** D1 (never split an emoji in a title) fixes a possible unreadable row. D4 (keep an existing `cx:th` back-fill row rather than re-reading the `.zst`) prevents double counting.

**Q9. Is Intel Mac a must for the upgrade test on real hardware?**
Recommendation: build and test the x64 half in CI (macOS x64 runner) and under Rosetta on the owner's Mac; a real Intel Mac only if one is at hand.

**Q10. Minimum macOS version.**
Recommendation: **macOS 12.** Nothing the engine uses needs newer. M0 confirms against the oldest macOS the owner still wants to support.

**Q11. Keep `NOMO_RUNTIME`?**
Recommendation: **remove it.** It selected the JavaScript runtime for the helper spawn; there is none now. Mention it in the changelog for anyone who set it by hand.

**Q12. Found while reading, not part of this work — fix separately or leave?**
- `codex-notify` uses the raw clock for `ts` and skips gone-strike handling (`codex-notify.ts:210`).
- Re-pair drops `machineName` (`pair.ts:300`).
- The LAN hint advertises IPv6 hosts while the listener binds IPv4 only (`lan-listener.ts:619`).
- `acceptLanAnswer`'s `echo-failed` trace can never fire (`cc-watchdog.ts:1792`).
- 161 jobs have no test today (list: checklist rows marked `NONE`).
Recommendation: **leave all behaviour as is in the port** (rule 7), and open small issues for the first three after the Rust release.

---

## 11. Sources

- Linear NOM-221 and NOM-218 (read 29 Nov).
- Code: `/Users/karrix/nomo-rust-engine` at `dd1fbd4`; server `/Users/karrix/api-status/server/src`; app `/Users/karrix/api-status/Shared` and `api-status/ClaudeCode` (read-only).
- Memory notes: `project_plugin_adapter_layout`, `reference_plugin_version_pinned_paths`, `reference_desktop_app_looks_headless`, `hub_codex`, `project_cc_pairing_e2e`, `project_lan_fast_path`, `reference_born_expired_records`.
- `docs/hook-outbox-design.md`, `docs/plugin-versions-contract.md`, `docs/opencode-2x-remote-contract.md`, `README.md`, `RELEASE.md`.
- Baseline: `ps`, `top` on pid 2063 (read-only); `bun tools/bench-hook.ts` (sandboxed: temp HOME, local fake relay).
