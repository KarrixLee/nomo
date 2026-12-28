// AG: OpenCode holds: start, settle, retire (src/opencode/plugin.ts) — the built plugin driven by
// `sb.opencode` (a stand-in OpenCode server process).
import { expect } from "bun:test";
import { join } from "node:path";
import { spec, type Sandbox } from "../../harness";

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });
const opened = (sessionID: string) => [ev("session.created", { info: { id: sessionID, title: "Work" } }), busy(sessionID)];
const FAST = { NOMO_HOLD_POLL_MS: "100" };

spec("BS-AG-300", "a 1.x permission is held on the phone and the phone's Allow answers OpenCode through its client", async (sb) => {
  const S = "ses_300";
  const ask = ev("permission.asked", { id: "per_1", sessionID: S, permission: "bash", patterns: ["ls -la"], metadata: { command: "ls -la" }, always: ["ls *"] });
  // Stays up until the reply's trace line is written (not a fixed sleep: under load that write can lag).
  const replied = { waitText: [sb.path("permission-trace.log"), '"event":"oc-replied"'] };
  // The phone answers only once the re-delivered ask is in, so it lands while the first hold is open.
  const asked = sb.path("~/asked-twice");
  const run = sb.opencode({ mode: "v1", client: {}, steps: [...opened(S), ask, ask, { touch: asked }, { waitCall: "post" }, replied] }, { env: FAST });
  const post = (await sb.relay.waitFor("POST /v1/cc/decision", { timeoutMs: 20_000 })).json;
  await sb.waitFor(() => sb.file(asked).exists, { what: "the second ask to be delivered" });
  await Bun.sleep(100); // the plugin handles the event synchronously on delivery; a margin, not a race
  sb.relay.answer(post.requestId, await sb.phone.answer({ requestId: post.requestId, decision: "allow" }));
  const { r, calls } = await run;

  expect(r.exitCode).toBe(0);
  const card = await sb.phone.open(post.blob);
  expect(card).toMatchObject({ permissionToolName: "shell", permissionGrant: "cmd:ls" });
  expect(calls.filter((c) => c.call === "post")).toEqual([{ call: "post", url: "/permission/per_1/reply", body: { reply: "once" } }]);
  expect(sb.trace("oc-replied", "permission-trace.log")).toEqual([expect.objectContaining({ event: "oc-replied", agent: "opencode", via: "client", status: 200 })]);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1); // the re-delivered ask started no second hold
});
const asked = (id: string, sessionID: string, extra: Record<string, unknown> = {}) =>
  ev("permission.asked", { id, sessionID, permission: "bash", patterns: ["ls"], metadata: { command: "ls" }, always: [], ...extra });
const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });
const blobsOf = (sb: Sandbox, sid: string): Promise<Record<string, any>[]> => Promise.all(sb.relay.events().filter((e) => e.sessionId === sid).map(async (e) => ({ op: e.op, prio: e.prio, ...(e.blob ? await sb.phone.open(e.blob) : {}) })));
const attention = async (sb: Sandbox, sid: string) => (await blobsOf(sb, sid)).filter((f) => f.prio === 1).map((f) => `${f.op} ${f.status}`);
/** A gate the stand-in OpenCode waits at (a `waitFile` step) until the case has seen on the relay what the
 *  steps before it send, then opens. A repaint (needsAttention, working again) is decided when the plugin's
 *  send chain reaches it, not when its event arrives: after a fixed sleep, a chain still busy with the start
 *  POST on a loaded runner was overtaken by the next step, or by dispose, which ends the row, and the frame
 *  was rightly never sent (BS-AG-295 on macOS, BS-AG-302 on Linux). */
const gate = (sb: Sandbox, name: string) => {
  const file = join(sb.root, "tmp", `gate-${name}`);
  return {
    step: { waitFile: file },
    open: async (what: string, seen: () => boolean): Promise<void> => {
      await sb.waitFor(() => seen() || null, { what });
      sb.write(file, "");
    },
  };
};
const raised = (sb: Sandbox, sid: string) => () => sb.relay.events().some((e) => e.sessionId === sid && e.prio === 1);

