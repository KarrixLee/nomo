// Model-id rows the ledger had no vector for: the head-prefix first assistant model, the last Codex
// turn_context model, the config.toml top-level `model` default, the last assistant model's negatives,
// and codexSessionModel's whitespace-only hook model falling through.
import { codexConfigModel, codexModelFromRollout, codexSessionModel, firstAssistantModel, lastAssistantModel } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const asst = (model: string, extra: Record<string, unknown> = {}) => JSON.stringify({ type: "assistant", message: { model, content: [] }, ...extra });
const turnCtx = (model: string) => JSON.stringify({ timestamp: "t", type: "turn_context", payload: { cwd: "/x", model } });

const family: LedgerFamily = {
  source: "src/core/adapter.ts firstAssistantModel, lastAssistantModel, codexModelFromRollout, codexConfigModel, codexSessionModel",
  note: "expected model null = unknown (the blob omits the key; never an empty string). codexSessionModel rows run with transcriptPath \"\" and a CODEX_HOME that does not exist (no config.toml).",
  rows: async () => {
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
    for (const [name, text] of [
      ["a Task tool_use input model is not the session model", JSON.stringify({ type: "assistant", message: { model: "claude-fable-5", content: [{ type: "tool_use", name: "Task", input: { model: "opus", prompt: "go" } }] } })],
      ["a non-assistant row carrying a model field is skipped", `{"type":"progress","model":"opus"}`],
      ["no assistant line", `{"type":"user","message":{"content":"hi"}}`],
      ["an empty-string model is no model", asst("")],
      ["an unparseable line", "not json\n"],
    ] as const) add(`lastAssistantModel ${name}`, { text }, lastAssistantModel(text));
    for (const [name, input, prefix] of [
      ["the hook model beats the rollout", { model: "gpt-5-codex" }, turnCtx("gpt-5")],
      ["a whitespace-only hook model falls through to the rollout prefix", { model: "   " }, turnCtx("gpt-5")],
      ["a whitespace-only hook model with nothing else is unknown", { model: "   " }, ""],
    ] as const) add(`codexSessionModel ${name}`, { input, prefix }, await codexSessionModel({ ...input }, prefix, "", "/nonexistent-codex-home"));
    return rows;
  },
};
export default family;
