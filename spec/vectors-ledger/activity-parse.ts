// Ledger vectors: src/core/activity.ts line parsers — which transcript lines become a turn / usage event
// and which are skipped (mirrors src/core/activity.test.ts "turns: real prompts only", "corrupt lines…").
import { parseClaudeLine, parseCodexLine, type CodexFileState } from "../../src/core/activity";
import type { LedgerFamily } from "../gen-vectors-ledger";

const TS = "2026-11-03T01:00:00Z";
const user = (uuid: string, content: unknown = "hi", extra = {}) => JSON.stringify({
  type: "user", userType: "external", timestamp: TS, sessionId: "s1", uuid, message: { role: "user", content }, ...extra,
});
const json = (x: unknown) => (x == null ? null : JSON.parse(JSON.stringify(x)));
const cc = (name: string, line: string) => ({ name: `parseClaudeLine ${name}`, input: { line }, expected: json(parseClaudeLine(line)) });
const cx = (name: string, line: string, st: CodexFileState) => {
  const state = { ...st };
  const ev = parseCodexLine(line, state);
  return { name: `parseCodexLine ${name}`, input: { line, state: st }, expected: { event: json(ev), state } };
};

const family: LedgerFamily = {
  source: "src/core/activity.ts (parseClaudeLine, parseCodexLine)",
  note: "expected null = skipped. parseCodexLine also records the per-file state after the line.",
  rows: () => [
    cc("plain external prompt is a turn", user("u1")),
    cc("text block prompt is a turn", user("u6", [{ type: "text", text: "do it" }])),
    cc("tool_result echo is not a turn", user("u2", [{ type: "tool_result", content: "x" }])),
    cc("isMeta is not a turn", user("u3", "x", { isMeta: true })),
    cc("task-notification is not a turn", user("u4", "<task-notification>x")),
    cc("isSidechain is not a turn", user("u5", "x", { isSidechain: true })),
    cc("broken JSON", '{"type":"assistant", broken'),
    cc("non-finite timestamp", '{"type":"assistant","timestamp":"nope"}'),
    cc("assistant without usage", `{"type":"assistant","timestamp":"${TS}"}`),
    cc("unknown type", JSON.stringify({ type: "weird", payload: 1 })),
    cx("token_count with info null", '{"type":"event_msg","payload":{"type":"token_count","info":null}}', { sid: "x" }),
  ],
};
export default family;
