// TR: Outbox and courier — ledger wave-2 fills (checklist TR-12/13, TR-24, TR-35, TR-51, TR-154, TR-155, WDB-63).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readdirSync, renameSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { ENGINE, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const toolUse = (sid = "s1") => ({ session_id: sid, hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" });
/** Uploads a hook or the courier made (the helper's own beats carry x-cc-role). */
const hookPosts = (sb: Sandbox) => sb.relay.find("POST /v1/cc/event").filter((r) => r.headers["x-cc-role"] === undefined);
const postsFor = (sb: Sandbox, sid: string) => sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === sid);

interface FrameSpec { sessionId: string; op?: string; prio?: number; writtenAt?: number; n?: number; blob?: string | null; label?: string }
/** One frame file written the way a hook writes it (temp name, then rename). The blob seals `label`. */
async function writeFrame(sb: Sandbox, f: FrameSpec): Promise<string> {
  const writtenAt = f.writtenAt ?? Date.now();
  const op = f.op ?? "update";
  const prio = f.prio ?? 0;
  const blob = f.blob === null ? undefined : f.blob ?? await sb.phone.seal({ status: "working", label: f.label ?? `${f.sessionId}${f.n ?? 0}` });
  const body = { v: 2, sessionId: f.sessionId, op, prio, ts: writtenAt, ...(blob === undefined ? {} : { blob }) };
  const name = `${writtenAt}-1-${f.n ?? 0}.json`;
  const tmp = sb.write(`outbox/${name}.x`, {
    v: 1, sessionId: f.sessionId, op, prio, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse", version: PLUGIN_VERSION, writtenAt, body,
  });
  renameSync(tmp, sb.path(`outbox/${name}`));
  return name;
}

/** A live stand-in helper holding watchdog.pid, so a hook (NOMO_SKIP_WATCHDOG unset) confirms it and queues. */
function standInHelper(sb: Sandbox): void {
  const p = sb.liveProcess("bun /opt/nomo/dist/cc-watchdog.mjs");
  sb.write("watchdog.pid", `${p.pid} ${PLUGIN_VERSION}`);
}
const withHelper = { NOMO_SKIP_WATCHDOG: undefined };

spec("BS-TR-96", "a dead session with two important frames still queued is ended only after both are answered: update, update, end, row deleted", { timeoutMs: 45_000 }, async (sb) => {
  const t0 = Date.now();
  await writeFrame(sb, { sessionId: "s1", prio: 1, writtenAt: t0 - 2000, n: 0 });
  await writeFrame(sb, { sessionId: "s1", prio: 1, writtenAt: t0 - 1000, n: 1 });
  sb.record("s1", { pid: await sb.deadPid(), lastEvent: "needsAttention", prio: 1 });
  // Frames crawl (2 s each, and an important frame never passes another); the reap's end does not.
  sb.relay.on("POST /v1/cc/event", (req) => (req.json?.op === "update" && req.headers["x-cc-role"] === undefined ? { delayMs: 2000 } : undefined));
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => postsFor(sb, "s1").some((r) => r.json.op === "end") && !sb.file("sessions/s1.json").exists, { what: "the reap's end", timeoutMs: 20_000 });

  const posts = postsFor(sb, "s1");
  expect(posts.map((r) => r.json.op)).toEqual(["update", "update", "end"]);
  expect(posts[2]!.at).toBeGreaterThanOrEqual(posts[1]!.at + 2000); // after the second frame's answer
  expect(sb.relay.sessions.has("s1")).toBe(false); // the hard delete came last: no phantom row
});

let seq = 0;
/** Hold uploads of session "s" open until released, one gate per sealed label. */
function gates(sb: Sandbox, held: string[]) {
  const open = new Map(held.map((l) => { let release!: () => void; const p = new Promise<void>((r) => { release = r; }); return [l, { p, release }] as const; }));
  sb.relay.on("POST /v1/cc/event", async (r) => {
    if (r.headers["x-cc-role"] || r.json?.sessionId !== "s" || !r.json.blob) return undefined;
    await open.get((await sb.phone.open(r.json.blob)).label)?.p;
    return undefined;
  });
  return (label: string) => open.get(label)!.release();
}
const arrivals = async (sb: Sandbox) => Promise.all(hookPosts(sb).filter((r) => r.json?.sessionId === "s")
  .map(async (r) => (r.json.blob ? (await sb.phone.open(r.json.blob)).label : "end")));

