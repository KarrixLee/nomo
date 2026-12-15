// HD: decision POST, first contact, re-ask — how the hook gets (or fails to get) the worker to hold.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});

/** The session row a hook's needsAttention event leaves behind (op update, prio 1) — what a settle may touch. */
const attentionRecord = (sb: Sandbox, id = "s1") => sb.record(id, { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 10 * 60_000 });

const trace = (sb: Sandbox, event?: string) => sb.trace(event, "permission-trace.log");

spec("BS-HD-16", "an established session the worker declines exits at once: one POST, the reason traced", async (sb) => {
  sb.relay.holds = false; // the worker answers {hold:false, reason:"toggle-off"}
  sb.record("s1", { ts: Date.now() - 10 * 60_000 });
  // Production cadence: a re-ask would cost a 4 s wait, so a run well under that proves there was none.
  const r = await sb.run("cc-permission", { stdin: bashInput(sb) });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(r.ms).toBeLessThan(3_500);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1);
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(0);
  expect(trace(sb, "hold")).toEqual([expect.objectContaining({ hold: false, reason: "toggle-off" })]);
  expect(sb.file("sessions/s1.json").json()).not.toHaveProperty("attentionStalledAt");
});

spec("BS-HD-17", "a fresh session's hold:false is re-asked once, after the re-ask delay, with a strictly newer ts", async (sb) => {
  const scale = 600 / 3000; // NOMO_HOLD_POLL_MS=600 → the 4 s re-ask delay is 800 ms
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "stale-session" } }, () => undefined);
  const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "600" } });

  const [first, second] = [await sb.relay.waitFor("POST /v1/cc/decision"), await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })];
  await sb.relay.waitFor("GET /v1/cc/decision/:id"); // the re-ask was held: polling begins
  sb.relay.answer(second.json.requestId, await sb.phone.answer({ requestId: second.json.requestId, decision: "allow" }));
  const r = await hold.done;

  expect(second.at - first.at).toBeGreaterThanOrEqual(4_000 * scale - 20);
  expect(second.json.requestId).toBe(first.json.requestId);
  expect(second.json.blob).toBe(first.json.blob);
  expect(second.json.fallbackBlob).toBe(first.json.fallbackBlob);
  expect(second.json.ts).toBeGreaterThan(first.json.ts);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(2);
  expect(r.stdout).toContain('"behavior":"allow"');
});

spec("BS-HD-18", "an unreachable worker: two fast POST attempts, one probe, then the row is marked reconnecting", async (sb) => {
  const pause = 1_000 * (300 / 3000); // NOMO_HOLD_POLL_MS=300 → the 1 s retry pause is 100 ms
  attentionRecord(sb);
  await sb.relay.stop(); // connection refused from now on
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "300" } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  const posted = trace(sb, "posted");
  expect(posted.map((p) => [p.round, p.attempt, p.status])).toEqual([[1, 1, 0], [1, 2, 0]]);
  expect(posted[1]!.ts - posted[0]!.ts).toBeGreaterThanOrEqual(pause - 5);
  expect(trace(sb, "poll-begin").map((p) => p.seq)).toEqual([0]); // the did-it-land probe, once
  expect(trace(sb, "exit").at(-1)).toMatchObject({ reason: "post-error", stalled: true });

  const record = sb.file("sessions/s1.json").json();
  expect(record.attentionStalledAt).toEqual(expect.any(Number));
  expect(record.ts).toBe(record.attentionStalledAt);
  const blob = await sb.phone.open(record.blob);
  expect(blob.status).toBe("needsAttention");
  expect(blob.reconnecting).toBe(Math.floor(record.attentionStalledAt / 1000));
  expect(Object.keys(blob).at(-1)).toBe("reconnecting");
  for (const k of ["permissionSummary", "permissionRequestId"]) expect(blob).not.toHaveProperty(k);
});

spec("BS-HD-19", "a POST that never answers is abandoned at 6 s, then one probe decides: pending holds, 404 lets go", { timeoutMs: 40_000 }, async (sb) => {
  attentionRecord(sb, "s1");
  attentionRecord(sb, "c1");
  const rollout = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1" } },
    { type: "turn_context", payload: { turn_id: "t1", approval_policy: "untrusted" } },
  ]);
  const sessionOf = (requestId: string) => sb.relay.find("POST /v1/cc/decision").find((p) => p.json?.requestId === requestId)?.json.sessionId;
  sb.relay.on("POST /v1/cc/decision", { hang: true });
  // The worker DID store the Claude hold (the probe says pending); the Codex one never landed (404).
  sb.relay.on("GET /v1/cc/decision/:id", (r) => {
    const id = r.path.split("/").pop()!;
    return sessionOf(id) === "s1" && !sb.relay.decisions.has(id) ? { json: { status: "pending" } } : undefined;
  });
  const env = { NOMO_HOLD_POLL_MS: "100" };
  const claude = sb.start("cc-permission", { stdin: bashInput(sb), env, timeoutMs: 30_000 });
  const codex = sb.start("codex-permission", { stdin: bashInput(sb, { session_id: "c1", turn_id: "t1", transcript_path: rollout }), env, timeoutMs: 30_000 });

  await sb.waitFor(() => sb.relay.find("GET /v1/cc/decision/:id").filter((g) => sessionOf(g.path.split("/").pop()!) === "s1").length >= 2 || null, { what: "the Claude hold to poll past its probe", timeoutMs: 15_000 });
  const claudePost = sb.relay.find("POST /v1/cc/decision").find((p) => p.json.sessionId === "s1")!;
  sb.relay.answer(claudePost.json.requestId, await sb.phone.answer({ requestId: claudePost.json.requestId, decision: "allow" }));
  const [c, x] = await Promise.all([claude.done, codex.done]);

  for (const sid of ["s1", "c1"]) {
    const posts = sb.relay.find("POST /v1/cc/decision").filter((p) => p.json.sessionId === sid);
    expect({ sid, posts: posts.length }).toEqual({ sid, posts: 1 }); // a timeout on a blocking agent is never retried
    // From the card's own `ts`, stamped before the POST went out: the relay's `at` is read once the body has
    // arrived, after the 6 s timeout already started, so a late read shrank the gap (NOM-366).
    const waited = posts[0]!.abortedAt! - posts[0]!.json.ts;
    expect(waited).toBeGreaterThanOrEqual(5_900);
    expect(waited).toBeLessThan(8_000);
    const gets = sb.relay.find("GET /v1/cc/decision/:id").filter((g) => g.path.endsWith(posts[0]!.json.requestId));
    expect(gets[0]!.at - posts[0]!.abortedAt!).toBeLessThan(4_000);
  }
  expect(c.stdout).toBe('{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n');
  expect(x.stdout).toBe("");
  const codexPost = sb.relay.find("POST /v1/cc/decision").find((p) => p.json.sessionId === "c1")!;
  expect(sb.relay.find(`GET /v1/cc/decision/${codexPost.json.requestId}`)).toHaveLength(1);
  // The worker spoke (404): nothing was held, so the Codex row is not marked reconnecting.
  expect(sb.file("sessions/c1.json").json()).not.toHaveProperty("attentionStalledAt");
});

spec("BS-HD-20", "an HTTP error on the POST is an answer: one POST, no retry, no probe", async (sb) => {
  sb.relay.on("POST /v1/cc/decision", { status: 500, json: { error: "boom" } });
  sb.record("s1", { ts: Date.now() - 10 * 60_000 }); // established: no fresh-session re-ask round either
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100" } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1);
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(0);
});
