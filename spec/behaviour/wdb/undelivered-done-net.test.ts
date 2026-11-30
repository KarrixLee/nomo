// WDB: Undelivered-done net — a done the hook wrote but never got to the relay (`donePending`) is re-posted,
// with a grace for the hook's own send, a bounded retry, and a stand-down while the courier owns the session.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const debt = (ts: number) => ({ lastEvent: "done", op: "done", sentDone: true, donePending: true, ts, title: "T" });

spec("BS-WDB-08", "a done debt is re-posted once with its at frozen at the Stop; a debt younger than 4 s waits for the hook", async (sb) => {
  const ts = Date.now() - 10_000;
  sb.record("s1", debt(ts));
  // A debt for a session the relay holds (its start landed); one it has no row for is BS-WDB-410 (D78).
  sb.relay.sessions.set("s1", { lastTs: ts - 60_000, ended: false });
  await sb.helper.sweepOnce({ env: quiet });

  const [post, ...more] = sb.relay.events();
  expect(more).toEqual([]);
  expect(post).toMatchObject({ sessionId: "s1", op: "done", prio: 0 });
  expect(await sb.phone.open(post.blob)).toMatchObject({ status: "done", title: "T", at: Math.floor(ts / 1000) });
  expect(Object.keys(sb.file("sessions/s1.json").json())).not.toContain("donePending");

  // A 2-s-old debt: the hook's own POST may still be in flight, so nothing goes out before it is 4 s old.
  const young = Date.now() - 2_000;
  sb.record("s2", debt(young));
  sb.relay.sessions.set("s2", { lastTs: young - 60_000, ended: false });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "200" } });
  const repost = await sb.waitFor(() => sb.relay.find("POST /v1/cc/event").find((r) => r.json.sessionId === "s2"), { what: "s2's done" });
  expect(repost.at - young).toBeGreaterThanOrEqual(4_000);
  await Bun.sleep(600);
  expect(sb.relay.events().filter((e) => e.sessionId === "s2")).toHaveLength(1);
});

spec("BS-WDB-09", "a failing re-post is retried 5 times, then the debt is dropped and the cap traced", async (sb) => {
  sb.record("s1", debt(Date.now() - 10_000));
  sb.relay.on("POST /v1/cc/event", { status: 503 });
  for (let n = 1; n <= 5; n++) {
    await sb.helper.sweepOnce({ env: quiet });
    expect(sb.relay.events()).toHaveLength(n);
    if (n < 5) expect(sb.file("sessions/s1.json").json()).toMatchObject({ donePending: true, doneAttempts: n });
  }
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events()).toHaveLength(5);
  const rec = sb.file("sessions/s1.json").json();
  expect(rec).toMatchObject({ lastEvent: "done", op: "done", sentDone: true });
  expect(Object.keys(rec)).not.toContain("donePending");
  expect(Object.keys(rec)).not.toContain("doneAttempts");
  const lines = sb.trace("pending-done");
  expect(lines.map((l) => l.status ?? l.outcome)).toEqual([503, 503, 503, 503, 503, "capped"]);
  expect(lines.at(-1)).toMatchObject({ sessionId: "s1", outcome: "capped", delivered: false });
});

spec("BS-WDB-10", "the re-post gets a 5 s budget: a 3 s answer is delivered, a 6 s one times out at 5 s", { timeoutMs: 40_000 }, async (sb) => {
  sb.record("s1", debt(Date.now() - 10_000));
  sb.relay.on("POST /v1/cc/event", { delayMs: 3000 });
  await sb.helper.sweepOnce({ env: quiet });
  const [ok] = sb.trace("pending-done");
  expect(ok).toMatchObject({ sessionId: "s1", delivered: true, status: 200 });
  expect(ok!.ms).toBeGreaterThanOrEqual(3000);
  expect(ok!.ms).toBeLessThan(5000);
  expect(Object.keys(sb.file("sessions/s1.json").json())).not.toContain("donePending");

  sb.record("s2", debt(Date.now() - 10_000));
  sb.relay.on("POST /v1/cc/event", { delayMs: 6000 });
  await sb.helper.sweepOnce({ env: quiet });
  const late = sb.trace("pending-done").find((l) => l.sessionId === "s2");
  expect(late).toMatchObject({ delivered: false, error: "timeout" });
  expect(late!.ms).toBeGreaterThanOrEqual(5000);
  expect(late!.ms).toBeLessThan(6000);
  expect(sb.file("sessions/s2.json").json()).toMatchObject({ donePending: true, doneAttempts: 1 });
});

spec("BS-WDB-39", "while the courier still carries a frame of the session, the net sends no done of its own", async (sb) => {
  // A real hook queues a frame for s1; then the record is the debt the net would otherwise repay.
  await sb.run("cc-status", {
    env: { NOMO_OUTBOX: "force" },
    stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" },
  });
  expect(sb.ls("outbox")).toHaveLength(1);
  sb.record("s1", debt(Date.now() - 10_000));
  sb.relay.on("POST /v1/cc/event", (req) => (req.headers["x-cc-role"] === "watchdog" ? undefined : { delayMs: 2000 }));
  await sb.helper.sweepOnce({ env: quiet });

  const posts = sb.relay.find("POST /v1/cc/event").filter((r) => r.json.sessionId === "s1");
  expect(posts.map((r) => `${r.json.op}:${r.headers["x-cc-role"] ?? "hook"}`)).toEqual(["update:hook"]); // the courier's frame only
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ donePending: true });
});

