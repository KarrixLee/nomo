// HD (ledger gap-fill): the helper's Codex bridge below the relay — the app-server client's lifecycle
// (thread/read, disconnect, back-off reset, own resolutions) and the websocket transport over
// `codex app-server proxy` (fragments, close, the 1 MiB limit, a proxy that dies with stderr). The
// app-server is the stand-in (fake-codex.ts); the helper is the real one.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const T = "thread-1";
const quiet = "lan,activity,presence";

/** A codex row the bridge can hold for, the stand-in app-server with it loaded, and a helper. */
async function bridgeUp(sb: Sandbox, opts: { env?: Record<string, string>; connections?: string[] } = {}) {
  sb.record(T, { agent: "codex", label: "proj", title: "Speed run", op: "update", prio: 1, lastEvent: "needsAttention" });
  const app = await sb.codexAppServer({ loaded: [[T]], ...(opts.connections ? { connections: opts.connections } : {}) });
  const helper = await sb.helper.start({ env: { NOMO_NO_SERVICES: quiet, NOMO_HOLD_POLL_MS: "100", ...opts.env } });
  await app.waitFor(`thread/resume ${T}`, (m) => m.method === "thread/resume" && m.params?.threadId === T);
  return { app, helper };
}

const question = (over: Record<string, unknown> = {}) => ({
  id: "q1", header: "Speed", question: "How fast?", isOther: false, isSecret: false,
  options: [{ label: "Fast", description: "quick" }, { label: "Slow", description: "careful" }], ...over,
});
const userInput = (id: number, questions: unknown[] = [question()]) => ({
  method: "item/tool/requestUserInput", id,
  params: { threadId: T, turnId: "turn-1", itemId: `item-${id}`, questions, autoResolutionMs: null },
});

/** One unmasked server frame (7/16/64-bit length forms). */
function frame(opcode: number, payload: Buffer | string, fin = true): Buffer {
  const body = Buffer.from(payload);
  const n = body.length;
  const b0 = (fin ? 0x80 : 0) | opcode;
  let head: Buffer;
  if (n < 126) head = Buffer.from([b0, n]);
  else if (n <= 0xffff) head = Buffer.from([b0, 126, n >> 8, n & 0xff]);
  else { head = Buffer.alloc(10); head[0] = b0; head[1] = 127; head.writeBigUInt64BE(BigInt(n), 2); }
  return Buffer.concat([head, body]);
}
const raw = (...frames: Buffer[]) => ({ $raw: Buffer.concat(frames).toString("base64") });

type App = Awaited<ReturnType<Sandbox["codexAppServer"]>>;
const spawned = (app: App) => app.log().filter((e) => e.kind === "spawn").map((e) => e.pid as number);
const of = (app: App, pid: number, kind: string) => app.log().filter((e) => e.pid === pid && e.kind === kind);
/** The k-th proxy (1-based) once it has finished its handshake. */
const connected = (sb: Sandbox, app: App, k: number) => sb.waitFor(() => {
  const pid = spawned(app)[k - 1];
  return pid !== undefined && of(app, pid, "recv").some((e) => e.msg.method === "initialized") && pid;
}, { what: `connection ${k} to finish its handshake`, timeoutMs: 15_000 });
const gone = (pid: number) => { try { process.kill(pid, 0); return false; } catch { return true; } };
const cardAsking = async (sb: Sandbox, text: string) => {
  for (const p of sb.relay.find("POST /v1/cc/decision")) if ((await sb.phone.open(p.json.blob)).permissionSummary === text) return p;
  return undefined;
};

