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
NOMO_ENGINE=rust bun test spec/   # the Rust binary (skipped until it answers `nomo --entries`)
bun tools/checklist-coverage.ts   # which checklist rows still need a case (--run: and pass, --list: every row)
```

## Rules for case builders

1. **You own one part.** Write only in `spec/behaviour/<part>/` (`new/` for the plan's NEW rows). Inside it,
   one file per checklist component (the `#### <PART>: <component>` headings), named after it in kebab-case;
   move the exemplars into the right file as you go.
2. **Import only `spec/harness`** (and `bun:test`, `node:*`). Never import anything under `src/` or `plugin/`.
3. **Never edit `spec/harness/`, the seams (`src/core/test-seams.ts` and their call sites), `plugin/dist`, or
   the checklist.** Need a new helper, seam or fixture? Ask the coordinator; one person changes shared code.
4. **Real processes over fakes.** Liveness: `sb.livePid()` / `sb.deadPid()`. A TUI: `sb.tty(argv, { cwd })`.
   A stand-in helper or agent: `sb.liveProcess(argv)`. Who launched the hook: `parentArgv`. No fake `ps`
   or `lsof`: the Rust engine reads the kernel (plan D2), so such a case would not carry over. Fake tools
   on PATH (`sb.fakeBin`) only for programs the engine runs by name (`osascript`, `codex`, `git`, …).
5. **Launch-sensitive cases set `parentArgv`.** Without it the hook's parent is the test runner, which stays
   alive (a convenient live agent pid) but is not what any guard expects to see.
6. **A row is covered** when every case id its `Behaviour case(s)` cell cites exists and passes. Check with
   `bun tools/checklist-coverage.ts --run --part <PART> --list`. Classify the ledger rows (`test-ledger.csv`)
   for the tests your rows list under `Existing tests`.
7. **Never weaken a case to make it pass.** If the TypeScript engine disagrees with a checklist row, write
   the case as the row says, do not land it red, and hand it to the coordinator with the evidence (the
   failure report, the trace line, the facts section). The coordinator corrects the row or the engine;
   nobody papers over it. (BS-WDA-04 and BS-AG-157 went this way in M1.)
8. Cases must be deterministic: no fixed ports, no wall-clock equality, timing only through the seams.
   Run your part three times in a row before handing it back.

## Layout

