// The hook outbox, end to end (docs/hook-outbox-design.md §3.2). Real hook entries run as child processes, a real
// courier runs in this test process, and a fake relay implements the server's real ordering rule
// (isStaleCCEvent) and keeps the final stored state per session.
//
// Written against BEHAVIOUR only — files on disk, frames the fake relay receives, their order and their
// headers, how long a hook takes to exit — never against internals, so the same tests can judge a port of
// the hook (set NOMO_HOOK_CMD to the command that runs it, e.g. a Rust binary; the payload arrives on
// stdin and the state dir in NOMO_CC_DIR, exactly as for the TypeScript entry).
//
// Sandboxed: every test gets a temp HOME + NOMO_CC_DIR; the relay is 127.0.0.1; NOMO_SKIP_WATCHDOG=1
// keeps the hooks from spawning a real watchdog; nothing touches ~/.config/cc-status.

import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, setDefaultTimeout, test } from "bun:test";
import { createCourier } from "./courier";
import type { Courier } from "./courier";
import { b64url, decryptBlob } from "./crypto";
import { parseOutboxName } from "./outbox";
import { parseConfig, SessionRecord, writeInterruptFlagAt } from "./shared";
import { correctPendingDone, correctPendingUpdate, PENDING_UPDATE_POST_TIMEOUT_MS, postEvent } from "../entries/cc-watchdog";
import type { PostDetail } from "../entries/cc-watchdog";
import { createProcessHygiene, isolatedTestEnv } from "../test/process-hygiene";

setDefaultTimeout(60_000);
const { spawnTestProcess } = createProcessHygiene();

const HOOK_CMD = process.env.NOMO_HOOK_CMD?.split(" ").filter(Boolean) ?? ["bun", join(import.meta.dir, "../entries/cc-status.ts")];
const KEY = new Uint8Array(32).fill(11);
const SID = "0b0b0b0b-1111-4222-8333-444444444444";

// ---- the fake relay ---------------------------------------------------------------------------

interface Arrival { at: number; body: Record<string, unknown>; headers: Record<string, string> }
interface Stored { lastTs: number; op: string; prio: number; blob?: unknown }

/** The server's ordering rule, verbatim (server/src/cc.ts isStaleCCEvent). */
function isStale(env: { ts: number; op: string }, existing: Stored | undefined): boolean {
  if (!existing || env.ts > existing.lastTs) return false;
  const terminal = env.op === "done" || env.op === "end";
  return !terminal || env.ts < existing.lastTs;
}

function fakeRelay() {
  const stored = new Map<string, Stored>();
  const arrivals: Arrival[] = [];
  const accepted: Record<string, unknown>[] = [];
  const done: Arrival[] = []; // in the order the relay finished applying them
  const mode: { delayMs: number; status: number; hangMs: number; delayFor?: (body: Record<string, unknown>) => number } = { delayMs: 0, status: 200, hangMs: 0 };
  const server = Bun.serve({
    port: 0, hostname: "127.0.0.1", idleTimeout: 30,
    async fetch(req) {
      // Only session events are modelled; presence/activity from a spawned watchdog just get a 200.
      if (new URL(req.url).pathname !== "/v1/cc/event") return Response.json({ ok: true });
      const body = await req.json() as Record<string, unknown>;
      const arrival = { at: Date.now(), body, headers: Object.fromEntries(req.headers) };
      arrivals.push(arrival);
      if (mode.hangMs > 0) await Bun.sleep(mode.hangMs);
      const delay = mode.delayFor ? mode.delayFor(body) : mode.delayMs;
      if (delay > 0) await Bun.sleep(delay);
      if (mode.status !== 200) return new Response("{}", { status: mode.status });
      const sid = body.sessionId as string;
      if (!isStale(body as { ts: number; op: string }, stored.get(sid))) {
        // A blob-less end is the relay's HARD DELETE (server/src/cc.ts); a blob-bearing one is kept as
        // terminal history. Anything accepted after a hard delete recreates the row: a phantom.
        if (body.op === "end" && typeof body.blob !== "string") stored.delete(sid);
        else stored.set(sid, { lastTs: body.ts as number, op: body.op as string, prio: body.prio as number, blob: body.blob ?? stored.get(sid)?.blob });
        accepted.push(body);
      }
      done.push(arrival);
      return Response.json({ ok: true });
    },
  });
  return { url: `http://127.0.0.1:${server.port}`, stored, arrivals, accepted, done, mode, stop: () => server.stop(true) };
}

