// HD: other ways a hold ends — answered at the Mac, or the hook killed by a signal (which withdraws the card
// first, on every entry: NOM-234; and never yields a decision: NOM-235).
import { expect } from "bun:test";
import { appendFileSync } from "node:fs";
import { spec, type Proc, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const bashInput = (sb: Sandbox) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
});
const attentionRecord = (sb: Sandbox) => sb.record("s1", { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 10 * 60_000 });

spec("BS-HD-34", "a question answered in the terminal retires the phone card: no stdout, a resolve POST, the row back to working", async (sb) => {
  const questions = [{ question: "Which one?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "" }, { label: "B", description: "" }] }];
  const toolUse = { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_1", name: "AskUserQuestion", input: { questions } }] } };
  const toolResult = { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_1", content: "User answered: A" }] } };
  const input = (transcript: string) => ({
    session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "AskUserQuestion", tool_input: { questions },
    permission_mode: "default", transcript_path: transcript,
  });

  attentionRecord(sb);
  const transcript = sb.claudeTranscript([{ type: "user", message: { role: "user", content: "ask me" } }, toolUse], "pending");
  const hold = sb.start("cc-permission", { stdin: input(transcript), env: FAST });
  const post = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: 3 }); // several rounds saw it pending
  const pollsBefore = sb.relay.find("GET /v1/cc/decision/:id").length;
  appendFileSync(transcript, `${JSON.stringify(toolResult)}\n`);
  const r = await hold.done;

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.relay.find("GET /v1/cc/decision/:id").length - pollsBefore).toBeLessThanOrEqual(1); // within one round
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.text)).toEqual([JSON.stringify({ requestId: post.requestId })]);
  const record = sb.file("sessions/s1.json").json();
  expect(record).toMatchObject({ op: "update", prio: 0, lastEvent: "working" });
  expect((await sb.phone.open(record.blob)).status).toBe("working");

  // A transcript that was ALREADY past the question when the hold began never releases it locally.
  const answered = sb.claudeTranscript([toolUse, toolResult], "answered");
  const second = sb.start("cc-permission", { stdin: input(answered), env: FAST });
  const post2 = (await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })).json;
  await sb.waitFor(() => sb.relay.find(`GET /v1/cc/decision/${post2.requestId}`).length >= 5 || null, { what: "five pending rounds" });
  sb.relay.answer(post2.requestId, await sb.phone.answer({ requestId: post2.requestId, decision: "answer", answers: ["B"] }));
  expect(JSON.parse((await second.done).stdout).hookSpecificOutput.decision.updatedInput.answers).toEqual({ "Which one?": "B" });
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
});

spec("BS-HD-45", "SIGTERM, SIGHUP or SIGINT mid-hold: the card is withdrawn, the marker cleared, exit 0 silently with the signal traced; SIGKILL leaves the marker and no exit-event", async (sb) => {
  for (const signal of ["SIGTERM", "SIGHUP", "SIGINT", "SIGKILL"] as const) {
    sb.write("permission-trace.log", "");
    sb.record("s1", { op: "update", prio: 0, lastEvent: "working" });
    const resolves = sb.relay.find("POST /v1/cc/decision/resolve").length;
    const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: sb.relay.find("GET /v1/cc/decision/:id").length + 2 });
    await sb.waitFor(() => sb.file("sessions/s1.hold").exists || null, { what: "the hold marker" });
    const { requestId } = sb.relay.find("POST /v1/cc/decision").at(-1)!.json;
    hold.kill(signal);
    const r = await hold.done;

    const mine = sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === hold.pid);
    expect(mine.length).toBeGreaterThan(0); // the hook is the process the harness started (run.sh execs it)
    expect(r.stdout).toBe("");
    const withdrawn = sb.relay.find("POST /v1/cc/decision/resolve").slice(resolves).map((q) => q.json);
    if (signal === "SIGKILL") {
      expect(r.signal).toBe("SIGKILL");
      expect(mine.some((t) => t.event === "exit-event" || t.event === "signal")).toBe(false);
      expect(sb.file("sessions/s1.hold").exists).toBe(true); // nothing ran: the marker stays for the helper's prune
      expect(withdrawn).toEqual([]);
      continue;
    }
    expect({ signal, exit: r.exitCode }).toEqual({ signal, exit: 0 });
    expect(withdrawn).toEqual([{ requestId }]);
    expect(sb.file("sessions/s1.hold").exists).toBe(false);
    expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "update", prio: 0, lastEvent: "working" });
    // The signal line, then (a poll already in flight may close in between) the abandoned exit, then exit-event.
    const events = mine.map((t) => (t.event === "signal" ? `signal:${t.signal}` : t.event === "exit" ? `exit:${t.reason}` : t.event));
    const sig = events.indexOf(`signal:${signal}`);
    expect({ signal, sig: sig >= 0, last: events.at(-1), exitAfter: events.indexOf("exit:abandoned") > sig }).toEqual({ signal, sig: true, last: "exit-event", exitAfter: true });
  }
});

