// TR: Outbox and courier — ledger GAP fills (checklist TR-02, TR-17, TR-19, TR-25, TR-33, TR-42).
import { expect } from "bun:test";
import { existsSync, renameSync, rmSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const FRAME_NAME = /^(\d{13})-(\d+)-(\d+)\.json$/;
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const ev = (sid: string, e: Record<string, unknown>) => ({ session_id: sid, cwd: "/tmp/p", transcript_path: "", ...e });
const toolUse = (sid = "s1") => ev(sid, { hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" } });
/** Uploads a hook or the courier made (the helper's own beats carry x-cc-role). */
const hookPosts = (sb: Sandbox) => sb.relay.find("POST /v1/cc/event").filter((r) => r.headers["x-cc-role"] === undefined);

spec("BS-TR-130", "a 409 (pairing not claimed) is transient and retryable: strikes reset, no free mode, the update owed, the next event still posts", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { status: 409, json: { error: "pairing not claimed" } });
  // One strike already on the books: a 409 counted as gone would tear the pairing down here.
  sb.write("gone-strikes", JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n: 1 }));
  await sb.run("cc-status", { stdin: ev("s1", { hook_event_name: "UserPromptSubmit", prompt: "hi" }) });
  await sb.run("cc-status", { stdin: toolUse("s1") });

  expect(hookPosts(sb).filter((r) => r.json?.sessionId === "s1")).toHaveLength(2);
  expect(sb.file("config.json").exists).toBe(true);
  expect(sb.file("gone-strikes").exists).toBe(false);
  expect(sb.file("free-mode").exists).toBe(false);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "update", updatePending: true });

  // Retryable like 429 / 5xx; another 4xx is not owed.
  for (const [status, owed] of [[429, true], [503, true], [401, false]] as const) {
    sb.relay.on("POST /v1/cc/event", { status, json: { error: "x" } });
    const sid = `u${status}`;
    sb.record(sid, { lastEvent: "working" });
    await sb.run("cc-status", { stdin: toolUse(sid) });
    expect({ status, owed: sb.file(`sessions/${sid}.json`).json().updatePending === true }).toEqual({ status, owed });
  }
});

spec("BS-TR-131", "one hook process writing two frames (a /clear retire end and the new start) leaves two distinctly named files", { env: { NOMO_OUTBOX: "force" } }, async (sb) => {
  sb.record("old", { pid: sb.parentPid, ts: Date.now() - 1000 });
  // A titled /clear: the hook retires the predecessor (end) and surfaces the new id (start) in one run.
  const transcript = sb.claudeTranscript([{ type: "ai-title", aiTitle: "Fresh start" }]);
  const r = await sb.run("cc-status", { stdin: { ...ev("new", { hook_event_name: "SessionStart", source: "clear" }), transcript_path: transcript } });
  expect(r.exitCode).toBe(0);

  const names = sb.ls("outbox");
  expect(names).toHaveLength(2);
  const parts = names.map((n) => n.match(FRAME_NAME));
  expect(parts.every(Boolean)).toBe(true);
  expect(new Set(parts.map((m) => m![2])).size).toBe(1); // one writer…
  expect(new Set(parts.map((m) => `${m![1]}-${m![3]}`)).size).toBe(2); // …never the same name, even in one ms
  const frames = names.map((n) => sb.file(`outbox/${n}`).json());
  expect(frames.map((f) => `${f.sessionId}:${f.op}`).sort()).toEqual(["new:start", "old:end"]);
});

