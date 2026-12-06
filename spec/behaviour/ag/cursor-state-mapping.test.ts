// AG: State mapping (planCursor) — only a prompt creates a row; keep-alives, stops, generations, end.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000001";
const base = { cursor_version: "2026.08.11", conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"], user_email: "someone@example.com" };
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ ...base, hook_event_name, ...extra });
const PROMPT = ev("beforeSubmitPrompt", { prompt: "Fix the flaky retry test" });
const TOOL = ev("postToolUse", { tool_name: "Shell" });
const STOP = ev("stop", { status: "completed" });

const rec = (sb: Sandbox, id = C) => sb.file(`sessions/${id}.json`).json();
/** Back-date the record's `ts` past the 15 s keep-alive throttle. */
const age = (sb: Sandbox, id = C) => sb.write(`sessions/${id}.json`, { ...rec(sb, id), ts: Date.now() - 16_000 });
const hook = (sb: Sandbox, stdin: unknown) => sb.run("cursor-status", { stdin });
const ops = (sb: Sandbox) => sb.relay.events().map((e) => e.op);
const lastBlob = async (sb: Sandbox) => sb.phone.open(sb.relay.events().at(-1).blob);
/** A Cursor record seeded on disk (fields override the defaults). */
const seed = (sb: Sandbox, fields: Record<string, unknown>) =>
  sb.record(C, { agent: "cursor", title: "seeded", turnStartedAt: Math.floor(Date.now() / 1000), sessionStartedAt: Date.now(), ...fields });

spec("BS-AG-156", "tool, edit, stop and end for a session no prompt created never mint a row", { entries: ["cursor-status"] }, async (sb) => {
  for (const stdin of [TOOL, ev("afterFileEdit", { file_path: "/tmp/x/api/a.ts" }), STOP, ev("sessionEnd", { session_id: C, reason: "user_close" })]) {
    await hook(sb, stdin);
  }
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls("sessions")).toEqual([]);
});

spec("BS-AG-115", "tool events keep a working row alive, throttled to one per 15 s, without changing the generation", { entries: ["cursor-status"] }, async (sb) => {
  await hook(sb, PROMPT);
  await hook(sb, TOOL);
  expect(ops(sb)).toEqual(["start"]);

  age(sb);
  await hook(sb, { ...TOOL, generation_id: "G2" });
  expect(ops(sb)).toEqual(["start", "update"]);
  expect((await lastBlob(sb)).status).toBe("working");
  expect(rec(sb).turnId).toBe("G1");
});

spec("BS-AG-116", "a stop finishes the turn: done frame, record done with stoppedGeneration, no donePending", { entries: ["cursor-status"] }, async (sb) => {
  await hook(sb, PROMPT);
  await hook(sb, STOP);

  expect(ops(sb)).toEqual(["start", "done"]);
  expect((await lastBlob(sb)).status).toBe("done");
  const r = rec(sb);
  expect(r).toMatchObject({ op: "done", sentDone: true, stoppedGeneration: "G1" });
  expect(r).not.toHaveProperty("donePending");
});

spec("BS-AG-117", "after a stop no tool event re-arms the row — same generation, a subagent's, or aged", { entries: ["cursor-status"] }, async (sb) => {
  await hook(sb, PROMPT);
  await hook(sb, STOP);
  const pick = () => { const r = rec(sb); return [r.op, r.turnId, r.stoppedGeneration]; };
  const before = pick();

  await hook(sb, TOOL);
  await hook(sb, { ...TOOL, generation_id: "gen-subagent" });
  age(sb);
  await hook(sb, TOOL);
  expect(ops(sb)).toEqual(["start", "done"]);
  expect(pick()).toEqual(before);
});

