// WDB ledger GAP fills (NOM-226): helper nets the TypeScript unit tests drove through seams — the
// stale-snapshot guard on every net, Codex's idle-reap proof, per-net revokes, title repair under a hold,
// Codex retire without an owner, read-only bounds, hold-deferred debts, reseal gates, Devin grants, and
// the Antigravity reap/settle guards. Age gates never scale, so records are back-dated instead.
import { expect } from "bun:test";
import { chmodSync, rmSync } from "node:fs";
import { crypto, expectJson, expectPacedByRetryAt, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
const strike = (n: number, pairingId: string = TEST_PAIRING.pairingId) => JSON.stringify({ pairingId, n });
const debt = (ts: number) => ({ lastEvent: "done", op: "done", sentDone: true, donePending: true, ts, title: "T" });
const postsFor = (sb: Sandbox, id: string) => sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === id);

const at = () => new Date().toISOString();
const ev = (type: string, extra: object = {}) => ({ timestamp: at(), type: "event_msg", payload: { type, ...extra } });
const sealed = (sb: Sandbox, status = "working") =>
  sb.phone.seal({ status, title: "T", machine: "Test Mac", label: "proj", pluginVersion: PLUGIN_VERSION });

spec("BS-WDB-45", "a hook write that lands during any net's POST wins: reap, done debt (woken, still done, failed, failed while still done, ended, ended and failed), update debt, interrupt (delivered, failed), pending approval and idle provisional", async (sb) => {
  const now = Date.now();
  sb.record("r1", { ts: now - 31 * MIN }); // idle reap; its done fails
  sb.record("d1", debt(now - 10_000)); // done debt; the hook wakes it to working
  sb.record("d2", debt(now - 10_000)); // done debt; the hook's own done lands (still owing)
  sb.record("d3", debt(now - 10_000)); // done debt; the hook wakes it and the re-post fails
  sb.record("d4", debt(now - 10_000)); // done debt; the hook's own done lands (still owing) and the re-post fails (NOM-384)
  sb.record("d5", debt(now - 10_000)); // done debt; a SessionEnd deletes the record and the re-post lands (NOM-384)
  sb.record("d6", debt(now - 10_000)); // done debt; a SessionEnd deletes the record and the re-post fails: an orphan counter
  sb.record("u1", { lastEvent: "working", op: "update", prio: 0, ts: now - 2_000, blob: await sealed(sb), updatePending: true });
  const interrupted = sb.claudeTranscript([
    { type: "user", message: { role: "user", content: "fix it" } },
    { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] } },
  ]);
  const aborted = { lastEvent: "needsAttention", op: "update", prio: 1, ts: now - 30_000, title: "T", transcript: interrupted };
  sb.record("i1", aborted); // interrupt; its done lands while the user's next prompt arrives
  sb.record("i2", aborted); // interrupt; its done fails while the user's next prompt arrives
  const approval = sb.codexRollout("a1", [
    ev("task_started"),
    { timestamp: at(), type: "response_item", payload: { type: "function_call", name: "shell", arguments: "{\"command\":[\"rm\",\"x\"]}", call_id: "c1" } },
    ev("exec_approval_request", { call_id: "c1", command: ["rm", "x"] }),
  ]);
  sb.record("a1", { agent: "codex", title: "T", lastEvent: "working", op: "update", prio: 0, transcript: approval }); // pending approval; the user answers at the TUI
  const pvPid = sb.liveProcess().pid; // its own TUI: a row sharing the sleeper pid with real rows is ended, not corrected
  const pv = `codex-pid-${pvPid}`;
  sb.record(pv, { agent: "codex", pid: pvPid, provisional: true, op: "start", lastEvent: "sessionStart", title: "T" }); // idle provisional; its hook arrives
  sb.relay.sessions.set(pv, { lastTs: 1, ended: false }); // a row the relay holds (D78)
  const newer = await sealed(sb, "needsAttention");
  const hookWrites: Record<string, Record<string, unknown>> = {
    r1: { lastEvent: "working", op: "update" },
    d1: { lastEvent: "working", op: "update", sentDone: false },
    d2: { ...debt(0), title: "T2" },
    d3: { lastEvent: "working", op: "update", sentDone: false },
    d4: { ...debt(0), title: "T2" },
    u1: { lastEvent: "needsAttention", op: "update", prio: 1, blob: newer, updatePending: true },
    i1: { lastEvent: "working", op: "update", prio: 0 },
    i2: { lastEvent: "working", op: "update", prio: 0 },
    a1: { agent: "codex", lastEvent: "working", op: "update", prio: 0 },
    [pv]: { agent: "codex", pid: pvPid, lastEvent: "working", op: "update", prio: 0 },
  };
  const failing = new Set(["r1", "d3", "d4", "i2"]);
  const hook: Record<string, string> = {};
  sb.relay.on("POST /v1/cc/event", (req) => {
    const id = req.json.sessionId as string;
    if ((id === "d5" || id === "d6") && !(id in hook)) {
      hook[id] = "";
      rmSync(sb.path(`sessions/${id}.json`)); // the session ends mid-POST
      return id === "d6" ? { status: 503, delayMs: 300 } : { delayMs: 300 };
    }
    if (!(id in hookWrites) || id in hook) return undefined;
    hook[id] = sb.file(sb.record(id, { ...hookWrites[id], ts: Date.now() })).text; // the user's prompt arrives mid-POST
    return failing.has(id) ? { status: 503, delayMs: 300 } : { delayMs: 300 };
  });
  await sb.helper.sweepOnce({ env: quiet });

  expect(Object.keys(hook).sort()).toEqual([pv, "a1", "d1", "d2", "d3", "d4", "d5", "d6", "i1", "i2", "r1", "u1"].sort());
  // Every row is checked before asserting, so one broken net never hides the others.
  const sent = (id: string) => postsFor(sb, id).map((r) => `${r.json.op}:${r.json.prio}:${r.status}`);
  expect({ r1: sent("r1"), d3: sent("d3"), d4: sent("d4"), i1: sent("i1"), i2: sent("i2"), a1: sent("a1"), pv: sent(pv) }).toEqual({
    r1: ["done:0:503"], d3: ["done:0:503"], d4: ["done:0:503"], i1: ["done:0:200"], i2: ["done:0:503"], a1: ["update:1:200"], pv: ["done:0:200"],
  });
  // d4: a failed re-post never rewrites the record the hook owns, not even to count the try (NOM-384).
  const clobbered = ["r1", "d1", "d3", "d4", "u1", "i1", "i2", "a1", pv]
    .map((id) => ({ id, hook: hook[id], disk: sb.file(`sessions/${id}.json`).text }))
    .filter((row) => row.disk !== row.hook);
  expect(clobbered).toEqual([]); // untouched: no done stamp, no counter, the hook's own debt kept
  const { donePending: _, ...settled } = JSON.parse(hook.d2!);
  expectJson(sb.file("sessions/d2.json").json(), settled); // the hook's fresh fields, only the debt dropped
  // d5: a delivered done never brings back a record the hook deleted meanwhile (NOM-384).
  expect({ d5: sent("d5"), recreated: sb.file("sessions/d5.json").exists }).toEqual({ d5: ["done:0:200"], recreated: false });
  // d6: the failed try counts in its own file, now an orphan (its record is gone); the next sweep removes it.
  expect({ d6: sent("d6"), recreated: sb.file("sessions/d6.json").exists, counter: sb.file("sessions/d6.done-attempts").exists })
    .toEqual({ d6: ["done:0:503"], recreated: false, counter: true });

  // The woken debts are no longer debts: nothing more is posted for them, and the orphan counter is pruned.
  await sb.helper.sweepOnce({ env: quiet });
  const resent = ["r1", "d1", "d3", "d6", "i1", "i2", "a1", pv].filter((id) => postsFor(sb, id).length !== 1);
  expect({ resent, orphanCounter: sb.file("sessions/d6.done-attempts").exists }).toEqual({ resent: [], orphanCounter: false });
});

