// HK: codex-notify (turn-complete backstop) — Codex's `notify` payload (the LAST argv) posts a done the
// status hooks may have dropped, but never double-sends one they delivered.
import { expect } from "bun:test";
import { expectRecentMs, PLUGIN_VERSION, type Sandbox, spec } from "../../harness";

const now0 = { env: { NOMO_NOTIFY_DEFER_MS: "0" } };

const payload = (thread: string, turn = "u1", extra: Record<string, unknown> = {}) => JSON.stringify({
  type: "agent-turn-complete", "thread-id": thread, "turn-id": turn, cwd: "/tmp/p", "input-messages": ["Fix the bug"], ...extra,
});
const notify = (sb: Sandbox, arg: string, env?: Record<string, string>) => sb.run("codex-notify", { args: [arg], ...(env ? { env } : {}) });

/** A Codex record an earlier status hook wrote for `id`. */
const codexRecord = (sb: Sandbox, id: string, fields: Record<string, unknown> = {}) =>
  sb.record(id, { agent: "codex", turnId: "u1", ...fields });

/** A rollout whose last turn ended on a final <proposed_plan>, completed or not. */
function planRollout(sb: Sandbox, id: string, completed: boolean): string {
  return sb.codexRollout(id, [
    { type: "event_msg", payload: { type: "task_started" } },
    { type: "response_item", payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: "<proposed_plan>\nImplement it.\n</proposed_plan>" }] } },
    ...(completed ? [{ type: "event_msg", payload: { type: "task_complete" } }] : []),
  ]);
}

spec("BS-HK-60", "with no record, notify posts a Codex done titled from the input messages, tracks it, and settles it on 2xx", { ...now0, entries: ["codex-notify"] }, async (sb) => {
  const t0 = Date.now();
  const r = await notify(sb, payload("t1"));

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  const [post] = sb.relay.find("POST /v1/cc/event");
  expect(post!.headers).toMatchObject({ "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on" });
  const env = post!.json;
  expect(env).toMatchObject({ v: 2, sessionId: "t1", op: "done", prio: 0 });
  const blob = await sb.phone.open(env.blob);
  expect(blob).toMatchObject({ status: "done", agent: "codex", title: "Fix the bug", label: "p" });
  expect(blob.dbg).toMatch(/^\S+ ev:notify cls:\S+ mk:0 dq:na\(na\) ttl:- by:n$/);
  const rec = sb.file("sessions/t1.json").json();
  expect(rec).toMatchObject({ agent: "codex", turnId: "u1", op: "done", sentDone: true, title: "Fix the bug" });
  expect(rec).not.toHaveProperty("donePending");
  expectRecentMs(Number(sb.file("last-send").text), t0);
  expect(sb.trace("plan-picker").at(-1)).toMatchObject({ sessionId: "t1", source: "notify", marker: "none", doneBy: "notify" });

  // The session_index thread_name outranks the input messages. The record's folder pin wins over the
  // payload cwd, and its ts is the wall clock even when the record's lastEnvTs is ahead.
  sb.write(`${sb.codexHome}/session_index.jsonl`, `${JSON.stringify({ id: "t2", thread_name: "Widget perf work", updated_at: "2026-07-08T00:00:00Z" })}\n`);
  const ahead = Date.now() + 60_000;
  codexRecord(sb, "t2", { label: "proj", folderKey: "0123456789ab", lastEnvTs: ahead });
  const t1 = Date.now();
  await notify(sb, payload("t2"));
  const env2 = sb.relay.events().at(-1);
  expectRecentMs(env2.ts, t1);
  expect(await sb.phone.open(env2.blob)).toMatchObject({ title: "Widget perf work", label: "proj", folderKey: "0123456789ab" });

  // Free mode: tracked locally, never posted, and the done is settled.
  sb.write("free-mode", String(Date.now()));
  await notify(sb, payload("t3"));
  expect(sb.relay.events()).toHaveLength(2);
  const free = sb.file("sessions/t3.json").json();
  expect(free).toMatchObject({ op: "done", sentDone: true });
  expect(free).not.toHaveProperty("donePending");
});

