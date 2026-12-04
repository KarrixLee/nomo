// TR: `pair wait` and pairing completion (checklist TR-128…TR-136).
import { expect } from "bun:test";
import { createServer, connect, type Server } from "node:net";
import { crypto, expectJson, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const WAITING = "Waiting for your phone to scan the QR…";
const EXPIRED = "Pairing window expired (10 minutes) with no phone claiming it — run /nomo-cc:pair again when ready.";
const GONE = "The pairing expired or was removed before a phone claimed it — run /nomo-cc:pair again.";
const TAMPERED = "The phone's response could not be decrypted — the QR may have been tampered with. Run /nomo-cc:pair again.";
const SOFT = "Still waiting for the scan — pairing completes automatically in the background once you scan; check with the status command.";
// A pending config for the test pairing (the relay knows its secret), as `pair` writes it.
const pending = (createdAt: number) => ({
  url: "", pairingId: TEST_PAIRING.pairingId, pcSecret: TEST_PAIRING.pcSecret, qrSecretB64: "AQEBAQEBAQEBAQEBAQEBAQ", createdAt,
});

const wait = (sb: Sandbox, args: string[] = []) => sb.run("pair", { args: ["wait", ...args], timeoutMs: 30_000 });
const lines = (stdout: string) => stdout.split("\n").filter(Boolean);

spec("BS-TR-50", "pair wait completes a claimed pairing with the ratcheted key, acks once, and refuses a tampered claim", { paired: false }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  sb.write("sessions/s1.devin-allow", "{}");

  // A claim whose ephemeral key was swapped fails the K1 tamper gate: nothing is written.
  await sb.phone.claim({ swapEphemeralKey: true });
  const before = sb.file("config.json").text;
  let r = await wait(sb);
  expect(r.exitCode).toBe(1);
  expect(lines(r.stdout)).toEqual([WAITING, TAMPERED]);
  expect(sb.file("config.json").text).toBe(before);
  expect(sb.file("sessions/s1.devin-allow").exists).toBe(true);
  expect(sb.relay.find("POST /v1/cc/pair/ack")).toEqual([]);

  await sb.phone.claim({ deviceName: "Karrix's iPhone", suspended: true });
  r = await wait(sb, ["--timeout", "5"]);

  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)).toEqual([WAITING, "Paired with Karrix's iPhone ✓"]);
  const config = sb.file("config.json");
  expect(config.mode).toBe("0600");
  expectJson(config.json(), { url: sb.relay.url, pairingId: sb.phone.pairingId, pcSecret: expect.any(String), e2eKeyB64: crypto.b64url(sb.phone.key) });
  expect(sb.file("pair.html").exists).toBe(false);
  expect(sb.file("sessions/s1.devin-allow").exists).toBe(false);
  expect(Number(sb.file("free-mode").text)).toBeGreaterThan(0); // a suspended (free) claim
  const [ack, ...more] = sb.relay.find("POST /v1/cc/pair/ack");
  expect(more).toEqual([]);
  expect(ack!.headers).toMatchObject({ "x-cc-pairing": sb.phone.pairingId, "x-cc-auth": config.json().pcSecret, "x-cc-version": PLUGIN_VERSION });
  expect(ack!.text).toBe("");
});

spec("BS-TR-52", "pair wait: no pairing → exit 1, already paired → no request, a status poll that fails twice still completes", { paired: false, timeoutMs: 40_000 }, async (sb) => {
  let r = await wait(sb);
  expect(r.exitCode).toBe(1);
  expect(r.stdout).toBe("No pairing in progress — run /nomo-cc:pair first.\n");

  sb.write("config.json", sb.pairing);
  r = await wait(sb);
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("This machine is already paired ✓\n");
  expect(sb.relay.requests).toEqual([]);

  // The worker is reached through a proxy that drops the first two connections (network errors).
  expect((await sb.run("pair")).exitCode).toBe(0);
  await sb.phone.claim({ deviceName: "Pixel" });
  const k1 = sb.phone.key;
  const proxy = await flakyProxy(sb.relay.port, 2);
  try {
    sb.write("config.json", { ...sb.file("config.json").json<object>(), url: proxy.url });
    r = await wait(sb);
    expect(r.exitCode).toBe(0);
    expect(lines(r.stdout)).toEqual([WAITING, "Paired with Pixel ✓"]);
    expect(proxy.dropped()).toBe(2);
    expect(sb.file("config.json").json().e2eKeyB64).toBe(crypto.b64url(k1));
  } finally {
    proxy.server.close();
  }
});