| Path | What |
| -- | -- |
| `harness/` | the only thing cases import (`../../harness`) |
| `behaviour/<part>/*.test.ts` | cases, one folder per checklist part: `hk hd ad tr wda wdb ag` (launch and mixed-version cases from the plan's NEW table go in `new/`) |
| `fixtures/2.5.3/` | the released 2.5.3 plugin (`sb.legacy("2.5.3")`), for mixed-version cases. See its `SOURCE` |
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
| run.sh / hook-shim.sh from a plugin copy | `behaviour/ag/launch-and-agents.test.ts` BS-AG-09, -19 |
| another agent's hook with argv | BS-AG-157 |

## Harness API

### `spec(id, title, [options], async (sb) => …)`

Options: everything `sandbox` takes, plus `timeoutMs` (default 30 s), `allowViolations`, and `entries`.

**Under `NOMO_ENGINE=rust`** a case runs only when every entry it uses is listed by `nomo --entries` (the M2
contract); otherwise it is skipped with `[rust lacks: <entries>]` in its title. The entries are read from
the case's source (entry names in quotes or `dist/<entry>.mjs` paths; `sb.helper.*` means `cc-watchdog`).
Pass `entries: [...]` only when the name is built at run time.

Sandbox options:

| Option | Default | Effect |
| -- | -- | -- |
| `paired` | `true` | a completed `config.json` for the test pairing (url = the fake relay) |
| `machineName` | `"Test Mac"` | `config.json` machineName; `null` leaves it out |
| `helper` | `false` | when false, `NOMO_SKIP_WATCHDOG=1`, so no hook spawns a detached helper. Start one with `sb.helper` |
| `env` | — | extra environment for every process; `undefined` removes a variable |
| `installShim` | `true` | pre-install `hook-shim.sh` + stamp as run.sh would, so run.sh writes nothing. Launch cases pass `false` |

The environment is built from scratch, never inherited: temp `HOME`, `NOMO_CC_DIR` = `$HOME/.config/cc-status`,
`CODEX_HOME`, `XDG_*`, `TZ=UTC`, `NOMO_WORKER_URL` and the config url both = the fake relay, `NOMO_NO_OPEN=1`,
`CLAUDE_CODE_ENTRYPOINT=cli`, `PATH` = sandbox bin (bun, node, fake `codex`, fake `osascript`) + system dirs.

### Running things

| Call | Returns |
| -- | -- |
| `sb.run(entry, { stdin, args, env, cwd, parentArgv, timeoutMs, pluginRoot })` | `RunResult` `{exitCode, signal, stdout, stderr, ms, pid, timedOut}` after exit. `stdin`: object → JSON, string → as is, omitted → `/dev/null` |
| `sb.start(entry, opts)` | `Proc` `{pid, done, kill(sig), stdin?}` without waiting (`keepStdinOpen: true` for a writable stdin) |
| `sb.exec(argv, opts)` | any command line in the sandbox env (run.sh, hook-shim.sh, `node dist/x.mjs`) |
| `parentArgv: "claude -p --output-format stream-json"` | the entry runs as the child of a process whose `ps -o args=` is exactly that (an array = a chain, outermost first) |
| `sb.helper.sweepOnce(opts)` | `cc-watchdog --sweep-once`: one iteration, outbox drained, exit |
| `sb.helper.start(opts)` / `sb.helper.stop()` | a long-running helper (resolves once it holds `watchdog.pid`) / SIGTERM it |
| `await sb.tty(argv, { cwd })` | a live process with a real controlling terminal (pty), `ps` command line `argv`, cwd `cwd`: `{pid, tty, kill()}` |
| `sb.legacy("2.5.3").run(entry, opts)` / `.start` | an entry of the vendored 2.5.3 release, always `run.sh <root>/dist/<entry>.mjs` |
| `sb.helperProcesses()` | processes from this checkout or sandbox whose command line is a helper (never the developer's own) |
| `sb.livePid()`, `sb.liveProcess(argv?)`, `await sb.deadPid()` | pids for records: alive for the whole case / alive until you `kill()`, and with `argv` its `ps` command line is exactly that (a stand-in `codex` TUI or `cc-watchdog`) / exited and reaped |
| `sb.waitFor(fn, { what, timeoutMs })` | polls until `fn` returns something truthy; the timeout names `what` |

Test switches (plan §6.3; defaults in `src/core/test-seams.ts`, also in the main README):

| Switch | Use it for |
| -- | -- |
| `NOMO_POLL_MS`, `NOMO_IDLE_GRACE_MS` | multi-sweep and idle-exit cases |
| `NOMO_NO_SERVICES=lan,bridge,activity,presence` | a helper with only what the case needs |
| `NOMO_HOLD_POLL_MS=100` | any hold that polls (the 3 s poll, 4 s re-ask, 1 s POST pause and jitter scale together) |
| `NOMO_TIME_SCALE=0.01` | presence, activity ticks, LAN answer echo, Antigravity settle tick, Codex reconnect back-off |
| `NOMO_CODEX_REQUIREMENTS_PATH` | the prompt-user gate's `requirements.toml` |
| `NOMO_TEST_NOW_MS` | a process clock that starts elsewhere (prefer back-dated fixture files) |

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
| `sb.fakeBin(name, shBody)` / `sb.fakeCalls(name)` | a fake tool first on PATH that logs its argv / those argv |
| `sb.pluginCopy(version?)` | a copy of `plugin/` at `<root>/plugins/cache/nomo/<version>`; pass it as `pluginRoot` |
| `jsonl(lines)` | JSONL text |

### The fake relay: `sb.relay`

Answers like the real worker (auth, envelope schema, ordering by `ts`, blob-less end deletes, watchdog-role
rules, decisions, full text, presence, pairing), and records every request:
`{n, route: "POST /v1/cc/event", headers, json, text, at, abortedAt?, status, reply, violation?}`.

| Call | Does |
| -- | -- |
| `sb.relay.find("GET /v1/cc/decision/:id")`, `sb.relay.events()` | matching requests / every event body, in order |
| `await sb.relay.waitFor(route, { count, timeoutMs })` | the `count`-th match |
| `sb.relay.on(route, reply1, reply2, …)` | script a route; replies are used in order, the last repeats. A reply is `{status, json, delayMs, hang}` or a function of the request (return `undefined` for the normal answer) |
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
| `await sb.phone.claim({ deviceName, suspended })` | claims the pending pairing; the phone then holds the new key |

### Assertions

- bun's `expect`, including `toMatchObject`, `expect.any(Number)`, `expect.stringMatching(/…/)`.
- `expectJson(actual, expected)`: same values AND the same key order at every level. Use it for blobs,
  envelopes, records and frames, where order is part of the contract.
- `expectRecentMs(ts, t0)`: an epoch-ms stamp taken during the case. Never compare clocks for equality.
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
unnoticed, and `plugin/dist` must stay built. The cost: the default run gets slower as the 658 cases land
(about 10 s today), and a source edit without `bun build.ts` turns spec cases red. Revisit when the suite
passes a few minutes (options: a `.spec.ts` suffix with its own script, or a CI-only spec job).

## Golden vectors

`bun spec/gen-vectors.ts` writes `vectors/<family>.json` from the TypeScript functions; `--check` fails on
drift, and `vectors/vectors.test.ts` runs that check in the suite. File shape:
`{family, source, note?, rows: [{name, input, expected}]}`. Byte-exact outputs (sealed JSON, envelope text)
are stored as strings. Families so far: `blob-seal`, `plan-op`, `envelope`. Add one by adding an entry to
`FAMILIES` in `gen-vectors.ts` with deterministic inputs (fixed keys, IVs, clocks; cwds that do not exist).

## Test ledger

`test-ledger.csv`, one row per existing TypeScript test (seeded from a junit run:
`bun test src --reporter=junit --reporter-outfile=/tmp/j.xml && bun tools/checklist-coverage.ts --seed-ledger /tmp/j.xml`;
re-seeding keeps classified rows). Columns: `file,describe,test,class,target,note`.

| class | meaning | target |
| -- | -- | -- |
| B | visible from outside a process | the `BS-*` case id |
| V | pure function with an input and an output | the vector family |
| R | internal rule, no outside view | the checklist row id (`UNIT-ONLY` row, Rust unit test) |
| K | tests code that stays (installers, shell, OpenCode plugin) | `kept` |
| D | TypeScript plumbing only | empty; `note` says why (required — the owner reads every D row) |
