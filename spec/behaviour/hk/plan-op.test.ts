// HK: planOp (event → op/prio/status) — each hook event's frame, or the absence of one.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };

const hook = (hook_event_name: string, extra: Record<string, unknown> = {}) =>
  ({ session_id: "s1", hook_event_name, cwd: "/tmp/p", transcript_path: "", ...extra });

/** Run one event and return the frame it posted — `{op, prio, status, detail?}` — or null for none. */
async function frameFor(sb: Sandbox, entry: string, stdin: Record<string, unknown>) {
  const before = sb.relay.events().length;
  const r = await sb.run(entry, { stdin });
  expect(r.exitCode).toBe(0);
  const env = sb.relay.events()[before];
  if (!env) return null;
  const blob = await sb.phone.open(env.blob);
  return { op: env.op, prio: env.prio, status: blob.status, ...(blob.detail ? { detail: blob.detail } : {}) };
}
const claude = (sb: Sandbox, stdin: Record<string, unknown>) => frameFor(sb, "cc-status", stdin);

spec("BS-HK-34", "SessionStart starts a row, re-arms one after a done, and a compact over a done sends nothing", { ...opts, entries: ["cc-status"] }, async (sb) => {
  expect(await claude(sb, hook("SessionStart", { source: "startup" }))).toMatchObject({ op: "start", prio: 0, status: "working" });

  sb.record("s1", { sentDone: true, op: "done", lastEvent: "done" });
  expect(await claude(sb, hook("SessionStart", { source: "resume" }))).toMatchObject({ op: "update", prio: 0, status: "working" });

  sb.record("s1", { sentDone: true, op: "done", lastEvent: "done" });
  const before = sb.file("sessions/s1.json").text;
  expect(await claude(sb, hook("SessionStart", { source: "compact" }))).toBeNull();
  expect(sb.file("sessions/s1.json").text).toBe(before);
});

spec("BS-HK-35", "a user-blocking tool raises attention, an ordinary tool works with its detail, an aborted tool says nothing", { ...opts, entries: ["cc-status"] }, async (sb) => {
  sb.record("s1");
  for (const tool_name of ["AskUserQuestion", "ExitPlanMode"]) {
    expect(await claude(sb, hook("PreToolUse", { tool_name, tool_input: {} }))).toMatchObject({ op: "update", prio: 1, status: "needsAttention" });
  }
  expect(await claude(sb, hook("PreToolUse", { tool_name: "Bash", tool_input: { command: "ls" } })))
    .toEqual({ op: "update", prio: 0, status: "working", detail: "running" });
  expect(await claude(sb, hook("PreToolUse", { tool_name: "mcp__x__unknown", tool_input: {} })))
    .toEqual({ op: "update", prio: 0, status: "working" });
  for (const name of ["UserPromptSubmit", "PostToolUse", "PostToolUseFailure"]) {
    expect(await claude(sb, hook(name, { prompt: "hi", tool_name: "Bash" }))).toMatchObject({ op: "update", prio: 0, status: "working" });
  }
  expect(await claude(sb, hook("PostToolUseFailure", { tool_name: "Bash", is_interrupt: true }))).toBeNull();
});

spec("BS-HK-36", "only a permission or user-blocking Notification raises attention; Elicitation does, its result works", { ...opts, entries: ["cc-status"] }, async (sb) => {
  sb.record("s1");
  const note = (extra: Record<string, unknown>) => claude(sb, hook("Notification", extra));
  // The type is authoritative: an idle nudge saying "allow" is still just an idle nudge.
  expect(await note({ notification_type: "idle_prompt", message: "please allow" })).toBeNull();
  for (const notification_type of ["permission_prompt", "worker_permission_prompt", "elicitation_dialog", "elicitation_url_dialog", "agent_needs_input"]) {
    expect(await note({ notification_type, message: "x" })).toMatchObject({ op: "update", prio: 1, status: "needsAttention" });
  }
  // No type at all (older Claude Code): the message decides.
  expect(await note({ message: "Claude needs your permission to use Bash" })).toMatchObject({ prio: 1, status: "needsAttention" });
  expect(await note({ message: "Claude is waiting for your input" })).toBeNull();

  expect(await claude(sb, hook("PermissionRequest", { tool_name: "Bash" }))).toMatchObject({ op: "update", prio: 1, status: "needsAttention" });
  expect(await claude(sb, hook("Elicitation"))).toMatchObject({ op: "update", prio: 1, status: "needsAttention" });
  expect(await claude(sb, hook("ElicitationResult"))).toMatchObject({ op: "update", prio: 0, status: "working" });
});

