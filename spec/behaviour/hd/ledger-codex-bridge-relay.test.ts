// HD (ledger gap-fill): the Codex question relay's worker leg — what the card carries (branch, shed
// descriptions, refused labels), the per-GET budget, unreadable replies, the miss cap and its RECONNECTING
// settle, definitive statuses, and a Mac resolution racing the hold POST. The app-server is the stand-in
// (fake-codex.ts); the helper is the real one.
import { expect } from "bun:test";
import { spec, type RelayRequest, type Responder, type Sandbox } from "../../harness";

const T = "thread-1";

/** Codex rows for `threads`, the stand-in app-server with them loaded, and a helper with the bridge. */
async function bridgeUp(sb: Sandbox, opts: { pollMs?: string; threads?: Record<string, Record<string, unknown>> } = {}) {
  const threads = opts.threads ?? { [T]: {} };
  for (const [id, fields] of Object.entries(threads)) {
    sb.record(id, { agent: "codex", label: "proj", title: "Speed run", op: "update", prio: 1, lastEvent: "needsAttention", ...fields });
  }
  const ids = Object.keys(threads);
  const app = await sb.codexAppServer({ loaded: [ids] });
  const helper = await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_HOLD_POLL_MS: opts.pollMs ?? "100" } });
  for (const id of ids) await app.waitFor(`thread/resume ${id}`, (m) => m.method === "thread/resume" && m.params?.threadId === id);
  return { app, helper };
}

const question = (over: Record<string, unknown> = {}) => ({
  id: "q1", header: "Speed", question: "How fast?", isOther: false, isSecret: false,
  options: [{ label: "Fast", description: "quick" }, { label: "Slow", description: "careful" }], ...over,
});
const userInput = (id: number, questions: unknown[] = [question()], threadId = T) => ({
  method: "item/tool/requestUserInput", id,
  params: { threadId, turnId: "turn-1", itemId: `item-${id}`, questions, autoResolutionMs: null },
});

const cardAsking = async (sb: Sandbox, text: string) => {
  for (const p of sb.relay.find("POST /v1/cc/decision")) if ((await sb.phone.open(p.json.blob)).permissionSummary === text) return p;
  return undefined;
};
const answerFrom = async (sb: Sandbox, requestId: string, answer: Record<string, unknown>) =>
  sb.relay.answer(requestId, await sb.phone.answer({ requestId, ...answer } as { requestId: string; decision: string }));
const getsOf = (sb: Sandbox, requestId: string) => sb.relay.find(`GET /v1/cc/decision/${requestId}`);
const requestIdOf = (g: RelayRequest) => decodeURIComponent(g.path.slice("/v1/cc/decision/".length));
const holdGone = (sb: Sandbox, id = T) => sb.waitFor(() => !sb.file(`sessions/${id}.hold`).exists || null, { what: "the hold to end", timeoutMs: 20_000 });

spec("BS-HD-137", "the Codex card carries the folder's live branch after folderKey (never the cwd); a row with no pinned folder has no branch key", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const cwd = `${sb.home}/proj-branch`;
  sb.write(`${cwd}/.git/HEAD`, "ref: refs/heads/feat/hybrid-lan\n");
  const { app } = await bridgeUp(sb, { threads: { "thread-b": { folderKey: "0123456789ab", cwd }, [T]: {} } });
  app.send(userInput(7, [question()], "thread-b"));
  app.send(userInput(8, [question()], T));
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  const card = async (sessionId: string) => sb.phone.open(sb.relay.find("POST /v1/cc/decision").find((p) => p.json.sessionId === sessionId)!.json.blob);

  const withBranch = await card("thread-b");
  expect(withBranch.branch).toBe("feat/hybrid-lan");
  const keys = Object.keys(withBranch);
  const firstPermission = keys.findIndex((k) => k.startsWith("permission"));
  expect(keys.slice(firstPermission - 3, firstPermission)).toEqual(["folderKey", "branch", "sid"]);
  expect(JSON.stringify(withBranch)).not.toContain(cwd);

  const without = await card(T);
  expect("branch" in without).toBe(false);
  expect("folderKey" in without).toBe(false);
});

