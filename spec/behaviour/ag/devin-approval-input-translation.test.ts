// AG: Devin approval: input translation (src/core/devin-approval.ts) — Devin's payload → the shared phone hold.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { PLUGIN, spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" } };
const ID = "brawny-shirt";
const req = (hook_event_name: string, tool_name: string, tool_input: unknown) => ({ hook_event_name, session_id: ID, prompt_id: "p1", tool_name, tool_input });
const exec = (command: string) => req("PermissionRequest", "exec", { command });

spec("BS-AG-261", "outside Devin, or on stdin that is not a JSON object, the approve hook has no opinion and asks nobody", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const r = await sb.run("devin-approve", { stdin: exec("rm -rf build") });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  for (const stdin of ["garbage", "[]", "null", ""]) {
    const j = await sb.run("devin-approve", { stdin, env: S0.env });
    expect([stdin, j.exitCode, j.stdout]).toEqual([stdin, 0, ""]);
  }
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-254", "a Write answered Always allow approves and grants the whole Write tool for the session", S0, async (sb) => {
  const hold = sb.start("devin-approve", { stdin: req("PermissionRequest", "write", { file_path: "/w/a.ts", content: "x" }) });
  const post = await sb.phone.answerNextDecision({ decision: "allow_always" });
  const r = await hold.done;

  expect(r.stdout).toBe('{"decision":"approve"}\n');
  expect(await sb.phone.open(post.blob)).toMatchObject({ permissionToolName: "Write" });
  expect(sb.file(`sessions/${ID}.devin-allow`).text).toBe('[{"tool":"Write"}]');
});

spec("BS-AG-260", "the question tool is held only from PreToolUse and every other tool only from PermissionRequest", S0, async (sb) => {
  for (const stdin of [req("PermissionRequest", "ask_user_question", { questions: [] }), req("PreToolUse", "exec", { command: "ls" })]) {
    const r = await sb.run("devin-approve", { stdin });
    expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  }
  expect(sb.relay.requests).toEqual([]);
});

const questions = {
  questions: [
    { question: "Which color do you prefer?", header: "Color", options: [{ label: "Red", description: "warm" }, { label: "Blue" }], multi_select: false },
    { question: "Which sizes?", options: [{ label: "S" }, { label: "M" }, { label: "L" }], multi_select: true },
  ],
};

spec("BS-AG-259", "Devin's ask_user_question becomes an AskUserQuestion card; the phone's answer comes back as a block whose reason states it", S0, async (sb) => {
  const ask = req("PreToolUse", "ask_user_question", questions);
  let n = 0;
  const hold = async (answer: Record<string, unknown>) => {
    const p = sb.start("devin-approve", { stdin: ask });
    const post = await sb.phone.answerNextDecision(answer as { decision: string }, { count: ++n });
    return { post, r: await p.done };
  };

  const first = await hold({ decision: "answer", answers: ["Blue", "S, L"] });
  const card = await sb.phone.open(first.post.blob);
  expect(card).toMatchObject({ agent: "devin", status: "decisionPending", permissionToolName: "AskUserQuestion" });
  expect(card.permissionQuestions).toHaveLength(2);
  expect(first.r.stdout).toBe(
    '{"decision":"block","reason":"The user answered from their phone (Nomo): \\"Which color do you prefer?\\" → Blue; \\"Which sizes?\\" → S, L. Use these answers and continue; do not ask the same question again."}\n',
  );

  const typed = await hold({ decision: "answer", answers: ["", "M"], other: ["Green", ""], notes: ["", "for kids"] });
  expect(typed.r.stdout).toBe(
    '{"decision":"block","reason":"The user answered from their phone (Nomo): \\"Which color do you prefer?\\" → Green; \\"Which sizes?\\" → M (note: for kids). Use these answers and continue; do not ask the same question again."}\n',
  );

  const denied = await hold({ decision: "deny" });
  expect(JSON.parse(denied.r.stdout)).toEqual({ decision: "block", reason: "The user chose not to answer from their phone; continue without asking again or ask in chat." });

  for (const answer of [{ decision: "allow" }, { decision: "allow_always" }, { decision: "answer", answers: ["Purple", "S"] }]) {
    const { r } = await hold(answer);
    expect([answer.decision, r.exitCode, r.stdout]).toEqual([answer.decision, 0, ""]);
  }
});

spec("BS-AG-266", "with approvals paused the hook hands the raw payload to the producer (a needsAttention frame) and prints nothing; a grant still approves", S0, async (sb) => {
  sb.write("no-hold", "");
  sb.record(ID, { agent: "devin", turnId: "p1" });
  const r = await sb.run("devin-approve", { stdin: exec("rm x") });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0]).toMatchObject({ op: "update", prio: 1 });
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "needsAttention" });

  sb.write(`sessions/${ID}.devin-allow`, [{ tool: "shell", exact: "rm x" }]);
  const granted = await sb.run("devin-approve", { stdin: exec("rm x") });
  expect(granted.stdout).toBe('{"decision":"approve"}\n');
  expect(sb.relay.requests).toHaveLength(1);
});

spec("BS-AG-264", "Devin SIGKILLing the hook's shell withdraws the phone card; the hold ends without printing", S0, async (sb) => {
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "pending" } });
  // The installer's command shape: a shell stays between Devin and the bundle. The marker names this sandbox.
  const sh = `: ${sb.root}; '${PLUGIN}/scripts/run.sh' '${PLUGIN}/dist/devin-approve.mjs'; exit 0`;
  const run = sb.exec(["/bin/sh", "-c", sh], { stdin: exec("rm -rf build") });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  const shPid = spawnSync("/usr/bin/pgrep", ["-f", `^/bin/sh -c : ${sb.root};`], { encoding: "utf8" }).stdout.trim();
  expect(shPid).toMatch(/^\d+$/);
  process.kill(Number(shPid), "SIGKILL");

  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve", { timeoutMs: 5000 });
  expect(resolve.json).toEqual({ requestId: post.json.requestId });
  const r = await run; // resolves once the bundle, the last holder of the stdout pipe, has exited
  expect(r.signal).toBe("SIGKILL");
  expect(r.stdout).toBe("");
});
