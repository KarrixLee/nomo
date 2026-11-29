// AD: Interrupt detection — the helper reads the transcript tail and closes an interrupted turn with a done.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
// Discovery reads the whole Mac's process table, so a Codex TUI from another case (or the developer's own)
// can surface as a codex-pid-* row on this sweep. Only this case's sessions count.
const ours = (sb: Sandbox) => sb.relay.events().filter((e) => !String(e.sessionId).startsWith("codex-pid-"));
const silent = () => Date.now() - 30_000; // a working session quiet past the 20 s gate

const user = (content: unknown) => ({ type: "user", message: { role: "user", content } });
const assistant = (text: string) => ({ type: "assistant", message: { role: "assistant", content: [{ type: "text", text }] } });
const event = (type: string, extra: object = {}) => ({ type: "event_msg", payload: { type, ...extra } });

spec("BS-AD-08", "a Claude turn whose last user row is the interrupt marker is closed; the phrase inside a tool_result is not", async (sb) => {
  const interrupted = sb.claudeTranscript([
    user("Fix it"),
    assistant("On it"),
    user([{ type: "text", text: "[Request interrupted by user for tool use]" }]),
    { type: "system", subtype: "local_command", content: "bookkeeping" },
  ], "interrupted");
  const quoted = sb.claudeTranscript([
    user("Fix it"),
    user([{ type: "tool_result", tool_use_id: "toolu_1", content: "[Request interrupted by user for tool use]" }]),
    { type: "system", subtype: "local_command", content: "bookkeeping" },
  ], "quoted");
  sb.record("s1", { transcript: interrupted, title: "T", ts: silent() });
  sb.record("s2", { transcript: quoted, title: "T", ts: silent() });
  await sb.helper.sweepOnce({ env: quiet });

  const events = ours(sb);
  expect(events.map((e) => `${e.sessionId}:${e.op}/${e.prio}`)).toEqual(["s1:done/0"]);
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "done", title: "T" });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ lastEvent: "done", sentDone: true, op: "done" });
  expect(sb.file("sessions/s2.json").json()).toMatchObject({ lastEvent: "working" });
});

spec("BS-AD-09", "a Codex turn whose last lifecycle event is turn_aborted is closed; a later task_started is not", async (sb) => {
  const aborted = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1" } },
    event("task_started", { turn_id: "t1" }),
    event("turn_aborted", { reason: "interrupted" }),
    event("token_count", { info: null }),
  ]);
  const resumed = sb.codexRollout("c2", [
    { type: "session_meta", payload: { id: "c2" } },
    event("task_started", { turn_id: "t1" }),
    event("turn_aborted", { reason: "interrupted" }),
    event("task_started", { turn_id: "t2" }),
  ]);
  sb.record("c1", { agent: "codex", transcript: aborted, title: "T", ts: silent() });
  sb.record("c2", { agent: "codex", transcript: resumed, title: "T", ts: silent() });
  await sb.helper.sweepOnce({ env: quiet });

  const events = ours(sb);
  expect(events.map((e) => `${e.sessionId}:${e.op}/${e.prio}`)).toEqual(["c1:done/0"]);
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "done", title: "T", agent: "codex" });
});