spec("BS-TR-53", "pair wait gives up with the exact line on expiry, a gone pairing and a rejected poll; --timeout is a soft exit 0", { entries: ["pair"], paired: false, timeoutMs: 40_000 }, async (sb) => {
  // Created 11 minutes ago: expired before any request; config and page removed.
  sb.write("config.json", { ...pending(Date.now() - 11 * 60_000), url: sb.relay.url });
  sb.write("pair.html", "<html>");
  let r = await wait(sb);
  expect(r.exitCode).toBe(1);
  expect(lines(r.stdout)).toEqual([WAITING, EXPIRED]);
  expect(sb.file("config.json").exists).toBe(false);
  expect(sb.file("pair.html").exists).toBe(false);
  expect(sb.relay.requests).toEqual([]);

  // 404: the worker no longer has it.
  sb.write("config.json", { ...pending(Date.now()), url: sb.relay.url });
  sb.write("pair.html", "<html>");
  sb.relay.on("GET /v1/cc/pair/status", { status: 404, json: { error: "not found" } });
  r = await wait(sb);
  expect(r.exitCode).toBe(1);
  expect(lines(r.stdout)).toEqual([WAITING, GONE]);
  expect(sb.file("config.json").exists).toBe(false);
  expect(sb.file("pair.html").exists).toBe(false);

  // Any other refusal: the config stays.
  sb.write("config.json", { ...pending(Date.now()), url: sb.relay.url });
  sb.relay.on("GET /v1/cc/pair/status", { status: 500, json: { error: "boom" } });
  r = await wait(sb);
  expect(r.exitCode).toBe(1);
  expect(lines(r.stdout)).toEqual([WAITING, "The worker rejected the status poll (HTTP 500) — run /nomo-cc:pair again."]);
  expect(sb.file("config.json").exists).toBe(true);

  // Still pending when the --timeout bound runs out: soft success, the config stays for the helper.
  sb.relay.on("GET /v1/cc/pair/status", { json: { state: "pending" } });
  r = await wait(sb, ["--timeout", "1"]);
  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)).toEqual([WAITING, SOFT]);
  expect(sb.file("config.json").json()).toHaveProperty("qrSecretB64");
  const polls = sb.relay.find("GET /v1/cc/pair/status");
  expect(polls.at(-1)!.query.p).toBe(TEST_PAIRING.pairingId);
  expect(polls.at(-1)!.headers["x-cc-auth"]).toBe(TEST_PAIRING.pcSecret);
});

spec("BS-TR-54", "completion flushes a fresh live stash as a sealed event and a 0600 record; a dead or stale stash is dropped unsent", { paired: false }, async (sb) => {
  const stashBlob = { status: "working", title: "Stashed turn", machine: "Test Mac", label: "proj", sid: "s1" };
  const pairWithStash = async (stash: Record<string, unknown>): Promise<Uint8Array> => {
    expect((await sb.run("pair")).exitCode).toBe(0);
    sb.write("pending-event.json", { sessionId: "s1", op: "update", prio: 0, blob: stashBlob, ...stash });
    await sb.phone.claim();
    const k1 = sb.phone.key;
    expect((await wait(sb)).exitCode).toBe(0);
    expect(sb.file("pending-event.json").exists).toBe(false);
    return k1;
  };

  // Dead pid, then stale (10 min old): deleted, nothing posted, no record.
  await pairWithStash({ stashedAt: Date.now(), pid: await sb.deadPid() });
  await pairWithStash({ stashedAt: Date.now() - 10 * 60_000, pid: sb.livePid() });
  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);

  // Fresh and alive: one event sealed under the new key, and the session is tracked.
  const t0 = Date.now();
  const k1 = await pairWithStash({ stashedAt: t0, pid: sb.livePid() });
  const [event, ...more] = sb.relay.find("POST /v1/cc/event");
  expect(more).toEqual([]);
  const config = sb.file("config.json").json();
  expectJson(event!.json, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  expect(event!.json.ts).toBeGreaterThanOrEqual(t0);
  expectJson(await sb.phone.open(event!.json.blob, k1), stashBlob);
  expect(event!.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": config.pairingId, "x-cc-auth": config.pcSecret, "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on",
  });
  const rec = sb.file("sessions/s1.json");
  expect(rec.mode).toBe("0600");
  expect(rec.json()).toMatchObject({ pid: sb.livePid(), op: "update", prio: 0, blob: event!.json.blob, title: "Stashed turn", pairingId: config.pairingId });
});

