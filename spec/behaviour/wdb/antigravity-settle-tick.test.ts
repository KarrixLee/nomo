// WDB: Antigravity settle tick — between sweeps, a working Antigravity row that Antigravity's own database
// says is idle is settled done (the turn ended with no event), without waiting for the 30-min clock.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const iso = (ms: number) => new Date(ms).toISOString();

/** Antigravity's conversation_summaries.db with one row, written by the system sqlite3 (as the app does). */
async function agyDb(sb: Sandbox, id: string, row: { status: string; notFullyIdle: 0 | 1; modifiedMs: number; inputMs: number }): Promise<void> {
  const db = sb.path("~/.gemini/antigravity/conversation_summaries.db");
  const sql = `create table if not exists conversation_summaries (conversation_id text primary key, title text, status text,
      last_modified_time text, last_user_input_time text, not_fully_idle integer);
    insert or replace into conversation_summaries values ('${id}', 'T', '${row.status}', '${iso(row.modifiedMs)}', '${iso(row.inputMs)}', ${row.notFullyIdle});`;
  sb.write("~/.gemini/antigravity/.keep", "");
  const r = await sb.exec(["/usr/bin/sqlite3", db, sql]);
  expect(r.exitCode).toBe(0);
}

spec("BS-WDB-33", "the settle tick closes an Antigravity turn its database reports idle, and leaves a running one alone", async (sb) => {
  const now = Date.now();
  const turnStartedAt = Math.floor((now - 31_000) / 1000);
  const transcript = sb.path("~/.gemini/antigravity/brain/ag1/transcript.jsonl");
  sb.write(transcript, "");
  sb.record("ag1", { agent: "antigravity", lastEvent: "working", ts: now - 30_000, turnStartedAt, title: "T", transcript });
  const turn = { modifiedMs: now - 20_000, inputMs: turnStartedAt * 1000 };
  await agyDb(sb, "ag1", { status: "CASCADE_RUN_STATUS_RUNNING", notFullyIdle: 1, ...turn });

  // One sweep at start, then none for a minute: anything that lands after that is the tick's (10 s × 0.01).
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "60000", NOMO_TIME_SCALE: "0.01" } });
  await Bun.sleep(1500); // the first sweep and ~15 ticks see RUNNING + not_fully_idle
  const mine = () => sb.relay.events().filter((e) => e.sessionId === "ag1");
  expect(mine()).toEqual([]);

  await agyDb(sb, "ag1", { status: "CASCADE_RUN_STATUS_IDLE", notFullyIdle: 0, ...turn });
  const flipped = Date.now();
  const done = await sb.waitFor(() => mine()[0], { what: "the settle tick's done", timeoutMs: 5000 });

  expect(Date.now() - flipped).toBeLessThan(5000); // long before the next sweep (60 s)
  expect(done).toMatchObject({ op: "done", prio: 0 });
  expect(await sb.phone.open(done.blob)).toMatchObject({ status: "done", agent: "antigravity" });
  await sb.waitFor(() => sb.file("sessions/ag1.json").json().lastEvent === "done", { what: "ag1 pinned done" });
  expect(sb.file("sessions/ag1.json").json()).toMatchObject({ lastEvent: "done", op: "done", sentDone: true });
});
