// TR: LAN frame store (v1 `frames`, v2 `state`) and the state / read ops — ledger GAP fills
// (checklist TR-63, TR-75, TR-84, TR-96, TR-97, TR-99, TR-100, TR-102).
import { expect } from "bun:test";
import { mkdirSync, renameSync, unlinkSync, utimesSync } from "node:fs";
import { dirname, join } from "node:path";
import { crypto, expectJson, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const lan = (poll: number, scale?: number) => ({
  NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: String(poll), ...(scale ? { NOMO_TIME_SCALE: String(scale) } : {}),
});

async function startLan(sb: Sandbox, poll = 100, scale?: number): Promise<void> {
  await sb.helper.start({ env: lan(poll, scale) });
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping")).status === 200, { what: "the LAN listener" });
}

let tmpN = 0;
/** Write a file atomically (temp + rename), so no store pass ever reads it half-written. Windows refuses a
 *  rename over a file another process has open at that instant (EPERM), and the helper re-reads records on
 *  every change and sweep: the replace is tried again for about a second, as the engine's own writer does
 *  (`fsx.rs` `replace`, NOM-358). */
function atomic(sb: Sandbox, rel: string, content: unknown): void {
  const tmp = sb.write(join(sb.root, "tmp", `atomic-${tmpN++}`), content);
  mkdirSync(dirname(sb.path(rel)), { recursive: true });
  for (let pause = 10; ; pause *= 2) {
    try {
      return renameSync(tmp, sb.path(rel));
    } catch (e) {
      const code = (e as NodeJS.ErrnoException).code ?? "";
      if (process.platform !== "win32" || pause > 640 || !["EPERM", "EBUSY", "EACCES"].includes(code)) throw e;
      Bun.sleepSync(pause);
    }
  }
}
/** `sessions/<id>.json`: a live, paired, working Claude record (as `sb.record`), written atomically. */
function put(sb: Sandbox, id: string, fields: Record<string, unknown> = {}): void {
  atomic(sb, `sessions/${id}.json`, {
    pid: sb.livePid(), machine: TEST_PAIRING.machineName, label: "proj", ts: Date.now(), transcript: "",
    lastEvent: "working", sentDone: false, op: "update", prio: 0, pluginVersion: PLUGIN_VERSION,
    pairingId: TEST_PAIRING.pairingId, ...fields,
  });
}

async function poll(sb: Sandbox, op: "frames" | "state", sinceSeq: number, waitMs: number): Promise<Record<string, any>> {
  const r = await sb.phone.lan(op, { sinceSeq, waitMs });
  if (!r.reply) throw new Error(`${op} {sinceSeq: ${sinceSeq}, waitMs: ${waitMs}} → HTTP ${r.status}`);
  return r.reply.payload;
}
const frames = (sb: Sandbox, sinceSeq: number, waitMs = 0) => poll(sb, "frames", sinceSeq, waitMs);
const state = (sb: Sandbox, sinceSeq: number, waitMs = 0) => poll(sb, "state", sinceSeq, waitMs);
const frameOf = async (sb: Sandbox, id: string) => (await frames(sb, 0)).frames.find((f: any) => f.sessionId === id);
const stateOf = async (sb: Sandbox, id: string) => (await state(sb, 0)).sessions.find((s: any) => s.sessionId === id);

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

/** Write a throwaway record and wait until `state` shows it: every write made before it has been seen by a pass. */
async function settled(sb: Sandbox, blob: string): Promise<void> {
  const id = `nudge${tmpN++}`;
  put(sb, id, { blob });
  await sb.waitFor(async () => (await stateOf(sb, id)) ?? null, { what: `a store pass past ${id}` });
}

spec("BS-TR-136", "a hold marker dated before the record's last write still gets a card frame stamped strictly above the frame the phone has", { entries: ["cc-watchdog"] }, async (sb) => {
  const T = Date.now() - 2_000;
  const recBlob = await sb.phone.seal({ status: "needsAttention" });
  const card = await sb.phone.seal({ status: "decisionPending" });
  const holder = sb.liveProcess();
  put(sb, "s1", { ts: T, prio: 1, lastEvent: "needsAttention", blob: recBlob });
  await startLan(sb);
  expect(await sb.waitFor(() => frameOf(sb, "s1"), { what: "s1's frame" })).toMatchObject({ op: "update", prio: 1, ts: T, blob: recBlob });

  // The hook began holding BEFORE the record's last write: max(record.ts, hold.at) is the stamp the phone holds.
  atomic(sb, "sessions/s1.hold", { blob: card, at: T - 6_000, pid: holder.pid });
  const served = await sb.waitFor(async () => {
    const f = await frameOf(sb, "s1");
    return f?.blob === card ? f : null;
  }, { what: "the hold's card frame" });
  expect(served).toMatchObject({ op: "update", prio: 1 });
  expect(served.ts).toBeGreaterThan(T);
});

spec("BS-TR-137", "a record rewritten with new content but the same ts is served at ts+1; a burst coalesces into one frame with the latest blob", { entries: ["cc-watchdog"] }, async (sb) => {
  const T = Date.now() - 2_000;
  const blob = (n: number) => sb.phone.seal({ status: "working", n });
  const b = [await blob(1), await blob(2), await blob(3), await blob(4), await blob(5)];
  put(sb, "s1", { ts: T, blob: b[0] });
  await startLan(sb, 60_000); // after the first sweep only the fs.watch feed moves the store
  const first = await sb.waitFor(async () => {
    const f = await frames(sb, 0);
    return f.frames.length ? f : null;
  }, { what: "s1's first frame" });
  expectJson(first.frames.find((f: any) => f.sessionId === "s1"), { seq: expect.any(Number), sessionId: "s1", op: "update", prio: 0, ts: T, blob: b[0] });

  put(sb, "s1", { ts: T, blob: b[1] });
  const next = await nextFrame(sb, first.seq, "s1", 5_000);
  expectJson(next.frame, { seq: expect.any(Number), sessionId: "s1", op: "update", prio: 0, ts: T + 1, blob: b[1] });

  for (const x of b.slice(2)) put(sb, "s1", { ts: T, blob: x });
  await settled(sb, b[0]!);
  const burst = await frames(sb, next.seq);
  const mine = burst.frames.filter((f: any) => f.sessionId === "s1");
  expect(mine).toHaveLength(1);
  expect(mine[0]).toMatchObject({ op: "update", blob: b[4] });
  expect(mine[0].ts).toBeGreaterThan(T + 1);
  expect(mine[0].ts).toBeLessThanOrEqual(T + 4);
  expect(burst.frames.map((f: any) => f.seq)).toEqual([...burst.frames.map((f: any) => f.seq)].sort((x: number, y: number) => x - y));
});

spec("BS-TR-138", "terminal lifecycle on both wires: a dead pid ends once (still readable), a deleted record serves once then retires, a retired marker retires, a dead file stays retired, a newer write revives", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const SCALE = 0.02; // NOMO_TIME_SCALE: the 60 s retire grace becomes 1.2 s
  const GRACE = 60_000 * SCALE;
  const T = Date.now() - 2_000;
  const plan = "# Plan\n\nstep ".repeat(300);
  const blob = { p: await sb.phone.seal({ status: "working", id: "p" }), d: await sb.phone.seal({ status: "working", id: "d" }), cx: await sb.phone.seal({ status: "working", id: "cx" }) };
  const owner = sb.liveProcess();
  const tui = sb.liveProcess();
  // An Antigravity CLI conversation outlives its process, so the helper's sweep keeps its record on disk
  // after the pid dies (a Claude record would be reaped and deleted): the store alone judges it dead.
  const agy = { agent: "antigravity", transcript: "/x/.gemini/antigravity-cli/brain/conv.jsonl" };
  put(sb, "p", { ...agy, pid: owner.pid, ts: T, op: "done", lastEvent: "done", blob: blob.p, planFull: plan });
  put(sb, "d", { ts: T, blob: blob.d });
  put(sb, "cx", { agent: "codex", pid: tui.pid, tuiPid: tui.pid, ts: T, blob: blob.cx });
  await startLan(sb, 100, SCALE);
  const start = await sb.waitFor(async () => {
    const s = await state(sb, 0);
    return s.sessions.length === 3 ? s : null;
  }, { what: "the three rows on state" });
  expect(start.sessions.map((s: any) => [s.sessionId, s.terminal]).sort()).toEqual([["cx", false], ["d", false], ["p", false]]);
  const f0 = await frames(sb, 0);

  // The pid dies with its record still on disk: one end frame carrying the last blob; terminal on state.
  await owner.kill();
  const end = await nextFrame(sb, f0.seq, "p", 5_000);
  expectJson(end.frame, { seq: expect.any(Number), sessionId: "p", op: "end", prio: 0, ts: expect.any(Number), blob: blob.p, agent: "antigravity" });
  expect(await sb.waitFor(async () => ((await stateOf(sb, "p"))?.terminal ? stateOf(sb, "p") : null), { what: "p terminal on state" }))
    .toMatchObject({ terminal: true, blob: blob.p, why: "reap" });
  expect((await nextFrame(sb, end.seq, "p", 400)).frame).toBeNull(); // only one
  // The plan does not vanish with the process.
  expect((await sb.phone.lan("read", { what: "plan", sessionId: "p" })).reply?.payload).toEqual({ ok: true, content: plan, complete: true });

  // A deleted record: served once as terminal why:reap, never re-stamped while it is served.
  unlinkSync(sb.path("sessions/d.json"));
  const gone = await sb.waitFor(async () => ((await stateOf(sb, "d"))?.terminal ? stateOf(sb, "d") : null), { what: "d terminal on state" });
  expectJson(gone, { sessionId: "d", ts: expect.any(Number), terminal: true, blob: blob.d, why: "reap" });
  const goneAt = Date.now();

  // A Codex retired-owner marker (no blob, no op, no pairing): terminal, though the file stays.
  put(sb, "cx", { agent: "codex", pid: tui.pid, tuiPid: tui.pid, retiredAt: Date.now(), blob: undefined, op: undefined, pairingId: undefined });
  expect(await sb.waitFor(async () => ((await stateOf(sb, "cx"))?.terminal ? stateOf(sb, "cx") : null), { what: "cx terminal on state" }))
    .toMatchObject({ sessionId: "cx", terminal: true });
  const retiredAt = Date.now();
  const seqTerminal = (await state(sb, 0)).seq;
  await Bun.sleep(400); // several passes re-observe the terminal rows
  expect((await state(sb, 0)).seq).toBe(seqTerminal);

  // Past the grace every terminal row drops out; the dead file and the marker stay on disk and stay retired.
  await Bun.sleep(Math.max(0, Math.max(goneAt, retiredAt) + GRACE + 500 - Date.now()));
  const after = await state(sb, 0);
  expect(after.sessions.map((s: any) => s.sessionId)).toEqual([]);
  expect((await frames(sb, 0)).frames.map((f: any) => f.sessionId)).toEqual([]);
  expect([sb.file("sessions/p.json").exists, sb.file("sessions/cx.json").exists]).toEqual([true, true]);
  await Bun.sleep(500);
  expect(await state(sb, 0)).toMatchObject({ seq: after.seq, sessions: [] });

  // A newer hook write on the retired row revives it at once, on both wires.
  const revived = Date.now();
  put(sb, "p", { ...agy, ts: revived, prio: 1, lastEvent: "needsAttention", blob: blob.p });
  const back = await sb.waitFor(async () => {
    const s = await state(sb, after.seq);
    return s.sessions.find((x: any) => x.sessionId === "p") ?? null;
  }, { what: "p revived on state" });
  expect(back).toMatchObject({ terminal: false, why: "attn", ts: revived });
  expect(await frameOf(sb, "p")).toMatchObject({ op: "update", prio: 1 });
});

