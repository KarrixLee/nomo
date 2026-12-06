// AG: Cursor hook entry (src/entries/cursor-status.ts) — silent, exit 0, whatever comes in.
import { expect } from "bun:test";
import { spec } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000001";
const base = { cursor_version: "2026.08.11", conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"], user_email: "someone@example.com" };
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ ...base, hook_event_name, ...extra });
/** The 8 events the installer registers, one fixture each. */
const FIXTURES = [
  ev("sessionStart", { is_background_agent: false }),
  ev("beforeSubmitPrompt", { prompt: "Fix the flaky retry test" }),
  ev("postToolUse", { tool_name: "Shell" }),
  ev("postToolUseFailure", { tool_name: "Shell" }),
  ev("afterShellExecution", { command: "ls" }),
  ev("afterFileEdit", { file_path: "/tmp/x/api/a.ts" }),
  ev("stop", { status: "completed" }),
  ev("sessionEnd", { session_id: C, reason: "user_close" }),
];

spec("BS-AG-110", "unpaired, the Cursor hook is silent and exits 0 for garbage and for every registered event", { paired: false }, async (sb) => {
  for (const stdin of ["", "{not json", "[1,2]", "null", "\u0000\u0001", '{"hook_event_name":"stop"}', ...FIXTURES]) {
    const r = await sb.run("cursor-status", { stdin });
    expect([stdin, r.exitCode, r.stdout, r.stderr]).toEqual([stdin, 0, "", ""]);
  }
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls("sessions")).toEqual([]);
});

spec("BS-AG-111", "a payload that is not Cursor's (no cursor_version, no CURSOR_VERSION) leaves no trace at all", async (sb) => {
  const { cursor_version: _, ...notCursor } = ev("beforeSubmitPrompt", { prompt: "hi" });
  const r = await sb.run("cursor-status", { stdin: notCursor });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(sb.file("last-hook-cursor").exists).toBe(false);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-134", "a relay that is down or failing never surfaces: the record keeps updatePending / donePending", async (sb) => {
  // A 503 on the stop: the done is not confirmed.
  const D = "d0ffee00-aaaa-4bbb-8ccc-000000000002";
  await sb.run("cursor-status", { stdin: { ...FIXTURES[1], conversation_id: D } });
  sb.relay.on("POST /v1/cc/event", { status: 503, json: { error: "unavailable" } });
  const stop = await sb.run("cursor-status", { stdin: { ...FIXTURES[6], conversation_id: D } });
  expect([stop.exitCode, stop.stdout, stop.stderr]).toEqual([0, "", ""]);
  expect(sb.file(`sessions/${D}.json`).json()).toMatchObject({ op: "done", donePending: true });

  // Connection refused on the prompt: recorded first, the update stays owed.
  await sb.relay.stop();
  const r = await sb.run("cursor-status", { stdin: FIXTURES[1] });
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(r.ms).toBeLessThan(5_000); // one awaited 2 s POST at most, plus startup
  expect(sb.file(`sessions/${C}.json`).json()).toMatchObject({ op: "start", updatePending: true });
});
