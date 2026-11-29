// TR: Outbox — frame file, names, paths (checklist TR-01…TR-06).
import { expect } from "bun:test";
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
