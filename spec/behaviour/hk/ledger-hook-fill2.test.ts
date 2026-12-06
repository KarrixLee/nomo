// HK ledger wave 2 (NOM-226): branches of cc-status.test.ts tests that the cited cases left unasserted.
// Each case cites the checklist row it extends.
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };
const A = "aaaaaaaa-1111-4222-8333-444444444444";

const claude = (session_id: string, hook_event_name: string, extra: Record<string, unknown> = {}) =>
  ({ session_id, hook_event_name, cwd: "/tmp/p", transcript_path: "", ...extra });
const authHeaders = (headers: Record<string, string | undefined>) => ({
  pairing: headers["x-cc-pairing"], auth: headers["x-cc-auth"], version: headers["x-cc-version"], approvals: headers["x-cc-approvals"],
});
const AUTH = { pairing: TEST_PAIRING.pairingId, auth: TEST_PAIRING.pcSecret, version: PLUGIN_VERSION, approvals: undefined };

/** A Codex rollout whose last turn is a final <proposed_plan> followed by task_complete. */
function planRollout(sb: Sandbox, id: string, plan: string): string {
  return sb.codexRollout(id, [
    { timestamp: "2026-07-07T16:14:10.165Z", type: "session_meta", payload: { id, cwd: "/tmp/p" } },
    { type: "event_msg", payload: { type: "user_message", message: "Plan it" } },
    { type: "event_msg", payload: { type: "task_started" } },
    { type: "response_item", payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: `<proposed_plan>\n${plan}\n</proposed_plan>` }] } },
    { type: "event_msg", payload: { type: "task_complete" } },
  ]);
}

// HK-99 — the upload's auth headers, and the trace a delivered upload leaves.
spec("BS-HK-87", "a full-text upload carries x-cc-pairing / x-cc-auth / x-cc-version (no x-cc-approvals); a delivered permission-detail upload traces {what, chars, status 200}", opts, async (sb) => {
  // The plan upload a Codex Plan-picker Stop starts.
  sb.record("c1", { agent: "codex" });
  await sb.run("codex-status", { stdin: { ...claude("c1", "Stop"), turn_id: "t1", transcript_path: planRollout(sb, "c1", `# Plan\n\n${"x".repeat(5000)}`) } });
  const [plan] = sb.relay.find("POST /v1/cc/full");
  expect(authHeaders(plan!.headers)).toEqual(AUTH);
  expect(plan!.headers["content-type"]).toBe("application/json");

  // The permission-detail upload, answered 200.
  sb.relay.holds = false;
  sb.record("s1", { ts: Date.now() - 10 * 60_000 });
  const r = await sb.run("cc-permission", {
    stdin: { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: `echo ${"x".repeat(4995)}` }, permission_mode: "default", transcript_path: sb.path("~/t.jsonl") },
    env: { NOMO_HOLD_POLL_MS: "100" },
  });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  const detail = await sb.relay.answered(sb.relay.find("POST /v1/cc/full").find((q) => q.json.sessionId === "s1")!);
  expect(detail.status).toBe(200);
  expect(authHeaders(detail.headers)).toEqual(AUTH);
  const content = (await sb.phone.open(detail.json.blob)).content as string;
  const traced = sb.trace("full-text", "permission-trace.log");
  expect(traced).toHaveLength(1);
  expect(traced[0]).toMatchObject({ event: "full-text", what: "permission-detail", chars: content.length, status: 200 });
  expect(traced[0]).not.toHaveProperty("error");
});

