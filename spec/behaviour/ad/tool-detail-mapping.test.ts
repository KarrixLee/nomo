// AD: Tool → detail mapping — the blob's `detail` sub-status for a tool call.
import { expect } from "bun:test";
import { spec } from "../../harness";

spec("BS-AD-53", "a tool call's detail: Claude and Codex tool keys, the computer-use access heads-up, nothing for unknown tools", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const tool = (entry: string, sid: string, tool_name: string, tool_input: unknown, extra: Record<string, unknown> = {}) =>
    sb.run(entry, { stdin: { session_id: sid, hook_event_name: "PreToolUse", tool_name, tool_input, cwd: "/tmp/p", transcript_path: "", ...extra } });
  await tool("cc-status", "s1", "mcp__computer-use__request_access", { apps: ["iPhone  Mirroring", "", "Notes"], reason: "secret reason" });
  await tool("cc-status", "s2", "Edit", { file_path: "/tmp/p/a.ts" });
  await tool("cc-status", "s3", "mcp__x__y", {});
  const rollout = sb.codexRollout("c1", [{ type: "session_meta", payload: { id: "c1" } }, { type: "event_msg", payload: { type: "user_message", message: "Patch it" } }]);
  await tool("codex-status", "c1", "apply_patch", { input: "*** Begin Patch" }, { turn_id: "t1", transcript_path: rollout });
  const detail = async (sid: string) => (await sb.phone.open(sb.relay.events().find((e) => e.sessionId === sid).blob)).detail;

  expect(await detail("s1")).toBe("Use iPhone Mirroring, Notes");
  expect(await detail("s2")).toBe("editing");
  expect(await detail("s3")).toBeUndefined();
  expect(await detail("c1")).toBe("editing");
});