spec("BS-TR-139", "state seq is a change counter and a cursor: identical passes never bump it, a same-ts change lands, a held poll wakes on it, complete is never held", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  await startLan(sb);
  // A Mac with nothing to say holds like any other request.
  let t0 = Date.now();
  const bare = await state(sb, 0, 400);
  expect(Date.now() - t0).toBeGreaterThanOrEqual(300);
  expect(bare.sessions).toEqual([]);

  const T = Date.now() - 2_000;
  const blob = await sb.phone.seal({ status: "working" });
  put(sb, "s1", { ts: T, blob });
  const first = await sb.waitFor(async () => {
    const s = await state(sb, 0);
    return s.sessions.length ? s : null;
  }, { what: "s1 on state" });
  expect(first.complete).toBe(true);
  // A complete answer is never held, whatever waitMs asks for.
  t0 = Date.now();
  expect(await state(sb, 0, 25_000)).toMatchObject({ complete: true, seq: first.seq });
  expect(Date.now() - t0).toBeLessThan(1_000);
  // Unchanged passes (several sweeps) do not bump the counter.
  await Bun.sleep(500);
  expect((await state(sb, 0)).seq).toBe(first.seq);

  // A held poll is answered by the next change, and a change whose ts did not advance still lands, unbumped.
  t0 = Date.now();
  const held = state(sb, first.seq, 5_000);
  // Should the case fail before `await held`, the teardown's reset of this poll is not reported in its place.
  held.catch(() => {});
  await Bun.sleep(150);
  const wrote = Date.now();
  put(sb, "s1", { ts: T, blob, prio: 1, lastEvent: "needsAttention" });
  const woke = await held;
  expect(Date.now() - wrote).toBeLessThan(2_000);
  expect(woke.complete).toBe(false);
  expect(woke.seq).toBeGreaterThan(first.seq);
  expectJson(woke.sessions, [{ sessionId: "s1", ts: T, terminal: false, blob, why: "attn" }]);

  // Nothing new: the held poll answers empty, incomplete, at its timeout.
  t0 = Date.now();
  expect(await state(sb, woke.seq, 400)).toMatchObject({ complete: false, seq: woke.seq, sessions: [] });
  expect(Date.now() - t0).toBeGreaterThanOrEqual(300);
});

