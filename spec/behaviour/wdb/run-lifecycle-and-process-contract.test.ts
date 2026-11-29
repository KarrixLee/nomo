// WDB: run() lifecycle and process contract — the helper lingers while paired, takes its idle exit only
// when nothing is left (sessions or outbox frames), and whatever the path, exits 0 without a word.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-WDB-28", "with nothing to do the helper lingers through the idle grace, then exits; an undelivered frame holds the exit", async (sb) => {
  const t0 = Date.now();
  const helper = await sb.helper.start({ env: { ...quiet, NOMO_IDLE_GRACE_MS: "1500", NOMO_POLL_MS: "100" } });
  await Bun.sleep(1000);
  expect(sb.runs).toEqual([]); // still running
  const r = await helper.done;
  expect(Date.now() - t0).toBeGreaterThanOrEqual(1500);
  expect(r.exitCode).toBe(0);
  expect(r.stdout + r.stderr).toBe("");
  expect(sb.file("watchdog.pid").exists).toBe(false);

  // A frame the courier has yet to deliver (its relay answers after 1.5 s) keeps a 0.3-s-idle helper alive.
  await sb.run("cc-status", {
    env: { NOMO_OUTBOX: "force" },
    stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" },
  });
  rmSync(sb.path("sessions/s1.json")); // only the frame is left
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.sessionId === "s1" ? { delayMs: 1500 } : undefined));
  const second = await sb.helper.start({ env: { ...quiet, NOMO_IDLE_GRACE_MS: "300", NOMO_POLL_MS: "100" } });
  const r2 = await second.done;
  const frame = sb.relay.find("POST /v1/cc/event").find((q) => q.json.sessionId === "s1");
  expect(frame?.status).toBe(200);
  expect(Date.now()).toBeGreaterThanOrEqual(frame!.at + 1500);
  expect(r2.exitCode).toBe(0);
  expect(sb.ls("outbox")).toEqual([]);
  expect(sb.file("watchdog.pid").exists).toBe(false);
});

spec("BS-WDB-32", "on every path — one sweep, unpaired, losing the claim, SIGTERM, teardown — the helper prints nothing and exits 0", async (sb) => {
  sb.record("dead", { pid: await sb.deadPid() });
  sb.record("idle", { ts: Date.now() - 31 * 60_000 });
  await sb.helper.sweepOnce({ env: quiet });

  const running = await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.run("cc-watchdog", { env: quiet }); // loses the claim
  running.kill("SIGTERM");
  await running.done;

  sb.record("gone", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", { status: 404 });
  await sb.run("cc-watchdog", { env: { ...quiet, NOMO_POLL_MS: "100" } }); // two gone strikes → teardown
  expect(sb.file("config.json").exists).toBe(false);

  await sb.run("cc-watchdog", { env: quiet }); // unpaired, nothing pending

  const helpers = sb.runs.filter((r) => r.label === "cc-watchdog");
  expect(helpers).toHaveLength(5);
  for (const r of helpers) expect({ exit: r.exitCode, out: r.stdout, err: r.stderr }).toEqual({ exit: 0, out: "", err: "" });
});
