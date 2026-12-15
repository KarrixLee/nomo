// NEW (NOM-287): after the decision POST times out, the did-it-land probe that gets no response at all is asked
// once more, so a slow link (a VPN/TUN proxy that times out the first GET too) still reaches the phone. The POST
// is never re-sent. A definite answer on the first probe stays final (BS-HD-19: 404, BS-HD-76: expired).
// HTTP timeouts are real (no seam scales them): each case costs the 6 s POST plus one 4 s probe.
import { expect } from "bun:test";
import { type RelayRequest, type Sandbox, spec } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const ALLOW_LINE = '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n';
const bashInput = (sb: Sandbox) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
});
const trace = (sb: Sandbox, event?: string) => sb.trace(event, "permission-trace.log");
const requestIdOf = (r: RelayRequest) => r.path.split("/").pop()!;

spec("BS-NEW-2871", "a POST and its first probe both time out, the second probe finds the card pending: the hold holds and the answer flows", { timeoutMs: 40_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/decision", { hang: true });
  let gets = 0;
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => {
    gets += 1;
    if (gets === 1) return { hang: true }; // the slow link times the first probe out
    if (gets === 2) return { json: { status: "pending" } }; // it had landed
    return { json: { status: "answered", answerBlob: await sb.phone.answer({ requestId: requestIdOf(g), decision: "allow" }) } };
  });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST, timeoutMs: 30_000 });

  expect([r.exitCode, r.stdout]).toEqual([0, ALLOW_LINE]);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1); // never re-sent
  const gotten = sb.relay.find("GET /v1/cc/decision/:id");
  expect(gotten.length).toBeGreaterThanOrEqual(3);
  expect(gotten[0]!.abortedAt).toEqual(expect.any(Number));
  const probes = trace(sb, "poll-begin").filter((t) => t.seq === 0);
  expect(probes.map((t) => t.budgetMs)).toEqual([4_000, 4_000]);
  expect(trace(sb, "post-timeout-landed")).toEqual([expect.objectContaining({ status: "pending" })]);
  expect(trace(sb, "exit").at(-1)).toMatchObject({ reason: "answered" });
});

spec("BS-NEW-2872", "a POST times out and both probes get no response (a drop, then a timeout): the row is marked reconnecting, as with one", { timeoutMs: 40_000 }, async (sb) => {
  sb.record("s1", { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 10 * 60_000 });
  sb.relay.on("POST /v1/cc/decision", { hang: true });
  let gets = 0;
  sb.relay.on("GET /v1/cc/decision/:id", () => (++gets === 1 ? { drop: true } : { hang: true }));
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST, timeoutMs: 30_000 });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1);
  const gotten = sb.relay.find("GET /v1/cc/decision/:id");
  expect(gotten.map((g) => g.dropped === true)).toEqual([true, false]);
  // The timed-out probe is the last request before exit, so the relay can see its socket close just after the run
  // returns: wait for it rather than read it.
  await sb.waitFor(() => gotten[1]!.abortedAt !== undefined || null, { what: "the relay to see the second probe given up" });
  expect(trace(sb, "poll-begin").map((t) => t.seq)).toEqual([0, 0]);
  expect(trace(sb, "exit").at(-1)).toMatchObject({ reason: "post-error", stalled: true });
  expect(sb.file("sessions/s1.json").json().attentionStalledAt).toEqual(expect.any(Number));
});
