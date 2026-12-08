// TR: LAN listener — ops and the answer store (checklist TR-77…TR-86).
import { expect } from "bun:test";
import { networkInterfaces } from "node:os";
import { crypto, spec, type Sandbox } from "../../harness";

const SCALE = 0.01; // NOMO_TIME_SCALE: the 5 s answer echo becomes 50 ms, the 120 s answer TTL 1.2 s
const lanOnly = { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100", NOMO_TIME_SCALE: String(SCALE) };

async function startLan(sb: Sandbox): Promise<void> {
  await sb.helper.start({ env: lanOnly });
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping")).status === 200, { what: "the LAN listener" });
}

/** Traced reject reasons from the first served request on (readiness pings may be refused as `unpaired`). */
function rejects(sb: Sandbox): string[] {
  const lines = sb.trace("lan");
  return lines.slice(Math.max(0, lines.findIndex((l) => l.result === "ok"))).filter((l) => l.result === "reject").map((l) => l.why);
}

spec("BS-TR-36", "a LAN command is acked at once and executed; its worker twin is a replay; the blob cap is 20 480", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.record("s1", { lastEvent: "working", op: "update" });
  await startLan(sb);
  const blob = await sb.phone.command({ kind: "interrupt-session", sessionId: "s1" });

  const sent = await sb.phone.lan("command", { blob });
  expect(sent.status).toBe(200);
  expect(sent.reply?.payload).toEqual({ ok: true });
  const done = await sb.waitFor(() => sb.trace("focus-terminal").find((l) => l.id === `lan:${sent.nonce}`), { what: "the LAN command's trace line" });
  expect(done).toMatchObject({ kind: "interrupt-session", result: "interrupt-flagged" });
  expect(sb.file("sessions/s1.interrupt").exists).toBe(true);

  // The same sealed command down the worker leg: the inner nonce was already used.
  sb.relay.queueCommand(blob, "c1");
  sb.record("trigger", { pid: await sb.deadPid() }); // its end POST carries the command back
  expect(await sb.waitFor(() => sb.trace("focus-terminal").find((l) => l.id === "c1"), { what: "the worker copy's trace line" }))
    .toMatchObject({ result: "replay" });

  expect((await sb.phone.lan("command", { blob: "A".repeat(20_481) })).status).toBe(400);
  expect((await sb.phone.lan("command", {})).status).toBe(400);
  expect((await sb.phone.lan("command", { blob: "A".repeat(20_480) })).reply?.payload).toEqual({ ok: true });
  expect(rejects(sb)).toEqual(["command-payload", "command-payload"]);
});

/** The first non-internal IPv4 of this machine (the listener binds 0.0.0.0, so it answers there too). */
const lanIPv4 = () => Object.values(networkInterfaces()).flat().find((i) => i && !i.internal && i.family === "IPv4" && !i.address.startsWith("169.254."))?.address;

/** A sealed request to the listener at `host` — the fake phone always uses 127.0.0.1. */
async function lanAt(sb: Sandbox, host: string, op: string, payload: Record<string, unknown>): Promise<Record<string, unknown> | null> {
  const k = await crypto.lanKey(sb.phone.key, sb.phone.pairingId);
  const nonce = crypto.b64url(crypto.randomBytes(16));
  const res = await fetch(`http://${host}:${sb.file("lan.json").json().port}/v1/lan`, {
    method: "POST", body: JSON.stringify({ p: await crypto.seal(k, { v: 1, op, ts: Date.now(), nonce, payload }) }),
  });
  const body = (await res.json()) as { p?: string };
  return body.p ? JSON.parse(await crypto.openText(k, body.p)).payload : null;
}

spec("BS-TR-37", "answer: first writer wins, loopback-only answer-poll (Windows: the LAN address is refused), one delayed decision/resolve echo", { entries: ["cc-watchdog"] }, async (sb) => {
  await startLan(sb);
  const first = await sb.phone.answer({ requestId: "r1", decision: "allow" });
  const second = await sb.phone.answer({ requestId: "r1", decision: "deny" });

  expect((await sb.phone.lan("answer-poll", { requestId: "r1" })).reply?.payload).toEqual({ status: "pending" });
  const t0 = Date.now();
  expect((await sb.phone.lan("answer", { requestId: "r1", answerBlob: first })).reply?.payload).toEqual({ ok: true });
  expect((await sb.phone.lan("answer", { requestId: "r1", answerBlob: second })).reply?.payload).toEqual({ ok: true });
  expect((await sb.phone.lan("answer-poll", { requestId: "r1" })).reply?.payload).toEqual({ status: "answered", answerBlob: first });

  // The worker echo: blob-free, PC-authenticated, after the (scaled) 5 s head start, once per stored answer.
  const echo = await sb.relay.waitFor("POST /v1/cc/decision/resolve", { answered: true });
  expect(echo.json).toEqual({ requestId: "r1" });
  expect(echo.at - t0).toBeGreaterThanOrEqual(5000 * SCALE);
  await Bun.sleep(5000 * SCALE * 10);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
  expect(echo.status).toBe(404); // the fake worker never saw r1 — and that is never a gone strike
  expect(sb.file("gone-strikes").exists).toBe(false);
  expect(sb.file("config.json").exists).toBe(true);

  // Gates: the requestId charset, the 3072-char blob cap.
  expect((await sb.phone.lan("answer", { requestId: "a/b", answerBlob: first })).status).toBe(400);
  expect((await sb.phone.lan("answer", { requestId: "r2", answerBlob: "A".repeat(3073) })).status).toBe(400);
  expect((await sb.phone.lan("answer", { requestId: "r3", answerBlob: "A".repeat(3072) })).status).toBe(200);
  expect((await sb.phone.lan("answer-poll", { requestId: "a/b" })).status).toBe(400);
  expect(rejects(sb)).toEqual(["answer-request-id", "answer-blob", "answer-poll-request-id"]);

  const ip = lanIPv4();
  expect(ip).toBeDefined(); // the case needs one non-internal IPv4 interface on this machine
  if (process.platform === "win32") {
    // Windows binds the listener to loopback only (NOM-347: no firewall prompt for a LAN no phone uses
    // yet), so the LAN address refuses the connect. The Windows LAN slice (P-NOM-10) lifts this branch.
    const err = await lanAt(sb, ip!, "ping", {}).then(() => null, (e: { code?: string; message?: string }) => `${e.code} ${e.message}`);
    expect(err).toMatch(/ConnectionRefused|ECONNREFUSED/);
  } else {
    // Off loopback, answer-poll does not exist: the same sealed bad-op as any unknown op.
    expect(await lanAt(sb, ip!, "answer-poll", { requestId: "r1" })).toEqual({ ok: false, err: "bad-op" });
    expect(await lanAt(sb, ip!, "ping", {})).toEqual({ ok: true });
  }

  // The stored answer lives 120 s (scaled), then answer-poll reads pending again.
  await Bun.sleep(Math.max(0, t0 + 120_000 * SCALE + 300 - Date.now()));
  expect((await sb.phone.lan("answer-poll", { requestId: "r1" })).reply?.payload).toEqual({ status: "pending" });
});

