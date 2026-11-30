// The hook outbox, hook side (core/outbox.ts): deliverHookFrame's bookkeeping, the route sendHookFrame
// takes, the frame file, the monotonic envelope ts, and who holds the watchdog pidfile. Every test runs
// against its own temp state dir; nothing touches ~/.config/cc-status or a real relay.

import { chmod, mkdir, mkdtemp, readdir, readFile, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import {
  checkOutboxFrame, deliverHookFrame, helperCanDrain, hookEventHeaders, nextEnvelopeTs, noteFallback, OUTBOX_MAX_FILES, OUTBOX_STUCK_MS, outboxDirProblem,
  OUTBOX_FRAME_MAX_BYTES, outboxPaths, outboxStatus, parseOutboxFrame, parseOutboxName, sendHookFrame, writeOutboxFrame,
} from "./outbox";
import type { HookFrame, OutboxEnv, OutboxFrame } from "./outbox";
import { Config, PLUGIN_VERSION, removeRevokedConfig, SessionRecord } from "./shared";

const CONFIG: Config = { url: "https://relay.test", pairingId: "pair-1", pcSecret: "secret-1", e2eKey: new Uint8Array(32).fill(3) };
const SID = "11111111-2222-4333-8444-555555555555";
/** One gone strike already on the books for CONFIG's pairing (the strike file's format). */
const STRIKE_1 = JSON.stringify({ pairingId: CONFIG.pairingId, n: 1 });

const dirs: string[] = [];
afterEach(async () => { await Promise.all(dirs.splice(0).map((d) => rm(d, { recursive: true, force: true }))); });

interface Call { url: string; init: RequestInit }

/** A temp state root plus a recording fake fetch whose answer each test sets. */
async function rig(answer: (call: Call) => Promise<Response> = async () => new Response("{}", { status: 200 })) {
  const dir = await mkdtemp(join(tmpdir(), "nomo-outbox-"));
  dirs.push(dir);
  const sessionsDir = join(dir, "sessions");
  await mkdir(sessionsDir, { recursive: true });
  await writeFile(join(dir, "config.json"), "{}");
  const calls: Call[] = [];
  const traces: Record<string, unknown>[] = [];
  let respond = answer;
  const env: OutboxEnv = {
    dir, sessionsDir, mode: "",
    fetch: (async (url: string, init: RequestInit) => { const call = { url, init }; calls.push(call); return respond(call); }) as unknown as typeof fetch,
    trace: (e) => { traces.push(e as Record<string, unknown>); },
  };
  const paths = outboxPaths(env);
  const writeRecord = (rec: Partial<SessionRecord>) =>
    writeFile(join(sessionsDir, `${SID}.json`), JSON.stringify({ pid: 1, machine: "m", label: "l", ts: Date.now(), ...rec }));
  const readRec = async () => JSON.parse(await readFile(join(sessionsDir, `${SID}.json`), "utf8")) as SessionRecord;
  const exists = (p: string) => stat(p).then(() => true, () => false);
  const outboxFiles = async () => (await readdir(paths.outboxDir).catch(() => [] as string[])).filter((n) => parseOutboxName(n));
  return { dir, sessionsDir, env, calls, traces, paths, writeRecord, readRec, exists, outboxFiles, setAnswer: (a: typeof answer) => { respond = a; } };
}

const envelope = (op: "start" | "update" | "done" | "end", prio: 0 | 1 = 0, extra: Record<string, unknown> = {}) =>
  ({ v: 2, sessionId: SID, op, prio, ts: 1_800_000_000_000, ...(op === "end" ? {} : { blob: `blob-${op}-${prio}` }), ...extra });

const frameOf = (env: Record<string, unknown>): HookFrame =>
  ({ sessionId: SID, op: env.op as HookFrame["op"], body: env, agent: "claude", event: "PostToolUse" });

const timeoutError = (): Error => { const e = new Error("timed out"); e.name = "TimeoutError"; return e; };

describe("deliverHookFrame — the hook's bookkeeping, shared by the direct path and the courier", () => {
  test("2xx: last-send written, gone strikes reset, a done confirmed, the free-mode marker cleared", async () => {
    const r = await rig();
    await writeFile(r.paths.goneStrikes, STRIKE_1);
    await writeFile(r.paths.freeMode, String(Date.now() - 20 * 60_000)); // expired: sending allowed, marker still there
    await r.writeRecord({ op: "done", lastEvent: "done", sentDone: true, donePending: true, blob: "blob-done-0" });
    const result = await deliverHookFrame(CONFIG, frameOf(envelope("done")), { timeoutMs: 2000, by: "courier", queuedMs: 7 }, r.env);
    expect(result).toMatchObject({ outcome: "delivered", status: 200, retryable: false });
    expect(r.calls).toHaveLength(1);
    expect(r.calls[0]!.url).toBe("https://relay.test/v1/cc/event");
    expect(Number(await readFile(r.paths.lastSend, "utf8"))).toBeGreaterThan(0);
    expect(await r.exists(r.paths.goneStrikes)).toBe(false);
    expect(await r.exists(r.paths.freeMode)).toBe(false);
    expect((await r.readRec()).donePending).toBeUndefined();
  });

  test("404 then 404: one strike, then the local pairing is torn down", async () => {
    const r = await rig(async () => new Response("{}", { status: 404 }));
    await writeFile(r.paths.config, JSON.stringify({ pairingId: CONFIG.pairingId }));
    expect((await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "courier" }, r.env)).outcome).toBe("gone");
    expect(JSON.parse(await readFile(r.paths.goneStrikes, "utf8"))).toEqual({ pairingId: CONFIG.pairingId, n: 1 });
    expect(await r.exists(r.paths.config)).toBe(true);
    r.setAnswer(async () => new Response("{}", { status: 410 }));
    expect((await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "courier" }, r.env)).outcome).toBe("teardown");
    expect(await r.exists(r.paths.config)).toBe(false);
    expect(await r.exists(r.paths.goneStrikes)).toBe(false);
  });

  test("409: the update is owed (updatePending), and the frame counts as retryable", async () => {
    const r = await rig(async () => new Response("{}", { status: 409 }));
    await r.writeRecord({ op: "update", lastEvent: "working", blob: "blob-update-0" });
    const result = await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "hook" }, r.env);
    expect(result).toMatchObject({ outcome: "failed", status: 409, retryable: true });
    expect((await r.readRec()).updatePending).toBe(true);
  });

  test("503: an update is owed, a done keeps donePending; the debt key is the frame's own blob", async () => {
    const r = await rig(async () => new Response("{}", { status: 503 }));
    await r.writeRecord({ op: "update", lastEvent: "working", blob: "a-newer-blob" });
    await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "courier" }, r.env);
    expect((await r.readRec()).updatePending).toBeUndefined(); // the record moved on: never mark a newer state
    await r.writeRecord({ op: "update", lastEvent: "working", blob: "blob-update-0" });
    await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "courier" }, r.env);
    expect((await r.readRec()).updatePending).toBe(true);
    await r.writeRecord({ op: "done", lastEvent: "done", donePending: true, blob: "blob-done-0" });
    await deliverHookFrame(CONFIG, frameOf(envelope("done")), { timeoutMs: 2000, by: "courier" }, r.env);
    const done = await r.readRec();
    expect(done.donePending).toBe(true);
    expect(done.updatePending).toBeUndefined();
  });

  test("timeout: updatePending set and ONE post-failed line per streak, carrying by + queuedMs", async () => {
    const r = await rig(async () => { throw timeoutError(); });
    await r.writeRecord({ op: "update", lastEvent: "working", blob: "blob-update-0" });
    const first = await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "courier", queuedMs: 31 }, r.env);
    expect(first).toMatchObject({ outcome: "failed", error: "timeout", retryable: true });
    await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "hook" }, r.env);
    expect((await r.readRec()).updatePending).toBe(true);
    const failed = r.traces.filter((t) => t.event === "post-failed");
    expect(failed).toHaveLength(1);
    expect(failed[0]).toMatchObject({ sessionId: SID, op: "update", by: "courier", queuedMs: 31, error: "timeout" });
    // A delivered frame ends the streak; the next failure traces again.
    r.setAnswer(async () => new Response("{}"));
    await Bun.sleep(2); // last-send must be strictly newer than the streak stamp
    await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "hook" }, r.env);
    r.setAnswer(async () => { throw new TypeError("fetch failed"); });
    await Bun.sleep(2);
    await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "hook" }, r.env);
    expect(r.traces.filter((t) => t.event === "post-failed").map((t) => [t.by, t.error])).toEqual([["courier", "timeout"], ["hook", "network"]]);
  });

  test("403 entitlement suspended: free mode is marked, never a gone strike", async () => {
    const r = await rig(async () => new Response(JSON.stringify({ error: "entitlement suspended" }), { status: 403 }));
    const result = await deliverHookFrame(CONFIG, frameOf(envelope("update")), { timeoutMs: 2000, by: "courier" }, r.env);
    expect(result).toMatchObject({ outcome: "failed", status: 403, retryable: false });
    expect(Number(await readFile(r.paths.freeMode, "utf8"))).toBeGreaterThan(0);
    expect(await r.exists(r.paths.goneStrikes)).toBe(false);
  });

  test("free mode: no request at all, and a done is settled", async () => {
    const r = await rig();
    await writeFile(r.paths.freeMode, String(Date.now()));
    await r.writeRecord({ op: "done", lastEvent: "done", donePending: true, blob: "blob-done-0" });
    expect((await deliverHookFrame(CONFIG, frameOf(envelope("done")), { timeoutMs: 2000, by: "courier" }, r.env)).outcome).toBe("free");
    expect(r.calls).toHaveLength(0);
    expect((await r.readRec()).donePending).toBeUndefined();
  });

  test("HEADERS: exactly the hook's set — never x-cc-role (the courier must not look like the watchdog)", async () => {
    const r = await rig();
    await writeFile(r.paths.noHold, "");
    await deliverHookFrame(CONFIG, { ...frameOf(envelope("update", 1)), version: "9.9.9" }, { timeoutMs: 2000, by: "courier" }, r.env);
    const headers = r.calls[0]!.init.headers as Record<string, string>;
    expect(Object.keys(headers).map((k) => k.toLowerCase())).not.toContain("x-cc-role");
    expect(headers).toEqual({
      "content-type": "application/json", "x-cc-pairing": "pair-1", "x-cc-auth": "secret-1",
      "x-cc-version": "9.9.9", "x-cc-approvals": "off",
    });
    expect(hookEventHeaders(CONFIG, "on")).toEqual({
      "content-type": "application/json", "x-cc-pairing": "pair-1", "x-cc-auth": "secret-1",
      "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on",
    });
  });

  test("the body sent equals the outbox file's body, byte for byte", async () => {
    const r = await rig();
    const env = envelope("update", 1, { startedAt: 1_799_999_000_000, attentionKind: "userInput", blob: "QUJD+/==" });
    await writeOutboxFrame({
      v: 1, sessionId: SID, op: "update", prio: 1, pairingId: "pair-1", agent: "codex", event: "PreToolUse",
      version: PLUGIN_VERSION, writtenAt: Date.now(), body: env,
    }, r.env);
    const [name] = await r.outboxFiles();
    const frame = parseOutboxFrame(await readFile(join(r.paths.outboxDir, name!), "utf8"))!;
    await deliverHookFrame(CONFIG, frame, { timeoutMs: 2000, by: "courier" }, r.env);
    expect(r.calls[0]!.init.body).toBe(JSON.stringify(env));
  });

  test("a done(N) delivered after turn N+1's Stop leaves N+1's donePending standing", async () => {
    const r = await rig();
    // Turn N+1's Stop already rewrote the record (its own blob, its own debt) while done(N) was in flight.
    await r.writeRecord({ op: "done", lastEvent: "done", sentDone: true, donePending: true, blob: "blob-done-turn-N+1" });
    const doneN = envelope("done", 0, { blob: "blob-done-turn-N" });
    expect((await deliverHookFrame(CONFIG, frameOf(doneN), { timeoutMs: 2000, by: "courier" }, r.env)).outcome).toBe("delivered");
    expect((await r.readRec()).donePending).toBe(true);
    // The same holds in free mode (settled on the spot), and for the frame that IS the record's, it clears.
    await writeFile(r.paths.freeMode, String(Date.now()));
    await deliverHookFrame(CONFIG, frameOf(doneN), { timeoutMs: 2000, by: "courier" }, r.env);
    expect((await r.readRec()).donePending).toBe(true);
    await deliverHookFrame(CONFIG, frameOf(envelope("done", 0, { blob: "blob-done-turn-N+1" })), { timeoutMs: 2000, by: "courier" }, r.env);
    expect((await r.readRec()).donePending).toBeUndefined();
  });

  test("Cursor/Devin/Antigravity stay silent on a teardown; Claude/Codex keep their stderr line", async () => {
    const written: string[] = [];
    const original = process.stderr.write.bind(process.stderr);
    process.stderr.write = ((chunk: string) => { written.push(String(chunk)); return true; }) as typeof process.stderr.write;
    try {
      for (const agent of ["cursor", "devin", "antigravity", "claude"] as const) {
        const r = await rig(async () => new Response("{}", { status: 404 }));
        await writeFile(r.paths.goneStrikes, STRIKE_1);
        await writeFile(r.paths.config, JSON.stringify({ pairingId: CONFIG.pairingId }));
        expect(await sendHookFrame(CONFIG, envelope("update"), { agent, event: "x" }, r.env)).toBe("teardown");
        expect(await r.exists(r.paths.config)).toBe(false); // the teardown itself still happens
      }
    } finally {
      process.stderr.write = original;
    }
    expect(written.filter((w) => w.includes("pairing gone"))).toHaveLength(1); // claude's only
  });
});

