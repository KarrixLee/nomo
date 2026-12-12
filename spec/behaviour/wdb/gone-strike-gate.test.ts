// WDB: Gone-strike gate — a 404/410 from the relay (session events or presence) is one strike on the streak
// shared with the hooks; the second in a row tears the pairing down, any proof of life resets it.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
/** The strike file's exact text: `n` strikes recorded against this sandbox's pairing (NOM-241). */
const strike = (n: number) => JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n });
const torn = (sb: Sandbox) => ["config.json", "last-send", "gone-strikes", "free-mode"].filter((f) => sb.file(f).exists);

/** A real hook's outbox frame for the courier, without the session record the hook also writes. */
async function queueFrame(sb: Sandbox, sessionId: string): Promise<void> {
  await sb.run("cc-status", {
    env: { NOMO_OUTBOX: "force" },
    stdin: { session_id: sessionId, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" },
  });
  rmSync(sb.path(`sessions/${sessionId}.json`));
}

spec("BS-WDB-25", "two gone answers in a row tear the pairing down and the helper exits; a delivered sweep in between resets the streak", { entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  sb.record("s1", { pid: await sb.deadPid() });
  sb.write("last-send", String(Date.now()));
  sb.write("free-mode", "1"); // an expired marker: still sending, but the teardown removes it
  await queueFrame(sb, "q1");
  sb.relay.on("POST /v1/cc/event", { status: 404 });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  const r = await sb.waitFor(() => sb.runs.find((x) => x.label === "cc-watchdog"), { what: "the helper to exit", timeoutMs: 10_000 });

  expect(r.exitCode).toBe(0);
  expect(r.stdout + r.stderr).toBe("");
  expect(torn(sb)).toEqual([]);
  expect(sb.ls("outbox")).toEqual([]);
  expect(sb.file("watchdog.pid").exists).toBe(false);

  // Paired again: one gone, then a delivered sweep → the strike is forgiven and the config stays.
  sb.write("config.json", sb.pairing);
  sb.record("s2", { pid: await sb.deadPid() });
  let gone = 1; // only s2's first end is refused
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.sessionId === "s2" && gone-- > 0 ? { status: 404 } : undefined));
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("gone-strikes").text).toBe(strike(1));
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("gone-strikes").exists).toBe(false);
  expect(sb.file("config.json").exists).toBe(true);
});

spec("BS-WDB-36", "a free pairing sends no session events: nets settle locally, the LAN listener refuses, and the strike streak is never reset", async (sb) => {
  sb.write("free-mode", String(Date.now()));
  sb.write("gone-strikes", strike(1));
  sb.record("s1", { ts: Date.now() - 31 * MIN });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => sb.file("sessions/s1.json").json().lastEvent === "done", { what: "the reap to pin s1 done locally" });
  // Windows opens no LAN socket for a free pairing (NOM-347): nothing listens, so nothing can answer.
  const windows = process.platform === "win32";
  if (!windows) await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json" });
  // Barrier: a row written now is reaped only by a LATER sweep, so the sweep that reaped s1 (and the LAN
  // re-key of its cycle) has finished. A 400 before any re-key would also come from a listener that has
  // no key yet; this makes sure the 400 below is the free pairing's.
  sb.record("probe", { ts: Date.now() - 31 * MIN });
  await sb.waitFor(() => sb.file("sessions/probe.json").json().lastEvent === "done", { what: "a later sweep (the probe row reaped)" });

  if (windows) expect(sb.file("lan.json").exists).toBe(false);
  else expect(await sb.phone.lan("ping")).toMatchObject({ status: 400, reply: null }); // keyed off: no LAN answer path
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ lastEvent: "done", op: "done", sentDone: true });
  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]);
  expect(sb.file("gone-strikes").text).toBe(strike(1)); // a local "delivered" proves nothing
});

spec("BS-WDB-37", "presence feeds the same streak: presence and events both gone tear down; a presence answer resets it", async (sb) => {
  const presence = { NOMO_NO_SERVICES: "lan,bridge,activity", NOMO_POLL_MS: "100", NOMO_TIME_SCALE: "0.01" };
  sb.write("gone-strikes", strike(1));
  await sb.helper.start({ env: presence });
  await sb.waitFor(() => !sb.file("gone-strikes").exists, { what: "a presence answer to reset the streak" });
  expect(sb.relay.find("POST /v1/cc/presence").length).toBeGreaterThan(0);
  await sb.helper.stop();

  const gone = { status: 404, json: { error: "not found" } }; // the worker's answer for a forgotten pairing
  sb.relay.on("POST /v1/cc/presence", gone);
  sb.relay.on("POST /v1/cc/event", gone);
  await sb.helper.start({ env: presence });
  const r = await sb.waitFor(() => sb.runs.filter((x) => x.label === "cc-watchdog")[1], { what: "the helper to tear down and exit", timeoutMs: 10_000 });

  expect(r.exitCode).toBe(0);
  expect(torn(sb)).toEqual([]);
  expect(sb.file("watchdog.pid").exists).toBe(false);
});
