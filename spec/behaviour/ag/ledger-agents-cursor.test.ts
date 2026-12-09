// AG (ledger GAP fill, NOM-226): Cursor behaviours the TypeScript unit tests pinned with no black-box case
// yet — the host predicate shared with the Claude entries, the real idle reap and owner retry, status,
// and Cursor's own chat title (cap, fallbacks, idempotent repair, a record a hook moved).
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { rmSync } from "node:fs";
import { dirname } from "node:path";
import { spec, terminalCommand, type Sandbox } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000001";
const base = { cursor_version: "2026.08.11", conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"] };
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ ...base, hook_event_name, ...extra });
const PROMPT = ev("beforeSubmitPrompt", { prompt: "Fix the flaky retry test" });
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
const rec = (sb: Sandbox, id = C) => sb.file(`sessions/${id}.json`).json();
const ops = (sb: Sandbox, id = C) => sb.relay.events().filter((e) => e.sessionId === id).map((e) => e.op);
/** 14 plain shells above the hook: deeper than the ancestor walk, so no Cursor owner is ever found. */
const PLAIN_SHELLS = Array.from({ length: 14 }, () => "-zsh");

const SQLITE = process.platform === "darwin" ? "/usr/bin/sqlite3" : "sqlite3";
const stateDb = (sb: Sandbox) => process.platform === "darwin"
  ? sb.path("~/Library/Application Support/Cursor/User/globalStorage/state.vscdb")
  : sb.path("~/.config/Cursor/User/globalStorage/state.vscdb");
const q = (s: string) => `'${s.replaceAll("'", "''")}'`;
/** A fresh Cursor state DB holding `rows` (key → value text, stored as a BLOB like Cursor does). */
function makeDb(db: string, rows: Record<string, string>): void {
  rmSync(dirname(db), { recursive: true, force: true });
  spawnSync("mkdir", ["-p", dirname(db)]);
  const r = spawnSync(SQLITE, ["-init", "/dev/null", "-batch", db, "create table cursorDiskKV(key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);" +
    Object.entries(rows).map(([k, v]) => `insert into cursorDiskKV values(${q(k)}, cast(${q(v)} as blob));`).join("")], { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`fixture sqlite3 failed: ${r.stderr}`);
}
const lastTitle = async (sb: Sandbox, id = C) => (await sb.phone.open(sb.relay.events().filter((e) => e.sessionId === id).at(-1).blob)).title;
const age = (sb: Sandbox, id = C) => sb.write(`sessions/${id}.json`, { ...rec(sb, id), ts: Date.now() - 16_000 });

spec("BS-AG-350", "a cursor_version key that is \"\", null or a number is Cursor to both entries: the Cursor hook claims it, the Claude hook stands down", async (sb) => {
  for (const [i, v] of (["", null, 7] as unknown[]).entries()) {
    const id = `cv${i}`;
    await sb.run("cursor-status", { stdin: { ...PROMPT, conversation_id: id, cursor_version: v } });
    expect([v, rec(sb, id).agent]).toEqual([v, "cursor"]);
    const claude = `cl${i}`;
    const r = await sb.run("cc-status", { stdin: { session_id: claude, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "", cursor_version: v } });
    expect([v, r.exitCode, sb.file(`sessions/${claude}.json`).exists]).toEqual([v, 0, false]);
  }
  // No key and no CURSOR_VERSION: the Cursor hook has no opinion and the Claude hook reports it.
  const { cursor_version: _, ...plain } = PROMPT;
  await sb.run("cursor-status", { stdin: { ...plain, conversation_id: "none" } });
  expect(sb.file("sessions/none.json").exists).toBe(false);
  await sb.run("cc-status", { stdin: { session_id: "claude", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });
  expect(sb.file("sessions/claude.json").exists).toBe(true);
});

spec("BS-AG-351", "a Cursor turn the helper idle-reaped re-arms on its own generation's next tool event, then its stop lands as done", async (sb) => {
  await sb.run("cursor-status", { stdin: PROMPT, parentArgv: PLAIN_SHELLS });
  sb.write(`sessions/${C}.json`, { ...rec(sb), ts: Date.now() - 31 * MIN });
  await sb.helper.sweepOnce({ env: quiet });
  expect(ops(sb)).toEqual(["start", "done"]);
  expect(rec(sb)).toMatchObject({ op: "done", lastEvent: "done", turnId: "G1" });

  await sb.run("cursor-status", { stdin: ev("postToolUse", { tool_name: "Shell" }), parentArgv: PLAIN_SHELLS });
  expect(ops(sb)).toEqual(["start", "done", "update"]);
  expect((await sb.phone.open(sb.relay.events().at(-1).blob)).status).toBe("working");
  expect(rec(sb)).toMatchObject({ lastEvent: "working", turnId: "G1" });

  await sb.run("cursor-status", { stdin: ev("stop", { status: "completed" }), parentArgv: PLAIN_SHELLS });
  expect(ops(sb).at(-1)).toBe("done");
  expect(rec(sb)).toMatchObject({ op: "done", stoppedGeneration: "G1" });
});

spec("BS-AG-352", "a pid-1 Cursor row whose 10-min owner retry finds a live cursor-agent adopts that pid and drops ownerCheckedAt", async (sb) => {
  await sb.run("cursor-status", { stdin: PROMPT, parentArgv: PLAIN_SHELLS });
  expect(rec(sb).pid).toBe(1);
  sb.write(`sessions/${C}.json`, { ...rec(sb), ownerCheckedAt: Date.now() - 600_001 });

  const r = await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { generation_id: "G2", prompt: "again" }), parentArgv: `${sb.path("~/.local/bin")}/cursor-agent --print` });
  expect(rec(sb).pid).toBe(r.ppid);
  expect(rec(sb)).not.toHaveProperty("ownerCheckedAt");
});

