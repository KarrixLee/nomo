// WDB: Heartbeats (stale, waiting, greet) — the helper re-posts a live session's stored blob verbatim: after
// 5 quiet minutes (per session), every 5 s while waiting on the user (one clock for the whole pairing), and
// once per pairing per helper run (the greet), never more than one per session per sweep.
import { expect } from "bun:test";
import { utimesSync } from "node:fs";
import { expectJson, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
const sealed = (sb: Sandbox, status = "working") =>
  sb.phone.seal({ status, title: "T", machine: "Test Mac", label: "proj", pluginVersion: PLUGIN_VERSION });
const postsFor = (sb: Sandbox, ...ids: string[]) => sb.relay.find("POST /v1/cc/event").filter((r) => ids.includes(r.json.sessionId));

/** A running helper that has already delivered this pairing's one-shot greet (BS-WDB-21) for a fresh
 *  session "g", so the stale and waiting clocks can be watched on their own. The greet is claimed only by
 *  a greet POST of its own; without this the session under test would also get the greet. */
async function greetedHelper(sb: Sandbox, poll: number, env: Record<string, string> = {}): Promise<void> {
  sb.record("g", { ts: Date.now(), blob: await sealed(sb) });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(poll), ...env } });
  await sb.waitFor(() => postsFor(sb, "g").length === 1, { what: "the greet for g" });
}

spec("BS-WDB-19", "a session quiet for 6 minutes gets one heartbeat of its stored blob, on a 5 s budget, then none for 5 minutes", { entries: ["cc-watchdog"] }, async (sb) => {
  await greetedHelper(sb, 100);
  const blob = await sealed(sb);
  let slow = 1; // s1's first answer comes after 3 s: slower than the default 2 s budget
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.sessionId === "s1" && slow-- > 0 ? { delayMs: 3000 } : undefined));
  const path = sb.record("s1", { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 6 * MIN, blob });
  const before = sb.file(path).text;
  const t0 = Date.now();
  const beat = await sb.waitFor(() => postsFor(sb, "s1")[0], { what: "s1's heartbeat" });
  await sb.waitFor(() => beat.status, { what: "the heartbeat's answer", timeoutMs: 5000 });
  await Bun.sleep(1000); // ~10 more sweeps

  expect(postsFor(sb, "s1")).toHaveLength(1);
  expectJson(beat.json, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob });
  expect(beat.json.ts).toBeGreaterThanOrEqual(t0);
  expect(beat.abortedAt).toBeUndefined(); // the 3 s answer was waited for
  expect(beat.status).toBe(200);
  expect(sb.file(path).text).toBe(before);
});

spec("BS-WDB-20", "waiting sessions share one 5 s heartbeat clock for the whole pairing; each sweep waits a poll interval after its work", { entries: ["cc-watchdog"] }, async (sb) => {
  const POLL = 100;
  const SCALE = 0.1; // NOMO_TIME_SCALE: the 5 s waiting-beat clock becomes 500 ms; the 30 s window 3 s
  await greetedHelper(sb, POLL, { NOMO_TIME_SCALE: String(SCALE) });
  const blob = await sealed(sb, "needsAttention");
  for (const id of ["n1", "n2"]) sb.record(id, { lastEvent: "needsAttention", op: "update", prio: 1, ts: Date.now() - 10_000, blob });
  // A dead session whose end keeps failing is re-posted every sweep: its spacing shows the cadence.
  sb.record("pace", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.sessionId === "pace" ? { status: 500, delayMs: 300 } : undefined));
  await Bun.sleep(30_000 * SCALE);
  await sb.helper.stop();

  const beats = postsFor(sb, "n1", "n2");
  expect(beats.length).toBeGreaterThanOrEqual(2);
  expect(beats.length).toBeLessThanOrEqual(30 / 5 + 1); // one clock for both sessions, never one each
  for (const b of beats) expectJson(b.json, { v: 2, sessionId: b.json.sessionId, op: "update", prio: 1, ts: expect.any(Number), blob });
  for (let i = 1; i < beats.length; i++) expect(beats[i]!.at - beats[i - 1]!.at).toBeGreaterThanOrEqual(5_000 * SCALE - 10);

  const pace = postsFor(sb, "pace");
  expect(pace.length).toBeGreaterThan(3);
  for (let i = 1; i < pace.length; i++) expect(pace[i]!.at - pace[i - 1]!.at).toBeGreaterThanOrEqual(300 + POLL - 10);
});

