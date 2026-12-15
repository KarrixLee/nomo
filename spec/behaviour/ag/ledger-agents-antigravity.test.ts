// AG (ledger GAP fill, NOM-226): Antigravity — the outbox hand-over, an EPIPE'd terminate line, the title
// retry, the unpaired phone Stop, which summaries DB (and which ids) a lookup reads, a deny rule against
// Nomo's own command, and the resume receipt written before agy starts.
import { expect } from "bun:test";
import { Database } from "bun:sqlite";
import { mkdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { jsonl, PLUGIN, PLUGIN_VERSION, spec, type Sandbox } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const AGY = { entries: ["antigravity-status"], env: { NOMO_OUTBOX: "0" } };
const SYNC = { NOMO_AGY_SYNC: "1" };
const TERMINATE = '{"terminationBehavior":"terminate"}\n';
// `usage` off too: a sweep also starts the usage collector, which would run a case's fake agy
// (`NOMO_AGY_BIN`) as `agy --version` alongside the resume under test (BS-AG-349 flaked on it).
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage" };
const payload = (extra: Record<string, unknown> = {}) => ({ conversationId: CONV, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro", ...extra });
const titleOf = async (sb: Sandbox, id: string) => (await sb.phone.open(sb.relay.events().filter((e) => e.sessionId === id).at(-1).blob)).title;

/** A summaries DB in one of Antigravity's data dirs (`antigravity` = desktop, `antigravity-cli`). */
function summariesDb(sb: Sandbox, surface: string, rows: { id: string; title: string; status?: string }[]): void {
  const path = sb.path(`~/.gemini/${surface}/conversation_summaries.db`);
  mkdirSync(dirname(path), { recursive: true });
  const db = new Database(path);
  try {
    db.exec("create table conversation_summaries (conversation_id text primary key, title text not null default '', status text not null default '', last_modified_time datetime not null)");
    const at = new Date(Date.now() + 5_000).toISOString().replace("T", " ").replace("Z", "+00:00");
    for (const r of rows) db.run("insert into conversation_summaries values (?, ?, ?, ?)", [r.id, r.title, r.status ?? "CASCADE_RUN_STATUS_IDLE", at]);
  } finally { db.close(); }
}

spec("BS-AG-341", "with a confirmed live helper the Antigravity hook writes one outbox frame (agent antigravity) and uploads nothing", { entries: ["antigravity-status"], helper: true }, async (sb) => {
  const helper = sb.liveProcess(`bun ${sb.root}/plugin/dist/cc-watchdog.mjs`);
  sb.write("watchdog.pid", `${helper.pid} ${PLUGIN_VERSION}\n`);
  const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload() });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.requests).toEqual([]);
  const frames = sb.ls("outbox").filter((n) => n.endsWith(".json")).map((n) => sb.file(`outbox/${n}`).json());
  expect(frames).toHaveLength(1);
  expect([frames[0].agent, frames[0].body.sessionId]).toEqual(["antigravity", CONV]);
});

spec("BS-AG-342", "a sync PostInvocation with a phone Stop whose stdout is already closed (EPIPE) still exits 0 in silence", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity", turnStartedAt: 1_700_000_000 });
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  const r = await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload(), env: SYNC, stdout: "closed" });

  expect([r.exitCode, r.signal, r.stderr]).toEqual([0, null, ""]);
  expect(sb.file(`sessions/${CONV}.agy-interrupt`).exists).toBe(false); // the terminate path really ran
  expect(sb.relay.events().map((e) => e.op)).toEqual(["done"]);
});

spec("BS-AG-343", "a row titled with its folder name keeps retrying and takes the transcript's first prompt on a later keep-alive", AGY, async (sb) => {
  const transcriptPath = sb.path(`~/.gemini/antigravity-cli/brain/${CONV}/.system_generated/logs/transcript_full.jsonl`);
  const fire = (event: string) => sb.run("antigravity-status", { args: [event], stdin: payload({ workspacePaths: ["file:///Users/x/My%20Proj"], transcriptPath, invocationNum: 0 }) });
  await fire("PreInvocation");
  expect(await titleOf(sb, CONV)).toBe("My Proj");

  sb.write(transcriptPath, jsonl([{ type: "USER_INPUT", content: "<USER_REQUEST>\nSum the parts\n</USER_REQUEST>" }]));
  sb.write(`sessions/${CONV}.json`, { ...sb.file(`sessions/${CONV}.json`).json<object>(), ts: Date.now() - 16_000 }); // past the 15 s keep-alive
  await fire("PostInvocation");
  expect(sb.relay.events()).toHaveLength(2);
  expect(await titleOf(sb, CONV)).toBe("Sum the parts");
});