spec("BS-HD-130", "a pending Plan picker's daemon query is exactly thread/read {threadId, includeTurns:false}", { timeoutMs: 30_000 }, async (sb) => {
  const at = new Date().toISOString();
  const ev = (type: string) => ({ timestamp: at, type: "event_msg", payload: { type } });
  const plan = { timestamp: at, type: "response_item", payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: "<proposed_plan>\n1. Do it\n</proposed_plan>" }] } };
  sb.record(T, {
    agent: "codex", title: "T", lastEvent: "needsAttention", op: "update", prio: 1,
    pendingPlanPicker: true, planPickerPendingSince: Date.now(), transcript: sb.codexRollout(T, [ev("task_started"), plan, ev("task_complete")]),
  });
  const app = await sb.codexAppServer({ loaded: [[T]] });
  // Fast sweeps: the first one builds the bridge; a later one finds it ready and asks the daemon.
  await sb.helper.start({ env: { NOMO_NO_SERVICES: quiet, NOMO_POLL_MS: "300" } });

  const read = await app.waitFor("thread/read", (m) => m.method === "thread/read");
  expect(JSON.stringify(read)).toBe(`{"method":"thread/read","id":${read.id},"params":{"threadId":"${T}","includeTurns":false}}`);
  expect(Number.isInteger(read.id)).toBe(true);
  // Never the turn history, on any query.
  expect(app.received().filter((m) => m.method === "thread/read" && m.params?.includeTurns !== false)).toEqual([]);
});

spec("BS-HD-131", "an app-server disconnect retires every live question card, and the next connection never gets an answer for them", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb, { env: { NOMO_TIME_SCALE: "0.01" } }); // reconnect back-off 5 s → 50 ms
  app.send(userInput(7));
  app.send(userInput(8, [question({ question: "Second?" })]));
  const posts = [await sb.relay.waitFor("POST /v1/cc/decision"), await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })];
  const ids = posts.map((p) => p.json.requestId as string);
  const getsOf = (id: string) => sb.relay.find(`GET /v1/cc/decision/${id}`);
  await sb.waitFor(() => ids.every((id) => getsOf(id).length > 0) || null, { what: "both holds to be polling" });
  const first = spawned(app)[0]!;

  app.send(raw(frame(0x2, "{}"))); // a binary frame: the connection is dropped
  await sb.waitFor(() => sb.relay.find("POST /v1/cc/decision/resolve").length >= 2 || null, { what: "two resolves" });
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((r) => r.json.requestId).sort()).toEqual([...ids].sort());
  const second = await connected(sb, app, 2);
  expect(second).not.toBe(first);

  // The phone answers both old cards now: nothing polls them and nothing reaches the new connection.
  const pollsAtRetire = ids.map((id) => getsOf(id).length);
  for (const id of ids) sb.relay.answer(id, await sb.phone.answer({ requestId: id, decision: "answer", answers: ["Fast"] }));
  await Bun.sleep(1_000);
  expect(ids.map((id) => getsOf(id).length)).toEqual(pollsAtRetire);
  expect(app.received().filter((m) => (m.id === 7 || m.id === 8) && "result" in m)).toEqual([]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(2);
});

spec("BS-HD-132", "the phone's own answer or deny, then the app-server's resolution of it, never sends a resolve", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  const answer = async (requestId: string, body: Record<string, unknown>) =>
    sb.relay.answer(requestId, await sb.phone.answer({ requestId, ...body } as { requestId: string; decision: string }));

  app.send(userInput(7));
  const asked = await sb.relay.waitFor("POST /v1/cc/decision");
  await answer(asked.json.requestId, { decision: "answer", answers: ["Fast"] });
  await app.waitFor("the answer", (m) => m.id === 7 && "result" in m);
  app.send({ method: "serverRequest/resolved", params: { requestId: 7, threadId: T } });

  app.send(userInput(8, [question({ question: "Deny me?" })]));
  const denied = await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  await answer(denied.json.requestId, { decision: "deny" });
  await app.waitFor("turn/interrupt", (m) => m.method === "turn/interrupt");
  app.send({ method: "serverRequest/resolved", params: { requestId: 8, threadId: T } });

  // Barrier: a later message on the same connection is handled after both resolutions.
  app.send(userInput(9, [question({ question: "Barrier?" })]));
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 3 });
  await Bun.sleep(300);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toEqual([]);
});

