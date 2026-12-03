// NEW (NOM-292): Cursor's Questions panel fires no hook, so the helper reads Cursor's own state.vscdb
// (read-only, only the live Cursor chats, through the key index) and shows the yellow hand while a question
// is open: needsAttention with a plain "Answer on your computer" detail, never purple, never the question text.
// Answered or closed: the row goes back to working. A Cursor update that changes the storage is DRIFT: a
// trace line naming Cursor's version, a status line, and no hand at all.
//
// Fixtures are hand-written in the shape of Cursor 3.33.7's tool-call records (no real conversation text).
import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { type Sandbox, spec } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000292";
const ASKING = "Answer on your computer";
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

/** The platform's Cursor state DB under the sandbox HOME (XDG_CONFIG_HOME = $HOME/.config in the sandbox). */
const vscdb = (sb: Sandbox) => process.platform === "darwin"
  ? sb.path("~/Library/Application Support/Cursor/User/globalStorage/state.vscdb")
  : sb.path("~/.config/Cursor/User/globalStorage/state.vscdb");
const key = (chat: string, call: string) => `bubbleId:${chat}:b-${call}/t:call-${call}\nfc_${call}_0`;
/** One ask_question tool-call record; `status`/`panel` undefined leave the key out. */
const ask = (status: string | undefined, panel?: string, extra: Record<string, unknown> = {}, params: Record<string, unknown> = {}) => JSON.stringify({
  _v: 3, type: 2, text: "", createdAt: new Date().toISOString(),
  toolFormerData: {
    tool: 51, toolCallId: "call-1", ...(status === undefined ? {} : { status }), name: "ask_question",
    params: JSON.stringify({ ...params, questions: [{ prompt: "Which database should we use?" }] }),
    ...(panel === undefined ? {} : { additionalData: { status: panel } }), ...extra,
  },
});
const shellCall = JSON.stringify({ _v: 3, toolFormerData: { tool: 15, toolCallId: "call-9", status: "completed", name: "run_terminal_command_v2" } });

/** A Cursor DB with `rows`; WAL mode keeps the connection open (as Cursor does: its -wal/-shm exist). */
function db(sb: Sandbox, rows: [string, string][], o: { wal?: boolean; table?: string } = {}): Database {
  const path = vscdb(sb);
  mkdirSync(dirname(path), { recursive: true });
  const d = new Database(path);
  if (o.wal) d.exec("pragma journal_mode = wal");
  d.exec(`create table if not exists ${o.table ?? "cursorDiskKV"} (key text unique on conflict replace, value blob)`);
  for (const [k, v] of rows) d.run(`insert into ${o.table ?? "cursorDiskKV"} values (?, ?)`, [k, v]);
  if (!o.wal) d.close();
  return d;
}
const put = (sb: Sandbox, rows: [string, string][]) => db(sb, rows);
const cursorRow = (sb: Sandbox, id = C, extra: Record<string, unknown> = {}) =>
  sb.record(id, { agent: "cursor", pid: sb.livePid(), lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 60_000, title: "Pick a database", ...extra });
/** The relay frames of a session the question tick sent (heartbeats re-send the record's blob: skipped by status). */
async function frames(sb: Sandbox, id = C) {
  const out: { prio: number; blob: Record<string, any> }[] = [];
  for (const e of sb.relay.events().filter((e) => e.sessionId === id)) out.push({ prio: e.prio, blob: await sb.phone.open(e.blob) });
  return out;
}
const attention = async (sb: Sandbox, id = C) => (await frames(sb, id)).filter((f) => f.blob.status === "needsAttention");
const lines = (sb: Sandbox) => sb.trace("cursor-questions");
const installCursor = (sb: Sandbox) => sb.write("~/.cursor/hooks.json", JSON.stringify({ version: 1, hooks: { stop: [{ command: "run.sh dist/cursor-status.mjs" }] } }));
const questionsRow = async (sb: Sandbox) => {
  const out = (await sb.run("status-cmd", { args: ["cursor"] })).stdout;
  return out.split("\n").find((l) => l.trimStart().startsWith("Questions")) ?? "";
};

