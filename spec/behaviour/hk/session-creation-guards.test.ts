// HK: Session-creation guards (suppress / retire / alias) — which events may mint a phone row, and the
// trace line every silent would-have-created return leaves behind.
import { expect } from "bun:test";
import { expectJson, type Sandbox, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };
const A = "aaaaaaaa-1111-4222-8333-444444444444";

const claude = (session_id: string, hook_event_name: string, extra: Record<string, unknown> = {}) =>
  ({ session_id, hook_event_name, cwd: "/tmp/p", transcript_path: "", ...extra });
const codex = (session_id: string, hook_event_name: string, transcript_path: string, extra: Record<string, unknown> = {}) =>
  ({ session_id, turn_id: "t1", hook_event_name, cwd: "/tmp/p", transcript_path, ...extra });

/** A Codex rollout whose session_meta carries `meta`, optionally followed by a real user prompt. */
function rollout(sb: Sandbox, id: string, meta: Record<string, unknown> = {}, prompted = true): string {
  return sb.codexRollout(id, [
    { timestamp: "2026-07-07T16:14:10.165Z", type: "session_meta", payload: { id, cwd: "/tmp/p", ...meta } },
    ...(prompted ? [{ type: "event_msg", payload: { type: "user_message", message: "Fix the parser" } }] : []),
  ]);
}

const guards = (sb: Sandbox) => sb.trace("suppress").map((t) => t.guard);

spec("BS-HK-19", "a Codex retired-owner marker counts as no record: a genuine hook rebuilds it whole", opts, async (sb) => {
  sb.write("sessions/c1.json", { pid: sb.livePid(), machine: "Test Mac", label: "p", ts: Date.now() - 5000, agent: "codex", retiredAt: Date.now() - 5000 });
  await sb.run("codex-status", { stdin: codex("c1", "UserPromptSubmit", rollout(sb, "c1"), { prompt: "Fix the parser" }) });

  const rec = sb.file("sessions/c1.json").json();
  expect(rec).not.toHaveProperty("retiredAt");
  expect(rec).toMatchObject({ agent: "codex", op: "update", lastEvent: "working" });
  expect(sb.relay.events()).toHaveLength(1);
  expect(sb.trace("create").map((t) => t.sessionId)).toEqual(["c1"]);
});

spec("BS-HK-20", "Codex rollouts that prove no user session are suppressed and traced; a real prompt creates; SessionEnd retires", opts, async (sb) => {
  const cases: [string, Record<string, unknown>, boolean, string][] = [
    ["c1", {}, false, "codex-promptless-rollout"],
    ["c2", { source: { subagent: { parent: "x" } } }, true, "codex-subagent-rollout"],
    ["c3", { originator: "codex_exec", source: "exec" }, true, "codex-headless-exec"],
  ];
  for (const [id, meta, prompted, guard] of cases) {
    await sb.run("codex-status", { stdin: codex(id, "SessionStart", rollout(sb, id, meta, prompted), { source: "startup" }) });
    expect(sb.trace("suppress").at(-1)).toMatchObject({ event: "suppress", sessionId: id, agent: "codex", hook_event_name: "SessionStart", source: "startup", guard, reason: expect.any(String) });
  }
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);

  // The promptless one later gets its first real prompt.
  await sb.run("codex-status", { stdin: codex("c1", "UserPromptSubmit", rollout(sb, "c1"), { prompt: "Fix the parser" }) });
  expect(sb.file("sessions/c1.json").exists).toBe(true);
  expect(sb.trace("create")).toEqual([expect.objectContaining({ event: "create", sessionId: "c1", agent: "codex", hook_event_name: "UserPromptSubmit", origin: expect.any(Object) })]);

  await sb.run("codex-status", { stdin: codex("c1", "SessionEnd", rollout(sb, "c1")) });
  expect(sb.trace("retire")).toEqual([expect.objectContaining({ event: "retire", sessionId: "c1", agent: "codex", hook_event_name: "SessionEnd", reason: "hook op:end" })]);
  expect(sb.relay.events().map((e) => e.op)).toEqual(["update", "end"]);
});

spec("BS-HK-21", "a Codex hook under the companion broker never makes a row, and retires one an older plugin made", opts, async (sb) => {
  const brokers: [string[], string][] = [
    [["node /x/plugins/codex/app-server-broker.mjs serve", "codex app-server --listen stdio://"], "app-server-broker.mjs"],
    [["codex app-server --listen unix:///tmp/cxc-ab12/broker.sock"], "cxc-broker-socket"],
  ];
  for (const [parentArgv, brokerMatch] of brokers) {
    const id = `new-${brokerMatch}`;
    await sb.run("codex-status", { stdin: codex(id, "UserPromptSubmit", rollout(sb, id), { prompt: "rescue" }), parentArgv });
    expect(sb.file(`sessions/${id}.json`).exists).toBe(false);
    expect(sb.trace("suppress").at(-1)).toMatchObject({ sessionId: id, guard: "codex-companion-broker", brokerMatch, brokerPid: expect.any(Number) });
  }
  expect(sb.relay.requests).toEqual([]);

  sb.record("old", { agent: "codex" });
  await sb.run("codex-status", { stdin: codex("old", "PreToolUse", "", { tool_name: "Bash" }), parentArgv: brokers[0]![0] });
  expect(sb.file("sessions/old.json").exists).toBe(false);
  expect(sb.relay.events()).toHaveLength(1);
  expectJson(sb.relay.events()[0], { v: 2, sessionId: "old", op: "end", prio: 0, ts: expect.any(Number) });
});