spec("BS-AG-353", "a Cursor row on pid 1 whose stop never came gets one done after 30 quiet minutes, not before, never when done", async (sb) => {
  const cursorRow = (id: string, fields: Record<string, unknown>) => sb.record(id, { agent: "cursor", pid: 1, title: "T", ...fields });
  cursorRow("c-working", { lastEvent: "working", op: "update", ts: Date.now() - 31 * MIN });
  cursorRow("c-started", { lastEvent: "sessionStart", op: "start", ts: Date.now() - 31 * MIN });
  cursorRow("c-young", { lastEvent: "working", op: "update", ts: Date.now() - 29 * MIN });
  cursorRow("c-done", { lastEvent: "done", op: "done", sentDone: true, ts: Date.now() - 31 * MIN });
  for (const id of ["c-working", "c-started", "c-young", "c-done"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events().map((e) => `${e.sessionId}:${e.op}`).sort()).toEqual(["c-started:done", "c-working:done"]);
  for (const id of ["c-working", "c-started"]) expect(rec(sb, id)).toMatchObject({ lastEvent: "done", op: "done", sentDone: true });
  expect(rec(sb, "c-young").lastEvent).toBe("working");
});

spec("BS-AG-354", "a sweep keeps a Cursor row on the unknown-owner pid 1, and ends the same row on a dead pid", async (sb) => {
  sb.record("c-pid1", { agent: "cursor", pid: 1, ts: Date.now() });
  sb.record("c-dead", { agent: "cursor", pid: await sb.deadPid(), ts: Date.now() });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events().map((e) => `${e.sessionId}:${e.op}`)).toEqual(["c-dead:end"]);
  expect(sb.file("sessions/c-pid1.json").exists).toBe(true);
  expect(sb.file("sessions/c-dead.json").exists).toBe(false);
});

spec("BS-AG-355", "status and Cursor: its own reader sees it lead, firing and read-only; another agent's sees NOT FIRING only when installed", async (sb) => {
  const status = async (audience: string) => {
    const r = await sb.run("status-cmd", { args: [audience] });
    expect(r.exitCode).toBe(0);
    return r.stdout;
  };
  const marker = JSON.stringify({ version: 1, hooks: { stop: [{ command: "'/x/scripts/run.sh' '/x/dist/cursor-status.mjs'" }] } });
  // Cursor was busy two minutes ago (an agent transcript under ~/.cursor/projects).
  sb.write("~/.cursor/projects/p/agent-transcripts/a.jsonl", "{}\n", { mtimeMs: Date.now() - 2 * MIN });

  // Not installed, never stamped: another agent's reader is told nothing about Cursor.
  expect(await status("claude")).not.toContain("Cursor");

  // Installed, busy, but no hook ever ran: NOT FIRING with the re-install hint.
  sb.write("~/.cursor/hooks.json", marker);
  const broken = await status("claude");
  expect(broken).toContain("NOT FIRING");
  expect(broken).toContain("! Cursor was active");
  expect(broken).toContain("bunx nomo-ai --cursor");
  expect(broken).toContain("run /nomo-status inside Cursor");

  // Asked from Cursor, stamped a minute ago, two rows: it leads, fires, counts, says read-only.
  sb.write("last-hook-cursor", String(Date.now() - MIN));
  for (const id of ["c1", "c2"]) sb.record(id, { agent: "cursor", pid: 1 });
  const own = await status("cursor");
  expect(own).toContain("Cursor — you are here");
  expect(own).toContain("firing");
  expect(own).toContain("2 tracked");
  expect(own).toContain("read-only");
  expect(own).not.toContain("NOT FIRING");
  // A healthy readout names no command at all (fixes print only on problems; see the two below).
  expect(own).not.toContain("→");
  // No slash-command or skill hint (`/nomo-status`, `$nomo-pair`). A path segment like the Engine row's
  // `…/bin/nomo-darwin` (M11) is not a command: `/nomo-` must not follow a path character.
  expect(own).not.toMatch(/(?<![\w.~-])\/nomo-|\$nomo-/);

  // The commands it names are the /nomo-* family Cursor accepts: approvals paused points at Cursor's own
  // /nomo-approvals skill (NOM-289), and unpaired names Cursor's own /nomo-pair.
  // (Windows: Approvals are "not on Windows yet", with no fix to name.)
  sb.write("no-hold", "");
  if (process.platform !== "win32") expect((await status("cursor")).split("\n")).toContain(`${" ".repeat(14)}→ run /nomo-approvals on`);
  rmSync(sb.path("no-hold"));
  rmSync(sb.path("config.json"));
  expect((await status("cursor")).split("\n")).toContain(`${" ".repeat(14)}→ run /nomo-pair, or ${terminalCommand("pair")} in a terminal`);
});