spec("BS-HK-37", "a manual compact says nothing; an auto compact keeps a working row working but never revives a done one", { ...opts, entries: ["cc-status"] }, async (sb) => {
  sb.record("s1");
  for (const name of ["PreCompact", "PostCompact"]) {
    const before = sb.file("sessions/s1.json").text;
    expect(await claude(sb, hook(name, { trigger: "manual" }))).toBeNull();
    expect(sb.file("sessions/s1.json").text).toBe(before);
    expect(await claude(sb, hook(name, { trigger: "auto" }))).toMatchObject({ op: "update", prio: 0, status: "working" });
  }
  sb.record("s1", { sentDone: true, op: "done", lastEvent: "done" });
  expect(await claude(sb, hook("PreCompact", { trigger: "auto" }))).toBeNull();
});

spec("BS-HK-38", "Stop finishes (or stays working for a running subagent), StopFailure and Interrupt finish, SessionEnd ends", { ...opts, entries: ["cc-status", "codex-status"] }, async (sb) => {
  sb.record("s1");
  expect(await claude(sb, hook("Stop"))).toEqual({ op: "done", prio: 0, status: "done" });
  for (const status of ["running", "pending"]) {
    expect(await claude(sb, hook("Stop", { background_tasks: [{ type: "subagent", status }] })))
      .toEqual({ op: "update", prio: 0, status: "working", detail: "delegating" }); // the Task tool's detail
  }
  // A background shell never holds the row open.
  expect(await claude(sb, hook("Stop", { background_tasks: [{ type: "shell", status: "running" }] }))).toMatchObject({ op: "done" });
  expect(await claude(sb, hook("StopFailure"))).toMatchObject({ op: "done", prio: 0, status: "done" });
  expect(await claude(sb, hook("NoSuchEvent"))).toBeNull();
  expect(await claude(sb, hook("SessionEnd"))).toMatchObject({ op: "end", prio: 0, status: "done" });

  sb.record("c1", { agent: "codex" });
  expect(await frameFor(sb, "codex-status", { ...hook("Interrupt"), session_id: "c1", turn_id: "t1" })).toMatchObject({ op: "done", prio: 0, status: "done" });
});

spec("BS-HK-38b", "Claude Code's Interrupt says the turn was interrupted, in the frame and in the record, until the next prompt; Codex's stays a plain done", { ...opts, entries: ["cc-status", "codex-status"] }, async (sb) => {
  const last = async () => sb.phone.open(sb.relay.events().at(-1)!.blob);
  sb.record("s1");
  expect(await claude(sb, hook("Interrupt", { source: "user", reason: "stop" }))).toEqual({ op: "done", prio: 0, status: "done" });
  expect(await last()).toMatchObject({ status: "done", outcome: "interrupted" });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "done", outcome: "interrupted" });
  expect(await claude(sb, hook("UserPromptSubmit", { prompt: "again" }))).toMatchObject({ status: "working" });
  expect(await last()).not.toHaveProperty("outcome");
  expect(sb.file("sessions/s1.json").json()).not.toHaveProperty("outcome");

  sb.record("c1", { agent: "codex" });
  await sb.run("codex-status", { stdin: { ...hook("Interrupt"), session_id: "c1", turn_id: "t1" } });
  expect(await last()).toMatchObject({ status: "done" });
  expect(await last()).not.toHaveProperty("outcome");
});
