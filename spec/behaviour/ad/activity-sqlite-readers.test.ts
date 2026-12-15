// AD: Activity — SQLite readers (OpenCode, Devin, Antigravity), seen through the uploaded summary.
// Fixtures are real SQLite files under the sandbox HOME; Antigravity's blobs are hand-encoded protobuf.
import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, utimesSync } from "node:fs";
import { dirname, join } from "node:path";
import { anHourAgo, spec, type Sandbox } from "../../harness";

const T = anHourAgo() / 1000; // epoch seconds: inside the hot window, and T + a few s stays in one day and hour

/** A real SQLite file at `path` (dirs created), built by `fill`. */
function sqlite(path: string, fill: (db: Database) => void): string {
  mkdirSync(dirname(path), { recursive: true });
  const db = new Database(path);
  try { fill(db); } finally { db.close(); }
  return path;
}

/** `reset`, then the uploaded summary's day row for `agent` (the summary's days, for comparisons). */
async function summaryRow(sb: Sandbox, agent: string): Promise<{ row: any; days: any[] }> {
  const r = await sb.run("reset");
  expect(r.stdout).toContain("Sent your activity summary (heatmap and streak) to your phone.");
  const { days } = await sb.phone.open(sb.relay.find("POST /v1/cc/full").at(-1)!.json.blob);
  return { row: days.find((d: { a: string }) => d.a === agent), days };
}

spec("BS-AD-42", "OpenCode: a message in both tables counts once, a child session's prompt is no turn, tokens map i/o/cw/cr/r", { entries: ["reset"] }, async (sb) => {
  sqlite(sb.path("~/.local/share/opencode/opencode.db"), (db) => {
    db.exec(`create table session (id text primary key, parent_id text);
      create table session_v2 (id text primary key, parent_id text);
      create table message (id text primary key, session_id text, time_created integer, data text);
      create table session_message (id text primary key, session_id text, time_created integer, type text, data text)`);
    for (const t of ["session", "session_v2"]) {
      db.run(`insert into ${t} values ('ses_p', null)`);
      db.run(`insert into ${t} values ('ses_c', 'ses_p')`); // a subagent's child session
    }
    const ms = T * 1000;
    const tokens = (input: number, output: number, reasoning: number, read: number, write: number) => ({ input, output, reasoning, cache: { read, write } });
    const legacy = (id: string, sid: string, data: object) => db.run("insert into message values (?, ?, ?, ?)", [id, sid, ms, JSON.stringify(data)]);
    const v2 = (id: string, sid: string, type: string, data: object) => db.run("insert into session_message values (?, ?, ?, ?, ?)", [id, sid, ms, type, JSON.stringify(data)]);
    legacy("msg_u", "ses_p", { role: "user" });
    legacy("msg_a", "ses_p", { role: "assistant", modelID: "claude-x", time: { completed: ms }, tokens: tokens(10, 20, 5, 30, 40) });
    v2("msg_a", "ses_p", "assistant", { model: { id: "claude-x" }, time: { completed: ms }, tokens: tokens(10, 20, 5, 30, 40) }); // same id, newer table
    v2("msg_cu", "ses_c", "user", {});
    v2("msg_ca", "ses_c", "assistant", { model: { id: "claude-x" }, time: { completed: ms }, tokens: tokens(1, 2, 0, 3, 4) });
    v2("msg_pending", "ses_p", "assistant", { model: { id: "claude-x" }, time: {}, tokens: tokens(999, 999, 0, 0, 0) }); // not completed
  });

  const { row } = await summaryRow(sb, "opencode");
  expect(row).toMatchObject({ s: 1, t: 1, u: [{ m: "claude-x", i: 11, o: 22, cw: 44, cr: 33, r: 5 }] });
});

