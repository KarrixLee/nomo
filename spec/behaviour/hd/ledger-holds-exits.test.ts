// HD (ledger fill): how a hold ends — LAN-delivered answers it cannot use, a local answer whose withdraw
// fails, a signal between the two POST attempts, and the exit-then-withdraw trace lines of the abandoned
// and phone-Stop exits. Written against the TypeScript engine for the Rust port to inherit.
import { expect } from "bun:test";
import { appendFileSync, rmSync } from "node:fs";
import { crypto, spec, TEST_PAIRING, type Proc, type Responder, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const ALLOW_LINE = '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n';
const bashInput = (sb: Sandbox) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
});
const attentionRecord = (sb: Sandbox) => sb.record("s1", { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 10 * 60_000 });
/** This process's trace lines. */
const linesOf = (sb: Sandbox, pid: number) => sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === pid);

type Answer = (request: Record<string, any>) => Promise<{ status?: string; answerBlob?: string } | null>;
/** A stand-in LAN listener (as in lan-loopback-answer-poller.test.ts): counts answer-polls, replies sealed. */
async function lanListener(sb: Sandbox, answer: Answer) {
  const key = await crypto.lanKey(crypto.fromHex(TEST_PAIRING.e2eKeyHex), TEST_PAIRING.pairingId);
  const polls: Record<string, any>[] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1", port: 0,
    fetch: async (req) => {
      const body = (await req.json().catch(() => ({}))) as { p?: string };
      const request = body.p ? JSON.parse(await crypto.openText(key, body.p)) : null;
      if (request) polls.push(request);
      const reply = request && await answer(request);
      if (!reply) return Response.json({}, { status: 500 });
      return Response.json({ p: await crypto.seal(key, { v: 1, reqNonce: request.nonce, ts: Date.now(), payload: reply }) });
    },
  });
  sb.write("lan.json", { port: server.port, lid: "lan-test", createdAt: Date.now() });
  return { polls, stop: () => server.stop(true) };
}

spec("BS-HD-84", "a LAN-delivered answer sealed for another requestId prints nothing and ends the hold, like the worker path", async (sb) => {
  const lan = await lanListener(sb, async () => ({ status: "answered", answerBlob: await sb.phone.answer({ requestId: "req-other", decision: "allow" }) }));
  try {
    // The worker stays pending forever: only the LAN answer can end this hold.
    const r = await sb.run("cc-permission", { stdin: bashInput(sb), timeoutMs: 15_000 });
    expect([r.exitCode, r.stdout, r.timedOut]).toEqual([0, "", false]);
    expect(lan.polls.length).toBeGreaterThanOrEqual(1);
    expect(linesOf(sb, r.pid).filter((t) => t.event === "answered")).toEqual([expect.objectContaining({ match: false, src: "lan" })]);
  } finally {
    lan.stop();
  }
});

spec("BS-HD-85", "an unrecognised verb over LAN retires the LAN leg after one delivery, and the worker's later answer is printed", async (sb) => {
  const lan = await lanListener(sb, async (req) => ({ status: "answered", answerBlob: await sb.phone.answer({ requestId: req.payload.requestId, decision: "teleport" }) }));
  try {
    const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
    const post = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
    await sb.waitFor(() => lan.polls.length >= 1 || null, { what: "the first LAN answer-poll" });
    // Fifteen worker polls (1.5 s, five LAN intervals) give a live LAN leg every chance to ask again.
    const polls = sb.relay.find("GET /v1/cc/decision/:id").length;
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: polls + 15 });
    sb.relay.answer(post.requestId, await sb.phone.answer({ requestId: post.requestId, decision: "allow" }));
    expect((await hold.done).stdout).toBe(ALLOW_LINE);
    expect(lan.polls).toHaveLength(1);
  } finally {
    lan.stop();
  }
});

