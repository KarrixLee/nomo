// WDA: Plan-picker nets (Codex) — Codex's "Implement this plan?" picker fires no hook; the helper
// adjudicates it from the rollout: raise it, resolve it, settle it at its caps, and never flip forever.
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const HOUR = 3_600_000;
const at = new Date().toISOString();
const ev = (type: string, extra: object = {}) => ({ timestamp: at, type: "event_msg", payload: { type, ...extra } });
const finalPlan = {
  timestamp: at, type: "response_item",
  payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: "<proposed_plan>\n1. Do it\n</proposed_plan>" }] },
};
const rollouts = {
  pending: [ev("task_started"), finalPlan, ev("task_complete")],
  resolved: [ev("task_started"), finalPlan, ev("task_complete"), ev("user_message", { message: "go" })],
  incomplete: [ev("task_started"), finalPlan],
};
const codex = (fields: object) => ({ agent: "codex", title: "T", ...fields });
const eventsFor = (sb: { relay: { events(): any[] } }, id: string) => sb.relay.events().filter((e) => e.sessionId === id);

spec("BS-WDA-29", "a verified picker is raised as a prio-1 question, written to disk before it is posted", async (sb) => {
  sb.record("s1", codex({ lastEvent: "working", planPickerVerificationPending: true, transcript: sb.codexRollout("s1", rollouts.pending) }));
  sb.record("s2", codex({ lastEvent: "working", planPickerVerificationPending: true, transcript: sb.codexRollout("s2", rollouts.resolved) }));
  let onDisk: any;
  sb.relay.on("POST /v1/cc/event", (req) => { if (req.json.sessionId === "s1") onDisk = sb.file("sessions/s1.json").json(); return undefined; });
  const t0 = Date.now();
  await sb.helper.sweepOnce({ env: quiet });

  const [post, ...more] = eventsFor(sb, "s1");
  expect(more).toEqual([]);
  expectJson(post, { v: 2, sessionId: "s1", op: "update", prio: 1, ts: expect.any(Number), attentionKind: "userInput", blob: expect.any(String) });
  const blob = await sb.phone.open(post.blob);
  expect(blob).toMatchObject({ status: "needsAttention", agent: "codex", plan: "1. Do it" });
  expect(blob.dbg).toContain("ev:verify cls:pending mk:p");
  expect(onDisk).toMatchObject({ pendingPlanPicker: true, op: "update", prio: 1, lastEvent: "needsAttention", blob: post.blob });
  expect(onDisk.planPickerPendingSince).toBeGreaterThanOrEqual(t0);
  expect(onDisk).not.toHaveProperty("planPickerVerificationPending");

  // Later progress in the rollout: nothing is posted, only the verification marker is dropped.
  expect(eventsFor(sb, "s2")).toEqual([]);
  const s2 = sb.file("sessions/s2.json").json();
  expect(s2).not.toHaveProperty("planPickerVerificationPending");
  expect(s2).not.toHaveProperty("planPickerPendingSince");
  expect(s2).toMatchObject({ lastEvent: "working", op: "update" });
});

