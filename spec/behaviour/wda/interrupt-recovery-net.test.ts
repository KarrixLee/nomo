// WDA: Interrupt recovery net — an Esc / denied prompt fires no hook; the helper reads the transcript
// tail (Devin: its sessions.db) and closes the turn with one corrective done, bounded when the relay fails.
import { expect } from "bun:test";
import { chmodSync } from "node:fs";
import { expectJson, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const interrupted = [
  { type: "user", message: { role: "user", content: "fix the build" } },
  { type: "assistant", message: { role: "assistant", content: [{ type: "text", text: "On it" }] } },
  { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] } },
];
/** BS-WDA-23's record: a needsAttention Claude row whose transcript ends on the interrupt marker. */
const attentionRow = (transcript: string) => ({
  ts: Date.now() - 30_000, lastEvent: "needsAttention", op: "update", prio: 1,
  title: "T", machine: "m", label: "l", transcript, pluginVersion: undefined,
});
const eventsFor = (sb: { relay: { events(): any[] } }, id: string) => sb.relay.events().filter((e) => e.sessionId === id);

spec("BS-WDA-23", "an interrupt in the transcript tail is closed with one done, and the record is pinned done", async (sb) => {
  sb.record("s1", attentionRow(sb.claudeTranscript(interrupted)));
  for (const id of ["s1"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  const t0 = Date.now();
  await sb.helper.sweepOnce({ env: quiet });

  const [done, ...more] = eventsFor(sb, "s1");
  expect(more).toEqual([]);
  expectJson(done, { v: 2, sessionId: "s1", op: "done", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  const blob = await sb.phone.open(done.blob);
  expectJson(blob, { status: "done", title: "T", machine: "m", label: "l", at: expect.any(Number), sid: "s1" });
  expect(blob.at).toBeGreaterThanOrEqual(Math.floor(t0 / 1000));
  expect(blob.at).toBeLessThanOrEqual(Math.floor(Date.now() / 1000));
  const rec = sb.file("sessions/s1.json").json();
  expect(rec).toMatchObject({ lastEvent: "done", op: "done", prio: 0, sentDone: true });
  expect(rec).not.toHaveProperty("doneAttempts");
  expect(sb.trace("interrupt")).toContainEqual(expect.objectContaining({ sessionId: "s1", outcome: "delivered", attempts: 0, delivered: true }));

  await sb.helper.sweepOnce({ env: quiet });
  expect(eventsFor(sb, "s1")).toHaveLength(1);
});

spec("BS-WDA-2651", "a prompt parked past the retire horizon and then aborted is re-stamped by its settled done, so the next sweep does not retire it", async (sb) => {
  // Parked 80 minutes (past RETIRE_AFTER_MS, 75): s1's done is delivered, s2's retries are already used up.
  const parkedAt = Date.now() - 80 * 60_000;
  const transcript = sb.claudeTranscript(interrupted);
  sb.record("s1", { ...attentionRow(transcript), ts: parkedAt });
  sb.record("s2", { ...attentionRow(transcript), ts: parkedAt, doneAttempts: 5 });
  sb.relay.sessions.set("s1", { lastTs: 1, ended: false });
  const t0 = Date.now();
  await sb.helper.sweepOnce({ env: quiet });

  expect(eventsFor(sb, "s1").map((e) => e.op)).toEqual(["done"]);
  expect(eventsFor(sb, "s2")).toEqual([]);
  for (const id of ["s1", "s2"]) {
    const rec = sb.file(`sessions/${id}.json`).json();
    expect({ id, ...rec }).toMatchObject({ id, lastEvent: "done", op: "done", sentDone: true });
    expect({ id, fresh: rec.ts >= t0 }).toEqual({ id, fresh: true });
  }
  // The next sweep leaves both rows alone: no retire, no end, nothing deleted.
  await sb.helper.sweepOnce({ env: quiet });
  expect(eventsFor(sb, "s1").map((e) => e.op)).toEqual(["done"]);
  expect(eventsFor(sb, "s2")).toEqual([]);
  expect(sb.file("sessions/s1.json").exists).toBe(true);
  expect(sb.file("sessions/s2.json").exists).toBe(true);
  expect(sb.trace("retire")).toEqual([]);
});

spec("BS-WDA-24", "a failing corrective done is retried 5 times, then pinned done locally — also when no write lands", { timeoutMs: 40_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { status: 500, json: { error: "boom" } });
  const transcript = sb.claudeTranscript(interrupted);
  sb.record("s1", attentionRow(transcript));
  for (let attempt = 1; attempt <= 5; attempt++) {
    await sb.helper.sweepOnce({ env: quiet });
    expect(eventsFor(sb, "s1")).toHaveLength(attempt);
    expect(sb.file("sessions/s1.json").json()).toMatchObject({ doneAttempts: attempt, lastEvent: "needsAttention" });
  }
  await sb.helper.sweepOnce({ env: quiet });
  expect(eventsFor(sb, "s1").map((e) => e.op)).toEqual(["done", "done", "done", "done", "done"]);
  const pinned = sb.file("sessions/s1.json").json();
  expect(pinned).toMatchObject({ lastEvent: "done", op: "done", prio: 0, sentDone: true });
  expect(pinned).not.toHaveProperty("doneAttempts");

  // Read-only sessions dir: no counter or pin can be written, the helper's memory still caps the retries.
  sb.record("s2", attentionRow(transcript));
  chmodSync(sb.path("sessions"), 0o500);
  try {
    await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "50" } });
    await sb.waitFor(() => sb.trace("interrupt").filter((t) => t.sessionId === "s2" && t.outcome === "capped").length >= 3, { what: "three capped sweeps for s2", timeoutMs: 20_000 });
    await sb.helper.stop();
  } finally {
    chmodSync(sb.path("sessions"), 0o700);
  }
  expect(eventsFor(sb, "s2")).toHaveLength(5);
  expect(sb.file("sessions/s2.json").json()).toMatchObject({ lastEvent: "needsAttention", prio: 1 });
});