spec("BS-HK-22", "Claude /clear retires the same-pid predecessor (even undelivered) and stamps the new row's origin", opts, async (sb) => {
  // No parentArgv: the hook's parent is the test runner, so the predecessor's pid is ours.
  sb.record(A, { pid: sb.parentPid });
  sb.relay.on("POST /v1/cc/event", (req) => (req.json?.sessionId === A ? { status: 500, json: { error: "down" } } : undefined));
  const transcript = sb.claudeTranscript([{ type: "ai-title", aiTitle: "Fresh start" }]);
  await sb.run("cc-status", { stdin: claude("B", "SessionStart", { source: "clear", transcript_path: transcript }) });

  const [end, start] = sb.relay.events();
  expectJson(end, { v: 2, sessionId: A, op: "end", prio: 0, ts: expect.any(Number) });
  expect(start).toMatchObject({ sessionId: "B", op: "start" });
  expect(sb.file(`sessions/${A}.json`).exists).toBe(false);
  expect(sb.trace("retire").at(-1)).toMatchObject({ sessionId: A, reason: "claude SessionStart source:clear", delivered: false });
  expectJson(sb.file("sessions/B.json").json().origin, {
    hook_event_name: "SessionStart", source: "clear", cwd: "/tmp/p", ppid: sb.parentPid, ppid_command: expect.any(String),
  });
});

spec("BS-HK-2652", "a /clear end is stamped past the predecessor's last sent ts, so a clock that stepped back still deletes its row", opts, async (sb) => {
  // The predecessor's last frame was sealed a minute "ahead": the clock has since stepped back.
  const ahead = Date.now() + 60_000;
  sb.record(A, { pid: sb.parentPid, lastEnvTs: ahead });
  sb.relay.sessions.set(A, { lastTs: ahead, ended: false });
  await sb.run("cc-status", { stdin: claude("B", "SessionStart", { source: "clear" }) });

  const [end, ...more] = sb.relay.events();
  expect(more).toEqual([]);
  expectJson(end, { v: 2, sessionId: A, op: "end", prio: 0, ts: ahead + 1 });
  expect(sb.relay.sessions.has(A)).toBe(false);
  expect(sb.file(`sessions/${A}.json`).exists).toBe(false);
  expect(sb.trace("retire").at(-1)).toMatchObject({ sessionId: A, reason: "claude SessionStart source:clear", delivered: true });
});

spec("BS-HK-23", "a /clear successor with no title yet waits: predecessor retired, no new row", opts, async (sb) => {
  sb.record(A, { pid: sb.parentPid });
  await sb.run("cc-status", { stdin: claude("B", "SessionStart", { source: "clear" }) });

  expect(sb.relay.events().map((e) => e.sessionId)).toEqual([A]);
  expect(sb.ls("sessions")).toEqual([]);
  expect(guards(sb)).toEqual(["claude-clear-untitled"]);
});

spec("BS-HK-24", "a daemon fork/replay SessionStart reuses its tracked predecessor's row, keeping its pid and transcript", opts, async (sb) => {
  const pid = sb.livePid();
  sb.record(A, { pid, transcript: `/x/${A}.jsonl` });
  await sb.run("cc-status", {
    stdin: claude("B", "SessionStart", { source: "resume" }),
    parentArgv: `claude --fork-session --resume /x/${A}.jsonl --reply-on-resume`,
  });

  expect(sb.file("sessions/B.json").exists).toBe(false);
  const rec = sb.file(`sessions/${A}.json`).json();
  expect(rec).toMatchObject({ pid, transcript: `/x/${A}.jsonl` });
  expect(rec).not.toHaveProperty("awaitingPrompt");
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual([A]);
  expect(sb.trace("suppress").at(-1)).toMatchObject({ guard: "claude-fork-reemission", predecessorSessionId: A, effectiveSessionId: A });
});

spec("BS-HK-25", "a never-tracked empty Codex id sharing a tracked Codex session's pid is a child ghost", opts, async (sb) => {
  sb.record("R", { pid: sb.parentPid, agent: "codex" });
  await sb.run("codex-status", { stdin: codex("C", "SessionStart", "", { source: "startup" }) });

  expect(sb.file("sessions/C.json").exists).toBe(false);
  expect(sb.relay.requests).toEqual([]);
  expect(guards(sb)).toEqual(["codex-child-session"]);
});

spec("BS-HK-26", "a hook launched by headless `claude -p` never creates a row", async (sb) => {
  const r = await sb.run("cc-status", { stdin: claude("s1", "UserPromptSubmit", { prompt: "hi" }), parentArgv: "claude -p --output-format stream-json" });

  expect(r.exitCode).toBe(0);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
  expect(sb.relay.requests).toEqual([]);
  expect(guards(sb)).toEqual(["claude-headless-invocation"]);
});

spec("BS-HK-27", "a desktop-app session waits for its first prompt before it gets a row", { env: { NOMO_OUTBOX: "0", CLAUDE_CODE_ENTRYPOINT: "claude-desktop" } }, async (sb) => {
  await sb.run("cc-status", { stdin: claude("d1", "SessionStart", { source: "startup" }) });
  expect(sb.file("sessions/d1.json").exists).toBe(false);
  expect(sb.relay.requests).toEqual([]);
  expect(guards(sb)).toEqual(["claude-desktop-no-prompt"]);

  await sb.run("cc-status", { stdin: claude("d1", "UserPromptSubmit", { prompt: "Fix the parser" }) });
  expect(sb.file("sessions/d1.json").exists).toBe(true);
  expect(sb.relay.events()).toHaveLength(1);
});
