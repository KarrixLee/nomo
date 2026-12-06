// AD: Agent-database title and state lookups (system sqlite3): Cursor's state.vscdb, Antigravity's
// conversation_summaries.db, Devin's sessions.db. Fixtures are real SQLite files under the sandbox HOME.
import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { spec, type Sandbox } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

/** A real SQLite file at `path` (dirs created), built by `fill`. */
function sqlite(path: string, fill: (db: Database) => void): string {
  mkdirSync(dirname(path), { recursive: true });
  const db = new Database(path);
  try { fill(db); } finally { db.close(); }
  return path;
}

/** The sealed blob of every event POST for `sessionId`, opened, in order. */
async function blobs(sb: Sandbox, sessionId: string): Promise<Record<string, any>[]> {
  return Promise.all(sb.relay.events().filter((e) => e.sessionId === sessionId).map((e) => sb.phone.open(e.blob)));
}

spec("BS-AD-30", "Cursor's own chat name comes from state.vscdb read-only: on the stop, by title repair, never by a spliced id", { env: { NOMO_OUTBOX: "0", CURSOR_VERSION: "1" } }, async (sb) => {
  const vscdb = process.platform === "darwin" // the platform's Cursor state DB under the sandbox HOME
    ? sb.path("~/Library/Application Support/Cursor/User/globalStorage/state.vscdb")
    : sb.path("~/.config/Cursor/User/globalStorage/state.vscdb"); // XDG_CONFIG_HOME = $HOME/.config in the sandbox
  sb.write("~/.sqliterc", ".headers on\n.mode box\n"); // must never reach the title (-init <null device>)
  const cursor = (event: string, id: string, extra: object = {}) =>
    sb.run("cursor-status", { stdin: { hook_event_name: event, conversation_id: id, generation_id: `g-${id}`, workspace_roots: ["/tmp/p"], ...extra } });

  // No database: the stop keeps the prompt title, and the lookup creates nothing.
  await cursor("beforeSubmitPrompt", "c0", { prompt: "fix the retry" });
  await cursor("stop", "c0", { status: "completed" });
  expect((await blobs(sb, "c0")).map((b) => b.title)).toEqual(["fix the retry", "fix the retry"]);
  expect(sb.file(vscdb).exists).toBe(false);
  expect(sb.file(dirname(vscdb)).exists).toBe(false);

  sqlite(vscdb, (db) => {
    db.exec("create table cursorDiskKV (key text unique on conflict replace, value blob)");
    for (const id of ["c1", "c2", "c3"]) db.run("insert into cursorDiskKV values (?, ?)", [`composerData:${id}`, JSON.stringify({ name: "Flaky retry test fix", text: "secret" })]);
  });
  const bytes = readFileSync(vscdb);

  // The hook: the prompt frame never looks the name up, the stop frame carries it.
  await cursor("beforeSubmitPrompt", "c1", { prompt: "fix the retry" });
  await cursor("stop", "c1", { status: "completed" });
  const c1 = await blobs(sb, "c1");
  expect(c1.map((b) => [b.status, b.title])).toEqual([["working", "fix the retry"], ["done", "Flaky retry test fix"]]);
  expect(JSON.stringify(c1)).not.toContain("secret");

  // Title repair: a done row inside the 120 s window gets the name; an older one is not looked up; an id
  // that is not SQL-safe never reaches the query (spliced, `' or '1'='1` would match every row).
  const done = (ts: number) => ({ agent: "cursor", lastEvent: "done", op: "done", sentDone: true, ts, title: "fix the retry" });
  sb.record("c2", done(Date.now() - 5_000));
  sb.record("c3", done(Date.now() - 180_000));
  sb.record("x' or '1'='1", done(Date.now() - 5_000));
  const before = sb.relay.events().length;
  await sb.helper.sweepOnce({ env: quiet });

  const repaired = sb.relay.events().slice(before);
  expect(repaired.map((e) => e.sessionId)).toEqual(["c2"]);
  expect(await sb.phone.open(repaired[0].blob)).toMatchObject({ status: "done", title: "Flaky retry test fix", agent: "cursor" });
  expect(sb.file("sessions/c2.json").json().title).toBe("Flaky retry test fix");
  expect(sb.file("sessions/x' or '1'='1.json").json().title).toBe("fix the retry"); // kept, never looked up
  expect(readFileSync(vscdb)).toEqual(bytes); // read-only
});

