// HK: Blob plaintext (buildBlob) — the sealed key order the phone decodes, with the envelope around it.
import { expect } from "bun:test";
import { expectJson, expectRecentMs, PLUGIN_VERSION, spec } from "../../harness";

spec("BS-HK-41", "blob and envelope keys are sealed in the frozen order", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const transcript = sb.claudeTranscript([
    { type: "user", timestamp: "2026-07-07T16:14:10.165Z", message: { role: "user", content: "hi" } },
    { type: "ai-title", aiTitle: "Fix the parser" },
    { type: "assistant", message: { role: "assistant", model: "claude-test-1", content: [{ type: "text", text: "ok" }] } },
  ]);
  const t0 = Date.now();
  const r = await sb.run("cc-status", {
    stdin: { session_id: "s1", hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: transcript },
  });
  expect(r.exitCode).toBe(0);

  const [env] = sb.relay.events();
  expectJson(env, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), startedAt: 1783440850165, blob: expect.any(String) });
  expectRecentMs(env.ts, t0);
  const blob = await sb.phone.open(env.blob);
  expectJson(blob, {
    status: "working", title: "Fix the parser", machine: "Test Mac", label: "p", detail: "running",
    model: "claude-test-1", at: Math.floor(env.ts / 1000), folderKey: expect.stringMatching(/^[0-9a-f]{12}$/),
    sid: "s1", pluginVersion: PLUGIN_VERSION,
  });
  // No plan was cut, so nothing was uploaded beside the event.
  expect(sb.relay.find("POST /v1/cc/full")).toEqual([]);
});
