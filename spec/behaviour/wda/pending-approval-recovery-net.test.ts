// WDA: Pending-approval recovery net — a dropped Codex PermissionRequest / request_user_input hook is
// re-raised from the rollout as needsAttention, once per episode.
import { expect } from "bun:test";
import { expectJson, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const at = new Date().toISOString();
const approval = [
  { timestamp: at, type: "event_msg", payload: { type: "task_started" } },
  { timestamp: at, type: "response_item", payload: { type: "function_call", name: "shell", arguments: "{\"command\":[\"rm\",\"x\"]}", call_id: "c1" } },
  { timestamp: at, type: "event_msg", payload: { type: "exec_approval_request", call_id: "c1", command: ["rm", "x"] } },
];
const question = [
  { timestamp: at, type: "event_msg", payload: { type: "task_started" } },
  { timestamp: at, type: "response_item", payload: {
    type: "function_call", name: "request_user_input", call_id: "c2",
    arguments: JSON.stringify({ questions: [{ header: "Scope", question: "Which files?", options: [{ label: "All" }] }] }),
  } },
];
const codexRow = (transcript: string) => ({ agent: "codex", title: "T", lastEvent: "working", op: "update", prio: 0, transcript });

spec("BS-WDA-27", "an unanswered Codex approval or question in the rollout is raised once as needsAttention", async (sb) => {
  sb.record("s1", codexRow(sb.codexRollout("s1", approval)));
  sb.record("s2", codexRow(sb.codexRollout("s2", question)));
  await sb.helper.sweepOnce({ env: quiet });

  const [a1, ...moreA] = sb.relay.events().filter((e) => e.sessionId === "s1");
  expect(moreA).toEqual([]);
  expectJson(a1, { v: 2, sessionId: "s1", op: "update", prio: 1, ts: expect.any(Number), blob: expect.any(String) });
  expect(await sb.phone.open(a1.blob)).toMatchObject({ status: "needsAttention", title: "T", agent: "codex" });
  const r1 = sb.file("sessions/s1.json").json();
  expect(r1).toMatchObject({ lastEvent: "needsAttention", op: "update", prio: 1, sentDone: false, blob: a1.blob });
  expect(r1).not.toHaveProperty("attentionKind");

  const [q, ...moreQ] = sb.relay.events().filter((e) => e.sessionId === "s2");
  expect(moreQ).toEqual([]);
  expectJson(q, { v: 2, sessionId: "s2", op: "update", prio: 1, ts: expect.any(Number), attentionKind: "userInput", blob: expect.any(String) });
  const qb = await sb.phone.open(q.blob);
  expect(Object.keys(qb).slice(0, 6)).toEqual(["status", "title", "machine", "label", "detail", "agent"]);
  expect(qb.detail).toBe("Scope: Which files?");
  expect(sb.file("sessions/s2.json").json()).toMatchObject({ lastEvent: "needsAttention", prio: 1, attentionKind: "userInput", blob: q.blob });

  // Next sweep: the net does not fire again. (A fresh helper's greet beat may restate the stored blob
  // verbatim — that is the heartbeat, not a second correction.)
  await sb.helper.sweepOnce({ env: quiet });
  for (const [id, first] of [["s1", a1], ["s2", q]] as const) {
    const later = sb.relay.events().filter((e) => e.sessionId === id).slice(1);
    for (const e of later) expect(e.blob).toBe(first.blob);
  }
});

spec("BS-WDA-28", "a failed needsAttention POST leaves the record untouched and is retried next sweep", async (sb) => {
  sb.relay.on("POST /v1/cc/event", { status: 500, json: { error: "boom" } });
  const path = sb.record("s1", codexRow(sb.codexRollout("s1", approval)));
  const before = sb.file(path).text;
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file(path).text).toBe(before);
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events().filter((e) => e.sessionId === "s1").map((e) => `${e.op}/${e.prio}`)).toEqual(["update/1", "update/1"]);
  expect(sb.file(path).text).toBe(before);
});