spec("BS-TR-140", "state rows: attentionKind only on a live question, a live hold's card over a mid-hold write, and both ops serving the same rows (the done rung authored)", { entries: ["cc-watchdog"] }, async (sb) => {
  const T = Date.now() - 10_000;
  const b = {
    q: await sb.phone.seal({ status: "needsAttention", q: 1 }), a: await sb.phone.seal({ status: "needsAttention", a: 1 }),
    h: await sb.phone.seal({ status: "working", h: 1 }), card: await sb.phone.seal({ status: "decisionPending" }),
    dn: await sb.phone.seal({ status: "needsAttention", dn: 1 }), w: await sb.phone.seal({ status: "working", w: 1 }),
  };
  const holder = sb.liveProcess();
  put(sb, "sq", { ts: T, prio: 1, lastEvent: "needsAttention", attentionKind: "userInput", blob: b.q });
  put(sb, "sa", { ts: T, prio: 1, lastEvent: "needsAttention", blob: b.a });
  put(sb, "h", { ts: T, blob: b.h });
  atomic(sb, "sessions/h.hold", { blob: b.card, at: T + 4_000, pid: holder.pid });
  // A corrective done keeps the previous state's blob: frames ships the lifecycle op, state authors a done blob.
  put(sb, "dn", { ts: T, op: "done", lastEvent: "done", blob: b.dn });
  await startLan(sb);

  const st = await sb.waitFor(async () => {
    const s = await state(sb, 0);
    return s.sessions.length === 4 ? s : null;
  }, { what: "the four rows on state" });
  const row = (id: string) => st.sessions.find((s: any) => s.sessionId === id);
  expectJson(row("sq"), { sessionId: "sq", ts: T, terminal: false, blob: b.q, attentionKind: "userInput", why: "attn" });
  expect(row("sa")).toMatchObject({ blob: b.a, why: "attn" });
  expect(row("sa")).not.toHaveProperty("attentionKind");
  expect(row("h")).toMatchObject({ blob: b.card, why: "hold", terminal: false });

  // Dual serve: the same rows, the same ciphertext — except the done rung.
  const fr = (await frames(sb, 0)).frames;
  const frame = (id: string) => fr.find((f: any) => f.sessionId === id);
  expect(fr.map((f: any) => f.sessionId).sort()).toEqual(st.sessions.map((s: any) => s.sessionId).sort());
  for (const id of ["sq", "sa", "h"]) expect({ id, same: row(id).blob === frame(id).blob }).toEqual({ id, same: true });
  expect(frame("dn")).toMatchObject({ op: "done", blob: b.dn });
  expect(row("dn")).toMatchObject({ terminal: false, why: "done" });
  expect(row("dn").blob).not.toBe(b.dn);
  expect(await sb.phone.open(row("dn").blob)).toMatchObject({ status: "done" });

  // A parallel tool's prio-0 write mid-hold: the card stands; the marker going away hands the row back.
  put(sb, "h", { ts: Date.now(), blob: b.w });
  await settled(sb, b.h);
  expect(await stateOf(sb, "h")).toMatchObject({ blob: b.card, why: "hold" });
  unlinkSync(sb.path("sessions/h.hold"));
  expect(await sb.waitFor(async () => {
    const s = await stateOf(sb, "h");
    return s?.why === "work" ? s : null;
  }, { what: "h handed back" })).toMatchObject({ blob: b.w, why: "work" });

  // The question ends: the carried-forward marker relabels neither wire, and the change bumps seq.
  const before = (await state(sb, 0)).seq;
  put(sb, "sq", { ts: Date.now(), op: "done", prio: 0, lastEvent: "done", attentionKind: "userInput", blob: b.q });
  const done = await sb.waitFor(async () => {
    const s = await state(sb, 0);
    const r = s.sessions.find((x: any) => x.sessionId === "sq");
    return r?.why === "done" ? { s, r } : null;
  }, { what: "sq done on state" });
  expect(done.s.seq).toBeGreaterThan(before);
  expect(done.r).not.toHaveProperty("attentionKind");
  expect(await frameOf(sb, "sq")).toMatchObject({ op: "done" });
  expect(await frameOf(sb, "sq")).not.toHaveProperty("attentionKind");
});

