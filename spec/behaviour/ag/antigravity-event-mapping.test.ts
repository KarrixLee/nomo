// AG: Antigravity event mapping (src/core/antigravity.ts) — event → kind, conversation id, workspace,
// owner pid, and the planAntigravity state machine, all seen from the status entry's outside.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { jsonl, spec } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const AGY = { entries: ["antigravity-status"], env: { NOMO_OUTBOX: "0" } };
const payload = (extra: Record<string, unknown> = {}) => ({ conversationId: CONV, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro", ...extra });

spec("BS-AG-158", "SessionStart only stamps: no row, no request", AGY, async (sb) => {
  const t0 = Date.now();
  const r = await sb.run("antigravity-status", { args: ["SessionStart"], stdin: payload() });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(Number(sb.file("last-hook-antigravity").text)).toBeGreaterThanOrEqual(t0);
  expect(sb.file(`sessions/${CONV}.json`).exists).toBe(false);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-159", "garbage stdin or an unsafe conversation id is dropped before the stamp", AGY, async (sb) => {
  for (const stdin of ["", "not json", "[]", "null", JSON.stringify({ conversationId: "../x" })]) {
    const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin });
    expect([stdin, r.exitCode, r.stdout]).toEqual([stdin, 0, ""]);
  }
  expect(sb.file("last-hook-antigravity").exists).toBe(false);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-161", "a working row's keep-alive is throttled for 15 s, then re-sent with the same turn anchor", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity", turnStartedAt: 1_700_000_000, ts: Date.now() - 1_000 });
  await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload() });
  expect(sb.relay.events()).toHaveLength(0);

  sb.record(CONV, { agent: "antigravity", turnStartedAt: 1_700_000_000, ts: Date.now() - 20_000 });
  await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload() });
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0]).toMatchObject({ op: "update", prio: 0 });
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "working", turnStartedAt: 1_700_000_000 });
  expect(sb.file(`sessions/${CONV}.json`).json()).toMatchObject({ turnStartedAt: 1_700_000_000 });
});

spec("BS-AG-162", "Stop sends done once; a second Stop adds nothing unless the done is still pending", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity", turnStartedAt: 1_700_000_000 });
  await sb.run("antigravity-status", { args: ["Stop"], stdin: payload() });
  expect(sb.relay.events().map((e) => e.op)).toEqual(["done"]);
  expect(await sb.phone.open(sb.relay.events()[0].blob)).toMatchObject({ status: "done" });
  expect(sb.file(`sessions/${CONV}.json`).json()).toMatchObject({ op: "done", lastEvent: "done" });

  await sb.run("antigravity-status", { args: ["Stop"], stdin: payload() });
  expect(sb.relay.events()).toHaveLength(1);

  sb.record(CONV, { agent: "antigravity", op: "done", lastEvent: "done", donePending: true, turnStartedAt: 1_700_000_000 });
  await sb.run("antigravity-status", { args: ["Stop"], stdin: payload() });
  expect(sb.relay.events().map((e) => e.op)).toEqual(["done", "done"]);
});

spec("BS-AG-163", "a done row ignores keep-alives; PreInvocation opens a new turn with a fresh anchor", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity", op: "done", lastEvent: "done", turnStartedAt: 1_700_000_000, ts: Date.now() - 60_000 });
  for (const ev of ["PostInvocation", "PostToolUse"]) await sb.run("antigravity-status", { args: [ev], stdin: payload() });
  expect(sb.relay.events()).toHaveLength(0);

  const t0 = Math.floor(Date.now() / 1000);
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload() });
  const t1 = Math.floor(Date.now() / 1000);
  const events = sb.relay.events();
  expect(events.map((e) => e.op)).toEqual(["update"]);
  const blob = await sb.phone.open(events[0].blob);
  expect(blob.status).toBe("working");
  expect(blob.turnStartedAt).toBeGreaterThanOrEqual(t0);
  expect(blob.turnStartedAt).toBeLessThanOrEqual(t1);
});