spec("BS-AG-356", "Cursor's chat name longer than 80 is capped on a word (≤ 81 with the ellipsis) before it becomes the title", async (sb) => {
  makeDb(stateDb(sb), { [`composerData:${C}`]: JSON.stringify({ name: "word ".repeat(60) }) });
  await sb.run("cursor-status", { stdin: PROMPT });
  age(sb);
  await sb.run("cursor-status", { stdin: ev("postToolUse", { tool_name: "Shell" }) });

  const title = await lastTitle(sb);
  expect(title.length).toBeLessThanOrEqual(81);
  expect(title).toMatch(/^(word )*word…$/);
});

spec("BS-AG-357", "a chat with no name, a blank or object name, an unknown chat id, or a state.vscdb that is not SQLite keeps the prompt title and creates no file", async (sb) => {
  const db = stateDb(sb);
  const dir = dirname(db);
  makeDb(db, {
    "composerData:unnamed": JSON.stringify({ composerId: "unnamed" }),
    "composerData:blank": JSON.stringify({ name: "   " }),
    "composerData:object": JSON.stringify({ name: { text: "x" } }),
    "composerData:other-chat": JSON.stringify({ name: "Not this one" }),
  });
  const variants: [string, () => void][] = [["unnamed", () => {}], ["blank", () => {}], ["object", () => {}], ["no-such-chat", () => {}],
    ["not-sqlite", () => { rmSync(dir, { recursive: true, force: true }); sb.write(db, "this is not a database"); }]];
  for (const [id, prepare] of variants) {
    prepare();
    await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { conversation_id: id, prompt: `Prompt for ${id}` }) });
    age(sb, id);
    await sb.run("cursor-status", { stdin: ev("postToolUse", { conversation_id: id, tool_name: "Shell" }) });
    expect([id, ops(sb, id), await lastTitle(sb, id)]).toEqual([id, ["start", "update"], `Prompt for ${id}`]);
    expect([id, sb.ls(dir)]).toEqual([id, ["state.vscdb"]]);
  }
});

spec("BS-AG-358", "title repair is idempotent: a name equal to the record's title, or a second sweep after a repair, posts nothing", { env: { CURSOR_VERSION: "1" } }, async (sb) => {
  const done = { agent: "cursor", lastEvent: "done", op: "done", sentDone: true, ts: Date.now() - 5_000, title: "fix the retry" };
  makeDb(stateDb(sb), {
    "composerData:same": JSON.stringify({ name: "fix the retry" }),
    "composerData:named": JSON.stringify({ name: "Flaky retry test fix" }),
  });
  sb.record("same", done);
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.relay.events()).toEqual([]);

  sb.record("named", done);
  await sb.helper.sweepOnce({ env: quiet });
  const [repair, ...more] = sb.relay.events();
  expect(more).toEqual([]);
  expect(repair).toMatchObject({ sessionId: "named", op: "done", prio: 0 });
  expect(await sb.phone.open(repair.blob)).toMatchObject({ status: "done", title: "Flaky retry test fix", agent: "cursor" });
  expect(rec(sb, "named").title).toBe("Flaky retry test fix");

  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.relay.events()).toHaveLength(1);
});

spec("BS-AG-359", "a title repair whose POST is in flight when a hook moves the record leaves the hook's working record untouched", async (sb) => {
  makeDb(stateDb(sb), { [`composerData:${C}`]: JSON.stringify({ name: "Flaky retry test fix" }) });
  await sb.run("cursor-status", { stdin: PROMPT });
  await sb.run("cursor-status", { stdin: ev("stop", { status: "completed" }) });
  // The stop already carried the name; put the prompt title back so the sweep has a repair to make.
  sb.write(`sessions/${C}.json`, { ...rec(sb), title: "Fix the flaky retry test" });

  let moved = false;
  sb.relay.on("POST /v1/cc/event", async (req) => {
    if (moved || req.headers["x-cc-role"] !== "watchdog" || req.json?.sessionId !== C) return undefined;
    moved = true; // a new prompt lands while the repair frame is on the wire
    await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { generation_id: "G2", prompt: "next" }) });
    return undefined;
  });
  await sb.helper.sweepOnce({ env: quiet });

  expect(moved).toBe(true);
  const repair = sb.relay.find("POST /v1/cc/event").find((r) => r.headers["x-cc-role"] === "watchdog")!;
  expect(await sb.phone.open(repair.json.blob)).toMatchObject({ title: "Flaky retry test fix" });
  const after = rec(sb);
  expect(after).toMatchObject({ lastEvent: "working", turnId: "G2" });
  expect(after.title).not.toBe("Flaky retry test fix");
  expect(after.blob).not.toBe(repair.json.blob);
});
