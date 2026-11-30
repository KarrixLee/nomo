// HD: Codex question relay — a Codex `request_user_input` reaches the helper through the shared app-server,
// becomes a phone question card, and the phone's answer (or deny) goes back to the app-server. The
// app-server is a stand-in (fake-codex.ts) behind a fake `codex` on PATH; the helper is the real one.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const T = "thread-1";


/** A codex session row (op update, prio 1 — what a needsAttention leaves, so a settle may move it), the
 *  stand-in app-server with that thread loaded, and a helper with the bridge and fast relay polls. */
async function bridgeUp(sb: Sandbox, opts: { services?: string; pollMs?: string } = {}) {
  sb.record(T, { agent: "codex", label: "proj", title: "Speed run", op: "update", prio: 1, lastEvent: "needsAttention" });
  const app = await sb.codexAppServer({ loaded: [[T]] });
  const helper = await sb.helper.start({ env: { NOMO_NO_SERVICES: opts.services ?? "lan,activity,presence", NOMO_HOLD_POLL_MS: opts.pollMs ?? "100" } });
  await app.waitFor(`thread/resume ${T}`, (m) => m.method === "thread/resume" && m.params?.threadId === T);
  return { app, helper };
}

const question = (over: Record<string, unknown> = {}) => ({
  id: "q1", header: "Speed", question: "How fast?", isOther: false, isSecret: false,
  options: [{ label: "Fast", description: "quick" }, { label: "Slow", description: "careful" }], ...over,
});
const userInput = (id: number, questions: unknown[] = [question()], extra: Record<string, unknown> = {}) => ({
  method: "item/tool/requestUserInput", id,
  params: { threadId: T, turnId: "turn-1", itemId: `item-${id}`, questions, autoResolutionMs: null, ...extra },
});

/** The decision POST whose card asks `text`. */
const postAsking = async (sb: Sandbox, text: string) => {
  for (const p of sb.relay.find("POST /v1/cc/decision")) if ((await sb.phone.open(p.json.blob)).permissionSummary === text) return p;
  return undefined;
};
const answerFrom = async (sb: Sandbox, requestId: string, answer: Record<string, unknown>) =>
  sb.relay.answer(requestId, await sb.phone.answer({ requestId, ...answer } as { requestId: string; decision: string }));

// The helper is started by `relay()` above, outside the case bodies the harness scans for entries, so the
// cases declare them: under rust they run once the helper (M6/M7) is implemented.
const RELAY_ENTRIES = ["cc-watchdog", "cc-permission"];

spec("BS-HD-48", "a Codex question becomes a phone card, and the phone's answer goes back to the app-server", { entries: RELAY_ENTRIES, timeoutMs: 45_000 }, async (sb) => {
  const { app, helper } = await bridgeUp(sb);
  app.send(userInput(7));

  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  expect(post.headers).toMatchObject({ "content-type": "application/json", "x-cc-approvals": "on" });
  expect(Object.keys(post.json)).toEqual(["v", "sessionId", "requestId", "op", "prio", "ts", "attentionKind", "blob", "fallbackBlob"]);
  expect(post.json).toMatchObject({ v: 2, sessionId: T, op: "update", prio: 1, attentionKind: "userInput" });
  const card = await sb.phone.open(post.json.blob);
  const fallback = await sb.phone.open(post.json.fallbackBlob);
  expect(fallback).toMatchObject({ status: "needsAttention", title: "Speed run", label: "proj", agent: "codex", detail: expect.any(String), sid: T });
  // The card is the fallback without `detail`, `status` overridden in place, then the question tail.
  const { detail: _, ...promptBase } = fallback;
  expect(Object.keys(card)).toEqual([...Object.keys(promptBase), "permissionSummary", "permissionRequestId", "permissionToolName", "permissionQuestions"]);
  expect(card).toMatchObject({
    status: "decisionPending", permissionSummary: "How fast?", permissionRequestId: post.json.requestId, permissionToolName: "request_user_input",
    permissionQuestions: [{ q: "How fast?", h: "Speed", o: ["Fast", "Slow"], d: ["quick", "careful"] }],
  });

  await sb.waitFor(() => sb.file(`sessions/${T}.hold`).exists || null, { what: "the hold marker" });
  const marker = sb.file(`sessions/${T}.hold`).json();
  expect(Object.keys(marker)).toEqual(["blob", "at", "pid"]);
  expect(marker).toMatchObject({ pid: helper.pid, blob: post.json.blob });
  expect(sb.file(`sessions/${T}.hold`).mode).toBe("0600");

  await answerFrom(sb, post.json.requestId, { decision: "answer", answers: ["Fast"] });
  const reply = await app.waitFor("the answer", (m) => m.id === 7 && "result" in m);
  expect(JSON.stringify(reply)).toBe('{"id":7,"result":{"answers":{"q1":{"answers":["Fast"]}}}}');

  await sb.waitFor(() => !sb.file(`sessions/${T}.hold`).exists || null, { what: "the marker to be retired" });
  const record = sb.file(`sessions/${T}.json`).json();
  expect(record).toMatchObject({ op: "update", prio: 0, lastEvent: "working", sentDone: false });
  expect((await sb.phone.open(record.blob)).status).toBe("working");

  // Typed "Other" text travels as Codex's own None-of-the-above + user_note pair.
  app.send(userInput(8, [question({ isOther: true })]));
  const other = await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  await answerFrom(sb, other.json.requestId, { decision: "answer", answers: [""], other: ["warp speed"] });
  expect(await app.waitFor("the Other answer", (m) => m.id === 8 && "result" in m))
    .toEqual({ id: 8, result: { answers: { q1: { answers: ["None of the above", "user_note: warp speed"] } } } });
});

