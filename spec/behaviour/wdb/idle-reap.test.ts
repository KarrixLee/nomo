// WDB: Idle reap — a live session that went quiet is closed with one done (Claude / Cursor / Antigravity /
// Devin clock, Codex needs proof). Age gates never scale, so records are back-dated instead.
import { expect } from "bun:test";
import { type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
const ops = (sb: Sandbox) => sb.relay.events().map((e) => `${e.sessionId}:${e.op}`);

spec("BS-WDB-01", "a working session silent for 31 minutes is closed with one done", async (sb) => {
  const ts = Date.now() - 31 * MIN;
  sb.record("s1", { lastEvent: "working", op: "update", ts, title: "T" });
  for (const id of ["s1"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });

  const posts = sb.relay.events();
  expect(posts.map((e) => `${e.op}/${e.prio}`)).toEqual(["done/0"]);
  const blob = await sb.phone.open(posts[0].blob);
  expect(blob).toMatchObject({ status: "done", title: "T", at: Math.floor(ts / 1000) });
  const rec = sb.file("sessions/s1.json");
  expect(rec.mode).toBe("0600");
  expect(rec.json()).toMatchObject({ lastEvent: "done", sentDone: true, op: "done" });
  expect(Object.keys(rec.json())).not.toContain("doneAttempts");
  expect(Object.keys(rec.json())).not.toContain("awaitingPrompt");

  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.relay.events()).toHaveLength(1); // no further done for it
});

spec("BS-WDB-02", "a session still awaiting its first prompt is closed on the 20 s clock, well inside the worker's 60 s alert floor", async (sb) => {
  const POLL = 200;
  const ts = Date.now() - 17_000;
  sb.record("s1", { lastEvent: "sessionStart", op: "start", awaitingPrompt: true, ts });
  for (const id of ["s1", "s2"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  // The done is answered 100 ms late, so the stop below always lands while its POST is in flight: the
  // helper must still write the record (the signal lets the work in flight finish, D92).
  sb.relay.on("POST /v1/cc/event", (req) => (req.json?.sessionId === "s1" ? { delayMs: 100, json: { ok: true, pushed: true, ended: false } } : undefined));
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL) } });
  const done = await sb.waitFor(() => sb.relay.find("POST /v1/cc/event").find((r) => r.json.sessionId === "s1"), { what: "the done for s1", timeoutMs: 10_000 });

  expect(done.json.op).toBe("done");
  const age = done.at - ts;
  expect(age).toBeGreaterThanOrEqual(20_000); // never on the first sweeps (17 s)
  expect(age).toBeLessThan(20_000 + POLL + 2_000); // the next sweep past 20 s, not the 30-min clock
  expect(age).toBeLessThan(60_000); // the worker's DONE_ALERT_MIN_TURN_MS
  await sb.helper.stop();
  const rec = sb.file("sessions/s1.json").json();
  expect(rec).toMatchObject({ lastEvent: "done", sentDone: true, op: "done" });
  expect(Object.keys(rec)).not.toContain("awaitingPrompt");

  // Without the marker the same 25-s-quiet record is on the 30-min clock.
  sb.record("s2", { lastEvent: "sessionStart", op: "start", ts: Date.now() - 25_000 });
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });
  expect(ops(sb)).toEqual(["s1:done"]);
});

spec("BS-WDB-03", "a transcript written within the window vetoes the reap; a stale or missing one does not", async (sb) => {
  const ts = Date.now() - 31 * MIN;
  const transcript = sb.claudeTranscript([{ type: "assistant" }], "s1");
  sb.record("s1", { ts, transcript });
  sb.record("s2", { ts, transcript: sb.path("~/.claude/projects/proj/missing.jsonl") });
  for (const id of ["s1", "s2"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });
  expect(ops(sb)).toEqual(["s2:done"]); // s1's transcript is fresh; s2's is missing → reaped

  sb.write(transcript, sb.file(transcript).text, { mtimeMs: Date.now() - 31 * MIN });
  await sb.helper.sweepOnce({ env: quiet });
  expect(ops(sb)).toEqual(["s2:done", "s1:done"]);
});

spec("BS-WDB-04", "only Claude-like agents are reaped on the clock: Codex without a live TUI, OpenCode and provisional rows are left alone", async (sb) => {
  const ts = Date.now() - 31 * MIN;
  const rollout = sb.codexRollout("cx1", [{ type: "session_meta", payload: { id: "cx1" } }]);
  sb.write(rollout, sb.file(rollout).text, { mtimeMs: ts });
  // Each row has its own live pid: a provisional sharing a real row's pid is retired as covered by it.
  const paths = [
    sb.record("cx1", { pid: sb.liveProcess().pid, agent: "codex", ts, title: "T", transcript: rollout }),
    sb.record("oc1", { pid: sb.liveProcess().pid, agent: "opencode", ts, title: "T" }),
    sb.record("pv1", { pid: sb.liveProcess().pid, provisional: true, ts, title: "T" }),
  ];
  const before = paths.map((p) => sb.file(p).text);
  for (let i = 0; i < 3; i++) await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events().filter((e) => e.op === "done")).toEqual([]);
  expect(paths.map((p) => sb.file(p).text)).toEqual(before);
});

