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

spec("BS-WDB-413", "a start that failed, then a database-IDLE settle: the settle tick's done introduces the session and the relay ends done (D78)", async (sb) => {
  // The state a failed start leaves: a working Antigravity row owing its start (`updatePending`), and a relay
  // with no row for it. The relay is still down when the helper's first sweep re-sends that start.
  const now = Date.now();
  const turnStartedAt = Math.floor((now - 31_000) / 1000);
  const transcript = sb.path("~/.gemini/antigravity/brain/ag2/transcript.jsonl");
  sb.write(transcript, "");
  const blob = await sb.phone.seal({ status: "working", title: "T", agent: "antigravity" });
  sb.record("ag2", { agent: "antigravity", lastEvent: "working", op: "start", ts: now - 30_000, turnStartedAt, title: "T", transcript, blob, updatePending: true });
  const turn = { modifiedMs: now - 20_000, inputMs: turnStartedAt * 1000 };
  await agyDb(sb, "ag2", { status: "CASCADE_RUN_STATUS_RUNNING", notFullyIdle: 1, ...turn });
  const down = { on: true };
  sb.relay.on("POST /v1/cc/event", () => (down.on ? { status: 503 } : undefined));

  // One sweep at start (its update re-send fails), then none for a minute: what follows is the tick's.
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "60000", NOMO_TIME_SCALE: "0.01" } });
  await sb.waitFor(() => sb.trace("pending-update").find((l) => l.sessionId === "ag2" && l.status === 503), { what: "the start re-send, failed" });
  down.on = false;
  await agyDb(sb, "ag2", { status: "CASCADE_RUN_STATUS_IDLE", notFullyIdle: 0, ...turn });
  await sb.waitFor(() => sb.file("sessions/ag2.json").json().lastEvent === "done" || null, { what: "ag2 settled done", timeoutMs: 5000 });

  const mine = sb.relay.find("POST /v1/cc/event").filter((r) => r.json.sessionId === "ag2");
  await Promise.all(mine.map((r) => sb.relay.answered(r)));
  const ok = mine.filter((r) => r.status === 200 && !(r.reply as { dropped?: string } | undefined)?.dropped);
  expect(ok.map((r) => `${r.json.op}:${r.headers["x-cc-role"]}`)).toEqual(["start:watchdog", "done:watchdog"]);
  expect(ok[0]!.json.ts).toBeLessThan(ok[1]!.json.ts);
  expect(sb.relay.sessions.get("ag2")).toEqual({ lastTs: ok[1]!.json.ts, ended: false });
  expect(await sb.phone.open(ok[1]!.json.blob)).toMatchObject({ status: "done", agent: "antigravity" });
  expect(sb.trace("reintroduce")).toEqual([expect.objectContaining({ sessionId: "ag2", outcome: "delivered" })]);
});