// NOM-241: a gone strike belongs to the pairing whose request drew it. The unlocked strike write can land
// AFTER a teardown (the helper's in-flight POST 404ing once the courier's 404s already removed the
// pairing); that late strike must never count toward the next pairing, or its first transient 404 would
// tear a healthy, fresh pairing down. Each case re-pairs by writing a new config straight to disk — no
// completion-time cleanup — so the strike file's own pairing stamp is what is under test.
describe("gone strikes never outlive their pairing (NOM-241)", () => {
  const CONFIG_B: Config = { ...CONFIG, pairingId: "pair-2", pcSecret: "secret-2" };
  const gone = async () => new Response("{}", { status: 404 });
  const deliver = (r: Awaited<ReturnType<typeof rig>>, config: Config) =>
    deliverHookFrame(config, frameOf(envelope("update")), { timeoutMs: 2000, by: "courier" }, r.env);
  const repair = (r: Awaited<ReturnType<typeof rig>>, config: Config) =>
    writeFile(r.paths.config, JSON.stringify({ url: config.url, pairingId: config.pairingId, pcSecret: config.pcSecret, e2eKeyB64: "x" }));

  test("teardown, a late 404 of the old pairing, re-pair, then ONE 404 → the new pairing survives", async () => {
    const r = await rig(gone);
    await repair(r, CONFIG);
    expect((await deliver(r, CONFIG)).outcome).toBe("gone");
    expect((await deliver(r, CONFIG)).outcome).toBe("teardown");
    expect(await r.exists(r.paths.config)).toBe(false);
    expect((await deliver(r, CONFIG)).outcome).toBe("gone"); // the late in-flight 404, written after teardown
    await repair(r, CONFIG_B);
    expect((await deliver(r, CONFIG_B)).outcome).toBe("gone"); // strike 1 of pairing B, not strike 2
    expect(await r.exists(r.paths.config)).toBe(true);
    expect((await deliver(r, CONFIG_B)).outcome).toBe("teardown"); // a real revoke still takes two
  });

  test("a strike recorded while unpaired is ignored by the pairing made next", async () => {
    const r = await rig(gone);
    await rm(r.paths.config);
    await deliver(r, CONFIG); // an old pairing's answer arriving with no config on disk
    await repair(r, CONFIG_B);
    expect((await deliver(r, CONFIG_B)).outcome).toBe("gone");
    expect(await r.exists(r.paths.config)).toBe(true);
  });

  test("a strike file from pairing A doesn't count toward pairing B", async () => {
    const r = await rig(gone);
    await repair(r, CONFIG);
    expect((await deliver(r, CONFIG)).outcome).toBe("gone"); // A: strike 1, file stays
    await repair(r, CONFIG_B); // re-paired over A without a teardown
    expect((await deliver(r, CONFIG_B)).outcome).toBe("gone");
    expect(await r.exists(r.paths.config)).toBe(true);
    // A pre-2.5.4 bare count is no pairing's strike either.
    await writeFile(r.paths.goneStrikes, "1");
    expect((await deliver(r, CONFIG_B)).outcome).toBe("gone");
    expect(await r.exists(r.paths.config)).toBe(true);
  });

  test("strike 2 for pairing A arriving after pairing B's config was written → B's config survives", async () => {
    const r = await rig(gone);
    await repair(r, CONFIG);
    expect((await deliver(r, CONFIG)).outcome).toBe("gone"); // A: strike 1
    await repair(r, CONFIG_B); // the re-pair lands before A's next answer (strike file not yet cleared)
    await writeFile(r.paths.freeMode, String(Date.now() - 20 * 60_000)); // B's tier marker (expired, so sends still go)
    expect((await deliver(r, CONFIG)).outcome).toBe("gone"); // A's strike 2: no teardown of B
    expect(JSON.parse(await readFile(r.paths.config, "utf8")).pairingId).toBe("pair-2");
    expect(await r.exists(r.paths.freeMode)).toBe(true);
    expect((await readdir(r.dir)).filter((n) => n.endsWith(".tmp"))).toEqual([]); // the claimed copy is gone
  });

  test("removeRevokedConfig deletes only the named pairing's config and file set", async () => {
    const r = await rig();
    await repair(r, CONFIG_B);
    for (const f of [r.paths.lastSend, r.paths.goneStrikes, r.paths.freeMode]) await writeFile(f, String(Date.now()));
    const args = [r.paths.config, r.paths.lastSend, r.paths.goneStrikes, r.paths.freeMode] as const;
    expect(await removeRevokedConfig(CONFIG.pairingId, ...args)).toBe(false); // not A's config: untouched
    for (const f of [r.paths.config, r.paths.lastSend, r.paths.goneStrikes, r.paths.freeMode]) expect(await r.exists(f)).toBe(true);
    expect((await stat(r.paths.config)).mode & 0o777).toBe(0o644 & ~process.umask()); // restored, same file
    expect(await removeRevokedConfig(CONFIG_B.pairingId, ...args)).toBe(true);
    for (const f of [r.paths.config, r.paths.lastSend, r.paths.goneStrikes, r.paths.freeMode]) expect(await r.exists(f)).toBe(false);
    expect(await removeRevokedConfig(CONFIG_B.pairingId, ...args)).toBe(false); // nothing left to remove
    expect((await readdir(r.dir)).filter((n) => n.endsWith(".tmp"))).toEqual([]);
  });

  test("the strike file is 0600 and names its pairing", async () => {
    const r = await rig(gone);
    await repair(r, CONFIG_B); // a strike persists only for the pairing config.json names (D39)
    await deliver(r, CONFIG_B);
    expect(JSON.parse(await readFile(r.paths.goneStrikes, "utf8"))).toEqual({ pairingId: "pair-2", n: 1 });
    expect((await stat(r.paths.goneStrikes)).mode & 0o777).toBe(0o600);
  });
});