spec("BS-HD-86", "a local answer exits local-answer, then writes its withdraw line (200 when the resolve lands; error network or timeout when it fails or hangs past its 3 s cap), and settles the row working", { timeoutMs: 45_000 }, async (sb) => {
  const questions = [{ question: "Which one?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "" }, { label: "B", description: "" }] }];
  const variants: [string, Responder, Record<string, unknown>][] = [
    ["200", () => undefined, { resolveSent: true, status: 200 }],
    ["network", { drop: true }, { resolveSent: false, error: "network" }],
    ["timeout", { hang: true }, { resolveSent: false, error: "timeout" }],
  ];
  for (const [failure, reply, outcome] of variants) {
    sb.relay.on("POST /v1/cc/decision/resolve", reply);
    attentionRecord(sb);
    const toolUse = { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: `toolu_${failure}`, name: "AskUserQuestion", input: { questions } }] } };
    const toolResult = { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: `toolu_${failure}`, content: "User answered: A" }] } };
    const transcript = sb.claudeTranscript([{ type: "user", message: { role: "user", content: "ask me" } }, toolUse], failure);
    const stdin = { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "AskUserQuestion", tool_input: { questions }, permission_mode: "default", transcript_path: transcript };
    const polls = sb.relay.find("GET /v1/cc/decision/:id").length;
    const hold = sb.start("cc-permission", { stdin, env: FAST, timeoutMs: 15_000 });
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: polls + 2 });
    const answeredAt = Date.now();
    appendFileSync(transcript, `${JSON.stringify(toolResult)}\n`);
    const r = await hold.done;

    expect({ failure, exit: r.exitCode, stdout: r.stdout }).toEqual({ failure, exit: 0, stdout: "" });
    expect(Date.now() - answeredAt).toBeLessThan(4_500);
    const mine = linesOf(sb, hold.pid);
    const exit = mine.findIndex((t) => t.event === "exit");
    const withdraw = mine.findIndex((t) => t.event === "withdraw");
    expect(mine[exit]).toEqual({ ts: expect.any(Number), pid: hold.pid, event: "exit", reason: "local-answer" });
    expect(withdraw).toBeGreaterThan(exit);
    expect(mine[withdraw]).toEqual({ ts: expect.any(Number), pid: hold.pid, event: "withdraw", reason: "local-answer", ...outcome });
    expect(mine.some((t) => t.reason === "exception")).toBe(false);
    expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "update", prio: 0, lastEvent: "working" });
  }
});

spec("BS-HD-430", "any Claude tool answered in the terminal: once ITS call's result is in the transcript the hold exits local-answer via tool-result and withdraws the card (Windows never ends the hook, device pass 2026-12-12)", { timeoutMs: 30_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/decision/resolve", { json: { ok: true } });
  attentionRecord(sb);
  const input = { command: "Set-Content test.txt hello", description: "Create test.txt" };
  // The transcript's key order is not the hook's: the call is matched by name and input, not by bytes.
  const toolUse = { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_ps", name: "PowerShell", input: { description: input.description, command: input.command } }] } };
  const result = (id: string) => ({ type: "user", message: { role: "user", content: [{ tool_use_id: id, type: "tool_result", content: "" }] } });
  const transcript = sb.claudeTranscript([{ type: "user", message: { role: "user", content: "create test.txt" } }, toolUse], "ps");
  const stdin = { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "PowerShell", tool_input: input, permission_mode: "default", transcript_path: transcript };
  const hold = sb.start("cc-permission", { stdin, env: FAST, timeoutMs: 20_000 });
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: 2 });
  // Another call's result is not this prompt's answer.
  appendFileSync(transcript, `${JSON.stringify(result("toolu_other"))}\n`);
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: 5 });
  expect(linesOf(sb, hold.pid).some((t) => t.event === "exit")).toBe(false);
  const answeredAt = Date.now();
  appendFileSync(transcript, `${JSON.stringify(result("toolu_ps"))}\n`);
  const r = await hold.done;

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(Date.now() - answeredAt).toBeLessThan(4_500);
  const mine = linesOf(sb, hold.pid);
  expect(mine.find((t) => t.event === "local-answer-watch")).toEqual({ ts: expect.any(Number), pid: hold.pid, event: "local-answer-watch", seq: 0 });
  expect(mine.find((t) => t.event === "local-answer")).toMatchObject({ via: "tool-result" });
  const exit = mine.findIndex((t) => t.event === "exit");
  expect(mine[exit]).toEqual({ ts: expect.any(Number), pid: hold.pid, event: "exit", reason: "local-answer" });
  expect(mine.find((t) => t.event === "withdraw")).toEqual({ ts: expect.any(Number), pid: hold.pid, event: "withdraw", reason: "local-answer", resolveSent: true, status: 200 });
  const posted = sb.relay.find("POST /v1/cc/decision")[0]!.json;
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json)).toEqual([{ requestId: posted.requestId }]);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "update", prio: 0, lastEvent: "working" });
});

