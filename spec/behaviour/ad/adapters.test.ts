// AD: agent adapters (titles from agent data on disk) and the activity summary.
import { expect } from "bun:test";
import { spec } from "../../harness";

const direct = { env: { NOMO_OUTBOX: "0" } };

spec("BS-AD-01", "the Claude title is the LAST ai-title in a large transcript, whitespace-collapsed", direct, async (sb) => {
  const filler = { type: "assistant", message: { role: "assistant", content: [{ type: "text", text: "x".repeat(1000) }] } };
  const transcript = sb.claudeTranscript([
    { type: "ai-title", aiTitle: "Old  title" },
    ...Array.from({ length: 200 }, () => filler),
    { type: "ai-title", aiTitle: "  Fresh\n title " },
  ]);
  await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "go", cwd: "/tmp/p", transcript_path: transcript } });

  const blob = await sb.phone.open(sb.relay.events()[0].blob);
  expect(blob.title).toBe("Fresh title");
  expect(blob).not.toHaveProperty("agent");
});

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

spec("BS-AD-34", "reset uploads the activity summary: dedup by message id + requestId, reasoning split out", { env: { TZ: "Asia/Tokyo" } }, async (sb) => {
  const at = (s: number) => new Date(Date.now() - 3_600_000 + s * 1000).toISOString();
  const usage = (output: number) => ({ input_tokens: 3, output_tokens: output, cache_creation_input_tokens: 7, cache_read_input_tokens: 11, output_tokens_details: { thinking_tokens: 5 } });
  sb.write("~/.claude/projects/p/s.jsonl", [
    { type: "user", userType: "external", sessionId: "s", uuid: "u1", timestamp: at(0), message: { role: "user", content: "Fix it" } },
    { type: "user", userType: "external", sessionId: "s", uuid: "u2", timestamp: at(1), message: { role: "user", content: "<bash-stdout>ok</bash-stdout>" } },
    { type: "assistant", sessionId: "s", requestId: "r1", timestamp: at(2), message: { id: "m1", model: "claude-test-1", usage: usage(10) } },
    { type: "assistant", sessionId: "s", requestId: "r1", timestamp: at(3), message: { id: "m1", model: "claude-test-1", usage: usage(25) } },
  ].map((l) => JSON.stringify(l)).join("\n") + "\n");
  const r = await sb.run("reset");

  expect(r.stdout).toContain("Sent your activity summary (heatmap and streak) to your phone.");
  const [full] = sb.relay.find("POST /v1/cc/full");
  expect(full!.json).toMatchObject({ v: 2, sessionId: "activity", what: "activity" });
  const summary = await sb.phone.open(full!.json.blob);
  expect(summary).toMatchObject({ v: 1, tz: "Asia/Tokyo", days: [{ a: "claude", s: 1, t: 1, u: [{ m: "claude-test-1", i: 3, o: 20, cw: 7, cr: 11, r: 5 }] }] });
  expect(summary.days[0].b).toHaveLength(48);
  for (const f of ["activity-days.json", "activity-cursor.json", "machine-id"]) expect(sb.file(f).mode).toBe("0600");
});
