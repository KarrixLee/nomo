// HD (ledger fill): pre-hold gates against questions, Codex Full Access, Always-allow suggestions, the
// release trace, and the Codex card's agent tag. Written against the TypeScript engine for the Rust port.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { spec, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };

const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});
const QUESTIONS = [{ question: "Which one?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "first" }, { label: "B", description: "second" }] }];
const question = (sb: Sandbox, over: Record<string, unknown> = {}) => bashInput(sb, { tool_name: "AskUserQuestion", tool_input: { questions: QUESTIONS }, ...over });

const decisionPosts = (sb: Sandbox) => sb.relay.find("POST /v1/cc/decision").length;
const exits = (sb: Sandbox) => sb.trace("exit", "permission-trace.log");
const bypasses = (sb: Sandbox) => sb.trace("mode-gate-bypass", "permission-trace.log");

/** Established sessions whose worker declines: "did it ask the phone?" is exactly one POST, no re-ask. */
function askOnce(sb: Sandbox, ...ids: string[]): void {
  sb.relay.holds = false;
  for (const id of ids) sb.record(id, { ts: Date.now() - 10 * 60_000 });
}

async function quiet(sb: Sandbox, entry: string, stdin: unknown) {
  const r = await sb.run(entry, { stdin, env: FAST });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  return r;
}

/** A Codex turn's rollout under $CODEX_HOME/sessions with the given turn_context. */
const rollout = (sb: Sandbox, id: string, ctx: Record<string, unknown>) => sb.codexRollout(id, [
  { type: "session_meta", payload: { id } },
  { type: "turn_context", payload: { turn_id: "t1", ...ctx } },
]);
const codexQuestion = (sb: Sandbox, id: string, mode: string, transcript_path: string) => ({
  session_id: id, turn_id: "t1", hook_event_name: "PermissionRequest", permission_mode: mode,
  tool_name: "request_user_input", tool_input: { questions: [{ id: "q1", header: "Pick", question: "Which one?" }] }, transcript_path,
});

spec("BS-HD-78", "a question holds in every mode (bypass traced only where the mode gate would have skipped it); the subagent, no-hold and Codex dialog-mode gates still win", async (sb) => {
  askOnce(sb, "s1", "c1");
  for (const mode of ["dontAsk", "bypassPermissions", "someFutureMode"]) {
    const before = decisionPosts(sb);
    await quiet(sb, "cc-permission", question(sb, { permission_mode: mode }));
    expect({ mode, posts: decisionPosts(sb) - before }).toEqual({ mode, posts: 1 });
    expect(bypasses(sb).at(-1)).toEqual(expect.objectContaining({ reason: "question", mode, tool_name: "AskUserQuestion" }));
    expect(exits(sb).some((e) => e.reason === "mode")).toBe(false);
  }
  const bypassCount = bypasses(sb).length;
  for (const mode of ["default", "acceptEdits", "plan"]) {
    const before = decisionPosts(sb);
    await quiet(sb, "cc-permission", question(sb, { permission_mode: mode }));
    expect({ mode, posts: decisionPosts(sb) - before }).toEqual({ mode, posts: 1 });
  }
  expect(bypasses(sb)).toHaveLength(bypassCount);

  // A subagent's question in auto mode: never held, no network at all.
  const requests = sb.relay.requests.length;
  await quiet(sb, "cc-permission", question(sb, { permission_mode: "auto", agent_id: "agent-abc", agent_type: "Explore" }));
  expect(sb.relay.requests.length).toBe(requests);
  expect(exits(sb).at(-1)).toMatchObject({ reason: "subagent" });

  // Approvals paused: the question in auto mode is delegated to the plain attention event, never POSTed.
  sb.write("no-hold", "");
  const posts = decisionPosts(sb);
  await quiet(sb, "cc-permission", question(sb, { session_id: "s9", permission_mode: "auto" }));
  expect(decisionPosts(sb)).toBe(posts);
  const ev = sb.relay.events().find((e) => e.sessionId === "s9");
  expect((await sb.phone.open(ev.blob)).status).toBe("needsAttention");
  rmSync(sb.path("no-hold"));

  // Codex reporting a Claude dialog mode: skipped and tagged, before its rollout is consulted (an
  // auto-review rollout would otherwise exit codex-auto-review).
  const reviewers = sb.trace("codex-reviewer", "permission-trace.log").length;
  await quiet(sb, "codex-permission", codexQuestion(sb, "c1", "acceptEdits", rollout(sb, "c1", { approval_policy: "on-request", approvals_reviewer: "auto_review" })));
  expect(decisionPosts(sb)).toBe(posts);
  expect(exits(sb).at(-1)).toMatchObject({ reason: "mode", mode: "acceptEdits", codex_dialog_mode: true });
  expect(sb.trace("codex-reviewer", "permission-trace.log")).toHaveLength(reviewers);
});

spec("BS-HD-79", "a Codex question still meets the reviewer gate: an auto reviewer passes through, a manual reviewer in Full Access holds", async (sb) => {
  askOnce(sb, "c1", "c2");
  await quiet(sb, "codex-permission", codexQuestion(sb, "c1", "bypassPermissions", rollout(sb, "c1", { approval_policy: "on-request", approvals_reviewer: "auto_review" })));
  expect(decisionPosts(sb)).toBe(0);
  expect(exits(sb).at(-1)).toMatchObject({ reason: "codex-auto-review" });

  await quiet(sb, "codex-permission", codexQuestion(sb, "c2", "bypassPermissions", rollout(sb, "c2", { approval_policy: "on-request", approvals_reviewer: "user" })));
  expect(sb.relay.find("POST /v1/cc/decision").map((p) => p.json.sessionId)).toEqual(["c2"]);
  expect(bypasses(sb).at(-1)).toEqual(expect.objectContaining({ mode: "bypassPermissions", tool_name: "request_user_input" }));
});

spec("BS-HD-80", "Codex in Full Access exits on the mode gate before any rollout lookup or POST", async (sb) => {
  askOnce(sb, "c1");
  // A rollout that would hold (a person reviews): the mode gate must win before it is consulted.
  const transcript_path = rollout(sb, "c1", { approval_policy: "untrusted" });
  await quiet(sb, "codex-permission", bashInput(sb, { session_id: "c1", turn_id: "t1", permission_mode: "bypassPermissions", transcript_path }));

  expect(decisionPosts(sb)).toBe(0);
  expect(exits(sb).at(-1)).toMatchObject({ reason: "mode", mode: "bypassPermissions" });
  expect(exits(sb).at(-1)).not.toHaveProperty("codex_dialog_mode");
  expect(sb.trace("codex-reviewer", "permission-trace.log")).toEqual([]);
});

const claudeLine = (decision: unknown) => `${JSON.stringify({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision } })}\n`;

spec("BS-HD-81", "Always allow keeps an addDirectories-only or setMode-only suggestion session-scoped with no whole-tool rule; an empty list gives the whole-tool rule", async (sb) => {
  const rows: [string, unknown[], unknown[]][] = [
    ["addDirectories only", [{ type: "addDirectories", directories: ["/Users/me/other"], destination: "localSettings" }],
      [{ type: "addDirectories", directories: ["/Users/me/other"], destination: "session" }]],
    ["setMode acceptEdits only", [{ type: "setMode", mode: "acceptEdits", destination: "localSettings" }],
      [{ type: "setMode", mode: "acceptEdits", destination: "session" }]],
    ["empty suggestions", [], [{ type: "addRules", rules: [{ toolName: "Read" }], behavior: "allow", destination: "session" }]],
  ];
  for (const [what, suggestions, expected] of rows) {
    const count = decisionPosts(sb) + 1;
    const input = bashInput(sb, { tool_name: "Read", tool_input: { file_path: "/Users/me/other/a.txt" }, permission_suggestions: suggestions });
    const hold = sb.start("cc-permission", { stdin: input, env: FAST });
    await sb.phone.answerNextDecision({ decision: "allow_always" }, { count });
    const r = await hold.done;
    expect({ what, stdout: r.stdout }).toEqual({ what, stdout: claudeLine({ behavior: "allow", updatedPermissions: expected }) });
  }
});

spec("BS-HD-82", "a released question traces why: release bare-allow-on-question, answered match released, exit answered, no giveup", async (sb) => {
  const hold = sb.start("cc-permission", { stdin: question(sb), env: FAST });
  await sb.phone.answerNextDecision({ decision: "allow" });
  const r = await hold.done;
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);

  const mine = sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === r.pid);
  const names = mine.map((t) => t.event);
  const at = (e: string) => names.indexOf(e);
  expect(mine.find((t) => t.event === "release")).toMatchObject({ reason: "bare-allow-on-question" });
  expect(mine.find((t) => t.event === "answered")).toMatchObject({ match: true, outcome: "released" });
  expect(mine.filter((t) => t.event === "exit")).toEqual([expect.objectContaining({ reason: "answered" })]);
  expect(at("release")).toBeGreaterThan(at("poll-end"));
  expect(at("answered")).toBeGreaterThan(at("release"));
  expect(at("exit")).toBeGreaterThan(at("answered"));
  expect(names).not.toContain("giveup");
  expect(names.filter((n) => n === "poll-begin").length).toBe(names.filter((n) => n === "poll-end").length);
});

spec("BS-HD-83", "a Codex card and its fallback both carry agent codex (decisionPending card, needsAttention fallback)", async (sb) => {
  askOnce(sb, "c1");
  const transcript_path = rollout(sb, "c1", { approval_policy: "untrusted" });
  await quiet(sb, "codex-permission", bashInput(sb, { session_id: "c1", turn_id: "t1", transcript_path }));

  const post = sb.relay.find("POST /v1/cc/decision")[0]!.json;
  const blob = await sb.phone.open(post.blob);
  const fallback = await sb.phone.open(post.fallbackBlob);
  expect([blob.status, blob.agent]).toEqual(["decisionPending", "codex"]);
  expect([fallback.status, fallback.agent]).toEqual(["needsAttention", "codex"]);
});
