// AD: Codex Plan-mode picker — a completed <proposed_plan> turn waits on the user instead of reading done.
import { expect } from "bun:test";
import { appendFileSync, rmSync } from "node:fs";
import { jsonl, spec, type Sandbox } from "../../harness";

const direct = { env: { NOMO_OUTBOX: "0" } };
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
// Discovery reads the whole Mac's process table, so a Codex TUI from another case (or the developer's own)
// can surface as a codex-pid-* row on this sweep. Only this case's sessions count.
const ours = (sb: Sandbox) => sb.relay.events().filter((e) => !String(e.sessionId).startsWith("codex-pid-"));

const event = (type: string, extra: object = {}) => ({ type: "event_msg", payload: { type, ...extra } });
const finalAnswer = (text: string) => ({ type: "response_item", payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text }] } });
const turn = (id: string, answer: string, closed = true) => [
  { type: "session_meta", payload: { id, cwd: "/nonexistent/proj" } },
  event("task_started", { turn_id: "t1" }),
  event("user_message", { message: "Plan the ship" }),
  finalAnswer(answer),
  ...(closed ? [event("task_complete", { turn_id: "t1" })] : []),
];
const PLAN = "<proposed_plan>\n# Ship\n</proposed_plan>";

spec("BS-AD-12", "a final <proposed_plan> + task_complete is a pending plan wait; later progress resolves it; a dead pid or broken wrapper never waits", { ...direct, timeoutMs: 45_000 }, async (sb) => {
  const stop = (id: string, transcript_path: string) => sb.run("codex-status", {
    parentArgv: "codex", // the live Codex TUI that runs the hook (the plan probe needs a live pid)
    stdin: { session_id: id, hook_event_name: "Stop", turn_id: "t1", cwd: "/nonexistent/proj", transcript_path },
  });
  const pendingRollout = sb.codexRollout("p1", turn("p1", PLAN));
  await stop("p1", pendingRollout);
  await stop("p2", sb.codexRollout("p2", turn("p2", "<proposed_plan>\n# Ship\n")));
  await stop("p3", sb.codexRollout("p3", turn("p3", PLAN, false)));

  const byId = Object.fromEntries(ours(sb).map((e) => [e.sessionId, e]));
  // Exact wrapper + task_complete: needsAttention, userInput, plan markdown without the tags.
  expect(byId.p1).toMatchObject({ op: "update", prio: 1, attentionKind: "userInput" });
  expect(await sb.phone.open(byId.p1.blob)).toMatchObject({ status: "needsAttention", agent: "codex", plan: "# Ship" });
  // No closing tag: an ordinary done.
  expect(byId.p2).toMatchObject({ op: "done", prio: 0 });
  expect(await sb.phone.open(byId.p2.blob)).not.toHaveProperty("plan");
  // Wrapper written but task_complete not yet: stays working, the helper settles it later.
  expect(byId.p3).toMatchObject({ op: "update", prio: 0 });
  expect(await sb.phone.open(byId.p3.blob)).toMatchObject({ status: "working" });

  // The user answers the picker at the Mac (a later task_started): the helper resolves the wait.
  let seen = ours(sb).length;
  const live = sb.livePid();
  const rec = sb.file("sessions/p1.json").json();
  sb.write("sessions/p1.json", { ...rec, pid: live });
  appendFileSync(pendingRollout, jsonl([event("task_started", { turn_id: "t2" })]));
  for (const id of ["p2", "p3"]) rmSync(sb.path(`sessions/${id}.json`));
  await sb.helper.sweepOnce({ env: quiet });
  const [resolved, ...more] = ours(sb).slice(seen);
  expect(more).toEqual([]);
  expect(resolved).toMatchObject({ sessionId: "p1", op: "update", prio: 0 });
  expect(resolved).not.toHaveProperty("attentionKind");
  const resolvedBlob = await sb.phone.open(resolved.blob);
  expect(resolvedBlob).toMatchObject({ status: "working" });
  expect(resolvedBlob).not.toHaveProperty("plan");

  // A done row whose rollout still shows the pending picker: re-opened only while its pid lives.
  seen = ours(sb).length;
  const doneRow = { agent: "codex", lastEvent: "done", op: "done", sentDone: true, prio: 0, title: "T" };
  sb.record("live", { ...doneRow, transcript: sb.codexRollout("live", turn("live", PLAN)) });
  sb.record("dead", { ...doneRow, pid: await sb.deadPid(), transcript: sb.codexRollout("dead", turn("dead", PLAN)) });
  rmSync(sb.path("sessions/p1.json"));
  await sb.helper.sweepOnce({ env: quiet });
  const after = Object.fromEntries(ours(sb).slice(seen).map((e) => [e.sessionId, e]));
  expect(Object.keys(after).sort()).toEqual(["dead", "live"]);
  expect(after.live).toMatchObject({ op: "update", prio: 1, attentionKind: "userInput" });
  expect(await sb.phone.open(after.live.blob)).toMatchObject({ status: "needsAttention", plan: "# Ship" });
  expect(after.dead).toMatchObject({ op: "end" });
  expect(after.dead).not.toHaveProperty("blob");
});
