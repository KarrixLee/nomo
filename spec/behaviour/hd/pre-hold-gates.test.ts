// HD: pre-hold gates — every way runPermissionHook steps aside before it asks the phone. Each gate exits 0
// with an empty stdout; what tells them apart is whether a decision POST went out and the trace reason.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };

const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});

const decisionPosts = (sb: Sandbox) => sb.relay.find("POST /v1/cc/decision").length;
const exits = (sb: Sandbox) => sb.trace("exit", "permission-trace.log");

/** An established session (older than the 60 s fresh window) whose hold:false ends the hook after ONE
 *  POST, so "did it ask the phone?" costs one request and no re-ask. */
function askOnce(sb: Sandbox, id = "s1"): void {
  sb.relay.holds = false;
  sb.record(id, { ts: Date.now() - 10 * 60_000 });
}

/** Run a hook and expect it to have stepped aside: exit 0, nothing on stdout. */
async function quiet(sb: Sandbox, entry: string, stdin: unknown, env: Record<string, string | undefined> = {}) {
  const r = await sb.run(entry, { stdin, env: { ...FAST, ...env } });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  return r;
}

spec("BS-HD-03", "the no-hold flag delegates to the plain attention hook and never asks the phone", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  sb.write("no-hold", "");
  const rollout = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1" } },
    { type: "event_msg", payload: { type: "user_message", message: "clean the build" } },
  ]);
  await quiet(sb, "cc-permission", bashInput(sb));
  await quiet(sb, "codex-permission", bashInput(sb, { session_id: "c1", turn_id: "t1", transcript_path: rollout }));

  expect(decisionPosts(sb)).toBe(0);
  // The delegate is the ordinary attention event: each session is tracked and shown as needing attention.
  for (const id of ["s1", "c1"]) {
    const ev = sb.relay.events().find((e) => e.sessionId === id);
    expect(ev).toBeDefined();
    expect((await sb.phone.open(ev.blob)).status).toBe("needsAttention");
    expect(sb.file(`sessions/${id}.json`).exists).toBe(true);
  }
});

spec("BS-HD-04", "a fresh free-mode marker skips the hold; one older than 15 min does not", async (sb) => {
  sb.write("free-mode", String(Date.now() - 60_000));
  await quiet(sb, "cc-permission", bashInput(sb));
  expect(decisionPosts(sb)).toBe(0);

  askOnce(sb);
  sb.write("free-mode", String(Date.now() - 16 * 60_000));
  await quiet(sb, "cc-permission", bashInput(sb));
  expect(decisionPosts(sb)).toBe(1);
});

spec("BS-HD-05", "unpaired: no config.json means no request at all", { paired: false }, async (sb) => {
  await quiet(sb, "cc-permission", bashInput(sb));

  expect(sb.relay.requests).toEqual([]);
  expect(exits(sb)).toEqual([expect.objectContaining({ event: "exit", reason: "unpaired" })]);
});

spec("BS-HD-06", "unparseable stdin fails open and the trace keeps the error class, never the input", async (sb) => {
  await quiet(sb, "cc-permission", '{"session_id": "s1", "tool_input": {"command":"SECRET-123"');

  expect(sb.relay.requests).toEqual([]);
  const [exit, ...more] = exits(sb);
  expect(more).toEqual([]);
  expect(exit).toMatchObject({ event: "exit", reason: "bad-stdin", error: "SyntaxError" });
  // `pos` only when the parser reports a position (bun's JSON.parse does not; node and serde_json do).
  for (const k of Object.keys(exit)) expect(["ts", "pid", "event", "reason", "error", "code", "pos"]).toContain(k);
  if ("pos" in exit) expect(String(exit.pos)).toMatch(/^\d+$/);
  expect(sb.file("permission-trace.log").text).not.toContain("SECRET-123");
});

