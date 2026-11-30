// HK: Pairing completion — ledger GAP fills (checklist HK-119, HK-121): a code-path claim against a
// QR-only pending config, and whether a flushed stash attaches the helper. Wave 2 adds the stash's agent
// literal (HK-132), gone-strikes across a pending/tampered completion (HK-156), codex-notify's corrective
// done (HK-146/149), the outbox path's provisional reconcile (HK-73), the already-correct notify repair
// (HK-143) and the trace scrub's idempotence (WDB-99).
import { expect } from "bun:test";
import { randomBytes } from "node:crypto";
import { statSync } from "node:fs";
import { PLUGIN_VERSION, type Sandbox, spec } from "../../harness";

const TAMPERED = "The phone's response could not be decrypted — the QR may have been tampered with. Run /nomo-cc:pair again.";
const wait = (sb: Sandbox) => sb.run("pair", { args: ["wait", "--timeout", "5"] });
const lastLine = (s: string) => s.trim().split("\n").at(-1);

spec("BS-HK-120", "a claim marked path:\"code\" against a QR-only pending config (no codeIkm) is tampered and writes nothing", { paired: false }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  const before = sb.file("config.json").text;
  expect(JSON.parse(before)).not.toHaveProperty("codeIkmB64");
  await sb.phone.claim();
  // The same claim, keyed off the QR secret, but saying it came through the one-time code.
  const claim = sb.relay.pairings.get(sb.phone.pairingId)!.claim!;
  claim.path = "code";

  const r = await wait(sb);
  expect(r.exitCode).toBe(1);
  expect(lastLine(r.stdout)).toBe(TAMPERED);
  expect(sb.file("config.json").text).toBe(before);
  expect(sb.relay.find("POST /v1/cc/pair/ack")).toEqual([]);

  // Control: the very same claim on the QR path completes.
  claim.path = "qr";
  expect((await wait(sb)).exitCode).toBe(0);
  expect(sb.file("config.json").json()).toHaveProperty("e2eKeyB64");
});

spec("BS-HK-121", "a flushed stash with no pid is POSTed but writes no record and starts no helper; a live one also starts the helper", { paired: false, helper: true, env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } }, async (sb) => {
  const blob = { status: "working", title: "Stashed turn", machine: "Test Mac", label: "proj", sid: "s1" };
  /** `pair` (spawning no helper itself), the stash, the claim, then `pair wait` with helpers allowed. */
  const pairWithStash = async (stash: Record<string, unknown>) => {
    expect((await sb.run("pair", { env: { NOMO_SKIP_WATCHDOG: "1" } })).exitCode).toBe(0);
    sb.write("pending-event.json", { sessionId: "s1", op: "update", prio: 0, blob, stashedAt: Date.now(), ...stash });
    await sb.phone.claim();
    expect((await wait(sb)).exitCode).toBe(0);
    expect(sb.file("pending-event.json").exists).toBe(false);
  };

  await pairWithStash({});
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["s1"]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
  await Bun.sleep(1000); // a detached helper would have written its pidfile by now
  expect(sb.helperProcesses()).toEqual([]);
  expect(sb.file("watchdog.pid").exists).toBe(false);

  await pairWithStash({ pid: sb.livePid() });
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["s1", "s1"]);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ pid: sb.livePid(), title: "Stashed turn" });
  await sb.waitFor(() => sb.helperProcesses().length > 0 && sb.file("watchdog.pid").exists, { what: "the helper the flush ensured", timeoutMs: 10_000 });
});

spec("BS-HK-122", "a flushed stash keeps ITS agent literal on the record, an unknown one (kilo) verbatim; a Claude stash writes no agent key", { paired: false }, async (sb) => {
  for (const agent of ["opencode", "kilo", undefined]) {
    const id = `s-${agent ?? "claude"}`;
    const blob = { status: "done", title: "t", machine: "Test Mac", label: "api", ...(agent ? { agent } : {}) };
    expect((await sb.run("pair")).exitCode).toBe(0);
    sb.write("pending-event.json", { sessionId: id, op: "update", prio: 0, blob, stashedAt: Date.now(), pid: sb.livePid() });
    await sb.phone.claim();
    expect((await wait(sb)).exitCode).toBe(0);
    const rec = sb.file(`sessions/${id}.json`).json();
    expect([id, rec.agent]).toEqual([id, agent]);
    expect([id, "agent" in rec]).toEqual([id, agent !== undefined]);
    expect(await sb.phone.open(sb.relay.events().at(-1).blob)).toEqual(blob);
  }
});

spec("BS-HK-123", "a pending poll, a helper sweep while pending, and a tampered claim leave gone-strikes alone; only a completed pairing deletes it", { paired: false }, async (sb) => {
  const strikes = JSON.stringify({ pairingId: "old", n: 1 });
  expect((await sb.run("pair")).exitCode).toBe(0);
  sb.write("gone-strikes", strikes);
  // Pending: no claim yet. `pair wait` polls and gives up; the helper's self-heal polls too.
  expect((await sb.run("pair", { args: ["wait", "--timeout", "1"] })).exitCode).toBe(0);
  await sb.helper.sweepOnce({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } });
  expect(sb.relay.find("GET /v1/cc/pair/status").length).toBeGreaterThanOrEqual(2);
  expect(sb.file("gone-strikes").text).toBe(strikes);
  // A claim sealed under the wrong secret: tampered, refused, strikes untouched.
  await sb.phone.claim({ qrSecret: randomBytes(16) });
  const tampered = await wait(sb);
  expect([tampered.exitCode, lastLine(tampered.stdout)]).toEqual([1, TAMPERED]);
  expect(sb.file("gone-strikes").text).toBe(strikes);
  // A real completion clears them.
  expect((await sb.run("pair")).exitCode).toBe(0);
  await sb.phone.claim();
  expect((await wait(sb)).exitCode).toBe(0);
  expect(sb.file("gone-strikes").exists).toBe(false);
});

