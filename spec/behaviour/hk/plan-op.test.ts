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

spec("BS-HK-2654", "Interrupt says the turn was interrupted, in the frame and in the record, until the next prompt (Claude Code and Codex)", { ...opts, entries: ["cc-status", "codex-status"] }, async (sb) => {
  const last = async () => sb.phone.open(sb.relay.events().at(-1)!.blob);
  for (const [entry, id, agent] of [["cc-status", "s1", undefined], ["codex-status", "c1", "codex"]] as const) {
    const send = async (event: Record<string, unknown>, turn_id: string) => {
      await sb.run(entry, { stdin: { ...event, session_id: id, ...(agent ? { turn_id } : {}) } });
      return last();
    };
    sb.record(id, agent ? { agent } : {});
    expect(await send(hook("Interrupt", { source: "user", reason: "stop" }), "t1")).toMatchObject({ status: "done", outcome: "interrupted" });
    expect(sb.relay.events().at(-1)).toMatchObject({ op: "done", prio: 0 });
    expect(sb.file(`sessions/${id}.json`).json()).toMatchObject({ op: "done", outcome: "interrupted" });
    const again = await send(hook("UserPromptSubmit", { prompt: "again" }), "t2");
    expect(again).toMatchObject({ status: "working" });
    expect(again).not.toHaveProperty("outcome");
    expect(sb.file(`sessions/${id}.json`).json()).not.toHaveProperty("outcome");
  }
});

spec("BS-HK-2655", "a failed Claude turn says why with our own words only, in the frame and in the record", { ...opts, entries: ["cc-status"] }, async (sb) => {
  const last = async () => sb.phone.open(sb.relay.events().at(-1)!.blob);
  for (const [error, reason] of [
    ["rate_limit", { outcomeReason: "Limit reached", stopCode: "limit" }],
    ["authentication_failed", { outcomeReason: "Sign in again", stopCode: "signIn" }],
    ["server_error", {}],
  ] as const) {
    sb.record("s1");
    await claude(sb, hook("StopFailure", { error, error_details: "secret text", last_assistant_message: "secret text" }));
    const blob = await last();
    expect(blob).toMatchObject({ status: "done", outcome: "failed", ...reason });
    if (error === "server_error") for (const key of ["outcomeReason", "stopCode"]) expect(blob).not.toHaveProperty(key);
    expect(blob).not.toHaveProperty("resetAt"); // Claude Code does not say when
    expect(JSON.stringify(blob)).not.toContain("secret");
    expect(sb.file("sessions/s1.json").text).not.toContain("secret");
    expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "done", outcome: "failed", ...reason });
  }
});

/** A Claude turn that hit its limit long ago: the row the next event goes on from. */
const stopped = (stopCode: string) => ({
  sentDone: true, op: "done", prio: 0, lastEvent: "done", turnStartedAt: 1_000, outcome: "failed", stopCode,
});

spec("BS-HK-2656", "quota_auto_resume_fired: the turn goes on by itself with a new turnStartedAt, so its good end is not shown as Failed", { ...opts, entries: ["cc-status"] }, async (sb) => {
  const last = async () => sb.phone.open(sb.relay.events().at(-1)!.blob);
  sb.record("s1", stopped("limit"));
  expect(await claude(sb, hook("Notification", { notification_type: "quota_auto_resume_fired", message: "allow" }))).toEqual({ op: "update", prio: 0, status: "working" });
  const resumed = await last();
  expect(resumed.turnStartedAt).toBeGreaterThan(1_000);
  expect(resumed).not.toHaveProperty("outcome");
  await claude(sb, hook("Stop"));
  expect(await last()).toMatchObject({ status: "done", turnStartedAt: resumed.turnStartedAt });
  expect(await last()).not.toHaveProperty("outcome");
});

spec("BS-HK-2657", "quota_auto_resume_stale: the row asks for Enter, and the turn after the Enter has a new turnStartedAt", { ...opts, entries: ["cc-status"] }, async (sb) => {
  const last = async () => sb.phone.open(sb.relay.events().at(-1)!.blob);
  for (const next of [hook("PreToolUse", { tool_name: "Bash", tool_input: {} }), hook("Stop")]) {
    sb.record("s1", stopped("limit"));
    expect(await claude(sb, hook("Notification", { notification_type: "quota_auto_resume_stale", message: "x" })))
      .toEqual({ op: "update", prio: 1, status: "needsAttention", detail: "Limit reset, press Enter on your computer" });
    expect(await last()).not.toHaveProperty("outcome");
    await claude(sb, next);
    expect((await last()).turnStartedAt).toBeGreaterThan(1_000);
    expect(await last()).not.toHaveProperty("outcome");
    expect(sb.file("sessions/s1.json").json()).not.toHaveProperty("outcome");
  }
  sb.record("s1");
  expect(await claude(sb, hook("Notification", { notification_type: "quota_auto_resume_disabled", message: "allow" }))).toBeNull();
});

spec("BS-HK-2658", "a turn that goes on after a sign-in with no new prompt has a new turnStartedAt (Claude Code and Codex)", { ...opts, entries: ["cc-status", "codex-status"] }, async (sb) => {
  for (const [entry, id, agent] of [["cc-status", "s1", undefined], ["codex-status", "c1", "codex"]] as const) {
    sb.record(id, { ...stopped("signIn"), ...(agent ? { agent } : {}) });
    await sb.run(entry, { stdin: { ...hook("PreToolUse", { tool_name: "Bash", tool_input: {} }), session_id: id } });
    const blob = await sb.phone.open(sb.relay.events().at(-1)!.blob);
    expect(blob).toMatchObject({ status: "working" });
    expect(blob.turnStartedAt).toBeGreaterThan(1_000);
  }
});

spec("BS-HK-2659", "a turn Codex reviews by itself says approvals:auto on each of its frames, and only such a turn", { ...opts, entries: ["codex-status"] }, async (sb) => {
  const context = (turn_id: string, policy: Record<string, unknown>) => ({ type: "turn_context", payload: { turn_id, ...policy } });
  const transcript_path = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1", cwd: "/tmp/p" } },
    context("t1", { approval_policy: "on-request", approvals_reviewer: "auto_review" }),
    context("t2", { approval_policy: "on-request", approvals_reviewer: "user" }),
    context("t3", { approval_policy: "never", approvals_reviewer: "auto_review" }),
  ]);
  const approvals = async (turn_id: string, event: string) => {
    await sb.run("codex-status", { stdin: { ...hook(event, { tool_name: "shell", prompt: "hi" }), session_id: "c1", turn_id, transcript_path } });
    return (await sb.phone.open(sb.relay.events().at(-1)!.blob)).approvals;
  };
  sb.record("c1", { agent: "codex" });
  for (const event of ["PreToolUse", "PostToolUse", "Stop"]) expect(await approvals("t1", event)).toBe("auto");
  expect(sb.file("sessions/c1.json").json().approvals).toBe("auto");
  // The next turn's prompt comes before its context: not known, so nothing is said (nor carried over).
  expect(await approvals("t9", "UserPromptSubmit")).toBeUndefined();
  expect(sb.file("sessions/c1.json").json()).not.toHaveProperty("approvals");
  // At its first tool call the rollout still does not say: written down, so no later hook searches it again.
  expect(await approvals("t9", "PreToolUse")).toBeUndefined();
  expect(sb.file("sessions/c1.json").json().approvals).toBe("unknown");
  for (const turn of ["t2", "t3"]) expect(await approvals(turn, "PreToolUse")).toBeUndefined();
});