spec("BS-AG-295", "a subagent's lifecycle is silent and its prompt raises attention on the root row without a hold", { env: FAST }, async (sb) => {
  const [S, C] = ["ses_295", "ses_295c"];
  const shown = gate(sb, "shown");
  const run = sb.opencode({
    mode: "v1", client: {},
    steps: [
      ...opened(S), ev("session.created", { info: { id: C, parentID: S, title: "child" } }),
      busy(C), ev("session.idle", { sessionID: C }), ev("todo.updated", { sessionID: C, todos: [{ content: "x", status: "pending" }] }),
      asked("per_c", C), shown.step,
    ],
  });
  await shown.open("the root row's needsAttention", raised(sb, S));
  await run;
  expect(sb.relay.events().filter((e) => e.sessionId === C)).toEqual([]);
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  expect(await attention(sb, S)).toEqual(["update needsAttention"]);
});

spec("BS-AG-317", "a 2.x form that is not a plain question is never held: it paints needsAttention, and its reply paints working again", async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_317";
  const [shown, cleared] = [gate(sb, "shown"), gate(sb, "cleared")];
  const run = sb.opencode({
    mode: "v2",
    steps: [
      v2ev("session.created", { sessionID: S, title: "T" }, D), v2ev("session.execution.started", { sessionID: S }),
      v2ev("form.created", { form: { id: "frm_1", sessionID: S, fields: [{ question: "Pick", options: [{ label: "A" }] }] } }), shown.step,
      v2ev("form.replied", { id: "frm_1", sessionID: S }), cleared.step,
    ],
  });
  await shown.open("the form's needsAttention", raised(sb, S));
  await cleared.open("the row's next frame after the reply", () => sb.relay.events().filter((e) => e.sessionId === S).length >= 3);
  await run;
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  const frames = (await blobsOf(sb, S)).map((f) => `${f.op} ${f.prio} ${f.status}`);
  expect(frames).toEqual(["start 0 working", "update 1 needsAttention", "update 0 working", "end 0 done"]);
});

spec("BS-AG-318", "a 2.x question is a card like 1.x's, and the phone's picks become ctx.session.form.reply; an MCP form is never one", { env: FAST, timeoutMs: 60_000 }, async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_318";
  const options = (...labels: string[]) => labels.map((label) => ({ value: label, label, description: "" }));
  const form = (id: string, kind: string) => v2ev("form.created", { form: { id, sessionID: S, title: "Questions", metadata: { kind }, fields: [
    { key: "q0", title: "Database", description: "Which one?", type: "string", options: options("A", "B"), custom: true },
    { key: "q1", description: "Which parts?", type: "multiselect", options: options("X", "Y", "Z"), custom: true },
  ] } });
  const run = sb.opencode({
    mode: "v2", ctx: { form: true },
    steps: [
      v2ev("session.created", { sessionID: S, title: "T" }, D), v2ev("session.execution.started", { sessionID: S }),
      form("frm_mcp", "mcp"), v2ev("form.cancelled", { id: "frm_mcp", sessionID: S }),
      form("frm_1", "question"), { waitCall: "form.reply" }, form("frm_2", "question"), { waitCall: "form.cancel" },
    ],
  });
  const post = await sb.phone.answerNextDecision({ decision: "answer", answers: ["A", "X, Z"] }, { count: 1 });
  await sb.phone.answerNextDecision({ decision: "deny" }, { count: 2 });
  const { calls } = await run;

  expect(await sb.phone.open(post.blob)).toMatchObject({
    agent: "opencode", permissionToolName: "question",
    permissionQuestions: [{ q: "Which one?", h: "Database", o: ["A", "B"] }, { q: "Which parts?", m: true, o: ["X", "Y", "Z"] }],
  });
  expect(calls.filter((c) => c.call.startsWith("form.")).map(({ call, input }) => ({ call, input }))).toEqual([
    { call: "form.reply", input: { sessionID: S, formID: "frm_1", answer: { q0: "A", q1: ["X", "Z"] } } },
    { call: "form.cancel", input: { sessionID: S, formID: "frm_2" } },
  ]);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(2);
});

