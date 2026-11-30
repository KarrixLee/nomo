// planOp, detailForHook, isPermissionNotification and yieldsToLiveHold rows the ledger had no vector for
// (Stop/SessionEnd over a blocking tool, update-mapped hooks and Stop after a done, computer-use
// request_access, Codex native tool names, the dropped Notification types, compaction without a trigger
// or before a done, every background_tasks shape a Stop can carry, the hold-yielding event set).
import { detailForHook, isPermissionNotification, planOp, yieldsToLiveHold } from "../../src/core/hook";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const family: LedgerFamily = {
  source: "src/core/hook.ts planOp(hookName, input, sentDone), detailForHook(hookName, toolName, toolInput), isPermissionNotification(input), yieldsToLiveHold(hookName, input)",
  note: "planOp expected null = the event sends nothing. detailForHook expected detail null = no detail key. isPermissionNotification / yieldsToLiveHold expected is the boolean.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const base = { session_id: "s", cwd: "/x" };
    const plans: [string, string, Record<string, unknown>, boolean][] = [
      ["planOp stop carrying a blocking tool_name AskUserQuestion is done", "Stop", { ...base, tool_name: "AskUserQuestion" }, false],
      ["planOp session end carrying a blocking tool_name ExitPlanMode is end", "SessionEnd", { ...base, tool_name: "ExitPlanMode" }, false],
      ["planOp prompt after a done is a working update", "UserPromptSubmit", base, true],
      ["planOp tool use after a done is a working update", "PreToolUse", base, true],
      ["planOp stop after a done stays done", "Stop", base, true],
      ["planOp computer-use request_access needs attention", "PreToolUse", { tool_name: "mcp__computer-use__request_access" }, false],
    ];
    // Notification: the elicitation twins raise attention; every other typed notification is dropped,
    // whatever its message says (the type is authoritative).
    for (const type of ["elicitation_dialog", "elicitation_url_dialog"]) {
      plans.push([`planOp notification ${type} needs attention`, "Notification", { ...base, notification_type: type, message: "x" }, false]);
    }
    for (const type of ["elicitation_complete", "elicitation_response", "idle_prompt", "auth_success", "agent_completed", "quota_auto_resume_disabled"]) {
      plans.push([`planOp notification ${type} with permission words sends nothing`, "Notification", { ...base, notification_type: type, message: "Please allow permission to approve" }, false]);
    }
    // Compaction: auto is mid-turn working, manual never speaks, no trigger keeps the mid-turn reading,
    // and an auto compaction (or compact SessionStart) over a done plans nothing.
    plans.push(
      ["planOp post compact auto is working", "PostCompact", { ...base, trigger: "auto", compact_summary: "…" }, false],
      ["planOp post compact manual sends nothing", "PostCompact", { ...base, trigger: "manual", compact_summary: "…" }, false],
      ["planOp pre compact manual after a done sends nothing", "PreCompact", { ...base, trigger: "manual" }, true],
      ["planOp post compact manual after a done sends nothing", "PostCompact", { ...base, trigger: "manual" }, true],
      ["planOp pre compact without a trigger is working", "PreCompact", base, false],
      ["planOp pre compact auto after a done sends nothing", "PreCompact", { ...base, trigger: "auto" }, true],
      ["planOp post compact auto after a done sends nothing", "PostCompact", { ...base, trigger: "auto", compact_summary: "…" }, true],
      ["planOp session start compact before a done is a start", "SessionStart", { ...base, source: "compact" }, false],
    );
    for (const source of ["startup", "resume", "clear"]) {
      plans.push([`planOp session start ${source} after a done is a working update`, "SessionStart", { ...base, source }, true]);
    }
    plans.push(["planOp session start without a source after a done is a working update", "SessionStart", base, true]);
    // Stop: only a running or pending SUBAGENT keeps the row working.
    const stops: [string, unknown][] = [
      ["a running subagent", [{ id: "t1", type: "subagent", status: "running", description: "audit", agent_type: "Explore" }]],
      ["a pending subagent", [{ id: "t6", type: "subagent", status: "pending" }]],
      ["an empty list", []],
      ["a running shell", [{ id: "t2", type: "shell", status: "running", command: "tail -f log" }]],
      ["a running monitor", [{ id: "t3", type: "monitor", status: "running" }]],
      ["a pending shell", [{ id: "t7", type: "shell", status: "pending" }]],
      ["a completed subagent", [{ id: "t4", type: "subagent", status: "completed" }]],
      ["a subagent with no status", [{ id: "t5", type: "subagent" }]],
      ["a non-array background_tasks", "subagent"],
      ["malformed entries", [null, "subagent", 3]],
    ];
    for (const [what, background_tasks] of stops) {
      plans.push([`planOp stop with ${what}`, "Stop", { ...base, hook_event_name: "Stop", background_tasks, session_crons: [] }, false]);
    }
    // User-blocking tools stay blocking after a done; the answer resumes working.
    for (const tool_name of ["AskUserQuestion", "ExitPlanMode", "request_user_input"]) {
      plans.push([`planOp ${tool_name} after a done needs attention`, "PreToolUse", { ...base, tool_name }, true]);
    }
    plans.push(
      ["planOp request_user_input needs attention", "PreToolUse", { ...base, tool_name: "request_user_input" }, false],
      ["planOp request_user_input answer resumes working", "PostToolUse", { ...base, tool_name: "request_user_input" }, false],
    );
    for (const [name, hookName, input, sentDone] of plans) {
      rows.push({ name, input: { hookName, input, sentDone }, expected: planOp(hookName, input, sentDone) });
    }
    for (const toolName of ["apply_patch", "update_plan", "view_image", "web_search", "spawn_agent", "shell", "local_shell", "Bash", "mcp__memory__create_entities"]) {
      rows.push({ name: `detailForHook codex tool ${toolName}`, input: { hookName: "PreToolUse", toolName }, expected: { detail: detailForHook("PreToolUse", toolName) ?? null } });
    }
    // isPermissionNotification: a type decides when present; the message sniff is the no-type fallback.
    const permission: [string, Record<string, unknown>][] = [];
    for (const type of ["idle_prompt", "auth_success", "agent_completed", "quota_auto_resume_disabled", "elicitation_dialog"]) {
      permission.push([`typed ${type} with permission words`, { notification_type: type, message: "Allow? Claude needs your permission to approve" }]);
    }
    permission.push(
      ["typed permission_prompt with an empty message", { notification_type: "permission_prompt", message: "" }],
      ["typed permission_prompt without a message", { notification_type: "permission_prompt" }],
      ["untyped needs your permission", { message: "Claude needs your permission to use Bash" }],
      ["untyped allow", { message: "Allow edits to this file?" }],
      ["untyped approve", { message: "Please approve this command" }],
      ["untyped idle nudge", { message: "Claude is waiting for your input" }],
      ["no fields", {}],
    );
    for (const [name, input] of permission) {
      rows.push({ name: `isPermissionNotification ${name}`, input: { input }, expected: isPermissionNotification(input) });
    }
    // yieldsToLiveHold: the NOM-67 mid-turn events yield; turn ends and the pre-existing events land.
    const yields: [string, Record<string, unknown>][] = [
      ...["PostToolUseFailure", "PreCompact", "PostCompact", "Elicitation", "ElicitationResult"].map((h) => [h, {}] as [string, Record<string, unknown>]),
      ["Notification", { notification_type: "elicitation_dialog" }],
      ["Notification", { notification_type: "permission_prompt" }],
      ["Stop", { background_tasks: [{ type: "subagent", status: "running" }] }],
      ["Stop", { background_tasks: [] }],
      ...["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "SessionEnd", "Stop", "StopFailure", "Interrupt"].map((h) => [h, {}] as [string, Record<string, unknown>]),
    ];
    for (const [hookName, input] of yields) {
      const what = Object.keys(input).length ? ` ${JSON.stringify(input)}` : "";
      rows.push({ name: `yieldsToLiveHold ${hookName}${what}`, input: { hookName, input }, expected: yieldsToLiveHold(hookName, input) });
    }
    return rows;
  },
};
export default family;
