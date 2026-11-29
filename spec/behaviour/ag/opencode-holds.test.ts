// AG: OpenCode holds: start, settle, retire (src/opencode/plugin.ts) — driven through the built plugin by
// opencode-driver.mjs (a stand-in OpenCode server process).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Env, type Sandbox } from "../../harness";

const DRIVER = join(import.meta.dir, "opencode-driver.mjs");
let seq = 0;
/** Run one OpenCode scenario (see opencode-driver.mjs) and return its exit and the host calls it logged. */
async function oc(sb: Sandbox, scenario: Record<string, unknown>, opts: { env?: Env; argv?: string[] } = {}) {
  const n = ++seq;
  const dir = join(sb.root, "tmp");
  const log = join(dir, `oc-${n}.calls.jsonl`);
  const directory = join(sb.root, "work", "api");
  mkdirSync(directory, { recursive: true });
  sb.write(join(dir, `oc-${n}.json`), { dist: join(PLUGIN, "dist", "opencode.js"), log, directory, ...scenario });
  const r = await sb.exec([process.execPath, DRIVER, join(dir, `oc-${n}.json`), ...(opts.argv ?? [])], { env: { BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0", ...opts.env }, timeoutMs: 60_000 });
  const calls: any[] = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  return { r, calls, directory };
}
const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });
const opened = (sessionID: string) => [ev("session.created", { info: { id: sessionID, title: "Work" } }), busy(sessionID)];
const FAST = { NOMO_HOLD_POLL_MS: "100" };

spec("BS-AG-300", "a 1.x permission is held on the phone and the phone's Allow answers OpenCode through its client", async (sb) => {
  const S = "ses_300";
  const ask = ev("permission.asked", { id: "per_1", sessionID: S, permission: "bash", patterns: ["ls -la"], metadata: { command: "ls -la" }, always: ["ls *"] });
  const run = oc(sb, { mode: "v1", client: {}, steps: [...opened(S), ask, ask, { waitCall: "post" }, { sleep: 200 }] }, { env: FAST });
  const post = await sb.phone.answerNextDecision({ decision: "allow" });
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

spec("BS-AG-295", "a subagent's lifecycle is silent and its prompt raises attention on the root row without a hold", { env: FAST }, async (sb) => {
  const [S, C] = ["ses_295", "ses_295c"];
  await oc(sb, {
    mode: "v1", client: {},
    steps: [
      ...opened(S), ev("session.created", { info: { id: C, parentID: S, title: "child" } }),
      busy(C), ev("session.idle", { sessionID: C }), ev("todo.updated", { sessionID: C, todos: [{ content: "x", status: "pending" }] }),
      asked("per_c", C), { sleep: 300 },
    ],
  });
  expect(sb.relay.events().filter((e) => e.sessionId === C)).toEqual([]);
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  expect(await attention(sb, S)).toEqual(["update needsAttention"]);
});

spec("BS-AG-317", "a 2.x form is never held: it paints needsAttention, and its reply paints working again", async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_317";
  await oc(sb, {
    mode: "v2",
    steps: [
      v2ev("session.created", { sessionID: S, title: "T" }, D), v2ev("session.execution.started", { sessionID: S }),
      v2ev("form.created", { form: { id: "frm_1", sessionID: S, fields: [{ question: "Pick", options: [{ label: "A" }] }] } }), { sleep: 200 },
      v2ev("form.replied", { id: "frm_1", sessionID: S }), { sleep: 200 },
    ],
  });
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  const frames = (await blobsOf(sb, S)).map((f) => `${f.op} ${f.prio} ${f.status}`);
  expect(frames).toEqual(["start 0 working", "update 1 needsAttention", "update 0 working", "end 0 done"]);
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
  const run = oc(sb, {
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
  await oc(sb, { mode: "v1", client: {}, steps: [...opened(S), asked("per_1", S), { sleep: 400 }] });
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  expect(await attention(sb, S)).toEqual(["update needsAttention"]);
});

spec("BS-AG-304", "a hold the relay did not grant falls back to the plain needsAttention row", { env: FAST }, async (sb) => {
  const S = "ses_304";
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "toggle-off" } }); // every ask, re-asks too
  await oc(sb, { mode: "v1", client: {}, steps: [...opened(S), asked("per_1", S), { sleep: 400 }] });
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
  const run = oc(sb, {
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
