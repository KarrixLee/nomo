// WDB: Undelivered-done net — a done the hook wrote but never got to the relay (`donePending`) is re-posted,
// with a grace for the hook's own send, a bounded retry, and a stand-down while the courier owns the session.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const debt = (ts: number) => ({ lastEvent: "done", op: "done", sentDone: true, donePending: true, ts, title: "T" });

/** A done debt's slow tries keep their back-off, on the helper's own clock and with no slack: each failed try
 *  says when the next may go (`retryAt`: its sweep's time plus `backoffMs`), armed in the sweep that sent it
 *  (after the try before it was written, and no later than its own POST began, `ts - ms`), and the next POST
 *  never begins earlier. The gap between trace lines undercounted the wait by what ran before the earlier
 *  POST in its sweep, and by that POST's own duration (160 ms read after a 200 ms back-off, NOM-363). */
function expectPacedByRetryAt(tries: Record<string, any>[]): void {
  const began = (t: Record<string, any>) => t.ts - t.ms;
  for (let i = 1; i < tries.length; i++) {
    const [prev, next] = [tries[i - 1]!, tries[i]!];
    const armedFrom = prev.retryAt - prev.backoffMs;
    expect({ i, armedFrom: armedFrom <= began(prev) && (i < 2 || armedFrom >= tries[i - 2]!.ts) }).toEqual({ i, armedFrom: true });
    expect({ i, paced: began(next) >= prev.retryAt }).toEqual({ i, paced: true });
  }
}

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

// D79 (NOM-246): this case used to prove a CAP: 5 failed re-posts, then the debt dropped and the record pinned
// settled. That cap lost the done for good on any outage longer than ~25 s of sweeps (the phone kept
// "working" for 75 min, every agent). The rule now: 5 re-posts one per sweep, then one per window of the
// shared resend back-off (the update-debt net's clock), never dropped; the bound is the back-off's rate and,
// finally, the 24 h stale path (BS-WDB-40). Still proven here: the per-sweep fast attempts, the doubling
// spacing after them, the debt kept, every send `x-cc-role: watchdog`, and delivery once the relay is back.
spec("BS-WDB-09", "a failing re-post is retried every sweep 5 times, then on the shared doubling back-off, and is never dropped (D79)", { timeoutMs: 40_000 }, async (sb) => {
  sb.record("s1", debt(Date.now() - 10_000));
  sb.relay.sessions.set("s1", { lastTs: Date.now() - 60_000, ended: false }); // the relay holds the row (D78)
  sb.relay.on("POST /v1/cc/event", { status: 503 });
  for (let n = 1; n <= 5; n++) {
    await sb.helper.sweepOnce({ env: quiet });
    expect(sb.relay.events()).toHaveLength(n);
    expect(sb.file("sessions/s1.json").json()).toMatchObject({ donePending: true, doneAttempts: n });
  }
  // Past the fast attempts: one try per back-off window on a live helper (60 s cap = 12 polls, as in production).
  const POLL = 200;
  const SCALE = (12 * POLL) / 60_000;
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL), NOMO_TIME_SCALE: String(SCALE) } });
  await sb.waitFor(() => sb.trace("pending-done").length >= 11 || null, { what: "six slow re-posts", timeoutMs: 25_000 });
  const lines = sb.trace("pending-done");
  expect(lines.slice(0, 5).map((l) => [l.attempts, l.status, l.backoffMs])).toEqual([0, 1, 2, 3, 4].map((n) => [n, 503, undefined]));
  const slow = lines.slice(5, 11);
  expect(slow.map((l) => l.backoffMs)).toEqual([1, 2, 4, 8, 12, 12].map((k) => k * POLL)); // 5, 10, 20, 40, 60, 60 s
  expectPacedByRetryAt(slow);
  expect(lines.filter((l) => l.outcome === "capped")).toEqual([]);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ donePending: true, lastEvent: "done", op: "done" });
  expect(sb.relay.find("POST /v1/cc/event").every((r) => r.headers["x-cc-role"] === "watchdog")).toBe(true);

  // The relay is back: the next allowed try lands and the debt settles.
  sb.relay.on("POST /v1/cc/event", () => undefined);
  await sb.waitFor(() => !sb.file("sessions/s1.json").json().donePending || null, { what: "the debt paid", timeoutMs: 10_000 });
  await sb.helper.stop();
  expect(sb.trace("pending-done").at(-1)).toMatchObject({ outcome: "delivered", delivered: true, status: 200 });
  expect(Object.keys(sb.file("sessions/s1.json").json())).not.toContain("doneAttempts");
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
  expect(ok[0]!.json.ts).toBeLessThan(done.json.ts);
  expect(await sb.phone.open(ok[0]!.json.blob)).toMatchObject({ status: "working", agent: "antigravity" });
  expect(await sb.phone.open(done.json.blob)).toMatchObject({ status: "done", agent: "antigravity" });
  expect(posts(sb).filter((r) => dropped(r) === "stale")).toEqual([]);
  expect(sb.file(`sessions/${CONV}.json`).json()).toMatchObject({ op: "done", lastEvent: "done" });
  // The trace says what happened: one re-introduction, and it landed.
  expect(sb.trace("reintroduce")).toEqual([expect.objectContaining({ sessionId: CONV, outcome: "delivered", delivered: true, status: 200 })]);
  expect(sb.trace("pending-done").filter((l) => l.sessionId === CONV).at(-1)).toMatchObject({ outcome: "delivered", status: 200 });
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
  expect(sb.trace("reintroduce")).toEqual([]);
});

