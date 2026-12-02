// HK: Title, model, anchors, markers — what the hook reads off the transcript and the record, and the
// per-turn anchors it caches.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };

const hook = (hook_event_name: string, extra: Record<string, unknown> = {}) =>
  ({ session_id: "s1", hook_event_name, cwd: "/tmp/p", transcript_path: "", ...extra });
const tool = (hook_event_name: string, extra: Record<string, unknown> = {}) =>
  hook(hook_event_name, { tool_name: "Bash", tool_input: { command: "ls" }, ...extra });

/** The last event posted, with its blob opened. */
async function last(sb: Sandbox) {
  const env = sb.relay.events().at(-1);
  return { env, blob: await sb.phone.open(env.blob) };
}
const record = (sb: Sandbox) => sb.file("sessions/s1.json").json();
/** Patch one field of the record on disk, as if an earlier hook had cached it. */
function patchRecord(sb: Sandbox, fields: Record<string, unknown>) {
  sb.write("sessions/s1.json", { ...record(sb), ...fields });
}

spec("BS-HK-28", "title and model near the end of a multi-MB transcript reach the blob; a later empty read keeps both", opts, async (sb) => {
  const filler = { type: "progress", data: "x".repeat(1000) };
  const transcript = sb.claudeTranscript([
    ...Array(3700).fill(filler),
    { type: "assistant", message: { role: "assistant", model: "claude-late-1", content: [{ type: "text", text: "ok" }] } },
    { type: "ai-title", aiTitle: "Late title" },
  ]);
  expect(sb.file(transcript).size).toBeGreaterThan(3_700_000);

  await sb.run("cc-status", { stdin: tool("PreToolUse", { transcript_path: transcript }) });
  expect((await last(sb)).blob).toMatchObject({ title: "Late title", model: "claude-late-1" });

  await sb.run("cc-status", { stdin: tool("PostToolUse", { transcript_path: sb.claudeTranscript([filler], "empty") }) });
  expect((await last(sb)).blob).toMatchObject({ title: "Late title", model: "claude-late-1" });
  expect(record(sb)).toMatchObject({ title: "Late title", model: "claude-late-1" });
});

spec("BS-HK-29", "startedAt is the first timestamped transcript line; a cached sessionStartedAt wins", opts, async (sb) => {
  const transcript = sb.claudeTranscript([
    { type: "last-prompt", prompt: "x" },
    { type: "permission-mode", mode: "default" },
    { type: "user", timestamp: "2026-07-07T16:14:10.165Z", message: { role: "user", content: "hi" } },
    { type: "assistant", timestamp: "2026-07-07T16:15:00.000Z", message: { role: "assistant", content: [] } },
  ]);
  await sb.run("cc-status", { stdin: tool("PreToolUse", { transcript_path: transcript }) });
  expect((await last(sb)).env.startedAt).toBe(1783440850165);
  expect(record(sb).sessionStartedAt).toBe(1783440850165);

  patchRecord(sb, { sessionStartedAt: 1_700_000_000_000 });
  await sb.run("cc-status", { stdin: tool("PostToolUse", { transcript_path: transcript }) });
  expect((await last(sb)).env.startedAt).toBe(1_700_000_000_000);
});

spec("BS-HK-30", "turnStartedAt (seconds) is stamped by a prompt or a non-compact SessionStart and reused otherwise", opts, async (sb) => {
  const t0 = Math.floor(Date.now() / 1000);
  await sb.run("cc-status", { stdin: hook("UserPromptSubmit", { prompt: "hi" }) });
  const stamped = (await last(sb)).blob.turnStartedAt;
  expect(stamped).toBeGreaterThanOrEqual(t0);
  expect(stamped).toBeLessThanOrEqual(Math.floor(Date.now() / 1000));
  expect(record(sb).turnStartedAt).toBe(stamped);

  const old = 1_700_000_000;
  patchRecord(sb, { turnStartedAt: old });
  await sb.run("cc-status", { stdin: tool("PreToolUse") });
  expect((await last(sb)).blob.turnStartedAt).toBe(old);
  await sb.run("cc-status", { stdin: hook("SessionStart", { source: "compact" }) });
  expect((await last(sb)).blob.turnStartedAt).toBe(old);
  expect(record(sb).turnStartedAt).toBe(old);

  await sb.run("cc-status", { stdin: hook("SessionStart", { source: "resume" }) });
  expect((await last(sb)).blob.turnStartedAt).toBeGreaterThanOrEqual(t0);
});

spec("BS-HK-31", "awaitingPrompt marks an opened-but-unprompted session and any other hook drops it", opts, async (sb) => {
  await sb.run("cc-status", { stdin: hook("SessionStart", { source: "startup" }) });
  expect(record(sb).awaitingPrompt).toBe(true);

  await sb.run("cc-status", { stdin: tool("PreToolUse") });
  expect(record(sb)).not.toHaveProperty("awaitingPrompt");

  // A mid-turn compact over a live working record must not expose the turn to the short reap.
  await sb.run("cc-status", { stdin: hook("SessionStart", { source: "compact" }) });
  expect(record(sb)).not.toHaveProperty("awaitingPrompt");

  // A resume over a finished record is back at the empty prompt.
  await sb.run("cc-status", { stdin: hook("Stop") });
  await sb.run("cc-status", { stdin: hook("SessionStart", { source: "resume" }) });
  expect(record(sb).awaitingPrompt).toBe(true);
});

spec("BS-HK-32", "a permission Notification keeps the detail of the needsAttention blob the record last sent", opts, async (sb) => {
  const blob = await sb.phone.seal({ status: "needsAttention", title: "", machine: "Test Mac", label: "proj", detail: "Use Safari" });
  sb.record("s1", { lastEvent: "needsAttention", prio: 1, blob });
  await sb.run("cc-status", { stdin: hook("Notification", { notification_type: "permission_prompt", message: "Claude needs your permission" }) });

  const { env, blob: posted } = await last(sb);
  expect(env.prio).toBe(1);
  expect(posted).toMatchObject({ status: "needsAttention", detail: "Use Safari" });
});
