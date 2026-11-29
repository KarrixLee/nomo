// HK: Phone interrupt (Claude hook-flag) — a fresh `sessions/<id>.interrupt` makes the next tool hook
// print the stop line, report the turn as done, and keep the flag for the rest of the message.
import { expect } from "bun:test";
import { join } from "node:path";
import { ENGINE, PLUGIN, type Sandbox, spec } from "../../harness";

const PRE_LINE = '{"continue":false,"stopReason":"Interrupted from Nomo","hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Interrupted from Nomo"}}\n';
const POST_LINE = '{"continue":false,"stopReason":"Interrupted from Nomo"}\n';
const opts = { env: { NOMO_OUTBOX: "0" } };

const hook = (hook_event_name: string, extra: Record<string, unknown> = {}) =>
  ({ session_id: "s1", hook_event_name, cwd: "/tmp/p", transcript_path: "", ...extra });
const tool = (hook_event_name: string) => hook(hook_event_name, { tool_name: "Bash", tool_input: { command: "ls" } });
const setFlag = (sb: Sandbox, at = Date.now()) => sb.write("sessions/s1.interrupt", { at });

/** The last event posted, with its blob opened. */
async function lastEvent(sb: Sandbox) {
  const env = sb.relay.events().at(-1);
  return { env, blob: await sb.phone.open(env.blob) };
}

spec("BS-HK-14", "an interrupted tool hook prints the exact stop line, posts a plain done, and keeps the flag", opts, async (sb) => {
  sb.record("s1");
  setFlag(sb);
  // A live hold must not swallow it: an interrupted event is a turn end, and turn ends never yield.
  sb.write("sessions/s1.hold", { blob: "x", at: Date.now(), pid: sb.livePid() });

  const pre = await sb.run("cc-status", { stdin: tool("PreToolUse") });
  expect(pre.exitCode).toBe(0);
  expect(pre.stdout).toBe(PRE_LINE);
  const { env, blob } = await lastEvent(sb);
  expect(env).toMatchObject({ op: "done", prio: 0 });
  expect(blob.status).toBe("done");
  expect(blob).not.toHaveProperty("detail");
  expect(sb.file("sessions/s1.interrupt").exists).toBe(true);

  for (const name of ["PostToolUse", "PostToolUseFailure"]) {
    const r = await sb.run("cc-status", { stdin: tool(name) });
    expect(r.stdout).toBe(POST_LINE);
    expect((await lastEvent(sb)).env.op).toBe("done");
  }
  expect(sb.relay.events()).toHaveLength(3);
  expect(sb.file("sessions/s1.interrupt").exists).toBe(true);

  // Not a tool boundary: no line (and a turn start retires the flag, see BS-HK-15).
  const ups = await sb.run("cc-status", { stdin: hook("UserPromptSubmit", { prompt: "go on" }) });
  expect(ups.stdout).toBe("");
});

spec("BS-HK-15", "turn boundaries clear the flag; a Stop with a background subagent in flight keeps it", opts, async (sb) => {
  sb.record("s1");
  for (const event of [hook("UserPromptSubmit", { prompt: "hi" }), hook("StopFailure"), hook("Stop"), hook("SessionEnd")]) {
    setFlag(sb);
    const r = await sb.run("cc-status", { stdin: event });
    expect(r.stdout).toBe("");
    expect(sb.file("sessions/s1.interrupt").exists).toBe(false);
  }

  sb.record("s1");
  setFlag(sb);
  const bg = await sb.run("cc-status", { stdin: hook("Stop", { background_tasks: [{ type: "subagent", status: "running" }] }) });
  expect(bg.stdout).toBe("");
  expect(sb.file("sessions/s1.interrupt").exists).toBe(true);
});

spec("BS-HK-16", "a flag older than one hour is ignored: no line, an ordinary working update", opts, async (sb) => {
  sb.record("s1");
  setFlag(sb, Date.now() - 3_600_001);
  const r = await sb.run("cc-status", { stdin: tool("PreToolUse") });

  expect(r.stdout).toBe("");
  const { env, blob } = await lastEvent(sb);
  expect(env).toMatchObject({ op: "update", prio: 0 });
  expect(blob.status).toBe("working");
});

// The read end of the hook's stdout is closed before the entry starts, so its one write meets EPIPE.
// ponytail: the argv mirrors spec/harness/engine.ts entryArgv (not exported); export it to drop this.
const entryArgv = (entry: string) => ENGINE === "ts"
  ? [join(PLUGIN, "scripts", "run.sh"), join(PLUGIN, "dist", `${entry}.mjs`)]
  : [join(PLUGIN, "scripts", "run.sh"), entry];
const CLOSED_STDOUT = "pipe(R, W) or exit 120; close R; open(STDOUT, '>&', \\*W) or exit 121; close W; exec { $ARGV[0] } @ARGV; exit 122";

spec("BS-HK-17", "with the stdout reader gone (EPIPE) the interrupted hook still exits 0 and records the done", { ...opts, entries: ["cc-status"] }, async (sb) => {
  sb.record("s1");
  setFlag(sb);
  const r = await sb.exec(["/usr/bin/perl", "-e", CLOSED_STDOUT, ...entryArgv("cc-status")], { stdin: tool("PreToolUse") });

  expect(r.exitCode).toBe(0);
  expect((await lastEvent(sb)).env.op).toBe("done");
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "done", sentDone: true });
});

spec("BS-HK-18", "SessionEnd removes the record, the hold marker and the interrupt flag, and posts an end with a blob", opts, async (sb) => {
  sb.record("s1");
  sb.write("sessions/s1.hold", { blob: "x", at: Date.now(), pid: sb.livePid() });
  setFlag(sb);
  await sb.run("cc-status", { stdin: hook("SessionEnd") });

  expect(sb.ls("sessions")).toEqual([]);
  const { env, blob } = await lastEvent(sb);
  expect(env.op).toBe("end");
  expect(blob.status).toBe("done");
});
