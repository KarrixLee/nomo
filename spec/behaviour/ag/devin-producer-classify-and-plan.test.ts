// AG: Devin producer: classify and plan (src/core/devin.ts) — which events create, update, finish or end a row.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0" } };
const ID = "brawny-shirt";
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ hook_event_name, session_id: ID, prompt_id: "p1", ...extra });
/** A live working Devin row for turn p1. */
const devinRow = (sb: { record(id: string, f?: Record<string, unknown>): string }, fields: Record<string, unknown> = {}) =>
  sb.record(ID, { agent: "devin", turnId: "p1", turnStartedAt: Math.floor(Date.now() / 1000) - 30, sessionStartedAt: Date.now() - 30_000, ...fields });

spec("BS-AG-229", "only a prompt creates a Devin row: every other event for an unseen session is a stamp and nothing else", S0, async (sb) => {
  const events = [ev("PostToolUse", { tool_name: "exec" }), ev("Stop"), ev("PermissionRequest", { tool_name: "exec" }), ev("SessionStart"), ev("PreToolUse", { tool_name: "exec" })];
  for (const stdin of events) {
    const r = await sb.run("devin-status", { stdin });
    expect([stdin.hook_event_name, r.exitCode, r.stdout]).toEqual([stdin.hook_event_name, 0, ""]);
  }
  expect(sb.file("last-hook-devin").exists).toBe(true);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-231", "a session id that is not a safe filename stops after the liveness stamp", S0, async (sb) => {
  const r = await sb.run("devin-status", { stdin: ev("UserPromptSubmit", { session_id: "../evil", prompt: "hi" }) });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.file("last-hook-devin").exists).toBe(true);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.ls("").filter((f) => f.includes("evil"))).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-234", "PostToolUse is a 15 s keep-alive on a working row, sealed as thinking, and tool_input never reaches the blob", S0, async (sb) => {
  await sb.run("devin-status", { stdin: ev("UserPromptSubmit", { prompt: "fix the login bug" }) });
  const age = (ms: number) => sb.write(`sessions/${ID}.json`, { ...sb.file(`sessions/${ID}.json`).json<object>(), ts: Date.now() - ms });
  const tool = ev("PostToolUse", { tool_name: "exec", tool_input: { command: "secret-command" } });

  age(5_000);
  await sb.run("devin-status", { stdin: tool });
  expect(sb.relay.events()).toHaveLength(1);

  age(16_000);
  await sb.run("devin-status", { stdin: tool });
  const events = sb.relay.events();
  expect(events).toHaveLength(2);
  expect(events[1]).toMatchObject({ op: "update", prio: 0 });
  const text = await sb.phone.openText(events[1].blob);
  expect(JSON.parse(text)).toMatchObject({ status: "working", detail: "thinking" });
  expect(text).not.toContain("secret-command");
});

spec("BS-AG-235", "a PostToolUse clears a needs-attention row at once, without the keep-alive wait", S0, async (sb) => {
  devinRow(sb, { lastEvent: "needsAttention", prio: 1, ts: Date.now() - 1000 });
  await sb.run("devin-status", { stdin: ev("PostToolUse", { tool_name: "exec" }) });

  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0]).toMatchObject({ op: "update", prio: 0 });
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "working" });
});

spec("BS-AG-236", "a paused-approvals PermissionRequest and Devin's ask_user_question PreToolUse post needsAttention prio 1", S0, async (sb) => {
  devinRow(sb);
  await sb.run("devin-status", { stdin: ev("PermissionRequest", { tool_name: "write" }) });
  devinRow(sb);
  await sb.run("devin-status", { stdin: ev("PreToolUse", { tool_name: "ask_user_question" }) });

  const events = sb.relay.events();
  expect(events).toHaveLength(2);
  for (const e of events) {
    expect(e).toMatchObject({ op: "update", prio: 1 });
    expect(await sb.phone.open(e.blob)).toMatchObject({ status: "needsAttention" });
  }
});

spec("BS-AG-237", "a tool event on a done row re-arms it only for the same prompt_id", S0, async (sb) => {
  const done = { op: "done", lastEvent: "done", ts: Date.now() - 60_000 };
  for (const promptId of ["p0", undefined]) {
    devinRow(sb, done);
    await sb.run("devin-status", { stdin: { hook_event_name: "PostToolUse", session_id: ID, tool_name: "exec", ...(promptId ? { prompt_id: promptId } : {}) } });
  }
  expect(sb.relay.requests).toEqual([]);

  devinRow(sb, done);
  await sb.run("devin-status", { stdin: ev("PostToolUse", { tool_name: "exec" }) });
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0]).toMatchObject({ op: "update", prio: 0 });
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "working" });
});

spec("BS-AG-238", "Stop finishes the turn once; a second Stop adds nothing unless the done is still undelivered", S0, async (sb) => {
  devinRow(sb);
  await sb.run("devin-status", { stdin: ev("Stop") });
  expect(sb.relay.events().map((e) => e.op)).toEqual(["done"]);
  expect(await sb.phone.open(sb.relay.events()[0].blob)).toMatchObject({ status: "done" });

  await sb.run("devin-status", { stdin: ev("Stop") });
  expect(sb.relay.events()).toHaveLength(1);

  sb.write(`sessions/${ID}.json`, { ...sb.file(`sessions/${ID}.json`).json<object>(), donePending: true });
  await sb.run("devin-status", { stdin: ev("Stop") });
  expect(sb.relay.events().map((e) => e.op)).toEqual(["done", "done"]);
});

spec("BS-AG-239", "SessionEnd posts op end and deletes the row, the session's grants and the interrupt flag (grants and flag even unpaired)", S0, async (sb) => {
  devinRow(sb);
  sb.write(`sessions/${ID}.devin-allow`, [{ tool: "shell", prefix: "touch" }]);
  sb.write(`sessions/${ID}.interrupt`, { at: Date.now() });
  const r = await sb.run("devin-status", { stdin: ev("SessionEnd") });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0]).toMatchObject({ op: "end", sessionId: ID });
  expect(sb.ls("sessions")).toEqual([]);

  rmSync(sb.path("config.json"));
  sb.write(`sessions/${ID}.devin-allow`, [{ tool: "shell", prefix: "touch" }]);
  sb.write(`sessions/${ID}.interrupt`, { at: Date.now() });
  await sb.run("devin-status", { stdin: ev("SessionEnd") });
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toHaveLength(1);
});
