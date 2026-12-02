// NEW (NOM-264): how the approval hold reads the shape of its hook input. TypeScript asked `"key" in input`
// for the two host checks, so a key present with the value `null` counts as present; and `JSON.parse` reads
// any nesting depth, so a deeply nested tool input is still a hook input.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});
const decisionPosts = (sb: Sandbox) => sb.relay.find("POST /v1/cc/decision").length;

/** An established session whose hold:false ends the hook after ONE decision POST. */
function askOnce(sb: Sandbox, id = "s1"): void {
  sb.relay.holds = false;
  sb.record(id, { ts: Date.now() - 10 * 60_000 });
}

spec("BS-NEW-2641", "a host key present as JSON null still counts as present: `cursor_version: null` is Cursor's payload (no card), and under Devin `transcript_path: null` is not Devin's (a card)", async (sb) => {
  askOnce(sb);
  const cursor = await sb.run("cc-permission", { stdin: bashInput(sb, { cursor_version: null }), env: FAST });
  expect([cursor.exitCode, cursor.stdout, decisionPosts(sb)]).toEqual([0, "", 0]);

  const devin = await sb.run("cc-permission", { stdin: bashInput(sb, { transcript_path: null }), env: { ...FAST, DEVIN_PROJECT_DIR: "/x" } });
  expect([devin.exitCode, devin.stdout, decisionPosts(sb)]).toEqual([0, "", 1]);
});

spec("BS-NEW-2642", "a tool input nested past serde's 128 levels still puts the card up (up to 512 levels); deeper still steps aside in silence", async (sb) => {
  const nested = (levels: number): unknown => { let v: unknown = "x"; for (let i = 0; i < levels; i++) v = { a: v }; return v; };
  askOnce(sb);
  // The whole document is two levels deeper than the tool input: 2 + 300, and 2 + 510 = the limit.
  for (const levels of [300, 510]) {
    const r = await sb.run("cc-permission", { stdin: bashInput(sb, { tool_name: "mcp__db__query", tool_input: { q: nested(levels) } }), env: FAST });
    expect([levels, r.exitCode, r.stdout, r.stderr]).toEqual([levels, 0, "", ""]);
  }
  expect(decisionPosts(sb)).toBe(2);
  const card = JSON.parse(await sb.phone.openText(sb.relay.find("POST /v1/cc/decision")[0]!.json.blob));
  expect(card).toMatchObject({ status: "decisionPending", permissionToolName: "mcp__db__query" });

  const past = await sb.run("cc-permission", { stdin: bashInput(sb, { tool_name: "mcp__db__query", tool_input: { q: nested(511) } }), env: FAST });
  expect([past.exitCode, past.stdout, past.stderr, decisionPosts(sb)]).toEqual([0, "", "", 2]);
});