spec("BS-AG-118", "a new prompt opens a new turn; the previous turn's late stop does not finish it", { entries: ["cursor-status"] }, async (sb) => {
  await hook(sb, PROMPT);
  await hook(sb, STOP);

  await hook(sb, { ...PROMPT, generation_id: "G2", prompt: "next" });
  expect(ops(sb)).toEqual(["start", "done", "update"]);
  expect((await lastBlob(sb)).status).toBe("working");
  expect(rec(sb).turnId).toBe("G2");
  expect(rec(sb)).not.toHaveProperty("stoppedGeneration");

  await hook(sb, { ...STOP, status: "aborted" }); // G1's stop, after G2 started
  expect(ops(sb)).toHaveLength(3);
  expect(rec(sb).op).toBe("update");

  await hook(sb, { ...STOP, generation_id: "G2" });
  expect(ops(sb).at(-1)).toBe("done");
  expect(rec(sb).stoppedGeneration).toBe("G2");
});

spec("BS-AG-119", "a stop without a generation ends the turn; stoppedGeneration falls back to the row's turn, else empty", { entries: ["cursor-status"] }, async (sb) => {
  const { generation_id: _, ...bareStop } = STOP;
  seed(sb, {});
  await hook(sb, bareStop);
  expect(ops(sb)).toEqual(["done"]);
  expect(rec(sb).stoppedGeneration).toBe("");

  seed(sb, { turnId: "G2" });
  await hook(sb, bareStop);
  expect(ops(sb)).toEqual(["done", "done"]);
  expect(rec(sb).stoppedGeneration).toBe("G2");
});

spec("BS-AG-120", "a row the watchdog finished with no stop seen re-arms on its own generation's tool event, not a foreign one", { entries: ["cursor-status"] }, async (sb) => {
  const reaped = { op: "done", lastEvent: "done", sentDone: true, turnId: "G1" };
  seed(sb, reaped);
  await hook(sb, TOOL);
  expect(ops(sb)).toEqual(["update"]);
  expect((await lastBlob(sb)).status).toBe("working");

  seed(sb, reaped);
  await hook(sb, { ...TOOL, generation_id: "G2" });
  expect(ops(sb)).toEqual(["update"]);
});

spec("BS-AG-121", "a duplicate stop is dropped unless the done is still owed (donePending), which is then cleared", { entries: ["cursor-status"] }, async (sb) => {
  const stopped = { op: "done", lastEvent: "done", sentDone: true, turnId: "G1", stoppedGeneration: "G1" };
  seed(sb, stopped);
  await hook(sb, STOP);
  expect(sb.relay.requests).toEqual([]);

  seed(sb, { ...stopped, donePending: true });
  await hook(sb, STOP);
  expect(ops(sb)).toEqual(["done"]);
  expect(rec(sb)).not.toHaveProperty("donePending");
});

spec("BS-AG-122", "sessionEnd ends the row: end frame, record gone, a retire trace", { entries: ["cursor-status"] }, async (sb) => {
  await hook(sb, PROMPT);
  await hook(sb, ev("sessionEnd", { session_id: C, reason: "user_close" }));

  expect(ops(sb)).toEqual(["start", "end"]);
  expect(sb.file(`sessions/${C}.json`).exists).toBe(false);
  expect(sb.trace("retire")).toEqual([expect.objectContaining({ sessionId: C, agent: "cursor", reason: "hook op:end" })]);
});

spec("BS-AG-129", "the title stays the first prompt; the model follows the latest payload, capped at 80, omitted when blank", { entries: ["cursor-status"] }, async (sb) => {
  await hook(sb, PROMPT);
  await hook(sb, { ...PROMPT, generation_id: "G2", prompt: "Now rename", model: "claude-x" });
  expect(await lastBlob(sb)).toMatchObject({ title: "Fix the flaky retry test", model: "claude-x" });

  await hook(sb, { ...PROMPT, generation_id: "G3", model: "m".repeat(500) });
  expect((await lastBlob(sb)).model).toBe("m".repeat(80));

  await hook(sb, { ...PROMPT, conversation_id: "fresh", model: "" });
  expect(await lastBlob(sb)).not.toHaveProperty("model");
});