// HK-69 — the payload's agent_id / agent_type ride into the stamped origin.
spec("BS-HK-88", "a /clear SessionStart carrying agent_id and agent_type stamps both into the new row's origin, in order", opts, async (sb) => {
  sb.record(A, { pid: sb.parentPid, lastEvent: "done", sentDone: true, op: "done" });
  const transcript = sb.claudeTranscript([{ type: "ai-title", aiTitle: "After clear" }]);
  await sb.run("cc-status", { stdin: claude("B", "SessionStart", { source: "clear", agent_id: "agent-7", agent_type: "main", transcript_path: transcript }) });

  expect(sb.file(`sessions/${A}.json`).exists).toBe(false);
  expectJson(sb.file("sessions/B.json").json().origin, {
    hook_event_name: "SessionStart", source: "clear", agent_id: "agent-7", agent_type: "main", cwd: "/tmp/p", ppid: sb.parentPid, ppid_command: expect.any(String),
  });
  expect(sb.relay.events().map((e) => [e.sessionId, e.op])).toEqual([[A, "end"], ["B", "start"]]);
  expect(sb.trace("retire").map((t) => t.sessionId)).toEqual([A]);
  expect(sb.trace("create").map((t) => t.sessionId)).toEqual(["B"]);
});

// HK-04 — exit 0 and silent on empty stdin, and on Elicitation / PreCompact when the relay refuses the connection.
spec("BS-HK-89", "empty stdin, and Elicitation / PreCompact against a refused connection, exit 0 with empty stdout and stderr", opts, async (sb) => {
  const quiet = (r: { exitCode: number | null; stdout: string; stderr: string }) => expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  quiet(await sb.run("cc-status", { stdin: "" }));
  expect(sb.relay.requests).toEqual([]);

  await sb.relay.stop();
  const payloads = [
    claude("x2", "Elicitation", { mcp_server_name: "srv", message: "Token?", mode: "form" }),
    claude("x2", "PreCompact", { trigger: "auto", custom_instructions: null }),
    claude("x2", "PreCompact", { trigger: "manual", custom_instructions: null }),
  ];
  for (const stdin of payloads) quiet(await sb.run("cc-status", { stdin }));
});

// HK-25 — the two trace lines of a companion-broker retire.
spec("BS-HK-90", "a companion-broker hook over an older Codex record traces the retire (broker ancestry proven) and the suppress for the same id", opts, async (sb) => {
  sb.record("old", { agent: "codex" });
  await sb.run("codex-status", {
    stdin: { session_id: "old", turn_id: "t1", hook_event_name: "PostToolUse", cwd: "/tmp/p", transcript_path: "", tool_name: "Bash" },
    parentArgv: ["node /x/plugins/codex/app-server-broker.mjs serve", "codex app-server --listen stdio://"],
  });

  expect(sb.file("sessions/old.json").exists).toBe(false);
  expect(sb.relay.events().map((e) => [e.sessionId, e.op])).toEqual([["old", "end"]]);
  const retire = sb.trace("retire");
  expect(retire.map((t) => t.sessionId)).toEqual(["old"]);
  expect(retire[0]!.reason).toContain("codex companion broker ancestry proven");
  expect(sb.trace("suppress").map((t) => [t.sessionId, t.guard])).toEqual([["old", "codex-companion-broker"]]);
});

// HK-33 — a whitespace-only prompt is not a prompt; the first real one creates the row with no transcript on disk.
spec("BS-HK-91", "a desktop session's whitespace-only prompt still defers; the first real prompt creates the row titled from the prompt with no transcript on disk", { env: { NOMO_OUTBOX: "0", CLAUDE_CODE_ENTRYPOINT: "claude-desktop" } }, async (sb) => {
  const transcript_path = sb.path("~/desktop-absent.jsonl");
  const event = (name: string, extra: Record<string, unknown> = {}) => claude("d1", name, { transcript_path, ...extra });

  await sb.run("cc-status", { stdin: event("SessionStart", { source: "startup" }) });
  await sb.run("cc-status", { stdin: event("UserPromptSubmit", { prompt: "   " }) });
  expect(sb.file("sessions/d1.json").exists).toBe(false);
  expect(sb.relay.requests).toEqual([]);

  await sb.run("cc-status", { stdin: event("UserPromptSubmit", { prompt: "Ship the desktop fix" }) });
  expect(sb.file("sessions/d1.json").json()).toMatchObject({ lastEvent: "working", op: "update", title: "Ship the desktop fix" });
  expect(sb.file(transcript_path).exists).toBe(false);
  expect((await sb.phone.open(sb.relay.events().at(-1).blob)).title).toBe("Ship the desktop fix");

  // An existing record is never deferred.
  await sb.run("cc-status", { stdin: event("PreToolUse", { tool_name: "Bash" }) });
  expect(sb.relay.events()).toHaveLength(2);

  expect(sb.trace("suppress").filter((t) => t.guard === "claude-desktop-no-prompt").map((t) => t.hook_event_name)).toEqual(["SessionStart", "UserPromptSubmit"]);
  expect(sb.trace("create").map((t) => t.sessionId)).toEqual(["d1"]);
});

