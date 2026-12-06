// HK: Entries and process contract — both status entries exit 0, print nothing, and never surface errors.
import { expect } from "bun:test";
import { spec } from "../../harness";

const prompt = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" };

spec("BS-HK-01", "the Claude status entry writes a 0600 record and posts one event", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const r = await sb.run("cc-status", { stdin: prompt });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.file("sessions/s1.json").mode).toBe("0600");
  expect(sb.relay.find("POST /v1/cc/event")).toHaveLength(1);
});

spec("BS-HK-02", "the Codex status entry tags record and blob with agent codex", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const rollout = sb.codexRollout("c1", [
    { timestamp: "2026-07-07T16:14:10.165Z", type: "session_meta", payload: { id: "c1", cwd: "/tmp/p" } },
    { type: "event_msg", payload: { type: "user_message", message: "Fix the parser" } },
  ]);
  const r = await sb.run("codex-status", {
    stdin: { session_id: "c1", turn_id: "t1", hook_event_name: "UserPromptSubmit", prompt: "Fix the parser", cwd: "/tmp/p", transcript_path: rollout },
  });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.file("sessions/c1.json").json()).toMatchObject({ agent: "codex" });
  const [env] = sb.relay.events();
  expect(await sb.phone.open(env.blob)).toMatchObject({ status: "working", agent: "codex" });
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

spec("BS-HK-04", "a relay error never reaches the agent: exit 0, empty stdout and stderr", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { status: 500, json: { error: "boom" } });
  const r = await sb.run("cc-status", { stdin: { ...prompt, hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" } } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(r.stderr).toBe("");
  expect(sb.relay.find("POST /v1/cc/event")).toHaveLength(1);
});
