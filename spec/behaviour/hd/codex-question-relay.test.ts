// HD: Codex question relay — a Codex `request_user_input` reaches the helper through the shared app-server,
// becomes a phone question card, and the phone's answer (or deny) goes back to the app-server. The
// app-server is a stand-in (fake-codex.ts) behind a fake `codex` on PATH; the helper is the real one.
import { expect } from "bun:test";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { spec, type Sandbox } from "../../harness";

const FAKE = join(import.meta.dir, "fake-codex.ts");
const T = "thread-1";

/** The stand-in app-server (see fake-codex.ts): its daemon socket under a short CODEX_HOME (a unix socket
 *  path must stay under 104 bytes), a fake `codex` running its proxy, and what the helper sent it. */
async function codexAppServer(sb: Sandbox, script: Record<string, unknown>) {
  const dir = sb.path("~/fake-codex");
  sb.write(`${dir}/script.json`, script);
  const codexHome = `/tmp/nomo-cx-${Math.random().toString(36).slice(2, 10)}`;
  sb.fakeBin("codex", `[ "$1 $2" = "app-server proxy" ] && exec bun '${FAKE}' proxy\nexit 1`);
  void sb.exec([process.execPath, FAKE, "daemon", codexHome], { env: { NOMO_SPEC_FAKE_CODEX: dir }, timeoutMs: 600_000 });
  await sb.waitFor(() => existsSync(`${codexHome}/app-server-control/app-server-control.sock`) || null, { what: "the fake app-server socket" });
  const log = () => sb.file(`${dir}/log.jsonl`).text.split("\n").filter(Boolean).map((l) => JSON.parse(l));
  const received = () => log().filter((e) => e.kind === "recv").map((e) => e.msg);
  let sent = 0;
  return {
    env: { CODEX_HOME: codexHome, NOMO_SPEC_FAKE_CODEX: dir }, log, received,
    send: (msg: unknown) => { sb.write(`${dir}/send/${String(++sent).padStart(4, "0")}.json`, msg); },
    waitFor: (what: string, pred: (msg: any) => boolean) => sb.waitFor(() => received().find(pred), { what: `the app-server to receive ${what}`, timeoutMs: 15_000 }),
  };
}

/** A codex session row (op update, prio 1 — what a needsAttention leaves, so a settle may move it), the
 *  stand-in app-server with that thread loaded, and a helper with the bridge and fast relay polls. */