spec("BS-AG-344", "unpaired, the real wrapper still terminates on a phone Stop (once, flag eaten); without one it prints {}", { entries: ["antigravity-status"], paired: false }, async (sb) => {
  const hook = join(PLUGIN, "scripts", "antigravity-hook.sh");
  const run = async () => {
    const r = await sb.exec([hook, "PostInvocation"], { stdin: { conversationId: CONV, invocationNum: 1 } });
    expect(r.exitCode).toBe(0);
    return r.stdout;
  };
  expect(await run()).toBe("{}\n");
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  expect(await run()).toBe(TERMINATE);
  expect(sb.file(`sessions/${CONV}.agy-interrupt`).exists).toBe(false);
  expect(await run()).toBe("{}\n");
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-345", "with no transcript both summaries DBs are tried; a CLI transcript pins the CLI DB, so a desktop-only id gets no DB title", AGY, async (sb) => {
  const desktop = "d0000000-0000-4000-8000-00000000000d";
  const pinned = "d0000000-0000-4000-8000-0000000000ee";
  summariesDb(sb, "antigravity", [{ id: desktop, title: "Create Hello.txt File" }, { id: pinned, title: "Desktop only" }]);
  summariesDb(sb, "antigravity-cli", [{ id: CONV, title: "Fix the CLI" }]);

  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload() });
  expect(await titleOf(sb, CONV)).toBe("Fix the CLI");
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ conversationId: desktop }) });
  expect(await titleOf(sb, desktop)).toBe("Create Hello.txt File");

  // The transcript pins ONE database: the desktop-only id is not in the CLI's.
  const cliTranscript = sb.path(`~/.gemini/antigravity-cli/brain/${pinned}/t.jsonl`);
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ conversationId: pinned, transcriptPath: cliTranscript }) });
  expect(await titleOf(sb, pinned)).toBe("proj");
});

spec("BS-AG-346", "a conversation id outside [A-Za-z0-9-] (. or _) never reaches the title SQL: no DB title, though a matching row exists", AGY, async (sb) => {
  const ok = "ok000000-0000-4000-8000-000000000000";
  const ids = ["a.b", "a_b"];
  summariesDb(sb, "antigravity-cli", [...ids, ok].map((id) => ({ id, title: `DB title ${id}` })));
  for (const id of [...ids, ok]) await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ conversationId: id }) });
  expect(await Promise.all([...ids, ok].map((id) => titleOf(sb, id)))).toEqual(["proj", "proj", `DB title ${ok}`]);
});

spec("BS-AG-347", "a transcript outside the two Antigravity data dirs is never read for a first prompt", AGY, async (sb) => {
  const line = jsonl([{ type: "USER_INPUT", content: "<USER_REQUEST>\nRename the parser module\n</USER_REQUEST>" }]);
  const outside = sb.write(`~/elsewhere/brain/${CONV}/.system_generated/logs/transcript_full.jsonl`, line);
  const escaping = sb.path(`~/.gemini/antigravity-cli/brain/../../../elsewhere/brain/${CONV}/.system_generated/logs/transcript_full.jsonl`);
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ transcriptPath: outside }) });
  expect(await titleOf(sb, CONV)).toBe("proj");

  const other = "e0000000-0000-4000-8000-00000000000e";
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ conversationId: other, transcriptPath: escaping }) });
  expect(await titleOf(sb, other)).toBe("proj");

  // The same line inside the CLI's data dir is read.
  const inside = "f0000000-0000-4000-8000-00000000000f";
  const t = sb.write(`~/.gemini/antigravity-cli/brain/${inside}/.system_generated/logs/transcript_full.jsonl`, line);
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ conversationId: inside, transcriptPath: t }) });
  expect(await titleOf(sb, inside)).toBe("Rename the parser module");
});

spec("BS-AG-348", "a local deny rule beats Nomo's own safe /nomo-* command: the fallback, no auto_approve, no card", async (sb) => {
  const R = realpathSync(sb.pluginCopy()); // the bundle knows its root by its real path
  sb.record(CONV, { agent: "antigravity", ts: Date.now() - 10_000_000 });
  const transcriptPath = join(sb.home, ".gemini/antigravity-cli/brain", CONV, "transcript_full.jsonl");
  const status = `'${R}/scripts/run.sh' '${R}/dist/status-cmd.mjs' antigravity --plain`;
  const run = () => sb.run("antigravity-approve", {
    stdin: payload({ stepIdx: 2, transcriptPath, toolCall: { name: "run_command", args: { CommandLine: status } } }),
    env: { NOMO_HOLD_POLL_MS: "100" }, pluginRoot: R,
  });
  expect((await run()).stdout).toBe('{"decision":"auto_approve"}\n'); // control: the command is Nomo's own

  sb.write("~/.gemini/antigravity-cli/settings.json", { permissions: { deny: ["command(regex:.*)"] } });
  const r = await run();
  expect([r.exitCode, r.stdout]).toEqual([0, '{"decision":"allow"}\n']);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-349", "the resume receipt says `w` before agy is spawned, so a resumed run whose hook fires at once already sees it", async (sb) => {
  const cwd = sb.path("~/w/proj");
  mkdirSync(cwd, { recursive: true });
  sb.record(CONV, {
    agent: "antigravity", op: "done", lastEvent: "done", pid: await sb.deadPid(), cwd,
    blob: await sb.phone.seal({ status: "done", agent: "antigravity" }),
    transcript: sb.path(`~/.gemini/antigravity-cli/brain/${CONV}/transcript_full.jsonl`),
  });
  const receipt = sb.file(`sessions/${CONV}.mid-aaaaaaaa.agy-reply`).path;
  const seen = join(sb.root, "seen-at-spawn");
  // A fake agy whose very first act is to read the receipt, as its first PreInvocation hook would.
  sb.write(join(sb.root, "fake-agy"), `#!/bin/sh\ncat '${receipt}' > '${seen}.tmp' 2>/dev/null; mv '${seen}.tmp' '${seen}'\n`, { mode: 0o755 });
  sb.record("trigger", { pid: await sb.deadPid() });
  sb.relay.queueCommand(await sb.phone.command({ kind: "send-message", sessionId: CONV, mid: "mid-aaaaaaaa", text: "write the notes" }));
  await sb.helper.sweepOnce({ env: { ...quiet, NOMO_AGY_BIN: join(sb.root, "fake-agy") } });

  await sb.waitFor(() => sb.file(seen).exists, { what: "the fake agy ran" });
  expect(readFileSync(seen, "utf8")).toBe("w");

  // Its hook beat the .agy-resume write: the first PreInvocation still confirms w → r, once.
  rmSync(join(dirname(receipt), `${CONV}.agy-resume`), { force: true });
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload(), env: { NOMO_OUTBOX: "0" } });
  expect(sb.file(receipt).text).toBe("r");
});