spec("BS-WDA-26", "a working row's interrupt is acted on only after 20 s without a hook", async (sb) => {
  const transcript = sb.claudeTranscript(interrupted);
  sb.record("s1", { lastEvent: "working", transcript, ts: Date.now() - 10_000 });
  sb.record("s2", { lastEvent: "working", transcript, ts: Date.now() - 25_000 });
  for (const id of ["s1", "s2"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });

  expect(eventsFor(sb, "s1")).toEqual([]);
  expect(eventsFor(sb, "s2").map((e) => `${e.op}/${e.prio}`)).toEqual(["done/0"]);
});

spec("BS-WDA-36", "a Devin tool rejected at Devin's own prompt (sessions.db chain head) closes the turn with one done", async (sb) => {
  const ts = Date.now() - 10_000;
  sb.record("dv1", { agent: "devin", lastEvent: "working", ts, title: "T" });
  for (const id of ["dv1"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  const db = sb.path("~/.local/share/devin/cli/sessions.db");
  sb.write(db, "");
  const rejected = JSON.stringify({
    role: "tool", content: "Tool execution was rejected by the user",
    metadata: { extensions: { "chisel/tool_failure": { reason: { Rejected: { interactive: true } } } } },
  }).replace(/'/g, "''");
  const sql = [
    "create table sessions (id text primary key, main_chain_id text, title text, model text, working_directory text);",
    "create table message_nodes (session_id text, node_id text, created_at integer, chat_message text);",
    "insert into sessions values ('dv1', 'n2', 'T', 'swe-1', '/tmp/p');",
    `insert into message_nodes values ('dv1', 'n2', ${Math.floor(ts / 1000) + 2}, '${rejected}');`,
  ].join("\n");
  expect((await sb.exec(["/usr/bin/sqlite3", db, sql])).exitCode).toBe(0);
  await sb.helper.sweepOnce({ env: quiet });

  const [done, ...more] = eventsFor(sb, "dv1");
  expect(more).toEqual([]);
  expect(done).toMatchObject({ op: "done", prio: 0 });
  expect(await sb.phone.open(done.blob)).toMatchObject({ status: "done", agent: "devin", title: "T" });
  expect(sb.trace("interrupt")).toContainEqual(expect.objectContaining({ sessionId: "dv1", outcome: "delivered" }));
});