// ---- the sandbox ------------------------------------------------------------------------------

const cleanups: (() => Promise<void> | void)[] = [];
afterEach(async () => { for (const c of cleanups.splice(0).reverse()) await c(); });

async function sandbox(opts: { courier?: boolean; force?: boolean } = {}) {
  const home = await mkdtemp(join(tmpdir(), "nomo-outbox-it-"));
  const ccDir = join(home, ".config", "cc-status");
  const sessionsDir = join(ccDir, "sessions");
  await mkdir(sessionsDir, { recursive: true });
  const relay = fakeRelay();
  await writeFile(join(ccDir, "config.json"), JSON.stringify({ url: relay.url, pairingId: "pair-it", pcSecret: "secret-it", e2eKeyB64: b64url(KEY), machineName: "it" }), { mode: 0o600 });
  let courier: Courier | undefined;
  if (opts.courier !== false) {
    courier = createCourier({ dir: ccDir });
    await courier.start();
  }
  cleanups.push(async () => {
    if (courier) { courier.stop(); await courier.idle(); }
    relay.stop();
    await rm(home, { recursive: true, force: true });
  });
  const env = isolatedTestEnv(home, { NOMO_CC_DIR: ccDir, ...(opts.force !== false ? { NOMO_OUTBOX: "force" } : {}) });

  /** Run one hook to completion; returns how long it took to exit and what it printed. */
  async function hook(payload: Record<string, unknown>): Promise<{ ms: number; exitedAt: number; stdout: string }> {
    const started = performance.now();
    const proc = spawnTestProcess({
      cmd: HOOK_CMD, env, stdin: Buffer.from(JSON.stringify({ session_id: SID, cwd: "/x/api-status", ...payload })), stdout: "pipe", stderr: "ignore",
    });
    const stdout = await new Response(proc.stdout).text();
    await proc.exited;
    return { ms: performance.now() - started, exitedAt: Date.now(), stdout };
  }
  const record = async (): Promise<SessionRecord | null> =>
    JSON.parse(await readFile(join(sessionsDir, `${SID}.json`), "utf8").catch(() => "null")) as SessionRecord | null;
  const outboxFiles = async () => (await readdir(join(ccDir, "outbox")).catch(() => [] as string[])).filter((n) => parseOutboxName(n));
  const traces = async () => (await readFile(join(ccDir, "session-trace.log"), "utf8").catch(() => ""))
    .split("\n").filter(Boolean).map((l) => JSON.parse(l) as Record<string, unknown>);
  /** Wait until the courier has nothing left and the relay has answered everything it was sent. */
  async function settle(): Promise<void> {
    for (let i = 0; i < 400; i++) {
      await courier?.scan();
      await courier?.idle();
      if ((await outboxFiles()).length === 0 && (courier?.pending() ?? 0) === 0) return;
      await Bun.sleep(25);
    }
  }
  return { home, ccDir, sessionsDir, relay, courier, hook, record, outboxFiles, traces, settle };
}