spec("BS-HD-07", "under Cursor the Claude hook exits before reading stdin; a cursor_version payload is ignored too", async (sb) => {
  // CURSOR_VERSION defined (even empty): the hook must not wait for a stdin nobody will ever close.
  const hook = sb.start("cc-permission", { keepStdinOpen: true, env: { CURSOR_VERSION: "" }, timeoutMs: 10_000 });
  const r = await hook.done;
  expect(r.exitCode).toBe(0);
  expect(r.timedOut).toBe(false);
  expect(r.stdout).toBe("");
  expect(r.ms).toBeLessThan(5_000);

  await quiet(sb, "cc-permission", bashInput(sb, { cursor_version: "1.7.0" }));
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-HD-08", "under Devin a payload without transcript_path, under Grok one with sessionId, is left to that agent's own prompt", async (sb) => {
  const devin = { DEVIN_PROJECT_DIR: "/x" };
  const { transcript_path: _, ...noTranscript } = bashInput(sb);
  await quiet(sb, "cc-permission", noTranscript, devin);
  const grok = { GROK_SESSION_ID: "g1" };
  await quiet(sb, "cc-permission", bashInput(sb, { sessionId: "s1" }), grok);
  expect(sb.relay.requests).toEqual([]);

  askOnce(sb); // a real claude started inside either one inherits the variable
  await quiet(sb, "cc-permission", bashInput(sb), { ...devin, ...grok });
  expect(decisionPosts(sb)).toBe(1);
});

spec("BS-HD-09", "a payload without session_id never asks the phone", async (sb) => {
  for (const sessionId of [undefined, ""]) {
    await quiet(sb, "cc-permission", bashInput(sb, { session_id: sessionId }));
  }
  expect(sb.relay.requests).toEqual([]);
  expect(exits(sb).map((e) => e.reason)).toEqual(["no-session-id", "no-session-id"]);
});

spec("BS-HD-10", "a subagent's ask (non-empty agent_id) is never held; an empty agent_id is the main thread", async (sb) => {
  await quiet(sb, "cc-permission", bashInput(sb, { agent_id: "a1", agent_type: "general-purpose" }));
  expect(sb.relay.requests).toEqual([]);
  expect(exits(sb)).toEqual([expect.objectContaining({ reason: "subagent", agent_type: "general-purpose" })]);

  askOnce(sb);
  await quiet(sb, "cc-permission", bashInput(sb, { agent_id: "" }));
  expect(decisionPosts(sb)).toBe(1);
});

spec("BS-HD-11", "the mode gate holds only for the interactive dialog modes", async (sb) => {
  askOnce(sb);
  const held = ["default", "acceptEdits", "plan", undefined];
  for (const mode of held) await quiet(sb, "cc-permission", bashInput(sb, { permission_mode: mode }));
  expect(decisionPosts(sb)).toBe(held.length);

  const skipped = ["auto", "bypassPermissions", "dontAsk", "future-mode"];
  for (const mode of skipped) await quiet(sb, "cc-permission", bashInput(sb, { permission_mode: mode }));
  expect(decisionPosts(sb)).toBe(held.length);
  expect(exits(sb).filter((e) => e.reason === "mode").map((e) => e.mode)).toEqual(skipped);

  // Codex never reports Claude's dialog modes; if it ever does, the exit says so instead of holding.
  for (const mode of ["acceptEdits", "plan"]) await quiet(sb, "codex-permission", bashInput(sb, { permission_mode: mode, turn_id: "t1" }));
  expect(decisionPosts(sb)).toBe(held.length);
  expect(exits(sb).filter((e) => e.codex_dialog_mode === true).map((e) => [e.reason, e.mode])).toEqual([["mode", "acceptEdits"], ["mode", "plan"]]);
});