spec("BS-TR-97", "an end that carries a blob (a hook SessionEnd) passes a plain frame still on its way, unlike a blob-less end", async (sb) => {
  const release = gates(sb, ["P1"]);
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await writeFrame(sb, { sessionId: "s", label: "P1", writtenAt: Date.now() + seq++, n: 0 });
  await sb.waitFor(async () => (await arrivals(sb)).length === 1, { what: "P1 on its way" });

  await writeFrame(sb, { sessionId: "s", op: "end", label: "E", writtenAt: Date.now() + seq++, n: 1 });
  await sb.waitFor(async () => (await arrivals(sb)).length === 2, { what: "the blob-bearing end sent past the unanswered P1" });
  const p1 = hookPosts(sb).find((r) => r.json?.sessionId === "s")!;
  expect(p1.status).toBeUndefined(); // still unanswered
  expect(await arrivals(sb)).toEqual(["P1", "E"]);
  release("P1");
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "an empty outbox" });
});

spec("BS-TR-98", "a 410 counts as a gone strike like a 404: 404 then 410 tears the pairing down, from a hook and from the courier", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const gone = (status: number) => ({ status, json: { error: "gone" } });
  sb.relay.on("POST /v1/cc/event", gone(404), gone(410));
  const first = await sb.run("cc-status", { stdin: toolUse() });
  expect(first.stderr).toBe("");
  expect(sb.file("gone-strikes").text).toBe(JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n: 1 }));
  expect(sb.file("config.json").exists).toBe(true);
  const second = await sb.run("cc-status", { stdin: toolUse() });
  expect(second.exitCode).toBe(0);
  expect(second.stderr).toContain("(HTTP 410)");
  expect([sb.file("config.json").exists, sb.file("gone-strikes").exists]).toEqual([false, false]);

  // The courier: its first frame 404s, the next 410s → torn down, every frame dropped.
  sb.write("config.json", sb.pairing);
  sb.relay.on("POST /v1/cc/event", gone(404), gone(410));
  for (const [n, sessionId] of ["a", "b", "c"].entries()) await writeFrame(sb, { sessionId, n, writtenAt: Date.now() - 3000 + n });
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.ls("outbox")).toEqual([]);
  expect([sb.file("config.json").exists, sb.file("gone-strikes").exists]).toEqual([false, false]);
});

spec("BS-TR-99", "each new stuck episode traces once more: a newer oldest-stuck frame after the reported one gets its own outbox-stuck line", async (sb) => {
  standInHelper(sb);
  const now = Date.now();
  const a = await writeFrame(sb, { sessionId: "old", writtenAt: now - 30_000, n: 0 });
  await sb.run("cc-status", { stdin: toolUse(), env: withHelper });
  await sb.run("cc-status", { stdin: toolUse(), env: withHelper });
  expect(sb.trace("outbox-stuck")).toHaveLength(1);
  expect(hookPosts(sb)).toHaveLength(2);

  // The reported file is gone; a newer one is stuck now: a new episode.
  rmSync(sb.path(`outbox/${a}`));
  await writeFrame(sb, { sessionId: "old", writtenAt: now - 20_000, n: 1 });
  await sb.run("cc-status", { stdin: toolUse(), env: withHelper });
  const lines = sb.trace("outbox-stuck");
  expect(lines).toHaveLength(2);
  expect(lines[1]).toMatchObject({ event: "outbox-stuck", stuck: 1, files: 1 });
  expect(sb.file("outbox-stuck").text.trim()).toBe(String(now - 20_000));
  expect(hookPosts(sb)).toHaveLength(3);
  expect(sb.file("outbox-fallbacks").text).toBe("stuck\nstuck\nstuck\n");
});

spec("BS-TR-100", "a hook whose state dir is reached through a link writes no frame and no fallback line, and uploads directly", async (sb) => {
  standInHelper(sb);
  const link = join(sb.root, "state-link");
  symlinkSync(sb.ccDir, link);
  const r = await sb.run("cc-status", { stdin: toolUse("l1"), env: { ...withHelper, NOMO_CC_DIR: link } });
  expect(r.exitCode).toBe(0);
  // TypeScript uploads directly and writes its record through the link. The Rust engine uses no state dir
  // reached through a link at all (plan D93, BS-NEW-124): nothing is sent and nothing written.
  const throughLink = ENGINE === "ts";
  expect(hookPosts(sb).filter((q) => q.json?.sessionId === "l1")).toHaveLength(throughLink ? 1 : 0);
  expect(existsSync(sb.path("outbox")) ? sb.ls("outbox") : []).toEqual([]);
  expect(sb.file("outbox-fallbacks").exists).toBe(false);
  expect(sb.file("sessions/l1.json").exists).toBe(throughLink);

  // Control: the same hook on the real path queues its frame.
  await sb.run("cc-status", { stdin: toolUse("l2"), env: withHelper });
  expect(hookPosts(sb).filter((q) => q.json?.sessionId === "l2")).toEqual([]);
  expect(sb.ls("outbox")).toHaveLength(1);
});

