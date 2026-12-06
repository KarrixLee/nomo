// HD (ledger gap-fill): phone answers delivered to the Codex question relay over the LAN — applied with no
// worker poll, through the same guards as a worker-delivered answer, outranking a racing terminal status,
// and ignored once past their TTL. The app-server is the stand-in (fake-codex.ts); the helper is the real
// one, hosting both the relay and the LAN listener.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const T = "thread-1";

/** A codex row, the stand-in app-server with it loaded, and a helper with the bridge AND the LAN listener. */
async function bridgeUp(sb: Sandbox, env: Record<string, string> = {}) {
  sb.record(T, { agent: "codex", label: "proj", title: "Speed run", op: "update", prio: 1, lastEvent: "needsAttention" });
  const app = await sb.codexAppServer({ loaded: [[T]] });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "activity,presence", NOMO_HOLD_POLL_MS: "100", ...env } });
  await app.waitFor(`thread/resume ${T}`, (m) => m.method === "thread/resume" && m.params?.threadId === T);
  await sb.waitFor(() => sb.file("lan.json").exists || null, { what: "the LAN listener" });
  return { app };
}

const question = (over: Record<string, unknown> = {}) => ({
  id: "q1", header: "Speed", question: "How fast?", isOther: false, isSecret: false,
  options: [{ label: "Fast", description: "quick" }, { label: "Slow", description: "careful" }], ...over,
});
const userInput = (id: number, questions: unknown[] = [question()]) => ({
  method: "item/tool/requestUserInput", id,
  params: { threadId: T, turnId: "turn-1", itemId: `item-${id}`, questions, autoResolutionMs: null },
});
/** Deliver a sealed phone answer for `requestId` over the LAN (the sealed body may name another id). */
async function lanAnswer(sb: Sandbox, requestId: string, body: Record<string, unknown>) {
  const answerBlob = await sb.phone.answer({ requestId, ...body } as { requestId: string; decision: string });
  const lan = await sb.phone.lan("answer", { requestId, answerBlob });
  expect(lan.reply?.payload).toMatchObject({ ok: true });
}
const getsOf = (sb: Sandbox, requestId: string) => sb.relay.find(`GET /v1/cc/decision/${requestId}`);
const holdGone = (sb: Sandbox) => sb.waitFor(() => !sb.file(`sessions/${T}.hold`).exists || null, { what: "the hold to end" });

spec("BS-HD-146", "a LAN answer stored before the relay's first poll is applied with zero worker GETs", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  sb.relay.on("POST /v1/cc/decision", async () => { await gate; return undefined; }); // the hold reply waits for the LAN answer
  const { app } = await bridgeUp(sb);
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await lanAnswer(sb, post.json.requestId, { decision: "answer", answers: ["Slow"] });
  release();

  expect(await app.waitFor("the LAN answer", (m) => m.id === 7 && "result" in m)).toEqual({ id: 7, result: { answers: { q1: { answers: ["Slow"] } } } });
  await holdGone(sb);
  await Bun.sleep(300);
  expect(getsOf(sb, post.json.requestId)).toEqual([]);
});