spec("BS-WDB-46", "a Codex row is idle-reaped only with a live owned TUI and an idle exact rollout, never on the 20 s clock", async (sb) => {
  const old = Date.now() - 31 * MIN;
  const rollout = (id: string, lines: unknown[]) => {
    const p = sb.codexRollout(id, lines);
    sb.write(p, sb.file(p).text, { mtimeMs: old });
    return p;
  };
  const row = (pid: number, transcript: string, more: object = {}) => ({ agent: "codex", pid, title: "T", lastEvent: "working", op: "update", ts: old, transcript, ...more });
  // Each row's owner is a real interactive codex TUI (a tty); the record names it by pid, no tuiPid cached.
  const idle = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/idle") });
  const busy = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/busy") });
  const fresh = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/fresh") });
  sb.record("cx1", row(idle.pid, rollout("cx1", [ev("task_started"), ev("task_complete")])));
  sb.record("cx2", row(busy.pid, rollout("cx2", [ev("task_complete"), ev("task_started")]))); // a turn is open
  sb.record("cx3", row(fresh.pid, rollout("cx3", [ev("task_started"), ev("task_complete")]), { lastEvent: "sessionStart", op: "start", awaitingPrompt: true, ts: Date.now() - 25_000 }));
  for (const id of ["cx1", "cx2", "cx3"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });

  const [done, ...more] = postsFor(sb, "cx1");
  expect(more).toEqual([]);
  expect(done!.json).toMatchObject({ op: "done", prio: 0 });
  expect(await sb.phone.open(done!.json.blob)).toMatchObject({ status: "done", agent: "codex", at: Math.floor(old / 1000) });
  expect(sb.file("sessions/cx1.json").json()).toMatchObject({ lastEvent: "done", op: "done", sentDone: true, tuiPid: idle.pid });
  expect(postsFor(sb, "cx2").filter((r) => r.json.op === "done")).toEqual([]); // fails open to tracking
  expect(postsFor(sb, "cx3").filter((r) => r.json.op === "done")).toEqual([]); // the marker never shortens Codex's clock
  for (const id of ["cx2", "cx3"]) expect(sb.file(`sessions/${id}.json`).json()).not.toHaveProperty("tuiPid");
});