spec("BS-HD-138", "3 questions x 8 options with long descriptions: the card sheds every description, keeps every label, and the answer still lands", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  const questions = [0, 1, 2].map((i) => question({
    id: `scope-${i}`, header: `Scope ${i}`, question: `How much should I change in area ${i}?`,
    options: Array.from({ length: 8 }, (_, o) => ({ label: `Choice ${o}`, description: "d".repeat(300) })),
  }));
  app.send(userInput(7, questions));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  const wire = (await sb.phone.open(post.json.blob)).permissionQuestions as Record<string, unknown>[];
  expect(wire).toHaveLength(3);
  expect(wire.filter((q) => "d" in q)).toEqual([]);
  for (const q of wire) expect(q.o).toEqual(Array.from({ length: 8 }, (_, o) => `Choice ${o}`));

  await answerFrom(sb, post.json.requestId, { decision: "answer", answers: ["Choice 0", "Choice 0", "Choice 0"] });
  const reply = await app.waitFor("the answer", (m) => m.id === 7 && "result" in m);
  expect(reply).toEqual({ id: 7, result: { answers: { "scope-0": { answers: ["Choice 0"] }, "scope-1": { answers: ["Choice 0"] }, "scope-2": { answers: ["Choice 0"] } } } });
});

spec("BS-HD-139", "labels ambiguous after the 60-character cap, an astral displayed-label collision, or a padded label are never posted", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  const astral = `x${"😀".repeat(80)}`;
  const shown = `${Array.from(astral).slice(0, 59).join("")}…`; // what the phone would show: 59 code points + an ellipsis
  const refused = [
    [{ label: `${"A".repeat(70)}1`, description: "One" }, { label: `${"A".repeat(70)}2`, description: "Two" }],
    [{ label: astral, description: "Astral" }, { label: shown, description: "Displayed collision" }],
    [{ label: " Fast ", description: "Padded" }],
  ];
  refused.forEach((options, i) => app.send(userInput(10 + i, [question({ question: `Refused ${i}?`, options })])));
  app.send(userInput(20, [question({ question: "Renderable?" })]));

  await sb.relay.waitFor("POST /v1/cc/decision");
  await Bun.sleep(500);
  const posts = sb.relay.find("POST /v1/cc/decision");
  expect(posts).toHaveLength(1);
  expect((await sb.phone.open(posts[0]!.json.blob)).permissionSummary).toBe("Renderable?");
});

spec("BS-HD-140", "the relay sizes each GET from its OWN round trips: 4 s first contact, the 2 s floor when healthy, 3x the median capped at 8 s", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  // Per thread, the n-th GET's scripted answer (undefined = the worker's normal answer).
  const script: Record<string, (n: number) => { delayMs?: number; hang?: boolean } | undefined> = {
    slow: (n) => (n === 1 ? { delayMs: 3_300 } : n === 2 ? { hang: true } : undefined), // a tunnel that answers in 3.3 s
    fast: (n) => (n === 1 || n === 3 ? { hang: true } : undefined),                       // a healthy worker, two lost GETs
  };
  const seen = new Map<string, number>();
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => {
    const id = requestIdOf(g);
    const session = sb.relay.find("POST /v1/cc/decision").find((p) => p.json.requestId === id)!.json.sessionId as string;
    const n = (seen.get(id) ?? 0) + 1;
    seen.set(id, n);
    const step = script[session]!(n);
    if (step?.hang) return { hang: true };
    if (step?.delayMs) await Bun.sleep(step.delayMs);
    return undefined;
  });
  const { app } = await bridgeUp(sb, { threads: { slow: {}, fast: {} } });
  app.send(userInput(7, [question()], "slow"));
  app.send(userInput(8, [question()], "fast"));
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  const idOf = (session: string) => sb.relay.find("POST /v1/cc/decision").find((p) => p.json.sessionId === session)!.json.requestId as string;
  const [slow, fast] = [idOf("slow"), idOf("fast")];
  await sb.waitFor(() => getsOf(sb, slow).length >= 3 && getsOf(sb, fast).length >= 4 || null, { what: "both relays to poll past their lost GETs", timeoutMs: 40_000 });
  for (const id of [slow, fast]) await answerFrom(sb, id, { decision: "answer", answers: ["Fast"] });
  await app.waitFor("both answers", (m) => m.id === 8 && "result" in m);
  await app.waitFor("both answers", (m) => m.id === 7 && "result" in m);

  const lostAfter = (g: RelayRequest) => g.abortedAt! - g.at;
  const [s1, s2] = getsOf(sb, slow);
  expect(s1!.abortedAt).toBeUndefined();               // 3.3 s fits the 4 s first-contact budget
  expect(lostAfter(s2!)).toBeGreaterThanOrEqual(7_800); // 3 x 3.3 s = 9.9 s, capped at 8 s
  expect(lostAfter(s2!)).toBeLessThan(9_500);
  const [f1, , f3] = getsOf(sb, fast);
  expect(lostAfter(f1!)).toBeGreaterThanOrEqual(3_800); // first contact: 4 s
  expect(lostAfter(f1!)).toBeLessThan(5_500);
  expect(lostAfter(f3!)).toBeGreaterThanOrEqual(1_800); // healthy round trips: the 2 s floor
  expect(lostAfter(f3!)).toBeLessThan(3_500);
});