spec("BS-AD-31", "Antigravity's title and IDLE status are read from a WAL-only summaries DB with no -shm, without writing it", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const id = "0f1e2d3c-4b5a-4968-8776-655443322110";
  const dir = sb.path("~/.gemini/antigravity-cli");
  const db = join(dir, "conversation_summaries.db");
  const idleAt = new Date(Date.now() + 5_000).toISOString().replace("T", " ").replace("Z", "+00:00");

  // The writer holds the DB open: the row lives only in -wal. Copy db + wal (never a -shm), as Antigravity
  // leaves its CLI database between sessions.
  const src = join(mkdtempSync(join(sb.root, "tmp", "agy-")), "s.db");
  const w = new Database(src);
  w.exec("pragma journal_mode=wal; pragma wal_autocheckpoint=0");
  w.exec("create table conversation_summaries (conversation_id text primary key, title text not null default '', status text not null default '', last_modified_time datetime not null)");
  w.exec("pragma wal_checkpoint(truncate)");
  w.run("insert into conversation_summaries values (?, ?, ?, ?)", [id, "Sum  the parts", "CASCADE_RUN_STATUS_IDLE", idleAt]);
  mkdirSync(dir, { recursive: true });
  copyFileSync(src, db);
  copyFileSync(`${src}-wal`, `${db}-wal`);
  w.close();
  const snapshot = () => [readFileSync(db), readFileSync(`${db}-wal`)];
  const before = snapshot();

  const transcriptPath = join(dir, "brain", id, ".system_generated", "logs", "transcript_full.jsonl");
  // Like the live app's DB: a plain read-only open cannot build a -shm here, so the private copy is read.
  chmodSync(dir, 0o555);
  try {
    await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: { conversationId: id, transcriptPath, workspacePaths: ["/tmp/p"] } });
    // The helper's settle: hook-quiet past the 10 s grace (a clock 15 s ahead), the DB says IDLE → done.
    await sb.helper.sweepOnce({ env: { ...quiet, NOMO_TEST_NOW_MS: String(Date.now() + 15_000) } });
  } finally {
    chmodSync(dir, 0o755);
  }

  const [start, settled, ...more] = sb.relay.events();
  expect(more).toEqual([]);
  expect(start).toMatchObject({ sessionId: id, op: "start" });
  expect(await sb.phone.open(start.blob)).toMatchObject({ status: "working", title: "Sum the parts", agent: "antigravity" });
  expect(settled).toMatchObject({ sessionId: id, op: "done" });
  expect(await sb.phone.open(settled.blob)).toMatchObject({ status: "done", title: "Sum the parts" });
  expect(snapshot()).toEqual(before);
  expect(sb.file(`${db}-shm`).exists).toBe(false);
});

/** Devin's sessions.db with the columns the adapter reads. */
function devinDb(sb: Sandbox, fill: (db: Database) => void): string {
  return sqlite(sb.path("~/.local/share/devin/cli/sessions.db"), (db) => {
    db.exec(`create table sessions (id text primary key, working_directory text, model text, title text, main_chain_id integer, hidden integer not null default 0);
      create table message_nodes (row_id integer primary key autoincrement, session_id text not null, node_id integer not null, chat_message text not null, created_at integer not null)`);
    fill(db);
  });
}

spec("BS-AD-32", "Devin's sessions.db gives the model; its 77-char `...` placeholder is never a title, a real title is", { env: { NOMO_OUTBOX: "0", DEVIN_PROJECT_DIR: "/tmp/w" } }, async (sb) => {
  devinDb(sb, (db) => {
    db.run("insert into sessions (id, working_directory, model, title) values (?, '/tmp/w', ?, ?)", ["brave-otter", "swe-2", "Create hello.txt fi..."]);
    db.run("insert into sessions (id, working_directory, model, title) values (?, '/tmp/w', ?, ?)", ["calm-fox", "swe-2", "Create  hello.txt file"]);
  });
  for (const id of ["brave-otter", "calm-fox"]) {
    await sb.run("devin-status", { stdin: { hook_event_name: "UserPromptSubmit", session_id: id, prompt: "make a hello file" } });
    await sb.run("devin-status", { stdin: { hook_event_name: "Stop", session_id: id } });
  }

  const otter = await blobs(sb, "brave-otter");
  expect(otter.map((b) => b.title)).toEqual(["make a hello file", "make a hello file"]);
  expect(otter[0]).not.toHaveProperty("model"); // the prompt frame reads no database
  expect(otter[1]).toMatchObject({ status: "done", model: "swe-2", agent: "devin" });
  const fox = await blobs(sb, "calm-fox");
  expect(fox[1]).toMatchObject({ status: "done", title: "Create hello.txt file", model: "swe-2" });
});

spec("BS-AD-33", "a tool rejected at Devin's own prompt (main-chain head, interactive) ends the turn: one done; feedback or hook blocks do not", async (sb) => {
  const now = Date.now();
  for (const id of ["brave-otter", "calm-fox", "dry-elk"]) sb.record(id, { agent: "devin", lastEvent: "working", op: "update", ts: now - 10_000, title: "T" });
  for (const id of ["brave-otter", "calm-fox", "dry-elk"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  const rejected = (content: string, interactive: boolean) => JSON.stringify({
    role: "tool", content, metadata: { extensions: { "chisel/tool_failure": { reason: { Rejected: { interactive } } } } },
  });
  devinDb(sb, (db) => {
    const at = Math.floor((now - 6_000) / 1000); // after the row's last event, settled past 3 s
    const head = (id: string, chat: string) => {
      db.run("insert into sessions (id, working_directory, model, main_chain_id) values (?, '/tmp/w', 'swe-2', 7)", [id]);
      db.run("insert into message_nodes (session_id, node_id, chat_message, created_at) values (?, 7, ?, ?)", [id, chat, at]);
    };
    head("brave-otter", rejected("Tool execution was rejected by the user", true));
    head("calm-fox", rejected("Tool execution was rejected by the user: use a test file", true));
    head("dry-elk", rejected("Tool execution was rejected by the user", false));
  });
  await sb.helper.sweepOnce({ env: quiet });

  const events = sb.relay.events();
  expect(events.map((e) => `${e.sessionId}/${e.op}`)).toEqual(["brave-otter/done"]);
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "done", title: "T", agent: "devin" });
  expect(sb.file("sessions/brave-otter.json").json()).toMatchObject({ lastEvent: "done", op: "done" });
  expect(sb.file("sessions/calm-fox.json").json()).toMatchObject({ lastEvent: "working" });
});