spec("BS-WDB-47", "a gone answer to any net's POST stops the sweep as one strike: the record is left exactly as it was", async (sb) => {
  const now = Date.now();
  const interrupted = sb.claudeTranscript([
    { type: "user", message: { role: "user", content: "fix it" } },
    { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] } },
  ]);
  const approval = sb.codexRollout("a1", [
    ev("task_started"),
    { timestamp: at(), type: "response_item", payload: { type: "function_call", name: "shell", arguments: "{\"command\":[\"rm\",\"x\"]}", call_id: "c1" } },
    ev("exec_approval_request", { call_id: "c1", command: ["rm", "x"] }),
  ]);
  const oldBlob = await sb.phone.seal({ status: "done", title: "T" }, crypto.randomBytes(32));
  const nets: [net: string, id: string, op: string, fields: Record<string, unknown>][] = [
    ["reap", "r1", "done", { ts: now - 31 * MIN }],
    ["done-debt", "d1", "done", debt(now - 10_000)],
    ["interrupt", "i1", "done", { lastEvent: "needsAttention", op: "update", prio: 1, ts: now - 30_000, title: "T", transcript: interrupted }],
    ["pending-approval", "a1", "update", { agent: "codex", title: "T", lastEvent: "working", op: "update", prio: 0, transcript: approval }],
    ["update-debt", "u1", "update", { lastEvent: "working", op: "update", prio: 0, ts: now - 2_000, blob: await sealed(sb), updatePending: true }],
    ["reseal", "z1", "done", { lastEvent: "done", op: "done", sentDone: true, title: "T", ts: now - 10 * MIN, pairingId: "OLD", blob: oldBlob }],
  ];
  const config = sb.file("config.json").text;
  sb.relay.on("POST /v1/cc/event", { status: 404, json: { error: "not found" } });
  for (const [net, id, op, fields] of nets) {
    const path = sb.record(id, fields);
    const before = sb.file(path).text;
    await sb.helper.sweepOnce({ env: quiet });

    expect({ net, ops: postsFor(sb, id).map((r) => r.json.op) }).toEqual({ net, ops: [op] });
    expect({ net, record: sb.file(path).text }).toEqual({ net, record: before });
    expect({ net, strikes: sb.file("gone-strikes").text }).toEqual({ net, strikes: strike(1) });
    expect(sb.file("config.json").text).toBe(config);
    rmSync(path);
    rmSync(sb.path("gone-strikes"));
  }
  // The debt nets trace the revoke; the long-timeout ones never arm their back-off on it.
  expect(sb.trace("pending-done")).toEqual([expect.objectContaining({ sessionId: "d1", outcome: "revoked", delivered: false })]);
  for (const [event, id] of [["pending-update", "u1"], ["reseal", "z1"]]) {
    const [line, ...more] = sb.trace(event);
    expect(more).toEqual([]);
    expect(line).toMatchObject({ sessionId: id, outcome: "revoked", delivered: false, status: 404 });
    expect(line).not.toHaveProperty("backoffMs");
  }
});