spec("BS-AG-164", "argv names the event; a payload-shape fallback never creates a row, PreToolUse is not a status event", AGY, async (sb) => {
  await sb.run("antigravity-status", { stdin: { conversationId: CONV, invocationNum: 0 } });
  expect(sb.file(`sessions/${CONV}.json`).exists).toBe(false);

  sb.write("last-hook-antigravity", "0");
  const r = await sb.run("antigravity-status", { args: ["PreToolUse"], stdin: payload() });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(Number(sb.file("last-hook-antigravity").text)).toBeGreaterThan(0); // stamp only
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-182", "title: Antigravity's DB title, else the transcript's first prompt, else the workspace folder", AGY, async (sb) => {
  const cli = sb.path("~/.gemini/antigravity-cli");
  // (a) the CLI's conversation_summaries.db, found through a transcript under its data dir
  const a = "aaaaaaaa-0000-4000-8000-00000000000a";
  sb.write(`${cli}/brain/${a}/transcript_full.jsonl`, "");
  const db = `${cli}/conversation_summaries.db`;
  const made = spawnSync("/usr/bin/sqlite3", [db, `create table conversation_summaries(conversation_id text, title text); insert into conversation_summaries values('${a}','Fix the CLI');`]);
  expect(made.status).toBe(0);
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: { conversationId: a, transcriptPath: `${cli}/brain/${a}/transcript_full.jsonl` } });

  // (b) no title in any DB: the first USER_INPUT line of the transcript
  const b = "bbbbbbbb-0000-4000-8000-00000000000b";
  const tb = sb.write(`${cli}/brain/${b}/transcript_full.jsonl`, jsonl([{ type: "USER_INPUT", content: "<USER_REQUEST>\nRename the parser module\n</USER_REQUEST>" }]));
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: { conversationId: b, transcriptPath: tb } });

  // (c) neither: the workspace folder's name, the file:// URI decoded
  const c = "cccccccc-0000-4000-8000-00000000000c";
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: { conversationId: c, workspacePaths: ["file:///Users/x/My%20Proj"] } });

  const titles = await Promise.all(sb.relay.events().map(async (e) => [e.sessionId, (await sb.phone.open(e.blob)).title]));
  expect(titles).toEqual([[a, "Fix the CLI"], [b, "Rename the parser module"], [c, "My Proj"]]);
  expect(sb.file(`sessions/${c}.json`).json()).toMatchObject({ cwd: "/Users/x/My Proj" });
});

spec("BS-AG-183", "owner pid: the wrapper's live NOMO_HOOK_PPID, else the ancestor walk, else 1; a dead owner is replaced", AGY, async (sb) => {
  const live = sb.liveProcess();
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload(), env: { NOMO_HOOK_PPID: String(live.pid) } });
  expect(sb.file(`sessions/${CONV}.json`).json()).toMatchObject({ pid: live.pid });

  const dead = await sb.deadPid();
  for (const [i, ppid] of ["1", "12x", String(dead)].entries()) {
    // Under an `agy` process the ancestor walk names it…
    const conv = `agy0000${i}-0000-4000-8000-000000000000`;
    const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ conversationId: conv }), env: { NOMO_HOOK_PPID: ppid }, parentArgv: "/opt/agy/bin/agy" });
    expect([ppid, sb.file(`sessions/${conv}.json`).json<{ pid: number }>().pid]).toEqual([ppid, r.ppid]);
    // …and with no Antigravity process above the hook, the owner is the always-alive pid 1.
    const lone = `lone000${i}-0000-4000-8000-000000000000`;
    await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ conversationId: lone }), env: { NOMO_HOOK_PPID: ppid } });
    expect([ppid, sb.file(`sessions/${lone}.json`).json<{ pid: number }>().pid]).toEqual([ppid, 1]);
  }

  // The conversation resumed in a new process: the dead owner gives way to the live hook parent.
  const next = sb.liveProcess();
  sb.record(CONV, { agent: "antigravity", pid: dead, ts: Date.now() - 20_000 });
  await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload(), env: { NOMO_HOOK_PPID: String(next.pid) } });
  expect(sb.file(`sessions/${CONV}.json`).json()).toMatchObject({ pid: next.pid });
});