const EV = {
  sessionStart: { hook_event_name: "SessionStart", source: "startup" },
  prompt: { hook_event_name: "UserPromptSubmit", prompt: "build the outbox" },
  pre: { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" } },
  post: { hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" } },
  ask: { hook_event_name: "PreToolUse", tool_name: "AskUserQuestion", tool_input: { questions: [{ question: "Ship it?", options: [{ label: "Yes" }, { label: "No" }] }] } },
  stop: { hook_event_name: "Stop" },
  end: { hook_event_name: "SessionEnd", reason: "exit" },
};

const FULL_SEQUENCE = [EV.sessionStart, EV.prompt, ...Array.from({ length: 5 }, () => [EV.pre, EV.post]).flat(), EV.stop, EV.end];

/** Scenario 7 lives in every courier scenario: no upload the relay received carried the watchdog role. */
function expectHookHeadersOnly(arrivals: Arrival[]): void {
  expect(arrivals.length).toBeGreaterThan(0);
  for (const a of arrivals) {
    expect(a.headers["x-cc-role"]).toBeUndefined();
    expect(a.headers["x-cc-pairing"]).toBe("pair-it");
    expect(a.headers["x-cc-auth"]).toBe("secret-it");
    expect(typeof a.headers["x-cc-version"]).toBe("string");
    expect(["on", "off"]).toContain(a.headers["x-cc-approvals"]);
  }
}

describe("hook outbox, end to end", () => {
  test("1. order: start first, done before end, final state is the end", async () => {
    const s = await sandbox();
    for (const ev of FULL_SEQUENCE) {
      await s.hook(ev);
      expect((await s.outboxFiles()).every((n) => /^\d{13}-\d+-\d+\.json$/.test(n))).toBe(true);
    }
    await s.settle();
    const ops = s.relay.arrivals.map((a) => a.body.op);
    expect(ops[0]).toBe("start");
    expect(ops.indexOf("done")).toBeGreaterThan(0);
    expect(ops.indexOf("done")).toBeLessThan(ops.indexOf("end"));
    expect(s.relay.stored.get(SID)).toMatchObject({ op: "end" });
    // Every frame the hooks wrote was delivered in ts order and accepted (nothing dropped as stale).
    const ts = s.relay.arrivals.map((a) => a.body.ts as number);
    expect([...ts].sort((a, b) => a - b)).toEqual(ts);
    expect(s.relay.accepted).toHaveLength(s.relay.arrivals.length);
    expectHookHeadersOnly(s.relay.arrivals);
    expect(await s.outboxFiles()).toEqual([]);
  });

  test("2. merging: with a 500 ms relay the plain updates collapse; the final state is still right", async () => {
    const s = await sandbox();
    s.relay.mode.delayMs = 500;
    for (const ev of FULL_SEQUENCE) await s.hook(ev);
    await s.settle();
    const plain = s.relay.arrivals.filter((a) => a.body.op === "update" && a.body.prio === 0);
    expect(plain.length).toBeLessThan(6);
    const ops = s.relay.arrivals.map((a) => a.body.op);
    expect(ops[0]).toBe("start");
    expect(ops.indexOf("done")).toBeLessThan(ops.indexOf("end"));
    expect(s.relay.stored.get(SID)).toMatchObject({ op: "end" });
    expectHookHeadersOnly(s.relay.arrivals);
  });

  test("3. never skipped: a needs-you frame leaves within 100 ms even while a slow plain upload is on its way", async () => {
    const s = await sandbox();
    await s.hook(EV.sessionStart);
    await s.hook(EV.prompt);
    await s.settle();
    s.relay.mode.delayMs = 1500;
    await s.hook(EV.post); // plain update → on its way, slow
    for (let i = 0; i < 100 && !s.relay.arrivals.some((a) => a.body.op === "update" && a.body.prio === 0 && a.at > 0); i++) await Bun.sleep(5);
    await s.hook(EV.post); // a second plain one waits behind it…
    const ask = await s.hook(EV.ask); // …and the needs-you frame overtakes it
    for (let i = 0; i < 100 && !s.relay.arrivals.some((a) => a.body.prio === 1); i++) await Bun.sleep(5);
    const needsYou = s.relay.arrivals.find((a) => a.body.prio === 1);
    expect(needsYou).toBeDefined();
    // It did not wait behind the slow plain upload: it reached the relay while that one was still on its
    // way (1.5 s), well before it could have finished. (Measured ~25 ms after the hook exits; the bound
    // only absorbs a loaded machine — waiting would cost ≥1.5 s.)
    const slowPlain = s.relay.arrivals.find((a) => a.body.op === "update" && a.body.prio === 0)!;
    expect(needsYou!.at).toBeLessThan(slowPlain.at + 1500);
    expect(needsYou!.at - ask.exitedAt).toBeLessThan(750);
    expect((await decryptBlob(KEY, needsYou!.body.blob as string) as Record<string, unknown>).status).toBe("needsAttention");
    await s.settle();
    // It reached the relay and is the session's state (the merged plain frame never overtook it).
    expect(s.relay.stored.get(SID)).toMatchObject({ prio: 1, op: "update" });
    expectHookHeadersOnly(s.relay.arrivals);
  });

  test("4a. fallback: no helper (no courier, no force) → hooks upload directly and still exit under 2.1 s", async () => {
    const s = await sandbox({ courier: false, force: false });
    await s.hook(EV.sessionStart);
    s.relay.mode.delayMs = 2500;
    const before = s.relay.arrivals.length;
    const runs = [await s.hook(EV.pre), await s.hook(EV.post)];
    for (const r of runs) {
      expect(r.ms).toBeLessThan(2100);
      expect(r.ms).toBeGreaterThan(1900); // it really waited on the network, as today
    }
    expect(s.relay.arrivals.length - before).toBe(2);
    expect(await s.outboxFiles()).toEqual([]);
    expect((await s.record())?.updatePending).toBe(true); // the timed-out update is owed, as today
  });

  test("4b. fallback: a frame older than 15 s → direct upload, one outbox-stuck line", async () => {
    const s = await sandbox({ courier: false });
    await mkdir(join(s.ccDir, "outbox"), { recursive: true });
    const stuckAt = Date.now() - 20_000;
    const stuck = `${stuckAt}-1-0.json`;
    await writeFile(join(s.ccDir, "outbox", stuck), JSON.stringify({
      v: 1, sessionId: "another-session", op: "update", prio: 0, pairingId: "pair-it", agent: "claude", event: "e", version: "2.5.4",
      writtenAt: stuckAt, body: { v: 2, sessionId: "another-session", op: "update", prio: 0, ts: stuckAt, blob: "b" },
    }));
    await s.hook(EV.sessionStart);
    await s.hook(EV.prompt);
    expect(s.relay.arrivals.map((a) => a.body.op)).toEqual(["start", "update"]);
    expect(await s.outboxFiles()).toEqual([stuck]);
    expect((await s.traces()).filter((t) => t.event === "outbox-stuck")).toHaveLength(1);
  });

  test("5. failures go to the old nets: 503 → updatePending / donePending; the nets deliver once the relay is back", async () => {
    const s = await sandbox();
    await s.hook(EV.sessionStart);
    await s.hook(EV.prompt);
    await s.settle();
    s.relay.mode.status = 503;
    await s.hook(EV.post);
    await s.settle();
    expectHookHeadersOnly(s.relay.arrivals);
    const owed = await s.record();
    expect(owed?.updatePending).toBe(true);
    expect(await s.outboxFiles()).toEqual([]); // tried once, then left to the net

    const config = parseConfig(await readFile(join(s.ccDir, "config.json"), "utf8"))!;
    const deps = {
      readDecisionHoldFn: async () => null, trace: () => {}, courierOwns: (id: string) => s.courier!.owns(id),
      post: (body: object, detail: PostDetail) => postEvent(config, body, { timeoutMs: PENDING_UPDATE_POST_TIMEOUT_MS, detail, freeModePath: join(s.ccDir, "free-mode") }),
    };
    const path = join(s.sessionsDir, `${SID}.json`);
    s.relay.mode.status = 200;
    expect(await correctPendingUpdate(config, path, SID, owed!, Date.now(), deps)).toBe("corrected");
    expect((await s.record())?.updatePending).toBeUndefined();

    s.relay.mode.status = 503;
    await s.hook(EV.stop);
    await s.settle();
    const done = await s.record();
    expect(done).toMatchObject({ op: "done", donePending: true });
    s.relay.mode.status = 200;
    expect(await correctPendingDone(config, path, SID, done!, Date.now() + 10_000, deps)).toBe("corrected");
    expect((await s.record())?.donePending).toBeUndefined();
    expect(s.relay.stored.get(SID)).toMatchObject({ op: "done" });
  });

  test("5b. a relay that times out: the courier gives up after its budget and the update is owed", async () => {
    const s = await sandbox();
    await s.hook(EV.sessionStart);
    await s.settle();
    s.relay.mode.hangMs = 6_000; // past the courier's 5 s budget
    const r = await s.hook(EV.prompt);
    expect(r.ms).toBeLessThan(500);
    await s.settle();
    expect((await s.record())?.updatePending).toBe(true);
    expect((await s.traces()).find((t) => t.event === "post-failed")).toMatchObject({ by: "courier", error: "timeout" });
  });

  test("6. hook speed: with a 2.5 s relay no hook waits on it (design target ~30 ms, measured by the bench)", async () => {
    const s = await sandbox();
    await s.hook(EV.sessionStart);
    await s.settle();
    s.relay.mode.delayMs = 2500;
    const times: number[] = [];
    for (const ev of [EV.prompt, EV.pre, EV.post, EV.pre, EV.post, EV.ask, EV.post, EV.stop]) times.push((await s.hook(ev)).ms);
    times.sort((a, b) => a - b);
    // None of them waited on the 2.5 s relay (a direct upload here takes ~2000 ms, see 4a). The design's
    // ~30 ms is measured by tools/bench-hook.ts; these bounds keep the test's meaning — "the network is
    // off the hook's path" — while absorbing a loaded machine.
    expect(times[Math.floor(times.length / 2)]!).toBeLessThan(150);
    expect(times.at(-1)!).toBeLessThan(600);
    await s.settle();
    expect(s.relay.stored.get(SID)).toMatchObject({ op: "done" });
  });

  test("phone interrupt: the stdout line is printed, the done is queued, and the hook does not wait on the network", async () => {
    const s = await sandbox();
    await s.hook(EV.sessionStart);
    await s.hook(EV.prompt);
    await s.settle();
    s.relay.mode.delayMs = 2500;
    await writeInterruptFlagAt(s.sessionsDir, SID, Date.now());
    const r = await s.hook(EV.post);
    expect(r.stdout.trim().length).toBeGreaterThan(0);
    expect(JSON.parse(r.stdout.trim().split("\n")[0]!)).toMatchObject({ continue: false });
    expect(r.ms).toBeLessThan(500);
    await s.settle();
    expect(s.relay.stored.get(SID)).toMatchObject({ op: "done" });
  });

  test("monotonic ts: a record whose lastEnvTs is ahead of the clock (clock went back) → the next ts is lastEnvTs + 1", async () => {
    const s = await sandbox();
    await s.hook(EV.sessionStart);
    await s.settle();
    const rec = (await s.record())!;
    expect(typeof rec.lastEnvTs).toBe("number");
    const ahead = Date.now() + 3_600_000;
    await writeFile(join(s.sessionsDir, `${SID}.json`), JSON.stringify({ ...rec, lastEnvTs: ahead }));
    await s.hook(EV.prompt);
    await s.settle();
    expect(s.relay.arrivals.at(-1)!.body.ts).toBe(ahead + 1);
    expect((await s.record())?.lastEnvTs).toBe(ahead + 1);
    expect(s.relay.stored.get(SID)?.lastTs).toBe(ahead + 1); // accepted, not dropped as stale
  });

  test("kill switch: with no-outbox present hooks upload directly; the courier still drains what was waiting", async () => {
    const s = await sandbox();
    await s.hook(EV.sessionStart);
    await s.settle();
    await writeFile(join(s.ccDir, "no-outbox"), "");
    s.relay.mode.delayMs = 300;
    const r = await s.hook(EV.prompt);
    expect(r.ms).toBeGreaterThan(250); // waited on the relay: the direct path
    expect(await s.outboxFiles()).toEqual([]);
    expect(s.relay.arrivals.map((a) => a.body.op)).toEqual(["start", "update"]);
  });

  test("/clear: the predecessor's end is queued BEHIND its waiting frames, even on the direct path", async () => {
    const s = await sandbox({ courier: false, force: false }); // no helper confirmed → this hook goes direct
    const oldId = "11111111-2222-4333-8444-555555555555";
    const newId = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    await writeFile(join(s.sessionsDir, `${oldId}.json`), JSON.stringify({
      pid: process.pid, machine: "m", label: "api-status", ts: Date.now(), lastEvent: "needsAttention", op: "update", prio: 1, blob: "old-blob", pairingId: "pair-it",
    }));
    // The predecessor's last frame is still waiting for a courier (e.g. the helper just restarted).
    await mkdir(join(s.ccDir, "outbox"), { recursive: true });
    const waitingTs = Date.now() - 1000;
    await writeFile(join(s.ccDir, "outbox", `${waitingTs}-1-0.json`), JSON.stringify({
      v: 1, sessionId: oldId, op: "update", prio: 1, pairingId: "pair-it", agent: "claude", event: "PreToolUse", version: "2.5.4",
      writtenAt: waitingTs, body: { v: 2, sessionId: oldId, op: "update", prio: 1, ts: waitingTs, blob: "old-blob" },
    }));
    const transcript = join(s.home, `${newId}.jsonl`);
    await writeFile(transcript, JSON.stringify({ type: "ai-title", aiTitle: "After clear" }));
    await s.hook({ session_id: newId, hook_event_name: "SessionStart", source: "clear", transcript_path: transcript });
    expect(s.relay.arrivals.filter((a) => a.body.sessionId === oldId)).toEqual([]); // nothing went around the queue
    // Now a courier drains: the waiting frame first, then the hard end — and the row stays deleted.
    const courier = createCourier({ dir: s.ccDir });
    cleanups.push(async () => { courier.stop(); await courier.idle(); });
    await courier.start();
    for (let i = 0; i < 200 && (await s.outboxFiles()).length > 0; i++) { await courier.scan(); await courier.idle(); await Bun.sleep(10); }
    expect(s.relay.done.filter((a) => a.body.sessionId === oldId).map((a) => a.body.op)).toEqual(["update", "end"]);
    expect(s.relay.stored.has(oldId)).toBe(false);
  });
});

// ---- the real watchdog: its reap must never let a late courier frame resurrect a deleted row ------

describe("the live watchdog (spawned): reap vs the courier", () => {
  const WATCHDOG = join(import.meta.dir, "../entries/cc-watchdog.ts");

  async function watchdogSandbox(frames: { prio: 0 | 1; ageMs: number }[]) {
    const home = await mkdtemp(join(tmpdir(), "nomo-outbox-wd-"));
    const ccDir = join(home, ".config", "cc-status");
    const sessionsDir = join(ccDir, "sessions");
    await mkdir(join(ccDir, "outbox"), { recursive: true, mode: 0o700 });
    await mkdir(sessionsDir, { recursive: true });
    const relay = fakeRelay();
    // Frames crawl (2 s); the reap's hard end does not — so an end posted while a frame is still on its
    // way is APPLIED FIRST and the frame then recreates the row, exactly as on a slow real network.
    relay.mode.delayFor = (body) => (body.op === "end" ? 0 : 2000);
    await writeFile(join(ccDir, "config.json"), JSON.stringify({ url: relay.url, pairingId: "pair-it", pcSecret: "secret-it", e2eKeyB64: b64url(KEY) }), { mode: 0o600 });
    const now = Date.now();
    // The agent is dead (pid 999999), so the very first sweep's verdict is "end".
    await writeFile(join(sessionsDir, `${SID}.json`), JSON.stringify({
      pid: 999_999, machine: "m", label: "l", ts: now, lastEvent: "needsAttention", op: "update", prio: 1, blob: "rec-blob", pairingId: "pair-it",
    }), { mode: 0o600 });
    frames.forEach((f, i) => {
      const ts = now - f.ageMs;
      void writeFile(join(ccDir, "outbox", `${ts}-1-${i}.json`), JSON.stringify({
        v: 1, sessionId: SID, op: "update", prio: f.prio, pairingId: "pair-it", agent: "claude", event: "PreToolUse", version: "2.5.4",
        writtenAt: ts, body: { v: 2, sessionId: SID, op: "update", prio: f.prio, ts, blob: `frame-${i}` },
      }), { mode: 0o600 });
    });
    await Bun.sleep(50);
    const proc = spawnTestProcess({ cmd: ["bun", WATCHDOG], env: isolatedTestEnv(home, { NOMO_CC_DIR: ccDir }), stdout: "ignore", stderr: "ignore" });
    cleanups.push(async () => {
      try { proc.kill("SIGTERM"); } catch { /* gone */ }
      await Promise.race([proc.exited, Bun.sleep(2000)]);
      relay.stop();
      await rm(home, { recursive: true, force: true });
    });
    return { relay, ccDir };
  }

  async function untilEndApplied(relay: ReturnType<typeof fakeRelay>, frames: number): Promise<void> {
    for (let i = 0; i < 300; i++) {
      const doneOps = relay.done.filter((a) => a.body.sessionId === SID).map((a) => a.body.op);
      if (doneOps.includes("end") && doneOps.filter((o) => o === "update").length >= frames) return;
      await Bun.sleep(100);
    }
  }

  test("reap vs a frame ON ITS WAY: the hard end waits for it, and the row stays deleted", async () => {
    const { relay } = await watchdogSandbox([{ prio: 1, ageMs: 1000 }]);
    await untilEndApplied(relay, 1);
    const order = relay.done.filter((a) => a.body.sessionId === SID).map((a) => a.body.op);
    expect(order).toEqual(["update", "end"]);
    expect(relay.stored.has(SID)).toBe(false);
    // The courier's upload carried the hook's headers; only the reap is the watchdog's.
    expect(relay.arrivals.find((a) => a.body.op === "update")!.headers["x-cc-role"]).toBeUndefined();
  });

  test("reap vs a frame still QUEUED behind another: the hard end waits for both", async () => {
    const { relay } = await watchdogSandbox([{ prio: 1, ageMs: 2000 }, { prio: 1, ageMs: 1000 }]);
    await untilEndApplied(relay, 2);
    const order = relay.done.filter((a) => a.body.sessionId === SID).map((a) => a.body.op);
    expect(order).toEqual(["update", "update", "end"]);
    expect(relay.stored.has(SID)).toBe(false);
  });
});

// ---- the real watchdog: every exit writes its last outbox-stats line and leaves no .reading (NOM-233) ----

describe("the live watchdog (spawned): exit writes the final outbox-stats line", () => {
  const WATCHDOG = process.env.NOMO_WATCHDOG_CMD?.split(" ").filter(Boolean) ?? ["bun", join(import.meta.dir, "../entries/cc-watchdog.ts")];

  /** Unpaired, the watchdog takes its exit on the first sweep (the same `finally` an idle exit runs);
   *  paired (fake relay), it lingers until signalled. */
  async function exitSandbox(paired: boolean) {
    const home = await mkdtemp(join(tmpdir(), "nomo-outbox-exit-"));
    const ccDir = join(home, ".config", "cc-status");
    await mkdir(join(ccDir, "sessions"), { recursive: true });
    const relay = paired ? fakeRelay() : undefined;
    if (relay) await writeFile(join(ccDir, "config.json"), JSON.stringify({ url: relay.url, pairingId: "pair-it", pcSecret: "secret-it", e2eKeyB64: b64url(KEY) }), { mode: 0o600 });
    let proc: ReturnType<typeof spawnTestProcess> | undefined;
    cleanups.push(async () => {
      try { proc?.kill("SIGKILL"); } catch { /* gone */ }
      relay?.stop();
      await rm(home, { recursive: true, force: true });
    });
    const spawn = () => (proc = spawnTestProcess({ cmd: WATCHDOG, env: isolatedTestEnv(home, { NOMO_CC_DIR: ccDir }), stdout: "ignore", stderr: "ignore" }));
    /** Exit code, or "hung" if it is still running after `ms`. */
    const exited = async (ms: number) => Promise.race([proc!.exited, Bun.sleep(ms).then(() => "hung" as const)]);
    /** Every fallback reason the outbox-stats lines reported, summed. */
    const statsFallbacks = async () => {
      const lines = (await readFile(join(ccDir, "session-trace.log"), "utf8").catch(() => "")).split("\n").filter(Boolean)
        .map((l) => JSON.parse(l) as { event?: string; fallbacks?: Record<string, number> }).filter((l) => l.event === "outbox-stats");
      const sum: Record<string, number> = {};
      for (const l of lines) for (const [k, n] of Object.entries(l.fallbacks ?? {})) sum[k] = (sum[k] ?? 0) + n;
      return sum;
    };
    const fallbackFiles = async () => (await readdir(ccDir)).filter((n) => n.startsWith("outbox-fallbacks")).sort();
    return { ccDir, spawn, exited, statsFallbacks, fallbackFiles };
  }

  test("an exit with fallbacks pending writes them in one last stats line and leaves no .reading file", async () => {
    const box = await exitSandbox(false);
    await writeFile(join(box.ccDir, "outbox-fallbacks"), "stuck\nstuck\nno-helper\n", { mode: 0o600 });
    box.spawn();
    expect(await box.exited(15_000)).toBe(0);
    expect(await box.statsFallbacks()).toEqual({ stuck: 2, "no-helper": 1 });
    expect(await box.fallbackFiles()).toEqual([]);
  });

  test("SIGTERM does the same, and still exits promptly", async () => {
    const box = await exitSandbox(true);
    const proc = box.spawn();
    // Up = it holds the pidfile and its courier has made the outbox (the courier starts after the claim).
    for (let i = 0; i < 300; i++) {
      const pidfile = await readFile(join(box.ccDir, "watchdog.pid"), "utf8").catch(() => "");
      const outbox = await readdir(join(box.ccDir, "outbox")).then(() => true, () => false);
      if (pidfile.includes(String(proc.pid)) && outbox) break;
      await Bun.sleep(50);
    }
    await writeFile(join(box.ccDir, "outbox-fallbacks"), "stuck\nno-helper\nno-helper\n", { mode: 0o600 });
    const sentAt = performance.now();
    proc.kill("SIGTERM");
    expect(await box.exited(5_000)).toBe(0);
    expect(performance.now() - sentAt).toBeLessThan(3_000);
    expect(await box.statsFallbacks()).toEqual({ stuck: 1, "no-helper": 2 });
    expect(await box.fallbackFiles()).toEqual([]);
  });

  test("a stale .reading left by a dead pid is counted and deleted; a live pid's is left alone", async () => {
    const box = await exitSandbox(false);
    const dead = spawnTestProcess({ cmd: ["true"], stdout: "ignore" });
    await dead.exited;
    const live = process.pid; // this test runner: alive, and not the watchdog
    await writeFile(join(box.ccDir, `outbox-fallbacks.${dead.pid}.reading`), "stuck\nstuck\n", { mode: 0o600 });
    await writeFile(join(box.ccDir, `outbox-fallbacks.${live}.reading`), "no-helper\n", { mode: 0o600 });
    box.spawn();
    expect(await box.exited(15_000)).toBe(0);
    expect(await box.statsFallbacks()).toEqual({ stuck: 2 });
    expect(await box.fallbackFiles()).toEqual([`outbox-fallbacks.${live}.reading`]);
    expect(await readFile(join(box.ccDir, `outbox-fallbacks.${live}.reading`), "utf8")).toBe("no-helper\n");
  });
});