describe("sendHookFrame: the outbox, or the fallback to a direct upload", () => {
  const live = { confirmed: true, version: PLUGIN_VERSION };

  test("happy path: one 0600 file in a 0700 outbox, NO request", async () => {
    const r = await rig();
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "PostToolUse", helper: live }, r.env)).toBe("queued");
    expect(r.calls).toHaveLength(0);
    const files = await r.outboxFiles();
    expect(files).toHaveLength(1);
    expect(files[0]).toMatch(/^\d{13}-\d+-\d+\.json$/);
    expect((await stat(join(r.paths.outboxDir, files[0]!))).mode & 0o777).toBe(0o600);
    expect((await stat(r.paths.outboxDir)).mode & 0o777).toBe(0o700);
    const frame = parseOutboxFrame(await readFile(join(r.paths.outboxDir, files[0]!), "utf8"));
    expect(frame).toMatchObject({ v: 1, sessionId: SID, op: "update", prio: 0, pairingId: "pair-1", agent: "claude", event: "PostToolUse", version: PLUGIN_VERSION, body: envelope("update") });
    expect(parseOutboxName(files[0]!)!.writtenAt).toBe(frame!.writtenAt);
    expect(await r.exists(r.paths.fallbacks)).toBe(false);
  });

  test("two frames from one process never share a name", async () => {
    const r = await rig();
    await sendHookFrame(CONFIG, envelope("end"), { agent: "claude", event: "SessionStart", helper: live }, { ...r.env, now: () => 1_800_000_000_000 });
    await sendHookFrame(CONFIG, envelope("start"), { agent: "claude", event: "SessionStart", helper: live }, { ...r.env, now: () => 1_800_000_000_000 });
    expect(new Set(await r.outboxFiles()).size).toBe(2);
  });

  const directCases: [string, (r: Awaited<ReturnType<typeof rig>>) => Promise<{ helper?: { confirmed: boolean; version?: string }; mode?: string }>, string][] = [
    ["kill switch file", async (r) => { await writeFile(r.paths.killSwitch, ""); return { helper: live }; }, "switch"],
    ["NOMO_OUTBOX=0", async () => ({ helper: live, mode: "0" }), "switch"],
    ["helper not confirmed (just spawned)", async () => ({ helper: { confirmed: false } }), "no-helper"],
    ["no helper answer at all", async () => ({}), "no-helper"],
    ["helper too old", async () => ({ helper: { confirmed: true, version: "2.5.3" } }), "old-helper"],
    ["helper version absent", async () => ({ helper: { confirmed: true } }), "old-helper"],
    ["helper version unreadable", async () => ({ helper: { confirmed: true, version: "banana" } }), "old-helper"],
  ];
  for (const [label, setup, reason] of directCases) {
    test(`direct upload, no file: ${label}`, async () => {
      const r = await rig();
      const { helper, mode } = await setup(r);
      const result = await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "PostToolUse", ...(helper ? { helper } : {}) }, { ...r.env, ...(mode !== undefined ? { mode } : {}) });
      expect(result).toBe("delivered");
      expect(r.calls).toHaveLength(1);
      expect(await r.outboxFiles()).toHaveLength(0);
      expect((await readFile(r.paths.fallbacks, "utf8")).trim()).toBe(reason);
    });
  }

  test("NOMO_OUTBOX=force skips the helper check — but never the kill switch", async () => {
    const r = await rig();
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x" }, { ...r.env, mode: "force" })).toBe("queued");
    await writeFile(r.paths.killSwitch, "");
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x" }, { ...r.env, mode: "force" })).toBe("delivered");
  });

  test("a helper at or above 2.5.4 drains; our own build always does", () => {
    expect(helperCanDrain("2.5.4")).toBe(true);
    expect(helperCanDrain("2.6.0")).toBe(true);
    expect(helperCanDrain("3.0.0+codex.1")).toBe(true);
    expect(helperCanDrain("2.5.3")).toBe(false);
    expect(helperCanDrain("0.0.0-dev", "2.5.4")).toBe(false);
    expect(helperCanDrain("0.0.0-dev", "0.0.0-dev")).toBe(true);
    expect(helperCanDrain(undefined)).toBe(false);
    expect(helperCanDrain("")).toBe(false);
  });

  test("a file older than 15 s → direct upload and ONE outbox-stuck line per episode", async () => {
    const r = await rig();
    const now = Date.now();
    const stuckFrame = (at: number) => JSON.stringify({ v: 1, sessionId: SID, op: "update", prio: 0, pairingId: "pair-1", agent: "claude", event: "e", version: "2.5.4", writtenAt: at, body: envelope("update") });
    await mkdir(r.paths.outboxDir, { recursive: true });
    await writeFile(join(r.paths.outboxDir, `${now - OUTBOX_STUCK_MS - 1000}-1-0.json`), stuckFrame(now - OUTBOX_STUCK_MS - 1000));
    for (let i = 0; i < 2; i++) {
      expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: live }, r.env)).toBe("delivered");
    }
    expect(r.traces.filter((t) => t.event === "outbox-stuck")).toHaveLength(1);
    expect(r.traces.find((t) => t.event === "outbox-stuck")).toMatchObject({ stuck: 1, files: 1 });
    expect((await readFile(r.paths.fallbacks, "utf8")).trim().split("\n")).toEqual(["stuck", "stuck"]);
    // A NEW episode (its oldest stuck file is newer than the one reported) traces again.
    await rm(join(r.paths.outboxDir, `${now - OUTBOX_STUCK_MS - 1000}-1-0.json`));
    await writeFile(join(r.paths.outboxDir, `${now - OUTBOX_STUCK_MS - 500}-1-1.json`), stuckFrame(now - OUTBOX_STUCK_MS - 500));
    await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: live }, r.env);
    expect(r.traces.filter((t) => t.event === "outbox-stuck")).toHaveLength(2);
  });

  test("neither a 'future' file (clock went back) nor a held end counts as stuck", async () => {
    const r = await rig();
    const now = Date.now();
    await mkdir(r.paths.outboxDir, { recursive: true });
    await writeFile(join(r.paths.outboxDir, `${now + 3_600_000}-1-0.json`), "{}");
    await writeFile(join(r.paths.outboxDir, `${now - 20 * 60_000}-1-1.held.json`), "{}");
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: live }, r.env)).toBe("queued");
  });

  test(`${OUTBOX_MAX_FILES} files waiting → direct upload ("full")`, async () => {
    const r = await rig();
    const now = Date.now();
    await mkdir(r.paths.outboxDir, { recursive: true });
    await Promise.all(Array.from({ length: OUTBOX_MAX_FILES }, (_, i) => writeFile(join(r.paths.outboxDir, `${now}-1-${i}.json`), "{}")));
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: live }, r.env)).toBe("delivered");
    expect((await readFile(r.paths.fallbacks, "utf8")).trim()).toBe("full");
  });

  test("the fallback log is appended never through a link", async () => {
    const r = await rig();
    const target = `${r.dir}-target`;
    dirs.push(target);
    await writeFile(target, "someone else's file\n");
    await symlink(target, r.paths.fallbacks);
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: { confirmed: false } }, r.env)).toBe("delivered");
    expect(await readFile(target, "utf8")).toBe("someone else's file\n");
    noteFallback("stuck", r.env);
    expect(await readFile(target, "utf8")).toBe("someone else's file\n");
  });

  test("a state dir another user owns, or one reached through a link: no outbox file, no fallback line, a direct upload", async () => {
    const r = await rig();
    const foreign = { ...r.env, uid: (process.getuid?.() ?? 0) + 1 };
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: live }, foreign)).toBe("delivered");
    expect(r.calls).toHaveLength(1);
    expect(await r.exists(r.paths.outboxDir)).toBe(false);
    expect(await r.exists(r.paths.fallbacks)).toBe(false);

    const link = `${r.dir}-link`;
    dirs.push(link);
    await symlink(r.dir, link);
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: live }, { ...r.env, dir: link })).toBe("delivered");
    expect(await r.exists(r.paths.outboxDir)).toBe(false);

    await mkdir(`${r.dir}-elsewhere`);
    dirs.push(`${r.dir}-elsewhere`);
    await symlink(`${r.dir}-elsewhere`, r.paths.outboxDir);
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: live }, r.env)).toBe("delivered");
    expect(await readdir(`${r.dir}-elsewhere`)).toEqual([]);
    expect(r.calls).toHaveLength(3);
    expect(await r.exists(r.paths.fallbacks)).toBe(false);
  });

  test("outboxDirProblem names what is wrong, and nothing for our own dir", async () => {
    const r = await rig();
    expect(await outboxDirProblem(r.env)).toBeUndefined(); // outbox/ and outbox-locks/ may be absent
    expect(await outboxDirProblem({ ...r.env, uid: (process.getuid?.() ?? 0) + 1 })).toBe("state:owner");
    expect(await outboxDirProblem({ ...r.env, dir: join(r.dir, "missing") })).toBe("state:unreadable");
    await writeFile(r.paths.lockDir, "a file");
    expect(await outboxDirProblem(r.env)).toBe("locks:not-dir");
  });

  test("the outbox write fails → direct upload", async () => {
    const r = await rig();
    // Our own folder (so the outbox may be used), but not writable. (A FILE in its place is not "ours":
    // outboxDirProblem refuses it before any write is tried.)
    await mkdir(r.paths.outboxDir, { mode: 0o500 });
    try {
      expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: live }, r.env)).toBe("delivered");
    } finally {
      await chmod(r.paths.outboxDir, 0o700);
    }
    expect(r.calls).toHaveLength(1);
    expect((await readFile(r.paths.fallbacks, "utf8")).trim()).toBe("write-failed");
  });

  test("free pairing: no file, no request, a done settled", async () => {
    const r = await rig();
    await writeFile(r.paths.freeMode, String(Date.now()));
    await r.writeRecord({ op: "done", lastEvent: "done", donePending: true, blob: "blob-done-0" });
    expect(await sendHookFrame(CONFIG, envelope("done"), { agent: "claude", event: "Stop", helper: live }, r.env)).toBe("free");
    expect(r.calls).toHaveLength(0);
    expect(await r.outboxFiles()).toHaveLength(0);
    expect((await r.readRec()).donePending).toBeUndefined();
  });

  test("beforeDirect runs only on the direct path, before the upload", async () => {
    const r = await rig();
    const order: string[] = [];
    r.setAnswer(async () => { order.push("upload"); return new Response("{}"); });
    const beforeDirect = async () => { order.push("before"); };
    await sendHookFrame(CONFIG, envelope("update"), { agent: "codex", event: "x", helper: live, beforeDirect }, r.env);
    expect(order).toEqual([]);
    await sendHookFrame(CONFIG, envelope("update"), { agent: "codex", event: "x", helper: { confirmed: false }, beforeDirect }, r.env);
    expect(order).toEqual(["before", "upload"]);
  });

  test("a frame-named file the courier would never send (unknown format) does not count as stuck", async () => {
    const r = await rig();
    await mkdir(r.paths.outboxDir, { recursive: true });
    await writeFile(join(r.paths.outboxDir, `${Date.now() - 60 * 60_000}-1-0.json`), JSON.stringify({ v: 2, from: "a newer build" }));
    expect(await sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper: { confirmed: true, version: PLUGIN_VERSION } }, r.env)).toBe("queued");
  });
});