spec("BS-WDA-30", "a picker past its 1 h TTL, or a marker unproven after 30 s, settles done with the event time frozen", async (sb) => {
  const now = Date.now();
  const t0 = now - 2 * HOUR;
  sb.record("ttl", codex({ lastEvent: "needsAttention", op: "update", prio: 1, ts: t0, pendingPlanPicker: true, planPickerPendingSince: now - HOUR }));
  const tsOld = now - 31_000;
  sb.record("old", codex({ lastEvent: "working", ts: tsOld, planPickerVerificationPending: true, transcript: sb.codexRollout("old", rollouts.incomplete) }));
  sb.record("young", codex({ lastEvent: "working", ts: now - 10_000, planPickerVerificationPending: true, transcript: sb.codexRollout("young", rollouts.incomplete) }));
  for (const id of ["ttl", "old", "young"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });

  const [ttl, ...more] = eventsFor(sb, "ttl");
  expect(more).toEqual([]);
  expect(ttl).toMatchObject({ op: "done", prio: 0 });
  const blob = await sb.phone.open(ttl.blob);
  expect(blob).toMatchObject({ status: "done", agent: "codex", at: Math.floor(t0 / 1000) });
  expect(blob.dbg).toContain("ev:ttl");
  expect(blob.dbg).toContain("ttl:fire");
  const rec = sb.file("sessions/ttl.json").json();
  expect(rec).toMatchObject({ planPickerSettled: true, op: "done", lastEvent: "done", sentDone: true, blob: ttl.blob });
  expect(rec.ts).toBeGreaterThanOrEqual(now); // the retention clock restarts; the display `at` does not
  for (const k of ["donePending", "pendingPlanPicker", "planPickerPendingSince"]) expect(rec).not.toHaveProperty(k);

  const [settled] = eventsFor(sb, "old");
  expect(settled).toMatchObject({ op: "done", prio: 0 });
  expect(await sb.phone.open(settled.blob)).toMatchObject({ status: "done", at: Math.floor(tsOld / 1000) });
  expect(eventsFor(sb, "young")).toEqual([]);
  expect(sb.file("sessions/young.json").json()).toMatchObject({ planPickerVerificationPending: true });
});

spec("BS-WDA-31", "a settled picker is never re-opened; a recent done is re-raised only with a live owner", async (sb) => {
  const transcript = sb.codexRollout("p", rollouts.pending);
  const done = { lastEvent: "done", op: "done", prio: 0, sentDone: true, ts: Date.now() - 60_000, transcript };
  sb.record("latched", codex({ ...done, planPickerSettled: true }));
  sb.record("open", codex(done));
  sb.record("dead", codex({ ...done, pid: await sb.deadPid() }));
  await sb.helper.sweepOnce({ env: quiet });

  expect(eventsFor(sb, "open").map((e) => `${e.op}/${e.prio}`)).toEqual(["update/1"]);
  expect((await sb.phone.open(eventsFor(sb, "open")[0].blob)).dbg).toContain("ev:recorrect cls:pending mk:p");
  // A dead owner is never resurrected; the reap only ends it.
  expect(eventsFor(sb, "dead").map((e) => e.op)).toEqual(["end"]);

  await sb.helper.sweepOnce({ env: quiet });
  expect(eventsFor(sb, "latched")).toEqual([]);
  expect(sb.file("sessions/latched.json").json()).toMatchObject({ planPickerSettled: true, op: "done" });
});

spec("BS-WDA-32", "a picker the Mac answered (later user_message) becomes a working update without attentionKind", async (sb) => {
  sb.record("s1", codex({
    lastEvent: "needsAttention", op: "update", prio: 1, pendingPlanPicker: true, planPickerPendingSince: Date.now(),
    transcript: sb.codexRollout("s1", rollouts.resolved),
  }));
  const t0 = Date.now();
  await sb.helper.sweepOnce({ env: quiet });

  const [post, ...more] = eventsFor(sb, "s1");
  expect(more).toEqual([]);
  expectJson(post, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  const blob = await sb.phone.open(post.blob);
  expect(blob).toMatchObject({ status: "working", agent: "codex", title: "T" });
  expect(blob.at).toBeGreaterThanOrEqual(Math.floor(t0 / 1000));
  expect(blob.dbg.startsWith(`${PLUGIN_VERSION} ev:resolve cls:resolved`)).toBe(true);
  const rec = sb.file("sessions/s1.json").json();
  expect(rec).toMatchObject({ lastEvent: "working", op: "update", prio: 0, sentDone: false, blob: post.blob });
  expect(rec).not.toHaveProperty("pendingPlanPicker");
  expect(rec).not.toHaveProperty("planPickerPendingSince");
});