spec("BS-HD-12", "a question holds even in a mode that skips permission prompts", async (sb) => {
  const ask = {
    session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "AskUserQuestion", permission_mode: "auto",
    tool_input: { questions: [{ question: "Which one?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "first" }, { label: "B", description: "second" }] }] },
  };
  const hold = sb.start("cc-permission", { stdin: ask, env: FAST });
  await sb.phone.answerNextDecision({ decision: "answer", answers: ["A"] });
  const r = await hold.done;

  expect(r.exitCode).toBe(0);
  expect(JSON.parse(r.stdout).hookSpecificOutput.decision.updatedInput.answers).toEqual({ "Which one?": "A" });
  expect(sb.trace("mode-gate-bypass", "permission-trace.log")).toEqual([
    expect.objectContaining({ reason: "question", mode: "auto", tool_name: "AskUserQuestion" }),
  ]);
});

spec("BS-HD-13", "Codex holds only when the turn's rollout names a person as the reviewer", async (sb) => {
  askOnce(sb, "c1");
  // A Codex 0.167 PermissionRequest stdin (shape of src/core/fixtures/codex-0.167-*-permission-request.json).
  const codexInput = (over: Record<string, unknown>) => ({
    session_id: "c1", turn_id: "t1", cwd: "/tmp/p", hook_event_name: "PermissionRequest", model: "gpt-5.6-luna",
    permission_mode: "default", tool_name: "Bash", tool_input: { command: "rm -rf build" }, ...over,
  });
  /** The task's rollout: its session_meta id, then the turn_context the reviewer gate reads. */
  const rollout = (ctx: Record<string, unknown>, sessionMetaId = "c1") => sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: sessionMetaId } },
    { type: "turn_context", payload: { turn_id: "t1", ...ctx } },
  ]);
  const outside = () => sb.write("~/elsewhere/rollout-2026-11-09T20-43-11-c1.jsonl", [
    JSON.stringify({ type: "session_meta", payload: { id: "c1" } }),
    JSON.stringify({ type: "turn_context", payload: { turn_id: "t1", approval_policy: "untrusted" } }),
  ].join("\n"));

  // [what, stdin fields (built just before the run), the pass-through reason or null = held]
  const rows: [string, () => Record<string, unknown>, string | null][] = [
    ["auto reviewer", () => ({ transcript_path: rollout({ approval_policy: "on-request", approvals_reviewer: "auto_review" }) }), "codex-auto-review"],
    ["full access", () => ({ transcript_path: rollout({ approval_policy: "never" }) }), "codex-full-access"],
    ["untrusted", () => ({ transcript_path: rollout({ approval_policy: "untrusted" }) }), null],
    ["manual reviewer", () => ({ transcript_path: rollout({ approval_policy: "on-request", approvals_reviewer: "user" }) }), null],
    ["rollout outside $CODEX_HOME/sessions", () => ({ transcript_path: outside() }), "codex-context-unknown"],
    ["rollout of another session", () => ({ transcript_path: rollout({ approval_policy: "untrusted" }, "other") }), "codex-context-unknown"],
    ["MCP tool, no rollout at all", () => ({ tool_name: "mcp__srv__x", tool_input: { id: "n1" }, transcript_path: "" }), null],
  ];
  for (const [name, over, passThrough] of rows) {
    const before = decisionPosts(sb);
    await quiet(sb, "codex-permission", codexInput(over()));
    const posts = decisionPosts(sb) - before;
    if (passThrough) {
      expect({ name, posts, reason: exits(sb).at(-1)!.reason }).toEqual({ name, posts: 0, reason: passThrough });
    } else {
      expect({ name, posts }).toEqual({ name, posts: 1 });
    }
  }
  const reviewer = sb.trace("codex-reviewer", "permission-trace.log").map((t) => t.reason);
  expect(reviewer).toEqual(["manual", "manual", "mcp-reviewer-unknown"]);
});

spec("BS-HD-14", "a managed prompt-user rule hands the Codex prompt straight back", async (sb) => {
  askOnce(sb, "c1");
  const requirements = sb.write("~/etc-codex/requirements.toml", [
    "[[rules.prefix_rules]]",
    'pattern = [{ token = "git" }, { any_of = ["push", "pull"] }]',
    'decision = "prompt-user"',
    'justification = "A person must approve this command."',
  ].join("\n"));
  const rollout = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1" } },
    { type: "turn_context", payload: { turn_id: "t1", approval_policy: "untrusted" } },
  ]);
  const input = (command: string) => bashInput(sb, { session_id: "c1", turn_id: "t1", transcript_path: rollout, tool_input: { command } });
  const env = { NOMO_CODEX_REQUIREMENTS_PATH: requirements };

  await quiet(sb, "codex-permission", input("git push origin"), env);
  expect(decisionPosts(sb)).toBe(0);
  expect(exits(sb).at(-1)).toMatchObject({ reason: "codex-prompt-user" });

  await quiet(sb, "codex-permission", input("git status"), env);
  expect(decisionPosts(sb)).toBe(1);
});
