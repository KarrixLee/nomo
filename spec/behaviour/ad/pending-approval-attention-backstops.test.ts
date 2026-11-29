// AD: Pending-approval / attention backstops — the helper re-raises needsAttention a dropped hook never sent.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
// Discovery reads the whole Mac's process table, so a Codex TUI from another case (or the developer's own)
// can surface as a codex-pid-* row on this sweep. Only this case's sessions count.
const ours = (sb: Sandbox) => sb.relay.events().filter((e) => !String(e.sessionId).startsWith("codex-pid-"));

const event = (type: string, extra: object = {}) => ({ type: "event_msg", payload: { type, ...extra } });
const askUser = (args: string) => ({ type: "response_item", payload: { type: "function_call", name: "request_user_input", call_id: "call_1", arguments: args } });

spec("BS-AD-10", "a Codex rollout ending on an approval request or a request_user_input call raises needsAttention once", async (sb) => {
  const head = (id: string) => [{ type: "session_meta", payload: { id } }, event("task_started", { turn_id: "t1" })];
  const approval = event("exec_approval_request", { call_id: "call_1", command: ["rm", "-rf", "x"] });
  const cases = {
    pending: sb.codexRollout("c1", [...head("c1"), approval, event("token_count", { info: null })]),
    resolved: sb.codexRollout("c2", [...head("c2"), approval, event("exec_command_end", { call_id: "call_1", exit_code: 0 })]),
    question: sb.codexRollout("c3", [...head("c3"), askUser(JSON.stringify({ questions: [{ header: "Pick", question: "Which  one?", options: [] }] }))]),
  };
  sb.record("c1", { agent: "codex", transcript: cases.pending, title: "T" });
  sb.record("c2", { agent: "codex", transcript: cases.resolved, title: "T" });
  sb.record("c3", { agent: "codex", transcript: cases.question, title: "T" });
  await sb.helper.sweepOnce({ env: quiet });

  const bySession = Object.fromEntries(ours(sb).map((e) => [e.sessionId, e]));
  expect(Object.keys(bySession).sort()).toEqual(["c1", "c3"]);
  expect(bySession.c1).toMatchObject({ op: "update", prio: 1 });
  expect(bySession.c1).not.toHaveProperty("attentionKind");
  const approvalBlob = await sb.phone.open(bySession.c1.blob);
  expect(approvalBlob).toMatchObject({ status: "needsAttention", agent: "codex" });
  expect(approvalBlob).not.toHaveProperty("detail");
  expect(bySession.c3).toMatchObject({ op: "update", prio: 1, attentionKind: "userInput" });
  expect(await sb.phone.open(bySession.c3.blob)).toMatchObject({ status: "needsAttention", detail: "Pick: Which one?", agent: "codex" });
  expect(sb.file("sessions/c1.json").json()).toMatchObject({ lastEvent: "needsAttention", prio: 1 });
  expect(sb.file("sessions/c3.json").json()).toMatchObject({ lastEvent: "needsAttention", attentionKind: "userInput" });

  // Fire once per episode: the next sweep only heartbeats the stored frame (same sealed blob), it does
  // not detect the episode again.
  await sb.helper.sweepOnce({ env: quiet });
  for (const e of ours(sb).slice(2)) expect(e.blob).toBe(bySession[e.sessionId].blob);
});

spec("BS-AD-11", "a Claude transcript parked on an unanswered AskUserQuestion raises needsAttention; answered, Bash or sidechain do not", async (sb) => {
  const ask = (id: string, name: string, extra: object = {}) => ({ type: "assistant", ...extra, message: { role: "assistant", content: [{ type: "tool_use", id, name, input: {} }] } });
  const result = (id: string) => ({ type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: "A" }] } });
  const prompt = { type: "user", message: { role: "user", content: "Help me choose" } };
  const transcripts = {
    pending: sb.claudeTranscript([prompt, ask("toolu_1", "AskUserQuestion")], "pending"),
    answered: sb.claudeTranscript([prompt, ask("toolu_1", "AskUserQuestion"), result("toolu_1")], "answered"),
    bash: sb.claudeTranscript([prompt, ask("toolu_2", "Bash")], "bash"),
    sidechain: sb.claudeTranscript([prompt, ask("toolu_3", "AskUserQuestion", { isSidechain: true })], "sidechain"),
  };
  for (const [id, transcript] of Object.entries(transcripts)) sb.record(id, { transcript, title: "T" });
  await sb.helper.sweepOnce({ env: quiet });

  const events = ours(sb);
  expect(events.map((e) => `${e.sessionId}:${e.op}/${e.prio}`)).toEqual(["pending:update/1"]);
  const blob = await sb.phone.open(events[0].blob);
  expect(blob).toMatchObject({ status: "needsAttention", title: "T" });
  expect(blob).not.toHaveProperty("agent");
});
