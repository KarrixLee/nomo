// HK: Live-hold yield and Plan picker — mid-turn events step aside for a live approval hold, and a
// Codex Stop that lands on the hookless Plan picker stays in the attention queue.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };

const hook = (hook_event_name: string, extra: Record<string, unknown> = {}) =>
  ({ session_id: "s1", hook_event_name, cwd: "/tmp/p", transcript_path: "", ...extra });

spec("BS-HK-39", "mid-turn events are dropped whole under a live hold; turn ends land; a dead or stale hold does not count", opts, async (sb) => {
  sb.record("s1");
  const hold = (fields: Record<string, unknown> = {}) => sb.write("sessions/s1.hold", { blob: "x", at: Date.now(), pid: sb.livePid(), ...fields });
  const yielding = [
    hook("PostToolUseFailure", { tool_name: "Bash" }),
    hook("PreToolUse", { tool_name: "Bash", tool_input: { command: "ls" } }),
    hook("PostToolUse", { tool_name: "Bash", tool_input: { command: "ls" } }),
    hook("PreCompact", { trigger: "auto" }),
    hook("PostCompact", { trigger: "auto" }),
    hook("Elicitation"),
    hook("ElicitationResult"),
    hook("Notification", { notification_type: "agent_needs_input", message: "x" }),
    hook("Stop", { background_tasks: [{ type: "subagent", status: "running" }] }),
  ];

  hold();
  const before = sb.file("sessions/s1.json").text;
  for (const event of yielding) await sb.run("cc-status", { stdin: event });
  expect(sb.relay.requests).toEqual([]);
  expect(sb.file("sessions/s1.json").text).toBe(before);
  expect(sb.trace("hold-yield").map((t) => t.hook_event_name)).toEqual(yielding.map((e) => e.hook_event_name));

  // A dead holder, or a marker past its 10-minute TTL, is no hold at all.
  for (const stale of [{ pid: await sb.deadPid() }, { at: Date.now() - 600_001 }]) {
    hold(stale);
    await sb.run("cc-status", { stdin: hook("PostToolUseFailure", { tool_name: "Bash" }) });
  }
  expect(sb.relay.events().map((e) => e.op)).toEqual(["update", "update"]);

  // Turn ends always land over a live hold.
  hold();
  await sb.run("cc-status", { stdin: hook("Stop") });
  await sb.run("cc-status", { stdin: hook("StopFailure") });
  expect(sb.relay.events().map((e) => e.op)).toEqual(["update", "update", "done", "done"]);
});

/** A Codex rollout whose last turn is a final <proposed_plan>, with or without the trailing task_complete. */
function planRollout(sb: Sandbox, id: string, plan: string, completed: boolean): string {
  return sb.codexRollout(id, [
    { timestamp: "2026-07-07T16:14:10.165Z", type: "session_meta", payload: { id, cwd: "/tmp/p" } },
    { type: "event_msg", payload: { type: "user_message", message: "Plan it" } },
    { type: "event_msg", payload: { type: "task_started" } },
    { type: "response_item", payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: `<proposed_plan>\n${plan}\n</proposed_plan>` }] } },
    ...(completed ? [{ type: "event_msg", payload: { type: "task_complete" } }] : []),
  ]);
}

spec("BS-HK-40", "a Codex Stop on a pending Plan picker raises a userInput attention with a fitted plan and uploads the whole plan", opts, async (sb) => {
  const plan = `# Plan\n\n${"x".repeat(5000)}`;
  sb.record("c1", { agent: "codex" });
  await sb.run("codex-status", { stdin: { ...hook("Stop"), session_id: "c1", turn_id: "t1", transcript_path: planRollout(sb, "c1", plan, true) } });

  const [env] = sb.relay.events();
  expect(env).toMatchObject({ sessionId: "c1", op: "update", prio: 1, attentionKind: "userInput" });
  expect(Object.keys(env).slice(-2)).toEqual(["attentionKind", "blob"]);
  expect(env.blob.length).toBeLessThanOrEqual(3008);
  const blob = await sb.phone.open(env.blob);
  expect(blob.status).toBe("needsAttention");
  expect(blob.plan.endsWith("\n…")).toBe(true);
  expect(Array.from(blob.plan as string).length).toBeLessThanOrEqual(1800);
  expect(Object.keys(blob).indexOf("plan")).toBeGreaterThan(Object.keys(blob).indexOf("pluginVersion"));
  if ("dbg" in blob) expect(blob.dbg).toMatch(/^\S+ ev:stop cls:pending mk:p dq:na\(na\) ttl:0m by:h$/);

  const rec = sb.file("sessions/c1.json").json();
  expect(rec).toMatchObject({ pendingPlanPicker: true, planPickerPendingSince: rec.ts, planFull: plan, attentionKind: "userInput" });

  const [full] = sb.relay.find("POST /v1/cc/full");
  expect(full!.json).toMatchObject({ v: 2, sessionId: "c1", what: "plan" });
  expect(await sb.phone.open(full!.json.blob)).toMatchObject({ sessionId: "c1", what: "plan", content: plan, complete: true });

  expect(sb.trace("plan-picker").at(-1)).toEqual({
    ts: expect.any(Number), pid: expect.any(Number), event: "plan-picker", sessionId: "c1", source: "hook", classifier: "pending",
    marker: "set-pending", daemonQuery: "not-queried", daemonIgnored: false, ttlFired: false, settle: "none", correctionPosted: false, doneBy: null,
  });

  // The final plan is written but its task_complete is not: keep working and leave the verification marker.
  sb.record("c2", { agent: "codex" });
  await sb.run("codex-status", { stdin: { ...hook("Stop"), session_id: "c2", turn_id: "t1", transcript_path: planRollout(sb, "c2", "Short plan", false) } });
  const env2 = sb.relay.events().at(-1);
  expect(env2).toMatchObject({ sessionId: "c2", op: "update", prio: 0 });
  expect(env2).not.toHaveProperty("attentionKind");
  const blob2 = await sb.phone.open(env2.blob);
  expect(blob2.status).toBe("working");
  expect(blob2).not.toHaveProperty("plan");
  expect(blob2.dbg).toMatch(/^\S+ ev:stop cls:incomplete mk:v dq:na\(na\) ttl:0m by:h$/);
  expect(sb.file("sessions/c2.json").json()).toMatchObject({ planPickerVerificationPending: true, planPickerPendingSince: expect.any(Number) });
  expect(sb.relay.find("POST /v1/cc/full")).toHaveLength(1);
});