spec("BS-NEW-2920", "a pending question raises the yellow hand within a second (needsAttention, plain detail, no question text); answered, the row goes back to working", { env: quiet }, async (sb) => {
  cursorRow(sb);
  const cursor = db(sb, [[key(C, "1"), shellCall]], { wal: true }); // held open, like Cursor
  // A 10-minute sweep interval: only the 300 ms question tick can act after the first sweep.
  await sb.helper.startPastFirstSweep({ env: { ...quiet, NOMO_POLL_MS: "600000" } });
  expect(await attention(sb)).toEqual([]);

  const t0 = Date.now();
  cursor.run("insert into cursorDiskKV values (?, ?)", [key(C, "2"), ask("completed", "pending")]);
  await sb.waitFor(async () => (await attention(sb)).length > 0, { what: "the yellow hand", timeoutMs: 8000 });
  expect(Date.now() - t0).toBeLessThan(2500);
  const [raised] = await attention(sb);
  expect(raised!.prio).toBe(1);
  expect(raised!.blob).toMatchObject({ status: "needsAttention", agent: "cursor", detail: ASKING, title: "Pick a database" });
  expect(JSON.stringify(raised!.blob)).not.toContain("Which database");
  expect(raised!.blob).not.toHaveProperty("permissionToolName"); // not purple: nothing to answer on the phone
  await sb.waitFor(() => sb.file(`sessions/${C}.json`).json<any>().updatePending === undefined || null, { what: "the debt settled" });
  expect(sb.file(`sessions/${C}.json`).json()).toMatchObject({ agent: "cursor", lastEvent: "needsAttention", prio: 1, cursorQuestion: true });
  const ok = lines(sb).filter((l) => l.result === "ok");
  expect(ok).toHaveLength(1);
  expect(ok[0]!.cursorVersion).toMatch(/^(unknown|[0-9][0-9A-Za-z.-]*)$/);

  // Answered on the computer: back to working, the marker gone.
  const before = sb.relay.events().length;
  cursor.run("insert into cursorDiskKV values (?, ?)", [key(C, "2"), ask("completed", "submitted")]);
  await sb.waitFor(() => sb.relay.events().slice(before).some((e) => e.sessionId === C && e.prio === 0) || null, { what: "the clear", timeoutMs: 8000 });
  const last = (await frames(sb)).at(-1)!;
  expect(last.blob).toMatchObject({ status: "working", agent: "cursor" });
  expect(last.blob).not.toHaveProperty("detail");
  const row = sb.file(`sessions/${C}.json`).json<any>();
  expect(row).toMatchObject({ lastEvent: "working", prio: 0 });
  expect(row).not.toHaveProperty("cursorQuestion");
  // The helper writes the cleared line after the POST returns: the relay can see the clear first.
  await sb.waitFor(() => lines(sb).some((l) => l.result === "cleared") || null, { what: "the cleared trace" });
  expect(lines(sb).map((l) => l.result)).toEqual(["ok", "raised", "cleared"]);
  expect(lines(sb).filter((l) => l.result === "ok")).toHaveLength(1); // once per helper, not per question
  await sb.helper.stop();
  cursor.close();
});

spec("BS-NEW-2921", "a closed (cancelled) question clears the hand; an open one is not raised twice", { env: quiet }, async (sb) => {
  cursorRow(sb);
  put(sb, [[key(C, "1"), ask("pending")]]);
  await sb.helper.sweepOnce({ env: quiet });
  expect((await attention(sb)).map((f) => f.blob.detail)).toEqual([ASKING]);
  await sb.helper.sweepOnce({ env: quiet });
  expect(lines(sb).filter((l) => l.result === "raised")).toHaveLength(1);

  put(sb, [[key(C, "1"), ask("completed", "cancelled", { userDecision: "rejected" })]]);
  await sb.helper.sweepOnce({ env: quiet });
  const row = sb.file(`sessions/${C}.json`).json<any>();
  expect(row).toMatchObject({ lastEvent: "working", prio: 0 });
  expect(row).not.toHaveProperty("cursorQuestion");
  expect((await frames(sb)).at(-1)!.blob.status).toBe("working");
});