spec("BS-AG-316", "a 2.x permission card carries the project grant and controls, and each phone answer becomes ctx.permission.reply", { env: FAST, timeoutMs: 60_000 }, async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_316";
  const ask = (id: string, action = "shell") =>
    v2ev("permission.asked", { id, sessionID: S, action, resources: ["ls -la"], save: ["ls *"], source: { type: "tool", messageID: "m1", id: `c_${id}` } });
  const answers = [
    { decision: "allow" }, { decision: "allow_always" }, { decision: "deny" }, { decision: "deny", message: "use bun" },
  ];
  const ids = ["per_a", "per_b", "per_c", "per_d"];
  const run = sb.opencode({
    mode: "v2",
    steps: [
      v2ev("session.created", { sessionID: S, title: "T" }, D), v2ev("session.execution.started", { sessionID: S }),
      ...ids.flatMap((id, i) => [ask(id), { waitCall: "reply", count: i + 1 }]),
      ask("per_q", "question"), { waitFile: join(sb.root, "tmp", "go") },
    ],
  });
  const cards: any[] = [];
  for (const [i, a] of answers.entries()) {
    const post = await sb.phone.answerNextDecision(a, { count: i + 1 });
    cards.push(await sb.phone.open(post.blob));
  }
  cards.push(await sb.phone.open((await sb.relay.waitFor("POST /v1/cc/decision", { count: 5 })).json.blob));
  sb.write(join(sb.root, "tmp", "go"), "");
  const { calls } = await run;

  expect(cards[0]).toMatchObject({ permissionToolName: "shell", permissionGrant: "", permissionProjectGrant: "cmd:ls", controls: ["reply", "interrupt", "denyNote"] });
  expect(calls.filter((c) => c.call === "reply").map((c) => c.input)).toEqual([
    { sessionID: S, requestID: "per_a", decision: "once" },
    { sessionID: S, requestID: "per_b", decision: "always" },
    { sessionID: S, requestID: "per_c", decision: "reject" },
    { sessionID: S, requestID: "per_d", decision: "reject", message: "use bun" },
  ]);
  expect(cards[4].permissionToolName).toBe("question_permission");
});

spec("BS-AG-310", "with the local no-hold switch on, a permission paints needsAttention and is never sent as a card", { env: FAST }, async (sb) => {
  const S = "ses_310";
  sb.write("no-hold", "");
  const shown = gate(sb, "shown");
  const run = sb.opencode({ mode: "v1", client: {}, steps: [...opened(S), asked("per_1", S), shown.step] });
  await shown.open("the needsAttention row", raised(sb, S));
  await run;
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  expect(await attention(sb, S)).toEqual(["update needsAttention"]);
});

spec("BS-AG-304", "a hold the relay did not grant falls back to the plain needsAttention row", { env: FAST }, async (sb) => {
  const S = "ses_304";
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "toggle-off" } }); // every ask, re-asks too
  const shown = gate(sb, "shown");
  const run = sb.opencode({ mode: "v1", client: {}, steps: [...opened(S), asked("per_1", S), shown.step] });
  await shown.open("the fallback needsAttention row", raised(sb, S));
  await run;
  const decision = sb.relay.find("POST /v1/cc/decision");
  expect(decision.length).toBeGreaterThan(0);
  const after = sb.relay.find("POST /v1/cc/event").filter((q) => q.n > decision[0]!.n && q.json.prio === 1);
  expect(after.map((q) => [q.json.sessionId, q.json.op])).toEqual([[S, "update"]]);
  expect((await sb.phone.open(after[0]!.json.blob)).status).toBe("needsAttention");
});

spec("BS-AG-306", "two held prompts in one session keep their own card marker until their own resolve", { env: FAST }, async (sb) => {
  const S = "ses_306";
  const [go1, go2] = [join(sb.root, "tmp", "go1"), join(sb.root, "tmp", "go2")];
  const replied = (id: string) => ev("permission.replied", { sessionID: S, requestID: id, reply: "reject" });
  const run = sb.opencode({
    mode: "v1", client: {},
    steps: [
      ...opened(S), asked("per_1", S), { waitFile: sb.path(`sessions/${S}.hold`) }, // per_2's marker is written last
      asked("per_2", S), { waitFile: go1 }, replied("per_1"), { waitFile: go2 }, replied("per_2"), { sleep: 400 },
    ],
  });
  const marker = () => (sb.file(`sessions/${S}.hold`).exists ? sb.file(`sessions/${S}.hold`).json().holdId : undefined);
  const d2 = (await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })).json.requestId;
  const d1 = sb.relay.find("POST /v1/cc/decision")[0]!.json.requestId;
  await sb.waitFor(() => marker() === d2, { what: "the second hold's marker" });
  sb.write(go1, "");
  // the first hold sees its card superseded and exits; the marker belongs to the other hold and stays
  const superseded = () => sb.relay.find(`GET /v1/cc/decision/${d1}`).some((q) => (q.reply as any)?.status === "superseded");
  await sb.waitFor(superseded, { what: "the first hold seeing its card superseded" });
  await Bun.sleep(300);
  expect(marker()).toBe(d2);
  sb.write(go2, "");
  await run;
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json.requestId)).toEqual([d1, d2]);
  expect(marker()).toBeUndefined();
});
