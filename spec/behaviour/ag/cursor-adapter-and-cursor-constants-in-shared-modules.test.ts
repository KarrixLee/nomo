// AG: Cursor adapter and Cursor constants in shared modules — where Cursor's home is, and what marks our hook.
import { expect } from "bun:test";
import { spec } from "../../harness";

const ours = JSON.stringify({ version: 1, hooks: { stop: [{ command: "'/x/scripts/run.sh' '/x/dist/cursor-status.mjs'" }] } });
const foreign = JSON.stringify({ version: 1, hooks: { stop: [{ command: "./guard.sh" }] } });

spec("BS-AG-332", "status finds Cursor's hooks.json under CURSOR_CONFIG_DIR when set and non-empty, else ~/.cursor, by the cursor-status.mjs marker", async (sb) => {
  const cursorRow = async (env: Record<string, string | undefined>) => {
    const r = await sb.run("status-cmd", { args: ["claude"], env });
    expect(r.exitCode).toBe(0);
    return /^\s+Cursor\s/m.test(r.stdout);
  };

  sb.write("~/cur/hooks.json", ours);
  expect(await cursorRow({ CURSOR_CONFIG_DIR: sb.path("~/cur") })).toBe(true);
  expect(await cursorRow({ CURSOR_CONFIG_DIR: "" })).toBe(false); // empty = unset: ~/.cursor, which has none
  expect(await cursorRow({})).toBe(false);

  sb.write("~/.cursor/hooks.json", ours);
  expect(await cursorRow({})).toBe(true);
  expect(await cursorRow({ CURSOR_CONFIG_DIR: "" })).toBe(true);

  sb.write("~/.cursor/hooks.json", foreign); // a hooks.json without our marker is not an install
  expect(await cursorRow({})).toBe(false);
});
