// AG: Devin approval: decision translation (src/core/devin-approval.ts) — the phone's answer → Devin's wire line.
import { expect } from "bun:test";
import { spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" } };
const ID = "brawny-shirt";

spec("BS-AG-252", "a phone Deny is a block with the note (or \"Denied from phone\"); allow_mode is a plain approve", S0, async (sb) => {
  const lines: [Record<string, unknown>, string][] = [
    [{ decision: "deny", message: "use bun" }, '{"decision":"block","reason":"use bun"}\n'],
    [{ decision: "deny" }, '{"decision":"block","reason":"Denied from phone"}\n'],
    [{ decision: "allow_mode", mode: "acceptEdits" }, '{"decision":"approve"}\n'],
  ];
  let n = 0;
  for (const [answer, line] of lines) {
    const hold = sb.start("devin-approve", { stdin: { hook_event_name: "PermissionRequest", session_id: ID, tool_name: "exec", tool_input: { command: "rm -rf build" } } });
    await sb.phone.answerNextDecision(answer as { decision: string }, { count: ++n });
    const r = await hold.done;
    expect([answer, r.exitCode, r.stdout]).toEqual([answer, 0, line]);
  }
});

spec("BS-AG-267", "an answer whose block reason would pass 2000 UTF-16 units is refused, never sliced: nothing printed", S0, async (sb) => {
  const long = `${"Which of these would you like to use for the next long step ".repeat(36)}?`;
  expect(long.length).toBeGreaterThan(2000);
  const hold = sb.start("devin-approve", {
    stdin: { hook_event_name: "PreToolUse", session_id: ID, tool_name: "ask_user_question", tool_input: { questions: [{ question: long, options: [{ label: "Red" }, { label: "Blue" }] }] } },
  });
  await sb.phone.answerNextDecision({ decision: "answer", answers: ["Red"] });
  const r = await hold.done;

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
});
