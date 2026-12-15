// NEW: rows the plan adds — the explicit test switches every engine honours (plan §6.3, D3).
import { expect } from "bun:test";
import { anHourAgo, PLUGIN_VERSION, spec } from "../../harness";

const MIN = 60_000;
const allServicesOff = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-NEW-12", "cc-watchdog --sweep-once runs one pass over the records, then exits 0 and frees the pidfile", async (sb) => {
  sb.record("gone", { pid: await sb.deadPid() }); // ended once
  sb.record("quiet", { ts: Date.now() - 6 * MIN, blob: await sb.phone.seal({ status: "working", sid: "quiet", pluginVersion: PLUGIN_VERSION }) }); // one heartbeat

  // No NOMO_POLL_MS: a second iteration would sleep the production 5 s first, far past the 3 s bound.
  const r = await sb.helper.sweepOnce({ env: allServicesOff });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(r.ms).toBeLessThan(3000);
  const posts = sb.relay.find("POST /v1/cc/event").map((q) => `${q.json.sessionId}/${q.json.op}`);
  expect(posts.sort()).toEqual(["gone/end", "quiet/update"]);
  expect(sb.file("sessions/gone.json").exists).toBe(false);
  expect(sb.file("watchdog.pid").exists).toBe(false);
});

spec("BS-NEW-13", "NOMO_NO_SERVICES starts the helper without them; an argument `test` changes nothing", async (sb) => {
  // Something for the activity service to upload, and short service intervals so each would act at once.
  const t0 = anHourAgo();
  const at = (s: number) => new Date(t0 + s * 1000).toISOString();
  sb.claudeTranscript([
    { type: "user", userType: "external", sessionId: "s", uuid: "u1", timestamp: at(0), message: { role: "user", content: "Fix it" } },
    { type: "assistant", sessionId: "s", requestId: "r1", timestamp: at(1), message: { id: "m1", model: "claude-test-1", usage: { input_tokens: 3, output_tokens: 5 } } },
  ]);
  const fast = { NOMO_TIME_SCALE: "0.01", NOMO_POLL_MS: "50" };

  // All four off: the helper sweeps until its own idle exit and starts none of them.
  const off = await sb.helper.start({ env: { ...fast, ...allServicesOff, NOMO_IDLE_GRACE_MS: "1000" } });
  expect((await off.done).exitCode).toBe(0);
  expect(sb.file("lan.json").exists).toBe(false);
  expect(sb.relay.find("POST /v1/cc/presence")).toEqual([]);
  expect(sb.relay.find("POST /v1/cc/full")).toEqual([]);

  // No switch, and `test` on the command line (which once meant "test mode"): every service runs.
  await sb.helper.start({ args: ["test"], env: fast });
  await sb.waitFor(() => sb.file("lan.json").exists, { what: "the LAN listener to bind and write lan.json" });
  await sb.lanReady(); // lan.json is written at bind; the key arrives on the first sweep
  expect((await sb.phone.lan("ping")).reply?.payload).toEqual({ ok: true });
  await sb.relay.waitFor("POST /v1/cc/presence");
  await sb.relay.waitFor("POST /v1/cc/full");
});
