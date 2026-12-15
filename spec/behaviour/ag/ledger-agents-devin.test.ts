// AG (ledger GAP fill, NOM-226): Devin — a second prompt on a finished row, the outbox hand-over, an
// abandoned approval hold settling the row, and answers that store no session grant.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { PLUGIN, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" } };
const ID = "brawny-shirt";
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ hook_event_name, session_id: ID, prompt_id: "p1", ...extra });
const exec = (command: string) => ({ hook_event_name: "PermissionRequest", session_id: ID, prompt_id: "p1", tool_name: "exec", tool_input: { command } });
const rec = (sb: Sandbox) => sb.file(`sessions/${ID}.json`).json();

spec("BS-AG-337", "a prompt on a finished Devin row reopens it: one update, working, with the new prompt_id as the turn", S0, async (sb) => {
  await sb.run("devin-status", { stdin: ev("UserPromptSubmit", { prompt: "fix the login bug" }) });
  await sb.run("devin-status", { stdin: ev("Stop") });
  expect(rec(sb)).toMatchObject({ op: "done", lastEvent: "done", turnId: "p1" });

  await sb.run("devin-status", { stdin: ev("UserPromptSubmit", { prompt_id: "p2", prompt: "now the signup" }) });
  const events = sb.relay.events();
  expect(events.map((e) => e.op)).toEqual(["start", "done", "update"]);
  expect((await sb.phone.open(events[2].blob)).status).toBe("working");
  expect(rec(sb)).toMatchObject({ op: "update", lastEvent: "working", turnId: "p2" });
});

spec("BS-AG-338", "with a confirmed live helper the Devin frame goes into the outbox (agent devin, op start) and nothing is uploaded", { helper: true, env: { DEVIN_PROJECT_DIR: "/tmp/proj/api" } }, async (sb) => {
  const helper = sb.liveProcess(`bun ${sb.root}/plugin/dist/cc-watchdog.mjs`);
  sb.write("watchdog.pid", `${helper.pid} ${PLUGIN_VERSION}\n`);
  const r = await sb.run("devin-status", { stdin: ev("UserPromptSubmit", { prompt: "fix the login bug" }) });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.requests).toEqual([]);
  const frames = sb.ls("outbox").filter((n) => n.endsWith(".json")).map((n) => sb.file(`outbox/${n}`).json());
  expect(frames).toHaveLength(1);
  const { agent, op, pairingId, body } = frames[0];
  expect([agent, op, pairingId, body.sessionId, body.op]).toEqual(["devin", "start", TEST_PAIRING.pairingId, ID, "start"]);
});

spec("BS-AG-339", "Devin SIGKILLing the approve hook's shell withdraws the card AND settles the row back to working", S0, async (sb) => {
  sb.record(ID, { agent: "devin", pid: 1, lastEvent: "needsAttention", op: "update", prio: 1, title: "T" });
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "pending" } });
  const sh = `: ${sb.root}; '${PLUGIN}/scripts/run.sh' '${PLUGIN}/dist/devin-approve.mjs'; exit 0`;
  const run = sb.exec(["/bin/sh", "-c", sh], { stdin: exec("rm -rf build") });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  const shPid = spawnSync("/usr/bin/pgrep", ["-f", `^/bin/sh -c : ${sb.root};`], { encoding: "utf8" }).stdout.trim();
  expect(shPid).toMatch(/^\d+$/);
  process.kill(Number(shPid), "SIGKILL");

  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve", { timeoutMs: 5000 });
  expect(resolve.json).toEqual({ requestId: post.json.requestId });
  const r = await run;
  expect(r.stdout).toBe("");
  // The hold settles the row BEFORE it unlinks its marker (the LAN feed reads them apart), and writes
  // `exit-event` last: wait for that line, not for the row.
  await sb.waitFor(() => sb.trace("exit-event", "permission-trace.log").length > 0, { what: "the hold's exit-event" });
  expect(rec(sb)).toMatchObject({ agent: "devin", lastEvent: "working", op: "update", prio: 0 });
  expect(sb.file(`sessions/${ID}.hold`).exists).toBe(false);
});

spec("BS-AG-340", "a plain allow, an allow_mode and a deny from the phone store no session grant", S0, async (sb) => {
  const answers = [{ decision: "allow" }, { decision: "allow_mode", mode: "acceptEdits" }, { decision: "deny", message: "no" }];
  for (const [i, answer] of answers.entries()) {
    const hold = sb.start("devin-approve", { stdin: exec("touch one.txt") });
    await sb.phone.answerNextDecision(answer, { count: i + 1 });
    const r = await hold.done;
    expect([answer.decision, r.exitCode, r.stdout === ""]).toEqual([answer.decision, 0, false]);
  }
  expect(sb.file(`sessions/${ID}.devin-allow`).exists).toBe(false);
  // …so the same command asks the phone again.
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  await sb.run("devin-approve", { stdin: exec("touch two.txt") });
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(4);
});

spec("BS-AG-363", "a phone interrupt that stops a Devin turn leaves the trace line {event:interrupt, agent:devin, result:stopped}", S0, async (sb) => {
  sb.record(ID, { agent: "devin", turnId: "p1" });
  sb.write(`sessions/${ID}.interrupt`, { at: Date.now() });
  const r = await sb.run("devin-status", { stdin: ev("PostToolUse", { tool_name: "exec" }) });
  expect(r.stdout).toBe('{"continue":false,"stopReason":"Interrupted from Nomo"}\n');
  expect(sb.trace("interrupt")).toContainEqual(expect.objectContaining({ event: "interrupt", sessionId: ID, agent: "devin", result: "stopped" }));
});

spec("BS-AG-364", "the native plugin's copy runs when Devin's config file is missing (an unreadable config is never a live installer)", S0, async (sb) => {
  const r = await sb.run("devin-status", {
    args: ["--via=devin-plugin"], env: { ...S0.env, NOMO_DEVIN_CONFIG: `${sb.root}/no-such/config.json` },
    stdin: ev("UserPromptSubmit", { prompt: "fix the login bug" }),
  });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.file("last-hook-devin").exists).toBe(true);
  expect(rec(sb)).toMatchObject({ agent: "devin", op: "start" });
  expect(sb.relay.events().map((e) => e.op)).toEqual(["start"]);
});

spec("BS-AG-365", "approvals paused: Devin's ask_user_question reaching the approve hook is handed to the producer (a needsAttention heads-up) and nothing is printed", S0, async (sb) => {
  sb.write("no-hold", "");
  sb.record(ID, { agent: "devin", turnId: "p1" });
  const ask = { hook_event_name: "PreToolUse", session_id: ID, prompt_id: "p1", tool_name: "ask_user_question",
    tool_input: { questions: [{ question: "Which color?", options: [{ label: "Red" }, { label: "Blue" }] }] } };
  const r = await sb.run("devin-approve", { stdin: ask });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0]).toMatchObject({ sessionId: ID, op: "update", prio: 1 });
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "needsAttention", agent: "devin" });
});