spec("BS-HD-431", "at production cadence a terminal answer's tool result ends the hold between poll rounds: within ~1 s, not the next ~3.4 s round", { timeoutMs: 30_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/decision/resolve", { json: { ok: true } });
  attentionRecord(sb);
  const input = { command: "Set-Content test.txt hello" };
  const toolUse = { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_ps", name: "PowerShell", input }] } };
  const result = { type: "user", message: { role: "user", content: [{ tool_use_id: "toolu_ps", type: "tool_result", content: "" }] } };
  const transcript = sb.claudeTranscript([toolUse], "ps-fast");
  const stdin = { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "PowerShell", tool_input: input, permission_mode: "default", transcript_path: transcript };
  const hold = sb.start("cc-permission", { stdin, timeoutMs: 25_000 });
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { timeoutMs: 15_000 });
  const answeredAt = Date.now();
  appendFileSync(transcript, `${JSON.stringify(result)}\n`);
  const r = await hold.done;

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(Date.now() - answeredAt).toBeLessThan(1_800);
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(1);
  expect(linesOf(sb, hold.pid).find((t) => t.event === "withdraw")).toMatchObject({ reason: "local-answer", resolveSent: true, status: 200 });
});

spec("BS-HD-87", "a signal between the two POST attempts sends no retry and withdraws the card the first attempt may have put up", async (sb) => {
  let hold: Proc | undefined;
  // Production cadence: the retry is due 1 s after a fast failure; the signal lands inside that pause.
  sb.relay.on("POST /v1/cc/decision", () => { setTimeout(() => hold!.kill("SIGTERM"), 100); return { drop: true }; });
  sb.relay.on("POST /v1/cc/decision/resolve", { json: { ok: true } });
  hold = sb.start("cc-permission", { stdin: bashInput(sb) });
  const r = await hold.done;

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  const [first, ...retries] = sb.relay.find("POST /v1/cc/decision");
  expect(retries).toEqual([]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json)).toEqual([{ requestId: first!.json.requestId }]);
  const mine = linesOf(sb, hold.pid);
  const exit = mine.findIndex((t) => t.event === "exit");
  expect(mine[exit]).toMatchObject({ reason: "abandoned", seq: 0 });
  expect(mine.findIndex((t) => t.event === "withdraw")).toBeGreaterThan(exit);
  expect(mine.find((t) => t.event === "withdraw")).toEqual({ ts: expect.any(Number), pid: hold.pid, event: "withdraw", reason: "abandoned", seq: 0, resolveSent: true, status: 200 });
});

/** This process's exit line, the withdraw line after it (if any), and their order. */
function exitAndWithdraw(sb: Sandbox, pid: number) {
  const mine = linesOf(sb, pid);
  const exit = mine.findIndex((t) => t.event === "exit");
  const withdraw = mine.findIndex((t) => t.event === "withdraw");
  return { exit: mine[exit], withdraw: withdraw >= 0 ? mine[withdraw] : undefined, exitFirst: exit >= 0 && (withdraw < 0 || withdraw > exit) };
}

spec("BS-HD-88", "abandoned mid-hold: a resolve that hangs past 3 s gives withdraw error timeout; killed mid-withdraw leaves the exit line and no withdraw line", { timeoutMs: 45_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/decision/resolve", { hang: true });

  // (a) SIGTERM, the withdraw hangs: cut at its 3 s cap, the outcome says so.
  let polls = sb.relay.find("GET /v1/cc/decision/:id").length;
  const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST, timeoutMs: 15_000 });
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: polls + 1 });
  const killedAt = Date.now();
  hold.kill("SIGTERM");
  const r = await hold.done;
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(Date.now() - killedAt).toBeGreaterThanOrEqual(2_900);
  const a = exitAndWithdraw(sb, hold.pid);
  expect(a.exitFirst).toBe(true);
  expect(a.exit).toMatchObject({ event: "exit", reason: "abandoned", seq: expect.any(Number) });
  expect(a.withdraw).toEqual({ ts: expect.any(Number), pid: hold.pid, event: "withdraw", reason: "abandoned", seq: a.exit.seq, resolveSent: false, error: "timeout" });

  // (b) SIGTERM, then SIGKILL while the withdraw is still waiting: the exit line is already written.
  polls = sb.relay.find("GET /v1/cc/decision/:id").length;
  const resolves = sb.relay.find("POST /v1/cc/decision/resolve").length;
  const second = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST, timeoutMs: 15_000 });
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: polls + 1 });
  second.kill("SIGTERM");
  await sb.relay.waitFor("POST /v1/cc/decision/resolve", { count: resolves + 1 });
  second.kill("SIGKILL");
  expect((await second.done).signal).toBe("SIGKILL");
  const b = exitAndWithdraw(sb, second.pid);
  expect(b.exit).toMatchObject({ event: "exit", reason: "abandoned" });
  expect(b.withdraw).toBeUndefined();
});

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const RUN = { conversationId: CONV, workspacePaths: ["/w/proj"], toolCall: { name: "run_command", args: { CommandLine: "rm -rf build" } } };
const STOP = '{"decision":"deny","reason":"Stopped from phone"}\n';

