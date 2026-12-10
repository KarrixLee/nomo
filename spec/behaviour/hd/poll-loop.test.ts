// HD: poll loop and give-up rules — how a granted hold reads the worker's decision record and when it lets go.
import { expect } from "bun:test";
import { spec, type RelayRequest, type Sandbox } from "../../harness";

const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});
const ALLOW_LINE = '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n';

/** The session row the hook's own needsAttention left (op update, prio 1): the one a hold's exit settles. */
const attentionRecord = (sb: Sandbox, id = "s1") => sb.record(id, { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 10 * 60_000 });

const requestIdOf = (r: RelayRequest) => r.path.split("/").pop()!;
const pollsOf = (sb: Sandbox, requestId: string) => sb.relay.find(`GET /v1/cc/decision/${requestId}`);
const trace = (sb: Sandbox, event: string) => sb.trace(event, "permission-trace.log");

spec("BS-HD-30", "a superseded or expired record ends the hold silently and re-stamps the plain attention frame", async (sb) => {
  for (const status of ["superseded", "expired"]) {
    attentionRecord(sb);
    sb.relay.on("GET /v1/cc/decision/:id", { json: { status } });
    const before = Date.now();
    const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100" } });
    const post = sb.relay.find("POST /v1/cc/decision").at(-1)!.json;

    expect(r.exitCode).toBe(0);
    expect(r.stdout).toBe("");
    expect(pollsOf(sb, post.requestId)).toHaveLength(1);
    expect(trace(sb, "exit").at(-1)).toMatchObject({ reason: status });
    const record = sb.file("sessions/s1.json").json();
    expect(record.blob).toBe(post.fallbackBlob);
    expect(record.ts).toBeGreaterThanOrEqual(before);
    expect(record).not.toHaveProperty("attentionStalledAt");
  }
});

spec("BS-HD-31", "two consecutive 401/403/404/410 polls give up at once; anything in between resets the count", async (sb) => {
  sb.relay.on("GET /v1/cc/decision/:id", { status: 403, json: { error: "forbidden" } });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100" } });
  expect(r.stdout).toBe("");
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(2);
  expect(trace(sb, "giveup")).toEqual([expect.objectContaining({ reason: "definitive", status: 403, strikes: 2 })]);

  let n = 0;
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => {
    n += 1;
    if (n === 1 || n === 3) return { status: 403, json: { error: "forbidden" } };
    if (n === 2) return { json: { status: "pending" } };
    return { json: { status: "answered", answerBlob: await sb.phone.answer({ requestId: requestIdOf(g), decision: "allow" }) } };
  });
  const later = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100" } });
  expect(later.stdout).toBe(ALLOW_LINE);
  expect(n).toBe(4);
});

spec("BS-HD-32", "100 unusable polls in a row: fail open and mark the row reconnecting", { timeoutMs: 90_000 }, async (sb) => {
  attentionRecord(sb);
  sb.relay.on("GET /v1/cc/decision/:id", { status: 503, json: { error: "unavailable" } });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "50" }, timeoutMs: 80_000 });
  const post = sb.relay.find("POST /v1/cc/decision")[0]!.json;

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(pollsOf(sb, post.requestId)).toHaveLength(100);
  expect(trace(sb, "giveup")).toEqual([expect.objectContaining({ misses: 100, stalled: true })]);
  const record = sb.file("sessions/s1.json").json();
  expect(record.attentionStalledAt).toEqual(expect.any(Number));
  const blob = await sb.phone.open(record.blob);
  expect(blob).toMatchObject({ status: "needsAttention", reconnecting: Math.floor(record.attentionStalledAt / 1000) });
  expect(sb.ls("sessions")).toEqual(["s1.json"]); // the hold marker is retired
});