spec("BS-WDB-48", "a blank-title Codex question is repaired with its attentionKind, withheld while its approval hold is live", async (sb) => {
  const row = (id: string) => ({
    agent: "codex", title: "", lastEvent: "needsAttention", op: "update", prio: 1, attentionKind: "userInput", ts: Date.now() - 60_000,
    transcript: sb.codexRollout(id, [{ timestamp: at(), type: "session_meta", payload: { id } }, ev("user_message", { message: "Pick a plan" })]),
  });
  sb.record("q1", row("q1"));
  sb.record("q2", row("q2"));
  sb.write("sessions/q2.hold", { blob: "card", at: Date.now(), pid: sb.livePid() });
  await sb.helper.sweepOnce({ env: quiet });

  const [free, ...moreFree] = postsFor(sb, "q1");
  const [held, ...moreHeld] = postsFor(sb, "q2");
  expect([...moreFree, ...moreHeld]).toEqual([]);
  expectJson(free!.json, { v: 2, sessionId: "q1", op: "update", prio: 1, ts: expect.any(Number), blob: expect.any(String), attentionKind: "userInput" });
  expectJson(held!.json, { v: 2, sessionId: "q2", op: "update", prio: 1, ts: expect.any(Number), blob: expect.any(String) });
  for (const p of [free!, held!]) expect(await sb.phone.open(p.json.blob)).toMatchObject({ status: "needsAttention", title: "Pick a plan", agent: "codex" });
});

spec("BS-WDB-49", "a Codex done row with no live owned TUI retires by deletion, with no owner marker", async (sb) => {
  const ts = Date.now() - 76 * MIN;
  sb.record("cx1", { agent: "codex", lastEvent: "done", op: "done", sentDone: true, title: "T", ts });
  await sb.helper.sweepOnce({ env: quiet });

  const [end, ...more] = postsFor(sb, "cx1");
  expect(more).toEqual([]);
  expectJson(end!.json, { v: 2, sessionId: "cx1", op: "end", prio: 0, ts: expect.any(Number), at: Math.floor(ts / 1000) });
  expect(sb.file("sessions/cx1.json").exists).toBe(false);
  const [line] = sb.trace("retire");
  expect(line).toMatchObject({ sessionId: "cx1", outcome: "retired" });
  expect(line).not.toHaveProperty("tuiPid");
});

