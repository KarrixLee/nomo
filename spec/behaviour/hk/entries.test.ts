// HK: status hooks — entries and the process contract.
import { expect } from "bun:test";
import { expectJson, expectRecentMs, PLUGIN_VERSION, spec } from "../../harness";

const prompt = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" };

spec("BS-HK-01", "the Claude status entry writes a 0600 record and posts one event", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const r = await sb.run("cc-status", { stdin: prompt });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.file("sessions/s1.json").mode).toBe("0600");
  expect(sb.relay.find("POST /v1/cc/event")).toHaveLength(1);
});

spec("BS-HK-03", "malformed stdin is swallowed: exit 0, no output, no files, no requests", async (sb) => {
  const before = sb.ls();
  const r = await sb.run("cc-status", { stdin: "not json{" });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(r.stderr).toBe("");
  expect(sb.ls()).toEqual(before);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-HK-41", "blob and envelope keys are sealed in the frozen order", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const transcript = sb.claudeTranscript([
    { type: "ai-title", aiTitle: "Fix the parser" },
    { type: "assistant", message: { role: "assistant", model: "claude-test-1", content: [{ type: "text", text: "ok" }] } },
  ]);
  const t0 = Date.now();
  const r = await sb.run("cc-status", {
    stdin: { session_id: "s1", hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: transcript },
  });
  expect(r.exitCode).toBe(0);

  const [env] = sb.relay.events();
  expectJson(env, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  expectRecentMs(env.ts, t0);
  const blob = await sb.phone.open(env.blob);
  expectJson(blob, {
    status: "working", title: "Fix the parser", machine: "Test Mac", label: "p", detail: expect.any(String),
    model: "claude-test-1", at: Math.floor(env.ts / 1000), folderKey: expect.stringMatching(/^[0-9a-f]{12}$/),
    sid: "s1", pluginVersion: PLUGIN_VERSION,
  });
});

spec("BS-HK-26", "a hook launched by headless `claude -p` never creates a row", async (sb) => {
  const r = await sb.run("cc-status", { stdin: prompt, parentArgv: "claude -p --output-format stream-json" });

  expect(r.exitCode).toBe(0);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
  expect(sb.relay.requests).toEqual([]);
  expect(sb.trace("suppress").map((t) => t.guard)).toEqual(["claude-headless-invocation"]);
});
