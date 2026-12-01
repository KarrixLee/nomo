# Behaviour suite

The spec the Rust engine must pass (plan §6, Linear NOM-226). Every case treats the engine as a black box:
it prepares a throwaway machine, runs an entry the way a real hook runs it (`plugin/scripts/run.sh`), and
looks at what came out: stdout, exit code, files under the state dir, requests to a fake relay, LAN replies.
A case never imports engine code, so the same files run against TypeScript today and Rust later.

```
bun build.ts                      # the suite runs the BUILT plugin/dist — rebuild after editing src/
NOMO_ENGINE=ts bun test spec/     # everything (NOMO_ENGINE defaults to ts)
bun test spec/behaviour/hk        # one part
bun test spec/ -t BS-HD-21        # one case
NOMO_SPEC_KEEP=1 bun test spec/ -t BS-HD-21   # keep the sandbox dir to poke at
tools/dev-bin.sh                  # build the Rust engine (a developer's build) into plugin/bin/
NOMO_ENGINE=rust bun test spec/   # the Rust binary (skipped until it answers `nomo --entries`)
bun tools/checklist-coverage.ts   # which checklist rows still need a case (--run: and pass, --list: every row)
bun tools/spec-run.ts             # the same files on 4 concurrent `bun test`s, balanced by spec-durations.json (-j N)
bun tools/spec-run.ts --stress 3  # 3 full copies at once: the race detector
bun tools/checklist-coverage.ts --rust --junit r1.xml --junit r2.xml --junit r3.xml --tick
                                  # M12: tick the checklist's Rust column from the gate's 3 rust runs + cargo test
bun tools/pressure/run.ts         # the pressure test, both engines side by side (tools/pressure/README.md)
```

**Which run decides what:**

- **The gate is the sequential run, `NOMO_ENGINE=ts bun test spec/`.** It must pass three times in a row
  before a change lands. Nothing else replaces it.
- `bun tools/spec-run.ts` is the fast check while you iterate (same files, split by measured duration).
  `--record` after a passing run rewrites `spec/spec-durations.json`; a new file without a timing weighs
  the median.