// D78: a relay failure must not lose an Antigravity turn for good. Antigravity throttles its keep-alives
// (one frame per 15 s), so a short turn is just a start and a done; when the relay fails both, the done
// record wipes the start's `updatePending` debt, and the net's watchdog done for a session the worker has
// no row for is dropped as a restatement. Real hooks, the real courier, a relay that answers 503 and then
// recovers.
const CONV = "c0ffee00-0000-4000-8000-000000000410";
const agy = (sb: Sandbox, event: string) =>
  sb.run("antigravity-status", { args: [event], stdin: { conversationId: CONV, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro" } });
const posts = (sb: Sandbox) => sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === CONV);
const role = (r: { headers: Record<string, string | undefined> }) => r.headers["x-cc-role"] ?? "hook";
const dropped = (r: { reply?: unknown }) => (r.reply as { dropped?: string } | undefined)?.dropped ?? null;
/** Every frame of CONV the relay ACCEPTED (200, not dropped), in arrival order, once all are answered. */
async function accepted(sb: Sandbox) {
  await Promise.all(posts(sb).map((r) => sb.relay.answered(r)));
  return posts(sb).filter((r) => r.status === 200 && dropped(r) === null);
}
/** The relay answers every event 503 while `down.on`; otherwise the normal worker answer. */
function outage(sb: Sandbox) {
  const down = { on: false };
  sb.relay.on("POST /v1/cc/event", () => (down.on ? { status: 503, json: { error: "overloaded" } } : undefined));
  return down;
}

spec("BS-WDB-410", "an Antigravity turn whose start AND done both hit 503 reaches the relay after recovery and ends done (D78)", { entries: ["antigravity-status", "cc-watchdog"], env: { NOMO_OUTBOX: "force" }, timeoutMs: 60_000 }, async (sb) => {
  const down = outage(sb);
  down.on = true;
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "200" } });
  await agy(sb, "PreInvocation");
  await sb.waitFor(() => posts(sb).find((r) => r.json.op === "start" && r.status === 503), { what: "the hook's start, answered 503" });
  await agy(sb, "Stop");
  await sb.waitFor(() => posts(sb).find((r) => r.json.op === "done" && role(r) === "hook" && r.status === 503), { what: "the hook's done, answered 503" });
  // The net's own done fails too while the relay is down (past the 4 s grace).
  await sb.waitFor(() => posts(sb).find((r) => r.json.op === "done" && role(r) === "watchdog" && r.status === 503), { what: "the net's done during the outage", timeoutMs: 15_000 });
  down.on = false;
  await sb.waitFor(() => !sb.file(`sessions/${CONV}.json`).json().donePending || null, { what: "the done debt to settle", timeoutMs: 15_000 });

  // The relay now holds the session, and its latest state is the done.
  const ok = await accepted(sb);
  expect(ok.map((r) => `${r.json.op}:${role(r)}`)).toEqual(["start:watchdog", "done:watchdog"]);
  const done = ok.at(-1)!;
  expect(sb.relay.sessions.get(CONV)).toEqual({ lastTs: done.json.ts, ended: false });
  expect(ok[0]!.json.ts).toBeLessThanOrEqual(done.json.ts);
  expect(await sb.phone.open(ok[0]!.json.blob)).toMatchObject({ status: "working", agent: "antigravity" });
  expect(await sb.phone.open(done.json.blob)).toMatchObject({ status: "done", agent: "antigravity" });
  expect(posts(sb).filter((r) => dropped(r) === "stale")).toEqual([]);
  expect(sb.file(`sessions/${CONV}.json`).json()).toMatchObject({ op: "done", lastEvent: "done" });
  // The trace says what happened: the restated done, then the re-introduction that landed.
  const lines = sb.trace("pending-done").filter((l) => l.sessionId === CONV);
  expect(lines.find((l) => l.dropped === "watchdog-restatement")).toMatchObject({ delivered: true, status: 200 });
  expect(lines.at(-1)).toMatchObject({ outcome: "delivered", delivered: true, reintroduced: true, status: 200 });
});

spec("BS-WDB-411", "a done dropped during the outage, on a session the relay already holds, is re-sent once as the latest state: no second start (D78)", { entries: ["antigravity-status", "cc-watchdog"], env: { NOMO_OUTBOX: "force" }, timeoutMs: 60_000 }, async (sb) => {
  const down = outage(sb);
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "200" } });
  await agy(sb, "PreInvocation");
  await sb.waitFor(() => posts(sb).find((r) => r.json.op === "start" && r.status === 200), { what: "the hook's start, delivered" });
  down.on = true;
  await agy(sb, "Stop");
  await sb.waitFor(() => posts(sb).find((r) => r.json.op === "done" && role(r) === "hook" && r.status === 503), { what: "the hook's done, answered 503" });
  await sb.waitFor(() => posts(sb).find((r) => r.json.op === "done" && role(r) === "watchdog" && r.status === 503), { what: "the net's done during the outage", timeoutMs: 15_000 });
  down.on = false;
  await sb.waitFor(() => !sb.file(`sessions/${CONV}.json`).json().donePending || null, { what: "the done debt to settle", timeoutMs: 15_000 });

  const ok = await accepted(sb);
  expect(ok.map((r) => `${r.json.op}:${role(r)}`)).toEqual(["start:hook", "done:watchdog"]);
  const done = ok.at(-1)!;
  expect(done.json.ts).toBeGreaterThan(ok[0]!.json.ts);
  expect(sb.relay.sessions.get(CONV)).toEqual({ lastTs: done.json.ts, ended: false });
  expect(await sb.phone.open(done.json.blob)).toMatchObject({ status: "done", agent: "antigravity" });
  expect(posts(sb).filter((r) => role(r) === "watchdog" && r.json.op === "start")).toEqual([]);
  expect(sb.trace("pending-done").filter((l) => l.reintroduced || l.dropped)).toEqual([]);
});