spec("BS-TR-101", "the courier stands down when the state dir or outbox/ is reached through a link: nothing read, sent or deleted, outbox-untrusted names it", async (sb) => {
  const a = await writeFrame(sb, { sessionId: "a", n: 0 });
  const b = await writeFrame(sb, { sessionId: "b", n: 1 });
  const files = () => Object.fromEntries(sb.ls("outbox").map((n) => [n, sb.file(`outbox/${n}`).text]));
  const before = files();
  expect(Object.keys(before)).toEqual([a, b].sort());

  const link = join(sb.root, "state-link");
  symlinkSync(sb.ccDir, link);
  await sb.helper.sweepOnce({ env: { ...quiet, NOMO_CC_DIR: link } });
  expect(hookPosts(sb)).toEqual([]);
  expect(files()).toEqual(before);
  // TypeScript's helper runs and its courier says so; a Rust helper never starts in a state dir reached
  // through a link (plan D93, BS-NEW-124), so it writes no line at all.
  const linkLine = ENGINE === "ts" ? ["state:link"] : [];
  expect(sb.trace("outbox-untrusted").map((l) => l.problem)).toEqual(linkLine);

  // outbox/ itself a link to a real folder elsewhere: its frames are never touched.
  const real = join(sb.root, "real-outbox");
  renameSync(sb.path("outbox"), real);
  symlinkSync(real, sb.path("outbox"));
  await sb.helper.sweepOnce({ env: quiet });
  expect(hookPosts(sb)).toEqual([]);
  expect(readdirSync(real).sort()).toEqual([a, b].sort());
  expect(sb.trace("outbox-untrusted").map((l) => l.problem)).toEqual([...linkLine, "outbox:link"]);

  // Control: a real folder again on the real path, and the owner's helper drains it.
  rmSync(sb.path("outbox"));
  renameSync(real, sb.path("outbox"));
  await sb.helper.sweepOnce({ env: quiet });
  expect(hookPosts(sb).map((r) => r.json.sessionId).sort()).toEqual(["a", "b"]);
});

spec("BS-TR-102", "a dead reader's .reading claim that is a link is adopted and removed, never followed: its target is neither counted nor touched", async (sb) => {
  const secret = sb.write(join(sb.root, "elsewhere", "secret"), "switch\nroot:*:0:0:secret\n");
  symlinkSync(secret, sb.path(`outbox-fallbacks.${await sb.deadPid()}.reading.0`));
  sb.write("outbox-fallbacks", "stuck\nnot-a-reason\n");
  await sb.helper.sweepOnce({ env: quiet });

  const stats = sb.trace("outbox-stats");
  expect(stats).toHaveLength(1);
  expect(stats[0]!.fallbacks).toEqual({ stuck: 1 });
  expect(sb.file("session-trace.log").text).not.toContain("secret");
  expect(sb.file(secret).text).toBe("switch\nroot:*:0:0:secret\n");
  expect(sb.ls("").filter((n) => n.startsWith("outbox-fallbacks"))).toEqual([]);
});

spec("BS-TR-400", "the one-time greet beat stands down while the courier still owns the session: no greet before the hook's frame is answered, nothing stale (D38)", { env: { NOMO_OUTBOX: "force" }, timeoutMs: 30_000 }, async (sb) => {
  // A real hook queues the session's start frame and writes its record; no helper runs yet.
  await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "SessionStart", source: "startup", cwd: "/tmp/p", transcript_path: "" } });
  expect(sb.ls("outbox")).toHaveLength(1);
  expect(sb.file("sessions/s1.json").exists).toBe(true);
  // The relay judges the courier's upload only after 1.5 s, so the helper's first sweeps find a record whose
  // frame is still undelivered (and a greet sent meanwhile would make that frame arrive stale).
  let frameJudgedAt = 0;
  sb.relay.on("POST /v1/cc/event", async (req) => {
    if (req.headers["x-cc-role"] === undefined) { await Bun.sleep(1500); frameJudgedAt = Date.now(); }
    return undefined; // the normal worker answer, ordering included
  });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  const greet = await sb.waitFor(() => postsFor(sb, "s1").find((r) => r.headers["x-cc-role"] === "watchdog" && r.status !== undefined), { what: "the greet beat for s1, answered" });
  await Bun.sleep(300); // a few more sweeps: the greet is one-time
  const frames = hookPosts(sb).filter((r) => r.json?.sessionId === "s1");
  expect(frames.map((r) => r.json.op)).toEqual(["start"]);
  expect(frameJudgedAt).toBeGreaterThan(0);
  expect(greet.at).toBeGreaterThanOrEqual(frameJudgedAt); // no greet while the frame was undelivered
  expect(postsFor(sb, "s1").filter((r) => r.headers["x-cc-role"] === "watchdog")).toHaveLength(1);
  const dropped = (reply: unknown) => (typeof reply === "object" && reply !== null && "dropped" in reply ? reply.dropped : null);
  await Promise.all(postsFor(sb, "s1").map((r) => sb.relay.answered(r)));
  expect(postsFor(sb, "s1").map((r) => [r.status, dropped(r.reply)])).toEqual([[200, null], [200, null]]);
});

