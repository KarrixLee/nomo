// AD: Activity — incremental scanning and roots (the cursor, re-reads, scan roots, Codex backfill).
import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { appendFileSync, mkdirSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import * as zlib from "node:zlib";
import { type Sandbox, spec } from "../../harness";

const at = (s: number) => new Date(Date.now() - 3_600_000 + s * 1000).toISOString();
const reply = (id: string, s: number, output: number) => JSON.stringify({
  type: "assistant", sessionId: "s", requestId: `r-${id}`, timestamp: at(s),
  message: { id, model: "claude-test-1", usage: { input_tokens: 2, output_tokens: output, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 } },
}) + "\n";

spec("BS-AD-35", "a re-scan reads only appended lines, a replaced file never counts twice, a partial last line waits", async (sb) => {
  const path = sb.write("~/.claude/projects/p/s.jsonl", reply("m1", 0, 10));
  const tokens = async () => {
    const full = sb.relay.find("POST /v1/cc/full").at(-1)!;
    return (await sb.phone.open(full.json.blob)).days[0].u;
  };
  const cursorFor = () => Object.entries(sb.file("activity-cursor.json").json<Record<string, { ino: number; inoExact: string; offset: number }>>())
    .find(([p]) => p.endsWith("/p/s.jsonl"))![1];

  await sb.run("reset");
  expect(await tokens()).toEqual([{ m: "claude-test-1", i: 2, o: 10, cw: 0, cr: 0 }]);

  appendFileSync(path, reply("m2", 1, 7));
  await sb.run("reset");
  expect(await tokens()).toEqual([{ m: "claude-test-1", i: 4, o: 17, cw: 0, cr: 0 }]);

  // Replaced by a shorter file (new inode) holding a line already counted: read from 0, counted once.
  // First the same bytes are deleted and written back 40 times: on NTFS each reuses the file's record with a
  // sequence number one higher, which puts the replacement's id past 2^53, where only an exact id still
  // matches (NOM-353). Elsewhere it only cycles inodes; the cursor still holds the original one.
  const counted = readFileSync(path);
  for (let i = 0; i < 40; i++) { rmSync(path); writeFileSync(path, counted, { mode: 0o600 }); }
  rmSync(path);
  writeFileSync(path, reply("m1", 0, 10), { mode: 0o600 });
  await sb.run("reset");
  expect(await tokens()).toEqual([{ m: "claude-test-1", i: 4, o: 17, cw: 0, cr: 0 }]);
  // The file id exactly (NOM-353: NTFS ids pass 2^53, where a JS number rounds), and `ino` still a number for
  // the older engines that read only it.
  expect(cursorFor()).toMatchObject({ ino: expect.any(Number), inoExact: statSync(path, { bigint: true }).ino.toString(), offset: statSync(path).size });

  // A line still being written (no newline yet) is not consumed: the offset stays after the last newline.
  const complete = statSync(path).size;
  appendFileSync(path, reply("m3", 2, 5).trimEnd());
  await sb.run("reset");
  expect(await tokens()).toEqual([{ m: "claude-test-1", i: 4, o: 17, cw: 0, cr: 0 }]);
  expect(cursorFor().offset).toBe(complete);
  appendFileSync(path, "\n");
  await sb.run("reset");
  expect(await tokens()).toEqual([{ m: "claude-test-1", i: 6, o: 22, cw: 0, cr: 0 }]);
});

spec("BS-AD-41", "Codex threads whose rollout is gone are backfilled from state_5.sqlite + thread_history_1.sqlite, unless already counted", async (sb) => {
  const id = "019abcde-0000-7000-8000-000000000041";
  const created = Math.floor(Date.now() / 1000) - 3600;
  mkdirSync(sb.codexHome, { recursive: true });
  const sqlite = (name: string, table: string, row: (string | number)[]) => {
    const db = new Database(`${sb.codexHome}/${name}`);
    try { db.exec(`create table ${table}`); db.run(`insert into ${table.split(" ")[0]} values (${row.map(() => "?").join(", ")})`, row); } finally { db.close(); }
  };
  // rollout_path points nowhere (deleted / moved): neither it nor a .zst of it exists.
  sqlite("state_5.sqlite", "threads (id text primary key, rollout_path text, created_at integer, tokens_used integer, model text, source text)",
    [id, `${sb.codexHome}/sessions/2026/01/01/rollout-2026-01-01T00-00-00-${id}.jsonl`, created, 500, "gpt-5", "cli"]);
  sqlite("thread_history_1.sqlite", "thread_turns (thread_id text, turn_id text, started_at integer)", [id, "turn-1", created + 5]);
  const codexRow = async () => {
    await sb.run("reset");
    const days = (await sb.phone.open(sb.relay.find("POST /v1/cc/full").at(-1)!.json.blob)).days;
    return days.find((d: { a: string }) => d.a === "codex");
  };

  expect(await codexRow()).toMatchObject({ s: 1, t: 1, u: [{ m: "gpt-5", i: 500, o: 0, cw: 0, cr: 0 }] });

  // A hot codex row already holding the rollout's last total (cx:u:<id>:<tokens_used>) means the tokens
  // were counted from the rollout before it became unreadable: no second 500.
  const h12 = (s: string) => createHash("sha1").update(s).digest("base64").slice(0, 12);
  for (const f of ["activity-days.json", "activity-cursor.json"]) rmSync(sb.path(f), { force: true });
  sb.write("activity-days.json", {
    v: 1, lastUpload: 0, lastHash: "", lastPairing: "", lastVersion: "", tz: "UTC",
    days: [{ d: new Date(created * 1000).toISOString().slice(0, 10), a: "codex", s: 1, t: 0, b: Buffer.alloc(36).toString("base64"),
      u: { "gpt-5": { i: 300, o: 0, cw: 0, cr: 0 } }, k: [h12(`cx:u:${id}:500`)], ss: [], ko: {} }],
  });
  expect((await codexRow()).u).toEqual([{ m: "gpt-5", i: 300, o: 0, cw: 0, cr: 0 }]);
});

spec("BS-AD-57", "Claude Desktop agent-mode transcripts are found up to three folders down, through real folders only: a link loop, a linked folder or a linked .claude never counts", async (sb) => {
  const base = "~/Library/Application Support/Claude/local-agent-mode-sessions";
  const transcript = (dir: string, id: string, output: number) => sb.write(`${dir}/.claude/projects/p/${id}.jsonl`, reply(id, 0, output));
  transcript(`${base}/u1/u2/local_a`, "real", 10); // <uuid>/<uuid>/local_*: the one real root
  // A loop: a link back to its own parent (a walker that follows it finds local_a twice, or stops dead).
  symlinkSync(sb.path(`${base}/u1`), sb.path(`${base}/u1/loop`));
  // A linked folder: what is behind it is never listed.
  transcript("~/outside/u9/local_b", "behind-link", 100);
  symlinkSync(sb.path("~/outside/u9"), sb.path(`${base}/u1/u3`));
  // A linked .claude, and a linked projects folder, inside a real local_* folder.
  transcript("~/outside2", "linked-claude", 1000);
  mkdirSync(sb.path(`${base}/u1/u2/local_c`), { recursive: true });
  symlinkSync(sb.path("~/outside2/.claude"), sb.path(`${base}/u1/u2/local_c/.claude`));
  transcript("~/outside3", "linked-projects", 10_000);
  mkdirSync(sb.path(`${base}/u1/u2/local_d/.claude`), { recursive: true });
  symlinkSync(sb.path("~/outside3/.claude/projects"), sb.path(`${base}/u1/u2/local_d/.claude/projects`));
  // Four folders down: deeper than any agent-mode session sits.
  transcript(`${base}/a/b/c/local_e`, "too-deep", 100_000);

  const r = await sb.run("reset", { timeoutMs: 10_000 });
  expect(r.timedOut).toBe(false);
  const full = sb.relay.find("POST /v1/cc/full").at(-1)!;
  expect((await sb.phone.open(full.json.blob)).days.map((d: { a: string; u: unknown }) => [d.a, d.u]))
    .toEqual([["claude", [{ m: "claude-test-1", i: 2, o: 10, cw: 0, cr: 0 }]]]);
});

// ── Codex .jsonl.zst rollouts (AD-94) and D4 (NEW-23) ──────────────────────────────────────────────
/** A rollout Codex has archived as `.jsonl.zst` (compressed with Bun's own zstd). */
const zstRollout = (sb: Sandbox, id: string, lines: object[]) => {
  const text = lines.map((l) => JSON.stringify(l)).join("\n") + "\n";
  const compress = (zlib as unknown as { zstdCompressSync: (b: Buffer) => Buffer }).zstdCompressSync;
  return sb.write(`${sb.codexHome}/sessions/2026/01/01/rollout-2026-01-01T00-00-00-${id}.jsonl.zst`, compress(Buffer.from(text)));
};
/** One thread's rollout lines: a turn and one token event (cumulative `total`, this turn's `input`). */
const thread = (created: number, turn: string, total: number, input: number) => {
  const t = (s: number) => new Date(created * 1000 + s * 1000).toISOString();
  return [
    { timestamp: t(0), type: "session_meta", payload: {} },
    { timestamp: t(0), type: "turn_context", payload: { model: "gpt-5" } },
    { timestamp: t(1), type: "event_msg", payload: { type: "task_started", turn_id: turn } },
    { timestamp: t(2), type: "event_msg", payload: { type: "token_count", info: { total_token_usage: { total_tokens: total }, last_token_usage: { input_tokens: input, cached_input_tokens: 0, output_tokens: 0 } } } },
  ];
};
/** The codex row of the summary the last `reset` uploaded. */
const codexDay = async (sb: Sandbox) => {
  const days = (await sb.phone.open(sb.relay.find("POST /v1/cc/full").at(-1)!.json.blob)).days;
  return days.find((d: { a: string }) => d.a === "codex");
};

spec("BS-AD-401", "a Codex .jsonl.zst rollout is read whole, re-read when it changes, skipped while its size is unchanged", { entries: ["reset"] }, async (sb) => {
  const created = Math.floor(Date.now() / 1000) - 3600;
  const id = "019abcde-0000-7000-8000-000000000401";
  const path = zstRollout(sb, id, thread(created, "turn-a", 70, 70));
  await sb.run("reset");
  expect(await codexDay(sb)).toMatchObject({ s: 1, t: 1, u: [{ m: "gpt-5", i: 70, o: 0, cw: 0, cr: 0 }] });
  const entry = () => sb.file("activity-cursor.json").json<Record<string, { offset: number }>>()[path];
  expect(entry().offset).toBe(statSync(path).size); // the compressed size: unchanged means skipped

  // Codex rewrites the archive with one more turn: the whole file is decoded again, only the new turn adds.
  zstRollout(sb, id, [...thread(created, "turn-a", 70, 70), ...thread(created + 5, "turn-b", 100, 30).slice(2)]);
  await sb.run("reset");
  expect(await codexDay(sb)).toMatchObject({ s: 1, t: 2, u: [{ m: "gpt-5", i: 100, o: 0, cw: 0, cr: 0 }] });
});

spec("BS-AD-400", "D4: a thread already counted from SQLite as cx:th keeps that row; its now-readable .jsonl.zst rollout adds no tokens again, while another thread's .zst counts", { entries: ["reset"] }, async (sb) => {
  const created = Math.floor(Date.now() / 1000) - 3600;
  const backfilled = "019abcde-0000-7000-8000-000000000400";
  const fresh = "019abcde-0000-7000-8000-000000000402";
  const h12 = (s: string) => createHash("sha1").update(s).digest("base64").slice(0, 12);
  // What a TypeScript engine without zstd wrote while this thread's rollout was unreadable: its SQLite
  // total (500) under cx:th, and its turn under the cx:t id the rollout shares.
  sb.write("activity-days.json", {
    v: 1, lastUpload: 0, lastHash: "", lastPairing: "", lastVersion: "2.5.4", tz: "UTC",
    days: [{ d: new Date(created * 1000).toISOString().slice(0, 10), a: "codex", s: 1, t: 1, b: Buffer.alloc(36).toString("base64"),
      u: { "gpt-5": { i: 500, o: 0, cw: 0, cr: 0 } }, k: [h12(`cx:th:${backfilled}`), h12("cx:t:turn-1")], ss: [h12(backfilled)], ko: {} }],
  });
  zstRollout(sb, backfilled, thread(created, "turn-1", 500, 500));
  zstRollout(sb, fresh, thread(created, "turn-2", 70, 70));
  await sb.run("reset");

  // 500 (the cx:th row, kept) + 70 (the other thread); TypeScript would count the 500 a second time.
  expect(await codexDay(sb)).toMatchObject({ s: 2, t: 2, u: [{ m: "gpt-5", i: 570, o: 0, cw: 0, cr: 0 }] });
});
