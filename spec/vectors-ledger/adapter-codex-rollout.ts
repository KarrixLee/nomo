// Codex rollout-tail classifiers the ledger had no vector for: the idle-vs-in-flight matrix, the plan
// picker's exact-wrapper-only `incomplete`, session_meta cwd, the dropped-approval backstop, and the
// desktop originator.
import {
  CODEX_ROLLOUT_IDLE_SILENCE_MS, codexDesktopOriginator, codexPidPlanPickerState, codexTailPendingApproval,
  codexTailPendingAttentionKind, codexTurnActiveFromTail, rolloutMetaCwd,
} from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const evt = (type: string) => JSON.stringify({ timestamp: "2026-07-10T02:00:00Z", type: "event_msg", payload: { type } });
const item = (type: string) => JSON.stringify({ timestamp: "2026-07-10T02:00:00Z", type: "response_item", payload: { type } });
const meta = () => JSON.stringify({ timestamp: "2026-07-10T02:00:00Z", type: "session_meta", payload: { id: "s" } });
// The approval suite's own fixture shapes (timestamp "t").
const ev = (type: string, extra: Record<string, unknown> = {}) => JSON.stringify({ timestamp: "t", type: "event_msg", payload: { type, ...extra } });
const it = (type: string, extra: Record<string, unknown> = {}) => JSON.stringify({ timestamp: "t", type: "response_item", payload: { type, ...extra } });
const proposedPlan = (text = "Ship the narrow fix.") => JSON.stringify({
  timestamp: "2026-07-29T07:27:21Z", type: "response_item",
  payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: `<proposed_plan>\n${text}\n</proposed_plan>` }] },
});
const normalAnswer = () => JSON.stringify({ type: "response_item", payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: "Done." }] } });
const originatorHead = (originator: string) => JSON.stringify({ type: "session_meta", payload: { originator, cwd: "/Users/karrix/Documents/Codex/x" } });