spec("BS-WDB-50", "a strike a hook left and one watchdog gone answer make two: one sweep tears the pairing down", async (sb) => {
  sb.relay.on("POST /v1/cc/event", { status: 404, json: { error: "not found" } });
  const hook = await sb.run("cc-status", {
    env: { NOMO_OUTBOX: "0" },
    stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" },
  });
  expect(hook.exitCode).toBe(0);
  expect(sb.file("gone-strikes").text).toBe(strike(1));
  expect(sb.file("config.json").exists).toBe(true);
  rmSync(sb.path("sessions/s1.json"));

  sb.record("d1", { pid: await sb.deadPid() });
  const r = await sb.helper.sweepOnce({ env: quiet });

  expect(r.exitCode).toBe(0);
  expect(sb.relay.find("POST /v1/cc/event").filter((p) => p.headers["x-cc-role"] === "watchdog")).toHaveLength(1);
  expect(["config.json", "gone-strikes"].filter((f) => sb.file(f).exists)).toEqual([]);
});

// D79 (NOM-246): the done-debt half of this case used to stop at 5 POSTs (the cap). The debt is now never
// dropped: past 5 it retries on the shared resend back-off, whose state is in memory, so the bound holds on a
// read-only disk too. Still proven: the reap stops at 5, the done debt's slow tries keep the doubling spacing
// with nothing written, and both records stay byte-identical.
spec("BS-WDB-53", "with a read-only sessions dir the idle reap still stops at 5 done POSTs, and the done debt retries past 5 only on the in-memory back-off (D79)", { timeoutMs: 40_000 }, async (sb) => {
  const POLL = 50;
  const reap = sb.record("r1", { ts: Date.now() - 31 * MIN });
  const owed = sb.record("d1", debt(Date.now() - 10_000));
  const before = [reap, owed].map((p) => sb.file(p).text);
  sb.relay.on("POST /v1/cc/event", { status: 503 });
  chmodSync(sb.path("sessions"), 0o500);
  try {
    // The 60 s back-off cap becomes 12 polls (600 ms).
    await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL), NOMO_TIME_SCALE: String((12 * POLL) / 60_000) } });
    await sb.waitFor(() => sb.trace("pending-done").filter((t) => t.backoffMs !== undefined).length >= 6 || null, { what: "six slow tries for d1", timeoutMs: 20_000 });
    await sb.waitFor(() => postsFor(sb, "r1").length >= 5, { what: "five reap attempts" });
    await sb.helper.stop();
  } finally {
    chmodSync(sb.path("sessions"), 0o700);
  }
  expect(postsFor(sb, "r1").map((r) => r.json.op)).toEqual(["done", "done", "done", "done", "done"]);
  const tries = sb.trace("pending-done").filter((t) => t.sessionId === "d1");
  expect(tries.slice(0, 5).map((t) => t.attempts)).toEqual([0, 1, 2, 3, 4]); // the count held in memory
  const slow = tries.slice(5, 11);
  expect(slow.map((t) => t.backoffMs)).toEqual([1, 2, 4, 8, 12, 12].map((k) => k * POLL));
  expectPacedByRetryAt(slow, tries[4]);
  expect(postsFor(sb, "d1").every((r) => r.json.op === "done" && r.headers["x-cc-role"] === "watchdog")).toBe(true);
  expect([reap, owed].map((p) => sb.file(p).text)).toEqual(before);
});
spec("BS-WDB-54", "an update debt under a live approval hold is not re-sent and keeps its marker until the hold ends", async (sb) => {
  // A helper that already greeted this pairing (for "g"), so nothing but the debt net could post for u1.
  sb.record("g", { ts: Date.now(), blob: await sealed(sb) });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => postsFor(sb, "g").length === 1, { what: "the greet for g" });
  const holder = sb.liveProcess();
  const blob = await sealed(sb);
  const path = sb.record("u1", { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 2_000, blob, updatePending: true });
  sb.write("sessions/u1.hold", { blob: "card", at: Date.now(), pid: holder.pid });
  await Bun.sleep(700); // several sweeps under the hold

  expect(postsFor(sb, "u1")).toEqual([]);
  expect(sb.trace("pending-update")).toEqual([]);
  expect(sb.file(path).json()).toMatchObject({ updatePending: true });

  await holder.kill(); // the hold is over: the debt is paid
  const resend = await sb.waitFor(() => postsFor(sb, "u1")[0], { what: "u1's resend" });
  expect(resend.json).toMatchObject({ op: "update", blob });
  await sb.waitFor(() => !("updatePending" in sb.file(path).json()), { what: "the debt cleared" });
  await sb.helper.stop();
});