const notifyPayload = (thread: string, turn = "u1") => JSON.stringify({
  type: "agent-turn-complete", "thread-id": thread, "turn-id": turn, cwd: "/tmp/p", "input-messages": ["Fix the bug"], "last-assistant-message": "done",
});

spec("BS-HK-124", "codex-notify over a record mid-work sends the corrective done with the cached turn anchor; a same-turn record still sentDone:false after the wait gets it too, turnId kept", async (sb) => {
  // The Stop hook failed: a working Codex record with a cached turn anchor and no turnId.
  sb.record("t1", { agent: "codex", turnStartedAt: 1_751_900_000 });
  await sb.run("codex-notify", { args: [notifyPayload("t1")], env: { NOMO_NOTIFY_DEFER_MS: "0" } });
  const [done] = sb.relay.events();
  expect(done).toMatchObject({ sessionId: "t1", op: "done" });
  expect(await sb.phone.open(done.blob)).toMatchObject({ status: "done", agent: "codex", turnStartedAt: 1_751_900_000 });
  expect(sb.file("sessions/t1.json").json()).toMatchObject({ op: "done", sentDone: true });

  // Deferral: the record stays sentDone:false on the same turn through the whole wait → notify sends.
  sb.record("t2", { agent: "codex", turnId: "u1" });
  const r = await sb.run("codex-notify", { args: [notifyPayload("t2")], env: { NOMO_NOTIFY_DEFER_MS: "300" } });
  expect(r.ms).toBeGreaterThanOrEqual(300);
  expect(sb.relay.events().map((e) => [e.sessionId, e.op])).toEqual([["t1", "done"], ["t2", "done"]]);
  expect(sb.file("sessions/t2.json").json()).toMatchObject({ op: "done", sentDone: true, turnId: "u1" });
});

const provisional = (sb: Sandbox, pid: number) =>
  sb.write(`sessions/codex-pid-${pid}.json`, { pid, machine: "Test Mac", label: "p", ts: Date.now(), transcript: "", lastEvent: "working", sentDone: false, op: "start", prio: 0, agent: "codex", provisional: true });
const codexTool = { session_id: "c1", turn_id: "t1", hook_event_name: "PreToolUse", tool_name: "shell", cwd: "/tmp/p", transcript_path: "" };

spec("BS-HK-125", "a Codex hook whose frame goes into the outbox does not end its TUI's provisional row itself: no POST, the provisional left for the helper", async (sb) => {
  const helper = sb.liveProcess("bun /opt/nomo/dist/cc-watchdog.mjs");
  sb.write("watchdog.pid", `${helper.pid} ${PLUGIN_VERSION}`);
  const sentinel = `codex-pid-${sb.parentPid}`;
  provisional(sb, sb.parentPid);
  sb.record("c1", { agent: "codex" });
  const r = await sb.run("codex-status", { stdin: codexTool, env: { NOMO_SKIP_WATCHDOG: undefined } });
  expect(r.exitCode).toBe(0);
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls("outbox").map((n) => sb.file(`outbox/${n}`).json().sessionId)).toEqual(["c1"]);
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(true);
  expect(sb.trace("provisional-end")).toEqual([]);

  // Control: the direct path ends it first, then posts the event.
  await sb.run("codex-status", { stdin: codexTool, env: { NOMO_OUTBOX: "0" } });
  expect(sb.relay.events().map((e) => [e.sessionId, e.op])).toEqual([[sentinel, "end"], ["c1", "update"]]);
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(false);
});

spec("BS-HK-126", "a Codex SessionStart over an already-correct notify leaves config.toml unwritten (same bytes, same mtime) and makes no backup", { paired: false }, async (sb) => {
  const config = `${sb.codexHome}/config.toml`;
  const body = `model = "gpt-5"\nnotify = ${JSON.stringify([`${sb.home}/.config/cc-status/hook-shim.sh`, "codex-notify", "--", "say", "hi"])}\n`;
  const mtimeMs = Date.now() - 3_600_000;
  sb.write(config, body, { mtimeMs });
  const before = statSync(sb.file(config).path).mtimeMs;
  await sb.run("codex-status", { stdin: { session_id: "c1", hook_event_name: "SessionStart", source: "startup", cwd: "/tmp/p", transcript_path: "" } });
  expect(sb.file(config).text).toBe(body);
  expect(statSync(sb.file(config).path).mtimeMs).toBe(before);
  expect(sb.file(`${config}.bak-nomo`).exists).toBe(false);
});

spec("BS-HK-127", "the start-up trace scrub is idempotent: a second helper start leaves the scrubbed lines byte for byte", async (sb) => {
  const raw = "9 NOMO_SECRET_PROBE=hunter2-wave2";
  sb.write("session-trace.log", [
    JSON.stringify({ ts: 1, pid: 1, event: "suppress", sessionId: "a" }),
    JSON.stringify({ ts: 2, pid: 1, event: "create", sessionId: "s1", origin: { hook_event_name: "SessionStart", ppid: 9, ppid_command: raw } }),
    "",
  ].join("\n"));
  const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
  await sb.helper.sweepOnce({ env: quiet });
  const once = sb.file("session-trace.log").text;
  expect(once).not.toContain("hunter2");
  expect(once).toContain('"ppid_command":"‹…›"');
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("session-trace.log").text.startsWith(once)).toBe(true);
});