/** A TCP proxy to the relay that drops (resets) the first `drops` connections: the engine's fetch throws
 *  for those, exactly like an unreachable worker, then gets through. */
async function flakyProxy(port: number, drops: number): Promise<{ url: string; server: Server; dropped(): number }> {
  let dropped = 0;
  const server = createServer((client) => {
    client.on("error", () => {});
    if (dropped < drops) { dropped++; client.destroy(); return; }
    const up = connect(port, "127.0.0.1");
    up.on("error", () => client.destroy());
    client.pipe(up).pipe(client);
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address();
  return { url: `http://127.0.0.1:${typeof addr === "object" && addr ? addr.port : 0}`, server, dropped: () => dropped };
}

spec("BS-TR-600", "a pairing started by one engine is completed by the other engine's pair wait, both ways", { entries: ["pair"], paired: false, timeoutMs: 60_000 }, async (sb) => {
  // The vendored 2.5.3 release is the TypeScript side and "current" is the Rust engine: TypeScript → Rust
  // and Rust → TypeScript (plan 5.5: a pairing survives the switch).
  const old = sb.legacy("2.5.3");
  const completed = async (deviceName: string, acks: number) => {
    const config = sb.file("config.json");
    expect(config.mode).toBe("0600");
    expectJson(config.json(), { url: sb.relay.url, pairingId: sb.phone.pairingId, pcSecret: expect.any(String), e2eKeyB64: crypto.b64url(sb.phone.key) });
    // The key is the phone's: it opens a blob the phone sealed.
    const blob = await sb.phone.seal({ hello: deviceName });
    expect(await crypto.openText(crypto.fromB64url(config.json().e2eKeyB64), blob)).toBe(`{"hello":"${deviceName}"}`);
    expect(sb.relay.find("POST /v1/cc/pair/ack")).toHaveLength(acks);
    expect(sb.file("pair.html").exists).toBe(false);
  };

  // TypeScript starts (its pending config carries the WebCrypto PKCS#8 key), the current engine waits.
  expect((await old.run("pair")).exitCode).toBe(0);
  expect(Object.keys(sb.file("config.json").json())).toEqual(["url", "pairingId", "pcSecret", "qrSecretB64", "pcEphPrivB64", "createdAt"]);
  await sb.phone.claim({ deviceName: "Phone A" });
  let r = await wait(sb);
  expect([r.exitCode, lines(r.stdout)]).toEqual([0, [WAITING, "Paired with Phone A ✓"]]);
  await completed("Phone A", 1);

  // The current engine re-pairs (with a code channel, so its pending config carries codeIkmB64 too) and
  // TypeScript waits.
  sb.relay.channel = 7;
  r = await sb.run("pair");
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain(`Revoking the previous pairing (pairing ${sb.phone.pairingId.slice(0, 8)}…) before starting fresh.`);
  expect(Object.keys(sb.file("config.json").json())).toEqual(["url", "pairingId", "pcSecret", "qrSecretB64", "pcEphPrivB64", "pcKemDkB64", "codeIkmB64", "createdAt"]);
  await sb.phone.claim({ deviceName: "Phone B" });
  r = await old.run("pair", { args: ["wait"], timeoutMs: 30_000 });
  expect([r.exitCode, lines(r.stdout)]).toEqual([0, [WAITING, "Paired with Phone B ✓"]]);
  await completed("Phone B", 2);
});

spec("BS-TR-2652", "a stale pair wait never deletes a newer pending pairing's config or page", { paired: false }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  const first = sb.file("config.json").json();
  const stale = sb.start("pair", { args: ["wait"], timeoutMs: 30_000 });
  await sb.waitFor(() => sb.relay.find("GET /v1/cc/pair/status").some((q) => q.query.p === first.pairingId), { what: "the first wait's first poll" });
  // A second `pair` (another window) revokes the first pairing and writes its own pending config and page.
  expect((await sb.run("pair")).exitCode).toBe(0);
  const newer = sb.file("config.json").text;
  const page = sb.file("pair.html").text;
  expect(JSON.parse(newer).pairingId).not.toBe(first.pairingId);

  const r = await stale.done;
  expect(r.exitCode).toBe(1);
  expect(lines(r.stdout)).toEqual([WAITING, GONE]);
  expect(sb.file("config.json").text).toBe(newer);
  expect(sb.file("pair.html").text).toBe(page);
  // The newer pairing still completes.
  await sb.phone.claim();
  expect((await wait(sb)).exitCode).toBe(0);
  expect(sb.file("config.json").json().pairingId).toBe(JSON.parse(newer).pairingId);
});

// ── Pairing v4: the hybrid post-quantum ratchet (NOM-243; api-status docs/superpowers/specs/
// 2026-12-04-pairing-v4-hybrid-mlkem-design.md). The fake phone does ML-KEM-768 with Bun's WebCrypto.

/** The completed config holds exactly the phone's K1 and no pairing secret, `acks` acks went out, the page is gone. */
async function pairedWith(sb: Sandbox, acks = 1): Promise<void> {
  const config = sb.file("config.json");
  expect(config.mode).toBe("0600");
  expect(Object.keys(config.json())).toEqual(["url", "pairingId", "pcSecret", "e2eKeyB64"]);
  expect(config.json().e2eKeyB64).toBe(crypto.b64url(sb.phone.key));
  expect(sb.relay.find("POST /v1/cc/pair/ack")).toHaveLength(acks);
  expect(sb.file("pair.html").exists).toBe(false);
}

spec("BS-TR-2431", "an iOS 26 phone pairs on the hybrid ML-KEM key; a shipped app still pairs on v1 with the same engine", { paired: false }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  await sb.phone.claim({ deviceName: "PQ iPhone", pq: true });
  const claim = sb.relay.pairings.get(sb.phone.pairingId)!.claim as Record<string, string>;
  expect(crypto.fromB64url(claim.phoneKemCt!)).toHaveLength(1088);
  expect(crypto.fromB64url(claim.phoneNonce!)).toHaveLength(17);
  let r = await wait(sb);
  expect([r.exitCode, lines(r.stdout)]).toEqual([0, [WAITING, "Paired with PQ iPhone ✓"]]);
  await pairedWith(sb);

  // The same engine, a phone without ML-KEM (16-byte nonce, no ciphertext): v1, as today.
  r = await sb.run("pair");
  expect(r.exitCode).toBe(0);
  await sb.phone.claim({ deviceName: "Old iPhone" });
  r = await wait(sb);
  expect([r.exitCode, lines(r.stdout)]).toEqual([0, [WAITING, "Paired with Old iPhone ✓"]]);
  await pairedWith(sb, 2);
});

