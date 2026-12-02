// TR: LAN frame store — v1 `frames`, v2 `state` (checklist TR-93…TR-101).
import { expect } from "bun:test";
import { mkdirSync, rmSync, unlinkSync } from "node:fs";
import { expectJson, spec, type Sandbox } from "../../harness";

const lan = (poll: number) => ({ NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: String(poll) });

async function startLan(sb: Sandbox, poll: number, env: Record<string, string> = {}): Promise<void> {
  await sb.helper.start({ env: { ...lan(poll), ...env } });
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping")).status === 200, { what: "the LAN listener" });
}

/** A `frames` / `state` poll's sealed payload (fails the case on a 400). */
async function poll(sb: Sandbox, op: "frames" | "state", sinceSeq: number, waitMs: number): Promise<Record<string, any>> {
  const r = await sb.phone.lan(op, { sinceSeq, waitMs });
  if (!r.reply) throw new Error(`${op} {sinceSeq: ${sinceSeq}, waitMs: ${waitMs}} → HTTP ${r.status}`);
  return r.reply.payload;
}
const frames = (sb: Sandbox, sinceSeq: number, waitMs = 0) => poll(sb, "frames", sinceSeq, waitMs);
const state = (sb: Sandbox, sinceSeq: number, waitMs = 0) => poll(sb, "state", sinceSeq, waitMs);

/** Long-poll `frames` from `since` until a frame of `id` arrives (→ it) or `windowMs` passes (→ null). */
async function nextFrame(sb: Sandbox, since: number, id: string, windowMs: number): Promise<{ frame: Record<string, any> | null; seq: number }> {
  const deadline = Date.now() + windowMs;
  for (let cursor = since; ;) {
    const left = deadline - Date.now();
    if (left <= 0) return { frame: null, seq: cursor };
    const r = await frames(sb, cursor, left);
    const frame = r.frames.find((f: any) => f.sessionId === id);
    if (frame) return { frame, seq: r.seq };
    cursor = r.seq;
  }
}

