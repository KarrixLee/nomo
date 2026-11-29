// AD: Activity — state files and day rows (activity-days.json, machine-id, the uploaded summary).
import { expect } from "bun:test";
import { spec } from "../../harness";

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
