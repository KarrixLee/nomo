// HK: Shared foundation: paths, config, atomic IO, traces — telemetry headers, the session trace's
// rotation, and config.json validation.
import { expect } from "bun:test";
import { hostname } from "node:os";
import { crypto, PLUGIN_VERSION, spec, TEST_PAIRING } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };
const ups = (session_id: string) => ({ session_id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });

spec("BS-HK-49", "every direct event POST carries x-cc-version = the build version", opts, async (sb) => {
  await sb.run("cc-status", { stdin: ups("s1") });
  await sb.run("cc-status", { stdin: { ...ups("s1"), hook_event_name: "Stop" } });

  const posts = sb.relay.find("POST /v1/cc/event");
  expect(posts).toHaveLength(2);
  for (const p of posts) expect(p.headers["x-cc-version"]).toBe(PLUGIN_VERSION);
});

spec("BS-HK-50", "x-cc-approvals is exactly off while the no-hold flag exists, on otherwise", opts, async (sb) => {
  await sb.run("cc-status", { stdin: ups("s1") });
  sb.write("no-hold", "");
  await sb.run("cc-status", { stdin: ups("s2") });

  expect(sb.relay.find("POST /v1/cc/event").map((p) => p.headers["x-cc-approvals"])).toEqual(["on", "off"]);
});

spec("BS-HK-52", "an oversized session trace is truncated once, then holds only this run's 0600 lines, ts and pid first", opts, async (sb) => {
  sb.write("session-trace.log", `${JSON.stringify({ ts: 1, pid: 1, event: "old", pad: "x".repeat(300 * 1024) })}\n`);
  expect(sb.file("session-trace.log").size).toBeGreaterThan(256 * 1024);
  await sb.run("cc-status", { stdin: ups("s1") });

  const trace = sb.file("session-trace.log");
  expect(trace.size).toBeLessThan(1024);
  expect(trace.mode).toBe("0600");
  const lines = sb.trace();
  expect(lines.map((l) => l.event)).toEqual(["create"]);
  for (const l of lines) {
    expect(Object.keys(l).slice(0, 2)).toEqual(["ts", "pid"]);
    expect(l.pid).toBe(lines[0]!.pid);
  }
});

spec("BS-HK-53", "config.json validation: old or short-key configs are inert; one trailing slash is stripped; empty machineName means hostname", opts, async (sb) => {
  const valid = { url: sb.relay.url, pairingId: TEST_PAIRING.pairingId, pcSecret: TEST_PAIRING.pcSecret, e2eKeyB64: sb.pairing.e2eKeyB64 };
  for (const bad of [{ url: sb.relay.url, key: sb.pairing.e2eKeyB64 }, { ...valid, e2eKeyB64: crypto.b64url(new Uint8Array(31)) }]) {
    sb.write("config.json", bad);
    await sb.run("cc-status", { stdin: ups("bad") });
    expect(sb.ls("sessions")).toEqual([]);
    expect(sb.relay.requests).toEqual([]);
  }

  sb.write("config.json", { ...valid, url: `${sb.relay.url}/`, machineName: "" });
  await sb.run("cc-status", { stdin: ups("s1") });
  expect(sb.relay.requests.map((r) => r.route)).toEqual(["POST /v1/cc/event"]);
  expect((await sb.phone.open(sb.relay.events()[0].blob)).machine).toBe(hostname().replace(/\.local$/, ""));
});