spec("BS-TR-403", "the undelivered-done net stands down while the hook's own done frame is in the outbox, even before the courier has seen it (D77)", { timeoutMs: 60_000 }, async (sb) => {
  // NOMO_TEST_COURIER_GATES: `sweep` pauses the helper loop right before the sweep, `plan` pauses a courier
  // scan before it plans (each writes `<point>.waiting`, removed once the step has run).
  const gates = sb.path("~/gates");
  mkdirSync(gates);
  const gate = (p: string) => `${gates}/${p}`;
  const waiting = (p: string) => sb.file(gate(`${p}.waiting`)).exists;
  // A done the relay never got (donePending), long past the 4 s grace.
  const blob = await sb.phone.seal({ status: "done", label: "s1" });
  sb.record("s1", { op: "done", lastEvent: "done", sentDone: true, donePending: true, blob, ts: Date.now() - 30_000 });
  sb.write(gate("sweep"), "");
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "60000", NOMO_TEST_COURIER_GATES: gates } });
  await sb.waitFor(() => waiting("sweep"), { what: "the first sweep, paused" });
  // The hook's done frame lands after the courier's pre-sweep scan; the courier has not planned it yet.
  sb.write(gate("plan"), "");
  await writeFrame(sb, { sessionId: "s1", op: "done", blob });
  await sb.waitFor(() => waiting("plan"), { what: "the courier's scan of the new frame, paused" });
  rmSync(gate("sweep"));
  await sb.waitFor(() => !waiting("sweep"), { what: "the sweep to finish" });
  rmSync(gate("plan"));
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "the courier to deliver the frame" });

  expect(postsFor(sb, "s1").filter((r) => r.headers["x-cc-role"] === "watchdog")).toEqual([]); // no re-sent done
  const frames = hookPosts(sb).filter((r) => r.json?.sessionId === "s1");
  expect(frames.map((r) => [r.json.op, r.status, (r.reply as { dropped?: string } | undefined)?.dropped ?? null])).toEqual([["done", 200, null]]);
});

spec("BS-TR-410", "the greet stands down for a record a hook has just written, before its frame lands: the hook's own frame is never beaten (D38)", { timeoutMs: 60_000 }, async (sb) => {
  // NOMO_TEST_COURIER_GATES `sweep` pauses the helper loop right before its sweep (`sweep.waiting` while held).
  const gates = sb.path("~/gates");
  mkdirSync(gates);
  const gate = (p: string) => `${gates}/${p}`;
  const waiting = (p: string) => sb.file(gate(`${p}.waiting`)).exists;
  sb.write(gate("sweep"), "");
  // A fresh helper: the pairing is new to it, so its first sweep owes the session a greet.
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "60000", NOMO_TEST_COURIER_GATES: gates } });
  await sb.waitFor(() => waiting("sweep"), { what: "the first sweep, paused" });
  // A hook mid-run (plan 3.5 step 8): its record is written, its frame not yet. The sweep lands in that gap.
  const t = Date.now();
  const blob = await sb.phone.seal({ status: "working", label: "s1" });
  sb.record("s1", { op: "start", lastEvent: "sessionStart", prio: 0, blob, ts: t, lastEnvTs: t });
  rmSync(gate("sweep"));
  await sb.waitFor(() => !waiting("sweep"), { what: "the sweep to finish" });
  // Now the hook's frame lands, with the ts it sealed before the sweep ran.
  await writeFrame(sb, { sessionId: "s1", op: "start", blob, writtenAt: t });
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "the courier to deliver the frame" });
  await Promise.all(postsFor(sb, "s1").map((r) => sb.relay.answered(r)));

  expect(postsFor(sb, "s1").filter((r) => r.headers["x-cc-role"] === "watchdog")).toEqual([]); // no greet in the gap
  const frames = hookPosts(sb).filter((r) => r.json?.sessionId === "s1");
  expect(frames.map((r) => [r.json.op, r.status, (r.reply as { dropped?: string } | undefined)?.dropped ?? null])).toEqual([["start", 200, null]]);
  expect(sb.relay.sessions.get("s1")).toEqual({ lastTs: t, ended: false });
});