async function bridgeUp(sb: Sandbox, opts: { services?: string; pollMs?: string } = {}) {
  sb.record(T, { agent: "codex", label: "proj", title: "Speed run", op: "update", prio: 1, lastEvent: "needsAttention" });
  const app = await codexAppServer(sb, { loaded: [[T]] });
  const helper = await sb.helper.start({ env: { ...app.env, NOMO_NO_SERVICES: opts.services ?? "lan,activity,presence", NOMO_HOLD_POLL_MS: opts.pollMs ?? "100" } });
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

spec("BS-HD-48", "a Codex question becomes a phone card, and the phone's answer goes back to the app-server", { timeoutMs: 45_000 }, async (sb) => {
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

spec("BS-HD-49", "a phone Deny interrupts the Codex turn instead of answering", { timeoutMs: 45_000 }, async (sb) => {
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

spec("BS-HD-50", "with remote approvals paused locally a Codex question never reaches the phone", { timeoutMs: 45_000 }, async (sb) => {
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

spec("BS-HD-51", "a question resolved at the Mac retires the phone card; a resolution for another thread does not", { timeoutMs: 45_000 }, async (sb) => {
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

spec("BS-HD-52", "questions the phone cannot render honestly are never sent", { timeoutMs: 45_000 }, async (sb) => {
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

spec("BS-HD-57", "a worker the relay cannot reach: two attempts, a resolve, a reconnecting row; two 404 polls end the relay", { timeoutMs: 45_000 }, async (sb) => {
  // A front for the relay that drops the connection on decision POSTs while `dropPosts` (a fast transport
  // failure) and forwards everything else, one request per connection.
  let dropPosts = true;
  const attempts: number[] = [];
  const front = Bun.listen<{ buf: Buffer; done: boolean }>({
    hostname: "127.0.0.1", port: 0,
    socket: {
      open(s) { s.data = { buf: Buffer.alloc(0), done: false }; },
      data(s, chunk) {
        if (s.data.done) return;
        s.data.buf = Buffer.concat([s.data.buf, chunk]);
        const end = s.data.buf.indexOf("\r\n\r\n");
        if (end < 0) return;
        const head = s.data.buf.subarray(0, end).toString("latin1");
        const length = Number(/^content-length:\s*(\d+)/im.exec(head)?.[1] ?? 0);
        if (s.data.buf.length < end + 4 + length) return;
        s.data.done = true;
        const [method, path] = head.split(" ") as [string, string];
        if (dropPosts && method === "POST" && path === "/v1/cc/decision") { attempts.push(Date.now()); s.end(); return; }
        const headers = Object.fromEntries(head.split("\r\n").slice(1).map((l) => [l.slice(0, l.indexOf(":")).trim().toLowerCase(), l.slice(l.indexOf(":") + 1).trim()])
          .filter(([k]) => !["host", "connection", "content-length", "transfer-encoding"].includes(k!)));
        void fetch(`${sb.relay.url}${path}`, { method, headers, body: length ? s.data.buf.subarray(end + 4, end + 4 + length) : undefined }).then(async (res) => {
          const body = Buffer.from(await res.arrayBuffer());
          s.write(`HTTP/1.1 ${res.status} OK\r\ncontent-type: application/json\r\ncontent-length: ${body.length}\r\nconnection: close\r\n\r\n`);
          s.write(body);
          s.end();
        });
      },
    },
  });
  try {
    sb.write("config.json", { ...sb.pairing, url: `http://127.0.0.1:${front.port}` });
    const { app } = await bridgeUp(sb, { pollMs: "300" }); // the 1 s retry pause becomes 100 ms
    app.send(userInput(7));
    const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
    expect(attempts).toHaveLength(2);
    expect(attempts[1]! - attempts[0]!).toBeGreaterThanOrEqual(1_000 * (300 / 3000) - 5);
    expect(resolve.json).toEqual({ requestId: expect.stringMatching(/^[0-9a-f-]{36}$/) });
    const record = await sb.waitFor(() => { const r = sb.file(`sessions/${T}.json`).json(); return r.attentionStalledAt ? r : null; }, { what: "the stall stamp" });
    expect(record.ts).toBe(record.attentionStalledAt);
    expect(await sb.phone.open(record.blob)).toMatchObject({ status: "needsAttention", agent: "codex", reconnecting: Math.floor(record.attentionStalledAt / 1000) });

    // The worker is reachable again and grants the next hold, but its record cannot be read (404, twice).
    dropPosts = false;
    sb.relay.on("GET /v1/cc/decision/:id", { status: 404, json: { error: "unknown" } });
    app.send(userInput(8));
    const post = await sb.relay.waitFor("POST /v1/cc/decision");
    await sb.waitFor(() => sb.relay.find(`GET /v1/cc/decision/${post.json.requestId}`).length >= 2 || null, { what: "two polls" });
    await sb.waitFor(() => !sb.file(`sessions/${T}.hold`).exists || null, { what: "the relay task to stop" });
    await Bun.sleep(500);
    expect(sb.relay.find(`GET /v1/cc/decision/${post.json.requestId}`)).toHaveLength(2);
  } finally {
    front.stop(true);
  }
});

spec("BS-HD-58", "an answer delivered over the LAN reaches the app-server without waiting for the worker poll", { timeoutMs: 45_000 }, async (sb) => {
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