spec("BS-HD-61", "a signal never yields a decision: no card after it, and an answer already on its way is not printed", async (sb) => {
  // (a) The first card POST answers hold:false on a young row (the hold re-asks once after a wait); the
  // signal lands during that wait → no second card, nothing printed.
  sb.record("s1", { op: "update", prio: 0, lastEvent: "working", ts: Date.now() });
  let hold: Proc | undefined;
  let killed = false;
  sb.relay.on("POST /v1/cc/decision", () => {
    if (!killed) { killed = true; setTimeout(() => hold!.kill("SIGTERM"), 50); }
    return { json: { hold: false } };
  });
  hold = sb.start("cc-permission", { stdin: bashInput(sb) });
  let r = await hold.done;
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(killed).toBe(true);
  const [first, ...again] = sb.relay.find("POST /v1/cc/decision");
  expect(again).toEqual([]);
  // A card that POST may still have put up is withdrawn.
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json)).toEqual([{ requestId: first!.json.requestId }]);

  // (b) The signal arrives while the poll that carries the phone's Allow is still in flight: the Allow is
  // not printed, and the card is withdrawn.
  sb.relay.on("POST /v1/cc/decision", () => undefined); // the worker's own answer: held
  let signalled = false;
  sb.relay.on("GET /v1/cc/decision/:id", async (q) => {
    if (signalled) return undefined;
    signalled = true;
    hold!.kill("SIGTERM");
    const requestId = q.path.split("/").pop()!;
    return { delayMs: 300, json: { status: "answered", answerBlob: await sb.phone.answer({ requestId, decision: "allow" }) } };
  });
  hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  r = await hold.done;
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(signalled).toBe(true);
  const post = sb.relay.find("POST /v1/cc/decision").at(-1)!;
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json).slice(1)).toEqual([{ requestId: post.json.requestId }]);
});

const SID = "c0ffee00-0000-4000-8000-0000000000aa";
const claudeLike = { hook_event_name: "PermissionRequest", session_id: SID, tool_name: "Bash", tool_input: { command: "rm -rf build" }, permission_mode: "default" };
const ENTRIES: { entry: string; agent: string; stdin: object; env?: Record<string, string>; stdout?: string }[] = [
  { entry: "cc-permission", agent: "claude", stdin: claudeLike },
  // An MCP tool: Codex's rollout reviewer gate is not authoritative for those, so it holds without a rollout.
  { entry: "codex-permission", agent: "codex", stdin: { ...claudeLike, tool_name: "mcp__fs__write", tool_input: { path: "/w/a" } } },
  { entry: "devin-approve", agent: "devin", env: { DEVIN_PROJECT_DIR: "/w/api" }, stdin: { hook_event_name: "PermissionRequest", session_id: SID, prompt_id: "p1", tool_name: "exec", tool_input: { command: "rm -rf build" } } },
  // Its contract is exactly one line on every path: the fallback (the wrapper has already answered).
  { entry: "antigravity-approve", agent: "antigravity", stdout: '{"decision":"allow"}\n', stdin: { conversationId: SID, workspacePaths: ["/w/api"], toolCall: { name: "run_command", args: { CommandLine: "rm -rf build" } } } },
];

// The entries live in ENTRIES above, outside the case body the harness scans, so they are declared: under
// rust the case runs once every one of the four entries is implemented (M5 brings the last two).
spec("BS-HD-59", "one signal path for every hook entry: SIGTERM mid-hold withdraws the card within the grace bound and no phone decision reaches stdout", { timeoutMs: 60_000, entries: ENTRIES.map((e) => e.entry) }, async (sb) => {
  for (const { entry, agent, stdin, env, stdout } of ENTRIES) {
    sb.record(SID, { op: "update", prio: 0, lastEvent: "working", agent });
    const posts = sb.relay.find("POST /v1/cc/decision").length;
    const polls = sb.relay.find("GET /v1/cc/decision/:id").length;
    const resolves = sb.relay.find("POST /v1/cc/decision/resolve").length;
    const hold = sb.start(entry, { stdin, env: { ...FAST, ...env } });
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: polls + 1 }); // the card is up and the hold is polling
    expect({ entry, posted: sb.relay.find("POST /v1/cc/decision").length - posts }).toEqual({ entry, posted: 1 });
    const { requestId } = sb.relay.find("POST /v1/cc/decision").at(-1)!.json;
    const at = Date.now();
    hold.kill("SIGTERM");
    const r = await hold.done;
    expect({ entry, exit: r.exitCode, stdout: r.stdout }).toEqual({ entry, exit: 0, stdout: stdout ?? "" });
    expect({ entry, withdrawn: sb.relay.find("POST /v1/cc/decision/resolve").slice(resolves).map((q) => q.json) }).toEqual({ entry, withdrawn: [{ requestId }] });
    expect(Date.now() - at).toBeLessThan(10_000); // SIGNAL_EXIT_GRACE_MS bounds it; in practice the signal wakes the hold at once
  }
});