spec("BS-HD-147", "LAN answers pass the same guards: a deny interrupts the turn; a mismatched requestId or an unmappable label is never applied and is traced without content", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  const ask = async (id: number, n: number) => {
    app.send(userInput(id));
    const post = await sb.relay.waitFor("POST /v1/cc/decision", { count: n });
    await sb.relay.waitFor(`GET /v1/cc/decision/${post.json.requestId}`);
    return post.json.requestId as string;
  };
  const interrupts = () => app.received().filter((m) => m.method === "turn/interrupt");

  // Deny: Codex's own turn interrupt, never an answer.
  const denied = await ask(7, 1);
  await lanAnswer(sb, denied, { decision: "deny" });
  const interrupt = await app.waitFor("turn/interrupt", (m) => m.method === "turn/interrupt");
  expect(interrupt).toEqual({ method: "turn/interrupt", id: expect.any(Number), params: { threadId: T, turnId: "turn-1" } });
  await holdGone(sb);
  expect(app.received().filter((m) => m.id === 7)).toEqual([]);

  // A sealed answer naming another request, then a label the card never offered.
  const refused: [number, Record<string, unknown>, string][] = [
    [8, { requestId: "some-other-request", decision: "answer", answers: ["Fast"] }, "Codex phone answer rejected (request-id mismatch)"],
    [9, { decision: "answer", answers: ["Not An Option"] }, "Codex phone answer rejected (unmappable to the app-server questions)"],
  ];
  for (const [i, [id, body, msg]] of refused.entries()) {
    const requestId = await ask(id, i + 2);
    const answerBlob = await sb.phone.answer({ requestId, ...body } as { requestId: string; decision: string });
    expect((await sb.phone.lan("answer", { requestId, answerBlob })).reply?.payload).toMatchObject({ ok: true });
    await sb.waitFor(() => sb.trace("bridge").find((t) => t.msg === msg), { what: `the trace line for ${id}` });
    await holdGone(sb);
  }
  await Bun.sleep(300);
  expect(app.received().filter((m) => (m.id === 8 || m.id === 9) && "result" in m)).toEqual([]);
  expect(interrupts()).toHaveLength(1);
  const lines = sb.trace("bridge").filter((t) => String(t.msg).startsWith("Codex phone answer rejected"));
  expect(lines.map((t) => t.msg)).toEqual(refused.map(([, , msg]) => msg)); // one line per refusal
  for (const t of lines) expect(JSON.stringify(t)).not.toMatch(/How fast|Speed|Fast|Slow|quick|careful|Not An Option|some-other-request/);
});

spec("BS-HD-148", "a LAN answer stored while a worker GET is in flight beats that GET's \"expired\"", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  let first = true;
  sb.relay.on("GET /v1/cc/decision/:id", async () => {
    if (!first) return undefined;
    first = false;
    await gate; // in flight while the phone's LAN answer lands
    return { json: { status: "expired" } };
  });
  const { app } = await bridgeUp(sb);
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor(`GET /v1/cc/decision/${post.json.requestId}`);
  await lanAnswer(sb, post.json.requestId, { decision: "answer", answers: ["Fast"] });
  release();

  expect(await app.waitFor("the LAN answer", (m) => m.id === 7 && "result" in m)).toEqual({ id: 7, result: { answers: { q1: { answers: ["Fast"] } } } });
  const get = await sb.relay.answered(getsOf(sb, post.json.requestId)[0]!);
  expect(get!.reply).toEqual({ status: "expired" });
  await holdGone(sb);
  expect(getsOf(sb, post.json.requestId)).toHaveLength(1);
});

spec("BS-HD-149", "a LAN answer older than its TTL is ignored and the relay keeps polling the worker", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  // NOMO_TIME_SCALE=0.01: the 120 s answer TTL is 1.2 s. The first GET takes 2.5 s, so the answer that
  // lands during it is stale by the time the relay looks; the worker says "pending" throughout.
  sb.relay.on("GET /v1/cc/decision/:id", { delayMs: 2_500, json: { status: "pending" } }, { json: { status: "pending" } });
  const { app } = await bridgeUp(sb, { NOMO_TIME_SCALE: "0.01" });
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  const id = post.json.requestId as string;
  await sb.relay.waitFor(`GET /v1/cc/decision/${id}`);
  await lanAnswer(sb, id, { decision: "answer", answers: ["Fast"] });

  await sb.waitFor(() => getsOf(sb, id).length >= 4 || null, { what: "the relay to keep polling", timeoutMs: 15_000 });
  expect(sb.file(`sessions/${T}.hold`).exists).toBe(true);
  expect(app.received().filter((m) => m.id === 7)).toEqual([]);
});