spec("BS-WDB-05", "a hook that lands while the done is in flight wins: the record keeps the hook's write", async (sb) => {
  sb.record("s1", { ts: Date.now() - 31 * MIN });
  let hookTs = 0;
  sb.relay.on("POST /v1/cc/event", (req) => {
    if (req.json.op !== "done") return undefined;
    hookTs = Date.now();
    sb.record("s1", { lastEvent: "working", ts: hookTs }); // the user's prompt arrives mid-POST
    return { delayMs: 1500 };
  });
  await sb.helper.sweepOnce({ env: quiet });

  expect(hookTs).toBeGreaterThan(0);
  const rec = sb.file("sessions/s1.json").json();
  expect(rec).toMatchObject({ lastEvent: "working", ts: hookTs, op: "update" });
  expect(Object.keys(rec)).not.toContain("doneAttempts");
});

spec("BS-WDB-06", "a failing done is retried on 5 sweeps, then pinned done locally; nothing counts as delivered", async (sb) => {
  sb.record("s1", { ts: Date.now() - 31 * MIN });
  sb.write("gone-strikes", JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n: 1 })); // a delivered sweep would clear it
  sb.relay.on("POST /v1/cc/event", { status: 503 });
  for (let n = 1; n <= 5; n++) {
    await sb.helper.sweepOnce({ env: quiet });
    expect(sb.relay.events()).toHaveLength(n);
    const rec = sb.file("sessions/s1.json").json();
    if (n < 5) expect(rec.doneAttempts).toBe(n);
    expect(rec.lastEvent).toBe("working");
  }
  await sb.helper.sweepOnce({ env: quiet }); // the cap: pinned without a POST
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events().map((e) => e.op)).toEqual(["done", "done", "done", "done", "done"]);
  const rec = sb.file("sessions/s1.json").json();
  expect(rec).toMatchObject({ lastEvent: "done", op: "done", sentDone: true });
  expect(Object.keys(rec)).not.toContain("doneAttempts");
  expect(sb.file("gone-strikes").exists).toBe(true);
});

spec("BS-WDB-07", "an open approval card defers the reap and the done-debt net; a dead holder's card releases it", async (sb) => {
  const holder = sb.liveProcess();
  sb.record("s1", { ts: Date.now() - 31 * MIN });
  for (const id of ["s1", "d1"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  sb.write("sessions/s1.hold", { blob: "card", at: Date.now(), pid: holder.pid });
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.relay.events()).toEqual([]);
  expect(sb.file("sessions/s1.hold").exists).toBe(true);

  await holder.kill();
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("sessions/s1.hold").exists).toBe(false);
  expect(ops(sb)).toEqual(["s1:done"]);

  // A done debt under a live card: deferred and traced, and never retired even at 2 h old.
  const holder2 = sb.liveProcess();
  sb.record("d1", { lastEvent: "done", op: "done", sentDone: true, donePending: true, ts: Date.now() - 2 * 60 * MIN });
  sb.write("sessions/d1.hold", { blob: "card", at: Date.now(), pid: holder2.pid });
  await sb.helper.sweepOnce({ env: quiet });
  expect(ops(sb)).toEqual(["s1:done"]);
  expect(sb.trace("pending-done")).toContainEqual(expect.objectContaining({ sessionId: "d1", outcome: "held", delivered: false, held: true }));
  expect(sb.file("sessions/d1.json").json()).toMatchObject({ donePending: true });
});

spec("BS-WDB-34", "an agy CLI row whose process died is kept and pinned done with the done blob, never ended", async (sb) => {
  const transcript = sb.path("~/.gemini/antigravity-cli/brain/ag1/transcript.jsonl");
  sb.write(transcript, "");
  sb.record("ag1", { agent: "antigravity", pid: await sb.deadPid(), lastEvent: "working", title: "T", transcript });
  for (const id of ["ag1"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });

  const posts = sb.relay.events();
  expect(posts.map((e) => e.op)).toEqual(["done"]);
  const rec = sb.file("sessions/ag1.json").json();
  expect(rec).toMatchObject({ lastEvent: "done", sentDone: true, op: "done", blob: posts[0].blob });
  expect(await sb.phone.open(rec.blob)).toMatchObject({ status: "done", agent: "antigravity", surface: "cli" });
});

spec("BS-WDB-43", "a row whose agent is empty or not a string is Claude: idle-reaped on the 31-minute clock exactly like a row with no agent", async (sb) => {
  const ts = Date.now() - 31 * MIN;
  sb.record("none", { lastEvent: "working", op: "update", ts, title: "T" });
  sb.record("empty", { lastEvent: "working", op: "update", ts, title: "T", agent: "" });
  sb.record("null", { lastEvent: "working", op: "update", ts, title: "T", agent: null });
  for (const id of ["none", "empty", "null"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });

  expect(ops(sb).sort()).toEqual(["empty:done", "none:done", "null:done"]);
  const blobs = Object.fromEntries(await Promise.all(sb.relay.events().map(async (e) => [e.sessionId, await sb.phone.open(e.blob)] as const)));
  expect(blobs.empty).toEqual({ ...blobs.none, sid: "empty" });
  expect(blobs.null).toEqual({ ...blobs.none, sid: "null" });
  for (const id of ["empty", "null"]) expect(sb.file(`sessions/${id}.json`).json()).toMatchObject({ lastEvent: "done", sentDone: true, op: "done" });
});