spec("BS-TR-38", "frames: the record's envelope verbatim, held polls woken by the file feed, no-op rewrites invisible, ends served", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const blob = await sb.phone.seal({ status: "working", title: "T" });
  const ts = Date.now() - 1000;
  sb.record("s1", { ts, blob });
  sb.record("q1", { ts, blob: await sb.phone.seal({ status: "needsAttention" }), prio: 1, attentionKind: "userInput", lastEvent: "needsAttention" });
  sb.record("noblob", { ts });
  const scale = 0.1; // NOMO_TIME_SCALE: the 60 s retire grace becomes 6 s
  await startLan(sb, 60_000, { NOMO_TIME_SCALE: String(scale) }); // one sweep at start; after that only the fs.watch feed moves the store
  // The listener answers once it has the key; the store reads the records in its own pass after that.
  await sb.waitFor(async () => { const ids = (await frames(sb, 0)).frames.map((f: any) => f.sessionId); return ids.includes("s1") && ids.includes("q1"); }, { what: "the frame store's first pass over the records" });

  const all = await frames(sb, 0);
  expect([all.ok, typeof all.seq, all.lid]).toEqual([true, "number", sb.file("lan.json").json().lid]);
  const own = all.frames;
  expect(own.map((f: any) => f.sessionId).sort()).toEqual(["q1", "s1"]);
  expectJson(own.find((f: any) => f.sessionId === "s1"), { seq: expect.any(Number), sessionId: "s1", op: "update", prio: 0, ts, blob });
  expect(own.find((f: any) => f.sessionId === "q1")).toMatchObject({ prio: 1, attentionKind: "userInput" });
  expect(all.frames.map((f: any) => f.seq)).toEqual([...all.frames.map((f: any) => f.seq)].sort((a: number, b: number) => a - b));

  // A held poll is answered by the file feed when the record changes (the sweep is a minute away).
  const blob2 = await sb.phone.seal({ status: "working", title: "T2" });
  const held = nextFrame(sb, all.seq, "s1", 10_000);
  await Bun.sleep(200);
  const wrote = Date.now();
  sb.record("s1", { ts: Date.now(), blob: blob2 });
  const woke = await held;
  expect(Date.now() - wrote).toBeLessThan(1_500);
  expect(woke.frame).toMatchObject({ op: "update", blob: blob2 });

  // Rewriting identical content bumps nothing: no s1 frame for a full second.
  sb.write("sessions/s1.json", sb.file("sessions/s1.json").text);
  const quiet = await nextFrame(sb, woke.seq, "s1", 1_000);
  expect(quiet.frame).toBeNull();

  // Deleting the record: one terminal end carrying the last blob.
  const gone = Date.now();
  unlinkSync(sb.path("sessions/s1.json"));
  const end = await nextFrame(sb, quiet.seq, "s1", 10_000);
  expectJson(end.frame, { seq: expect.any(Number), sessionId: "s1", op: "end", prio: 0, ts: expect.any(Number), blob: blob2 });
  expect(end.frame!.ts).toBeGreaterThanOrEqual(gone);
  expect((await nextFrame(sb, end.seq, "s1", 500)).frame).toBeNull(); // only one

  // A cursor above the counter (another listener instance's) gets the full map, the end still in it.
  expect((await frames(sb, 999_999)).frames.map((f: any) => f.sessionId).sort()).toEqual(["q1", "s1"]);

  // Past the 60 s retire grace (scaled) the end drops out at the next store pass (a record write wakes one).
  // Measured from the end's own stamp (≥ gone, asserted above): under load the store can notice the delete late.
  await Bun.sleep(Math.max(0, end.frame!.ts + 60_000 * scale + 300 - Date.now()));
  sb.record("nudge", { ts: Date.now(), blob });
  expect((await nextFrame(sb, end.seq, "nudge", 10_000)).frame).not.toBeNull();
  expect((await frames(sb, 999_999)).frames.map((f: any) => f.sessionId).sort()).toEqual(["nudge", "q1"]);

  // At most four held polls: a fifth drops the oldest with an immediate empty answer, the rest stay held.
  {
    const seq = (await frames(sb, 0)).seq;
    const settled: boolean[] = [];
    const hold = (i: number) => frames(sb, seq, 3_000).then((r) => { settled[i] = true; return r; });
    const oldest = hold(0);
    await Bun.sleep(200);
    const rest = [1, 2, 3, 4].map(hold);
    const t0 = Date.now();
    const first = await oldest;
    const early = Date.now() - t0;
    await Bun.sleep(300);
    const restHeld = settled.filter(Boolean).length === 1;
    await Promise.all(rest);
    expect({ early: early < 2_000, frames: first.frames, seq: first.seq, restHeld }).toEqual({ early: true, frames: [], seq, restHeld: true });
  }

  // The payload: integer sinceSeq ≥ 0 and waitMs 0..25 000, both required — refused, never clamped.
  for (const bad of [{ sinceSeq: -1, waitMs: 0 }, { sinceSeq: 1.5, waitMs: 0 }, { sinceSeq: 0, waitMs: 25_001 }, { sinceSeq: 0 }, { waitMs: 0 }]) {
    expect((await sb.phone.lan("frames", bad)).status).toBe(400);
  }
  expect((await sb.phone.lan("frames", { sinceSeq: 0, waitMs: 25_000 })).status).toBe(200); // non-empty: answered at once
});

