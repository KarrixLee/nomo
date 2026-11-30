// TR: `pair`, `pair wait`, `unpair` and `reset` — ledger GAP fills (checklist TR-125, TR-129, TR-130,
// TR-133, TR-135, TR-139, TR-142, TR-143).
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const WAITING = "Waiting for your phone to scan the QR…";
const GONE = "The pairing expired or was removed before a phone claimed it — run /nomo-cc:pair again.";
const SENT = "Sent your activity summary (heatmap and streak) to your phone.";
const lines = (stdout: string) => stdout.split("\n").filter(Boolean);
const wait = (sb: Sandbox) => sb.run("pair", { args: ["wait"], timeoutMs: 40_000 });
/** A pending config for the test pairing (the relay knows its secret), as `pair` writes it. */
const pending = (sb: Sandbox) => ({
  url: sb.relay.url, pairingId: TEST_PAIRING.pairingId, pcSecret: TEST_PAIRING.pcSecret, qrSecretB64: "AQEBAQEBAQEBAQEBAQEBAQ", createdAt: Date.now(),
});

spec("BS-TR-83", "re-pairing over a 0644 config.json leaves the new pending config 0600", async (sb) => {
  sb.write("config.json", sb.pairing, { mode: 0o644 });
  expect(sb.file("config.json").mode).toBe("0644");
  expect((await sb.run("pair")).exitCode).toBe(0);
  const config = sb.file("config.json");
  expect(config.json()).toHaveProperty("qrSecretB64");
  expect(config.mode).toBe("0600");
});

spec("BS-TR-84", "the ack is retried up to 3 times 1 s apart only when the request throws; an HTTP error is one attempt; pairing succeeds either way", { paired: false, timeoutMs: 40_000 }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  await sb.phone.claim({ deviceName: "P" });
  sb.relay.on("POST /v1/cc/pair/ack", { drop: true });
  let r = await wait(sb);
  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)).toEqual([WAITING, "Paired with P ✓"]);
  const acks = sb.relay.find("POST /v1/cc/pair/ack");
  expect(acks.map((a) => a.dropped)).toEqual([true, true, true]);
  expect(acks[1]!.at - acks[0]!.at).toBeGreaterThanOrEqual(900);
  expect(acks[2]!.at - acks[1]!.at).toBeGreaterThanOrEqual(900);

  expect((await sb.run("pair")).exitCode).toBe(0);
  await sb.phone.claim({ deviceName: "Q" });
  sb.relay.on("POST /v1/cc/pair/ack", { status: 500, json: { error: "boom" } });
  r = await wait(sb);
  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)).toEqual([WAITING, "Paired with Q ✓"]);
  expect(sb.relay.find("POST /v1/cc/pair/ack")).toHaveLength(4);
});

spec("BS-TR-85", "a pairing another completer finished under the wait is success after one poll: a 404, a pending poll (top-of-loop re-read), or a nonce-stripped claim", { entries: ["pair"], paired: false, timeoutMs: 40_000 }, async (sb) => {
  const { machineName: _, ...bare } = sb.pairing;
  for (const [reply, completed, line] of [
    [{ status: 404, json: { error: "not found" } }, bare, "Paired ✓"],
    [{ json: { state: "pending" } }, { ...bare, machineName: "Studio" }, "Paired with Studio ✓"],
    [{ json: { state: "claimed" } }, bare, "Paired ✓"],
  ] as const) {
    sb.write("config.json", pending(sb));
    const before = sb.relay.find("GET /v1/cc/pair/status").length;
    // The helper's self-heal writes the completed config while this poll is in flight.
    sb.relay.on("GET /v1/cc/pair/status", () => { sb.write("config.json", completed); return reply; });
    const r = await wait(sb);
    expect({ reply, exit: r.exitCode, out: lines(r.stdout) }).toEqual({ reply, exit: 0, out: [WAITING, line] });
    expect(sb.relay.find("GET /v1/cc/pair/status")).toHaveLength(before + 1);
    expect(sb.file("config.json").json<Record<string, unknown>>()).toEqual(completed);
  }
  expect(sb.relay.find("POST /v1/cc/pair/ack")).toEqual([]);
});

