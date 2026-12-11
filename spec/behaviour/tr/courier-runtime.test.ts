// TR: Courier — runtime inside the helper (checklist TR-37…TR-51).
//
// Frames are written by the case straight into `outbox/` (as a hook would, temp + rename) and the real
// helper uploads them: once with `--sweep-once`, or long-running when the case needs fs.watch or time.
import { expect } from "bun:test";
import { chmodSync, mkdirSync, readdirSync, renameSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { OS_TAG, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;

interface FrameSpec { sessionId: string; op?: string; prio?: number; writtenAt?: number; ts?: number; n?: number; pairingId?: string; version?: string; blob?: string | null; held?: boolean }

/** Write one frame file the way a hook does (temp name, then rename into place). Returns its name and body. */
async function writeFrame(sb: Sandbox, f: FrameSpec): Promise<{ name: string; body: Record<string, unknown> }> {
  const writtenAt = f.writtenAt ?? Date.now();
  const op = f.op ?? "update";
  const prio = f.prio ?? 0;
  const blob = f.blob === null ? undefined : f.blob ?? await sb.phone.seal({ status: "working", sid: f.sessionId, n: f.n ?? 0 });
  const body = { v: 2, sessionId: f.sessionId, op, prio, ts: f.ts ?? writtenAt, ...(blob === undefined ? {} : { blob }) };
  const name = `${writtenAt}-1-${f.n ?? 0}${f.held ? ".held" : ""}.json`;
  const tmp = sb.write(`outbox/${name}.x`, {
    v: 1, sessionId: f.sessionId, op, prio, pairingId: f.pairingId ?? TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse",
    version: f.version ?? PLUGIN_VERSION, writtenAt, body,
  });
  renameSync(tmp, sb.path(`outbox/${name}`));
  return { name, body };
}

/** Uploads the courier made (hook frames carry no x-cc-role; the helper's own beats do). */
const courierPosts = (sb: Sandbox) => sb.relay.find("POST /v1/cc/event").filter((r) => r.headers["x-cc-role"] === undefined);

/** The courier's first `n` uploads fail with 503; everything else gets the worker's normal answer. (Only
 *  courier uploads count: the helper's own beats — e.g. for a TUI discovery happens to see — must not.) */
function failFirst(sb: Sandbox, n: number) {
  sb.relay.on("POST /v1/cc/event", (r) => (r.headers["x-cc-role"] === undefined && n-- > 0 ? { status: 503, json: { error: "busy" } } : undefined));
}

spec("BS-TR-14", "the helper uploads what a previous helper left, byte for byte under the frame's version, then new frames via fs.watch alone", async (sb) => {
  const a = await writeFrame(sb, { sessionId: "a", version: "2.5.3", n: 0 });
  const b = await writeFrame(sb, { sessionId: "b", n: 1 });
  const files = { a: sb.file(`outbox/${a.name}`).text, b: sb.file(`outbox/${b.name}`).text };
  // A sweep only every minute: anything sent sooner was noticed by watching the folder.
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "60000" } });
  await sb.waitFor(() => courierPosts(sb).length === 2 && sb.ls("outbox").length === 0, { what: "the two left frames uploaded and deleted" });

  for (const [sid, text, version] of [["a", files.a, "2.5.3"], ["b", files.b, PLUGIN_VERSION]] as const) {
    const post = courierPosts(sb).find((r) => r.json.sessionId === sid)!;
    expect(post.text).toBe(JSON.stringify(JSON.parse(text).body));
    expect(post.headers["content-type"]).toBe("application/json");
    expect(Object.fromEntries(Object.entries(post.headers).filter(([k]) => k.startsWith("x-cc-")))).toEqual({
      "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret, "x-cc-version": version, "x-cc-os": OS_TAG, "x-cc-approvals": "on",
    });
  }

  const t0 = Date.now();
  const c = await writeFrame(sb, { sessionId: "c", n: 2 });
  const post = await sb.waitFor(() => courierPosts(sb)[2], { what: "the new frame's upload", timeoutMs: 5000 });
  expect(post.json).toEqual(c.body);
  expect(post.at - t0).toBeLessThan(5000); // long before the next sweep
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "the new frame deleted" });
});