spec("BS-WDB-412", "a 30 s relay outage right after an Antigravity Stop no longer loses the done: past the 5 fast tries the net keeps trying on the back-off, and the relay ends done (D79)", { entries: ["antigravity-status", "cc-watchdog"], env: { NOMO_OUTBOX: "force" }, timeoutMs: 60_000 }, async (sb) => {
  // 30 s of production sweeps (6 × 5 s) is more than the fast tries cover; scaled here (poll 200 ms, the 60 s
  // back-off cap = 12 polls).
  const POLL = 200;
  const down = outage(sb);
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL), NOMO_TIME_SCALE: String((12 * POLL) / 60_000) } });
  await agy(sb, "PreInvocation");
  await sb.waitFor(() => posts(sb).find((r) => r.json.op === "start" && r.status === 200), { what: "the hook's start, delivered" });
  down.on = true;
  await agy(sb, "Stop");
  const failed = () => sb.trace("pending-done").filter((l) => l.sessionId === CONV && l.status === 503);
  await sb.waitFor(() => failed().length >= 7 || null, { what: "5 fast and 2 slow failed re-posts", timeoutMs: 25_000 });
  down.on = false;
  await sb.waitFor(() => !sb.file(`sessions/${CONV}.json`).json().donePending || null, { what: "the done debt to settle", timeoutMs: 15_000 });

  const tries = sb.trace("pending-done").filter((l) => l.sessionId === CONV);
  expect(tries.filter((l) => l.outcome === "capped")).toEqual([]);
  expect(tries.slice(0, 5).every((l) => l.backoffMs === undefined)).toBe(true);
  expect(tries.slice(5, 7).map((l) => l.backoffMs)).toEqual([POLL, 2 * POLL]);
  const ok = await accepted(sb);
  expect(ok.map((r) => `${r.json.op}:${role(r)}`)).toEqual(["start:hook", "done:watchdog"]);
  const done = ok.at(-1)!;
  expect(sb.relay.sessions.get(CONV)).toEqual({ lastTs: done.json.ts, ended: false });
  expect(await sb.phone.open(done.json.blob)).toMatchObject({ status: "done", agent: "antigravity" });
});

// NOM-255: the done-debt net, the interrupt net and the idle reap share ONE in-memory count of failed done
// tries (the bound that holds when the record write fails). The debt net no longer caps (D79), so its count
// can pass 5 during an outage; when the user's next prompt rewrites the record (no debt), that count must
// not follow the session into its new turn, or the next interrupt is "capped" at once: pinned done on the Mac
// and never sent, the phone left on "working".
const interrupted = [
  { type: "user", message: { role: "user", content: "fix the build" } },
  { type: "assistant", message: { role: "assistant", content: [{ type: "text", text: "On it" }] } },
  { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] } },
];