spec("BS-AD-43", "Devin: WAL db with no -shm in a read-only dir, one token event per request_id, hidden sessions skipped, generation_model wins", { entries: ["reset"] }, async (sb) => {
  // Written while the "app" holds it open (rows only in -wal), then copied without -shm, like Devin leaves it.
  const src = join(mkdtempSync(join(sb.root, "tmp", "devin-")), "s.db");
  const w = new Database(src);
  w.exec("pragma journal_mode=wal; pragma wal_autocheckpoint=0");
  w.exec(`create table sessions (id text primary key, working_directory text not null, model text not null, title text, hidden integer not null default 0);
    create table message_nodes (row_id integer primary key autoincrement, session_id text not null, node_id integer not null, chat_message text not null, created_at integer not null);
    pragma wal_checkpoint(truncate)`);
  let node = 0;
  const msg = (sid: string, chat: object) => w.run("insert into message_nodes (session_id, node_id, chat_message, created_at) values (?, ?, ?, ?)", [sid, ++node, JSON.stringify(chat), T]);
  const iso = new Date(T * 1000).toISOString();
  const user = (mid: string, input: boolean) => ({ role: "user", message_id: mid, content: "secret", metadata: { is_user_input: input ? true : null } });
  const asst = (req: string, i: number, o: number, cr: number, gm?: string) => ({
    role: "assistant", content: "secret",
    metadata: { request_id: req, started_generation_at: iso, ...(gm ? { generation_model: gm } : {}), metrics: { input_tokens: i, output_tokens: o, cache_read_tokens: cr, cache_creation_tokens: null } },
  });
  w.run("insert into sessions (id, working_directory, model) values ('brave-otter', '/w', 'adaptive')");
  w.run("insert into sessions (id, working_directory, model, hidden) values ('hidden-one', '/w', 'swe-2', 1)");
  msg("brave-otter", user("u1", true));
  msg("brave-otter", asst("r1", 100, 10, 1000, "gpt-5-3-codex"));
  msg("brave-otter", asst("r1", 100, 10, 1000, "gpt-5-3-codex")); // a retry sibling, same request_id
  msg("brave-otter", user("sys", false)); // not a user input
  msg("brave-otter", asst("r2", 50, 5, 0)); // no generation_model, session model "adaptive" → unknown
  msg("brave-otter", { role: "assistant", metadata: { request_id: "pending" } }); // no metrics yet
  msg("hidden-one", user("u9", true));
  msg("hidden-one", asst("r9", 999, 999, 999, "gpt-5-3-codex"));
  const dir = sb.path("~/.local/share/devin/cli");
  mkdirSync(dir, { recursive: true });
  copyFileSync(src, join(dir, "sessions.db"));
  copyFileSync(`${src}-wal`, join(dir, "sessions.db-wal"));
  w.close();

  chmodSync(dir, 0o555);
  let first, second;
  try {
    first = await summaryRow(sb, "devin");
    second = await summaryRow(sb, "devin");
  } finally {
    chmodSync(dir, 0o755);
  }
  expect(first.row).toMatchObject({
    s: 1, t: 1, u: [{ m: "gpt-5-3-codex", i: 100, o: 10, cw: 0, cr: 1000 }, { m: "unknown", i: 50, o: 5, cw: 0, cr: 0 }],
  });
  expect(second.days).toEqual(first.days); // the second reset adds nothing
});

// ── Antigravity protobuf ────────────────────────────────────────────────────────────────────────
const varint = (n: number): number[] => { const out: number[] = []; for (; n >= 128; n = Math.floor(n / 128)) out.push((n % 128) | 128); out.push(n); return out; };
/** One protobuf field: a number is a varint (wire 0), bytes are length-delimited (wire 2). */
const field = (n: number, v: number | Uint8Array): number[] =>
  typeof v === "number" ? [...varint(n * 8), ...varint(v)] : [...varint(n * 8 + 2), ...varint(v.length), ...v];
const pb = (...fields: number[][]) => Uint8Array.from(fields.flat());
const timestamp = (s: number) => pb(field(1, s), field(2, 500_000_000));
const text = (s: string) => new TextEncoder().encode(s);
/** gen_metadata.data: root 1 = chat_model { 4 usage, 9.4 created_at, 21 label }. */
const generation = (usage: Uint8Array) => pb(field(1, pb(field(4, usage), field(9, pb(field(4, timestamp(T + 2)))), field(21, text("Gemini 3.8 Flash (High)")))));

spec("BS-AD-44", "Antigravity: the same conversation in two roots counts once, an unchanged db is not re-read, a non-SQLite .db breaks nothing", { entries: ["reset"] }, async (sb) => {
  const uuid = "6f9619ff-8b86-4011-b42d-00c04fc964ff";
  const conversation = (app: string) => sqlite(sb.path(`~/.gemini/${app}/conversations/${uuid}.db`), (db) => {
    db.exec("create table steps (idx integer, step_type integer, metadata blob); create table trajectory_metadata_blob (data blob); create table gen_metadata (idx integer, data blob)");
    db.run("insert into steps values (0, 14, ?)", [pb(field(1, timestamp(T)))]); // USER_INPUT → a turn
    // usage: 1 model enum, 2 input, 3 output total (incl. thinking), 4 cache write, 5 cache read, 9 thinking
    db.run("insert into gen_metadata values (0, ?)", [generation(pb(field(1, 1318), field(2, 100), field(3, 30), field(4, 7), field(5, 11), field(9, 10)))]);
  });
  const app = conversation("antigravity");
  conversation("antigravity-cli");
  sb.write(`~/.gemini/antigravity-ide/conversations/0a0a0a0a-0000-4000-8000-000000000000.db`, "not a sqlite file");
  const pinned = T; // a whole-second mtime the case can restore exactly
  utimesSync(app, pinned, pinned);

  const first = await summaryRow(sb, "antigravity");
  expect(first.row).toMatchObject({ s: 1, t: 1, u: [{ m: "gemini-3.8-flash-high", i: 100, o: 20, cw: 7, cr: 11, r: 10 }] });

  // A new generation lands without changing the file's size or mtime: the fingerprint says unchanged, so
  // the db is not opened again and the new tokens are not seen…
  const db = new Database(app);
  db.run("insert into gen_metadata values (1, ?)", [generation(pb(field(2, 1000)))]);
  db.close();
  utimesSync(app, pinned, pinned);
  expect((await summaryRow(sb, "antigravity")).days).toEqual(first.days);

  // …until the fingerprint moves.
  utimesSync(app, pinned + 60, pinned + 60);
  expect((await summaryRow(sb, "antigravity")).row.u).toEqual([{ m: "gemini-3.8-flash-high", i: 1100, o: 20, cw: 7, cr: 11, r: 10 }]);
});