describe("frame + status helpers", () => {
  test("parseOutboxFrame refuses anything this build does not understand", () => {
    const good: OutboxFrame = { v: 1, sessionId: SID, op: "update", prio: 0, pairingId: "p", agent: "claude", event: "e", version: "2.5.4", writtenAt: 1, body: envelope("update") };
    expect(parseOutboxFrame(JSON.stringify(good))).toEqual(good);
    expect(parseOutboxFrame(JSON.stringify({ ...good, v: 2 }))).toBeNull();
    expect(parseOutboxFrame(JSON.stringify({ ...good, op: "bogus" }))).toBeNull();
    expect(parseOutboxFrame(JSON.stringify({ ...good, body: { ...good.body, sessionId: "other" } }))).toBeNull();
    expect(parseOutboxFrame(JSON.stringify({ ...good, body: { ...good.body, ts: "x" } }))).toBeNull();
    expect(parseOutboxFrame("{half")).toBeNull();
  });

  test("checkOutboxFrame: a frame claiming this format but wrong is MALFORMED (dropped at once); another format or half-written is left alone", () => {
    const good: OutboxFrame = { v: 1, sessionId: SID, op: "update", prio: 0, pairingId: "p", agent: "claude", event: "e", version: "2.5.4", writtenAt: 1, body: envelope("update", 1, { startedAt: 5, attentionKind: "userInput" }) };
    expect(checkOutboxFrame(JSON.stringify(good))).toEqual(good);
    expect(checkOutboxFrame(JSON.stringify({ ...good, version: "0.0.0-dev+abc_1" }))).not.toBe("malformed");
    expect(checkOutboxFrame(JSON.stringify({ ...good, body: { v: 2, sessionId: SID, op: "update", prio: 0, ts: 1 } }))).not.toBe("malformed"); // the `/clear` retire's shape
    const bad: [string, unknown][] = [
      ["an extra body key", { ...good, body: { ...good.body, pcSecret: "x" } }],
      ["a body that is an array", { ...good, body: [] }],
      ["blob not a string", { ...good, body: { ...good.body, blob: 1 } }],
      ["startedAt not a number", { ...good, body: { ...good.body, startedAt: "soon" } }],
      ["a header-breaking version", { ...good, version: "2.5.4\r\nx-cc-role: watchdog" }],
      ["an empty version", { ...good, version: "" }],
      ["a 65-char version", { ...good, version: "1".repeat(65) }],
      ["no version", { ...good, version: undefined }],
      ["a bad op", { ...good, op: "bogus" }],
      ["oversized", { ...good, event: "e", pad: "x".repeat(OUTBOX_FRAME_MAX_BYTES) }],
    ];
    for (const [label, f] of bad) expect([label, checkOutboxFrame(JSON.stringify(f))]).toEqual([label, "malformed"]);
    expect(checkOutboxFrame(JSON.stringify({ ...good, v: 2, body: { anything: true } }))).toBeNull(); // a newer helper's
    expect(checkOutboxFrame("{half")).toBeNull();
  });

  test("names: plain, held, and everything else", () => {
    expect(parseOutboxName("1800000000000-42-0.json")).toEqual({ writtenAt: 1_800_000_000_000, held: false });
    expect(parseOutboxName("1800000000000-42-3.held.json")).toEqual({ writtenAt: 1_800_000_000_000, held: true });
    expect(parseOutboxName("1800000000000-42-0.json.42.tmp")).toBeNull();
    expect(parseOutboxName("notes.json")).toBeNull();
  });

  test("outboxStatus: on/off and what waits", async () => {
    const r = await rig();
    expect(await outboxStatus({ dir: r.dir })).toEqual({ on: true, waiting: 0 });
    await mkdir(r.paths.outboxDir, { recursive: true });
    await writeFile(join(r.paths.outboxDir, "1800000000000-1-0.json"), "{}");
    await writeFile(join(r.paths.outboxDir, "1800000012000-1-1.json"), "{}");
    expect(await outboxStatus({ dir: r.dir, now: () => 1_800_000_015_000 })).toEqual({ on: true, waiting: 2, oldestMs: 15_000 });
    await writeFile(r.paths.killSwitch, "");
    expect((await outboxStatus({ dir: r.dir })).off).toBe("file");
    expect((await outboxStatus({ dir: r.dir, mode: "0" })).off).toBe("env");
  });
});