spec("BS-NEW-2922", "only live Cursor rows are read: a question in an untracked chat, a finished row or another agent's row raises nothing", { env: quiet }, async (sb) => {
  const DONE = "c0ffee00-aaaa-4bbb-8ccc-0000000002d0";
  const CLAUDE = "c0ffee00-aaaa-4bbb-8ccc-0000000002c1";
  cursorRow(sb);
  cursorRow(sb, DONE, { lastEvent: "done", op: "done" });
  sb.record(CLAUDE, { title: "T" });
  put(sb, [[key("c0ffee00-aaaa-4bbb-8ccc-0000000002ff", "1"), ask("pending")], [key(DONE, "2"), ask("pending")], [key(CLAUDE, "3"), ask("pending")], [key(C, "4"), shellCall]]);
  await sb.helper.sweepOnce({ env: quiet });
  for (const id of [C, DONE, CLAUDE]) expect(await attention(sb, id)).toEqual([]);
  expect([C, DONE, CLAUDE].map((id) => sb.file(`sessions/${id}.json`).json<any>().lastEvent)).toEqual(["working", "done", "working"]);
  expect(lines(sb).filter((l) => l.result !== "ok")).toEqual([]); // no drift: tools but no question in the live chat
});

spec("BS-NEW-2923", "a phone approval (purple) wins: no hand is raised over a .hold, and a raised hand is not cleared under one", { env: quiet }, async (sb) => {
  cursorRow(sb);
  sb.write(`sessions/${C}.hold`, { blob: "x", at: Date.now(), pid: sb.livePid() });
  put(sb, [[key(C, "1"), ask("completed", "pending")]]);
  const before = sb.file(`sessions/${C}.json`).text;
  await sb.helper.sweepOnce({ env: quiet });
  expect(await attention(sb)).toEqual([]);
  expect(sb.file(`sessions/${C}.json`).text).toBe(before);

  // Raised earlier, then a hold began; the question closes meanwhile: the hold's card is left alone.
  cursorRow(sb, C, { lastEvent: "needsAttention", prio: 1, cursorQuestion: true });
  put(sb, [[key(C, "1"), ask("completed", "submitted")]]);
  const raised = sb.file(`sessions/${C}.json`).text;
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file(`sessions/${C}.json`).text).toBe(raised);
  expect(lines(sb).filter((l) => l.result === "raised" || l.result === "cleared")).toEqual([]);
});

spec("BS-NEW-2924", "no database, a corrupt one or a locked read is silent: no hand, the helper carries on, one unavailable line", { env: quiet }, async (sb) => {
  cursorRow(sb);
  let r = await sb.helper.sweepOnce({ env: quiet });
  expect(r.exitCode).toBe(0);
  expect(lines(sb)).toEqual([expect.objectContaining({ result: "unavailable", why: "missing" })]);
  mkdirSync(dirname(vscdb(sb)), { recursive: true });
  writeFileSync(vscdb(sb), "this is not a database, just garbage bytes ".repeat(200));
  r = await sb.helper.sweepOnce({ env: quiet });
  expect(r.exitCode).toBe(0);
  expect(lines(sb).at(-1)).toMatchObject({ result: "unavailable", why: "unreadable" });
  expect(await attention(sb)).toEqual([]);
  expect(sb.file(`sessions/${C}.json`).json()).toMatchObject({ lastEvent: "working", prio: 0 });
});

