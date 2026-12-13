// AD (ledger GAP fill): the activity summary — upload gates, machine id, the helper's loop, the Codex
// cursor and fork skip, OpenCode's legacy table, Claude roots, Antigravity and Devin readers. Everything
// is seen through the summary uploaded to /v1/cc/full (opened with the phone's key) and the state files.
import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { appendFileSync, chmodSync, copyFileSync, mkdirSync, readdirSync, rmSync, symlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import { anHourAgo, crypto, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const DAY = 86_400_000;
const SENT = "Sent your activity summary (heatmap and streak) to your phone.";
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const T0 = anHourAgo();
const at = (s: number) => new Date(T0 + s * 1000).toISOString();
const ymd = (ms: number) => new Date(ms).toISOString().slice(0, 10); // the sandbox runs in UTC

/** The summary of the last /v1/cc/full, opened. */
async function lastSummary(sb: Sandbox): Promise<any> {
  return sb.phone.open(sb.relay.find("POST /v1/cc/full").at(-1)!.json.blob);
}
/** `reset` (a forced upload), then the summary it sent. */
async function reset(sb: Sandbox, env?: Record<string, string>): Promise<any> {
  const r = await sb.run("reset", { env });
  expect(r.stdout).toContain(SENT);
  return lastSummary(sb);
}
const rowOf = (summary: any, agent: string, d?: string) => summary.days.find((x: any) => x.a === agent && (d === undefined || x.d === d));
const prompt = (uuid: string, timestamp = at(0)) =>
  JSON.stringify({ type: "user", userType: "external", sessionId: "s", uuid, timestamp, message: { role: "user", content: "Do it" } }) + "\n";

/** A real SQLite file at `path` (dirs created), built by `fill`. */
function sqlite(path: string, fill: (db: Database) => void): string {
  mkdirSync(dirname(path), { recursive: true });
  const db = new Database(path);
  try { fill(db); } finally { db.close(); }
  return path;
}

// ── Upload gates, machine id, the helper's loop ──────────────────────────────────────────────────

/** One day row as activity-days.json stores it, and the hash of the summary it makes (BS-AD-38). */
const row = { d: ymd(Date.now() - DAY), a: "claude", s: 1, t: 1, b: Buffer.alloc(36).toString("base64"), u: { "claude-test-1": { i: 1, o: 2, cw: 0, cr: 0 } } };
const rowHash = createHash("sha1").update(JSON.stringify([{ ...row, u: [{ m: "claude-test-1", i: 1, o: 2, cw: 0, cr: 0 }] }])).digest("hex");
const state = (fields: Record<string, unknown>) => ({ v: 1, lastUpload: 0, lastHash: "", lastPairing: TEST_PAIRING.pairingId, lastVersion: PLUGIN_VERSION, tz: "UTC", days: [row], ...fields });

spec("BS-AD-67", "the helper's upload gates: changed rows wait 6 h, a new plugin version skips that wait once, a version alone re-sends nothing, free mode does not stop it", { timeoutMs: 60_000 }, async (sb) => {
  // Activity only; its hourly kick becomes 36 s (never reached here).
  const env = { NOMO_NO_SERVICES: "lan,bridge,presence", NOMO_TIME_SCALE: "0.01" };
  const uploads = () => sb.relay.find("POST /v1/cc/full");
  /** One helper start on `days`: its first cycle writes the cursor after the upload decision (and POST). */
  const cycle = async (days: Record<string, unknown>) => {
    sb.write("activity-days.json", days);
    rmSync(sb.path("activity-cursor.json"), { force: true });
    const before = uploads().length;
    await sb.helper.start({ env });
    await sb.waitFor(() => sb.file("activity-cursor.json").exists, { what: "the first activity cycle" });
    await sb.helper.stop();
    return uploads().length - before;
  };
  const hourAgo = Date.now() - 3_600_000;

  // Changed rows (lastHash differs), same pairing and version, last upload an hour ago: throttled.
  expect(await cycle(state({ lastUpload: hourAgo, lastHash: "stale" }))).toBe(0);

  // The same rows 7 h after the last upload go out, and a fresh free-mode marker (which silences
  // /v1/cc/event) does not stop the activity upload.
  sb.write("free-mode", String(Date.now()));
  expect(await cycle(state({ lastUpload: Date.now() - 7 * 3_600_000, lastHash: "stale" }))).toBe(1);
  const summary = await lastSummary(sb);
  expect(Object.keys(summary)).toEqual(["v", "gen", "tz", "days", "mid"]);
  expect(Object.keys(summary.days[0])).toEqual(["d", "a", "s", "t", "b", "u"]);
  expect(sb.file("activity-days.json").json()).toMatchObject({ lastHash: rowHash, lastVersion: PLUGIN_VERSION });
  rmSync(sb.path("free-mode"));

  // The last upload was made by an older plugin: changed rows skip the 6 h wait once…
  expect(await cycle(state({ lastUpload: hourAgo, lastHash: "stale", lastVersion: "2.4.1" }))).toBe(1);
  // …and the state that upload saved gates the next change again.
  const saved = sb.file("activity-days.json").json<Record<string, unknown>>();
  expect(saved).toMatchObject({ lastVersion: PLUGIN_VERSION });
  expect(await cycle({ ...saved, lastHash: "changed-again" })).toBe(0);

  // A version change alone, rows unchanged since the last upload: nothing is re-sent.
  expect(await cycle(state({ lastUpload: hourAgo, lastHash: rowHash, lastVersion: "2.4.1" }))).toBe(0);

  // A state file from before lastVersion existed: its first changed cycle uploads inside the 6 h.
  const { lastVersion: _, ...old } = state({ lastUpload: hourAgo, lastHash: "stale" });
  expect(await cycle(old)).toBe(1);
});

spec("BS-AD-68", "machine-id is a v4 UUID kept across runs and pairings, sealed last as mid, and regenerated when deleted or garbage", { entries: ["reset"] }, async (sb) => {
  sb.write("~/.claude/projects/p/s.jsonl", prompt("u1"));
  const mid = async () => {
    const summary = await reset(sb);
    expect(Object.keys(summary).at(-1)).toBe("mid");
    expect(summary.mid).toMatch(UUID_V4);
    expect(sb.file("machine-id").text.trim()).toBe(summary.mid);
    return summary.mid as string;
  };

  const first = await mid();
  expect(await mid()).toBe(first);

  // Another pairing gets the same machine id.
  const pairingId = "fedcba9876543210fedcba9876543210";
  await sb.relay.addPairing(pairingId, TEST_PAIRING.pcSecret);
  sb.write("config.json", { ...sb.pairing, pairingId });
  expect(await mid()).toBe(first);
  expect(sb.relay.find("POST /v1/cc/full").at(-1)!.headers["x-cc-pairing"]).toBe(pairingId);

  rmSync(sb.path("machine-id"));
  const second = await mid();
  expect(second).not.toBe(first);

  sb.write("machine-id", "not-a-uuid");
  const third = await mid();
  expect(third).not.toBe(second);
});

spec("BS-AD-69", "a first pairing under a running helper scans history at once; that run failing is not retried every minute", { paired: false }, async (sb) => {
  // A pairing in progress (QR on screen) keeps the unpaired helper looping.
  const pending = { pairingId: "fedcba9876543210fedcba9876543210", pcSecret: "pending-secret-0000000000000000" };
  await sb.relay.addPairing(pending.pairingId, pending.pcSecret, "pending");
  sb.write("config.json", { url: sb.relay.url, ...pending, qrSecretB64: crypto.b64url(crypto.randomBytes(16)), createdAt: Date.now() });
  // Activity only: the re-pair tick every 0.6 s, the hourly kick at 36 s (never reached here).
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,presence", NOMO_TIME_SCALE: "0.01", NOMO_POLL_MS: "200" } });
  await sb.waitFor(() => sb.relay.find("GET /v1/cc/pair/status").length >= 1, { what: "the unpaired loop" });
  sb.write("~/.claude/projects/p/s.jsonl", prompt("u1"));
  sb.relay.on("POST /v1/cc/full", { status: 500, json: { error: "boom" } });
  sb.write("config.json", sb.pairing); // the pairing completes

  const first = await sb.relay.waitFor("POST /v1/cc/full", { timeoutMs: 10_000 });
  // Scanned: the history written while unpaired is in it.
  expect(rowOf(await sb.phone.open(first.json.blob), "claude")).toMatchObject({ d: ymd(Date.parse(at(0))), t: 1 });
  await Bun.sleep(3_000); // five ticks
  expect(sb.relay.find("POST /v1/cc/full")).toHaveLength(1);
  await sb.helper.stop();
});

// ── Codex rollouts: the cursor's carried state and the fork skip ─────────────────────────────────

/** A token_count event: this turn's usage and the thread's cumulative total. */
const tokens = (s: number, total: number, last: Record<string, number>) =>
  ({ timestamp: at(s), type: "event_msg", payload: { type: "token_count", info: { total_token_usage: { total_tokens: total }, last_token_usage: last } } });

spec("BS-AD-70", "a Codex rollout's model and dedupe state carry across incremental reads through activity-cursor.json", { entries: ["reset"] }, async (sb) => {
  const usage = { input_tokens: 100, cached_input_tokens: 60, output_tokens: 20, reasoning_output_tokens: 5 };
  const path = sb.codexRollout("01a1a296-89bc-7640-a7a1-2e55d66cf5ac", [
    { timestamp: at(0), type: "session_meta", payload: { id: "x", source: "cli" } },
    { timestamp: at(0), type: "turn_context", payload: { model: "gpt-x" } },
    { timestamp: at(1), type: "event_msg", payload: { type: "task_started", turn_id: "t1" } },
    tokens(5, 120, usage), tokens(5, 120, usage),
  ]);
  expect(rowOf(await reset(sb), "codex")).toMatchObject({ s: 1, t: 1, u: [{ m: "gpt-x", i: 40, o: 15, cw: 0, cr: 60, r: 5 }] });

  // The second read starts past the turn_context line: the model comes from the cursor's carried state.
  appendFileSync(path, JSON.stringify(tokens(6, 240, usage)) + "\n");
  expect(rowOf(await reset(sb), "codex")).toMatchObject({ s: 1, t: 1, u: [{ m: "gpt-x", i: 80, o: 30, cw: 0, cr: 120, r: 10 }] });
});

spec("BS-AD-71", "a fork still skipping its copied head when a read stops keeps skipping on the next read, until its first own event", { entries: ["reset"] }, async (sb) => {
  const PARENT = "019f4e85-379f-7c32-953e-cf224a2065f1";
  const tc = (total: number, input: number) => tokens(5, total, { input_tokens: input, cached_input_tokens: 0, output_tokens: 0 });
  const meta = (fork?: string) => ({ timestamp: at(0), type: "session_meta", payload: { id: "x", ...(fork ? { forked_from_id: fork } : {}), source: "cli" } });
  const input = (summary: any) => rowOf(summary, "codex").u.reduce((n: number, m: { i: number }) => n + m.i, 0);
  sb.codexRollout(PARENT, [meta(), tc(100, 100), tc(300, 200), tc(600, 300)]);
  const child = sb.codexRollout("019f559d-0489-7371-999a-153d65f140aa", [meta(PARENT), tc(100, 100)]);

  expect(input(await reset(sb))).toBe(600); // the parent only: the fork's line is a copy of the parent's

  // Resumed mid-head: parent copies and a zero-usage event are still skipped; the first own event ends it.
  appendFileSync(child, [tc(300, 200), tc(300, 0), tc(600, 300), tc(650, 50), tc(700, 50)].map((l) => JSON.stringify(l) + "\n").join(""));
  expect(input(await reset(sb))).toBe(700);
});

// ── OpenCode, Claude roots ───────────────────────────────────────────────────────────────────────

spec("BS-AD-72", "an opencode.db with only the legacy message table still counts", { entries: ["reset"] }, async (sb) => {
  sqlite(sb.path("~/.local/share/opencode/opencode.db"), (db) => {
    db.exec("create table session (id text, parent_id text); create table message (id text, session_id text, time_created integer, data text)");
    db.run("insert into message values ('u', 's1', ?, ?)", [Date.now() - 3_600_000, JSON.stringify({ role: "user" })]);
  });
  expect(rowOf(await reset(sb), "opencode")).toMatchObject({ s: 1, t: 1 });
});

spec("BS-AD-73", "CLAUDE_CONFIG_DIR entries are scanned (spaces and a trailing / trimmed, missing ones skipped); a file reached through two roots is read once", { entries: ["reset"] }, async (sb) => {
  sb.write("~/.claude/projects/p/a.jsonl", prompt("u1"));
  sb.write("~/acct2/projects/q/b.jsonl", prompt("u2"));
  symlinkSync(sb.path("~/.claude"), sb.path("~/alias")); // the same projects through a second root
  const env = { CLAUDE_CONFIG_DIR: ` ${sb.path("~/acct2")}/ ,${sb.path("~/missing")},${sb.path("~/alias")}` };

  expect(rowOf(await reset(sb, env), "claude")).toMatchObject({ t: 2 });
  const keys = Object.keys(sb.file("activity-cursor.json").json());
  expect(keys).toHaveLength(2);
  expect(keys.map((k) => k.split("/").slice(-2).join("/")).sort()).toEqual(["p/a.jsonl", "q/b.jsonl"]);
});

// ── Antigravity ──────────────────────────────────────────────────────────────────────────────────

type V = number | Uint8Array | V[];
const vint = (n: number): number[] => { const o: number[] = []; while (n >= 128) { o.push((n % 128) | 128); n = Math.floor(n / 128); } o.push(n); return o; };
/** msg([[field, value], …]): number = varint, Uint8Array = bytes, string = utf8, array = nested message. */
function msg(fields: [number, V | string][]): Uint8Array {
  const out: number[] = [];
  for (const [f, v] of fields) {
    if (typeof v === "number") out.push(...vint(f * 8), ...vint(v));
    else {
      const b = typeof v === "string" ? new TextEncoder().encode(v) : v instanceof Uint8Array ? v : msg(v as [number, V][]);
      out.push(...vint(f * 8 + 2), ...vint(b.length), ...b);
    }
  }
  return new Uint8Array(out);
}
const packed = (xs: number[]) => new Uint8Array(xs.flatMap(vint));
const ts = (ms: number): [number, V][] => [[1, Math.floor(ms / 1000)], [2, 500_000_000]];
const usage = (u: Record<number, number>) => Object.entries(u).map(([k, v]) => [Number(k), v] as [number, V]);
/** A gen_metadata.data blob: chat_model{4: usage, 17: retry mirror, 21: label} + packed step indices. */
const gen = (u: Record<number, number>, steps: number[], label?: string, extra: [number, V | string][] = []) =>
  msg([[1, [[4, usage(u)], [17, [[2, usage(u)]]], ...(label ? [[21, label] as [number, V | string]] : []), ...extra] as any], ...(steps.length ? [[2, packed(steps)] as [number, V]] : [])]);
const step = (ms: number) => msg([[1, ts(ms)]]);

function agyDb(sb: Sandbox, app: string, uuid: string, steps: [number, number, Uint8Array | null][], gens: [number, Uint8Array][], traj?: Uint8Array) {
  sqlite(sb.path(`~/.gemini/${app}/conversations/${uuid}.db`), (db) => {
    db.run("create table steps (idx integer primary key, step_type integer not null default 0, metadata blob)");
    db.run("create table gen_metadata (idx integer primary key, data blob, size integer not null default 0)");
    db.run("create table trajectory_metadata_blob (id text primary key default 'main', data blob)");
    for (const s of steps) db.run("insert into steps (idx, step_type, metadata) values (?, ?, ?)", s);
    for (const g of gens) db.run("insert into gen_metadata (idx, data) values (?, ?)", g);
    if (traj) db.run("insert into trajectory_metadata_blob (data) values (?)", [traj]);
  });
}
const NOW = Date.now(); // read once: a reset across midnight must not move the days a case asserts on
/** 01:00Z `daysAgo` days back (+ `s` seconds): recent enough to stay hot, on a known UTC day. */
const dayAt = (daysAgo: number, s = 0) => Date.parse(`${ymd(NOW - daysAgo * DAY)}T01:00:00Z`) + s * 1000;

spec("BS-AD-74", "Antigravity usage: field 10 is the output, the retry mirror and model-only rows are ignored; time is created_at, else the earliest joined step, else the trajectory, else skipped", { entries: ["reset"] }, async (sb) => {
  const U1 = "11111111-1111-4111-8111-111111111111", U2 = "22222222-2222-4222-8222-222222222222", U3 = "33333333-3333-4333-8333-333333333333";
  agyDb(sb, "antigravity", U1,
    [[0, 14, step(dayAt(3))], [1, 15, step(dayAt(3, 5))], [2, 14, step(dayAt(2))], [3, 15, step(dayAt(2, 3))], [4, 14, null]],
    [
      [0, gen({ 1: 1318, 2: 100, 3: 30, 5: 7000, 9: 20, 10: 10 }, [3, 1], "Gemini 3.8 Flash (High)")], // 3 == 9 + 10; earliest step = 1
      [1, gen({ 1: 1318, 2: 50, 3: 40, 4: 9, 9: 15 }, [3])], // no field 10 → o = 3 − 9; no label → the enum's name
      [2, gen({ 1: 1318 }, [3], "Gemini 3.8 Flash (High)")], // model only
    ]);
  // Time precedence: chat_model 9.4 (created_at) over the trajectory; the trajectory as the last resort.
  agyDb(sb, "antigravity-cli", U2, [], [
    [0, gen({ 2: 1 }, [], "X", [[9, [[4, ts(dayAt(5))]]]])],
    [1, gen({ 2: 2 }, [], "X")],
  ], msg([[2, ts(dayAt(4))]]));
  agyDb(sb, "antigravity-cli", U3, [], [[0, gen({ 2: 4 }, [9], "X")]]); // step 9 missing, no trajectory: no time

  const summary = await reset(sb);
  const day = (n: number) => rowOf(summary, "antigravity", ymd(dayAt(n)));
  expect(day(3)).toMatchObject({ s: 1, t: 1, u: [{ m: "gemini-3.8-flash-high", i: 100, o: 10, cw: 0, cr: 7000, r: 20 }] });
  expect(day(2)).toMatchObject({ s: 1, t: 1, u: [{ m: "gemini-3.8-flash-high", i: 50, o: 25, cw: 9, cr: 0, r: 15 }] });
  expect(day(5).u).toEqual([{ m: "x", i: 1, o: 0, cw: 0, cr: 0 }]);
  expect(day(4).u).toEqual([{ m: "x", i: 2, o: 0, cw: 0, cr: 0 }]);
  // Step 4 (no time) and U3's generation are counted nowhere.
  const rows = summary.days.filter((d: any) => d.a === "antigravity");
  expect(rows).toHaveLength(4);
  expect(rows.reduce((n: number, d: any) => n + d.t, 0)).toBe(2);
  expect(rows.reduce((n: number, d: any) => n + d.u.reduce((m: number, u: any) => m + u.i, 0), 0)).toBe(153);
});

spec("BS-AD-75", "Antigravity: garbage protobuf blobs inside a valid conversation db are skipped and its good rows still count", { entries: ["reset"] }, async (sb) => {
  agyDb(sb, "antigravity", "11111111-1111-4111-8111-111111111111", [[0, 14, new Uint8Array([0xff, 0xff, 0xff])], [1, 15, step(dayAt(2, 5))]], [
    [0, new Uint8Array([0x0a, 0x7f, 1, 2])], // truncated length
    [1, new Uint8Array([0x0b, 0x00])], // group wire type
    [2, gen({ 2: 3 }, [1], "M")],
  ]);
  expect(rowOf(await reset(sb), "antigravity", ymd(dayAt(2)))).toMatchObject({ t: 0, u: [{ m: "m", i: 3, o: 0, cw: 0, cr: 0 }] });
});

// ── Devin ────────────────────────────────────────────────────────────────────────────────────────

const devinPath = "~/.local/share/devin/cli/sessions.db";
const sec = (ms: number) => Math.floor(ms / 1000);
function devinSchema(db: Database) {
  db.exec(`create table sessions (id text primary key, working_directory text not null, backend_type text not null, model text not null,
      agent_mode text not null, created_at integer not null, last_activity_at integer not null, title text, hidden integer not null default 0, metadata text);
    create table message_nodes (row_id integer primary key autoincrement, session_id text not null, node_id integer not null,
      parent_node_id integer, chat_message text not null, created_at integer not null, metadata text, unique(session_id, node_id));`);
}
let node = 0;
const devinSession = (db: Database, id: string, model: string, hidden = 0) =>
  db.run("insert into sessions (id, working_directory, backend_type, model, agent_mode, created_at, last_activity_at, hidden) values (?, '/x', 'b', ?, 'm', 1, 1, ?)", [id, model, hidden]);
const devinMsg = (db: Database, sid: string, ms: number, chat: object | string) =>
  db.run("insert into message_nodes (session_id, node_id, chat_message, created_at, metadata) values (?, ?, ?, ?, null)", [sid, ++node, typeof chat === "string" ? chat : JSON.stringify(chat), sec(ms)]);
const devinUser = (mid: string, isInput: boolean, ms: number) =>
  ({ role: "user", message_id: mid, content: "secret prompt", metadata: { is_user_input: isInput ? true : null, created_at: new Date(ms).toISOString(), request_id: null } });
const devinAsst = (req: string, ms: number, i: number, o: number, cr: number, gm?: string) => ({
  role: "assistant", message_id: `m-${req}`, content: "secret reply",
  metadata: { request_id: req, started_generation_at: new Date(ms).toISOString(), created_at: new Date(ms).toISOString(), ...(gm ? { generation_model: gm } : {}),
    metrics: { input_tokens: i, output_tokens: o, cache_read_tokens: cr, cache_creation_tokens: null } },
});

spec("BS-AD-76", "Devin: a replayed prompt counts once, a non-adaptive session model is the fallback, created_at seconds land in their slot, no message text is uploaded", async (sb) => {
  const t = (h: number, m: number, s = 0) => dayAt(1) + ((h - 1) * 3600 + m * 60 + s) * 1000; // HH:MM:SS UTC yesterday
  sqlite(sb.path(devinPath), (db) => {
    devinSchema(db);
    devinSession(db, "brave-otter", "adaptive");
    devinSession(db, "calm-fox", "swe-2-flash-medium");
    devinMsg(db, "brave-otter", t(1, 0), devinUser("u1", true, t(1, 0)));
    devinMsg(db, "brave-otter", t(1, 0, 1), devinAsst("r1", t(1, 0, 1), 100, 10, 1000, "gpt-5-3-codex"));
    devinMsg(db, "brave-otter", t(1, 2), devinAsst("r2", t(1, 2), 50, 5, 0)); // adaptive, no generation_model → unknown
    devinMsg(db, "brave-otter", t(1, 10), devinUser("u2", true, t(1, 10)));
    devinMsg(db, "brave-otter", t(1, 10, 2), devinUser("u2", true, t(1, 10))); // the replayed copy
    devinMsg(db, "calm-fox", t(16, 0), devinUser("u3", true, t(16, 0)));
    devinMsg(db, "calm-fox", t(16, 0, 5), devinAsst("r3", t(16, 0, 5), 7, 3, 20)); // falls back to sessions.model
    devinMsg(db, "calm-fox", t(16, 0, 6), { role: "system", content: "x", metadata: {} });
    devinMsg(db, "calm-fox", t(16, 0, 7), "{broken");
  });

  const r = await sb.run("reset");
  expect(r.stdout).toContain(SENT);
  const blob = sb.relay.find("POST /v1/cc/full").at(-1)!.json.blob;
  const devin = rowOf(await sb.phone.open(blob), "devin");
  expect(devin).toMatchObject({ d: ymd(dayAt(1)), s: 2, t: 3 });
  expect([...devin.u].sort((x: any, y: any) => x.m.localeCompare(y.m))).toEqual([
    { m: "gpt-5-3-codex", i: 100, o: 10, cw: 0, cr: 1000 },
    { m: "swe-2-flash-medium", i: 7, o: 3, cw: 0, cr: 20 },
    { m: "unknown", i: 50, o: 5, cw: 0, cr: 0 },
  ]);
  // 01:00 and 01:02 → slot 12, 01:10 → slot 14, 16:00 → slot 192 (seconds read as seconds).
  const bits = [...Buffer.from(devin.b, "base64")];
  const want = Array(36).fill(0);
  want[1] = 0b00001010;
  want[24] = 0b10000000;
  expect(bits).toEqual(want);
  expect(await sb.phone.openText(blob)).not.toContain("secret");
});

spec("BS-AD-77", "a non-SQLite or wrong-schema Devin sessions.db yields no devin row and no error; other agents still upload", { entries: ["reset"] }, async (sb) => {
  sb.write("~/.claude/projects/p/s.jsonl", prompt("u1"));
  sb.write(devinPath, "not a sqlite file");
  let summary = await reset(sb);
  expect(rowOf(summary, "devin")).toBeUndefined();
  expect(rowOf(summary, "claude")).toMatchObject({ t: 1 });

  rmSync(sb.path(devinPath));
  sqlite(sb.path(devinPath), (db) => db.exec("create table sessions (id text)"));
  summary = await reset(sb);
  expect(rowOf(summary, "devin")).toBeUndefined();
  expect(rowOf(summary, "claude")).toMatchObject({ t: 1 });
});

spec("BS-AD-78", "Devin's WAL-mode db with no -wal in a read-only dir still opens; the private copies a -wal read makes are removed", { entries: ["reset"] }, async (sb) => {
  const path = sb.path(devinPath);
  const dir = dirname(path);
  const fill = (db: Database, sid: string, ms: number) => {
    devinSession(db, sid, "swe-2");
    devinMsg(db, sid, ms, devinUser(`${sid}-u`, true, ms));
  };
  // A -wal without -shm in a read-only dir (BS-AD-43's shape): written while the "app" holds it open (the
  // row only in -wal), then copied without -shm. Read through a private copy under TMPDIR.
  mkdirSync(sb.path("~/src"));
  mkdirSync(dir, { recursive: true });
  const src = sb.path("~/src/s.db");
  const w = new Database(src);
  w.exec("pragma journal_mode=wal; pragma wal_autocheckpoint=0");
  devinSchema(w);
  w.exec("pragma wal_checkpoint(truncate)");
  fill(w, "in-wal", dayAt(2));
  copyFileSync(src, path);
  copyFileSync(`${src}-wal`, `${path}-wal`);
  w.close();
  const tmp = join(sb.root, "tmp");
  const copies = () => readdirSync(tmp).filter((name) => name.startsWith("nomo-ro-"));

  chmodSync(dir, 0o555);
  try {
    expect(rowOf(await reset(sb), "devin", ymd(dayAt(2)))).toMatchObject({ t: 1 });
    expect(copies()).toEqual([]);

    // No -wal at all: a read-only open of a WAL-mode db cannot start here; the immutable open still reads.
    chmodSync(dir, 0o755);
    rmSync(`${path}-wal`);
    const db = new Database(path);
    fill(db, "no-wal", dayAt(1));
    db.exec("pragma wal_checkpoint(truncate)"); // everything in the main file…
    db.close();
    for (const ext of ["-wal", "-shm"]) rmSync(path + ext, { force: true }); // …and nothing beside it
    expect(readdirSync(dir)).toEqual(["sessions.db"]);
    const header = new Uint8Array(await Bun.file(path).slice(18, 20).arrayBuffer());
    expect([...header]).toEqual([2, 2]); // still a WAL-mode file (header read/write versions)
    chmodSync(dir, 0o555);
    expect(rowOf(await reset(sb), "devin", ymd(dayAt(1)))).toMatchObject({ t: 1 });
    expect(copies()).toEqual([]);
  } finally {
    chmodSync(dir, 0o755);
  }
});