spec("BS-WDB-21", "the first session a helper sees gets one greet beat, retried until it lands, then never again", async (sb) => {
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await Bun.sleep(500); // sweeps with no sessions leave the greet unclaimed
  const blob = await sealed(sb);
  let failures = 2;
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.sessionId === "s1" && failures-- > 0 ? { status: 500 } : undefined));
  sb.record("s1", { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 2_000, blob });
  await sb.waitFor(() => postsFor(sb, "s1").length === 3, { what: "the greet, after two failures" });
  await Bun.sleep(1000);

  const posts = await Promise.all(postsFor(sb, "s1").map((r) => sb.relay.answered(r)));
  expect(posts.map((r) => r.status)).toEqual([500, 500, 200]);
  for (const p of posts) expectJson(p.json, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob });
});

spec("BS-WDB-424", "a session held off in the sweep that claims the greet (its record still inside the hook's send window) is greeted once the window passes; then neither is greeted again (NOM-346)", async (sb) => {
  const blob = await sealed(sb);
  // `held`'s file reads as written 3 s from now, so the 4 s send window (an absolute distance) holds its
  // greet off for ~7 s, however slowly the helper starts; `ready`'s was written long ago, so its greet
  // lands in the first sweep and claims the pairing.
  const held = sb.record("held", { lastEvent: "working", op: "update", prio: 0, ts: Date.now(), blob });
  const ready = sb.record("ready", { lastEvent: "working", op: "update", prio: 0, ts: Date.now(), blob });
  const soon = new Date(Date.now() + 3_000);
  const longAgo = new Date(Date.now() - 60_000);
  utimesSync(held, soon, soon);
  utimesSync(ready, longAgo, longAgo);
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => postsFor(sb, "ready").length === 1, { what: "the greet for ready" });
  expect(postsFor(sb, "held")).toEqual([]);
  await sb.waitFor(() => postsFor(sb, "held").length === 1, { what: "the greet still owed to held" });
  await Bun.sleep(500);

  expect(postsFor(sb, "ready", "held").map((r) => r.json.sessionId).sort()).toEqual(["held", "ready"]);
  for (const r of postsFor(sb, "ready", "held")) expect(r.headers["x-cc-role"]).toBe("watchdog");
});

spec("BS-WDB-22", "no heartbeat for a session a corrective is retrying, nor for a done one", async (sb) => {
  const blob = await sealed(sb);
  sb.record("retrying", { lastEvent: "working", op: "update", ts: Date.now() - 6 * MIN, doneAttempts: 2, blob });
  sb.record("finished", { lastEvent: "done", op: "done", sentDone: true, ts: Date.now() - 6 * MIN, blob: await sealed(sb, "done") });
  await sb.helper.sweepOnce({ env: quiet });

  expect(postsFor(sb, "retrying", "finished")).toEqual([]);
});

spec("BS-WDB-23", "a heartbeat re-posts the stored blob verbatim with the watchdog headers (BS-WDB-19 setup)", async (sb) => {
  const blob = await sb.phone.seal({ status: "working", title: "T", machine: "Test Mac", label: "proj", sid: "s1", pluginVersion: PLUGIN_VERSION });
  const path = sb.record("s1", { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 6 * MIN, blob });
  const before = sb.file(path).text;
  await sb.helper.sweepOnce({ env: quiet });

  const [beat, ...more] = postsFor(sb, "s1");
  expect(more).toEqual([]);
  expectJson(beat!.json, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob });
  expect(beat!.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret,
    "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on", "x-cc-role": "watchdog",
  });
  expect(sb.file(path).text).toBe(before);
});