spec("BS-TR-17", "wrong-pairing and expired frames are deleted unsent (owed for start/update), no config deletes all, a garbled config deletes nothing", async (sb) => {
  const now = Date.now();
  const blobs: Record<string, string> = {};
  for (const sid of ["wrong", "expired", "expdone"]) blobs[sid] = await sb.phone.seal({ status: "working", sid });
  sb.record("wrong", { blob: blobs.wrong });
  sb.record("expired", { blob: blobs.expired, ts: now - 11 * MIN });
  sb.record("expdone", { blob: blobs.expdone, op: "done", ts: now - 11 * MIN });
  await writeFrame(sb, { sessionId: "wrong", blob: blobs.wrong, pairingId: "ffffffffffffffffffffffffffffffff", n: 0 });
  await writeFrame(sb, { sessionId: "expired", blob: blobs.expired, writtenAt: now - 11 * MIN, n: 1 });
  await writeFrame(sb, { sessionId: "expdone", op: "done", blob: blobs.expdone, writtenAt: now - 11 * MIN, n: 2 });
  await sb.helper.sweepOnce({ env: quiet });

  expect(courierPosts(sb)).toEqual([]);
  expect(sb.ls("outbox")).toEqual([]);
  // Owed = marked updatePending, which the same sweep's debt net pays at once: it re-sends the record.
  const resent = sb.relay.find("POST /v1/cc/event").filter((r) => r.headers["x-cc-role"] === "watchdog" && r.json.sessionId in blobs);
  expect(resent.map((r) => [r.json.sessionId, r.json.blob]).sort()).toEqual([["expired", blobs.expired], ["wrong", blobs.wrong]]);
  expect(sb.trace("pending-update").map((l) => l.sessionId).sort()).toEqual(["expired", "wrong"]);

  // A config.json that exists but does not parse (half-written): nothing sent, nothing deleted.
  sb.write("config.json", "{\"url\":");
  const kept = await writeFrame(sb, { sessionId: "k", n: 3 });
  await sb.helper.sweepOnce({ env: quiet });
  expect(courierPosts(sb)).toEqual([]);
  expect(sb.ls("outbox")).toEqual([kept.name]);
  // Fixed: it goes out.
  sb.write("config.json", sb.pairing);
  await sb.helper.sweepOnce({ env: quiet });
  expect(courierPosts(sb).map((r) => r.json)).toEqual([kept.body]);

  // No config.json at all: unpaired, every frame is deleted unsent.
  await writeFrame(sb, { sessionId: "x", n: 4 });
  await writeFrame(sb, { sessionId: "y", op: "end", blob: null, n: 5 });
  rmSync(sb.path("config.json"));
  await sb.helper.sweepOnce({ env: quiet });
  expect(courierPosts(sb)).toHaveLength(1);
  expect(sb.ls("outbox")).toEqual([]);
});

spec("BS-TR-18", "a scan cleans old temp files and day-old unknown frames, and never touches anything else", async (sb) => {
  const now = Date.now();
  const oldTmp = `${now - 2 * MIN}-1-0.json.1.0.tmp`;
  const youngTmp = `${now - 1000}-1-1.json.1.1.tmp`;
  const freshUnknown = `${now - 23 * 60 * MIN}-1-0.json`;
  const staleUnknown = `${now - 25 * 60 * MIN}-1-1.json`;
  sb.write(`outbox/${oldTmp}`, "{");
  sb.write(`outbox/${youngTmp}`, "{");
  sb.write("outbox/foo.txt", "mine");
  sb.write("outbox/2024-notes.json", "{}");
  sb.write(`outbox/${freshUnknown}`, { v: 2, sessionId: "u" });
  sb.write(`outbox/${staleUnknown}`, { v: 2, sessionId: "u" });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.ls("outbox")).toEqual([freshUnknown, youngTmp, "2024-notes.json", "foo.txt"].sort());
  expect(courierPosts(sb)).toEqual([]);
});