spec("BS-TR-86", "a nonce-stripped claimed poll with no completed config on disk fails at once: the gone line, pending config and page removed, no second poll", { entries: ["pair"], paired: false }, async (sb) => {
  sb.write("config.json", pending(sb));
  sb.write("pair.html", "<html>");
  sb.relay.on("GET /v1/cc/pair/status", { json: { state: "claimed" } });
  const r = await wait(sb);
  expect(r.exitCode).toBe(1);
  expect(lines(r.stdout)).toEqual([WAITING, GONE]);
  expect(sb.file("config.json").exists).toBe(false);
  expect(sb.file("pair.html").exists).toBe(false);
  expect(sb.relay.find("GET /v1/cc/pair/status")).toHaveLength(1);
  expect(sb.relay.find("POST /v1/cc/pair/ack")).toEqual([]);
});

spec("BS-TR-87", "a status poll that runs past the 10 s request timeout is a transient blip: the next poll completes the pairing", { paired: false, timeoutMs: 45_000 }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  await sb.phone.claim({ deviceName: "P" });
  sb.relay.on("GET /v1/cc/pair/status", { delayMs: 12_000, json: { state: "pending" } }, () => undefined);
  const r = await wait(sb);
  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)).toEqual([WAITING, "Paired with P ✓"]);
  const [first, second, ...more] = sb.relay.find("GET /v1/cc/pair/status");
  expect(more).toEqual([]);
  // The second poll went out after the first was given up on (10 s) and the 3 s poll interval.
  expect(second!.at - first!.at).toBeGreaterThanOrEqual(12_000);
  expect(second!.at - first!.at).toBeLessThan(15_000);
  expect(sb.file("config.json").json().e2eKeyB64).toBeDefined();
});

spec("BS-TR-92", "with no claim the wait polls every 3 s until its bound closes, and a createdAt-less pending config is left in place", { paired: false, timeoutMs: 40_000 }, async (sb) => {
  const { createdAt: _, ...noCreatedAt } = pending(sb);
  sb.write("config.json", noCreatedAt);
  const r = await sb.run("pair", { args: ["wait", "--timeout", "7"], timeoutMs: 30_000 });
  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)).toEqual([WAITING, "Still waiting for the scan — pairing completes automatically in the background once you scan; check with the status command."]);
  // Polls at 0, 3 and 6 s; the 7 s bound closes before a fourth.
  const polls = sb.relay.find("GET /v1/cc/pair/status");
  expect(polls).toHaveLength(3);
  for (let i = 1; i < polls.length; i++) {
    expect(polls[i]!.at - polls[i - 1]!.at).toBeGreaterThanOrEqual(2_900);
    expect(polls[i]!.at - polls[i - 1]!.at).toBeLessThan(4_500);
  }
  expect(sb.file("config.json").json<Record<string, unknown>>()).toEqual(noCreatedAt);
});