describe("monotonic envelope ts (lastEnvTs)", () => {
  test("lastEnvTs in the future (the clock went back) → lastEnvTs + 1; otherwise the clock", () => {
    expect(nextEnvelopeTs({ lastEnvTs: 2_000 }, 1_000)).toBe(2_001);
    expect(nextEnvelopeTs({ lastEnvTs: 2_000 }, 2_000)).toBe(2_001);
    expect(nextEnvelopeTs({ lastEnvTs: 2_000 }, 5_000)).toBe(5_000);
    expect(nextEnvelopeTs({}, 5_000)).toBe(5_000);
    expect(nextEnvelopeTs(null, 5_000)).toBe(5_000);
    expect(nextEnvelopeTs({ lastEnvTs: Number.NaN }, 5_000)).toBe(5_000);
  });

  test("trackSessionAt keeps the record's lastEnvTs when a caller does not pass one", async () => {
    const r = await rig();
    const { trackSessionAt } = await import("./hook");
    await r.writeRecord({ op: "update", lastEvent: "working", blob: "b", lastEnvTs: 1_900_000_000_000 });
    await trackSessionAt(r.sessionsDir, SID, "update", 0, "working", "b2", "m", "l", "", "codex");
    expect((await r.readRec()).lastEnvTs).toBe(1_900_000_000_000);
    await trackSessionAt(r.sessionsDir, SID, "update", 0, "working", "b3", "m", "l", "", "codex", undefined, undefined, undefined,
      undefined, undefined, undefined, false, 1, undefined, false, undefined, undefined, undefined, false, 1_900_000_000_500);
    expect((await r.readRec()).lastEnvTs).toBe(1_900_000_000_500);
  });
});