spec("BS-HK-61", "notify ignores anything but an agent-turn-complete with a thread id", { ...now0, entries: ["codex-notify"] }, async (sb) => {
  for (const arg of [JSON.stringify({ type: "other", "thread-id": "t1" }), payload(""), "not json{"]) {
    const r = await notify(sb, arg);
    expect(r.exitCode).toBe(0);
    expect(r.stdout).toBe("");
  }
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-HK-62", "a record that already finished this turn, awaits plan verification, or moved to another turn is left alone", { ...now0, entries: ["codex-notify"] }, async (sb) => {
  const guards: Record<string, unknown>[] = [{ sentDone: true, op: "done" }, { planPickerVerificationPending: true }, { turnId: "other" }];
  for (const [i, fields] of guards.entries()) {
    codexRecord(sb, `t${i}`, fields);
    const before = sb.file(`sessions/t${i}.json`).text;
    await notify(sb, payload(`t${i}`));
    expect(sb.file(`sessions/t${i}.json`).text).toBe(before);
  }
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-HK-63", "notify waits NOMO_NOTIFY_DEFER_MS and bails if the Stop hook delivered the done meanwhile", async (sb) => {
  const DEFER = 5000;
  const env = { NOMO_NOTIFY_DEFER_MS: String(DEFER) };
  // Both start together: t1's Stop hook lands during the wait, t2's never does.
  const racing = sb.start("codex-notify", { args: [payload("t1")], env });
  const quiet = sb.start("codex-notify", { args: [payload("t2")], env });
  await Bun.sleep(1500); // well after the notify's first read, well inside its wait
  codexRecord(sb, "t1", { sentDone: true, op: "done", lastEvent: "done" });
  const [r1, r2] = await Promise.all([racing.done, quiet.done]);

  expect([r1.exitCode, r2.exitCode]).toEqual([0, 0]);
  expect(r1.ms).toBeGreaterThanOrEqual(DEFER); // it bailed after the wait, not before
  expect(r2.ms).toBeGreaterThanOrEqual(DEFER);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["t2"]);
});

spec("BS-HK-64", "notify on a pending Plan picker raises a userInput attention; an unfinished plan leaves the verification marker", { ...now0, entries: ["codex-notify"] }, async (sb) => {
  codexRecord(sb, "p1", { transcript: planRollout(sb, "p1", true) });
  await notify(sb, payload("p1"));
  const pending = sb.relay.events().at(-1);
  expect(pending).toMatchObject({ sessionId: "p1", op: "update", prio: 1, attentionKind: "userInput" });
  const blob = await sb.phone.open(pending.blob);
  expect(blob).toMatchObject({ status: "needsAttention", agent: "codex", plan: "Implement it." });
  expect(blob.dbg).toMatch(/ ev:notify cls:pending mk:p dq:na\(na\) ttl:0m by:n$/);
  expect(sb.file("sessions/p1.json").json()).toMatchObject({ pendingPlanPicker: true, attentionKind: "userInput" });

  codexRecord(sb, "p2", { transcript: planRollout(sb, "p2", false) });
  await notify(sb, payload("p2"));
  const incomplete = sb.relay.events().at(-1);
  expect(incomplete).toMatchObject({ sessionId: "p2", op: "update", prio: 0 });
  expect(incomplete).not.toHaveProperty("attentionKind");
  expect(sb.file("sessions/p2.json").json()).toMatchObject({ op: "update", sentDone: false, planPickerVerificationPending: true });
});

spec("BS-HK-65", "notify takes no part in gone strikes: two 404s leave the pairing, no strike file, and no stderr", { ...now0, entries: ["codex-notify"] }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { status: 404, json: { error: "not found" } });
  for (const id of ["t1", "t2"]) {
    const r = await notify(sb, payload(id));
    expect(r.stderr).toBe("");
  }
  expect(sb.relay.events()).toHaveLength(2);
  expect(sb.file("config.json").exists).toBe(true);
  expect(sb.file("gone-strikes").exists).toBe(false);
  expect(sb.file("sessions/t1.json").json().donePending).toBe(true); // the done stays owed
});
