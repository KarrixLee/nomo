// planOp and detailForHook rows the ledger had no vector for (Stop/SessionEnd over a blocking tool,
// update-mapped hooks and Stop after a done, computer-use request_access, Codex native tool names).
import { detailForHook, planOp } from "../../src/core/hook";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const family: LedgerFamily = {
  source: "src/core/hook.ts planOp(hookName, input, sentDone), detailForHook(hookName, toolName, toolInput)",
  note: "planOp expected null = the event sends nothing. detailForHook expected detail null = no detail key.",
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
    for (const [name, hookName, input, sentDone] of plans) {
      rows.push({ name, input: { hookName, input, sentDone }, expected: planOp(hookName, input, sentDone) });
    }
    for (const toolName of ["apply_patch", "update_plan", "view_image", "web_search", "spawn_agent", "shell", "local_shell", "Bash", "mcp__memory__create_entities"]) {
      rows.push({ name: `detailForHook codex tool ${toolName}`, input: { hookName: "PreToolUse", toolName }, expected: { detail: detailForHook("PreToolUse", toolName) ?? null } });
    }
    return rows;
  },
};
export default family;