spec("BS-TR-141", "CC's own file drives state with a Mac-authored blob sealed under e2eKey, and a state-only change never wakes a held frames poll", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const pid = sb.livePid();
  const startedAt = Date.now(); // ≈ the pid's start; the engine checks it against the process start (±5 s)
  const T = Date.now() - 30_000;
  const doneBlob = await sb.phone.seal({ status: "done", by: "hook" });
  const cc = (status: string) => atomic(sb, `~/.claude/sessions/${pid}.json`, { pid, sessionId: "s1", startedAt, status, statusUpdatedAt: Date.now() - 1_000 });
  // The record says done (a Stop fired mid fan-out); CC agrees, for now.
  cc("idle");
  put(sb, "s1", { pid, ts: T, op: "done", lastEvent: "done", blob: doneBlob });
  await startLan(sb);
  const first = await sb.waitFor(async () => {
    const s = await state(sb, 0);
    return s.sessions[0]?.why === "done+cc" ? s : null;
  }, { what: "s1 done+cc" });
  const f = await frames(sb, 0);

  // CC flips to busy: the computed state changes (answered at once), the record does not (frames stays held).
  let framesWoke = 0;
  const heldFrames = frames(sb, f.seq, 3_000).then((r) => { framesWoke = Date.now(); return r; });
  const heldState = state(sb, first.seq, 5_000);
  await Bun.sleep(150);
  const flipped = Date.now();
  cc("busy");
  const busy = await heldState;
  expect(Date.now() - flipped).toBeLessThan(2_000);
  expect(busy.sessions).toHaveLength(1);
  expect(busy.sessions[0]).toMatchObject({ sessionId: "s1", terminal: false, why: "work+cc" });
  expect(busy.sessions[0].blob).not.toBe(doneBlob);
  expect(await sb.phone.open(busy.sessions[0].blob)).toMatchObject({ status: "working", label: "proj" });
  expect((await heldFrames).frames).toEqual([]);
  expect(framesWoke - flipped).toBeGreaterThanOrEqual(2_500);
  expect((await frames(sb, 0)).seq).toBe(f.seq); // the two cursors are independent

  // A working record and CC idle past the grace: the missed-done corrective, authored and sealed the same way.
  put(sb, "s1", { pid, ts: T, op: "update", lastEvent: "working", blob: await sb.phone.seal({ status: "working" }) });
  cc("idle");
  const corrective = await sb.waitFor(async () => {
    const s = await stateOf(sb, "s1");
    return s?.why === "done+cc" ? s : null;
  }, { what: "the done+cc corrective" });
  expect(await sb.phone.open(corrective.blob)).toMatchObject({ status: "done" });
});

