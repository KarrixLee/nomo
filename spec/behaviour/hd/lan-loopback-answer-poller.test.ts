// HD: LAN loopback answer poller — while it holds, the hook also asks the helper's LAN listener (lan.json)
// for a phone answer delivered over the local network. The listener here is a stand-in on 127.0.0.1 that
// speaks the sealed answer-poll protocol with the harness's own crypto.
import { expect } from "bun:test";
import { crypto, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const ALLOW_LINE = '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n';
const bashInput = (sb: Sandbox) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
});

interface AnswerPoll { contentType: string | null; request: Record<string, any> | null }
type Answer = (request: Record<string, any>) => Promise<{ status?: string; answerBlob?: string; reqNonce?: string } | null>;

/** A stand-in LAN listener: records each answer-poll (opened) and replies as `answer` says (null = HTTP 500). */
async function lanListener(sb: Sandbox, answer: Answer) {
  const key = await crypto.lanKey(crypto.fromHex(TEST_PAIRING.e2eKeyHex), TEST_PAIRING.pairingId);
  const polls: AnswerPoll[] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1", port: 0,
    fetch: async (req) => {
      const body = (await req.json().catch(() => ({}))) as { p?: string };
      const request = body.p ? JSON.parse(await crypto.openText(key, body.p)) : null;
      polls.push({ contentType: req.headers.get("content-type"), request });
      const reply = request && await answer(request);
      if (!reply) return Response.json({}, { status: 500 });
      const { reqNonce = request.nonce, ...payload } = reply;
      return Response.json({ p: await crypto.seal(key, { v: 1, reqNonce, ts: Date.now(), payload }) });
    },
  });
  sb.write("lan.json", { port: server.port, lid: "lan-test", createdAt: Date.now() });
  return { polls, stop: () => server.stop(true) };
}

/** The sealed phone answer for the request a LAN poll asked about. */
const phoneAnswer = (sb: Sandbox, request: Record<string, any>, decision: string) => sb.phone.answer({ requestId: request.payload.requestId, decision });

spec("BS-HD-35", "a LAN-delivered answer is printed before the next worker poll; a reply to another nonce is not an answer", async (sb) => {
  const lan = await lanListener(sb, async (req) => ({ status: "answered", answerBlob: await phoneAnswer(sb, req, "allow") }));
  try {
    const t0 = Date.now();
    const r = await sb.run("cc-permission", { stdin: bashInput(sb) }); // production cadence: worker polls 3 s apart
    const post = sb.relay.find("POST /v1/cc/decision")[0]!.json;

    expect(r.stdout).toBe(ALLOW_LINE);
    expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(1);
    expect(lan.polls[0]!.contentType).toBe("application/json");
    const request = lan.polls[0]!.request!;
    expect(Object.keys(request)).toEqual(["v", "op", "ts", "nonce", "payload"]);
    expect(request).toMatchObject({ v: 1, op: "answer-poll", payload: { requestId: post.requestId } });
    expect(request.nonce).toMatch(/^[A-Za-z0-9_-]{22}$/); // 16 random bytes, base64url without padding
    expect(request.ts).toBeGreaterThanOrEqual(t0);
  } finally {
    lan.stop();
  }

  // A sealed answer echoing someone else's nonce is a replay: the hook keeps waiting for the worker.
  const replay = await lanListener(sb, async (req) => ({ status: "answered", answerBlob: await phoneAnswer(sb, req, "deny"), reqNonce: "not-your-nonce" }));
  try {
    const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "1000" } });
    const post = await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
    await sb.waitFor(() => replay.polls.length >= 2 || null, { what: "the hook to read the replayed reply" });
    sb.relay.answer(post.json.requestId, await sb.phone.answer({ requestId: post.json.requestId, decision: "allow" }));
    expect((await hold.done).stdout).toBe(ALLOW_LINE);
  } finally {
    replay.stop();
  }
});

