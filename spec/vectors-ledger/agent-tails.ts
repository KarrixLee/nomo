// Transcript-tail readers (src/core/adapter.ts lastTurnLine, codexLastTurnEvent, claudeTailPendingApproval;
// src/entries/cc-watchdog.ts tailShowsInterrupt). Inputs mirror src/entries/cc-watchdog.test.ts.
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { claudeTailPendingApproval, codexLastTurnEvent, lastTurnLine } from "../../src/core/adapter";
import { tailShowsInterrupt } from "../../src/entries/cc-watchdog";

const row = (o: unknown) => JSON.stringify(o);
const userTurn = (text: string) => row({ type: "user", message: { role: "user", content: [{ type: "text", text }] } });
const asstTurn = (text: string) => row({ type: "assistant", message: { role: "assistant", content: [{ type: "text", text }] } });
const ev = (type: string, extra: Record<string, unknown> = {}) => JSON.stringify({ timestamp: "t", type: "event_msg", payload: { type, ...extra } });

const family: LedgerFamily = {
  source: "src/core/adapter.ts (lastTurnLine, codexLastTurnEvent, claudeTailPendingApproval), src/entries/cc-watchdog.ts tailShowsInterrupt",
  note: "input.tail is the raw tail text (lines joined by \\n). expected null = no line / no boundary.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const push = (name: string, input: unknown, expected: unknown) => rows.push({ name, input, expected });

    for (const [name, tail] of [
      ["truncated first line skipped", ['_id":"abc","type":"assistant","message":{"content":"tail"}}', userTurn("the real last turn")].join("\n")],
      ["truncated trailing partial write skipped", [userTurn("done turn"), '{"type":"assist'].join("\n")],
      ["system-only line → null", row({ type: "system", x: 1 })],
      ["empty → null", ""],
      ["non-JSON → null", "not json at all"],
      ["JSON scalar and array lines skipped", [asstTurn("x"), "42", "[1,2]", "null"].join("\n")],
    ] as const) push(`lastTurnLine ${name}`, { tail }, lastTurnLine(tail));

    for (const [name, tail] of [
      ["agent_message only → null", ev("agent_message", { message: "x" })],
      ["empty → null", ""],
      ["non-JSON → null", "not json at all"],
      ["event_msg substring in a non-event row → null", row({ type: "response_item", note: "event_msg", payload: { type: "task_started" } })],
      ["last boundary wins over trailing noise", [ev("task_started"), ev("agent_message"), ev("turn_aborted"), ev("token_count")].join("\n")],
    ] as const) push(`codexLastTurnEvent ${name}`, { tail }, codexLastTurnEvent(tail));

    for (const [name, tail, agent] of [
      ["codex turn_aborted → interrupt", ev("turn_aborted"), "codex"],
      ["codex task_complete → not", ev("task_complete"), "codex"],
      ["codex abort then task_started → not", [ev("turn_aborted"), ev("task_started")].join("\n"), "codex"],
      ["claude interrupt marker → interrupt", userTurn("[Request interrupted by user]"), "claude"],
      ["claude ordinary assistant turn → not", asstTurn("still working"), "claude"],
      ["codex turn_aborted read for a claude row → not", ev("turn_aborted"), "claude"],
      ["unknown agent → not", userTurn("[Request interrupted by user]"), "some-future-agent"],
    ] as const) push(`tailShowsInterrupt ${name}`, { tail, agent }, tailShowsInterrupt(tail, agent));

    const cmuxTail = [
      row({ type: "assistant", isSidechain: false, message: { role: "assistant", content: [{ type: "text", text: "All done — the fix is in." }] } }),
      row({ type: "attachment" }), row({ type: "system", subtype: "resume" }), row({ type: "ai-title", title: "Investigate x" }),
      row({ type: "last-prompt" }), row({ type: "mode" }), row({ type: "permission-mode", mode: "auto" }),
    ].join("\n");
    const askTail = [
      row({ type: "assistant", isSidechain: false, message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_ask1", name: "AskUserQuestion", input: {} }] } }),
      row({ type: "permission-mode", mode: "auto" }),
    ].join("\n");
    push("claudeTailPendingApproval old assistant text + cmux metadata rows → not pending", { tail: cmuxTail }, claudeTailPendingApproval(cmuxTail));
    push("claudeTailPendingApproval unanswered AskUserQuestion + permission-mode row → pending", { tail: askTail }, claudeTailPendingApproval(askTail));
    return rows;
  },
};
export default family;
