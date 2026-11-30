// Title rows mirrored from cc-status.test.ts that no vector pinned: the Codex rollout title's skips
// (noise rows, empty / <-wrapped / [$…] / [@…] messages, empty prefix, bad JSON), the Claude fallback
// title's _emphasis_ and # heading cleaning, and aiTitle's empty / bad-JSON cases.
import { aiTitle, codexSessionTitle, firstUserPrompt } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const cl = (o: unknown) => JSON.stringify(o);
const meta = cl({ timestamp: "t", type: "session_meta", payload: { session_id: "s", cwd: "." } });
const turnCtx = cl({ timestamp: "t", type: "turn_context", payload: { cwd: ".", model: "gpt-5-codex" } });
const respItem = cl({ timestamp: "t", type: "response_item", payload: { type: "message", role: "assistant", content: [] } });
const userMsg = (message: string) => cl({ timestamp: "t", type: "event_msg", payload: { type: "user_message", message, kind: "plain" } });
const user = (content: string) => cl({ type: "user", message: { role: "user", content } });

const family: LedgerFamily = {
  source: "src/core/adapter.ts codexSessionTitle, firstUserPrompt, aiTitle",
  note: "expected title null = no title (the caller falls back).",
  rows: () => {
    const rows: LedgerRow[] = [];
    const add = (name: string, transcript: string, title: string | undefined) => rows.push({ name, input: { transcript }, expected: { title: title ?? null } });
    for (const [name, transcript] of [
      ["first user_message after session_meta, turn_context and response_item noise, whitespace collapsed", [meta, turnCtx, userMsg("Fix the flaky test   in\nCI"), respItem, userMsg("a later prompt")].join("\n")],
      ["empty and <-wrapped messages are skipped", [meta, userMsg(""), userMsg("<environment_context>cwd=/x</environment_context>"), userMsg("the real ask")].join("\n")],
      ["[$…] skill and [@…] plugin invocations are skipped", [meta, userMsg("[$nomo:nomo-pair](/Users/x/.codex/plugins/nomo/skills/SKILL.md)"), userMsg("[@nomo-cc](plugin://nomo-cc@nomo) pair"), userMsg("the real ask")].join("\n")],
      ["[@…] plugin invocation alone is skipped", [meta, userMsg("[@nomo-cc](plugin://nomo-cc@nomo) pair"), userMsg("the real ask")].join("\n")],
      ["empty prefix", ""],
      ["no user_message", [meta, turnCtx, respItem].join("\n")],
      ["bad json", "not json\n{bad"],
    ] as const) add(`codexSessionTitle ${name}`, transcript, codexSessionTitle(transcript));
    for (const [name, transcript] of [
      ["markdown emphasis and backticks", user("**Fix** the `parseConfig` bug in _cc-shared_")],
      ["leading # heading marker", user("# Refactor the watchdog loop")],
    ] as const) add(`firstUserPrompt ${name}`, transcript, firstUserPrompt(transcript));
    for (const [name, transcript] of [
      ["no ai-title row", cl({ type: "user", message: { content: "hi" } })],
      ["empty aiTitle", cl({ type: "ai-title", aiTitle: "" })],
      ["empty prefix", ""],
      ["bad json", "not json\n{bad"],
    ] as const) add(`aiTitle ${name}`, transcript, aiTitle(transcript));
    return rows;
  },
};
export default family;
