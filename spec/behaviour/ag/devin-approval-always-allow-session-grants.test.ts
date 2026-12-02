// AG: Devin approval: Always-allow session grants (src/core/devin-approval.ts) — an Always allow tap is
// stored per session (0600) and answers the next matching request without the phone.
import { expect } from "bun:test";
import { spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" } };
const ID = "brawny-shirt";
const APPROVE = '{"decision":"approve"}\n';
const exec = (command: string, session_id = ID) => ({ hook_event_name: "PermissionRequest", session_id, prompt_id: "p1", tool_name: "exec", tool_input: { command } });

spec("BS-AG-253", "Always allow on `touch one.txt` grants the touch name for this session only, and only for plain commands", S0, async (sb) => {
  const hold = sb.start("devin-approve", { stdin: exec("touch one.txt") });
  const post = await sb.phone.answerNextDecision({ decision: "allow_always" });
  const r = await hold.done;

  expect(r.stdout).toBe(APPROVE);
  expect(await sb.phone.open(post.blob)).toMatchObject({ permissionGrant: "cmd:touch" });
  const grants = sb.file(`sessions/${ID}.devin-allow`);
  expect(grants.text).toBe('[{"tool":"shell","prefix":"touch"}]');
  expect(grants.mode).toBe("0600");

  const before = sb.relay.requests.length;
  const next = await sb.run("devin-approve", { stdin: exec("touch two.txt") });
  expect(next.stdout).toBe(APPROVE);
  expect(sb.relay.requests).toHaveLength(before);

  // An operator, or another session, goes to the phone.
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  for (const stdin of [exec("touch x && echo y"), exec("touch z", "other-slug")]) {
    const r2 = await sb.run("devin-approve", { stdin });
    expect(r2.stdout).toBe("");
  }
  expect(sb.relay.find("POST /v1/cc/decision").map((p) => [p.json.sessionId])).toEqual([[ID], [ID], ["other-slug"]]);
});

spec("BS-AG-255", "unpaired, a saved grant approves nothing and nothing is sent", { ...S0, paired: false }, async (sb) => {
  sb.write(`sessions/${ID}.devin-allow`, [{ tool: "shell", prefix: "touch" }]);
  const r = await sb.run("devin-approve", { stdin: exec("touch two.txt") });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.requests).toEqual([]);
});