spec("BS-TR-88", "unpair revokes a pending (never claimed) pairing with its own credentials, then removes it", { paired: false }, async (sb) => {
  sb.write("config.json", pending(sb));
  const r = await sb.run("unpair");
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("Revoked the pairing on the server.\nUnpaired ✓\n");
  const [revoke, ...more] = sb.relay.find("POST /v1/cc/pair/revoke");
  expect(more).toEqual([]);
  expect(revoke!.headers).toMatchObject({ "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret });
  expect(sb.file("config.json").exists).toBe(false);
});

spec("BS-TR-89", "a hung revoke is abandoned after 5 s and unpair still finishes cleanly", async (sb) => {
  sb.relay.on("POST /v1/cc/pair/revoke", { hang: true });
  const r = await sb.run("unpair", { timeoutMs: 20_000 });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("Could not reach the worker to revoke — removing the local pairing anyway.\nUnpaired ✓\n");
  expect(r.ms).toBeGreaterThanOrEqual(4_500);
  expect(r.ms).toBeLessThan(9_000);
  expect(sb.relay.find("POST /v1/cc/pair/revoke")).toHaveLength(1);
  expect(sb.file("config.json").exists).toBe(false);
});

/** A valid outbox frame of `sessionId`, as a hook writes it (name dated `writtenAt`). */
function frame(sb: Sandbox, sessionId: string, writtenAt: number, n: number, held = false): string {
  const body = { v: 2, sessionId, op: held ? "end" : "update", prio: 0, ts: writtenAt, ...(held ? {} : { blob: "AAAA" }) };
  const name = `${writtenAt}-4242-${n}${held ? ".held" : ""}.json`;
  sb.write(`outbox/${name}`, {
    v: 1, sessionId, op: body.op, prio: 0, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse",
    version: PLUGIN_VERSION, writtenAt, body,
  });
  return name;
}

spec("BS-TR-90", "reset deletes a cleared session's outbox frames (and held ends) before it POSTs that session's end", async (sb) => {
  const t0 = Date.now();
  sb.record("live");
  sb.record("dead", { pid: await sb.deadPid() });
  frame(sb, "dead", t0 - 2000, 0);
  frame(sb, "dead", t0 - 1000, 1, true);
  const liveFrame = frame(sb, "live", t0 - 1000, 2);
  let atFirstEnd: string[] | undefined;
  sb.relay.on("POST /v1/cc/event", () => { atFirstEnd ??= sb.ls("outbox"); return undefined; });

  const r = await sb.run("reset");
  expect(r.exitCode).toBe(0);
  expect(sb.relay.events().map((e) => [e.sessionId, e.op])).toEqual([["dead", "end"]]);
  expect(atFirstEnd).toEqual([liveFrame]);
  expect(sb.ls("outbox")).toEqual([liveFrame]);
});

// One day row as activity-days.json stores it, and the hash of the summary it makes (as in BS-AD-38).
const DAY = 86_400_000;
const row = { d: new Date(Date.now() - DAY).toISOString().slice(0, 10), a: "claude", s: 1, t: 1, b: Buffer.alloc(36).toString("base64"), u: { "claude-test-1": { i: 1, o: 2, cw: 0, cr: 0 } } };
const rowHash = createHash("sha1").update(JSON.stringify([{ ...row, u: [{ m: "claude-test-1", i: 1, o: 2, cw: 0, cr: 0 }] }])).digest("hex");

spec("BS-TR-91", "reset forces the activity upload under the current pairing even inside the helper's 6 h gate with unchanged rows", async (sb) => {
  const lastUpload = Date.now() - 3_600_000;
  sb.write("activity-days.json", {
    v: 1, lastUpload, lastHash: rowHash, lastPairing: TEST_PAIRING.pairingId, lastVersion: PLUGIN_VERSION, tz: "UTC", days: [row],
  });
  const r = await sb.run("reset");
  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)).toContain(SENT);
  const [full, ...more] = sb.relay.find("POST /v1/cc/full");
  expect(more).toEqual([]);
  expect(full!.headers["x-cc-pairing"]).toBe(TEST_PAIRING.pairingId);
  expect(full!.json).toMatchObject({ v: 2, sessionId: "activity", what: "activity" });
  expect((await sb.phone.open(full!.json.blob)).days.map((d: { d: string }) => d.d)).toEqual([row.d]);
  expect(sb.file("activity-days.json").json().lastUpload).toBeGreaterThan(lastUpload);
});

spec("BS-TR-93", "with no stash at all, a claimed pairing completes with the status poll and the ack only: no event is posted", { paired: false }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  expect(sb.file("pending-event.json").exists).toBe(false);
  await sb.phone.claim();
  const r = await wait(sb);
  expect(r.exitCode).toBe(0);
  expect(sb.file("config.json").json()).toHaveProperty("e2eKeyB64");
  expect(sb.relay.requests.map((q) => q.route).filter((route) => route !== "POST /v1/cc/pair/start")).toEqual(["GET /v1/cc/pair/status", "POST /v1/cc/pair/ack"]);
  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]);
});