spec("BS-NEW-2925", "polling never writes Cursor's database: byte-for-byte unchanged, no -wal/-shm/-journal created", { env: quiet }, async (sb) => {
  cursorRow(sb);
  put(sb, [[key(C, "1"), ask("pending")], [key(C, "2"), shellCall]]);
  const path = vscdb(sb);
  const bytes = readFileSync(path);
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });
  expect((await attention(sb)).length).toBe(1); // it really read it
  expect(readFileSync(path).equals(bytes)).toBe(true);
  for (const suffix of ["-wal", "-shm", "-journal"]) expect([suffix, existsSync(path + suffix)]).toEqual([suffix, false]);
  await sb.run("status-cmd", { args: ["cursor"] });
  expect(readFileSync(path).equals(bytes)).toBe(true);
});

spec("BS-NEW-2926", "drift (an unknown status, missing fields, a renamed table): one drift line with Cursor's version, the status text, and no hand — a raised one comes down", { env: quiet }, async (sb) => {
  installCursor(sb);
  const cases: [string, () => void, string][] = [
    ["status", () => put(sb, [[key(C, "1"), ask("completed", "awaiting-answer")]]), "status"],
    ["fields", () => put(sb, [[key(C, "2"), JSON.stringify({ _v: 4, toolV2: { name: "ask_question", state: "pending" } })]]), "fields"],
    ["table", () => db(sb, [[key(C, "3"), ask("pending")]], { table: "cursorDiskKV2" }), "no-table"],
  ];
  for (const [what, make, why] of cases) {
    rmSync(vscdb(sb), { force: true });
    cursorRow(sb, C, { lastEvent: "needsAttention", prio: 1, cursorQuestion: true }); // raised before the update
    make();
    const lineCount = lines(sb).length;
    await sb.helper.sweepOnce({ env: quiet });
    const fresh = lines(sb).slice(lineCount);
    expect([what, fresh.filter((l) => l.result === "drift")]).toEqual([what, [expect.objectContaining({ event: "cursor-questions", why })]]);
    expect(fresh.find((l) => l.result === "drift")!.cursorVersion).toMatch(/^(unknown|[0-9][0-9A-Za-z.-]*)$/);
    expect([what, fresh.some((l) => l.result === "raised")]).toEqual([what, false]);
    expect([what, sb.file(`sessions/${C}.json`).json<any>().lastEvent]).toEqual([what, "working"]);
    expect(await questionsRow(sb)).toMatch(/Questions\s+Cursor changed how it stores questions \(Cursor (unknown version|[0-9][0-9A-Za-z.-]*)\) — the yellow hand is off until Nomo updates$/);
  }
  expect(await attention(sb)).toEqual([]);
});

spec("BS-NEW-2927", "status cursor says whether question detection works: watching, or why not", { env: quiet }, async (sb) => {
  installCursor(sb);
  expect(await questionsRow(sb)).toMatch(/Questions\s+unavailable \(Cursor's app data not found\)$/);
  put(sb, [[key(C, "1"), ask("completed", "submitted")]]);
  cursorRow(sb);
  expect(await questionsRow(sb)).toMatch(/Questions\s+watching — your phone shows a hand while Cursor asks; answer on your computer$/);
  writeFileSync(vscdb(sb), "garbage ".repeat(500));
  expect(await questionsRow(sb)).toMatch(/Questions\s+unavailable \(can't read Cursor's storage\)$/);
});

spec("BS-NEW-2928", "an async question (the agent keeps working) raises no hand; the same question blocking does", { env: quiet }, async (sb) => {
  cursorRow(sb);
  put(sb, [[key(C, "1"), ask("completed", "pending", {}, { runAsync: true })]]);
  await sb.helper.sweepOnce({ env: quiet });
  expect(await attention(sb)).toEqual([]);
  expect(lines(sb).filter((l) => l.result === "raised")).toEqual([]);
  expect(sb.file(`sessions/${C}.json`).json()).toMatchObject({ lastEvent: "working", prio: 0 });
  put(sb, [[key(C, "1"), ask("completed", "pending", {}, { runAsync: false })]]);
  await sb.helper.sweepOnce({ env: quiet });
  expect((await attention(sb)).map((f) => f.blob.detail)).toEqual([ASKING]);
});
