// AG: Frame, record and send (Cursor) — envelope ts, outbox hand-over, origin event, privacy.
import { expect } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000001";
const EMAIL = "someone@example.com";
const base = { cursor_version: "2026.08.11", conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"], user_email: EMAIL };
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ ...base, hook_event_name, ...extra });
const PROMPT = ev("beforeSubmitPrompt", { prompt: "Fix the flaky retry test" });
const rec = (sb: Sandbox, id = C) => sb.file(`sessions/${id}.json`).json();
const age = (sb: Sandbox) => sb.write(`sessions/${C}.json`, { ...rec(sb), ts: Date.now() - 16_000 });

/** A confirmed live helper of this version: a process whose command line names cc-watchdog, holding the
 *  pidfile. It never drains, so the frames stay in the outbox to look at. */
function liveHelper(sb: Sandbox): void {
  const helper = sb.liveProcess(`bun ${sb.root}/plugin/dist/cc-watchdog.mjs`);
  sb.write("watchdog.pid", `${helper.pid} ${PLUGIN_VERSION}\n`);
}
const outboxFrames = (sb: Sandbox) => sb.ls("outbox").filter((n) => n.endsWith(".json")).map((n) => sb.file(`outbox/${n}`).json());

spec("BS-AG-137", "the envelope ts never goes at or below the session's last one (lastEnvTs + 1)", async (sb) => {
  const ahead = Date.now() + 3_600_000;
  sb.record(C, { agent: "cursor", turnId: "G0", title: "seeded", lastEnvTs: ahead });
  await sb.run("cursor-status", { stdin: PROMPT });

  const [body] = sb.relay.events();
  expect(body.ts).toBe(ahead + 1);
  expect(rec(sb).lastEnvTs).toBe(ahead + 1);
});

spec("BS-AG-135", "with a confirmed live helper the frame goes into the outbox (agent cursor) and the hook uploads nothing", { helper: true }, async (sb) => {
  liveHelper(sb);
  const r = await sb.run("cursor-status", { stdin: PROMPT });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(sb.relay.requests).toEqual([]);
  const frames = outboxFrames(sb);
  expect(frames).toHaveLength(1);
  const { agent, op, pairingId, body } = frames[0];
  expect([agent, op, pairingId, body.sessionId, body.op]).toEqual(["cursor", "start", TEST_PAIRING.pairingId, C, "start"]);
  expect(rec(sb).lastEnvTs).toBe(body.ts);
});

spec("BS-AG-136", "every later outbox frame names the row's origin event, not the current one", { helper: true }, async (sb) => {
  liveHelper(sb);
  await sb.run("cursor-status", { stdin: PROMPT });
  age(sb);
  await sb.run("cursor-status", { stdin: ev("postToolUse", { tool_name: "Shell" }) });

  const frames = sb.ls("outbox").filter((n) => n.endsWith(".json")).sort().map((n) => sb.file(`outbox/${n}`).json());
  expect(frames.map((f) => [f.op, f.event])).toEqual([["start", "beforeSubmitPrompt"], ["update", "beforeSubmitPrompt"]]);
});

spec("BS-AG-133", "user_email never reaches a request, a blob, a record, the trace, the stamp or any other state file", async (sb) => {
  const fixtures = [
    ev("sessionStart", { is_background_agent: false }), PROMPT,
    ev("postToolUse", { tool_name: "Shell" }), ev("postToolUseFailure", { tool_name: "Shell" }),
    ev("afterShellExecution", { command: "ls" }), ev("afterFileEdit", { file_path: "/tmp/x/api/a.ts" }),
    ev("stop", { status: "completed" }), ev("sessionEnd", { session_id: C, reason: "user_close" }),
  ];
  for (const stdin of fixtures) {
    if (sb.file(`sessions/${C}.json`).exists) age(sb);
    await sb.run("cursor-status", { stdin });
  }
  expect(sb.relay.events().map((e) => e.op)).toEqual(["start", "update", "update", "update", "update", "done", "end"]);

  const leaks = (text: string) => text.includes(EMAIL) || text.includes("user_email");
  for (const req of sb.relay.requests) expect([req.route, leaks(req.text)]).toEqual([req.route, false]);
  for (const e of sb.relay.events()) expect(leaks(await sb.phone.openText(e.blob))).toBe(false);
  const files = (readdirSync(sb.ccDir, { recursive: true }) as string[]).filter((f) => statSync(join(sb.ccDir, f)).isFile());
  expect(files).toContain("session-trace.log");
  expect(files).toContain("last-hook-cursor");
  for (const f of files) expect([f, leaks(readFileSync(join(sb.ccDir, f), "utf8"))]).toEqual([f, false]);
});