spec("BS-HD-141", "a 200 with a non-JSON body on the hold POST: one resolve, a content-free bridge trace line, no poll", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/decision", { text: "<html>not json</html>" });
  const { app } = await bridgeUp(sb);
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  expect(resolve.json).toEqual({ requestId: post.json.requestId });
  const line = await sb.waitFor(() => sb.trace("bridge").find((t) => t.msg === "Unparseable relay response to the decision hold POST"), { what: "the bridge trace line" });
  expect(line).toMatchObject({ event: "bridge", error: "Error" });
  await Bun.sleep(500);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
  expect(getsOf(sb, post.json.requestId)).toEqual([]);
  expect(sb.file(`sessions/${T}.hold`).exists).toBe(false);
  for (const t of sb.trace("bridge")) expect(JSON.stringify(t)).not.toMatch(/How fast|Fast|Slow|quick|careful/);
});

spec("BS-HD-142", "a non-JSON 200 poll counts as a miss and polling continues to the answer", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  sb.relay.on("GET /v1/cc/decision/:id", { text: "garbage" }, () => undefined);
  const { app } = await bridgeUp(sb);
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await answerFrom(sb, post.json.requestId, { decision: "answer", answers: ["Slow"] });
  expect(await app.waitFor("the answer", (m) => m.id === 7 && "result" in m)).toEqual({ id: 7, result: { answers: { q1: { answers: ["Slow"] } } } });
  expect(getsOf(sb, post.json.requestId)).toHaveLength(2);
  expect(sb.trace("bridge").filter((t) => t.msg === "Unparseable relay poll response")).toHaveLength(1);
});

spec("BS-HD-143", "unusable polls (garbage 200s, 429 then 5xx) ride the 100-miss cap, then settle RECONNECTING; an answered relay clears it", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  const { app } = await bridgeUp(sb, { pollMs: "30" }); // the 3 s poll becomes 30 ms
  const giveUp = async (id: number, replies: Responder[]) => {
    sb.relay.on("GET /v1/cc/decision/:id", ...replies);
    app.send(userInput(id, [question({ question: `Miss ${id}?` })]));
    const post = await sb.waitFor(() => cardAsking(sb, `Miss ${id}?`), { what: `question ${id}'s card` });
    await sb.waitFor(() => getsOf(sb, post.json.requestId).length >= 100 || null, { what: "100 polls", timeoutMs: 25_000 });
    await holdGone(sb);
    await Bun.sleep(300);
    expect(getsOf(sb, post.json.requestId)).toHaveLength(100);
    const record = sb.file(`sessions/${T}.json`).json();
    expect(record.attentionStalledAt).toEqual(expect.any(Number));
    expect(record.ts).toBe(record.attentionStalledAt);
    expect(await sb.phone.open(record.blob)).toMatchObject({ status: "needsAttention", agent: "codex", reconnecting: Math.floor(record.attentionStalledAt / 1000) });
  };
  await giveUp(7, [{ text: "garbage" }]);
  await giveUp(8, [{ status: 429, json: { error: "slow down" } }, { status: 500, json: { error: "boom" } }]);

  // A relay that is answered settles with the stall cleared.
  sb.relay.on("GET /v1/cc/decision/:id", () => undefined);
  app.send(userInput(9, [question({ question: "Answered?" })]));
  const post = await sb.waitFor(() => cardAsking(sb, "Answered?"), { what: "the answered question's card" });
  await answerFrom(sb, post.json.requestId, { decision: "answer", answers: ["Fast"] });
  await app.waitFor("the answer", (m) => m.id === 9 && "result" in m);
  await holdGone(sb);
  const record = sb.file(`sessions/${T}.json`).json();
  expect("attentionStalledAt" in record).toBe(false);
  const blob = await sb.phone.open(record.blob);
  expect(blob.status).toBe("working");
  expect("reconnecting" in blob).toBe(false);
});