spec("BS-HD-33", "each poll's budget is measured (4 s first contact, 2 s floor, 3× the median, 8 s cap) and polls are spaced by the interval plus jitter", { timeoutMs: 60_000 }, async (sb) => {
  const interval = 600; // NOMO_HOLD_POLL_MS=600: the 3 s poll is 600 ms and its 500 ms jitter at most 100 ms
  const jitterMax = 500 * (interval / 3000);
  // Per session, the n-th poll's scripted answer (undefined = the worker's normal answer).
  const script: Record<string, (n: number) => { delayMs?: number; hang?: boolean } | undefined> = {
    slow: (n) => (n === 1 ? { delayMs: 3_300 } : n === 2 ? { hang: true } : undefined), // a tunnel that answers in 3.3 s
    fast: (n) => (n === 1 || n === 3 ? { hang: true } : undefined),                       // a healthy worker, two lost polls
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
  const env = { NOMO_HOLD_POLL_MS: String(interval) };
  const holds = ["slow", "fast"].map((session) => sb.start("cc-permission", { stdin: bashInput(sb, { session_id: session }), env, timeoutMs: 50_000 }));
  const posts = await Promise.all(["slow", "fast"].map(async (session) =>
    sb.waitFor(() => sb.relay.find("POST /v1/cc/decision").find((p) => p.json.sessionId === session), { what: `the ${session} POST` })));
  const [slow, fast] = posts.map((p) => p.json.requestId as string);
  await sb.waitFor(() => pollsOf(sb, slow!).length >= 3 && pollsOf(sb, fast!).length >= 4 || null, { what: "both holds to poll past their lost polls", timeoutMs: 40_000 });
  for (const id of [slow!, fast!]) sb.relay.answer(id, await sb.phone.answer({ requestId: id, decision: "allow" }));
  for (const h of holds) expect((await h.done).stdout).toBe(ALLOW_LINE);

  const pidOf = (session: string) => trace(sb, "start").find((t) => t.session_id === session)!.pid;
  // How long each poll ran, on the hold's own clock: its poll-begin line is written before the GET goes out and
  // its poll-end line after the answer or the budget's abort. The relay's `at` is read when its handler runs,
  // after the GET's budget already started, so a late wake-up there shrank a lost poll's measured budget
  // (NOM-366).
  const ran = (pid: number) => {
    const begins = trace(sb, "poll-begin").filter((t) => t.pid === pid);
    return trace(sb, "poll-end").filter((t) => t.pid === pid).map((end, k) => ({ outcome: end.outcome, ms: end.ts - begins[k]!.ts }));
  };
  const [s1, s2] = ran(pidOf("slow"));
  expect(s1!.outcome).toBe("ok");                 // 3.3 s fits the 4 s first-contact budget
  expect(s2!.outcome).toBe("error");
  expect(s2!.ms).toBeGreaterThanOrEqual(7_800);   // 3 × 3.3 s = 9.9 s, capped at 8 s
  expect(s2!.ms).toBeLessThan(9_500);
  const [f1, , f3] = ran(pidOf("fast"));
  expect([f1!.outcome, f3!.outcome]).toEqual(["error", "error"]);
  expect(f1!.ms).toBeGreaterThanOrEqual(3_800);   // first contact: 4 s
  expect(f1!.ms).toBeLessThan(5_500);
  expect(f3!.ms).toBeGreaterThanOrEqual(1_800);   // healthy round trips: the 2 s floor
  expect(f3!.ms).toBeLessThan(3_500);
  // The pause between one poll's end and the next poll: the interval plus at most the jitter (+ slack for a busy
  // machine). Both bounds on the hold's own clock: its poll-end line is written before the pause starts and its
  // next poll-begin right after it ends, just before that GET goes out. The relay's times saw its own late
  // wake-ups too: an arrival read late stretched a gap, an abort read late shrank one (NOM-351).
  const ownGaps = (pid: number, polls: number) => {
    const ends = trace(sb, "poll-end").filter((t) => t.pid === pid);
    const begins = trace(sb, "poll-begin").filter((t) => t.pid === pid);
    return Array.from({ length: polls - 1 }, (_, k) => begins[k + 1]!.ts - ends[k]!.ts);
  };
  const gaps = [...ownGaps(pidOf("slow"), 3), ...ownGaps(pidOf("fast"), 4)];
  expect(gaps).toHaveLength(5);
  for (const gap of gaps) {
    expect(gap).toBeGreaterThanOrEqual(interval - 10);
    expect(gap).toBeLessThan(interval + jitterMax + 400);
  }
  // The budgets the hold says it used, in order.
  const budgets = (pid: number) => trace(sb, "poll-begin").filter((t) => t.pid === pid).map((t) => t.budgetMs);
  expect(budgets(pidOf("slow")).slice(0, 3)).toEqual([4_000, 8_000, 8_000]);
  expect(budgets(pidOf("fast")).slice(0, 4)).toEqual([4_000, 2_000, 2_000, 2_000]);
});
