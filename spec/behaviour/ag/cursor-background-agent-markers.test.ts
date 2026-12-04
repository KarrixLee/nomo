// AG: Background-agent ignore markers (Cursor) — written per id, pruned after a day.
import { expect } from "bun:test";
import { spec } from "../../harness";

spec("BS-AG-127", "a background-agent event prunes ignore markers older than a day and keeps fresh ones", async (sb) => {
  sb.write("cursor-ignored/old", "", { mtimeMs: Date.now() - 2 * 86_400_000 });
  sb.write("cursor-ignored/new", "", { mtimeMs: Date.now() });
  await sb.run("cursor-status", { stdin: { cursor_version: "2026.08.11", hook_event_name: "sessionStart", conversation_id: "X", is_background_agent: true } });

  expect(sb.ls("cursor-ignored")).toEqual(["X", "new"]);
});