// HK-43 / HK-49 — the computer-use access heads-up end to end.
spec("BS-HK-92", "a computer-use request_access PreToolUse posts prio 1 needsAttention naming the apps; the permission Notification keeps them; PostToolUse is working 'thinking'", opts, async (sb) => {
  sb.record("cu");
  const tool = { tool_name: "mcp__computer-use__request_access", tool_input: { apps: ["iPhone Mirroring", "Notes"], reason: "check the phone" } };
  const frame = async (stdin: Record<string, unknown>) => {
    await sb.run("cc-status", { stdin });
    const env = sb.relay.events().at(-1);
    const blob = await sb.phone.open(env.blob);
    return { op: env.op, prio: env.prio, status: blob.status, detail: blob.detail };
  };

  expect(await frame(claude("cu", "PreToolUse", tool))).toEqual({ op: "update", prio: 1, status: "needsAttention", detail: "Use iPhone Mirroring, Notes" });
  expect(await frame(claude("cu", "Notification", { notification_type: "permission_prompt", message: "Claude needs your permission" })))
    .toEqual({ op: "update", prio: 1, status: "needsAttention", detail: "Use iPhone Mirroring, Notes" });
  expect(await frame(claude("cu", "PostToolUse", tool))).toEqual({ op: "update", prio: 0, status: "working", detail: "thinking" });
  expect(sb.relay.events()).toHaveLength(3);
});

// HK-16 / HK-17 — the hook-flag interrupt is Claude's alone, and StopFailure always ends the turn.
spec("BS-HK-93", "a Codex-restamped event (turn_id) prints no interrupt line and keeps the flag; StopFailure with a running subagent still clears it", opts, async (sb) => {
  const setFlag = () => sb.write("sessions/s1.interrupt", { at: Date.now() });
  sb.record("s1");
  setFlag();
  const restamped = await sb.run("cc-status", { stdin: claude("s1", "PreToolUse", { tool_name: "Bash", tool_input: { command: "ls" }, turn_id: "turn-1" }) });
  expect([restamped.exitCode, restamped.stdout]).toEqual([0, ""]);
  expect(sb.file("sessions/s1.interrupt").exists).toBe(true);

  sb.record("s1");
  setFlag();
  const failure = await sb.run("cc-status", { stdin: claude("s1", "StopFailure", { background_tasks: [{ type: "subagent", status: "running" }] }) });
  expect([failure.exitCode, failure.stdout]).toEqual([0, ""]);
  expect(sb.file("sessions/s1.interrupt").exists).toBe(false);
});

// TR-151 — the never-stamped Claude warning is for Claude's own `status` only.
spec("BS-TR-310", "recent Claude activity with no Claude stamp warns NOT FIRING when Claude asks, and stays quiet when Codex asks", async (sb) => {
  const T = Date.now();
  sb.write("~/.claude/projects/proj/t.jsonl", "{}\n", { mtimeMs: T - 60_000 });
  const status = async (agent: string) => {
    const r = await sb.run("status-cmd", { args: [agent], env: { NOMO_TEST_NOW_MS: String(T) } });
    expect([r.exitCode, r.stderr]).toEqual([0, ""]);
    return r.stdout;
  };
  const warning = "! Claude Code was active 1m ago but Nomo never heard about it";

  const asked = await status("claude");
  expect(asked).toContain("  Hooks       NOT FIRING");
  expect(asked).toContain(warning);

  const other = await status("codex");
  expect(other).toContain("Codex — you are here");
  expect(other).not.toContain("NOT FIRING");
  expect(other).not.toContain(warning);
});