spec("BS-AG-366", "a desktop Antigravity row whose owner died is ended on the next sweep; with its owner alive it is kept", async (sb) => {
  const transcript = (id: string) => sb.path(`~/.gemini/antigravity/brain/${id}/transcript.jsonl`);
  sb.record("dead", { agent: "antigravity", pid: await sb.deadPid(), transcript: transcript("dead") });
  sb.record("live", { agent: "antigravity", transcript: transcript("live") });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events().filter((e) => e.op === "end").map((e) => e.sessionId)).toEqual(["dead"]);
  expect(sb.file("sessions/dead.json").exists).toBe(false);
  expect(sb.file("sessions/live.json").exists).toBe(true);
});

const iso = (ms: number) => new Date(ms).toISOString();
/** Antigravity's conversation_summaries.db rows, written by the system sqlite3 (as the app does). */
async function agyDb(sb: Sandbox, rows: { id: string; status: string; modifiedMs: number; inputMs: number }[]): Promise<void> {
  const db = sb.path("~/.gemini/antigravity/conversation_summaries.db");
  sb.write("~/.gemini/antigravity/.keep", "");
  const sql = ["create table if not exists conversation_summaries (conversation_id text primary key, title text, status text, last_modified_time text, last_user_input_time text, not_fully_idle integer);",
    ...rows.map((r) => `insert or replace into conversation_summaries values ('${r.id}', 'T', '${r.status}', '${iso(r.modifiedMs)}', '${iso(r.inputMs)}', 0);`)].join("\n");
  expect((await sb.exec(["/usr/bin/sqlite3", db, sql])).exitCode).toBe(0);
}

spec("BS-AG-367", "the settle tick never settles an Antigravity row on a previous turn's IDLE, nor one under a live phone hold — until its holder dies", async (sb) => {
  const now = Date.now();
  const turnStartedAt = Math.floor((now - 31_000) / 1000);
  const row = (id: string) => {
    const transcript = sb.path(`~/.gemini/antigravity/brain/${id}/transcript.jsonl`);
    sb.write(transcript, "");
    sb.record(id, { agent: "antigravity", lastEvent: "working", ts: now - 30_000, turnStartedAt, title: "T", transcript });
  };
  row("prev");
  row("held");
  const holder = sb.liveProcess();
  sb.write("sessions/held.hold", { blob: "card", at: Date.now(), pid: holder.pid });
  await agyDb(sb, [
    // IDLE, but the last prompt the DB knows is a minute before this turn began: the previous turn's.
    { id: "prev", status: "CASCADE_RUN_STATUS_IDLE", modifiedMs: now - 20_000, inputMs: turnStartedAt * 1000 - 60_000 },
    // This turn's IDLE: settleable, but a phone hold is open.
    { id: "held", status: "CASCADE_RUN_STATUS_IDLE", modifiedMs: now - 20_000, inputMs: turnStartedAt * 1000 },
  ]);

  // One sweep at start, then none for a minute: the tick (10 s × 0.01) runs ~15 times meanwhile.
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "60000", NOMO_TIME_SCALE: "0.01" } });
  await Bun.sleep(1500);
  expect(sb.relay.events().filter((e) => e.sessionId === "prev" || e.sessionId === "held")).toEqual([]);
  expect(sb.file("sessions/held.json").json()).toMatchObject({ lastEvent: "working" });

  await holder.kill();
  const done = await sb.waitFor(() => sb.relay.events().find((e) => e.sessionId === "held"), { what: "the held row settled once its holder died", timeoutMs: 5000 });
  expect(done).toMatchObject({ op: "done" });
  await Bun.sleep(500);
  expect(sb.relay.events().filter((e) => e.sessionId === "prev")).toEqual([]);
  expect(sb.file("sessions/prev.json").json()).toMatchObject({ lastEvent: "working" });
});