spec("BS-WDB-55", "reseal leaves legacy and current-pairing rows alone and waits out a live approval hold", async (sb) => {
  const ts = Date.now() - 10 * MIN;
  const done = { lastEvent: "done", op: "done", sentDone: true, title: "T", ts };
  const current = await sb.phone.seal({ status: "done", title: "T" });
  const oldBlob = await sb.phone.seal({ status: "done", title: "T" }, crypto.randomBytes(32));
  const paths = {
    legacy: sb.record("legacy", { ...done, blob: current, pairingId: undefined }),
    cur: sb.record("cur", { ...done, blob: current }),
    held: sb.record("held", { ...done, pairingId: "OLD", blob: oldBlob }),
  };
  const holder = sb.liveProcess();
  sb.write("sessions/held.hold", { blob: "card", at: Date.now(), pid: holder.pid });
  const before = Object.fromEntries(Object.entries(paths).map(([id, p]) => [id, sb.file(p).text]));
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.trace("reseal")).toEqual([]);
  for (const [id, p] of Object.entries(paths)) expect({ id, text: sb.file(p).text }).toEqual({ id, text: before[id] });
  expect(postsFor(sb, "held")).toEqual([]);
  for (const id of ["legacy", "cur"]) for (const p of postsFor(sb, id)) expect(p.json.blob).toBe(current); // never rebuilt

  await holder.kill();
  await sb.helper.sweepOnce({ env: quiet });
  const [reseal, ...more] = postsFor(sb, "held");
  expect(more).toEqual([]);
  expect(reseal!.json).toMatchObject({ op: "done", prio: 0 });
  expect(await sb.phone.open(reseal!.json.blob)).toMatchObject({ status: "done", title: "T" });
  expect(sb.file(paths.held).json()).toMatchObject({ pairingId: TEST_PAIRING.pairingId, blob: reseal!.json.blob });
});

spec("BS-WDB-56", "removing a Devin record (dead-pid end or idle-done retire) also deletes its session grants", async (sb) => {
  sb.record("dv1", { agent: "devin", pid: await sb.deadPid() });
  sb.record("dv2", { agent: "devin", lastEvent: "done", op: "done", sentDone: true, title: "T", ts: Date.now() - 76 * MIN });
  sb.record("dv3", { agent: "devin" });
  for (const id of ["dv1", "dv2", "dv3"]) sb.write(`sessions/${id}.devin-allow`, "{}");
  await sb.helper.sweepOnce({ env: quiet });

  expect(postsFor(sb, "dv1").map((r) => r.json.op)).toEqual(["end"]);
  expect(postsFor(sb, "dv2").map((r) => r.json.op)).toEqual(["end"]);
  expect(sb.ls("sessions").filter((f) => f.startsWith("dv"))).toEqual(["dv3.devin-allow", "dv3.json"]);
});