const family: LedgerFamily = {
  source: "src/core/adapter.ts codexTurnActiveFromTail, codexPidPlanPickerState (codexPlanPickerTailAnalysis), rolloutMetaCwd, codexTailPendingApproval, codexTailPendingAttentionKind, codexDesktopOriginator",
  note: `codexTurnActiveFromTail: idle threshold CODEX_ROLLOUT_IDLE_SILENCE_MS = ${CODEX_ROLLOUT_IDLE_SILENCE_MS}. codexPidPlanPickerState rows run with a live pid and a located rollout whose tail is input.tail (state = the tail analysis, with "incomplete" when the exact wrapper has no task_complete yet). Null = undefined.`,
  rows: async () => {
    const rows: LedgerRow[] = [];
    const S = CODEX_ROLLOUT_IDLE_SILENCE_MS;
    const turn: [string, string, number][] = [
      ["task_started stays working however long silent", evt("task_started"), S * 10],
      ...["task_complete", "turn_aborted"].flatMap((b): [string, string, number][] => {
        const tail = [evt("task_started"), item("function_call_output"), evt(b), evt("token_count")].join("\n");
        return [[`${b} last boundary is idle when fresh`, tail, 0], [`${b} last boundary is idle when long silent`, tail, S * 10]];
      }),
      ["session_meta only is idle", meta(), 0],
      ["empty tail is idle", "", 0],
      ["no boundary with recent traffic is working", [item("reasoning"), evt("agent_message"), item("function_call")].join("\n"), S - 1],
      ["no boundary silent at the threshold is idle", [item("reasoning"), evt("agent_message")].join("\n"), S],
      ["byte-sliced first line is skipped", `d","payload":{"type":"task_started"}}\n${evt("task_complete")}`, 0],
    ];
    for (const [name, tail, silentForMs] of turn) rows.push({ name: `codexTurnActiveFromTail ${name}`, input: { tail, silentForMs }, expected: { active: codexTurnActiveFromTail(tail, silentForMs) } });
    const pickers: [string, string][] = [
      ["ordinary final is none", normalAnswer()],
      ["unclosed wrapper is none", proposedPlan("x").replace("</proposed_plan>", "")],
      ["exact wrapper without task_complete is incomplete", [evt("task_started"), proposedPlan()].join("\n")],
      ["exact wrapper then task_complete is pending", [evt("task_started"), proposedPlan(), evt("task_complete")].join("\n")],
    ];
    for (const [name, tail] of pickers) {
      const state = await codexPidPlanPickerState(42, { isAlive: () => true, rolloutOf: async () => "/r/rollout.jsonl", readTail: async () => tail });
      rows.push({ name: `codexPlanPickerTailAnalysis ${name}`, input: { tail }, expected: { state } });
    }
    for (const [name, head] of [["empty", ""], ["other type", evt("task_complete")], ["byte-sliced", `{"type":"session_meta","payload":{"cwd":`]] as const) {
      rows.push({ name: `rolloutMetaCwd ${name}`, input: { head }, expected: { cwd: rolloutMetaCwd(head) ?? null } });
    }
    const approvals: [string, string][] = [
      ["ordinary shell call is not pending", it("function_call", { name: "shell", call_id: "c1" })],
      ["ordinary apply_patch call is not pending", it("function_call", { name: "apply_patch", call_id: "c2" })],
      ["exec approval request has no attention kind", ev("exec_approval_request", { call_id: "c1" })],
      ["resolved by function_call_output", [ev("exec_approval_request", { call_id: "c1" }), it("function_call_output", { call_id: "c1" })].join("\n")],
      ["resolved by custom_tool_call_output", [ev("exec_approval_request"), it("custom_tool_call_output")].join("\n")],
      ["resolved by exec_command_end", [ev("exec_approval_request"), ev("exec_command_end", { call_id: "c1" })].join("\n")],
      ["resolved by patch_apply_end", [ev("apply_patch_approval_request"), ev("patch_apply_end")].join("\n")],
      ["resolved by task_complete", [ev("exec_approval_request"), ev("task_complete")].join("\n")],
      ["resolved by turn_aborted", [ev("exec_approval_request"), ev("turn_aborted")].join("\n")],
      ["resolved by task_started", [ev("exec_approval_request"), ev("task_started")].join("\n")],
      ["resolved by user_message", [ev("exec_approval_request"), ev("user_message", { message: "go on" })].join("\n")],
      ["second request after a resolved one is pending", [
        ev("exec_approval_request", { call_id: "c1" }), it("function_call_output", { call_id: "c1" }), it("function_call", { name: "shell" }), ev("exec_approval_request", { call_id: "c2" }),
      ].join("\n")],
      ["no approval events", [ev("task_started"), it("function_call", { name: "shell" }), it("function_call_output", { call_id: "c1" }), ev("task_complete")].join("\n")],
      ["empty tail", ""],
      ["non-JSON tail", "not json at all"],
      ["leading byte-sliced fragment skipped, trailing request counts", ['pe":"exec_approval_re', ev("exec_approval_request")].join("\n")],
      ["trailing byte-sliced fragment skipped, resolution beneath counts", [ev("exec_approval_request"), it("function_call_output"), '{"type":"event_'].join("\n")],
    ];
    for (const [name, tail] of approvals) {
      rows.push({ name: `codexTailPendingApproval ${name}`, input: { tail }, expected: { pending: codexTailPendingApproval(tail), attentionKind: codexTailPendingAttentionKind(tail) ?? null } });
    }
    for (const [name, head] of [
      ...["Codex Desktop", "codex_work_desktop", "codex-tui", "codex_exec", "Claude Code", "nomo", ""].map((o) => [`originator ${JSON.stringify(o)}`, originatorHead(o)] as const),
      ["non-JSON head", "not json at all"] as const,
    ]) rows.push({ name: `codexDesktopOriginator ${name}`, input: { head }, expected: { desktop: codexDesktopOriginator(head) } });
    return rows;
  },
};
export default family;
