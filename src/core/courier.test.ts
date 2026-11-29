// The hook outbox, courier side: the pure planner (planOutbox), the courier against a temp outbox and a
// fake relay (one courier, and two over one outbox), and the watchdog's debt nets standing down while the
// courier owns a session. Temp dirs only; no real relay, no real ~/.config/cc-status.

import { renameSync } from "node:fs";
import { chmod, mkdir, mkdtemp, readdir, readFile, rename, rm, symlink, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { createCourier, planOutbox } from "./courier";
import type { Courier, InFlight, PlanEntry } from "./courier";
import { FALLBACK_LOG_MAX_BYTES, OUTBOX_EXPIRE_MS, OUTBOX_HELD_END_MAX_MS, OUTBOX_UNKNOWN_MAX_MS, outboxPaths } from "./outbox";
import type { OutboxFrame } from "./outbox";
import { b64url } from "./crypto";
import { sessionLockPath } from "./session-lock";
import { Config, SessionRecord } from "./shared";
import { correctPendingDone, correctPendingUpdate } from "../entries/cc-watchdog";

const NOW = 1_800_000_000_000;
const PAIR = "pair-1";
const KEY = new Uint8Array(32).fill(5);
const CONFIG: Config = { url: "https://relay.test", pairingId: PAIR, pcSecret: "s", e2eKey: KEY };

function frame(sessionId: string, op: OutboxFrame["op"], prio: 0 | 1, ts: number, extra: Partial<OutboxFrame> = {}): OutboxFrame {
  return {
    v: 1, sessionId, op, prio, pairingId: PAIR, agent: "claude", event: "e", version: "2.5.4", writtenAt: ts,
    body: { v: 2, sessionId, op, prio, ts, ...(op === "end" ? {} : { blob: `b-${sessionId}-${ts}` }) }, ...extra,
  };
}

let seq = 0;
function entry(f: OutboxFrame | null, writtenAt = f?.writtenAt ?? NOW, held = false): PlanEntry {
  return { name: `${writtenAt}-1-${seq++}${held ? ".held" : ""}.json`, writtenAt, held, frame: f };
}

const flight = (e: PlanEntry): InFlight => ({
  name: e.name, sessionId: e.frame!.sessionId, ts: e.frame!.body.ts as number, writtenAt: e.writtenAt,
  important: e.frame!.op !== "update" || e.frame!.prio === 1,
});

const plan = (entries: PlanEntry[], inFlight: InFlight[] = [], over: { pairingId?: string | null; retryAllowed?: boolean; now?: number } = {}) =>
  planOutbox({ entries, inFlight, pairingId: over.pairingId === undefined ? PAIR : over.pairingId, now: over.now ?? NOW + 1000, retryAllowed: over.retryAllowed ?? true });

const names = (xs: { name: string }[]) => xs.map((x) => x.name);
const dropped = (p: ReturnType<typeof plan>) => p.drop.map((d) => [d.entry.name, d.reason]);

describe("planOutbox: merging", () => {
  test("a prio-0 update followed by a newer update of the same session: the older is merged away", () => {
    const old = entry(frame("A", "update", 0, NOW));
    const newer = entry(frame("A", "update", 0, NOW + 5));
    const p = plan([old, newer]);
    expect(dropped(p)).toEqual([[old.name, "merged"]]);
    expect(names(p.send)).toEqual([newer.name]);
  });

  test("prio 1, start, done and end are never merged by a newer frame", () => {
    const keep = [frame("A", "update", 1, NOW), frame("A", "start", 0, NOW + 1), frame("A", "done", 0, NOW + 2), frame("A", "end", 0, NOW + 3)].map((f) => entry(f));
    const newest = entry(frame("A", "update", 0, NOW + 10));
    const p = plan([...keep, newest]);
    expect(p.drop).toEqual([]);
    expect(names(p.send)).toEqual([keep[0]!.name]); // one at a time, oldest first
    expect(p.waiting.get("A")).toBe(4); // the one it starts is on its way, not waiting
  });

  test("a prio-0 frame on its way also merges an older waiting prio-0 frame", () => {
    const flying = entry(frame("A", "update", 0, NOW + 5));
    const older = entry(frame("A", "update", 0, NOW));
    expect(dropped(plan([older], [flight(flying)]))).toEqual([[older.name, "merged"]]);
  });
});

describe("planOutbox: ordering", () => {
  test("order inside a session follows body.ts, even when the file names disagree (clock jump)", () => {
    const second = entry(frame("A", "update", 1, NOW + 50), NOW - 60_000); // older NAME, newer ts
    const first = entry(frame("A", "start", 0, NOW + 10), NOW);
    expect(names(plan([second, first]).send)).toEqual([first.name]);
  });

  test("an important frame starts while a prio-0 update is on its way", () => {
    const flying = entry(frame("A", "update", 0, NOW));
    const needsYou = entry(frame("A", "update", 1, NOW + 5));
    expect(names(plan([needsYou], [flight(flying)]).send)).toEqual([needsYou.name]);
  });

  test("a plain frame waits behind a plain frame on its way (one at a time)", () => {
    const flying = entry(frame("A", "update", 0, NOW));
    const next = entry(frame("A", "update", 0, NOW + 5));
    const p = plan([next], [flight(flying)]);
    expect(p.send).toEqual([]);
    expect(p.waiting.get("A")).toBe(1);
  });

  test("nothing starts while an important frame is on its way", () => {
    const flying = entry(frame("A", "update", 1, NOW));
    for (const f of [frame("A", "update", 1, NOW + 5), frame("A", "done", 0, NOW + 6), frame("A", "update", 0, NOW + 7)]) {
      expect(plan([entry(f)], [flight(flying)]).send).toEqual([]);
    }
  });

  test("a blob-less end (a hard delete on the relay) never overtakes anything on its way", () => {
    const flying = entry(frame("A", "update", 0, NOW));
    const hardEnd = entry(frame("A", "end", 0, NOW + 5)); // frame() gives an end no blob
    expect(plan([hardEnd], [flight(flying)]).send).toEqual([]);
    // A blob-bearing end (a hook SessionEnd: the relay keeps it as history, so an older frame landing
    // late is dropped as stale) keeps rule 4.
    const softEnd = entry(frame("A", "end", 0, NOW + 5, { body: { v: 2, sessionId: "A", op: "end", prio: 0, ts: NOW + 5, blob: "b" } }));
    expect(names(plan([softEnd], [flight(flying)]).send)).toEqual([softEnd.name]);
  });

  test("sessions are independent; those whose next frame is important go first", () => {
    const plainA = entry(frame("A", "update", 0, NOW), NOW);
    const doneB = entry(frame("B", "done", 0, NOW + 9), NOW + 9);
    const plainC = entry(frame("C", "update", 0, NOW + 1), NOW + 1);
    const flyingC = entry(frame("C", "update", 0, NOW - 5));
    const p = plan([plainA, doneB, plainC]);
    expect(names(p.send)).toEqual([doneB.name, plainA.name, plainC.name]);
    expect(names(plan([plainA, doneB, plainC], [flight(flyingC)]).send)).toEqual([doneB.name, plainA.name]);
  });
});

describe("planOutbox: deleted unsent", () => {
  test("wrong pairingId: deleted unsent. Unpaired: everything deleted", () => {
    const stale = entry(frame("A", "update", 0, NOW, { pairingId: "old-pair" }));
    const ok = entry(frame("B", "update", 0, NOW));
    const p = plan([stale, ok]);
    expect(dropped(p)).toEqual([[stale.name, "pairing"]]);
    expect(names(p.send)).toEqual([ok.name]);
    expect(dropped(plan([stale, ok], [], { pairingId: null }))).toEqual([[stale.name, "unpaired"], [ok.name, "unpaired"]]);
  });

  test("older than 10 minutes: deleted unsent ('expired', handed to the debt check by the courier)", () => {
    const old = entry(frame("A", "update", 1, NOW));
    expect(dropped(plan([old], [], { now: NOW + OUTBOX_EXPIRE_MS + 1 }))).toEqual([[old.name, "expired"]]);
    expect(plan([old], [], { now: NOW + OUTBOX_EXPIRE_MS - 1 }).drop).toEqual([]);
  });

  test("unknown format: left alone, until it is a day old", () => {
    const unknown = entry(null, NOW);
    const young = plan([unknown], [], { now: NOW + 60_000 });
    expect(young.drop).toEqual([]);
    expect(young.send).toEqual([]);
    expect(dropped(plan([unknown], [], { now: NOW + OUTBOX_UNKNOWN_MAX_MS + 1 }))).toEqual([[unknown.name, "unknown"]]);
  });

  test("a held end waits for the back-off clock, lives an hour, and gives way to a newer frame", () => {
    const held = entry(frame("A", "end", 0, NOW), NOW, true);
    expect(names(plan([held], [], { retryAllowed: true }).send)).toEqual([held.name]);
    expect(plan([held], [], { retryAllowed: false }).send).toEqual([]);
    expect(plan([held], [], { now: NOW + OUTBOX_EXPIRE_MS + 1 }).drop).toEqual([]); // not the 10-min rule
    expect(dropped(plan([held], [], { now: NOW + OUTBOX_HELD_END_MAX_MS + 1 }))).toEqual([[held.name, "expired"]]);
    const resumed = entry(frame("A", "start", 0, NOW + 100));
    const p = plan([held, resumed], [], { retryAllowed: false });
    expect(dropped(p)).toEqual([[held.name, "superseded"]]);
    expect(names(p.send)).toEqual([resumed.name]);
    expect(p.waiting.has("A")).toBe(false); // the start is on its way; a held end never counts as waiting
  });
});

// ---- the courier against a real folder ----------------------------------------------------------

const dirs: string[] = [];
const couriers: Courier[] = [];
afterEach(async () => {
  for (const c of couriers.splice(0)) { c.stop(); await c.idle(); }
  await Promise.all(dirs.splice(0).map((d) => rm(d, { recursive: true, force: true })));
});

interface Seen { body: Record<string, unknown>; headers: Record<string, string>; at: number }

async function courierRig(opts: { watch?: boolean; retry?: { allowed: boolean }; heldRetryGapMs?: number } = {}) {
  const dir = await mkdtemp(join(tmpdir(), "nomo-courier-"));
  dirs.push(dir);
  const paths = outboxPaths({ dir });
  await mkdir(paths.sessionsDir, { recursive: true });
  await mkdir(paths.outboxDir, { recursive: true, mode: 0o700 });
  await writeFile(paths.config, JSON.stringify({ url: "https://relay.test", pairingId: PAIR, pcSecret: "s", e2eKeyB64: b64url(KEY) }));
  const seen: Seen[] = [];
  const traces: Record<string, unknown>[] = [];
  const retries: boolean[] = [];
  let answer: (body: Record<string, unknown>) => Promise<Response> = async () => new Response("{}");
  const retry = opts.retry ?? { allowed: true };
  const courier = createCourier({
    dir, watch: opts.watch ?? false,
    fetch: (async (_url: string, init: RequestInit) => {
      const body = JSON.parse(init.body as string) as Record<string, unknown>;
      seen.push({ body, headers: init.headers as Record<string, string>, at: Date.now() });
      return answer(body);
    }) as unknown as typeof fetch,
    trace: (e) => { traces.push(e as Record<string, unknown>); },
    retryAllowed: () => retry.allowed,
    noteRetry: (delivered) => { retries.push(delivered); },
    heldRetryGapMs: opts.heldRetryGapMs ?? 0,
  });
  couriers.push(courier);
  let n = 0;
  const put = async (f: OutboxFrame, writtenAt = Date.now(), held = false) => {
    const name = `${writtenAt}-${process.pid}-${n++}${held ? ".held" : ""}.json`;
    // Atomic, like the hooks (temp file + rename).
    await writeFile(join(paths.outboxDir, `${name}.${process.pid}.tmp`), JSON.stringify({ ...f, writtenAt }), { mode: 0o600 });
    await rename(join(paths.outboxDir, `${name}.${process.pid}.tmp`), join(paths.outboxDir, name));
    return name;
  };
  const list = () => readdir(paths.outboxDir);
  const writeRecord = (sid: string, rec: Partial<SessionRecord>) =>
    writeFile(join(paths.sessionsDir, `${sid}.json`), JSON.stringify({ pid: 1, machine: "m", label: "l", ts: Date.now(), ...rec }));
  const readRecord = async (sid: string) => JSON.parse(await readFile(join(paths.sessionsDir, `${sid}.json`), "utf8")) as SessionRecord;
  return { dir, paths, courier, seen, traces, retries, retry, put, list, writeRecord, readRecord, setAnswer: (a: typeof answer) => { answer = a; } };
}

/** Two INDEPENDENT couriers (separate in-flight sets, like two processes) over one state dir, both
 *  uploading to the same recording relay whose answers the test releases one by one. */
async function twoCouriers() {
  const dir = await mkdtemp(join(tmpdir(), "nomo-courier-pair-"));
  dirs.push(dir);
  const paths = outboxPaths({ dir });
  await mkdir(paths.sessionsDir, { recursive: true });
  await mkdir(paths.outboxDir, { recursive: true, mode: 0o700 });
  await writeFile(paths.config, JSON.stringify({ url: "https://relay.test", pairingId: PAIR, pcSecret: "s", e2eKeyB64: b64url(KEY) }));
  const seen: { ts: number; by: string }[] = [];
  const gates: (() => void)[] = [];
  let hold = true;
  const make = (by: string, watch = true) => {
    const c = createCourier({
      dir, watch, trace: () => {}, heldRetryGapMs: 0,
      fetch: (async (_u: string, init: RequestInit) => {
        seen.push({ ts: (JSON.parse(init.body as string) as { ts: number }).ts, by });
        if (!hold) return new Response("{}");
        return new Promise<Response>((resolve) => gates.push(() => resolve(new Response("{}"))));
      }) as unknown as typeof fetch,
    });
    couriers.push(c);
    return c;
  };
  let n = 0;
  const put = async (f: OutboxFrame) => {
    const name = `${f.writtenAt}-${process.pid}-${n++}.json`;
    await writeFile(join(paths.outboxDir, `${name}.tmp`), JSON.stringify(f));
    await rename(join(paths.outboxDir, `${name}.tmp`), join(paths.outboxDir, name));
  };
  const release = () => { const g = gates.shift(); g?.(); return g !== undefined; };
  return { dir, paths, seen, make, put, release, unhold: () => { hold = false; gates.splice(0).forEach((g) => g()); } };
}

describe("courier: sending", () => {
  test("start() sends what a previous helper left, then deletes it; no x-cc-role on any upload", async () => {
    const r = await courierRig();
    const t = Date.now();
    await r.put(frame("A", "update", 0, t));
    await r.put(frame("B", "done", 0, t + 1));
    await r.courier.start();
    await r.courier.idle();
    // Both are STARTED in the same pass (important first — planOutbox's order, unit-tested above); the
    // order their requests reach the relay is not a guarantee across sessions, so it is not asserted.
    expect(r.seen.map((s) => `${s.body.sessionId}/${s.body.op}`).sort()).toEqual(["A/update", "B/done"]);
    for (const s of r.seen) expect(Object.keys(s.headers).map((k) => k.toLowerCase())).not.toContain("x-cc-role");
    expect(await r.list()).toEqual([]);
  });

  test("one frame per session at a time, in ts order; owns()/pending() while it works", async () => {
    const r = await courierRig();
    const gates: (() => void)[] = [];
    r.setAnswer(() => new Promise((resolve) => gates.push(() => resolve(new Response("{}")))));
    const t = Date.now();
    await r.put(frame("A", "start", 0, t));
    await r.put(frame("A", "done", 0, t + 1));
    await r.courier.scan();
    await Bun.sleep(20);
    expect(r.seen.map((s) => s.body.op)).toEqual(["start"]);
    expect(r.courier.owns("A")).toBe(true);
    expect(r.courier.owns("Z")).toBe(false);
    expect(r.courier.pending()).toBe(2);
    gates.shift()!();
    await Bun.sleep(20);
    expect(r.seen.map((s) => s.body.op)).toEqual(["start", "done"]);
    gates.shift()!();
    await r.courier.idle();
    expect(r.courier.owns("A")).toBe(false);
    expect(r.courier.pending()).toBe(0);
  });

  test("rule 5 with real timing: a second important frame does not start while the first is on its way", async () => {
    const r = await courierRig({ watch: true });
    const gate: (() => void)[] = [];
    r.setAnswer(() => new Promise((resolve) => gate.push(() => resolve(new Response("{}")))));
    await r.courier.start();
    const t = Date.now();
    await r.put(frame("A", "update", 1, t));
    for (let i = 0; i < 100 && r.seen.length === 0; i++) await Bun.sleep(10);
    await r.put(frame("A", "update", 1, t + 1));
    await r.put(frame("A", "done", 0, t + 2));
    await Bun.sleep(300); // plenty of fs.watch wake-ups
    expect(r.seen.map((x) => x.body.ts)).toEqual([t]);
    gate.shift()!();
    for (let i = 0; i < 100 && r.seen.length < 2; i++) await Bun.sleep(10);
    await Bun.sleep(100);
    expect(r.seen.map((x) => x.body.ts)).toEqual([t, t + 1]);
    gate.shift()!();
    for (let i = 0; i < 100 && r.seen.length < 3; i++) await Bun.sleep(10);
    gate.shift()!();
    await r.courier.idle();
    expect(r.seen.map((x) => x.body.ts)).toEqual([t, t + 1, t + 2]);
  });

  test("fs.watch: a new file is uploaded without any explicit scan", async () => {
    const r = await courierRig({ watch: true });
    await r.courier.start();
    // macOS starts an FSEvents stream asynchronously; an event in its first instants can be missed (the
    // real watcher is created once at daemon start, long before any frame, and the 5 s sweep backs it up).
    await Bun.sleep(150);
    const writtenAt = Date.now();
    await r.put(frame("A", "update", 1, writtenAt), writtenAt);
    for (let i = 0; i < 100 && r.seen.length === 0; i++) await Bun.sleep(10);
    expect(r.seen).toHaveLength(1);
    expect(r.seen[0]!.at - writtenAt).toBeLessThan(500);
  });

  test("after stop() nothing new is sent", async () => {
    const r = await courierRig();
    r.courier.stop();
    await r.put(frame("A", "update", 1, Date.now()));
    await r.courier.scan();
    await r.courier.idle();
    expect(r.seen).toEqual([]);
  });
});

describe("courier: failures go to the existing nets", () => {
  test("a failed update becomes updatePending and the file is gone (no second retry system)", async () => {
    const r = await courierRig();
    r.setAnswer(async () => new Response("{}", { status: 503 }));
    const f = frame("A", "update", 0, Date.now());
    await r.writeRecord("A", { op: "update", lastEvent: "working", blob: f.body.blob as string });
    await r.put(f);
    await r.courier.scan();
    await r.courier.idle();
    expect(await r.list()).toEqual([]);
    expect((await r.readRecord("A")).updatePending).toBe(true);
  });

  test("an expired or wrong-pairing frame is deleted unsent and handed to the debt check", async () => {
    const r = await courierRig();
    const expired = frame("A", "update", 1, Date.now() - OUTBOX_EXPIRE_MS - 5000);
    await r.writeRecord("A", { op: "update", lastEvent: "needsAttention", blob: expired.body.blob as string });
    await r.put(expired, expired.writtenAt);
    const foreign = frame("B", "update", 0, Date.now(), { pairingId: "old" });
    await r.writeRecord("B", { op: "update", lastEvent: "working", blob: foreign.body.blob as string });
    await r.put(foreign);
    await r.courier.scan();
    await r.courier.idle();
    expect(r.seen).toEqual([]);
    expect(await r.list()).toEqual([]);
    expect((await r.readRecord("A")).updatePending).toBe(true);
    expect((await r.readRecord("B")).updatePending).toBe(true);
  });

  test("a merged-away frame is never marked owed (records can be written out of ts order)", async () => {
    const r = await courierRig();
    const t = Date.now();
    const older = frame("A", "update", 0, t);
    const newer = frame("A", "update", 0, t + 1);
    // Parallel hooks: the NEWER hook wrote the record first, the older one last — the record holds `older`.
    await r.writeRecord("A", { op: "update", lastEvent: "working", blob: older.body.blob as string });
    const gate: (() => void)[] = [];
    r.setAnswer(() => new Promise((resolve) => gate.push(() => resolve(new Response("{}")))));
    await r.put(older);
    await r.put(newer);
    await r.courier.scan();
    await Bun.sleep(20);
    gate.splice(0).forEach((g) => g());
    await r.courier.idle();
    expect(r.seen.map((x) => x.body.ts)).toEqual([t + 1]);
    expect((await r.readRecord("A")).updatePending).toBeUndefined();
  });

  test("a failed end is HELD and retried on the back-off clock; delivered → deleted", async () => {
    const r = await courierRig({ retry: { allowed: false }, heldRetryGapMs: 50 });
    r.setAnswer(async () => { const e = new Error("t"); e.name = "TimeoutError"; throw e; });
    await r.put(frame("A", "end", 0, Date.now()));
    await r.courier.scan();
    await r.courier.idle();
    const [held] = await r.list();
    expect(held).toMatch(/\.held\.json$/);
    // A first try is not a retry — the shared back-off (every session's resends) is not raised by it.
    expect(r.retries).toEqual([]);
    expect(r.courier.owns("A")).toBe(false); // the session file is gone; the nets have nothing to defer
    expect(r.courier.pending()).toBe(1); // …but the watchdog must not idle-exit with it
    await r.courier.scan();
    await r.courier.idle();
    expect(r.seen).toHaveLength(1); // back-off says not yet
    r.retry.allowed = true;
    await Bun.sleep(60); // past the per-end gap
    await r.courier.scan(); // a real retry that fails DOES count
    await r.courier.idle();
    expect(r.seen).toHaveLength(2);
    expect(r.retries).toEqual([false]);
    r.setAnswer(async () => new Response("{}"));
    await Bun.sleep(60);
    await r.courier.scan();
    await r.courier.idle();
    expect(r.seen).toHaveLength(3);
    expect(r.retries).toEqual([false, true]);
    expect(await r.list()).toEqual([]);
  });

  test("a held end is not retried again before the gap, and any courier success clears the back-off", async () => {
    const r = await courierRig({ heldRetryGapMs: 60_000 });
    r.setAnswer(async () => new Response("{}", { status: 503 }));
    await r.put(frame("A", "end", 0, Date.now()));
    await r.courier.scan();
    await r.courier.idle();
    await r.courier.scan(); // the scan the failure itself schedules, and one more: no hot loop
    await r.courier.idle();
    expect(r.seen).toHaveLength(1);
    expect(r.courier.pending()).toBe(1);
    r.setAnswer(async () => new Response("{}"));
    await r.put(frame("B", "update", 1, Date.now()));
    await r.courier.scan();
    await r.courier.idle();
    expect(r.retries).toEqual([true]); // B's delivery proves the network is back
  });

  test("a non-retryable end failure (e.g. 401) is not held", async () => {
    const r = await courierRig();
    r.setAnswer(async () => new Response("{}", { status: 401 }));
    await r.put(frame("A", "end", 0, Date.now()));
    await r.courier.scan();
    await r.courier.idle();
    expect(await r.list()).toEqual([]);
  });

  test("a gone teardown deletes every frame", async () => {
    const r = await courierRig();
    await writeFile(r.paths.goneStrikes, JSON.stringify({ pairingId: PAIR, n: 1 })); // one strike for this pairing already
    r.setAnswer(async () => new Response("{}", { status: 404 }));
    const t = Date.now();
    await r.put(frame("A", "update", 1, t));
    await r.put(frame("A", "done", 0, t + 1));
    await r.put(frame("B", "end", 0, t + 2), t + 2, true);
    await r.courier.scan();
    await r.courier.idle();
    expect(await r.list()).toEqual([]);
  });
});

describe("courier: reading the pairing", () => {
  test("unpaired: every frame deleted, nothing sent", async () => {
    const r = await courierRig();
    await rm(r.paths.config);
    await r.put(frame("A", "done", 0, Date.now()));
    await r.courier.scan();
    await r.courier.idle();
    expect(r.seen).toEqual([]);
    expect(await r.list()).toEqual([]);
  });

  test("an unparsable config.json is not 'unpaired': nothing is deleted, and it is sent once readable", async () => {
    const r = await courierRig();
    const good = await readFile(r.paths.config, "utf8");
    await writeFile(r.paths.config, "{half-written");
    await r.put(frame("A", "update", 1, Date.now()));
    await r.courier.scan();
    await r.courier.idle();
    expect(r.seen).toEqual([]);
    expect(await r.list()).toHaveLength(1);
    await writeFile(r.paths.config, good);
    await r.courier.scan();
    await r.courier.idle();
    expect(r.seen).toHaveLength(1);
  });
});

describe("courier: folder errors and leftovers", () => {
  test("a folder the courier can no longer read does not leave it owning sessions forever", async () => {
    const r = await courierRig();
    const gate: (() => void)[] = [];
    r.setAnswer(() => new Promise((resolve) => gate.push(() => resolve(new Response("{}")))));
    const t = Date.now();
    await r.put(frame("A", "update", 1, t));
    await r.put(frame("A", "done", 0, t + 1));
    await r.courier.scan();
    await Bun.sleep(20);
    expect(r.courier.owns("A")).toBe(true);
    await chmod(r.paths.outboxDir, 0o000);
    try {
      await r.courier.scan();
      gate.splice(0).forEach((g) => g());
      await r.courier.idle();
      expect(r.courier.owns("A")).toBe(false);
      expect(r.courier.pending()).toBe(0);
    } finally {
      await chmod(r.paths.outboxDir, 0o700);
    }
  });

  test("temp files: young ones ignored, old ones cleaned; foreign names and unknown formats left alone", async () => {
    const r = await courierRig();
    const t = Date.now();
    await writeFile(join(r.paths.outboxDir, `${t}-1-0.json.1.tmp`), "{");
    await writeFile(join(r.paths.outboxDir, `${t - 120_000}-1-1.json.1.tmp`), "{");
    await writeFile(join(r.paths.outboxDir, "README"), "not ours");
    await writeFile(join(r.paths.outboxDir, `${t}-1-2.json`), JSON.stringify({ ...frame("A", "update", 0, t), v: 2 }));
    await r.courier.scan();
    await r.courier.idle();
    expect((await r.list()).sort()).toEqual([`${t}-1-0.json.1.tmp`, `${t}-1-2.json`, "README"].sort());
    expect(r.seen).toEqual([]);
  });
});

describe("courier: malformed frames", () => {
  test("oversized, an extra body key, a bad version: dropped in the first scan, never sent, never held — traced once", async () => {
    const r = await courierRig();
    const t = Date.now();
    const names = [
      await r.put({ ...frame("A", "update", 1, t), body: { ...frame("A", "update", 1, t).body, pad: "x".repeat(70_000) } }),
      await r.put({ ...frame("B", "update", 1, t), body: { ...frame("B", "update", 1, t).body, secret: "s" } }),
      await r.put({ ...frame("C", "end", 0, t), version: "2.5.4\nx-cc-role: watchdog" }),
    ];
    await r.put(frame("D", "update", 1, t));
    const sent: string[] = [];
    const strict = createCourier({
      dir: r.dir, watch: false, trace: (e) => { r.traces.push(e as Record<string, unknown>); }, heldRetryGapMs: 0,
      fetch: (async (_u: string, init: RequestInit) => {
        // Like real fetch: an illegal header value throws before anything is sent — which made a
        // bad-version END a retryable failure, held and retried for an hour.
        new Headers(init.headers as Record<string, string>);
        sent.push((JSON.parse(init.body as string) as { sessionId: string }).sessionId);
        return new Response("{}");
      }) as unknown as typeof fetch,
    });
    couriers.push(strict);
    await strict.scan();
    await strict.idle();
    expect(sent).toEqual(["D"]);
    expect(await r.list()).toEqual([]); // the three malformed ones deleted, none held; the good one sent
    expect(names.every((n) => !n.includes(".held"))).toBe(true);
    expect(r.traces.filter((e) => e.event === "outbox-malformed")).toHaveLength(1);
    strict.stop();
    await strict.idle();
    expect(r.traces.find((e) => e.event === "outbox-stats")).toMatchObject({ dropped: { malformed: 3 }, sent: 1 });
  });
});

describe("courier: outbox-stats", () => {
  test("outbox-stats: counts, waits, uploads and the hooks' fallbacks, once per window", async () => {
    const r = await courierRig();
    await writeFile(r.paths.fallbacks, "no-helper\nstuck\nno-helper\n");
    const t = Date.now();
    await r.put(frame("A", "update", 0, t));
    await r.put(frame("A", "update", 0, t + 1));
    await r.put(frame("B", "done", 0, t + 2));
    await r.courier.scan();
    await r.courier.idle();
    r.courier.stop();
    await r.courier.idle();
    const stats = r.traces.filter((e) => e.event === "outbox-stats");
    expect(stats).toHaveLength(1);
    expect(stats[0]).toMatchObject({ written: 3, sent: 2, merged: 1, failed: 0, fallbacks: { "no-helper": 2, stuck: 1 } });
    expect(typeof stats[0]!.waitP50).toBe("number");
    expect(typeof stats[0]!.uploadP90).toBe("number");
    await expect(readFile(r.paths.fallbacks, "utf8")).rejects.toThrow();
  });

  test("the fallback log is read never through a link, capped, and only known reasons are counted (nothing verbatim)", async () => {
    const r = await courierRig();
    const secret = join(r.dir, "..", `${r.dir.split("/").at(-1)}-secret`);
    dirs.push(secret);
    await writeFile(secret, "switch\nroot:*:0:0:secret\n");
    // A dead reader's claim file that is really a link to someone else's file: adopted, never followed.
    await symlink(secret, `${r.paths.fallbacks}.999999.reading.0`);
    // The live log: known reasons, junk, and far more than the cap.
    await writeFile(r.paths.fallbacks, `stuck\nnot-a-reason\n${"full\n".repeat(10_000)}`);
    await r.courier.scan();
    r.courier.stop();
    await r.courier.idle();
    const stats = r.traces.filter((e) => e.event === "outbox-stats");
    expect(stats).toHaveLength(1);
    const fallbacks = stats[0]!.fallbacks as Record<string, number>;
    expect(Object.keys(fallbacks).sort()).toEqual(["full", "stuck"]);
    expect(fallbacks.stuck).toBe(1);
    expect(fallbacks.full).toBeLessThanOrEqual(Math.ceil(FALLBACK_LOG_MAX_BYTES / 5));
    expect(JSON.stringify(r.traces)).not.toContain("secret");
    expect(await readFile(secret, "utf8")).toBe("switch\nroot:*:0:0:secret\n"); // untouched
    expect((await readdir(r.dir)).filter((n) => n.includes("reading"))).toEqual([]);
  });

  test("no traffic → no stats line", async () => {
    const r = await courierRig();
    await r.courier.scan();
    r.courier.stop();
    await r.courier.idle();
    expect(r.traces.filter((e) => e.event === "outbox-stats")).toEqual([]);
  });
});

describe("courier: exit drain", () => {
  test("drainForExit sends what is on disk and resolves only once every upload has finished", async () => {
    const r = await courierRig({ watch: true });
    const gates: (() => void)[] = [];
    r.setAnswer(() => new Promise((resolve) => gates.push(() => resolve(new Response("{}")))));
    await r.courier.start();
    await r.put(frame("A", "done", 0, Date.now()));
    let drained = false;
    const draining = r.courier.drainForExit().then(() => { drained = true; });
    for (let i = 0; i < 100 && gates.length === 0; i++) await Bun.sleep(5);
    expect(drained).toBe(false); // the upload is still on its way
    gates.shift()!();
    await draining;
    expect(r.seen).toHaveLength(1);
    expect(await r.list()).toEqual([]);
  });

  test("around an idle exit: a frame written while the old courier drains is delivered exactly once", async () => {
    const p = await twoCouriers();
    p.unhold();
    const old = p.make("old");
    await old.start();
    const draining = old.drainForExit();
    const successor = p.make("new");
    await successor.start();
    const t = Date.now();
    await p.put(frame("A", "update", 1, t));
    await Bun.sleep(30);
    await p.put(frame("A", "done", 0, t + 1));
    await draining;
    await successor.scan();
    await Promise.all([old.idle(), successor.idle()]);
    for (let i = 0; i < 50 && p.seen.length < 2; i++) { await successor.scan(); await successor.idle(); await Bun.sleep(10); }
    expect(p.seen.map((x) => x.ts)).toEqual([t, t + 1]);
  });
});

describe("courier: session locks", () => {
  test("no file is sent twice, and rule 5 holds ACROSS the two couriers", async () => {
    const p = await twoCouriers();
    const t = Date.now();
    await p.put(frame("A", "update", 1, t));
    await p.put(frame("A", "done", 0, t + 1));
    const a = p.make("old", false), b = p.make("new", false);
    await Promise.all([a.scan(), b.scan()]);
    await Bun.sleep(50);
    await Promise.all([a.scan(), b.scan()]);
    await Bun.sleep(50);
    expect(p.seen.map((x) => x.ts)).toEqual([t]); // one courier took the session; the other stood off
    expect(a.owns("A") && b.owns("A")).toBe(true); // …and both know the session is busy (the nets wait)
    p.release();
    for (let i = 0; i < 50 && p.seen.length < 2; i++) { await Promise.all([a.scan(), b.scan()]); await Bun.sleep(20); }
    expect(p.seen.map((x) => x.ts)).toEqual([t, t + 1]);
    p.unhold();
    await Promise.all([a.idle(), b.idle()]);
    await Promise.all([a.scan(), b.scan()]);
    await Promise.all([a.idle(), b.idle()]);
    expect(p.seen.map((x) => x.ts)).toEqual([t, t + 1]); // never a duplicate
    expect((await readdir(p.paths.outboxDir)).filter((n) => n.endsWith(".json"))).toEqual([]);
  });

  test("a session lock left by a dead courier is recovered", async () => {
    const p = await twoCouriers();
    p.unhold();
    const t = Date.now();
    await p.put(frame("A", "update", 1, t));
    const c = p.make("new", false);
    await c.start(); // creates the lock folder on first use
    await c.idle();
    expect(p.seen).toHaveLength(1);
    // Now a stale lock (dead pid) on another session: it must not block it.
    await mkdir(join(p.dir, "outbox-locks"), { recursive: true });
    await writeFile(sessionLockPath(join(p.dir, "outbox-locks"), "B"), "999999 dead-token");
    await p.put(frame("B", "done", 0, t + 5));
    await c.scan();
    await c.idle();
    expect(p.seen.map((x) => x.ts)).toEqual([t, t + 5]);
  });

  test("a needs-you planned while the plain frame before it is still taking the lock goes at once", async () => {
    const r = await courierRig();
    const gates: (() => void)[] = [];
    r.setAnswer(() => new Promise((resolve) => gates.push(() => resolve(new Response("{}")))));
    const t = Date.now();
    await r.put(frame("A", "update", 0, t));
    // The needs-you is staged under a name the courier ignores, then renamed in WITHOUT an await right
    // after the plan that started the plain frame — while that send is still taking its lock.
    const needsYou = `${t + 1}-${process.pid}-99.json`;
    await writeFile(join(r.paths.outboxDir, `${needsYou}.1.tmp`), JSON.stringify(frame("A", "update", 1, t + 1)));
    await r.courier.scan();
    renameSync(join(r.paths.outboxDir, `${needsYou}.1.tmp`), join(r.paths.outboxDir, needsYou));
    await r.courier.scan();
    for (let i = 0; i < 100 && r.seen.length < 2; i++) await Bun.sleep(5);
    expect(r.seen.map((x) => x.body.ts).sort()).toEqual([t, t + 1]);
    gates.splice(0).forEach((g) => g());
    await r.courier.idle();
  });

  test("a lock folder that cannot be written: frames still go out, unlocked, instead of standing off until they expire", async () => {
    const r = await courierRig();
    await mkdir(join(r.dir, "outbox-locks"), { recursive: true });
    await chmod(join(r.dir, "outbox-locks"), 0o500);
    try {
      await r.put(frame("A", "update", 1, Date.now()));
      await r.courier.scan();
      await r.courier.idle();
      expect(r.seen).toHaveLength(1);
      expect(await r.list()).toEqual([]);
      expect(r.traces.filter((t) => t.event === "outbox-lock-unavailable")).toHaveLength(1);
    } finally {
      await chmod(join(r.dir, "outbox-locks"), 0o700);
    }
  });

  test("a scan clears the lock a crashed courier left, and its temp files once old", async () => {
    const r = await courierRig();
    const lockDir = join(r.dir, "outbox-locks");
    await mkdir(lockDir, { recursive: true });
    await writeFile(sessionLockPath(lockDir, "gone"), "999999 dead-token");
    const temp = `${sessionLockPath(lockDir, "gone")}.999999.${"f".repeat(16)}.tmp`;
    await writeFile(temp, "999999 t");
    const then = new Date(Date.now() - 120_000);
    await utimes(temp, then, then);
    await r.courier.scan();
    await r.courier.idle();
    expect(await readdir(lockDir)).toEqual([]);
  });
});

describe("courier: a state dir this user does not own", () => {
  /** The rig with one waiting frame and a fallback line, then the state dir made untrusted by `spoil`. */
  async function spoiled(spoil: (r: Awaited<ReturnType<typeof courierRig>>) => Promise<Courier>) {
    const r = await courierRig();
    const name = await r.put(frame("A", "update", 1, Date.now()));
    await writeFile(r.paths.fallbacks, "stuck\n");
    const courier = await spoil(r);
    couriers.push(courier);
    await courier.start();
    await courier.scan();
    await courier.dropAll();
    courier.stop();
    await courier.idle();
    return { r, name, courier };
  }
  const traced: Record<string, unknown>[] = [];
  const quiet = (dir: string, extra: Record<string, unknown> = {}) => createCourier({
    dir, watch: false, trace: (e) => { traced.push(e as Record<string, unknown>); },
    fetch: (async () => { throw new Error("must not send"); }) as unknown as typeof fetch, ...extra,
  });

  test("owned by another user: nothing read, sent, deleted or created — traced once", async () => {
    traced.length = 0;
    const { r, name, courier } = await spoiled(async (r) => quiet(r.dir, { uid: (process.getuid?.() ?? 0) + 1 }));
    expect(await r.list()).toEqual([name]); // still waiting for the owner's own helper
    expect(await readFile(r.paths.fallbacks, "utf8")).toBe("stuck\n"); // not drained
    expect(await readdir(r.dir)).not.toContain("outbox-locks");
    expect(courier.pending()).toBe(0);
    expect(courier.owns("A")).toBe(false);
    expect(traced.filter((e) => e.event === "outbox-untrusted")).toEqual([{ event: "outbox-untrusted", problem: "state:owner" }]);
    expect(traced.filter((e) => e.event === "outbox-stats")).toEqual([]);
  });

  test("reached through a link (state dir, or the outbox folder): the courier stands down", async () => {
    traced.length = 0;
    const { r: viaLink, name } = await spoiled(async (r) => {
      const link = `${r.dir}-link`;
      dirs.push(link);
      await symlink(r.dir, link);
      return quiet(link);
    });
    expect(await viaLink.list()).toEqual([name]);
    traced.length = 0;
    const { r: outboxLinked } = await spoiled(async (r) => {
      const real = `${r.dir}-real-outbox`;
      dirs.push(real);
      await rename(r.paths.outboxDir, real);
      await symlink(real, r.paths.outboxDir);
      return quiet(r.dir);
    });
    expect((await readdir(`${outboxLinked.dir}-real-outbox`))).toHaveLength(1);
    expect(traced.find((e) => e.event === "outbox-untrusted")).toEqual({ event: "outbox-untrusted", problem: "outbox:link" });
  });

  test("the uid seam is inert by default: our own dir is drained as always", async () => {
    const r = await courierRig();
    await r.put(frame("A", "update", 1, Date.now()));
    await r.courier.scan();
    await r.courier.idle();
    expect(r.seen).toHaveLength(1);
    expect(r.traces.filter((e) => e.event === "outbox-untrusted")).toEqual([]);
  });
});

// ---- the watchdog's debt nets stand down while the courier owns a session ------------------------

describe("watchdog gating: correctPendingDone / correctPendingUpdate vs the courier", () => {
  const noHold = { readDecisionHoldFn: async () => null };

  test("correctPendingDone: 'pending' and no send while the courier owns the session; resumes after", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-gate-"));
    dirs.push(dir);
    const path = join(dir, "S.json");
    const record: SessionRecord = {
      pid: 1, machine: "m", label: "l", ts: Date.now() - 60_000, lastEvent: "done", sentDone: true, op: "done", prio: 0,
      donePending: true, pairingId: PAIR,
    } as SessionRecord;
    await writeFile(path, JSON.stringify(record));
    const posts: object[] = [];
    let owns = true;
    const deps = {
      ...noHold, courierOwns: () => owns, trace: () => {},
      post: async (body: object) => { posts.push(body); return "delivered" as const; },
    };
    expect(await correctPendingDone(CONFIG, path, "S", record, Date.now(), deps)).toBe("pending");
    expect(posts).toEqual([]);
    owns = false;
    expect(await correctPendingDone(CONFIG, path, "S", record, Date.now(), deps)).toBe("corrected");
    expect(posts).toHaveLength(1);
  });

  test("correctPendingUpdate: nothing sent while the courier owns the session; resumes after", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-gate-"));
    dirs.push(dir);
    const path = join(dir, "S.json");
    const record = {
      pid: 1, machine: "m", label: "l", ts: Date.now(), lastEvent: "working", op: "update", prio: 0,
      blob: "b", pairingId: PAIR, updatePending: true,
    } as SessionRecord;
    await writeFile(path, JSON.stringify(record));
    const posts: object[] = [];
    let owns = true;
    const deps = {
      ...noHold, courierOwns: () => owns, trace: () => {},
      post: async (body: object) => { posts.push(body); return "delivered" as const; },
    };
    expect(await correctPendingUpdate(CONFIG, path, "S", record, Date.now(), deps)).toBe("uncorrected");
    expect(posts).toEqual([]);
    owns = false;
    expect(await correctPendingUpdate(CONFIG, path, "S", record, Date.now(), deps)).toBe("corrected");
    expect(posts).toHaveLength(1);
  });
});
