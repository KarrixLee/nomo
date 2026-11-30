// Claude transcript-tail rows the ledger had no vector for: the dropped-PreToolUse backstop (a new
// question after an answered one, malformed tails, ExitPlanMode, text beside the tool_use), the parsed
// interrupt marker's negatives, and the adapter's detectInterrupt on the bare-string `message` form.
import { claudeAdapter, claudeTailPendingApproval, hasInterruptMarker } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const asstTool = (name: string, id: string) => JSON.stringify({ type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id, name, input: {} }] } });
const toolResult = (id: string) => JSON.stringify({ type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: "ok" }] } });
const line = (type: string, content: unknown) => JSON.stringify({ type, message: { role: type, content } });

const family: LedgerFamily = {
  source: "src/core/adapter.ts claudeTailPendingApproval(tail), hasInterruptMarker(line), claudeAdapter.detectInterrupt(tail)",
  rows: () => {
    const rows: LedgerRow[] = [];
    for (const [name, tail] of [
      ["a new question after an answered one is pending", [asstTool("AskUserQuestion", "toolu_1"), toolResult("toolu_1"), asstTool("AskUserQuestion", "toolu_2")].join("\n")],
      ["empty tail", ""],
      ["non-JSON tail", "not json at all"],
      ["byte-sliced leading fragment skipped, trailing question counts", ['{"type":"assist', asstTool("AskUserQuestion", "toolu_9")].join("\n")],
      ["an unanswered ExitPlanMode is pending", asstTool("ExitPlanMode", "toolu_p")],
      ["text beside the AskUserQuestion tool_use in one turn is still pending", JSON.stringify({
        type: "assistant",
        message: { role: "assistant", content: [{ type: "text", text: "which?" }, { type: "tool_use", id: "toolu_2", name: "AskUserQuestion", input: {} }] },
      })],
    ] as const) rows.push({ name: `claudeTailPendingApproval ${name}`, input: { tail }, expected: { pending: claudeTailPendingApproval(tail) } });
    for (const [name, l] of [
      ["assistant text block opening with the phrase", line("assistant", [{ type: "text", text: "[Request interrupted by user] is the marker Claude Code writes." }])],
      ["assistant string content equal to the phrase", line("assistant", "[Request interrupted by user]")],
      ["row with no type", JSON.stringify({ message: { content: "[Request interrupted by user]" } })],
      ["assistant tool-use spelling", line("assistant", [{ type: "text", text: "[Request interrupted by user for tool use]" }])],
      ["assistant prose mentioning the phrase mid-text", line("assistant", [{ type: "text", text: "The turn was interrupted by user action earlier." }])],
      ["user prose quoting the phrase mid-text", line("user", "why does it say [Request interrupted by user]?")],
      ["unparseable line", '{"type":"user","message":"[Request interrupted by user'],
      ["empty line", ""],
    ] as const) rows.push({ name: `hasInterruptMarker ${name}`, input: { line: l }, expected: { marker: hasInterruptMarker(l) } });
    for (const [name, tail] of [
      ["bare-string user message equal to the marker", `{"type":"user","message":"[Request interrupted by user]"}`],
      ["bare-string assistant message", `{"type":"assistant","message":"all done"}`],
      ["empty tail", ""],
    ] as const) rows.push({ name: `claudeAdapter.detectInterrupt ${name}`, input: { tail }, expected: { interrupted: claudeAdapter.detectInterrupt(tail) } });
    return rows;
  },
};
export default family;