spec("BS-WDB-57", "an Antigravity row silent 31 minutes is idle-reaped on the clock; a fresh transcript vetoes it", async (sb) => {
  const ts = Date.now() - 31 * MIN;
  const transcript = (id: string) => sb.write(`~/.gemini/antigravity-cli/brain/${id}/transcript.jsonl`, "", { mtimeMs: ts });
  sb.record("ag1", { agent: "antigravity", lastEvent: "working", op: "update", ts, title: "T", transcript: transcript("ag1") });
  const fresh = transcript("ag2");
  sb.write(fresh, ""); // written just now: the turn is alive
  sb.record("ag2", { agent: "antigravity", lastEvent: "working", op: "update", ts, title: "T", transcript: fresh });
  for (const id of ["ag1", "ag2"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });

  const [done, ...more] = postsFor(sb, "ag1");
  expect(more).toEqual([]);
  expect(done!.json).toMatchObject({ op: "done", prio: 0 });
  expect(await sb.phone.open(done!.json.blob)).toMatchObject({ status: "done", agent: "antigravity", at: Math.floor(ts / 1000) });
  expect(sb.file("sessions/ag1.json").json()).toMatchObject({ lastEvent: "done", op: "done", sentDone: true, blob: done!.json.blob });
  expect(postsFor(sb, "ag2")).toEqual([]);

  sb.write(fresh, "", { mtimeMs: ts });
  await sb.helper.sweepOnce({ env: quiet });
  expect(postsFor(sb, "ag2").map((r) => r.json.op)).toEqual(["done"]);
});

/** Antigravity's conversation_summaries.db rows, written by the system sqlite3 (as the app does). */
async function agyDb(sb: Sandbox, rows: { id: string; status: string; notFullyIdle: 0 | 1; modifiedMs: number; inputMs: number }[]): Promise<void> {
  const iso = (ms: number) => new Date(ms).toISOString();
  const db = sb.path("~/.gemini/antigravity/conversation_summaries.db");
  const sql = [
    "create table if not exists conversation_summaries (conversation_id text primary key, title text, status text, last_modified_time text, last_user_input_time text, not_fully_idle integer);",
    ...rows.map((r) => `insert or replace into conversation_summaries values ('${r.id}', 'T', '${r.status}', '${iso(r.modifiedMs)}', '${iso(r.inputMs)}', ${r.notFullyIdle});`),
  ].join("\n");
  sb.write("~/.gemini/antigravity/.keep", "");
  expect((await sb.exec(["/usr/bin/sqlite3", db, sql])).exitCode).toBe(0);
}

spec("BS-WDB-58", "the settle tick leaves an idle Antigravity turn alone while a Stop-continue nudge, a waking reply or a phone Stop is pending", async (sb) => {
  const now = Date.now();
  const turnStartedAt = Math.floor((now - 31_000) / 1000);
  const guards: Record<string, [file: string, content: unknown]> = {
    nudged: ["sessions/nudged.agy-nudge", String(now)],
    waking: ["sessions/waking.mid-wake0001.agy-reply", "w"],
    stopped: ["sessions/stopped.agy-interrupt", { at: now }],
  };
  for (const [id, [file, content]] of Object.entries(guards)) {
    const transcript = sb.write(`~/.gemini/antigravity/brain/${id}/transcript.jsonl`, "");
    sb.record(id, { agent: "antigravity", lastEvent: "working", ts: now - 30_000, turnStartedAt, title: "T", transcript });
    sb.write(file, content);
  }
  await agyDb(sb, Object.keys(guards).map((id) => ({ id, status: "CASCADE_RUN_STATUS_IDLE", notFullyIdle: 0, modifiedMs: now - 20_000, inputMs: turnStartedAt * 1000 })));

  // One sweep at start, then none for a minute: the tick runs every 100 ms (10 s × 0.01).
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "60000", NOMO_TIME_SCALE: "0.01" } });
  await Bun.sleep(1500); // the first sweep and ~15 ticks
  for (const id of Object.keys(guards)) expect({ id, posts: postsFor(sb, id) }).toEqual({ id, posts: [] });

  for (const [file] of Object.values(guards)) rmSync(sb.path(file)); // the guards clear: the same IDLE now settles each
  for (const id of Object.keys(guards)) {
    const done = await sb.waitFor(() => postsFor(sb, id)[0], { what: `the settle tick's done for ${id}`, timeoutMs: 5000 });
    expect(done.json).toMatchObject({ op: "done", prio: 0 });
  }
  await sb.helper.stop();
});