spec("BS-HD-144", "a Mac resolution landing while the hold POST is in flight still retires it with exactly one resolve", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  sb.relay.on("POST /v1/cc/decision", async () => { await gate; return undefined; }); // the worker commits late
  const { app } = await bridgeUp(sb);
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  app.send({ method: "serverRequest/resolved", params: { requestId: 7, threadId: T } });

  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  expect(resolve.json).toEqual({ requestId: post.json.requestId });
  await sb.waitFor(() => post.abortedAt !== undefined || null, { what: "the hold POST to be cancelled" });
  release();
  await Bun.sleep(500);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
  expect(getsOf(sb, post.json.requestId)).toEqual([]);
  expect(sb.file(`sessions/${T}.hold`).exists).toBe(false);
});

spec("BS-HD-145", "two 401, 403 or 410 polls end the relay after exactly 2 GETs; a single 404 between pendings is tolerated", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  for (const [i, status] of [401, 403, 410].entries()) {
    sb.relay.on("GET /v1/cc/decision/:id", { status, json: { error: "nope" } });
    app.send(userInput(10 + i, [question({ question: `Status ${status}?` })]));
    const post = await sb.relay.waitFor("POST /v1/cc/decision", { count: i + 1 });
    await sb.waitFor(() => getsOf(sb, post.json.requestId).length >= 2 || null, { what: `two ${status} polls` });
    await holdGone(sb);
    await Bun.sleep(400);
    expect({ status, gets: getsOf(sb, post.json.requestId).length }).toEqual({ status, gets: 2 });
  }

  // 404, pending (resets the strike count), 404, then the phone's answer.
  sb.relay.on("GET /v1/cc/decision/:id", { status: 404, json: { error: "unknown" } }, { json: { status: "pending" } }, { status: 404, json: { error: "unknown" } }, () => undefined);
  app.send(userInput(13, [question({ question: "Tolerated?" })]));
  const post = await sb.relay.waitFor("POST /v1/cc/decision", { count: 4 });
  await answerFrom(sb, post.json.requestId, { decision: "answer", answers: ["Fast"] });
  expect(await app.waitFor("the answer", (m) => m.id === 13 && "result" in m)).toEqual({ id: 13, result: { answers: { q1: { answers: ["Fast"] } } } });
  expect(getsOf(sb, post.json.requestId)).toHaveLength(4);
});