spec("BS-TR-2432", "a relay cannot force v1 (stripped offer or ciphertext) and a tampered ciphertext fails key confirmation: nothing is written or acked", { paired: false, timeoutMs: 60_000 }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  const pendingText = sb.file("config.json").text;
  for (const relayDoes of [{ stripOffer: true }, { stripCiphertext: true }, { tamperCiphertext: true }]) {
    await sb.phone.claim({ pq: true, ...relayDoes });
    const r = await wait(sb);
    expect([JSON.stringify(relayDoes), r.exitCode, lines(r.stdout)]).toEqual([JSON.stringify(relayDoes), 1, [WAITING, TAMPERED]]);
    expect(sb.file("config.json").text).toBe(pendingText);
    expect(sb.relay.find("POST /v1/cc/pair/ack")).toEqual([]);
  }
  // The untouched claim on the same pending pairing still completes.
  await sb.phone.claim({ deviceName: "PQ iPhone", pq: true });
  const r = await wait(sb);
  expect([r.exitCode, lines(r.stdout)]).toEqual([0, [WAITING, "Paired with PQ iPhone ✓"]]);
  await pairedWith(sb);
});

spec("BS-TR-2433", "an iOS 26 phone still pairs (v1) with a released engine that offers no ML-KEM key", { entries: ["pair"], paired: false, timeoutMs: 60_000 }, async (sb) => {
  const old = sb.legacy("2.5.3");
  expect((await old.run("pair")).exitCode).toBe(0);
  expect(sb.relay.find("POST /v1/cc/pair/start").at(-1)!.json).not.toHaveProperty("pcKemEk");
  await sb.phone.claim({ deviceName: "PQ iPhone", pq: true });
  // No offer, so no ciphertext; the 17-byte nonce (capability byte) is just a longer K0 salt to it.
  expect(sb.relay.pairings.get(sb.phone.pairingId)!.claim).not.toHaveProperty("phoneKemCt");
  const r = await old.run("pair", { args: ["wait"], timeoutMs: 30_000 });
  expect([r.exitCode, lines(r.stdout)]).toEqual([0, [WAITING, "Paired with PQ iPhone ✓"]]);
  await pairedWith(sb);
});
