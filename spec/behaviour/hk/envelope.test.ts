// HK: Envelope (buildEnvelope) — the clear discriminator, the terminal SessionEnd frame, and the
// monotonic ts.
import { expect } from "bun:test";
import { expectJson, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };
const hook = (hook_event_name: string, extra: Record<string, unknown> = {}) =>
  ({ session_id: "s1", hook_event_name, cwd: "/tmp/p", transcript_path: "", ...extra });

spec("BS-HK-42", "only a Codex request_user_input carries attentionKind userInput, cached on the record until the next event", opts, async (sb) => {
  sb.record("c1", { agent: "codex" });
  const codex = (name: string, extra: Record<string, unknown>) => sb.run("codex-status", { stdin: { ...hook(name, extra), session_id: "c1", turn_id: "t1" } });

  await codex("PreToolUse", { tool_name: "request_user_input", tool_input: { questions: [{ question: "Which approach?", options: [] }] } });
  const [ask] = sb.relay.events();
  expectJson(ask, { v: 2, sessionId: "c1", op: "update", prio: 1, ts: expect.any(Number), attentionKind: "userInput", blob: expect.any(String) });
  expect(sb.file("sessions/c1.json").json().attentionKind).toBe("userInput");

  await codex("PostToolUse", { tool_name: "request_user_input" });
  expect(sb.relay.events()[1]).not.toHaveProperty("attentionKind");
  expect(sb.file("sessions/c1.json").json()).not.toHaveProperty("attentionKind");

  // A Claude AskUserQuestion is attention too, but never this discriminator.
  sb.record("s1");
  await sb.run("cc-status", { stdin: hook("PreToolUse", { tool_name: "AskUserQuestion", tool_input: {} }) });
  expect(sb.relay.events()[2]).toMatchObject({ prio: 1 });
  expect(sb.relay.events()[2]).not.toHaveProperty("attentionKind");
});

spec("BS-HK-43", "a hook SessionEnd is an end WITH a sealed done blob, and removes the record", opts, async (sb) => {
  sb.record("s1");
  await sb.run("cc-status", { stdin: hook("SessionEnd") });

  const [env] = sb.relay.events();
  expectJson(env, { v: 2, sessionId: "s1", op: "end", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  expect((await sb.phone.open(env.blob)).status).toBe("done");
  expect(sb.file("sessions/s1.json").exists).toBe(false);
});

spec("BS-HK-44", "the envelope ts never falls at or below the record's lastEnvTs, and is written back", opts, async (sb) => {
  const lastEnvTs = Date.now() + 60_000;
  sb.record("s1", { lastEnvTs });
  await sb.run("cc-status", { stdin: hook("PreToolUse", { tool_name: "Bash" }) });

  const [env] = sb.relay.events();
  expect(env.ts).toBe(lastEnvTs + 1);
  expect(sb.file("sessions/s1.json").json().lastEnvTs).toBe(lastEnvTs + 1);
  expect((await sb.phone.open(env.blob)).at).toBe(Math.floor((lastEnvTs + 1) / 1000));
});
