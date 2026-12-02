// AG: Title and model (Cursor) — Cursor's own chat name from its state DB, read-only, rc-proof.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { rmSync } from "node:fs";
import { dirname } from "node:path";
import { spec, type Sandbox } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000001";
const base = { cursor_version: "2026.08.11", conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"], user_email: "someone@example.com" };
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ ...base, hook_event_name, ...extra });

const SQLITE = process.platform === "darwin" ? "/usr/bin/sqlite3" : "sqlite3";
function sql(db: string, text: string): void {
  const r = spawnSync(SQLITE, ["-init", "/dev/null", "-batch", db, text], { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`fixture sqlite3 failed: ${r.stderr}`);
}
/** The platform's Cursor state DB under the sandbox HOME. */
const stateDb = (sb: Sandbox) => process.platform === "darwin"
  ? sb.path("~/Library/Application Support/Cursor/User/globalStorage/state.vscdb")
  : sb.path("~/.config/Cursor/User/globalStorage/state.vscdb"); // XDG_CONFIG_HOME = $HOME/.config in the sandbox
const q = (s: string) => `'${s.replaceAll("'", "''")}'`;
/** A fresh state DB holding `rows` (key → value text, stored as a BLOB like Cursor does). */
function makeDb(db: string, rows: Record<string, string>, wal = false): void {
  rmSync(dirname(db), { recursive: true, force: true });
  spawnSync("mkdir", ["-p", dirname(db)]);
  sql(db, `${wal ? "PRAGMA journal_mode=WAL;" : ""}create table cursorDiskKV(key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);` +
    Object.entries(rows).map(([k, v]) => `insert into cursorDiskKV values(${q(k)}, cast(${q(v)} as blob));`).join(""));
  if (wal) for (const ext of ["-wal", "-shm"]) rmSync(db + ext, { force: true }); // WAL mode, no -shm beside it
}

spec("BS-AG-130", "the title becomes Cursor's own chat name on a tool or stop frame, read read-only past the user's sqlite rc", async (sb) => {
  const db = stateDb(sb);
  const dir = dirname(db);
  sb.write("~/.sqliterc", ".headers on\n.mode box\n");
  sb.write("~/.config/sqlite3/sqliterc", ".headers on\n.mode box\n");
  makeDb(db, { [`composerData:${C}`]: '{"name":"  Flaky retry\ntest fix ","text":"secret"}' });
  const title = async () => (await sb.phone.open(sb.relay.events().at(-1).blob)).title;
  const age = (id: string) => sb.write(`sessions/${id}.json`, { ...sb.file(`sessions/${id}.json`).json<object>(), ts: Date.now() - 16_000 });

  await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { prompt: "Fix the flaky retry test" }) });
  expect(await title()).toBe("Fix the flaky retry test"); // never looked up on the prompt
  age(C);
  await sb.run("cursor-status", { stdin: ev("postToolUse", { tool_name: "Shell" }) });
  expect(await title()).toBe("Flaky retry test fix");
  await sb.run("cursor-status", { stdin: ev("stop", { status: "completed" }) });
  expect(await title()).toBe("Flaky retry test fix");
  await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { generation_id: "G2", prompt: "Now rename it" }) });
  expect(await title()).toBe("Flaky retry test fix");
  expect(sb.ls(dir)).toEqual(["state.vscdb"]);

  // Every unreadable variant falls back to the prompt, and the DB folder gets no new files.
  const variants: [string, () => void, string[]][] = [
    ["missing", () => rmSync(dir, { recursive: true, force: true }), []],
    ["wal-no-shm", () => makeDb(db, { "composerData:wal-no-shm": '{"name":"should not be read"}' }, true), ["state.vscdb"]],
    ["non-json", () => makeDb(db, { "composerData:non-json": "{not json" }), ["state.vscdb"]],
    ["name-42", () => makeDb(db, { "composerData:name-42": '{"name":42}' }), ["state.vscdb"]],
  ];
  for (const [id, prepare, files] of variants) {
    prepare();
    await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { conversation_id: id, prompt: `Prompt for ${id}` }) });
    age(id);
    await sb.run("cursor-status", { stdin: ev("postToolUse", { conversation_id: id, tool_name: "Shell" }) });
    expect([id, sb.relay.events().at(-1).op, await title()]).toEqual([id, "update", `Prompt for ${id}`]);
    expect([id, sb.ls(dir)]).toEqual([id, files]);
  }
});
