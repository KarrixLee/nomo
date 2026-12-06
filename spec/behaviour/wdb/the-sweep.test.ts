// WDB: The sweep (one pass) — what one pass over sessions/ does with each record: ends dead sessions,
// drops abandoned and malformed ones, orders the nets, and bails on a revoked pairing.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const postsFor = (sb: Sandbox, ...ids: string[]) => sb.relay.find("POST /v1/cc/event").filter((r) => ids.includes(r.json.sessionId));

spec("BS-WDB-16", "a dead session's end carries no at; a failed end keeps the record for the next sweep; a provisional's end is traced", async (sb) => {
  sb.record("s1", { pid: await sb.deadPid() });
  let failures = 1;
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.sessionId === "s1" && failures-- > 0 ? { status: 500 } : undefined));
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("sessions/s1.json").exists).toBe(true);

  await sb.helper.sweepOnce({ env: quiet });
  const posts = postsFor(sb, "s1");
  expect(posts.map((r) => r.status)).toEqual([500, 200]);
  for (const p of posts) expect(Object.keys(p.json)).toEqual(["v", "sessionId", "op", "prio", "ts"]);
  expect(posts[1]!.json).toMatchObject({ v: 2, op: "end", prio: 0 });
  expect(sb.file("sessions/s1.json").exists).toBe(false);

  sb.record("p1", { pid: await sb.deadPid(), agent: "codex", provisional: true });
  await sb.helper.sweepOnce({ env: quiet });
  expect(postsFor(sb, "p1").map((r) => r.json.op)).toEqual(["end"]);
  expect(sb.trace("provisional-end")).toContainEqual(expect.objectContaining({ sessionId: "p1", by: "reap", outcome: "delivered", status: 200 }));
  expect(sb.file("sessions/p1.json").exists).toBe(false);
});

spec("BS-WDB-17", "a record untouched for 25 h is ended once and deleted even when the end fails", async (sb) => {
  sb.record("s1", { ts: Date.now() - 25 * 60 * 60_000 });
  sb.relay.on("POST /v1/cc/event", { status: 500 });
  await sb.helper.sweepOnce({ env: quiet });

  expect(postsFor(sb, "s1").map((r) => r.json.op)).toEqual(["end"]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
});

spec("BS-WDB-18", "unreadable and pid-less records are deleted silently; other files in sessions/ are left alone", async (sb) => {
  sb.write("sessions/bad.json", "{not json");
  sb.write("sessions/nots.json", { pid: sb.livePid() });
  sb.write("sessions/x.tmp", "partial");
  sb.write("sessions/y.hold", { blob: "x", at: Date.now(), pid: sb.livePid() });
  await sb.helper.sweepOnce({ env: quiet });

  expect(postsFor(sb, "bad", "nots", "x", "y")).toEqual([]);
  expect(sb.ls("sessions")).toEqual(["x.tmp", "y.hold"]);
});

spec("BS-WDB-29", "unpaired with nothing pending, the helper deletes a dead record without any request and exits after one pass", { paired: false }, async (sb) => {
  sb.record("s1", { pid: await sb.deadPid() });
  const r = await sb.run("cc-watchdog", { env: quiet });

  expect(r.exitCode).toBe(0);
  expect(r.stdout + r.stderr).toBe("");
  expect(sb.relay.requests).toEqual([]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
  expect(sb.file("watchdog.pid").exists).toBe(false);
});

spec("BS-WDB-35", "a dead session is not ended while the courier still carries its frame, so the end lands last", async (sb) => {
  await sb.run("cc-status", {
    env: { NOMO_OUTBOX: "force" },
    stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" },
  });
  sb.record("s1", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.op === "update" ? { delayMs: 2000 } : undefined));
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => !sb.file("sessions/s1.json").exists, { what: "the record to go", timeoutMs: 10_000 });

  const [update, end, ...more] = postsFor(sb, "s1");
  expect(more).toEqual([]);
  expect([update!.json.op, end!.json.op]).toEqual(["update", "end"]);
  expect(end!.at).toBeGreaterThanOrEqual(update!.at + 2000); // after the frame's answer
  expect(sb.relay.sessions.has("s1")).toBe(false); // the hard delete came last: no phantom row
});

// D79 (NOM-246): this case used to prove that the 5-attempt CAP dropped the debt so the retire could run.
// The cap is gone (a dropped done left the phone "working" for 75 min after any outage of ~25 s): an open
// done debt now holds the retire off until the done is DELIVERED, and the bound is the 24 h stale path.
// Still proven here: no `op:"end"` while the debt is open, the retire right after delivery, and the bound.
spec("BS-WDB-40", "an open done debt holds off the retire past the fast tries; once delivered the next sweep retires the row; a 24 h-old debt is ended and removed (D79)", async (sb) => {
  sb.record("s1", { lastEvent: "done", op: "done", sentDone: true, donePending: true, ts: Date.now() - 2 * 60 * 60_000 });
  sb.relay.sessions.set("s1", { lastTs: Date.now() - 3 * 60 * 60_000, ended: false }); // the relay holds the row (D78)
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.op === "done" ? { status: 503 } : undefined));
  for (let i = 0; i < 7; i++) await sb.helper.sweepOnce({ env: quiet });
  expect(postsFor(sb, "s1").map((r) => r.json.op)).toEqual(Array(7).fill("done")); // never dropped, never retired
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ donePending: true });

  sb.relay.on("POST /v1/cc/event", () => undefined);
  await sb.helper.sweepOnce({ env: quiet }); // the done lands
  await sb.helper.sweepOnce({ env: quiet }); // the retire
  expect(postsFor(sb, "s1").map((r) => r.json.op)).toEqual([...Array(8).fill("done"), "end"]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);

  // The final bound: a debt past 24 h is not re-posted; it gets the stale path's end and is removed.
  sb.record("s2", { lastEvent: "done", op: "done", sentDone: true, donePending: true, doneAttempts: 40, ts: Date.now() - 24 * 60 * 60_000 - 60_000 });
  await sb.helper.sweepOnce({ env: quiet });
  expect(postsFor(sb, "s2").map((r) => r.json.op)).toEqual(["end"]);
  expect(sb.file("sessions/s2.json").exists).toBe(false);
});
spec("BS-WDB-41", "a revoked answer stops the sweep at once: later records are not visited", async (sb) => {
  sb.record("s1", { pid: await sb.deadPid() });
  sb.record("s2", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", { status: 404 });
  await sb.helper.sweepOnce({ env: quiet });

  expect(postsFor(sb, "s1", "s2")).toHaveLength(1);
  expect(sb.file("sessions/s1.json").exists).toBe(true);
  expect(sb.file("sessions/s2.json").exists).toBe(true);
});