spec("BS-HD-49", "a phone Deny interrupts the Codex turn instead of answering", { entries: RELAY_ENTRIES, timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await answerFrom(sb, post.json.requestId, { decision: "deny" });

  const interrupt = await app.waitFor("turn/interrupt", (m) => m.method === "turn/interrupt");
  expect(Object.keys(interrupt)).toEqual(["method", "id", "params"]);
  expect(interrupt).toEqual({ method: "turn/interrupt", id: expect.any(Number), params: { threadId: T, turnId: "turn-1" } });
  await sb.waitFor(() => !sb.file(`sessions/${T}.hold`).exists || null, { what: "the hold to end" });
  expect(app.received().some((m) => m.id === 7)).toBe(false);
  expect(sb.file(`sessions/${T}.json`).json()).toMatchObject({ prio: 0, lastEvent: "working" });
});

spec("BS-HD-50", "with remote approvals paused locally a Codex question never reaches the phone", { entries: RELAY_ENTRIES, timeoutMs: 45_000 }, async (sb) => {
  sb.write("no-hold", "");
  const { app } = await bridgeUp(sb);
  app.send(userInput(7, [question({ question: "Paused?" })]));
  await sb.waitFor(() => app.log().some((e) => e.kind === "sent" && e.item.id === 7) || null, { what: "the question to be sent" });
  await Bun.sleep(500); // the decline is local file reads; give it every chance to (wrongly) POST

  // Barrier: approvals back on, a second question goes out — the first was long since decided.
  await sb.run("cc-permission", { args: ["on"] });
  app.send(userInput(8, [question({ question: "Resumed?" })]));
  await sb.relay.waitFor("POST /v1/cc/decision");
  await Bun.sleep(300);
  const posts = sb.relay.find("POST /v1/cc/decision");
  expect(posts).toHaveLength(1);
  expect((await sb.phone.open(posts[0]!.json.blob)).permissionSummary).toBe("Resumed?");
});

spec("BS-HD-51", "a question resolved at the Mac retires the phone card; a resolution for another thread does not", { entries: RELAY_ENTRIES, timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.waitFor(() => sb.file(`sessions/${T}.hold`).exists || null, { what: "the hold" });

  app.send({ method: "serverRequest/resolved", params: { requestId: 7, threadId: "thread-other" } });
  // Barrier: a later message on the same connection is handled after the mismatched resolution.
  app.send(userInput(9, [question({ question: "Barrier?" })]));
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  await Bun.sleep(300);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(0);

  app.send({ method: "serverRequest/resolved", params: { requestId: 7, threadId: T } });
  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  expect(resolve.text).toBe(JSON.stringify({ requestId: post.json.requestId }));
  expect(resolve.headers).toMatchObject({ "content-type": "application/json", "x-cc-pairing": expect.any(String), "x-cc-auth": expect.any(String) });
});

spec("BS-HD-52", "questions the phone cannot render honestly are never sent", { entries: RELAY_ENTRIES, timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  const refused: [string, unknown[]][] = [
    ["a secret question", [question({ isSecret: true })]],
    ["four questions", ["a", "b", "c", "d"].map((id) => question({ id, question: `Q ${id}?` }))],
    ["duplicate labels", [question({ options: [{ label: "Same", description: "" }, { label: "Same", description: "x" }] })]],
    ["no options", [question({ options: null })]],
  ];
  refused.forEach(([, questions], i) => app.send(userInput(10 + i, questions)));
  app.send(userInput(20, [question({ question: "Renderable?" })]));

  await sb.relay.waitFor("POST /v1/cc/decision");
  await Bun.sleep(500);
  const posts = sb.relay.find("POST /v1/cc/decision");
  expect(posts).toHaveLength(1);
  expect((await sb.phone.open(posts[0]!.json.blob)).permissionSummary).toBe("Renderable?");
});