spec("BS-TR-142", "agent rows on state: Antigravity/OpenCode done blobs keep the record's receipts and outcome keys; a daemon-fronted Codex row reaps from its TUI", { entries: ["cc-watchdog"] }, async (sb) => {
  const seal = (v: Record<string, unknown>) => sb.phone.seal(v);
  const T = Date.now() - 2_000;
  const agy = { agent: "antigravity", op: "done", lastEvent: "done", transcript: "/x/.gemini/antigravity-cli/conv.jsonl", ts: T };
  const oc = { agent: "opencode", op: "done", lastEvent: "done", transcript: "", ts: T };
  put(sb, "agy", { ...agy, blob: await seal({ status: "done", surface: "cli" }) });
  put(sb, "oc1", { ...oc, blob: await seal({ status: "done", controls: ["reply"], outcome: "failed", outcomeReason: "no Go plan", bgAgents: 2, replies: { "mid-1": "d" } }) });
  put(sb, "oc2", { ...oc, blob: await seal({ status: "working", controls: ["reply"], outcome: "failed" }) });
  put(sb, "cxa", { agent: "codex", ts: T, tuiPid: await sb.deadPid(), blob: await seal({ status: "working", id: "cxa" }) }); // pid = a live app-server
  put(sb, "cxb", { agent: "codex", ts: T, blob: await seal({ status: "working", id: "cxb" }) });
  await startLan(sb);
  await sb.waitFor(() => stateOf(sb, "agy"), { what: "the agy row before its receipts" });

  // Same record ts, only the blob gained `replies` (what the reply-receipt publisher writes).
  put(sb, "agy", { ...agy, blob: await seal({ status: "done", surface: "cli", replies: { "mid-1": "q" } }) });
  const agyRow = await sb.waitFor(async () => {
    const r = await stateOf(sb, "agy");
    const open = r && (await sb.phone.open(r.blob));
    return open?.replies ? { r, open } : null;
  }, { what: "the agy done row with its receipts" });
  expect(agyRow.r.why).toBe("done");
  expect(agyRow.open).toMatchObject({ status: "done", surface: "cli", replies: { "mid-1": "q" } });

  const st = await state(sb, 0);
  const row = (id: string) => st.sessions.find((s: any) => s.sessionId === id);
  expect(await sb.phone.open(row("oc1").blob)).toMatchObject({ status: "done", controls: ["reply"], outcome: "failed", outcomeReason: "no Go plan", bgAgents: 2, replies: { "mid-1": "d" } });
  const oc2 = await sb.phone.open(row("oc2").blob);
  expect(oc2).toMatchObject({ status: "done", controls: ["reply"] });
  expect(oc2).not.toHaveProperty("outcome");

  expect(await sb.waitFor(async () => {
    const r = await stateOf(sb, "cxa");
    return r?.terminal ? r : null;
  }, { what: "cxa terminal" })).toMatchObject({ terminal: true, why: "reap", agent: "codex" });
  expect(row("cxb")).toMatchObject({ terminal: false, why: "work/cx", agent: "codex" });
});

