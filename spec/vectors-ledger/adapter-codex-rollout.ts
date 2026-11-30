// Codex rollout-tail classifiers the ledger had no vector for: the idle-vs-in-flight matrix, the plan
// picker's exact-wrapper-only `incomplete` (and the captured 0.146.0 5 s flush-gap tail), its explicit
// resolutions, an unreadable rollout, session_meta cwd, the dropped-approval backstop (request_user_input
// included, with its preview), and the desktop originator.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  CODEX_ROLLOUT_IDLE_SILENCE_MS, codexAdapter, codexDesktopOriginator, codexPidPlanPickerState, codexPlanPickerStateFromTail,
  codexTailPendingApproval, codexTailPendingAttentionKind, codexTailPendingUserInputDetail, codexTurnActiveFromTail,
  requestUserInputDetail, rolloutMetaCwd,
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
// The captured Codex 0.146.0 tail: the plan wrapper is durable 5.1 s before task_complete is flushed.
const real0146Tail = readFileSync(join(import.meta.dir, "../../src/core/fixtures/codex-0.146-plan-picker-5s-flush-tail.jsonl"), "utf8").trim();
const originatorHead = (originator: string) => JSON.stringify({ type: "session_meta", payload: { originator, cwd: "/Users/karrix/Documents/Codex/x" } });

const family: LedgerFamily = {
  source: "src/core/adapter.ts codexTurnActiveFromTail, codexPidPlanPickerState (codexPlanPickerTailAnalysis), codexPlanPickerStateFromTail, rolloutMetaCwd, codexTailPendingApproval, codexTailPendingAttentionKind, codexTailPendingUserInputDetail, requestUserInputDetail, codexAdapter.tailPendingAttentionKind/Detail, codexDesktopOriginator",
  note: `codexTurnActiveFromTail: idle threshold CODEX_ROLLOUT_IDLE_SILENCE_MS = ${CODEX_ROLLOUT_IDLE_SILENCE_MS}. codexPidPlanPickerState rows run with a live pid and a located rollout whose tail is input.tail (state = the tail analysis, with "incomplete" when the exact wrapper has no task_complete yet); input.readError = the tail read throws that error. The 0.146 rows' tail is src/core/fixtures/codex-0.146-plan-picker-5s-flush-tail.jsonl (trimmed), "before task_complete" = without its last line. Null = undefined.`,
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
    const before0146 = real0146Tail.split("\n").slice(0, -1).join("\n");
    for (const [name, tail] of [["0.146 fixture before task_complete", before0146], ["0.146 fixture with task_complete", real0146Tail]] as const) {
      const state = await codexPidPlanPickerState(937, { isAlive: () => true, rolloutOf: async () => "/r/019faef9.jsonl", readTail: async () => tail });
      rows.push({ name: `codexPlanPickerTailAnalysis ${name}`, input: { tail }, expected: { state } });
    }
    const unreadable = await codexPidPlanPickerState(42, { isAlive: () => true, rolloutOf: async () => "/r/rollout.jsonl", readTail: async () => { throw new Error("ENOENT"); } });
    rows.push({ name: "codexPlanPickerTailAnalysis unreadable rollout is unknown", input: { readError: "ENOENT" }, expected: { state: unreadable } });
    const pending = [evt("task_started"), proposedPlan(), evt("task_complete")];
    for (const [name, tail] of [
      ["0.146 fixture before task_complete is none", before0146],
      ["0.146 fixture with task_complete is pending", real0146Tail],
      ["pending then a later task_started is resolved", [...pending, evt("task_started")].join("\n")],
      ["pending then a later user_message is resolved", [...pending, evt("user_message")].join("\n")],
    ] as const) rows.push({ name: `codexPlanPickerStateFromTail ${name}`, input: { tail }, expected: { state: codexPlanPickerStateFromTail(tail) } });
    for (const [name, head] of [["empty", ""], ["other type", evt("task_complete")], ["byte-sliced", `{"type":"session_meta","payload":{"cwd":`]] as const) {
      rows.push({ name: `rolloutMetaCwd ${name}`, input: { head }, expected: { cwd: rolloutMetaCwd(head) ?? null } });
    }
    const uiRequest = it("function_call", { name: "request_user_input", call_id: "q1", arguments: JSON.stringify({ questions: [{ id: "scope", header: "Scope", question: "Which API should we keep?" }] }) });
    const uiOutput = it("function_call_output", { call_id: "q1", output: '{"answers":{}}' });
    const approvals: [string, string][] = [
      ["trailing exec request after a shell call is pending", [ev("task_started"), it("function_call", { name: "shell" }), ev("exec_approval_request", { call_id: "c1", command: ["rm", "-rf", "x"] })].join("\n")],
      ["trailing apply_patch request is pending", [it("function_call", { name: "apply_patch" }), ev("apply_patch_approval_request", { call_id: "c2" })].join("\n")],
      ["token_count and agent_message after the request are noise, still pending", [ev("exec_approval_request", { call_id: "c1" }), ev("token_count"), ev("agent_message", { message: "thinking" })].join("\n")],
      ["request_user_input call is pending", [ev("task_started"), uiRequest].join("\n")],
      ["request_user_input resolved by its function_call_output", [ev("task_started"), uiRequest, uiOutput].join("\n")],
      ["request_user_input then its output, no task_started", [uiRequest, uiOutput].join("\n")],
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
      rows.push({ name: `codexTailPendingApproval ${name}`, input: { tail }, expected: { pending: codexTailPendingApproval(tail), attentionKind: codexTailPendingAttentionKind(tail) ?? null, userInputDetail: codexTailPendingUserInputDetail(tail) ?? null } });
    }
    for (const [name, toolInput] of [
      ["padded header and question are whitespace-cleaned", { questions: [{ header: "  Scope ", question: " Keep   the API? " }] }],
      ["JSON-string arguments with an empty header", JSON.stringify({ questions: [{ header: "", question: "Use SQLite?" }] })],
      ["a question already opening with its header is not doubled", { questions: [{ header: "Scope", question: "Scope: Keep it?" }] }],
      ["not JSON", "not-json"],
      ["no questions", { questions: [] }],
    ] as const) rows.push({ name: `requestUserInputDetail ${name}`, input: { toolInput }, expected: { detail: requestUserInputDetail(toolInput) ?? null } });
    for (const [name, tail] of [
      ["exec request", ev("exec_approval_request")],
      ["task_complete", ev("task_complete")],
      ["request_user_input with JSON arguments", it("function_call", { name: "request_user_input", arguments: JSON.stringify({ questions: [{ header: "Mode", question: "Fast or safe?" }] }) })],
      ["request_user_input with malformed arguments keeps the userInput kind", it("function_call", { name: "request_user_input", arguments: "not-json" })],
    ] as const) rows.push({ name: `codexAdapter tail seams ${name}`, input: { tail }, expected: {
      pending: codexAdapter.tailShowsPendingApproval!(tail),
      attentionKind: codexAdapter.tailPendingAttentionKind!(tail) ?? null,
      detail: codexAdapter.tailPendingAttentionDetail!(tail) ?? null,
    } });
    for (const [name, head] of [
      ...["Codex Desktop", "codex_work_desktop", "codex-tui", "codex_exec", "Claude Code", "nomo", ""].map((o) => [`originator ${JSON.stringify(o)}`, originatorHead(o)] as const),
      ["non-JSON head", "not json at all"] as const,
    ]) rows.push({ name: `codexDesktopOriginator ${name}`, input: { head }, expected: { desktop: codexDesktopOriginator(head) } });
    return rows;
  },
};
export default family;