spec("BS-TR-132", "after the frame write, a pidfile naming a dead pid or a live non-helper gets a helper spawned; another live helper does not", { entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  const gate = join(sb.root, "tmp", "gate");
  // The replacement is a real helper, observed the same way for both engines (plan 6.3: no NOMO_RUNTIME
  // stub; as BS-TR-10); its services are off.
  const env = { ...quiet, NOMO_SKIP_WATCHDOG: undefined, NOMO_TEST_WRITE_GATE: gate };
  const confirmed = sb.liveProcess("bun /opt/nomo/dist/cc-watchdog.mjs");
  const successor = sb.liveProcess("bun /opt/nomo/dist/cc-watchdog.mjs");
  const stranger = sb.liveProcess("sleep 600"); // a recycled pid: alive, not a helper
  const dead = await sb.deadPid();
  const variants: [string, number, boolean][] = [
    ["a dead pid", dead, true],
    ["a live process that is not a helper", stranger.pid, true],
    ["another live helper took over", successor.pid, false],
  ];
  const frames = (sid: string) => hookPosts(sb).filter((r) => r.json?.sessionId === sid);
  for (const [i, [what, holder, spawned]] of variants.entries()) {
    const sid = `s${i}`;
    sb.write("watchdog.pid", `${confirmed.pid} ${PLUGIN_VERSION}`);
    const before = sb.ls("outbox");
    // The hook confirms the helper, then waits at the write gate (test seam) while the pidfile changes hands.
    const hook = sb.start("cc-status", { stdin: toolUse(sid), env });
    await sb.waitFor(() => existsSync(gate), { what: `the hook at the write gate (${what})` });
    sb.write("watchdog.pid", `${holder} ${PLUGIN_VERSION}`);
    rmSync(gate);
    expect((await hook.done).exitCode, what).toBe(0);
    // Queued, not uploaded: a direct upload always notes its fallback reason first.
    expect(sb.file("outbox-fallbacks").exists, what).toBe(false);
    if (spawned) {
      // A real helper of this build claims the pidfile, alone, and its courier delivers the frame once.
      const replacement = await sb.waitFor(() => {
        const [p, version] = (sb.file("watchdog.pid").exists ? sb.file("watchdog.pid").text : "").trim().split(/\s+/);
        const pid = Number(p);
        return pid && sb.helperProcesses().some((h) => h.pid === pid) ? { pid, version } : null;
      }, { what: `the replacement spawn (${what})` });
      expect(replacement.version, what).toBe(PLUGIN_VERSION);
      const args = sb.helperProcesses().find((h) => h.pid === replacement.pid)!.args;
      expect(args.endsWith("/cc-watchdog.mjs") || args.endsWith(" cc-watchdog"), what).toBe(true);
      expect(sb.helperProcesses().map((h) => h.pid), what).toEqual([replacement.pid]);
      await sb.waitFor(() => frames(sid).length >= 1 || null, { what: `the replacement's courier delivering the frame (${what})` });
      await Bun.sleep(200);
      expect(frames(sid), what).toHaveLength(1);
      process.kill(replacement.pid, "SIGKILL"); // the next variant starts with no real helper
      await sb.waitFor(() => sb.helperProcesses().length === 0 || null, { what: "the replacement gone" });
    } else {
      await Bun.sleep(500);
      expect(sb.helperProcesses(), what).toEqual([]);
      expect(sb.ls("outbox").filter((n) => !before.includes(n)), what).toHaveLength(1); // still queued
      expect(frames(sid), what).toEqual([]);
    }
  }
});

spec("BS-TR-133", "a frame merged away by a newer one of its session is never marked owed, even when the record still holds its blob", async (sb) => {
  const t = Date.now();
  const blobs = [await sb.phone.seal({ status: "working", n: 0 }), await sb.phone.seal({ status: "working", n: 1 })];
  // Parallel hooks: the newer hook wrote the record first, the older one last — the record holds the older blob.
  sb.record("A", { blob: blobs[0], ts: t });
  for (const [n, blob] of blobs.entries()) {
    const name = `${t}-1-${n}.json`;
    const tmp = sb.write(`outbox/${name}.x`, {
      v: 1, sessionId: "A", op: "update", prio: 0, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse",
      version: PLUGIN_VERSION, writtenAt: t, body: { v: 2, sessionId: "A", op: "update", prio: 0, ts: t + n, blob },
    });
    renameSync(tmp, sb.path(`outbox/${name}`));
  }
  await sb.helper.sweepOnce({ env: quiet });

  expect(hookPosts(sb).map((r) => r.json.blob)).toEqual([blobs[1]]);
  expect(sb.ls("outbox")).toEqual([]);
  expect(sb.file("sessions/A.json").json()).not.toHaveProperty("updatePending");
  expect(sb.trace("pending-update")).toEqual([]);
  expect(sb.trace("outbox-stats")[0]).toMatchObject({ sent: 1, merged: 1 });
});

