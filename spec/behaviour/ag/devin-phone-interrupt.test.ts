// AG: Phone Interrupt (src/core/devin.ts) — a fresh `<id>.interrupt` flag makes PostToolUse print Devin's stop line.
import { expect } from "bun:test";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0" } };
const ID = "brawny-shirt";
const STOP_LINE = '{"continue":false,"stopReason":"Interrupted from Nomo"}\n';
const tool = (id = ID) => ({ hook_event_name: "PostToolUse", session_id: id, prompt_id: "p1", tool_name: "exec", tool_input: { command: "ls" } });
const devinRow = (sb: any, id = ID) => sb.record(id, { agent: "devin", turnId: "p1", turnStartedAt: Math.floor(Date.now() / 1000) - 30 });

spec("BS-AG-242", "an interrupt flag makes PostToolUse print the exact stop line, report the turn done once, and keep the flag", S0, async (sb) => {
  devinRow(sb);
  sb.write(`sessions/${ID}.interrupt`, { at: Date.now() });
  const r = await sb.run("devin-status", { stdin: tool() });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe(STOP_LINE);
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0]).toMatchObject({ op: "done", sessionId: ID });
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "done" });
  expect(sb.file(`sessions/${ID}.interrupt`).exists).toBe(true);

  // A parallel tool of the same message stops too, but sends no second done.
  const again = await sb.run("devin-status", { stdin: tool() });
  expect(again.stdout).toBe(STOP_LINE);
  expect(sb.relay.events()).toHaveLength(1);

  // The reader is gone before the line is written (EPIPE): still exit 0.
  devinRow(sb, "closed-pipe");
  sb.write("sessions/closed-pipe.interrupt", { at: Date.now() });
  const code = join(sb.root, "code");
  const sh = `{ '${PLUGIN}/scripts/run.sh' '${PLUGIN}/dist/devin-status.mjs'; echo $? > '${code}'; } | true`;
  await sb.exec(["/bin/sh", "-c", sh], { stdin: tool("closed-pipe") });
  expect(sb.file(code).text).toBe("0\n");
});

spec("BS-AG-243", "a flag older than an hour is ignored: PostToolUse prints nothing", S0, async (sb) => {
  devinRow(sb);
  sb.write(`sessions/${ID}.interrupt`, { at: Date.now() - 3_600_001 });
  const r = await sb.run("devin-status", { stdin: tool() });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
});

spec("BS-AG-245", "the stop line is printed even unpaired, with no request", { ...S0, paired: false }, async (sb) => {
  sb.write(`sessions/${ID}.interrupt`, { at: Date.now() });
  const r = await sb.run("devin-status", { stdin: tool() });

  expect(r.stdout).toBe(STOP_LINE);
  expect(sb.relay.requests).toEqual([]);
});