describe("atomicWrite (the courier and the sweep rewrite one record in one process)", () => {
  test("two overlapping in-process writes to one record never leave a mixed file", async () => {
    const { atomicWrite } = await import("./shared");
    const dir = await mkdtemp(join(tmpdir(), "nomo-atomic-"));
    dirs.push(dir);
    const path = join(dir, "rec.json");
    const long = JSON.stringify({ who: "long", pad: "x".repeat(20_000) });
    const short = JSON.stringify({ who: "short" });
    for (let i = 0; i < 40; i++) {
      const results = await Promise.allSettled([atomicWrite(path, long, 0o600), atomicWrite(path, short, 0o600)]);
      expect(results.map((r) => r.status)).toEqual(["fulfilled", "fulfilled"]);
      const text = await readFile(path, "utf8");
      expect([long, short]).toContain(text);
    }
    expect((await readdir(dir)).filter((n) => n.endsWith(".tmp"))).toEqual([]);
  });
});

describe("who holds the watchdog pidfile, and are they live", () => {
  /** A live process whose command line names cc-watchdog — what `ps` shows for a real helper. */
  const fakeWatchdog = () => Bun.spawn([process.execPath, "-e", "await Bun.sleep(30000)", "fake-cc-watchdog"], { stdout: "ignore", stderr: "ignore" });
  /** A live process that is NOT a watchdog: a recycled pid. */
  const stranger = () => Bun.spawn(["sleep", "30"], { stdout: "ignore", stderr: "ignore" });

  test("after the write: a successor is made sure of exactly when nobody live will drain the frame", async () => {
    const r = await rig();
    let ensured = 0;
    const env = { ...r.env, ensureHelper: () => { ensured++; } };
    const helper = { confirmed: true, version: PLUGIN_VERSION, pid: process.pid };
    const pidfile = join(r.dir, "watchdog.pid");
    const send = () => sendHookFrame(CONFIG, envelope("update"), { agent: "claude", event: "x", helper }, env);
    const watchdog = fakeWatchdog();
    const recycled = stranger();
    try {
      const cases: [string, string | null, number][] = [
        ["the confirmed helper still holds it", `${process.pid} ${PLUGIN_VERSION}`, 0],
        ["it let go (idle exit) between the check and the write", null, 1],
        ["it names a dead pid", `999999 ${PLUGIN_VERSION}`, 1],
        ["another live watchdog already took over", `${watchdog.pid} ${PLUGIN_VERSION}`, 0],
        ["another live process that is not a watchdog (a recycled pid)", `${recycled.pid} ${PLUGIN_VERSION}`, 1],
      ];
      for (const [label, text, expected] of cases) {
        ensured = 0;
        if (text === null) await rm(pidfile, { force: true }); else await writeFile(pidfile, text);
        expect(await send()).toBe("queued");
        expect([label, ensured]).toEqual([label, expected]);
      }
    } finally {
      watchdog.kill();
      recycled.kill();
    }
  });

  test("successorHoldsPidfile: true only for ANOTHER live watchdog", async () => {
    const { successorHoldsPidfile } = await import("../entries/cc-watchdog");
    const r = await rig();
    const pidPath = join(r.dir, "watchdog.pid");
    const watchdog = fakeWatchdog();
    const recycled = stranger();
    try {
      await writeFile(pidPath, `${process.pid} 2.5.4`);
      expect(successorHoldsPidfile({ pidPath })).toBe(false); // ourselves
      await writeFile(pidPath, `${watchdog.pid} 2.5.4`);
      expect(successorHoldsPidfile({ pidPath })).toBe(true);
      await writeFile(pidPath, `${recycled.pid} 2.5.4`);
      expect(successorHoldsPidfile({ pidPath })).toBe(false);
      await writeFile(pidPath, "999999 2.5.4");
      expect(successorHoldsPidfile({ pidPath })).toBe(false);
      await rm(pidPath);
      expect(successorHoldsPidfile({ pidPath })).toBe(false);
    } finally {
      watchdog.kill();
      recycled.kill();
    }
  });
});