spec("BS-HD-133", "after a successful handshake the reconnect delay starts again from the 5 s base", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const scale = 0.02; // NOMO_TIME_SCALE: base 5 s → 100 ms
  const base = 5_000 * scale;
  // Three failed attempts (back-off 100, 200, 400 ms), then a connection that completes its handshake.
  const { app } = await bridgeUp(sb, {
    connections: ["exit", "exit", "exit", "ok"],
    env: { NOMO_TIME_SCALE: String(scale), NOMO_POLL_MS: "15000" }, // no sweep re-arms the client meanwhile
  });
  const pid = await connected(sb, app, 4);
  const at = app.log().filter((e) => e.kind === "spawn").map((e) => e.at as number);
  expect(at[3]! - at[2]!).toBeGreaterThanOrEqual(base * 4 - 5); // the third reconnect still waited 4× base

  app.send(raw(frame(0x2, "{}"))); // drop the good connection
  await connected(sb, app, 5);
  const dropped = app.log().find((e) => e.pid === pid && e.kind === "sent")!.at as number;
  const next = app.log().filter((e) => e.kind === "spawn")[4]!.at as number;
  // Reset: the base delay again, not the 8× an unreset back-off would wait.
  expect(next - dropped).toBeGreaterThanOrEqual(base - 5);
  expect(next - dropped).toBeLessThan(base * 5);
});

spec("BS-HD-134", "a fragmented text message with an interleaved ping is reassembled into one message, and the ping is ponged", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const { app } = await bridgeUp(sb);
  const pid = spawned(app)[0]!;
  const text = Buffer.from(JSON.stringify(userInput(7, [question({ question: "Fragmented?" })])));
  app.send(raw(frame(0x1, text.subarray(0, 40), false), frame(0x9, "hi"), frame(0x0, text.subarray(40))));

  const post = await sb.waitFor(() => cardAsking(sb, "Fragmented?"), { what: "the reassembled question's card" });
  expect(post.json.sessionId).toBe(T);
  expect(of(app, pid, "frame").filter((f) => f.opcode === 0xa)).toEqual([expect.objectContaining({ masked: true, fin: true, payload: Buffer.from("hi").toString("hex") })]);
  expect(spawned(app)).toEqual([pid]); // the same connection carried it all
});

spec("BS-HD-135", "an inbound message of exactly 1 MiB is accepted; one byte over drops the connection", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  const MiB = 1 << 20;
  const padded = (msg: unknown, bytes: number) => {
    const text = JSON.stringify(msg);
    return Buffer.from(text + " ".repeat(bytes - Buffer.byteLength(text))); // trailing whitespace is valid JSON
  };
  const { app } = await bridgeUp(sb, { env: { NOMO_TIME_SCALE: "0.01" } });
  const first = spawned(app)[0]!;

  app.send(raw(frame(0x1, padded(userInput(7, [question({ question: "Exactly?" })]), MiB))));
  await sb.waitFor(() => cardAsking(sb, "Exactly?"), { what: "the 1 MiB question's card", timeoutMs: 15_000 });
  expect(spawned(app)).toEqual([first]);

  app.send(raw(frame(0x1, padded(userInput(8, [question({ question: "Over?" })]), MiB + 1))));
  await connected(sb, app, 2);
  await sb.waitFor(() => gone(first) || null, { what: "the first proxy to be torn down" });
  await Bun.sleep(300);
  expect(await cardAsking(sb, "Over?")).toBeUndefined();
});