spec("BS-TR-22", "a failed end is held and retried no sooner than 5 s later; a 401 is not held; a held end expires after an hour", { timeoutMs: 40_000 }, async (sb) => {
  // 503 → held; the retry (≥ 5 s later) gets the worker's normal answer.
  failFirst(sb, 1);
  const end = await writeFrame(sb, { sessionId: "e", op: "end", n: 0 });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  const held = end.name.replace(/\.json$/, ".held.json");
  await sb.waitFor(() => sb.ls("outbox").includes(held) || null, { what: "the failed end renamed .held.json" });
  expect(sb.file(`outbox/${held}`).mode).toBe("0600");
  const [first, retry] = await sb.waitFor(() => courierPosts(sb).length >= 2 && courierPosts(sb), { what: "the held end's retry", timeoutMs: 15_000 });
  expect(retry!.text).toBe(first!.text);
  expect(retry!.at - first!.at).toBeGreaterThanOrEqual(5000);
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "the delivered held end deleted" });
  await sb.helper.stop();

  // 401 is not worth a retry: deleted, not held.
  sb.relay.on("POST /v1/cc/event", { status: 401, json: { error: "unauthorized" } });
  await writeFrame(sb, { sessionId: "f", op: "end", n: 1 });
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.ls("outbox")).toEqual([]);

  // Held for more than an hour: deleted unsent.
  const before = courierPosts(sb).length;
  await writeFrame(sb, { sessionId: "g", op: "end", writtenAt: Date.now() - 61 * MIN, held: true, n: 2 });
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.ls("outbox")).toEqual([]);
  expect(courierPosts(sb)).toHaveLength(before);
});

spec("BS-TR-23", "while the courier still owns a session's done, the helper's pending-done net stands down; once the frame is gone it pays", async (sb) => {
  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });
  // The courier's upload hangs, then fails (503); nothing else is scripted.
  sb.relay.on("POST /v1/cc/event", (r) => (r.headers["x-cc-role"] ? undefined : gate.then(() => ({ status: 503, json: { error: "busy" } }))));
  const blob = await sb.phone.seal({ status: "done", sid: "d" });
  sb.record("d", { op: "done", lastEvent: "done", sentDone: true, donePending: true, blob, ts: Date.now() - 10_000 });
  await writeFrame(sb, { sessionId: "d", op: "done", blob, n: 0 });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => courierPosts(sb).length === 1 || null, { what: "the courier's done upload" });
  await Bun.sleep(600); // several sweeps with the frame on its way

  const paying = () => sb.trace("pending-done").filter((l) => l.sessionId === "d");
  expect(paying()).toEqual([]);
  release();
  await sb.waitFor(() => paying()[0], { what: "the pending-done net's re-send once the frame is gone" });
  expect(paying()[0]).toMatchObject({ outcome: "delivered" });
  expect(sb.ls("outbox")).toEqual([]);
});