spec("BS-TR-134", "a whole hook session through the outbox and a live courier reaches the relay start first, done before end, ts ascending, none stale", { env: { NOMO_OUTBOX: "force" }, timeoutMs: 45_000 }, async (sb) => {
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "60000" } }); // fs.watch alone moves the frames
  const pair = [
    { hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" } },
    { hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" } },
  ];
  const sequence = [
    { hook_event_name: "SessionStart", source: "startup" },
    { hook_event_name: "UserPromptSubmit", prompt: "build the outbox" },
    ...pair, ...pair, ...pair,
    { hook_event_name: "Stop" },
    { hook_event_name: "SessionEnd", reason: "exit" },
  ];
  for (const e of sequence) {
    await sb.run("cc-status", { stdin: ev("s1", e) });
    expect(sb.ls("outbox").every((n) => FRAME_NAME.test(n))).toBe(true);
  }
  await sb.waitFor(() => sb.ls("outbox").length === 0 && hookPosts(sb).at(-1)?.json?.op === "end", { what: "every frame delivered, the end last", timeoutMs: 15_000 });

  const posts = hookPosts(sb).filter((r) => r.json?.sessionId === "s1");
  const ops = posts.map((r) => r.json.op);
  expect(ops[0]).toBe("start");
  expect(ops.indexOf("done")).toBeGreaterThan(0);
  expect(ops.indexOf("done")).toBeLessThan(ops.indexOf("end"));
  expect(ops.at(-1)).toBe("end");
  const ts = posts.map((r) => r.json.ts as number);
  expect(ts).toEqual([...ts].sort((a, b) => a - b));
  const dropped = (reply: unknown) => (typeof reply === "object" && reply !== null && "dropped" in reply ? reply.dropped : null);
  expect(posts.map((r) => [r.status, dropped(r.reply)])).toEqual(posts.map(() => [200, null]));
});

spec("BS-TR-135", "a courier upload to a relay that hangs is abandoned at 5 s: post-failed by:courier error:timeout, the update owed; the hook exits at once", { env: { NOMO_OUTBOX: "force" }, timeoutMs: 45_000 }, async (sb) => {
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "60000" } });
  await sb.run("cc-status", { stdin: ev("s1", { hook_event_name: "SessionStart", source: "startup" }) });
  await sb.waitFor(() => hookPosts(sb).length === 1 && sb.ls("outbox").length === 0, { what: "the start delivered" });

  sb.relay.on("POST /v1/cc/event", (r) => (r.headers["x-cc-role"] === undefined ? { hang: true } : undefined));
  const r = await sb.run("cc-status", { stdin: ev("s1", { hook_event_name: "UserPromptSubmit", prompt: "hi" }) });
  expect(r.exitCode).toBe(0);
  expect(r.ms).toBeLessThan(1_500); // nowhere near the 2 s direct budget: the network is off the hook's path
  await sb.waitFor(() => hookPosts(sb)[1], { what: "the courier's upload" });
  const failed = await sb.waitFor(() => sb.trace("post-failed")[0], { what: "the courier's post-failed line", timeoutMs: 10_000 });
  expect(failed).toMatchObject({ sessionId: "s1", op: "update", by: "courier", error: "timeout" });
  // The courier's own clock (`ms`, from the send to the abort). The upload's relay `at` is read after the
  // timeout already started, so a gap measured from it could fall short of a full 5 s wait (NOM-366).
  expect(failed.ms).toBeGreaterThanOrEqual(4_900);
  expect(failed.ms).toBeLessThan(6_000);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "update", updatePending: true });
});