spec("BS-HD-36", "a dead LAN listener costs at most 5 attempts and one trace line, and the worker poll carries on", async (sb) => {
  const FAST = { NOMO_HOLD_POLL_MS: "100" };
  // A listener that answers every poll with an error: exactly five attempts, then the hook stops trying.
  const broken = await lanListener(sb, async () => null);
  try {
    const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
    const post = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
    const gaveUp = await sb.waitFor(() => sb.trace("lan-poll", "permission-trace.log")[0], { what: "the LAN give-up" });
    const pollsAtGiveUp = sb.relay.find("GET /v1/cc/decision/:id").length;
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: pollsAtGiveUp + 3 }); // the worker poll keeps going
    sb.relay.answer(post.requestId, await sb.phone.answer({ requestId: post.requestId, decision: "allow" }));
    expect((await hold.done).stdout).toBe(ALLOW_LINE);
    expect(gaveUp).toMatchObject({ event: "lan-poll", result: "give-up" });
    expect(broken.polls).toHaveLength(5);
  } finally {
    broken.stop();
  }

  // lan.json naming a port nobody listens on: refused, silently, with the same single trace line.
  const closed = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() });
  sb.write("lan.json", { port: closed.port, lid: "lan-test", createdAt: Date.now() });
  closed.stop(true);
  sb.write("permission-trace.log", "");
  const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  const post = (await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })).json;
  await sb.waitFor(() => sb.trace("lan-poll", "permission-trace.log")[0], { what: "the LAN give-up on a closed port" });
  const pollsAtGiveUp = sb.relay.find(`GET /v1/cc/decision/${post.requestId}`).length;
  await sb.waitFor(() => sb.relay.find(`GET /v1/cc/decision/${post.requestId}`).length >= pollsAtGiveUp + 3 || null, { what: "worker polls after the give-up" });
  sb.relay.answer(post.requestId, await sb.phone.answer({ requestId: post.requestId, decision: "allow" }));
  expect((await hold.done).stdout).toBe(ALLOW_LINE);
  expect(sb.trace("lan-poll", "permission-trace.log")).toEqual([expect.objectContaining({ result: "give-up" })]);
  expect(sb.trace("giveup", "permission-trace.log")).toEqual([]); // LAN failures are never worker strikes
});

spec("BS-HD-37", "a terminal worker status does not throw away an answer already waiting on the LAN", async (sb) => {
  let answeredOnLan = false;
  const lan = await lanListener(sb, async (req) => (answeredOnLan ? { status: "answered", answerBlob: await phoneAnswer(sb, req, "allow") } : { status: "pending" }));
  // The LAN answer's own resolve echo is what makes the worker say `superseded`: model exactly that.
  let gets = 0;
  sb.relay.on("GET /v1/cc/decision/:id", () => {
    gets += 1;
    if (gets === 1) return { json: { status: "pending" } };
    answeredOnLan = true;
    return { json: { status: "superseded" } };
  });
  try {
    const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100" } });
    expect(r.stdout).toBe(ALLOW_LINE);
    expect(gets).toBe(2);
    expect(sb.trace("superseded", "permission-trace.log")).toEqual([]);
  } finally {
    lan.stop();
  }
});

spec("BS-HD-420", "with a proxy in the agent's shell, the LAN answer-poll still goes straight to the listener", async (sb) => {
  // A proxy that only counts who dials it, then hangs up. Never used for this machine, in any spelling.
  let dialled = 0;
  const proxy = Bun.listen({ hostname: "127.0.0.1", port: 0, socket: { open(s) { dialled += 1; s.end(); }, data() {} } });
  const lan = await lanListener(sb, async (req) => ({ status: "answered", answerBlob: await phoneAnswer(sb, req, "allow") }));
  try {
    for (const env of [
      { http_proxy: `http://127.0.0.1:${proxy.port}` },
      { HTTP_PROXY: `http://127.0.0.1:${proxy.port}` },
      { ALL_PROXY: `socks5://127.0.0.1:${proxy.port}` },
    ]) {
      const polls = lan.polls.length;
      const r = await sb.run("cc-permission", { stdin: bashInput(sb), env });
      expect(r.stdout).toBe(ALLOW_LINE);
      expect(lan.polls.length).toBeGreaterThan(polls);
    }
    expect(sb.trace("lan-poll", "permission-trace.log")).toEqual([]);
    expect(dialled).toBe(0);
  } finally {
    lan.stop();
    proxy.stop(true);
  }
});
