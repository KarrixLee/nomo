// HK: Run-level guards and agent resolution — host import guards, the session-id gate, and the
// Codex-in-Claude restamp that picks the agent (and adapter) for the whole run.
import { expect } from "bun:test";
import { sep } from "node:path";
import { type Sandbox, spec } from "../../harness";

const base = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p" };

/** Nothing at all happened: no liveness stamp, no record, no request. */
function expectInert(sb: Sandbox) {
  expect(sb.ls().filter((f) => f.startsWith("last-hook-"))).toEqual([]);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
}

/** A Codex rollout outside ~/.codex (so its path alone never flips the agent) with a real user prompt. */
function rolloutOutsideCodexHome(sb: Sandbox, id: string): string {
  return sb.write(`~/elsewhere/${id}.jsonl`, `${JSON.stringify({ type: "event_msg", payload: { type: "user_message", message: "hi" } })}\n`);
}

spec("BS-HK-05", "inside Cursor (env CURSOR_VERSION, even empty, or a cursor_version key) the Claude entry does nothing", async (sb) => {
  const viaEnv = await sb.run("cc-status", { stdin: { ...base, transcript_path: "" }, env: { CURSOR_VERSION: "" } });
  expect(viaEnv.exitCode).toBe(0);
  expectInert(sb);

  const viaPayload = await sb.run("cc-status", { stdin: { ...base, transcript_path: "", cursor_version: "1.7.0" } });
  expect(viaPayload.exitCode).toBe(0);
  expectInert(sb);
});

spec("BS-HK-06", "inside Devin (DEVIN_PROJECT_DIR and no transcript_path key) or Grok (GROK_SESSION_ID and a sessionId key) the Claude entry does nothing", { env: { DEVIN_PROJECT_DIR: "/x", NOMO_OUTBOX: "0" } }, async (sb) => {
  const devin = await sb.run("cc-status", { stdin: base });
  expect(devin.exitCode).toBe(0);
  expectInert(sb);

  const inGrok = { GROK_SESSION_ID: "g1" };
  const grok = await sb.run("cc-status", { stdin: { ...base, sessionId: "s1", hookEventName: "user_prompt_submit", transcript_path: "" }, env: inGrok });
  expect(grok.exitCode).toBe(0);
  expectInert(sb);

  // A real claude launched from a Devin exec or a Grok tool inherits the env var but sends Claude's payload.
  await sb.run("cc-status", { stdin: { ...base, transcript_path: "" }, env: inGrok });
  expect(sb.file("sessions/s1.json").exists).toBe(true);
  expect(sb.relay.find("POST /v1/cc/event")).toHaveLength(1);
});

spec("BS-HK-07", "a payload without a session id stamps nothing, writes nothing and posts nothing", async (sb) => {
  for (const session_id of [undefined, ""]) {
    const r = await sb.run("cc-status", { stdin: { ...base, session_id, transcript_path: "" } });
    expect(r.exitCode).toBe(0);
    expectInert(sb);
  }
});

spec("BS-HK-08", "a turn_id in the Claude entry's payload restamps the whole run as Codex", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  // The Codex adapter's title source (session_index thread_name) proves the adapter follows the restamp.
  sb.write(`${sb.codexHome}/session_index.jsonl`, `${JSON.stringify({ id: "s1", thread_name: "Index title", updated_at: "2026-07-08T00:00:00Z" })}\n`);
  const r = await sb.run("cc-status", { stdin: { ...base, turn_id: "t1", transcript_path: rolloutOutsideCodexHome(sb, "s1") } });

  expect(r.exitCode).toBe(0);
  expect(sb.file("last-hook-codex").exists).toBe(true);
  expect(sb.file("last-hook-claude").exists).toBe(false);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ agent: "codex", turnId: "t1", title: "Index title" });
  const blob = await sb.phone.open(sb.relay.events()[0].blob);
  expect(blob).toMatchObject({ agent: "codex", title: "Index title" });
});

spec("BS-HK-09", "a transcript under /.codex/ restamps to Codex; one under /.claude/ never does", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const rollout = sb.codexRollout("s1", [{ type: "event_msg", payload: { type: "user_message", message: "hi" } }]);
  expect(rollout).toContain(`${sep}.codex${sep}`); // the native spelling: C:\Users\me\.codex\… on Windows
  await sb.run("cc-status", { stdin: { ...base, transcript_path: rollout } });
  expect(sb.file("last-hook-codex").exists).toBe(true);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ agent: "codex" });
  expect(await sb.phone.open(sb.relay.events()[0].blob)).toMatchObject({ agent: "codex" });

  const transcript = sb.claudeTranscript([{ type: "user", message: { role: "user", content: "hi" } }]);
  expect(transcript).toContain(`${sep}.claude${sep}`);
  await sb.run("cc-status", { stdin: { ...base, session_id: "s2", transcript_path: transcript } });
  expect(sb.file("last-hook-claude").exists).toBe(true);
  expect(sb.file("sessions/s2.json").json()).not.toHaveProperty("agent");
  expect(await sb.phone.open(sb.relay.events()[1].blob)).not.toHaveProperty("agent");
});