spec("BS-WDB-420", "a done debt's failed tries do not follow the session into its next turn: a later Esc still sends its done (NOM-255)", { timeoutMs: 40_000 }, async (sb) => {
  const down = { on: true };
  sb.relay.on("POST /v1/cc/event", () => (down.on ? { status: 503, json: { error: "overloaded" } } : undefined));
  sb.record("s1", debt(Date.now() - 10_000));
  sb.relay.sessions.set("s1", { lastTs: Date.now() - 60_000, ended: false }); // the relay holds the row (D78)
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "200" } });
  await sb.waitFor(() => sb.trace("pending-done").filter((l) => l.sessionId === "s1" && l.outcome === "failed").length >= 5 || null, { what: "the five fast tries, all failed" });

  // The next prompt: the hook writes the record whole (no debt, no counter). The turn is then interrupted
  // with Esc, which fires no hook, so the record is a `working` one silent for over 20 s.
  sb.record("s1", { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 25_000, title: "T", transcript: sb.claudeTranscript(interrupted) });
  const first = await sb.waitFor(() => sb.trace("interrupt").find((l) => l.sessionId === "s1"), { what: "the interrupt net's first decision" });
  expect(first).toMatchObject({ outcome: "failed", attempts: 0, delivered: false }); // a try of its own, not "capped"

  down.on = false;
  const delivered = await sb.waitFor(() => sb.trace("interrupt").find((l) => l.sessionId === "s1" && l.outcome === "delivered"), { what: "the interrupt's done delivered" });
  await sb.helper.stop();
  expect(delivered.attempts).toBeLessThan(5);
  expect(sb.trace("interrupt").filter((l) => l.sessionId === "s1" && l.outcome === "capped")).toEqual([]);
  const done = sb.relay.find("POST /v1/cc/event").filter((r) => r.json.sessionId === "s1" && r.status === 200).at(-1)!;
  expect(done.json).toMatchObject({ op: "done", prio: 0 });
  expect(await sb.phone.open(done.json.blob)).toMatchObject({ status: "done", title: "T" });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ lastEvent: "done", op: "done", sentDone: true });
});

// NOM-256: a done whose row the relay no longer holds is re-introduced (start, then the done again, D78). For a
// turn already past the retire horizon (1 h 15 min) that row would live one sweep: the phone would flash it as
// "working" and the next sweep's retire would delete it. Such a done is simply settled; the row stays gone.
spec("BS-WDB-421", "a done debt past the retire horizon is not re-introduced to a relay that dropped its row: no working flash, the record settles and retires (NOM-256)", async (sb) => {
  sb.record("old", debt(Date.now() - 2 * 60 * 60_000)); // the relay evicted this row long ago
  await sb.helper.sweepOnce({ env: quiet });
  const posts = (id: string) => sb.relay.find("POST /v1/cc/event").filter((r) => r.json.sessionId === id);
  expect(posts("old").map((r) => r.json.op)).toEqual(["done"]);
  expect(sb.relay.sessions.has("old")).toBe(false);
  expect(Object.keys(sb.file("sessions/old.json").json())).not.toContain("donePending");
  expect(sb.trace("reintroduce")).toEqual([expect.objectContaining({ sessionId: "old", outcome: "expired", delivered: false })]);
  await sb.helper.sweepOnce({ env: quiet }); // the retire
  expect(posts("old").map((r) => r.json.op)).toEqual(["done", "end"]);
  expect(sb.file("sessions/old.json").exists).toBe(false);

  // Inside the horizon the row is still introduced (D78): start, then the done again.
  sb.record("recent", debt(Date.now() - 30 * 60_000));
  await sb.helper.sweepOnce({ env: quiet });
  expect(posts("recent").map((r) => `${r.json.op}:${r.status}`)).toEqual(["done:200", "start:200", "done:200"]);
  expect(sb.relay.sessions.get("recent")).toMatchObject({ ended: false });
});