spec("BS-TR-143", "op:state: a malformed payload is an opaque 400 traced state-payload; stopping the helper releases a held state request", { entries: ["cc-watchdog"] }, async (sb) => {
  await startLan(sb);
  const bad = [{}, { sinceSeq: 0 }, { waitMs: 0 }, { sinceSeq: -1, waitMs: 0 }, { sinceSeq: 0, waitMs: 25_001 }, { sinceSeq: "0", waitMs: 0 }, { sinceSeq: 1.5, waitMs: 0 }];
  for (const payload of bad) {
    const r = await sb.phone.lan("state", payload);
    expect({ payload, status: r.status, reply: r.reply ?? null }).toEqual({ payload, status: 400, reply: null });
  }
  // The body is the same opaque `{}` every bad request gets.
  const kLan = await crypto.lanKey(sb.phone.key, sb.phone.pairingId);
  const raw = await fetch(`http://127.0.0.1:${sb.file("lan.json").json().port}/v1/lan`, {
    method: "POST", body: JSON.stringify({ p: await crypto.seal(kLan, { v: 1, op: "state", ts: Date.now(), nonce: crypto.b64url(crypto.randomBytes(16)), payload: {} }) }),
  });
  expect([raw.status, await raw.text()]).toEqual([400, "{}"]);
  bad.push({});
  const lines = sb.trace("lan");
  const rejects = lines.slice(Math.max(0, lines.findIndex((l) => l.result === "ok"))).filter((l) => l.result === "reject").map((l) => l.why);
  expect(rejects).toEqual(bad.map(() => "state-payload"));

  const seq = (await state(sb, 0)).seq;
  const held = sb.phone.lan("state", { sinceSeq: seq, waitMs: 20_000 }).then((r) => r.status, () => "closed");
  await Bun.sleep(300);
  const t0 = Date.now();
  await sb.helper.stop();
  await held; // answered or socket-closed: what must not happen is the 20 s hang
  expect(Date.now() - t0).toBeLessThan(3_000);
});

