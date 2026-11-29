// AD: Title resolution — Codex (session_index, rollout first prompt, prompt fallback, title repair).
import { expect } from "bun:test";
import { spec } from "../../harness";

const direct = { env: { NOMO_OUTBOX: "0" } };

const index = (rows: object[]) => rows.map((r) => JSON.stringify(r)).join("\n") + "\n";
const userMessage = (message: string) => ({ type: "event_msg", payload: { type: "user_message", message } });
const hook = (id: string, rollout: string, extra: Record<string, unknown> = {}) =>
  ({ session_id: id, hook_event_name: "UserPromptSubmit", turn_id: "t1", prompt: "Real ask", cwd: "/tmp/p", transcript_path: rollout, ...extra });

spec("BS-AD-05", "the Codex title: newest session_index name, else the rollout's first real prompt, else the cleaned hook prompt; a blank title is repaired by the helper", direct, async (sb) => {
  const titleOf = async (id: string) => sb.phone.open(sb.relay.events().filter((e) => e.sessionId === id).at(-1).blob);

  // 1. session_index: the LAST row for the id wins, re-read on every hook.
  sb.write(`${sb.codexHome}/session_index.jsonl`, index([
    { id: "c1", thread_name: "A", updated_at: "2026-11-29T00:00:00Z" },
    { id: "other", thread_name: "Not mine", updated_at: "2026-11-29T00:00:30Z" },
    { id: "c1", thread_name: "B", updated_at: "2026-11-29T00:01:00Z" },
  ]));
  await sb.run("codex-status", { stdin: hook("c1", sb.codexRollout("c1", [{ type: "session_meta", payload: { id: "c1" } }])) });
  expect(await titleOf("c1")).toMatchObject({ title: "B", agent: "codex" });

  // 2. No index row: the rollout's first user_message that is not a skill/plugin invocation artifact.
  const r2 = sb.codexRollout("c2", [{ type: "session_meta", payload: { id: "c2" } }, userMessage("[$nomo:x](y)"), userMessage("Real ask"), userMessage("Later ask")]);
  await sb.run("codex-status", { stdin: hook("c2", r2, { prompt: "ignored" }) });
  expect((await titleOf("c2")).title).toBe("Real ask");

  // 3. Neither: the UserPromptSubmit prompt, Markdown-cleaned.
  await sb.run("codex-status", { stdin: hook("c3", sb.codexRollout("c3", [{ type: "session_meta", payload: { id: "c3" } }]), { prompt: "**Do** it" }) });
  expect((await titleOf("c3")).title).toBe("Do it");

  // 4. SessionStart ships title "" (no index row yet, only an injected context message); every later hook is
  //    dropped. Once the index names the thread, one helper sweep re-posts the session with the title.
  const r4 = sb.codexRollout("c4", [{ type: "session_meta", payload: { id: "c4" } }, userMessage("<environment_context>cwd</environment_context>")]);
  await sb.run("codex-status", { stdin: hook("c4", r4, { hook_event_name: "SessionStart", source: "startup", prompt: undefined, turn_id: undefined }) });
  expect((await titleOf("c4")).title).toBe("");
  const before = sb.relay.events().length;
  sb.write(`${sb.codexHome}/session_index.jsonl`, index([{ id: "c4", thread_name: "Named later", updated_at: "2026-11-29T00:02:00Z" }]));
  await sb.helper.sweepOnce({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } });

  const repairs = sb.relay.events().slice(before).filter((e) => e.sessionId === "c4");
  expect(repairs).toHaveLength(1);
  expect(await sb.phone.open(repairs[0].blob)).toMatchObject({ title: "Named later", agent: "codex" });
  expect(sb.file("sessions/c4.json").json()).toMatchObject({ title: "Named later" });
});
