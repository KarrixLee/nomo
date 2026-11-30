// Model-id rows the ledger had no vector for: the head-prefix first assistant model, the last Codex
// turn_context model, and the config.toml top-level `model` default.
import { codexConfigModel, codexModelFromRollout, firstAssistantModel } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const asst = (model: string, extra: Record<string, unknown> = {}) => JSON.stringify({ type: "assistant", message: { model, content: [] }, ...extra });
const turnCtx = (model: string) => JSON.stringify({ timestamp: "t", type: "turn_context", payload: { cwd: "/x", model } });

const family: LedgerFamily = {
  source: "src/core/adapter.ts firstAssistantModel, codexModelFromRollout, codexConfigModel",
  note: "expected model null = unknown (the blob omits the key; never an empty string).",
  rows: () => {
    const rows: LedgerRow[] = [];
    const add = (name: string, input: Record<string, unknown>, model: string | undefined) => rows.push({ name, input, expected: { model: model ?? null } });
    for (const [name, text] of [
      ["the first assistant line wins", [`{"type":"user","message":{"content":"hi"}}`, asst("claude-opus-4-5"), asst("claude-fable-5")].join("\n")],
      ["empty", ""],
    ] as const) add(`firstAssistantModel ${name}`, { text }, firstAssistantModel(text));
    for (const [name, text] of [
      ["the last turn_context wins over noise and a byte-sliced fragment", [
        `{"type":"session_meta","payload":{"cwd":"/x"}}`, turnCtx("gpt-5"), `{"type":"event_msg","payload":{"type":"task_started"}}`,
        turnCtx("gpt-5-codex"), `{"type":"event_msg","payload":{"type":"token_count"}}`, `ontext","payload":{"model":"sliced-turn_context"`,
      ].join("\n")],
      ["empty", ""],
      ["whitespace model", turnCtx(" ")],
    ] as const) add(`codexModelFromRollout ${name}`, { text }, codexModelFromRollout(text));
    for (const [name, toml] of [
      ["basic string, table keys skipped", 'model = "gpt-5-codex"\n\n[table]\nmodel = "nope"\n'],
      ["literal string", "model = 'gpt-5'\n"],
      ["trailing comment", 'model = "gpt-5-codex" # the default\n'],
      ["only a table key", '[profile.x]\nmodel = "nope"\n'],
      ["empty string", 'model = ""\n'],
      ["non-string", "model = 42\n"],
      ["empty file", ""],
    ] as const) add(`codexConfigModel ${name}`, { toml }, codexConfigModel(toml));
    return rows;
  },
};
export default family;
