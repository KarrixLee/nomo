// AD: Title resolution — Codex (session_index, rollout first prompt, prompt fallback, title repair).
import { expect } from "bun:test";
import { spec } from "../../harness";

const direct = { env: { NOMO_OUTBOX: "0" } };

spec("BS-AD-05", "the Codex title is the newest session_index thread_name for the session", direct, async (sb) => {
  sb.write(`${sb.codexHome}/session_index.jsonl`, [
    { id: "c1", thread_name: "A", updated_at: "2026-11-29T00:00:00Z" },
    { id: "c1", thread_name: "B", updated_at: "2026-11-29T00:01:00Z" },
  ].map((r) => JSON.stringify(r)).join("\n") + "\n");
  const rollout = sb.codexRollout("c1", [{ type: "session_meta", payload: { id: "c1" } }]);
  await sb.run("codex-status", { stdin: { session_id: "c1", hook_event_name: "UserPromptSubmit", turn_id: "t1", prompt: "Real ask", cwd: "/tmp/p", transcript_path: rollout } });

  const blob = await sb.phone.open(sb.relay.events()[0].blob);
  expect(blob).toMatchObject({ title: "B", agent: "codex" });
});