spec("BS-HD-152", "a phone Deny whose turn/interrupt the app-server refuses: one resolve and a content-free bridge trace line", { timeoutMs: 45_000 }, async (sb) => {
  sb.record(T, { agent: "codex", label: "proj", title: "Speed run", op: "update", prio: 1, lastEvent: "needsAttention" });
  const app = await sb.codexAppServer({ loaded: [[T]], errors: { "turn/interrupt": { code: -32600, message: "wrong active turn" } } });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_HOLD_POLL_MS: "100" } });
  await app.waitFor(`thread/resume ${T}`, (m) => m.method === "thread/resume" && m.params?.threadId === T);
  app.send(userInput(7));
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await answerFrom(sb, post.json.requestId, { decision: "deny" });

  await app.waitFor("turn/interrupt", (m) => m.method === "turn/interrupt");
  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  expect(resolve.json).toEqual({ requestId: post.json.requestId });
  await sb.waitFor(() => sb.trace("bridge").find((t) => t.msg === "Codex deny was not delivered to app-server (transport-error)"), { what: "the undelivered trace line" });
  await holdGone(sb);
  await Bun.sleep(300);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
  expect(app.received().filter((m) => m.id === 7)).toEqual([]); // never a forged answer
  for (const t of sb.trace("bridge")) expect(JSON.stringify(t)).not.toMatch(/How fast|Speed|Fast|Slow|quick|careful/);
});

spec("BS-HD-94", "a Codex card from a row with sessionStartedAt carries startedAt as the envelope's last key; a row without one has no startedAt", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const startedAt = Date.now() - 60_000;
  const { app } = await bridgeUp(sb, { threads: { "thread-s": { sessionStartedAt: startedAt }, [T]: {} } });
  app.send(userInput(7, [question()], "thread-s"));
  app.send(userInput(8, [question()], T));
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  const envelope = (sessionId: string) => sb.relay.find("POST /v1/cc/decision").find((p) => p.json.sessionId === sessionId)!.json;

  const withStart = envelope("thread-s");
  expect(Object.keys(withStart)).toEqual(["v", "sessionId", "requestId", "op", "prio", "ts", "attentionKind", "blob", "fallbackBlob", "startedAt"]);
  expect(withStart.startedAt).toBe(startedAt);
  expect("startedAt" in envelope(T)).toBe(false);
});

spec("BS-HD-95", "an isOther question rides on the Codex card as x:true (absent otherwise), and typed Other text reaches the app-server TUI-shaped", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  app.send(userInput(7, [question({ question: "Other allowed?", isOther: true })]));
  app.send(userInput(8, [question({ question: "Plain?" })]));
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  const other = (await cardAsking(sb, "Other allowed?"))!;
  const plain = (await cardAsking(sb, "Plain?"))!;

  expect((await sb.phone.open(other.json.blob)).permissionQuestions).toEqual([{ q: "Other allowed?", h: "Speed", o: ["Fast", "Slow"], d: ["quick", "careful"], x: true }]);
  expect("x" in (await sb.phone.open(plain.json.blob)).permissionQuestions[0]).toBe(false);
  await answerFrom(sb, other.json.requestId, { decision: "answer", answers: [""], other: ["do it my way"] });
  expect(await app.waitFor("the Other answer", (m) => m.id === 7 && "result" in m))
    .toEqual({ id: 7, result: { answers: { q1: { answers: ["None of the above", "user_note: do it my way"] } } } });
});

spec("BS-HD-96", "a live duplicate app-server request id makes no second card: one card, a content-free bridge trace line, one answer back", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  app.send(userInput(7));
  app.send(userInput(7, [question({ question: "Again?" })]));
  // Barrier: a later message on the same connection is handled after the duplicate.
  app.send(userInput(9, [question({ question: "Barrier?" })]));
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  await sb.waitFor(() => sb.trace("bridge").find((t) => t.msg === "Duplicate app-server request id"), { what: "the duplicate trace line" });
  await Bun.sleep(300);

  const posts = sb.relay.find("POST /v1/cc/decision");
  expect(posts).toHaveLength(2);
  expect(await cardAsking(sb, "Again?")).toBeUndefined();
  const first = (await cardAsking(sb, "How fast?"))!;
  await answerFrom(sb, first.json.requestId, { decision: "answer", answers: ["Slow"] });
  expect(await app.waitFor("the answer", (m) => m.id === 7 && "result" in m)).toEqual({ id: 7, result: { answers: { q1: { answers: ["Slow"] } } } });
  await Bun.sleep(300);
  expect(app.received().filter((m) => m.id === 7)).toHaveLength(1);
  for (const t of sb.trace("bridge")) expect(JSON.stringify(t)).not.toMatch(/How fast|Again|Speed|Fast|Slow|quick|careful/);
});