spec("BS-HD-89", "a phone Stop mid-hold writes exit stopped first, then a withdraw line: 2xx, a hung resolve, a 500, or none when killed mid-withdraw", { timeoutMs: 60_000 }, async (sb) => {
  sb.record(CONV, { agent: "antigravity", ts: Date.now() - 10_000_000 });
  const flag = `sessions/${CONV}.agy-interrupt`;
  const rows: [string, Record<string, unknown> | null, Record<string, unknown> | undefined][] = [
    ["2xx", null, { resolveSent: true, status: 200 }],
    ["timeout", { hang: true }, { resolveSent: false, error: "timeout" }],
    ["500", { status: 500, json: { error: "x" } }, { resolveSent: false, status: 500 }],
    ["killed", { hang: true }, undefined],
  ];
  for (const [what, reply, outcome] of rows) {
    sb.relay.on("POST /v1/cc/decision/resolve", reply ?? (() => undefined));
    rmSync(sb.path(flag), { force: true });
    const polls = sb.relay.find("GET /v1/cc/decision/:id").length;
    const resolves = sb.relay.find("POST /v1/cc/decision/resolve").length;
    const hold = sb.start("antigravity-approve", { stdin: RUN, env: FAST, timeoutMs: 15_000 });
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: polls + 1 });
    sb.write(flag, { at: Date.now() });
    if (what === "killed") {
      await sb.relay.waitFor("POST /v1/cc/decision/resolve", { count: resolves + 1 });
      hold.kill("SIGKILL");
    }
    const r = await hold.done;
    if (what !== "killed") expect({ what, exit: r.exitCode, stdout: r.stdout }).toEqual({ what, exit: 0, stdout: STOP });

    const t = exitAndWithdraw(sb, hold.pid);
    expect({ what, exitFirst: t.exitFirst }).toEqual({ what, exitFirst: true });
    expect(t.exit).toMatchObject({ event: "exit", reason: "stopped", seq: expect.any(Number) });
    if (outcome === undefined) expect({ what, withdraw: t.withdraw }).toEqual({ what, withdraw: undefined });
    else expect({ what, withdraw: t.withdraw }).toEqual({ what, withdraw: { ts: expect.any(Number), pid: hold.pid, event: "withdraw", reason: "stopped", seq: t.exit.seq, ...outcome } });
  }
});

spec("BS-HD-103", "a LAN answer that reaches a hold after a signal is never printed: the hold exits abandoned, withdraws its card, and traces no answer", { timeoutMs: 30_000 }, async (sb) => {
  let hold: Proc | undefined;
  sb.relay.on("POST /v1/cc/decision/resolve", { delayMs: 500, json: { ok: true } }); // the hook is still alive when the answer lands
  const lan = await lanListener(sb, async (req) => {
    // The answer-poll is in flight: the signal lands (and is traced) first, then the phone's answer comes back.
    hold!.kill("SIGTERM");
    await sb.waitFor(() => linesOf(sb, hold!.pid).some((t) => t.event === "signal") || null, { what: "the hook to take the signal" });
    return { status: "answered", answerBlob: await sb.phone.answer({ requestId: req.payload.requestId, decision: "allow" }) };
  });
  try {
    hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST, timeoutMs: 20_000 });
    const r = await hold.done;
    const post = sb.relay.find("POST /v1/cc/decision")[0]!.json;

    expect([r.exitCode, r.stdout]).toEqual([0, ""]);
    expect(lan.polls).toHaveLength(1);
    expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json)).toEqual([{ requestId: post.requestId }]);
    const mine = linesOf(sb, hold.pid);
    expect(mine.filter((t) => t.event === "answered" || t.event === "emit")).toEqual([]);
    const t = exitAndWithdraw(sb, hold.pid);
    expect(t.exitFirst).toBe(true);
    expect(t.exit).toMatchObject({ event: "exit", reason: "abandoned" });
    expect(t.withdraw).toMatchObject({ event: "withdraw", reason: "abandoned", resolveSent: true, status: 200 });
  } finally {
    lan.stop();
  }
});