spec("BS-HD-57", "a worker the relay cannot reach: two attempts, a resolve, a reconnecting row; two 404 polls end the relay", { entries: RELAY_ENTRIES, timeoutMs: 45_000 }, async (sb) => {
  // A fast transport failure: while `dropPosts` the relay resets decision POSTs without answering.
  let dropPosts = true;
  sb.relay.on("POST /v1/cc/decision", () => (dropPosts ? { drop: true } : undefined));
  const attempts = () => sb.relay.find("POST /v1/cc/decision").filter((r) => r.dropped).map((r) => r.at);
  const { app } = await bridgeUp(sb, { pollMs: "300" }); // the 1 s retry pause becomes 100 ms
  app.send(userInput(7));
  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  expect(attempts()).toHaveLength(2);
  expect(attempts()[1]! - attempts()[0]!).toBeGreaterThanOrEqual(1_000 * (300 / 3000) - 5);
  expect(resolve.json).toEqual({ requestId: expect.stringMatching(/^[0-9a-f-]{36}$/) });
  const record = await sb.waitFor(() => { const r = sb.file(`sessions/${T}.json`).json(); return r.attentionStalledAt ? r : null; }, { what: "the stall stamp" });
  expect(record.ts).toBe(record.attentionStalledAt);
  expect(await sb.phone.open(record.blob)).toMatchObject({ status: "needsAttention", agent: "codex", reconnecting: Math.floor(record.attentionStalledAt / 1000) });

  // The worker is reachable again and grants the next hold, but its record cannot be read (404, twice).
  dropPosts = false;
  sb.relay.on("GET /v1/cc/decision/:id", { status: 404, json: { error: "unknown" } });
  app.send(userInput(8));
  const post = await sb.relay.waitFor("POST /v1/cc/decision", { count: 3 });
  await sb.waitFor(() => sb.relay.find(`GET /v1/cc/decision/${post.json.requestId}`).length >= 2 || null, { what: "two polls" });
  await sb.waitFor(() => !sb.file(`sessions/${T}.hold`).exists || null, { what: "the relay task to stop" });
  await Bun.sleep(500);
  expect(sb.relay.find(`GET /v1/cc/decision/${post.json.requestId}`)).toHaveLength(2);
});

spec("BS-HD-58", "an answer delivered over the LAN reaches the app-server without waiting for the worker poll", { entries: RELAY_ENTRIES, timeoutMs: 45_000 }, async (sb) => {
  // Production poll cadence (3 s): a LAN answer that waited for the next worker poll would take seconds.
  const { app } = await bridgeUp(sb, { services: "activity,presence", pollMs: "3000" });
  await sb.waitFor(() => sb.file("lan.json").exists || null, { what: "the LAN listener" });
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  // From the moment the LAN answer is stored the worker says the request is superseded (its resolve echo).
  let lanAnswered = false;
  sb.relay.on("GET /v1/cc/decision/:id", () => (lanAnswered ? { json: { status: "superseded" } } : undefined));

  const answerBlob = await sb.phone.answer({ requestId: post.json.requestId, decision: "answer", answers: ["Slow"] });
  lanAnswered = true;
  const t0 = Date.now();
  const lan = await sb.phone.lan("answer", { requestId: post.json.requestId, answerBlob });
  expect(lan.reply?.payload).toMatchObject({ ok: true });
  const reply = await app.waitFor("the LAN answer", (m) => m.id === 7 && "result" in m);
  const deliveredAt = app.log().find((e) => e.kind === "recv" && e.msg.id === 7 && "result" in e.msg)!.at;
  expect(reply).toEqual({ id: 7, result: { answers: { q1: { answers: ["Slow"] } } } });
  expect(deliveredAt - t0).toBeLessThan(1_500);
});

spec("BS-HD-64", "a cut Codex question says so, and its uncut set is parked sealed and bound to the thread and hold, and teed for the LAN", { entries: RELAY_ENTRIES, timeoutMs: 45_000 }, async (sb) => {
  const marker = "SUNFLOWER-7f3a9c";
  const long = `How much? ${"Context. ".repeat(40)}${marker}`;
  const { app } = await bridgeUp(sb);
  app.send(userInput(7, [question({ question: long })]));

  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  const card = await sb.phone.open(post.json.blob);
  expect(card.permissionQuestionsTruncated).toBe(true);
  expect(Object.keys(card).at(-1)).toBe("permissionQuestionsTruncated");
  const full = await sb.relay.waitFor("POST /v1/cc/full");
  expect(Object.keys(full.json)).toEqual(["v", "sessionId", "what", "blob"]);
  expect(full.json).toMatchObject({ v: 2, sessionId: T, what: "permission-questions" });
  const sealed = await sb.phone.open(full.json.blob);
  expect(sealed).toEqual({ sessionId: T, what: "permission-questions", requestId: post.json.requestId, content: expect.any(String), complete: true });
  expect(JSON.parse(sealed.content)[0].q).toBe(long);
  expect(sb.file(`sessions/${T}.json`).json()).toMatchObject({ permissionQuestionsFull: sealed.content, permissionFullRequestId: post.json.requestId });

  await answerFrom(sb, post.json.requestId, { decision: "answer", answers: ["Fast"] });
  await app.waitFor("the answer", (m) => m.id === 7 && "result" in m);
  expect(sb.relay.find("POST /v1/cc/full")).toHaveLength(1);
  for (const r of sb.relay.requests) expect([r.path, JSON.stringify(r.query), JSON.stringify(r.headers), r.text].join("\n")).not.toContain(marker);
});