spec("BS-TR-21", "an outbox the courier can no longer read stops it owning sessions, so the helper's debt net pays again", async (sb) => {
  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });
  sb.relay.on("POST /v1/cc/event", (r) => (r.headers["x-cc-role"] || r.json?.sessionId !== "s" ? undefined : gate.then(() => undefined)));
  const blob = await sb.phone.seal({ status: "working", sid: "s" });
  sb.record("s", { blob, updatePending: true, ts: Date.now() - 10_000 });
  // Two important frames: the first hangs on its way, the second waits behind it — the courier owns "s".
  await writeFrame(sb, { sessionId: "s", prio: 1, n: 0 });
  await writeFrame(sb, { sessionId: "s", prio: 1, n: 1, ts: Date.now() + 1 });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => courierPosts(sb).length === 1 || null, { what: "the first frame on its way" });
  const paying = () => sb.trace("pending-update").filter((l) => l.sessionId === "s");
  await Bun.sleep(600);
  expect(paying()).toEqual([]);

  // The folder is replaced by one nobody may read, then the upload finishes. The courier may see the rename
  // first and recreate an empty `outbox/` itself (its scan does that when the folder is gone), so create it
  // only if it is missing. Nothing else writes frames here, so the folder is empty either way. A sibling
  // folder renamed into place would not work: Windows cannot rename over an existing directory.
  renameSync(sb.path("outbox"), sb.path("outbox.moved"));
  mkdirSync(sb.path("outbox"), { recursive: true });
  expect(readdirSync(sb.path("outbox"))).toEqual([]);
  chmodSync(sb.path("outbox"), 0o000);
  try {
    release();
    await sb.waitFor(() => paying()[0], { what: "the debt net's re-send for the session it no longer sees owned" });
    expect(paying()[0]).toMatchObject({ outcome: "delivered", op: "update" });
    expect(sb.relay.find("POST /v1/cc/event").filter((r) => r.headers["x-cc-role"] === "watchdog" && r.json.blob === blob).length).toBeGreaterThan(0);
    expect(courierPosts(sb)).toHaveLength(1);
  } finally {
    chmodSync(sb.path("outbox"), 0o700);
  }
});

spec("BS-TR-24", "a helper with outbox work never takes its idle exit; after it, nothing is stranded or sent twice", { timeoutMs: 45_000 }, async (sb) => {
  const idle = { ...quiet, NOMO_IDLE_GRACE_MS: "300", NOMO_POLL_MS: "50" };
  // A held end is work: the helper outlives its idle grace until the retry lands.
  failFirst(sb, 1);
  await writeFrame(sb, { sessionId: "e", op: "end", n: 0 });
  const helper = await sb.helper.start({ env: idle });
  await Bun.sleep(2000);
  expect(sb.runs.some((r) => r.pid === helper.pid)).toBe(false); // still running, long past 300 ms idle
  const r = await helper.done;
  expect(r.exitCode).toBe(0);
  expect(courierPosts(sb)).toHaveLength(2);
  expect(sb.ls("outbox")).toEqual([]);
  expect(sb.file("watchdog.pid").exists).toBe(false);

  // Hooks keep writing while helpers come and go (each takes its idle exit; a hook that finds none
  // spawns the next): every frame reaches the relay exactly once.
  const env = { ...idle, NOMO_SKIP_WATCHDOG: undefined };
  const ids = Array.from({ length: 12 }, (_, i) => `x${i}`);
  for (const [i, sid] of ids.entries()) {
    await sb.run("cc-status", { stdin: { session_id: sid, hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: {}, cwd: "/tmp/p", transcript_path: "" }, env, parentArgv: "claude" });
    await Bun.sleep([0, 120, 260, 400][i % 4]!);
  }
  const sent = (sid: string) => sb.relay.find("POST /v1/cc/event").filter((q) => q.headers["x-cc-role"] === undefined && q.json?.sessionId === sid);
  await sb.waitFor(() => ids.every((sid) => sent(sid).length > 0) && sb.ls("outbox").length === 0, { what: "every hook frame delivered", timeoutMs: 15_000 });
  await sb.waitFor(() => !sb.file("watchdog.pid").exists, { what: "the last helper's idle exit" });
  await Bun.sleep(500); // a late duplicate from a draining helper would land here
  expect(ids.map((sid) => [sid, sent(sid).length])).toEqual(ids.map((sid) => [sid, 1]));
});

