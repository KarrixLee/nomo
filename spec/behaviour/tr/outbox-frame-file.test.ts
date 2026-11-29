// TR: Outbox — frame file, names, paths (checklist TR-01…TR-06).
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { expectJson, PLUGIN_VERSION, spec, TEST_PAIRING } from "../../harness";

spec("BS-TR-01", "with the outbox forced on, a hook queues one frame and sends nothing itself", { env: { NOMO_OUTBOX: "force" } }, async (sb) => {
  const r = await sb.run("cc-status", {
    stdin: { session_id: "s1", hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" },
  });

  expect(r.exitCode).toBe(0);
  expect(sb.file("outbox").mode).toBe("0700");
  const frames = sb.ls("outbox");
  expect(frames).toHaveLength(1);
  expect(frames[0]).toMatch(/^\d{13}-\d+-\d+\.json$/);
  const frame = sb.file(`outbox/${frames[0]}`);
  expect(frame.mode).toBe("0600");
  expectJson(frame.json(), {
    v: 1, sessionId: "s1", op: "update", prio: 0, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse",
    version: PLUGIN_VERSION, writtenAt: expect.any(Number), body: expect.any(Object),
  });
  expectJson(frame.json().body, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-TR-12", "a session's envelope ts never goes back (lastEnvTs + 1), and the courier sends by body.ts, not by file name", async (sb) => {
  const ahead = Date.now() + 60_000; // the clock went back a minute since this session last sealed
  sb.record("s1", { lastEnvTs: ahead });
  await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: {}, cwd: "/tmp/p", transcript_path: "" }, env: { NOMO_OUTBOX: "force" } });
  const [name] = sb.ls("outbox");
  expect(sb.file(`outbox/${name}`).json().body.ts).toBe(ahead + 1);
  expect(sb.file("sessions/s1.json").json().lastEnvTs).toBe(ahead + 1);

  // Two important frames whose names say the opposite of their ts: "late" is named first.
  rmSync(sb.path(`outbox/${name}`));
  const t = Date.now();
  for (const [label, writtenAt, ts] of [["late", t - 2000, t + 1], ["early", t - 1000, t]] as const) {
    const blob = await sb.phone.seal({ label });
    sb.write(`outbox/${writtenAt}-1-0.json`, {
      v: 1, sessionId: "o", op: "update", prio: 1, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "Notification",
      version: PLUGIN_VERSION, writtenAt, body: { v: 2, sessionId: "o", op: "update", prio: 1, ts, blob },
    });
  }
  await sb.helper.sweepOnce({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } });
  const sent = sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === "o");
  expect(await Promise.all(sent.map(async (r) => (await sb.phone.open(r.json.blob)).label))).toEqual(["early", "late"]);
});