spec("BS-TR-103", "the frames wire never repeats a session's ts: the entering card, a prio-0 write under the hold, and the release each serve strictly later", { entries: ["cc-watchdog"] }, async (sb) => {
  const T = Date.now() - 2_000;
  const recBlob = await sb.phone.seal({ status: "needsAttention" });
  const card = await sb.phone.seal({ status: "decisionPending" });
  const parallel = await sb.phone.seal({ status: "working", tool: "parallel" });
  const holder = sb.liveProcess();
  put(sb, "s1", { ts: T, prio: 1, lastEvent: "needsAttention", blob: recBlob });
  await startLan(sb);
  const served: { ts: number; blob: string }[] = [];
  let cursor = 0;
  /** Everything s1 got since the last look (after a store pass has seen every write so far). */
  const drain = async () => {
    await settled(sb, recBlob);
    const r = await frames(sb, cursor);
    cursor = r.seq;
    for (const f of r.frames.filter((x: any) => x.sessionId === "s1")) served.push({ ts: f.ts, blob: f.blob });
  };

  await drain();
  expect(served.map((f) => f.blob)).toEqual([recBlob]);
  // The hold began before the record's last write (the R1 collision: max(record.ts, hold.at) = T).
  atomic(sb, "sessions/s1.hold", { blob: card, at: T - 6_000, pid: holder.pid });
  await sb.waitFor(async () => (await frameOf(sb, "s1"))?.blob === card || null, { what: "the card frame" });
  await drain();
  // A parallel tool's prio-0 write lands mid-hold with the record's same frozen ts.
  put(sb, "s1", { ts: T, prio: 0, lastEvent: "working", blob: parallel });
  await drain();
  // The release hands the row back to the record.
  unlinkSync(sb.path("sessions/s1.hold"));
  await sb.waitFor(async () => (await frameOf(sb, "s1"))?.blob === parallel || null, { what: "the record back after the release" });
  await drain();

  expect(served.map((f) => f.blob)).toContain(card);
  expect(served.at(-1)!.blob).toBe(parallel);
  expect(served.length).toBeGreaterThanOrEqual(3);
  for (let i = 1; i < served.length; i++) expect(served[i]!.ts).toBeGreaterThan(served[i - 1]!.ts);
});