spec("BS-HD-136", "a proxy that exits leaves a bridge trace line naming its exit code and the tail of its stderr", { timeoutMs: 30_000 }, async (sb) => {
  await sb.codexAppServer(); // the daemon's control socket, so the helper builds its bridge
  // `codex app-server proxy` writes > 4 KiB of stderr and exits 3. A background sleep keeps stdout open,
  // so the exit (not a stdout end) is what the helper sees.
  sb.fakeBin("codex", [
    `[ "$1 $2" = "app-server proxy" ] || exit 1`,
    `{ printf 'HEADMARK'; head -c 5000 /dev/zero | tr '\\000' a; printf ' socket not found\\n'; } >&2`,
    `sleep 2 2>/dev/null </dev/null &`,
    `sleep 0.3`,
    `exit 3`,
  ].join("\n"));
  await sb.helper.start({ env: { NOMO_NO_SERVICES: quiet } });

  const line = await sb.waitFor(() => sb.trace("bridge").find((t) => String(t.msg).includes("exited")), { what: "the bridge trace line" });
  const prefix = "Codex app-server proxy exited with code 3: ";
  // Only the last 4096 chars of stderr ride along (HEADMARK fell off), and the trace caps msg at 200.
  expect({ event: line.event, error: line.error, msg: line.msg }).toEqual({ event: "bridge", error: "Error", msg: (prefix + "a".repeat(200)).slice(0, 200) });
  expect(sb.trace("bridge").some((t) => String(t.msg).includes("HEADMARK"))).toBe(false);
});

spec("BS-HD-150", "each sweep's refresh resumes only newly loaded threads and never re-resumes a subscribed one", { timeoutMs: 45_000 }, async (sb) => {
  const app = await sb.codexAppServer({ loaded: [[T]] });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: quiet, NOMO_POLL_MS: "300" } }); // a refresh every sweep
  await app.waitFor(`thread/resume ${T}`, (m) => m.method === "thread/resume" && m.params?.threadId === T);
  const lists = () => app.received().filter((m) => m.method === "thread/loaded/list").length;
  const resumes = () => app.received().filter((m) => m.method === "thread/resume").map((m) => m.params.threadId);
  await sb.waitFor(() => lists() >= 3 || null, { what: "two more sweep refreshes" });
  expect(resumes()).toEqual([T]);

  app.setScript({ loaded: [[T, "thread-2"]] }); // a thread loads mid-connection
  await app.waitFor("thread/resume thread-2", (m) => m.method === "thread/resume" && m.params?.threadId === "thread-2");
  const seen = lists();
  await sb.waitFor(() => lists() >= seen + 2 || null, { what: "two refreshes after the new thread" });
  expect(resumes()).toEqual([T, "thread-2"]);
  expect(spawned(app)).toHaveLength(1); // all on one connection
});

spec("BS-HD-151", "a question that arrives before the initialize reply is dropped (no card) and leaves a bridge trace line", { timeoutMs: 45_000 }, async (sb) => {
  sb.record(T, { agent: "codex", label: "proj", title: "Speed run", op: "update", prio: 1, lastEvent: "needsAttention" });
  const app = await sb.codexAppServer({ loaded: [[T]], delays: { initialize: 1_500 } });
  app.send(userInput(7, [question({ question: "Too early?" })])); // forwarded as soon as the upgrade completes
  await sb.helper.start({ env: { NOMO_NO_SERVICES: quiet, NOMO_HOLD_POLL_MS: "100" } });
  await app.waitFor(`thread/resume ${T}`, (m) => m.method === "thread/resume" && m.params?.threadId === T);

  const pid = spawned(app)[0]!;
  const sentAt = app.log().find((e) => e.pid === pid && e.kind === "sent")!.at as number;
  const initAt = app.log().find((e) => e.pid === pid && e.kind === "recv" && e.msg.method === "initialized")!.at as number;
  expect(sentAt).toBeLessThan(initAt); // the question really went out before the handshake finished
  expect(sb.trace("bridge").filter((t) => t.msg === "Dropped item/tool/requestUserInput before the connection was ready")).toHaveLength(1);

  // Barrier: a question on the ready connection becomes the only card.
  app.send(userInput(8, [question({ question: "Ready?" })]));
  await sb.relay.waitFor("POST /v1/cc/decision");
  await Bun.sleep(300);
  const posts = sb.relay.find("POST /v1/cc/decision");
  expect(posts).toHaveLength(1);
  expect((await sb.phone.open(posts[0]!.json.blob)).permissionSummary).toBe("Ready?");
});