- `bun tools/spec-run.ts --stress 3` runs three full copies at once. A case that passes alone but fails
  here assumes timing or shares something (a fixed port or `/tmp` name, a file under the real `$HOME`);
  fix the case, never the stress run. Run it after touching the harness or adding many cases. One known
  exception: a case that expects a port to be reused across a helper restart (BS-TR-43, `lan.json`'s port)
  can lose that port to another copy in between; that collision is the stress run's, not the engine's.

## Rules for case builders

1. **You own one part.** Write only in `spec/behaviour/<part>/` (`new/` for the plan's NEW rows). Inside it,
   one file per checklist component (the `#### <PART>: <component>` headings), named after it in kebab-case;
   move the exemplars into the right file as you go.
2. **Import only `spec/harness`** (and `bun:test`, `node:*`). Never import anything under `src/` or `plugin/`.
3. **Never edit `spec/harness/`, the seams (`src/core/test-seams.ts` and their call sites), `plugin/dist`, or
   the checklist.** Need a new helper, seam or fixture? Ask the coordinator; one person changes shared code.
4. **Real processes over fakes.** Liveness: `sb.livePid()` / `sb.deadPid()`. A TUI: `sb.tty(argv, { cwd, parents })`.
   A stand-in helper or agent: `sb.liveProcess(argv, { parents })`. Who launched the hook: `parentArgv`. No
   fake `ps` or `lsof`: the Rust engine reads the kernel (plan D2), so such a case would not carry over. Fake
   tools on PATH (`sb.fakeBin`) only for programs the engine runs by name (`osascript`, `codex`, `git`, …).
5. **Every process a case starts is a child of the sandbox's own `spec-sandbox` process**, never of the test
   runner (see "Processes and isolation"). A guard walking the parent chain sees exactly the `parentArgv` /
   `parents` the case gave, then `spec-sandbox`, then launchd — never the developer's terminal, herdr or Claude
   Code. Launch-sensitive cases set `parentArgv`; without it the hook's parent is `spec-sandbox`
   (`sb.parentPid`), which stays alive for the whole case like a real agent.
6. **A row is covered** when every case id its `Behaviour case(s)` cell cites exists and passes. Check with
   `bun tools/checklist-coverage.ts --run --part <PART> --list`. Builders do not edit `test-ledger.csv`: the
   coordinator classifies the ledger centrally (tell them which existing tests your cases replace).
7. **Never weaken a case to make it pass.** If the TypeScript engine disagrees with a checklist row, write
   the case as the row says, do not land it red, and hand it to the coordinator with the evidence (the
   failure report, the trace line, the facts section). The coordinator corrects the row or the engine;
   nobody papers over it. (BS-WDA-04 and BS-AG-157 went this way in M1.)
8. Cases must be deterministic: no fixed ports, no wall-clock equality, timing only through the seams.
   Run your part three times in a row before handing it back. A case never filters out "foreign" rows or
   reads the machine's process table itself: the sandbox is isolated (it must pass while other copies of the
   suite run).

## Layout

| Path | What |
| -- | -- |
| `harness/` | the only thing cases import (`../../harness`), plus its own isolation check (`isolation.test.ts`) and the run-wide helper-leak check (`preload.ts`) |
| `behaviour/<part>/*.test.ts` | cases, one folder per checklist part: `hk hd ad tr wda wdb ag` (launch and mixed-version cases from the plan's NEW table go in `new/`) |
| `fixtures/2.5.3/` | the released 2.5.3 plugin (`sb.legacy("2.5.3")`), for mixed-version cases. See its `SOURCE` |
| `fixtures/cc-e2e-test-vectors.json` | the cross-platform E2E vectors (a copy of `src/core/`'s, a frozen contract the phone shares) |
| `vectors/<family>.json`, `gen-vectors.ts` | golden vectors for pure functions, generated from TypeScript |
| `test-ledger.csv` | one row per existing TypeScript test and what it becomes |

## Writing a case

```ts
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, spec } from "../../harness";

spec("BS-HK-01", "the Claude status entry writes a 0600 record and posts one event", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const r = await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.file("sessions/s1.json").mode).toBe("0600");
  expect(sb.relay.find("POST /v1/cc/event")).toHaveLength(1);
});
```

- **The id comes first** and must be the checklist's (`BS-<PART>-<n>`). The coverage tool reads it.
- **One case per id.** Variants listed in the checklist row go in the same case, in a loop when they share a shape.
- **Assert what the checklist row says, nothing about how.** If the TypeScript engine disagrees with the row,
  do not bend the case to pass: pin what the facts doc says, leave a comment, and tell the architect.
- `sb` is a fresh paired sandbox, closed after the case (every process it started is killed).

The exemplars show each kind of assertion; copy the closest one:

| Kind | Exemplar |
| -- | -- |
| hook stdout / exit / record file / one POST | `behaviour/hk/entries.test.ts` BS-HK-01, -03 |
| sealed blob and envelope key order (`expectJson`) | BS-HK-41 |
| who launched the hook (parent command line) | BS-HK-26 (`parentArgv`) |
| a hold answered from the phone, exact decision line | `behaviour/hd/holds.test.ts` BS-HD-21 |
| command output sentences, flag files | BS-HD-01, -02 |
| titles from agent data on disk (transcripts, rollouts, session_index) | `behaviour/ad/adapters.test.ts` BS-AD-01, -05 |
| activity summary through `/v1/cc/full`, `TZ` | BS-AD-34 |
| outbox frame on disk | `behaviour/tr/transport.test.ts` BS-TR-01 |
| LAN request to the helper | BS-TR-34 |
| pairing with a phone claim | BS-TR-50 |
| one helper sweep (`--sweep-once`) | `behaviour/wda/sweep.test.ts` BS-WDA-01, -04 |
| discovery of a TUI with a real controlling tty (`sb.tty`) | BS-WDA-33 |
| a released 2.5.3 hook next to the current helper (`sb.legacy`) | `behaviour/new/mixed-versions.test.ts` BS-NEW-02 |
| phone command delivered on a sweep response | BS-WDA-12 |
| watchdog headers, heartbeat re-posting the stored blob | `behaviour/wdb/lifecycle.test.ts` BS-WDB-23 |
| a long-running helper and its idle exit (`NOMO_IDLE_GRACE_MS`) | BS-WDB-28 |
| run.sh / hook-shim.sh from a plugin copy | `behaviour/ag/launch-run-sh-shim-upkeep.test.ts` BS-AG-09, `launch-hook-shim.test.ts` BS-AG-19 |
| another agent's hook with argv | `behaviour/ag/antigravity-status-hook.test.ts` BS-AG-157 |
| a terminal app / desktop app above a TUI (`parents`) | `behaviour/ad/terminal-focus.test.ts` BS-AD-23, -25 |
| hook vs courier: a paused helper (SIGSTOP) | `behaviour/new/launch.test.ts` BS-NEW-15 |
| the Codex app-server (`sb.codexAppServer`) | `behaviour/hd/codex-question-relay.test.ts` |
| the OpenCode plugin (`sb.opencode`) | `behaviour/ag/opencode-holds.test.ts` |
| an interactive installer on a pty (`sb.pty`) | `behaviour/ag/cli-picker-plan.test.ts` |
| a transport failure on one route (`{ drop: true }`) | BS-HD-57 |

## Harness API

### `spec(id, title, [options], async (sb) => …)`

Options: everything `sandbox` takes, plus `timeoutMs` (default 30 s), `allowViolations`, `entries`,
`engines`, and `platforms` (`["darwin"]` for a case pinning macOS-only behaviour, terminal focus: skipped elsewhere
with `[darwin only]` in its title).

**Under `NOMO_ENGINE=rust`** a case runs only when every entry it uses is listed by `nomo --entries` (the M2
contract); otherwise it is skipped with `[rust lacks: <entries>]` in its title. The entries are read from
the case's source (entry names in quotes or `dist/<entry>.mjs` paths; `sb.helper.*` means `cc-watchdog`).
Only the case's OWN function is read: a case that starts an entry through a file-level helper (a `wait()`,
`focus()` or `sweepWith()` defined beside the cases) must declare every entry it uses with
`entries: [...]`, and so must a case whose entry name is built at run time. Under `NOMO_ENGINE=ts` the harness
records every entry a case actually starts and FAILS the case when one of them is neither declared nor
found by the scan, naming the `entries: [...]` to write, so a missing declaration is caught on
TypeScript before it turns into a rust-only "does not implement".

**Building for `NOMO_ENGINE=rust`:** `tools/dev-bin.sh` builds the binary and copies it to `plugin/bin/nomo-<platform>`.
Cases start entries as `plugin/scripts/run.sh <entry>` (plan 4.1), like a real hook (`--debug` builds faster).
- It writes `engine/VERSION` from `plugin.json` for the build, so the binary reports the plugin's version, and removes
  it afterwards.
- It marks the build as a developer's (`NOMO_DEV_BUILD=1`). Such a build skips the hook-shim upkeep unless
  `NOMO_DEV_UPKEEP=1`, which the upkeep cases set (BS-NEW-100…107).
- The harness passes `NOMO_ENGINE` into every sandbox, so `run.sh`'s transition block runs TypeScript under ts even with a
  binary in `plugin/bin`, and never under rust.
- Rebuild after every engine change: the suite never builds.

**`NOMO_SPEC_FORCE_ENTRIES=cc-watchdog`** (comma-separated entry names) makes the harness treat those
entries as implemented although `nomo --entries` does not list them. It exists for a builder's LOCAL runs
while an entry is half-ported (M6, M7 and M8 all plug into `cc-watchdog`, which joins `--entries` only
once every case that uses it passes): `NOMO_SPEC_FORCE_ENTRIES=cc-watchdog NOMO_ENGINE=rust bun test
spec/behaviour/wdb/heartbeats.test.ts`. **Never use it for a gate run** (merge, milestone, release): the
gate is `--entries` itself. Unknown names are ignored.

**`engines: ["rust"]`** marks a case for a planned difference only the Rust engine has (BS-NEW-01, -04, -05,
-14, -23): under ts it is skipped with `[rust only]` in its title, under rust the `nomo --entries` gate applies.

Sandbox options:

| Option | Default | Effect |
| -- | -- | -- |
| `paired` | `true` | a completed `config.json` for the test pairing (url = the fake relay) |
| `machineName` | `"Test Mac"` | `config.json` machineName; `null` leaves it out |
| `helper` | `false` | when false, `NOMO_SKIP_WATCHDOG=1`, so no hook spawns a detached helper. Start one with `sb.helper` |
| `env` | — | extra environment for every process; `undefined` removes a variable |
| `installShim` | `true` | pre-install `hook-shim.sh` + stamp as run.sh would, so run.sh writes nothing. Launch cases pass `false` |

The environment is built from scratch, never inherited: temp `HOME`, `NOMO_CC_DIR` = `$HOME/.config/cc-status`,
`CODEX_HOME` = `$HOME/.codex` (not created: an existing one means "Codex is installed"; `mkdirSync` it when a
case needs it), `XDG_*`, `TZ=UTC`, `NOMO_WORKER_URL` and the config url both = the fake relay, `NOMO_NO_OPEN=1`,
`CLAUDE_CODE_ENTRYPOINT=cli`, `NOMO_TEST_PROC_TAG` = `nomo-spec:<spawner pid>`, `PATH` = sandbox bin
(bun, node, fake `codex`, fake `osascript`, a `git` that refuses clone/fetch/pull/push/ls-remote/submodule and
runs the real one otherwise) + system dirs. The sandbox root is `/tmp/nomo-spec-*` (not `$TMPDIR`): a unix
socket path must stay under 104 bytes, and Codex's control socket lives under `$CODEX_HOME`.

### Running things

| Call | Returns |
| -- | -- |
| `sb.run(entry, { stdin, args, env, cwd, parentArgv, timeoutMs, pluginRoot, stdout })` | `RunResult` `{exitCode, signal, stdout, stderr, ms, pid, timedOut}` after exit. `stdin`: object → JSON, string → as is, omitted → `/dev/null`. `stdout: "closed"`: a pipe whose reader is gone (writes get EPIPE) |
| `sb.start(entry, opts)` | `Proc` `{pid, ppid, parentPids, done, kill(sig), stdin?}` without waiting (`keepStdinOpen: true` for a writable stdin). `pid` is always the entry's own; `ppid` its parent (the innermost `parentArgv`, else `sb.parentPid`); `parentPids` the `parentArgv` chain's pids, outermost first (also on `RunResult`) |
| `sb.exec(argv, opts)` / `sb.startExec(argv, opts)` | any command line in the sandbox env (run.sh, hook-shim.sh, `node dist/x.mjs`), waited for / not |
| `entryArgv(entry, args)` (import) | the argv `sb.run` uses for the selected engine (`run.sh <dist>` under ts, the binary under rust), for a case that must build its own command line |
| `parentArgv: "claude -p --output-format stream-json"` | the entry runs as the child of a process whose `ps -o args=` is exactly that (an array = a chain, outermost first) |
| `sb.parentPid` | the hook's parent without `parentArgv`: the sandbox's `spec-sandbox` process, alive until close (the pid a Claude record stores) |
| `sb.helper.sweepOnce(opts)` | `cc-watchdog --sweep-once`: one iteration, outbox drained, exit |
| `sb.helper.start(opts)` / `sb.helper.stop()` | a long-running helper (resolves once it holds `watchdog.pid`, or once it has exited after claiming it: a watch on the state dir sees the atomic write's `watchdog.pid.<pid>.<n>.tmp`, so a helper that claims, tears down and exits within milliseconds is not mistaken for one that never claimed) / SIGTERM it. `proc.kill("SIGSTOP")` pauses it: it still holds the pidfile but sends nothing, so whatever reaches the relay meanwhile came from a hook (BS-NEW-15) |
| `sb.helper.startPastFirstSweep(opts)` | `start`, then wait until its FIRST SWEEP is over (a dead-pid probe row plus a queued phone command; the command is drained only after the sweep). Use it before writing a row the first sweep must not see. `watchdog.pid`, `lan.json` and a LAN ping all come BEFORE the first sweep |
| `await sb.tty(argv, { cwd, parents })` | a live process with a real controlling terminal (script(1)'s pty), `ps` command line `argv`, cwd `cwd`, under `parents` (outermost first; `script` sits between them and the process): `{pid, tty, kill()}` |
| `sb.livePid()`, `sb.liveProcess(argv?, { parents, cwd })`, `await sb.deadPid()` | pids for records: alive for the whole case / alive until you `kill()`, and with `argv` its `ps` command line is exactly that (a stand-in `codex` TUI, `cc-watchdog`, `ChatGPT.app`), under `parents` / exited and reaped |
| `await sb.pty(argv, steps, { env, cols, rows, waitS })` | `argv` on a real terminal driven by expect(1): each `[want, keys]` step waits for `want` then sends `keys` (`@sleep ms`, `@kill SIG`, `@cols n`, `@stty`). `{exitCode, out, run}`. Needs `/usr/bin/expect` (a Linux runner must install it); keep `want` short and ASCII (macOS expect 5.45 can SIGBUS on long multibyte patterns) |
| `sb.legacy("2.5.3").run(entry, opts)` / `.start` | an entry of the vendored 2.5.3 release, always `run.sh <root>/dist/<entry>.mjs` |
| `sb.helperProcesses()` | this sandbox's helper processes: started from this checkout's plugin or a sandbox copy AND running in the sandbox (never the developer's, never another case's) |
| `sb.waitFor(fn, { what, timeoutMs })` | polls until `fn` returns something truthy; the timeout names `what` (see "Waiting" below) |
| `await sb.lanReady()` | the helper's LAN listener answers a ping. Not the same as `lan.json` existing: the listener binds (and writes it) before its first sweep gives it the pairing key, and answers 400 until then. Call it before a first LAN request the case expects to succeed |

### Stand-ins

| Call | Does |
| -- | -- |
| `await sb.codexAppServer({ connections?, loaded? })` | a fake Codex app-server (`harness/fake-codex.ts`): its daemon on `$CODEX_HOME`'s control socket and a fake `codex` whose `app-server proxy` speaks websocket JSON-RPC. Returns `{log(), received(), send(msg), waitFor(what, pred), stop()}`; `send({$endStdout: true})` is "the daemon went away" |
| `await sb.opencode(scenario, { env, argv })` | the built OpenCode plugin played by a fake OpenCode server (`harness/opencode-driver.mjs`, whose header documents scenarios), against the engine's real `opencode-bridge` (the entry scan adds it to every case that calls `.opencode(`): `{r, calls, directory}` |

### Processes and isolation

Each sandbox starts one `spec-sandbox` process (`harness/spawner.ts`): a small perl spawner, detached from
the test runner (its parent is launchd). Every process a case starts is forked by it, so:

- the parent chain an engine guard walks is the case's own (`parentArgv` / `parents`), then `spec-sandbox`,
  then launchd: nothing of the developer's tree (terminal app, herdr, `claude -p`, claude-mem) leaks in;
- every stand-in (`sb.liveProcess(argv)`, `sb.tty`) runs with the sandbox's tag in front of its command
  line (`nomo-spec:<pid> /opt/bin/codex`). With `NOMO_TEST_PROC_TAG` set, the engine's whole-process-table
  scans (Codex TUI discovery and locate, the Codex desktop-app lookup, herdr clients) see only this
  sandbox's tagged processes, tag removed, and a single process's command line loses the tag too. A real
  helper on the Mac sees argv[0] = the tag and never takes a fake `codex` TUI for a real one (it once
  posted them to the owner's phone); `spec/harness/isolation.test.ts` checks exactly that. Three copies of
  the suite can run at once;
- close() kills what is left, then every helper of the sandbox (`harness/helpers.ts`: started from this
  checkout's or a sandbox copy's plugin and running in the sandbox), and fails the case if one survives; a
  preload `afterAll` fails the run if any sandbox it made still has a helper (and removes it). If the test
  runner dies, the spawner kills its process group and exits.

A process's stdout and stderr go to files under `<root>/procs/` and are read when it exits (a background
grandchild holding them never delays `done`).

### Test switches

Plan §6.3; each one's default and exactly what it touches are in the header of `src/core/test-seams.ts` (the
one place they are defined, also listed in the main README):

| Switch | Use it for |
| -- | -- |
| `NOMO_POLL_MS`, `NOMO_IDLE_GRACE_MS` | multi-sweep and idle-exit cases |
| `NOMO_NO_SERVICES=lan,bridge,activity,presence` | a helper with only what the case needs |
| `NOMO_HOLD_POLL_MS=100` | any hold that polls (the 3 s poll, 4 s re-ask, 1 s POST pause and jitter scale together) |
| `NOMO_TIME_SCALE=0.01` | presence, activity ticks, LAN answer echo / TTL / frame grace / hint refresh, Antigravity settle tick, Codex reconnect back-off and daemon cooldown, resend back-off cap, waiting-beat clock, the OpenCode plugin's trust window / idle guard / window watcher |
| `NOMO_CODEX_REQUIREMENTS_PATH` | the prompt-user gate's `requirements.toml` |
| `NOMO_TEST_PLATFORM=linux` | terminal focus on a non-macOS machine (BS-AD-24) |
| `NOMO_RUNTIME_CANDIDATES=/nope` | run.sh's fixed runtime paths (a missing path = none), to reach the cache and the login-shell probe (BS-AG-04…08) |
| `NOMO_TEST_NUMBERED_PROMPT=1` | the installer's numbered fallback prompt (BS-AG-72) |
| `NOMO_APPROVE_HOLD_DEADLINE_MS`, `NOMO_APPROVE_ENTRY_CAP_MS` | an Antigravity / Devin approval hold that ends unanswered (BS-AG-204, -268) |
| `NOMO_TEST_WATCHDOG_CHECK_LOG=<file>` | count the OpenCode bridge's full helper checks (BS-AG-323, -368) |
| `NOMO_TEST_OPENCODE_BRIDGE=<bin>` | the OpenCode plugin starts `<bin> opencode-bridge` instead of its root's `bin/nomo-<platform>` (or the run.sh fallback). Unit tests point it at a fake bridge; a case may point it at nothing (BS-AG-322) or a stand-in (BS-AG-708) |
| `NOMO_TEST_HOSTNAME=<name>` | the machine-name fallback (BS-AG-329) |
| `NOMO_TEST_WRITE_GATE=<file>` | a hook waits between helper-confirm and its frame write while `<file>` exists (BS-TR-10) |
| `NOMO_TEST_COURIER_GATES=<dir>` | force an interleaving: the courier pauses while `<dir>/plan` exists (a scan before it plans; in Rust a doorbell scan, before its one-step listing and plan) and while `<dir>/lock` exists (before a session-lock attempt), and the helper loop pauses while `<dir>/sweep` exists (right before the sweep), each with `<dir>/<point>.waiting` on disk meanwhile, removed once the step has run (BS-TR-402, BS-TR-403) |
| `NOMO_TEST_LAN_GATES=<dir>` | hold a LAN frame-store pass in flight: the pass pauses after listing `sessions/` (before any record is judged against the pairing) while `<dir>/pass` exists, with `<dir>/pass.waiting` on disk until the pass is over (BS-TR-501) |
| `NOMO_CURSOR_INSTALL_TEST_GATE=<dir>` | the Cursor installer (`plugin/scripts/cursor-install.mjs`) waits in EVERY attempt's gap (temp file written, before the re-read): attempt n writes `<dir>/attempt-<n>` and blocks until `<dir>/go-<n>` exists (at most 10 s). BS-AG-153 rewrites hooks.json in all five gaps, so the "kept changing" refusal is reached on purpose |
| `NOMO_TEST_UID=<uid>` | the state-dir owner checks compare against `<uid>`, standing for a state dir another user owns: the outbox's (BS-TR-66, BS-TR-67) and, in the Rust engine, the whole-folder guard that keeps every entry out of it (plan D93, BS-NEW-124) |
| `NOMO_TEST_NOW_MS` | a process clock that starts elsewhere (prefer back-dated fixture files) |
| `NOMO_ENGINE` | set by the harness (ts or rust): which engine `run.sh` and the Antigravity wrappers start until M13. Never set it in a case (BS-NEW-108 unsets it to act as a user's machine) |
| `NOMO_DEV_UPKEEP=1` | a developer's engine build keeps the hook shim current, as a release build does (BS-NEW-100…107) |
| `NOMO_TEST_PROC_TAG` | set by the harness: process-table scans see only this sandbox's tagged stand-ins. Never set it in a case |

They shorten waits only; request timeouts and age gates never scale. Assert scaled numbers relative to the
scale you set. For one quiet sweep:
`sb.helper.sweepOnce({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } })`.

### Files and fixtures

| Call | Does |
| -- | -- |
| `sb.file(p)` | `{exists, text, json(), mode: "0600", size, path}`. `p`: relative = state dir, `~/x` = sandbox HOME, absolute as is |
| `sb.write(p, content, { mode, mtimeMs })` | object → JSON; default mode 0600; `mtimeMs` back-dates |
| `sb.ls(p)` | sorted names |
| `sb.record(id, fields)` | `sessions/<id>.json`: a live, paired, working Claude record; `fields` override |
| `sb.trace(event?)`, `sb.trace(event, "permission-trace.log")` | parsed trace lines |
| `sb.claudeTranscript(lines, name?)` | `~/.claude/projects/proj/<name>.jsonl`, returns the path |
| `sb.codexRollout(id, lines, date?)` | `$CODEX_HOME/sessions/Y/M/D/rollout-…-<id>.jsonl` |
| `sb.fakeBin(name, shBody)` / `sb.fakeCalls(name)` | a fake tool first on PATH that logs its argv / those argv (an arg may span lines, e.g. an AppleScript). It replaces a file or symlink of that name, never writes through one (`bin/bun` links to the real runtime) |
| `sb.pluginCopy(version?)` | a copy of `plugin/` at `<root>/plugins/cache/nomo/<version>`; pass it as `pluginRoot`. Shaped like the selected engine's tree: under ts without `bin/`, under rust with `bin/` and the forwarding `dist/<entry>.mjs` files (`bun build.ts --forwarding`) |
| `rebuildPluginCopy(root)` (import) | makes that copy ANOTHER BUILD of the same version: its helper build stamp differs and nothing else. Under ts one comment line is appended to `dist/cc-watchdog.mjs` (the bundle's bytes are the stamp); under rust the copy's `bin/nomo-<platform>` is replaced by a second binary built from the same engine sources plus one inert file under `src/` (the stamp is baked in at compile time, plan D5). That binary is a debug build cached in `engine/target/spec-rebuild/`, keyed by a hash of the engine sources and the plugin version: built once per engine change (about 20 s with the dependencies already compiled there), only when a case calls it (BS-NEW-08) |
| `jsonl(lines)` | JSONL text |

### The fake relay: `sb.relay`

Answers like the real worker (auth, envelope schema, ordering by `ts`, blob-less end deletes, watchdog-role
rules, decisions, full text, presence, pairing), and records every request:
`{n, route: "POST /v1/cc/event", headers, json, text, at, abortedAt?, status, reply, violation?}`.

| Call | Does |
| -- | -- |
| `sb.relay.find("GET /v1/cc/decision/:id")`, `sb.relay.events()` | matching requests / every event body, in order |
| `await sb.relay.waitFor(route, { count, timeoutMs })` | the `count`-th match |
| `sb.relay.on(route, reply1, reply2, …)` | script a route; replies are used in order, the last repeats. A reply is `{status, json, delayMs, hang, drop}` or a function of the request (return `undefined` for the normal answer). `drop: true` resets the connection without answering (a transport failure: the client's request throws); the request is recorded with `dropped: true` |
| `sb.relay.answer(requestId, blob)` / `sb.relay.queueCommand(blob, id)` | the phone answered / a command for the next watchdog POST |
| `sb.relay.holds = false`, `sb.relay.channel = 7` | decision POST answers `{hold:false}` / `/pair/start` returns a code channel |
| `await sb.relay.stop()` | close the port (connection refused from now on) |

**Contract check:** a request the real worker would refuse as malformed (bad envelope, `"blob": null`,
url-safe blob, extra presence key, missing auth, `x-cc-version` that is not plain numbers) fails the case
with the reason, even when the case itself asserts nothing about it.

### The fake phone: `sb.phone`

Its own WebCrypto (`harness/crypto.ts`), strict like the real phone (standard padded base64 only).

| Call | Does |
| -- | -- |
| `await sb.phone.open(blob)` / `openText(blob)` | the sealed JSON, parsed (`Object.keys` = sealed order) / exact text |
| `await sb.phone.seal(value)` | a blob under the pairing key (for record fixtures) |
| `await sb.phone.answerNextDecision({ decision: "allow" }, { count })` | waits for the hold's POST, answers it through the relay |
| `await sb.phone.answer({...})`, `await sb.phone.command({ kind, sessionId })` | sealed answer (ts in s) / command (ts in ms, fresh nonce) |
| `await sb.phone.lan(op, payload, { ts, nonce, key })` | one request to the helper's LAN listener: `{status, nonce, reply}` |
| `await sb.phone.claim({ deviceName, suspended, qrSecret, swapEphemeralKey })` | claims the LATEST pending pairing (`/pair/start`); the phone then holds the new key (`sb.phone.key`). `qrSecret` (another secret) or `swapEphemeralKey` make a tampered claim the engine must refuse |

### Waiting

Two kinds of wait, never mixed up:

- **Something must happen** (a file appears and is whole, a request arrives, a process starts): wait for
  exactly that with `sb.waitFor(() => …, { what })`, `sb.relay.waitFor(route, { count })` or
  `app.waitFor(…)`. Never `Bun.sleep` and then look: a busy machine makes that a flake, an idle one makes it
  slow. Check what makes the thing complete (a JSON file parses, a log line is whole), not just that it
  exists. The bound is generous (default 10 s): it only decides how long a broken case takes to fail.
- **A relay request's answer** (`status`, `reply`, `dropped`): a request is recorded when it ARRIVES, and
  those fields are filled in only when the relay answers (after scripted delays, hangs and the worker's own
  checks). A wait that returns a request (`sb.relay.waitFor(route)`, `sb.waitFor(() => sb.relay.find(…)[n])`)
  returns at arrival. Before reading its answer, use `sb.relay.waitFor(route, { answered: true })` or
  `await sb.relay.answered(req)`; `req.answeredAt` is set once it is final. Reading the answer right after a
  sender that waited for it has exited (a hook, `sweepOnce`) is fine; after a wait on a running helper, a
  courier or the OpenCode driver, it is not.
- **The helper's first sweep** is over only when `sb.helper.startPastFirstSweep(opts)` returns. A row written
  after `sb.helper.start` / `lan.json` / `sb.lanReady()` can still be seen by the first sweep (the Rust
  engine's first sweep lands ~20 ms after the bind).
- **Something must NOT happen** ("no second POST", "the card stays"): a fixed `Bun.sleep` window after a
  barrier, with a comment saying what would land in it. Never shorten one to save time; a shorter window
  proves less. The only way to make it quicker is a scale seam both engines honour (`NOMO_HOLD_POLL_MS`,
  `NOMO_TIME_SCALE`, `NOMO_POLL_MS`), with the window written relative to the scale.

### Assertions

- bun's `expect`, with `expect.any(Number)`, `expect.stringMatching(/…/)` inside `toEqual`.
- **Avoid `toMatchObject` with asymmetric matchers on a value you use again**: bun 1.4 writes the matchers'
  results INTO the received object (a later `expectJson` or `toEqual` on it then fails or passes wrongly). Prefer
  `toEqual` / `expectJson` with `expect.any(…)`, or pass a copy (`{ ...x }`).
- `expectJson(actual, expected)`: same values AND the same key order at every level. Use it for blobs,
  envelopes, records and frames, where order is part of the contract.
- `expectRecentMs(ts, t0)`: an epoch-ms stamp taken during the case. Never compare clocks for equality.
- **A latency bound measures only what the row promises.** macOS assesses a freshly written executable on its
  first exec (0.4-0.9 s on a busy Mac, more in Low Power Mode; ~20 ms after that): exec a script the case just
  wrote (a plugin copy, a stub) once off the clock before timing it (see `wrapperWith` in
  `behaviour/ag/antigravity-hook-sh.test.ts`). The bar is "passes on a slow but correct machine".
- Random ids (requestId, nonces) come from the request body; match them by pattern.

## Debugging a failing case

The failure message carries the whole sandbox:

```
── sandbox (ts)  /var/folders/…/nomo-spec-ftidEc  (NOMO_SPEC_KEEP=1 keeps it)
── processes (1)
  cc-status  pid 43472  exit 0  78 ms
    stdin:  {"session_id":"s1","hook_event_name":"PreToolUse",…}
    stdout: (empty)
    stderr: (empty)
── relay (1 requests)
  #1 POST /v1/cc/event → 200  x-cc-version=2.5.4 x-cc-approvals=on
    body:  {"v":2,"sessionId":"s1","op":"update",…,"blob":"⟨sealed {\"status\":\"working\",…}⟩"}
    reply: {"ok":true,"pushed":true,"ended":false}
── state dir
  0600     868  sessions/s1.json
── session-trace.log (last 1 of 1)
  {"ts":…,"event":"create","sessionId":"s1",…}
```

Blobs are shown opened. `NOMO_SPEC_KEEP=1` keeps the directory so you can re-run the printed command line
by hand: the report prints each argv and the env line to put in front of it. A case that hangs fails at its
`timeoutMs` with the same report. If a case passes alone and fails in the suite, look for a fixed port or a
real-time race; every case must pass three runs in a row.

## `bun test` versus `bun test spec/`

Plain `bun test` also runs `spec/` (under `NOMO_ENGINE=ts`), because a bunfig `root` that excludes it would
also break the documented `bun test spec/`. The upside: the TypeScript line can never drift from its spec
unnoticed, and `plugin/dist` must stay built. The cost: the default run is slow with ~1040 cases (about 13
minutes sequentially, measured 2026-11-30 on a busy Mac; under 4 minutes through `bun tools/spec-run.ts`), mostly
waiting on real processes and unscaled request timeouts, and a source edit without `bun build.ts` turns spec cases
red. Revisit when the suite passes a few minutes (options: a `.spec.ts` suffix with its own script, or a CI-only
spec job).

## Golden vectors

`bun spec/gen-vectors.ts` writes `vectors/<family>.json` from the TypeScript functions; `--check` fails on
drift, and `vectors/vectors.test.ts` runs that check in the suite. File shape:
`{family, source, note?, rows: [{name, input, expected}]}`. Byte-exact outputs (sealed JSON, envelope text)
are stored as strings. Families so far: `blob-seal`, `plan-op`, `envelope`, `record-roundtrip`, `full-text-open` (the frozen NOM-239 seal→open vectors the app shares, copied from `src/core/full-text-vectors.json` and only checked against TypeScript's `openFullText`, since their IVs are random), `redact-command-line` (NOM-242: the only on-disk form of a process command line), and `truncate-utf16`, whose expected values are hand-written (planned difference D1: what Rust must do, not what TypeScript does) and only checked by the generator. Add one by adding an entry to
`FAMILIES` in `gen-vectors.ts` with deterministic inputs (fixed keys, IVs, clocks; cwds that do not exist).

## Test ledger

`test-ledger.csv`, one row per existing TypeScript test (seeded from a junit run:
`bun test src --reporter=junit --reporter-outfile=/tmp/j.xml && bun tools/checklist-coverage.ts --seed-ledger /tmp/j.xml`;
re-seeding keeps classified rows). Columns: `file,describe,test,class,target,note`. The coordinator
classifies it centrally; case builders never edit it.

| class | meaning | target |
| -- | -- | -- |
| B | visible from outside a process | the `BS-*` case id |
| V | pure function with an input and an output | the vector family |
| R | internal rule, no outside view | the checklist row id (`UNIT-ONLY` row, Rust unit test) |
| K | tests code that stays (installers, shell, OpenCode plugin) | `kept` |
| D | TypeScript plumbing only | empty; `note` says why (required — the owner reads every D row) |
