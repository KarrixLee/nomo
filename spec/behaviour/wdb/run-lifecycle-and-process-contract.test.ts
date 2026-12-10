// WDB: run() lifecycle and process contract — the helper lingers while paired, takes its idle exit only
// when nothing is left (sessions or outbox frames), and whatever the path, exits 0 without a word.
import { expect } from "bun:test";
import { existsSync, mkdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, spec, TEST_PAIRING } from "../../harness";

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

// NOM-261: the activity cycle's upload runs on a blocking thread. A helper that stops while that upload is in
// flight (a SIGTERM from an update, or the idle exit) must let it finish, not tear the runtime down under it:
// that used to panic in the HTTP client's timer (a `panic` line that reads as a crash), and the summary's
// "sent" stamp was never saved, so the next start sent it again.
spec("BS-WDB-422", "a helper stopped mid activity upload (SIGTERM or idle exit) exits 0 without a panic, and keeps the upload's stamp (NOM-261)", { timeoutMs: 40_000 }, async (sb) => {
  const DAY = 86_400_000;
  const row = { d: new Date(Date.now() - DAY).toISOString().slice(0, 10), a: "claude", s: 1, t: 1, b: Buffer.alloc(36).toString("base64"), u: { "claude-test-1": { i: 1, o: 2, cw: 0, cr: 0 } } };
  const due = () => ({ v: 1, lastUpload: Date.now() - 8 * DAY, lastHash: "", lastPairing: TEST_PAIRING.pairingId, lastVersion: PLUGIN_VERSION, tz: "UTC", days: [row] });
  const env = { NOMO_NO_SERVICES: "lan,bridge,presence" };
  sb.relay.on("POST /v1/cc/full", { delayMs: 3000 });

  for (const how of ["idle exit", "SIGTERM"] as const) {
    sb.write("activity-days.json", due());
    const before = sb.relay.find("POST /v1/cc/full").length;
    const t0 = Date.now();
    const helper = await sb.helper.start({ env: how === "SIGTERM" ? env : { ...env, NOMO_IDLE_GRACE_MS: "500", NOMO_POLL_MS: "100" } });
    await sb.relay.waitFor("POST /v1/cc/full", { count: before + 1 });
    const r = how === "SIGTERM" ? await sb.helper.stop() : await helper.done;
    expect(r).toMatchObject({ exitCode: 0, stdout: "", stderr: "" });
    expect(sb.trace("panic")).toEqual([]);
    expect(sb.relay.find("POST /v1/cc/full")).toHaveLength(before + 1);
    expect(sb.file("activity-days.json").json().lastUpload).toBeGreaterThanOrEqual(t0); // the answer was kept
  }
});

// NOM-261: the pidfile is the only thing that keeps ONE writer on `activity-days.json` (no file lock). A helper
// stopped while an activity cycle runs must let that cycle end (the stop flag ends its scan at the next file)
// and save BEFORE it hands the pidfile back. On SIGTERM it used to release at once and leave the cycle running,
// so after a successor had claimed the pidfile, the old process still wrote the state files.
spec("BS-WDB-423", "a helper stopped mid activity cycle hands the pidfile back only after that cycle's last write: a successor never shares activity-days.json (NOM-261)", { timeoutMs: 40_000 }, async (sb) => {
  const gates = sb.path("gates");
  mkdirSync(gates);
  writeFileSync(join(gates, "cycle"), "");
  const old = await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,presence", NOMO_TEST_ACTIVITY_GATES: gates } });
  await sb.waitFor(() => existsSync(join(gates, "cycle.waiting")), { what: "the first activity cycle, held at its start" });
  expect(sb.file("activity-days.json").exists).toBe(false);

  // From the signal on: when does the old helper stop naming itself in watchdog.pid?
  let releasedAt = 0;
  const watch = (async () => {
    while (!releasedAt) {
      if (sb.file("watchdog.pid").text.startsWith(`${old.pid} `)) await Bun.sleep(5);
      else releasedAt = Date.now();
    }
  })();
  old.kill("SIGTERM");
  await Bun.sleep(1000); // four times the signal's 250 ms exit window
  // The hook's successor: it takes the pidfile if the old helper has let go (activity off, so any later
  // write to the state files is the old process's).
  sb.start("cc-watchdog", { env: quiet, timeoutMs: 30_000 });
  await Bun.sleep(300);
  rmSync(join(gates, "cycle")); // the held cycle goes on
  const r = await old.done;
  await watch;

  expect(r).toMatchObject({ exitCode: 0, stdout: "", stderr: "" });
  expect(sb.trace("panic")).toEqual([]);
  expect(sb.file("activity-days.json").exists).toBe(true);
  // Same clock, same precision: `releasedAt` is Date.now() (wall clock, floored to whole ms) taken after the
  // watcher saw the release; mtimeMs is that wall clock with sub-ms digits. A write in the same millisecond
  // (…576.029 vs …576) is "at or before" at 1 ms resolution, so floor the mtime. Not a wider bound.
  expect(Math.floor(statSync(sb.path("activity-days.json")).mtimeMs)).toBeLessThanOrEqual(releasedAt);
});