spec("BS-TR-67", "in a state dir the user does not own nothing runs (D93); with a linked lock folder the courier reads, sends, deletes and creates nothing, and says so once", async (sb) => {
  const a = await writeFrame(sb, { sessionId: "a", n: 0 });
  const b = await writeFrame(sb, { sessionId: "b", n: 1 });
  const files = () => Object.fromEntries(sb.ls("outbox").map((n) => [n, sb.file(`outbox/${n}`).text]));
  const before = files();
  expect(Object.keys(before)).toEqual([a.name, b.name].sort());

  await sb.helper.sweepOnce({ env: { ...quiet, NOMO_TEST_UID: String(process.getuid!() + 1) } });
  expect(courierPosts(sb)).toEqual([]);
  expect(files()).toEqual(before);
  expect(sb.file("outbox-locks").exists).toBe(false);
  // The helper never starts in a state dir another user owns (plan D93, BS-NEW-124): no line there at all.
  expect(sb.trace("outbox-untrusted")).toEqual([]);

  const elsewhere = join(sb.root, "elsewhere");
  mkdirSync(elsewhere);
  symlinkSync(elsewhere, sb.path("outbox-locks"));
  await sb.helper.sweepOnce({ env: quiet });
  expect(courierPosts(sb)).toEqual([]);
  expect(files()).toEqual(before);
  expect(readdirSync(elsewhere)).toEqual([]);
  expect(sb.trace("outbox-untrusted").map((l) => l.problem)).toEqual(["locks:link"]);

  // The owner's own helper, with a real folder again, drains them.
  rmSync(sb.path("outbox-locks"));
  await sb.helper.sweepOnce({ env: quiet });
  expect(courierPosts(sb).map((r) => r.json.sessionId).sort()).toEqual(["a", "b"]);
});

spec("BS-TR-69", "a malformed frame is dropped in the first scan, never sent or retried, counted as dropped.malformed and traced once", async (sb) => {
  const at = Date.now();
  const frame = (sessionId: string, over: Record<string, unknown> = {}, body: Record<string, unknown> = {}) => ({
    v: 1, sessionId, op: "update", prio: 0, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse", version: PLUGIN_VERSION,
    writtenAt: at, body: { v: 2, sessionId, op: "update", prio: 0, ts: at, blob: "AAAA", ...body }, ...over,
  });
  const bad: [string, unknown][] = [
    ["over 64 KB", frame("big", {}, { blob: "A".repeat(70 * 1024) })],
    ["a body key no envelope carries", frame("extra", {}, { pcSecret: "x" })],
    ["a version that is no plain version string", frame("ver", { version: "2.5.4\r\nx-evil: 1" })],
    ["an agent longer than 64 characters", frame("agent", { agent: "a".repeat(65) })],
  ];
  for (const [i, [, f]] of bad.entries()) sb.write(`outbox/${at}-1-${i}.json`, f);
  // Not this build's frames: another format version, and a half-written file. Left alone, not malformed.
  sb.write(`outbox/${at}-2-0.json`, { v: 2, sessionId: "next" });
  sb.write(`outbox/${at}-2-1.json`, "{\"v\":1,");
  await writeFrame(sb, { sessionId: "good", n: 9 });

  await sb.helper.sweepOnce({ env: quiet });
  expect(courierPosts(sb).map((r) => r.json.sessionId)).toEqual(["good"]);
  expect(sb.ls("outbox")).toEqual([`${at}-2-0.json`, `${at}-2-1.json`]);
  const malformed = sb.trace("outbox-malformed");
  expect(malformed).toHaveLength(1);
  expect(malformed[0]!.name).toMatch(new RegExp(`^${at}-1-[0-3]\\.json$`));
  const [stats, ...more] = sb.trace("outbox-stats");
  expect(more).toEqual([]);
  expect(stats).toMatchObject({ sent: 1 });
  expect(stats!.dropped).toEqual({ malformed: 4 });

  await sb.helper.sweepOnce({ env: quiet }); // nothing to retry
  expect(courierPosts(sb)).toHaveLength(1);
});
