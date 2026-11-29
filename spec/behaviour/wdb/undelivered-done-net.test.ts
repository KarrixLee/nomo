// WDB: Undelivered-done net — a done the hook wrote but never got to the relay (`donePending`) is re-posted,
// with a grace for the hook's own send, a bounded retry, and a stand-down while the courier owns the session.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
// Discovery scans the whole machine; a concurrently running sandbox's fake Codex TUI can surface here.
const events = (sb: Sandbox) => sb.relay.events().filter((e) => !String(e.sessionId).startsWith("codex-pid-"));
const debt = (ts: number) => ({ lastEvent: "done", op: "done", sentDone: true, donePending: true, ts, title: "T" });

spec("BS-WDB-08", "a done debt is re-posted once with its at frozen at the Stop; a debt younger than 4 s waits for the hook", async (sb) => {
  const ts = Date.now() - 10_000;
  sb.record("s1", debt(ts));
  await sb.helper.sweepOnce({ env: quiet });

  const [post, ...more] = events(sb);
  expect(more).toEqual([]);
  expect(post).toMatchObject({ sessionId: "s1", op: "done", prio: 0 });
  expect(await sb.phone.open(post.blob)).toMatchObject({ status: "done", title: "T", at: Math.floor(ts / 1000) });
  expect(Object.keys(sb.file("sessions/s1.json").json())).not.toContain("donePending");

  // A 2-s-old debt: the hook's own POST may still be in flight, so nothing goes out before it is 4 s old.
  const young = Date.now() - 2_000;
  sb.record("s2", debt(young));
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "200" } });
  const repost = await sb.waitFor(() => sb.relay.find("POST /v1/cc/event").find((r) => r.json.sessionId === "s2"), { what: "s2's done" });
  expect(repost.at - young).toBeGreaterThanOrEqual(4_000);
  await Bun.sleep(600);
  expect(events(sb).filter((e) => e.sessionId === "s2")).toHaveLength(1);
});

spec("BS-WDB-09", "a failing re-post is retried 5 times, then the debt is dropped and the cap traced", async (sb) => {
  sb.record("s1", debt(Date.now() - 10_000));
  sb.relay.on("POST /v1/cc/event", { status: 503 });
  for (let n = 1; n <= 5; n++) {
    await sb.helper.sweepOnce({ env: quiet });
    expect(events(sb)).toHaveLength(n);
    if (n < 5) expect(sb.file("sessions/s1.json").json()).toMatchObject({ donePending: true, doneAttempts: n });
  }
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });

  expect(events(sb)).toHaveLength(5);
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