spec("BS-TR-39", "state: per-session display state with why; cursor 0 is complete; CC's own file counts; 20 newest at most", { entries: ["cc-watchdog"] }, async (sb) => {
  const blob = await sb.phone.seal({ status: "working", title: "T" });
  const pid = sb.livePid();
  const startedAt = Date.now(); // ≈ the pid's start; the engine checks it against the process start (±5 s)
  const ts = Date.now() - 2000;
  sb.record("s1", { pid, ts, blob, sessionStartedAt: 1_700_000_000_000 });
  sb.write(`~/.claude/sessions/${pid}.json`, { pid, sessionId: "s1", startedAt, status: "busy", statusUpdatedAt: Date.now() });
  sb.record("plain", { pid: sb.liveProcess().pid, ts, blob });
  sb.record("dead", { pid: await sb.deadPid(), ts, blob });
  // The row promises that a record the store holds is served ended once its pid is gone. The sweep reaps
  // (unlinks) that record, and a record the store never listed is not announced (TR-38's end is for a
  // record it has seen), so the store's first pass must come before the first sweep. Both engines key the
  // listener before the `sweep` gate (NOMO_TEST_COURIER_GATES), so holding the gate orders them.
  const gates = sb.path("~/gates");
  mkdirSync(gates);
  sb.write(`${gates}/sweep`, "");
  await startLan(sb, 100, { NOMO_TEST_COURIER_GATES: gates });

  const first = await sb.waitFor(async () => {
    const s = await state(sb, 0);
    return s.sessions.find((x: any) => x.sessionId === "dead")?.terminal ? s : null;
  }, { what: "the dead session to read terminal" });
  expect([first.ok, first.complete, typeof first.seq, typeof first.at, first.lid]).toEqual([true, true, "number", "number", sb.file("lan.json").json().lid]);
  const byId = Object.fromEntries(first.sessions.map((s: any) => [s.sessionId, s]));
  expectJson(byId.s1, { sessionId: "s1", ts, terminal: false, blob, startedAt: 1_700_000_000_000, why: "work+cc" });
  expect(byId.plain).toMatchObject({ terminal: false, blob, why: "work" });
  expect(byId.dead).toMatchObject({ terminal: true, why: "reap" });
  for (const s of first.sessions) expect(s.why.length).toBeLessThanOrEqual(16);
  // An incremental cursor is not complete.
  expect(await state(sb, first.seq)).toMatchObject({ complete: false, sessions: [] });
  rmSync(`${gates}/sweep`);

  // More than 20 sessions: the 20 most recently active are served.
  const base = Date.now() + 1000;
  for (let i = 0; i < 25; i++) sb.record(`r${String(i).padStart(2, "0")}`, { ts: base + i * 10, blob });
  // (Records are written non-atomically here, so a pass may skip a half-written one; the next repairs it.)
  const ids = [...Array(25)].map((_, i) => `r${String(i).padStart(2, "0")}`);
  const fits = (sessions: any[]) => {
    const served = new Set(sessions.map((x) => x.sessionId));
    const oldestServed = Math.min(...sessions.map((x) => x.ts));
    return sessions.length === 20 && served.has("r24") && ids.every((id) => served.has(id) || sb.file(`sessions/${id}.json`).json().ts < oldestServed);
  };
  const big = await sb.waitFor(async () => {
    const s = await state(sb, 0);
    return fits(s.sessions) ? s : null;
  }, { what: "the 20 newest of the 25 new sessions to be served" });
  expect(big.sessions).toHaveLength(20);
});

spec("BS-TR-40", "a live hold's card outranks a prio-1 record; a dead holder or an old marker gives the record back, ts strictly later", { entries: ["cc-watchdog"] }, async (sb) => {
  const recBlob = await sb.phone.seal({ status: "needsAttention" });
  const card = await sb.phone.seal({ status: "decisionPending" });
  const ts = Date.now() - 5_000;
  const holder = sb.liveProcess();
  sb.record("h", { ts, blob: recBlob, prio: 1, lastEvent: "needsAttention" });
  sb.write("sessions/h.hold", { blob: card, at: ts + 500, pid: holder.pid });
  // A marker older than 10 minutes is ignored even with a live holder.
  sb.record("old", { ts: Date.now() - 12 * 60_000, blob: recBlob, prio: 1, lastEvent: "needsAttention" });
  sb.write("sessions/old.hold", { blob: card, at: Date.now() - 11 * 60_000, pid: holder.pid });
  await startLan(sb, 100);

  const frameOf = async (id: string) => (await frames(sb, 0)).frames.find((f: any) => f.sessionId === id);
  // The listener answers once it has the key; the store reads the records in its own pass after that.
  await sb.waitFor(async () => (await frameOf("h")) && (await frameOf("old")), { what: "the frame store's first pass over the records" });
  expectJson(await frameOf("h"), { seq: expect.any(Number), sessionId: "h", op: "update", prio: 1, ts: ts + 500, blob: card });
  expect(await frameOf("old")).toMatchObject({ blob: recBlob, prio: 1 });

  await holder.kill();
  const back = await sb.waitFor(async () => {
    const f = await frameOf("h");
    return f?.blob === recBlob ? f : null;
  }, { what: "the record's own frame once the holder died" });
  expect(back).toMatchObject({ op: "update", prio: 1, ts: ts + 501 }); // strictly after the card's stamp
});