spec("BS-TR-41", "read serves planFull / permissionDetailFull fresh from disk; every miss is not-found", { entries: ["cc-watchdog"] }, async (sb) => {
  const plan = "# Plan\n\nstep ".repeat(500);
  // A permission copy is served only with the hold it belongs to (NOM-239, BS-TR-72), so this one names it.
  sb.record("s1", { planFull: plan, permissionDetailFull: "rm -rf build\n…[truncated]", permissionFullRequestId: "req-1" });
  sb.record("other", { planFull: plan, pairingId: "ffffffffffffffffffffffffffffffff" });
  sb.record("bare", {});
  sb.record("old", { planFull: plan, ts: Date.now() - 25 * 3_600_000 });
  // The re-pair reseal net (NOM-174) moves a row of another pairing under this one once the worker takes
  // its reseal; a worker that refuses it leaves "other" in its own pairing, however fast the sweep runs.
  sb.relay.on("POST /v1/cc/event", (r) => (r.json?.sessionId === "other" ? { status: 503, json: { error: "busy" } } : undefined));
  await startLan(sb);

  const read = async (what: string, sessionId: string) => (await sb.phone.lan("read", { what, sessionId })).reply?.payload;
  expect(await read("plan", "s1")).toEqual({ ok: true, content: plan, complete: true });
  expect(await read("permission-detail", "s1")).toEqual({ ok: true, content: "rm -rf build\n…[truncated]", complete: false, requestId: "req-1" });
  for (const [what, id] of [["plan", "other"], ["plan", "bare"], ["permission-detail", "bare"], ["plan", "nope"], ["plan", "old"]]) {
    expect({ id, reply: await read(what!, id!) }).toEqual({ id, reply: { ok: false, err: "not-found" } });
  }
  // A fresh disk read every time: a field written now is served now.
  sb.record("bare", { planFull: "late plan" });
  expect(await read("plan", "bare")).toEqual({ ok: true, content: "late plan", complete: true });

  // The payload gate (also the path-traversal gate): 400, not not-found.
  expect((await sb.phone.lan("read", { what: "plan", sessionId: "../x" })).status).toBe(400);
  expect((await sb.phone.lan("read", { what: "transcript", sessionId: "s1" })).status).toBe(400);
  expect((await sb.phone.lan("read", { what: "plan" })).status).toBe(400);
  expect(rejects(sb)).toEqual(["read-payload", "read-payload", "read-payload"]);
});

spec("BS-TR-72", "read of a permission copy names its hold; a copy with no hold on record is never served", { entries: ["cc-watchdog"] }, async (sb) => {
  const questions = JSON.stringify([{ q: `Which? ${"x".repeat(400)}`, h: "Pick", o: ["A", "B"], d: ["", ""] }]);
  const plan = "# Plan\n\nstep ".repeat(500);
  sb.record("held", { planFull: plan, permissionQuestionsFull: questions, permissionDetailFull: "rm -rf build", permissionFullRequestId: "req-1" });
  sb.record("unbound", { planFull: plan, permissionQuestionsFull: questions, permissionDetailFull: "rm -rf build" });
  await startLan(sb);

  const read = async (what: string, sessionId: string) => (await sb.phone.lan("read", { what, sessionId })).reply?.payload;
  expect(await read("permission-questions", "held")).toEqual({ ok: true, content: questions, complete: true, requestId: "req-1" });
  expect(await read("permission-detail", "held")).toEqual({ ok: true, content: "rm -rf build", complete: true, requestId: "req-1" });
  expect(await read("plan", "held")).toEqual({ ok: true, content: plan, complete: true });
  for (const what of ["permission-questions", "permission-detail"]) {
    expect({ what, reply: await read(what, "unbound") }).toEqual({ what, reply: { ok: false, err: "not-found" } });
  }
  expect(await read("plan", "unbound")).toEqual({ ok: true, content: plan, complete: true });
});