/** Start the LAN helper with one sweep a minute and wait until its start sweep is over (its greet beat for a
 *  probe record has gone out): files written after this are judged by the store alone for a minute. */
async function startAfterFirstSweep(sb: Sandbox, blob: string): Promise<void> {
  put(sb, "probe", { blob });
  // The barrier is the first sweep's greet for this probe. The probe stands for a session from before the
  // helper started, not a hook mid-send, so its file is back-dated past the greet's 4 s fresh-record
  // stand-down (D38, NOM-246), which would otherwise hold the greet to the next sweep, a minute away.
  const old = (Date.now() - 60_000) / 1000;
  utimesSync(sb.path("sessions/probe.json"), old, old);
  await startLan(sb, 60_000);
  await sb.waitFor(() => sb.relay.find("POST /v1/cc/event").some((r) => r.json?.sessionId === "probe"), { what: "the start sweep's beat" });
  await Bun.sleep(300);
}

spec("BS-TR-104", "frames skip what the feed cannot render (no blob, another pairing, corrupt JSON, a non-record file) without inventing a frame", { entries: ["cc-watchdog"] }, async (sb) => {
  const blob = await sb.phone.seal({ status: "working" });
  await startAfterFirstSweep(sb, blob); // the helper's nets (reseal, corrupt-file cleanup) do not see these files
  put(sb, "no-blob", { blob: undefined });
  put(sb, "other-pairing", { pairingId: "pairing-old", blob });
  atomic(sb, "sessions/corrupt.json", "{{{ not json");
  atomic(sb, "sessions/notes.txt", "ignored");
  put(sb, "good", { blob });
  await sb.waitFor(async () => (await frameOf(sb, "good")) ?? null, { what: "the good record's frame" });
  await settled(sb, blob);
  expect((await frames(sb, 0)).frames.map((f: any) => f.sessionId).filter((id: string) => !id.startsWith("nudge")).sort()).toEqual(["good", "probe"]);
});

spec("BS-TR-105", "state: a record abandoned for over 24 h is terminal with why:stale, though its pid is alive", { entries: ["cc-watchdog"] }, async (sb) => {
  const blob = await sb.phone.seal({ status: "working" });
  await startAfterFirstSweep(sb, blob); // the sweep's own stale verdict would end and delete it first
  put(sb, "aged", { ts: Date.now() - 24 * 3_600_000 - 1_000, blob });
  put(sb, "fresh", { blob });
  const aged = await sb.waitFor(async () => (await stateOf(sb, "aged")) ?? null, { what: "the aged row on state" });
  expect(aged).toMatchObject({ sessionId: "aged", terminal: true, why: "stale", blob });
  expect(await stateOf(sb, "fresh")).toMatchObject({ terminal: false, why: "work" });
});
