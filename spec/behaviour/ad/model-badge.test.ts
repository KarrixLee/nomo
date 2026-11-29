// AD: Model badge — the blob's optional `model` from the agent's own data.
import { expect } from "bun:test";
import { spec } from "../../harness";

const direct = { env: { NOMO_OUTBOX: "0" } };

spec("BS-AD-06", "the Claude model is the newest main-chain assistant model; sidechains, <synthetic> and Task inputs never count", direct, async (sb) => {
  const assistant = (model: string, extra: Record<string, unknown> = {}, content: unknown[] = []) =>
    ({ type: "assistant", ...extra, message: { role: "assistant", model, content } });
  const transcript = sb.claudeTranscript([
    assistant("claude-a"),
    assistant("claude-b", {}, [{ type: "tool_use", id: "toolu_1", name: "Task", input: { model: "opus", prompt: "x" } }]),
    assistant("claude-c", { isSidechain: true }),
    assistant("<synthetic>"),
  ]);
  const bare = sb.claudeTranscript([{ type: "user", message: { role: "user", content: "hi" } }], "bare");
  for (const [sid, path] of [["s1", transcript], ["s2", bare]]) {
    await sb.run("cc-status", { stdin: { session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "go", cwd: "/tmp/p", transcript_path: path } });
  }
  const [withModel, without] = await Promise.all(sb.relay.events().map((e) => sb.phone.open(e.blob)));

  expect(withModel.model).toBe("claude-b");
  expect(without).not.toHaveProperty("model");
});

spec("BS-AD-07", "the Codex model: hook input, else the rollout's turn_context, else config.toml's top-level model", direct, async (sb) => {
  const modelOf = async (id: string, input: Record<string, unknown>, lines: object[] = []) => {
    const rollout = sb.codexRollout(id, [{ type: "session_meta", payload: { id } }, ...lines]);
    await sb.run("codex-status", { stdin: { session_id: id, hook_event_name: "UserPromptSubmit", turn_id: "t1", prompt: "Ask", cwd: "/tmp/p", transcript_path: rollout, ...input } });
    return sb.phone.open(sb.relay.events().find((e) => e.sessionId === id).blob);
  };
  const config = (toml: string) => sb.write(`${sb.codexHome}/config.toml`, toml);
  const turnContext = (model: string) => ({ type: "turn_context", payload: { model } });

  config('model = "gpt-z" # c\n');
  expect((await modelOf("c1", { model: " gpt-x " }, [turnContext("gpt-y")])).model).toBe("gpt-x");
  expect((await modelOf("c2", {}, [turnContext("gpt-y")])).model).toBe("gpt-y");
  expect((await modelOf("c3", {})).model).toBe("gpt-z");
  config('[profiles]\nmodel = "q"\n');
  expect(await modelOf("c4", {})).not.toHaveProperty("model");
});
