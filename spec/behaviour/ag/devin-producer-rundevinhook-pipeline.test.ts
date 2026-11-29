// AG: Devin producer: runDevinHook pipeline (src/core/devin.ts) — gates, turn hygiene, metadata, owner, envelope.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import { hostname } from "node:os";
import { dirname } from "node:path";
import { spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0" } };
const ID = "brawny-shirt";
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ hook_event_name, session_id: ID, prompt_id: "p1", ...extra });
const prompt = ev("UserPromptSubmit", { prompt: "fix the login bug" });
const tool = ev("PostToolUse", { tool_name: "exec", tool_input: { command: "ls" } });

/** Devin's own sessions.db under the sandbox HOME, one row per [id, title, model, working_directory]. */
function sessionsDb(sb: { path(p: string): string }, rows: [string, string, string, string][]): void {
  const db = sb.path("~/.local/share/devin/cli/sessions.db");
  mkdirSync(dirname(db), { recursive: true });
  const q = (s: string) => `'${s.replace(/'/g, "''")}'`;
  const sql = `create table sessions(id text primary key, title text, model text, working_directory text);` +
    rows.map((r) => `insert into sessions values(${r.map(q).join(",")});`).join("");
  const r = spawnSync("/usr/bin/sqlite3", [db, sql], { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`sqlite3: ${r.stderr}`);
}
const ageRecord = (sb: any, ms = 20_000) => sb.write(`sessions/${ID}.json`, { ...sb.file(`sessions/${ID}.json`).json(), ts: Date.now() - ms });

spec("BS-AG-232", "unpaired, the status hook stamps liveness and stops: no record, no request", { ...S0, paired: false }, async (sb) => {
  const r = await sb.run("devin-status", { stdin: prompt });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.file("last-hook-devin").exists).toBe(true);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-233", "a record another agent owns under the same id is left byte-identical", S0, async (sb) => {
  const path = sb.record(ID, { agent: "cursor" });
  const before = sb.file(path).text;
  await sb.run("devin-status", { stdin: prompt });

  expect(sb.file(path).text).toBe(before);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-244", "a prompt, a Stop and a SessionEnd each clear the interrupt flag and print nothing", S0, async (sb) => {
  for (const name of ["UserPromptSubmit", "Stop", "SessionEnd"]) {
    sb.write(`sessions/${ID}.interrupt`, { at: Date.now() });
    const r = await sb.run("devin-status", { stdin: ev(name, { prompt: "next" }) });
    expect([name, r.stdout, sb.file(`sessions/${ID}.interrupt`).exists]).toEqual([name, "", false]);
  }
});

spec("BS-AG-240", "Devin's own title and model come from sessions.db, never on the prompt frame; a '...' placeholder title is ignored", S0, async (sb) => {
  sessionsDb(sb, [[ID, "Fix login bug", "swe-2-flash-medium", "/w"], ["cut-short", "fix the login bug and also the thing that...", "m2", "/w"]]);
  await sb.run("devin-status", { stdin: prompt });
  ageRecord(sb);
  await sb.run("devin-status", { stdin: tool });

  const [first, second] = sb.relay.events();
  const p = await sb.phone.open(first.blob);
  expect(p.title).toBe("fix the login bug");
  expect(p).not.toHaveProperty("model");
  expect(await sb.phone.open(second.blob)).toMatchObject({ title: "Fix login bug", model: "swe-2-flash-medium" });

  // The placeholder (prompt cut at 77 chars + "...") is not a title: the prompt's title stays.
  await sb.run("devin-status", { stdin: { ...prompt, session_id: "cut-short" } });
  sb.write("sessions/cut-short.json", { ...sb.file("sessions/cut-short.json").json<object>(), ts: Date.now() - 20_000 });
  await sb.run("devin-status", { stdin: { ...tool, session_id: "cut-short" } });
  expect(await sb.phone.open(sb.relay.events()[3].blob)).toMatchObject({ title: "fix the login bug", model: "m2" });
});

spec("BS-AG-241", "an empty DEVIN_PROJECT_DIR pins label \"session\" on the prompt; sessions.db's folder never moves it", { env: { ...S0.env, DEVIN_PROJECT_DIR: "" } }, async (sb) => {
  sessionsDb(sb, [[ID, "Fix login bug", "m1", "/w/repo"]]);
  await sb.run("devin-status", { stdin: prompt });
  ageRecord(sb);
  await sb.run("devin-status", { stdin: tool });

  const [first, second] = sb.relay.events();
  expect(await sb.phone.open(first.blob)).toMatchObject({ label: "session" });
  // sessions.db was read for this frame (its title arrived), yet the first-seen folder stays (AG-301).
  expect(await sb.phone.open(second.blob)).toMatchObject({ label: "session", title: "Fix login bug" });
  expect(sb.file(`sessions/${ID}.json`).json<any>().label).toBe("session");
});

spec("BS-AG-246", "the envelope ts never goes at or below the record's lastEnvTs, and the record keeps the new one", S0, async (sb) => {
  const ahead = Date.now() + 60_000;
  sb.record(ID, { agent: "devin", turnId: "p1", ts: Date.now() - 20_000, lastEnvTs: ahead });
  await sb.run("devin-status", { stdin: tool });

  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0].ts).toBe(ahead + 1);
  expect(sb.file(`sessions/${ID}.json`).json<any>().lastEnvTs).toBe(ahead + 1);
});

spec("BS-AG-247", "the row's owner is the nearest ancestor whose executable is devin (never an argument), else pid 1", S0, async (sb) => {
  // Outermost first: the devin agent server, then a process that only names devin in an argument.
  const r = await sb.run("devin-status", { stdin: prompt, parentArgv: ["/Users/me/.local/bin/devin acp", "vim /Users/me/.local/bin/devin"] });
  expect(r.exitCode).toBe(0);
  expect(sb.file(`sessions/${ID}.json`).json<any>().pid).toBe(r.parentPids[0]);

  await sb.run("devin-status", { stdin: { ...prompt, session_id: "no-devin" }, parentArgv: "/bin/sh" });
  expect(sb.file("sessions/no-devin.json").json<any>().pid).toBe(1);
});

spec("BS-AG-248", "with no machineName in config the blob's machine is the hostname without .local", { ...S0, machineName: null }, async (sb) => {
  await sb.run("devin-status", { stdin: prompt });

  expect(await sb.phone.open(sb.relay.events()[0].blob)).toMatchObject({ machine: hostname().replace(/\.local$/, "") });
});
