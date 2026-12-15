// TR: LAN listener — HTTP server and envelope (checklist TR-60…TR-76).
import { expect } from "bun:test";
import { existsSync, mkdirSync, unlinkSync, writeFileSync } from "node:fs";
import { connect } from "node:net";
import { crypto, expectJson, spec, TEST_PAIRING, type Sandbox } from "../../harness";

// The helper with only its LAN listener; a fast sweep so sync() (config → K_lan) runs often.
const lanOnly = { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" };

/** Start the helper; unless `keyed` is false, wait until its listener holds K_lan (first sweep's sync). */
async function startLan(sb: Sandbox, keyed = true): Promise<number> {
  await sb.helper.start({ env: lanOnly });
  await sb.waitFor(async () => sb.file("lan.json").exists && (!keyed || (await sb.phone.lan("ping")).status === 200), { what: "the LAN listener" });
  return sb.file("lan.json").json().port;
}

const nonce = () => crypto.b64url(crypto.randomBytes(16));
// Windows opens the LAN socket only once the pairing is keyed (NOM-347): binding it is what shows the firewall
// dialog, which must come with the pairing, never for a free or unfinished one.
const WINDOWS = process.platform === "win32";
/** The traced reject reasons, from the listener's first served request on (startLan's readiness pings
 *  may be refused as `unpaired` before the first sweep keys the listener). */
function lanRejects(sb: Sandbox): string[] {
  const lines = sb.trace("lan");
  const from = Math.max(0, lines.findIndex((l) => l.result === "ok"));
  return lines.slice(from).filter((l) => l.result === "reject").map((l) => l.why);
}

/** One raw HTTP/1.1 exchange (Connection: close), so a case controls every byte the listener sees. */
function rawHttp(port: number, head: string, body: string[] = []): Promise<{ status: number; headers: Record<string, string>; body: string }> {
  return new Promise((resolve, reject) => {
    const sock = connect(port, "127.0.0.1");
    let data = "";
    sock.on("data", (d) => { data += d.toString("latin1"); });
    sock.on("error", (e) => { if (!data) reject(e); });
    sock.on("close", () => {
      const cut = data.indexOf("\r\n\r\n");
      const [statusLine, ...lines] = data.slice(0, cut).split("\r\n");
      const headers = Object.fromEntries(lines.map((l) => [l.slice(0, l.indexOf(":")).toLowerCase(), l.slice(l.indexOf(":") + 1).trim()]));
      const raw = data.slice(cut + 4);
      resolve({ status: Number(statusLine!.split(" ")[1]), headers, body: headers["transfer-encoding"] === "chunked" ? dechunk(raw) : raw });
    });
    sock.write(`${head}\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n`);
    for (const chunk of body) sock.write(chunk);
  });
}

function dechunk(s: string): string {
  let out = "";
  for (let i = 0; ;) {
    const eol = s.indexOf("\r\n", i);
    const n = parseInt(s.slice(i, eol), 16);
    if (!(n > 0)) return out;
    out += s.slice(eol + 2, eol + 2 + n);
    i = eol + 2 + n + 2;
  }
}

/** POST `{p: seal(key, plaintext)}` — for envelopes the fake phone refuses to build. */
async function postSealed(port: number, key: Uint8Array, plaintext: unknown, path = "/v1/lan"): Promise<{ status: number; text: string }> {
  const res = await fetch(`http://127.0.0.1:${port}${path}`, { method: "POST", body: JSON.stringify({ p: await crypto.seal(key, plaintext) }) });
  return { status: res.status, text: await res.text() };
}

/** Re-pair the running helper: config.json gets a new pairing id + key (registered with the relay), and
 *  the fake phone switches to it. Asserts the old K_lan is refused once the new one is taken. */
async function rePair(sb: Sandbox): Promise<void> {
  const pairingId = "fedcba9876543210fedcba9876543210";
  const key = crypto.randomBytes(32);
  const old = await crypto.lanKey(sb.phone.key, sb.phone.pairingId);
  await sb.relay.addPairing(pairingId, TEST_PAIRING.pcSecret);
  sb.write("config.json", { ...sb.pairing, pairingId, e2eKeyB64: crypto.b64url(key) });
  sb.phone.key = key;
  sb.phone.pairingId = pairingId;
  await sb.waitFor(async () => (await sb.phone.lan("ping")).status === 200, { what: "the listener to take the new pairing's K_lan" });
  const port = sb.file("lan.json").json().port;
  expect(await postSealed(port, old, { v: 1, op: "ping", ts: Date.now(), nonce: nonce(), payload: {} })).toEqual({ status: 400, text: "{}" });
}

spec("BS-TR-30", "anything but a well-formed POST /v1/lan is an opaque 400 {} with no-store", { entries: ["cc-watchdog"] }, async (sb) => {
  const port = await startLan(sb);
  const post = (path: string, body: string) => rawHttp(port, `POST ${path} HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: ${body.length}`, [body]);
  const chunk = `${(14_000).toString(16)}\r\n${"y".repeat(14_000)}\r\n`;
  const rejected: [string, ReturnType<typeof rawHttp>][] = [
    ["method", rawHttp(port, "GET /v1/lan HTTP/1.1")],
    ["path", post("/v1/other", JSON.stringify({ p: "AAAA" }))],
    ["json", post("/v1/lan", "not json")],
    ["shape", post("/v1/lan", "{}")],
    ["body-size", rawHttp(port, "POST /v1/lan HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: 70000")],
    ["body-size", rawHttp(port, "POST /v1/lan HTTP/1.1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked", [chunk, chunk, chunk, chunk, chunk, "0\r\n\r\n"])],
  ];
  for (const [why, pending] of rejected) {
    const r = await pending;
    expect({ why, status: r.status, body: r.body, type: r.headers["content-type"], cache: r.headers["cache-control"] })
      .toEqual({ why, status: 400, body: "{}", type: "application/json", cache: "no-store" });
  }
  // The reason lives only in the trace.
  expect(lanRejects(sb).sort()).toEqual(rejected.map(([why]) => why).sort());
  // The query string is ignored: it is still the one endpoint.
  const kLan = await crypto.lanKey(sb.phone.key, sb.phone.pairingId);
  expect((await postSealed(port, kLan, { v: 1, op: "ping", ts: Date.now(), nonce: nonce(), payload: {} }, "/v1/lan?x=1")).status).toBe(200);
});

spec("BS-TR-31", "a body under the wrong key, or a decrypted envelope of the wrong shape, is 400 {}", { entries: ["cc-watchdog"] }, async (sb) => {
  const port = await startLan(sb);
  const kLan = await crypto.lanKey(sb.phone.key, sb.phone.pairingId);
  const env = (over: Record<string, unknown>) => ({ v: 1, op: "ping", ts: Date.now(), nonce: nonce(), payload: {}, ...over });
  const wrong = [
    ["decrypt", crypto.randomBytes(32), env({})],
    ["decrypt", sb.phone.key, env({})], // the raw e2eKey is not K_lan
    ["envelope", kLan, env({ v: 2 })],
    ["envelope", kLan, env({ nonce: undefined })],
    ["envelope", kLan, env({ nonce: "n".repeat(65) })],
    ["envelope", kLan, env({ payload: [] })],
    ["envelope", kLan, env({ op: "o".repeat(33) })],
  ] as const;
  for (const [why, key, plaintext] of wrong) {
    expect({ why, ...(await postSealed(port, key, plaintext)) }).toEqual({ why, status: 400, text: "{}" });
  }
  expect(lanRejects(sb)).toEqual(wrong.map(([why]) => why));
  // The edges of the same rules are accepted.
  expect((await postSealed(port, kLan, env({ nonce: "n".repeat(64), op: "o".repeat(32) }))).status).toBe(200);
});

spec("BS-TR-32", "freshness (−120 s / +30 s) and the outer-nonce replay set; a re-key forgets old nonces", { entries: ["cc-watchdog"] }, async (sb) => {
  await startLan(sb);
  const now = Date.now();
  expect((await sb.phone.lan("ping", {}, { ts: now - 121_000 })).status).toBe(400);
  expect((await sb.phone.lan("ping", {}, { ts: now + 31_000 })).status).toBe(400);
  expect((await sb.phone.lan("ping", {}, { ts: now - 100_000 })).status).toBe(200);
  expect((await sb.phone.lan("ping", {}, { ts: now + 20_000 })).status).toBe(200);

  expect((await sb.phone.lan("ping", {}, { nonce: "n-1" })).status).toBe(200);
  expect((await sb.phone.lan("ping", {}, { nonce: "n-1" })).status).toBe(400);
  // A nonce is consumed before the op runs: a payload rejection still burns it.
  expect((await sb.phone.lan("frames", { sinceSeq: -1, waitMs: 0 }, { nonce: "n-2" })).status).toBe(400);
  expect((await sb.phone.lan("ping", {}, { nonce: "n-2" })).status).toBe(400);
  expect(lanRejects(sb)).toEqual(["stale", "stale", "replay", "frames-payload", "replay"]);

  // After a re-pair the listener has a new K_lan and an empty replay set: the same nonce is fresh again.
  await rePair(sb);
  expect((await sb.phone.lan("ping", {}, { nonce: "n-1" })).status).toBe(200);
});

spec("BS-TR-33", "with any free-mode marker (even an expired one), or no completed pairing, every LAN request is 400", { entries: ["cc-watchdog"] }, async (sb) => {
  // Paired, but a free-mode marker long past its 15 min send TTL still keeps the listener keyed off.
  sb.write("free-mode", String(Date.now() - 3_600_000));
  if (WINDOWS) {
    // Windows: no socket at all for a free pairing, so no firewall dialog for a feature it cannot use.
    await sb.helper.start({ env: lanOnly });
    await Bun.sleep(1500); // ~15 sweeps at NOMO_POLL_MS=100
    expect(sb.file("lan.json").exists).toBe(false);
    expect(sb.trace("lan")).toEqual([]);
  } else {
    await startLan(sb, false);
    for (const op of ["ping", "frames", "bogus"]) expect((await sb.phone.lan(op, { sinceSeq: 0, waitMs: 0 })).status).toBe(400);
    expect(lanRejects(sb)).toEqual(["unpaired", "unpaired", "unpaired"]);
  }
  unlinkSync(sb.path("free-mode"));
  await sb.lanReady(); // Windows: the socket opens now, in the sweep that first sees a key

  // Mid-pairing (a pending config.json): the helper keeps running for the claim, with no key.
  sb.write("config.json", {
    url: sb.relay.url, pairingId: TEST_PAIRING.pairingId, pcSecret: TEST_PAIRING.pcSecret,
    qrSecretB64: crypto.b64url(crypto.randomBytes(16)), pcEphPrivB64: "AAAA", createdAt: Date.now(),
  });
  await sb.waitFor(async () => (await sb.phone.lan("ping")).status === 400, { what: "the listener to key off for a pending pairing" });
  expect((await sb.phone.lan("frames", { sinceSeq: 0, waitMs: 0 })).status).toBe(400);
  expect(lanRejects(sb).at(-1)).toBe("unpaired");
});

spec("BS-TR-34", "the helper's LAN listener answers a sealed ping, and a bad op, under K_lan", async (sb) => {
  // K_lan for the test pairing is the `lan` vector's key (spec/fixtures/cc-e2e-test-vectors.json).
  expect(crypto.toHex(await crypto.lanKey(sb.phone.key, sb.phone.pairingId))).toBe("7a682e7a0a1164f46d87f4a5c9e0b57fee0b0a7357e123e7274971a631b5e0ea");
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence" } });
  await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json" });
  await sb.lanReady(); // lan.json is written at bind; the key arrives on the first sweep

  const ping = await sb.phone.lan("ping");
  expect(ping.status).toBe(200);
  expectJson(ping.reply, { v: 1, reqNonce: ping.nonce, ts: expect.any(Number), payload: { ok: true } });

  const bogus = await sb.phone.lan("bogus");
  expect(bogus.reply?.payload).toEqual({ ok: false, err: "bad-op" });
});

spec("BS-TR-35", "a config.json rewritten with a new pairing re-keys the listener; state after rotation is complete", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.record("s1", { blob: await sb.phone.seal({ status: "working" }) });
  // Every net that can rewrite s1 under the new pairing (the re-pair reseal, NOM-174; the re-introduce,
  // D78; any later one) does so only once the worker takes one of its POSTs. A worker that refuses every
  // POST for s1 from before the helper exists leaves s1 in the old pairing whichever net posts first.
  sb.relay.on("POST /v1/cc/event", (r) => (r.json?.sessionId === "s1" ? { status: 503, json: { error: "busy" } } : undefined));
  await startLan(sb);
  // The listener answers once it has the key; the store reads the records in its own pass after that.
  await sb.waitFor(async () => (await sb.phone.lan("state", { sinceSeq: 0, waitMs: 0 })).reply?.payload.sessions.length > 0, { what: "the state store's first pass over the records" });
  expect((await sb.phone.lan("state", { sinceSeq: 0, waitMs: 0 })).reply?.payload.sessions).toHaveLength(1);

  await rePair(sb); // old K_lan → 400, new → 200
  // The old pairing's record is voided; a cursor-0 answer under the new pairing is the whole (empty) map.
  const state = await sb.phone.lan("state", { sinceSeq: 0, waitMs: 0 });
  expect(state.reply?.payload).toMatchObject({ ok: true, complete: true, sessions: [] });
});

spec("BS-TR-501", "a reconcile in flight across a re-pair never puts the old pairing's row back under the new key", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  // NOMO_TEST_LAN_GATES holds a frame-store pass after its listing, before any record is judged against
  // the pairing, so the re-pair lands while that pass is in flight (TR-74, TR-101).
  const gates = sb.path("~/lan-gates");
  mkdirSync(gates, { recursive: true });
  sb.record("s1", { blob: await sb.phone.seal({ status: "working" }) });
  // As in BS-TR-35: no net may move s1 into the new pairing, so whatever is served is the store's doing.
  sb.relay.on("POST /v1/cc/event", (r) => (r.json?.sessionId === "s1" ? { status: 503, json: { error: "busy" } } : undefined));
  await sb.helper.start({ env: { ...lanOnly, NOMO_TEST_LAN_GATES: gates } });
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("state", { sinceSeq: 0, waitMs: 0 })).reply?.payload?.sessions?.length > 0, { what: "the first pass over the records", timeoutMs: 15_000 });

  writeFileSync(`${gates}/pass`, "");
  await sb.waitFor(() => existsSync(`${gates}/pass.waiting`), { what: "a pass parked at the gate" });
  await rePair(sb); // old K_lan → 400, new → 200, while the old pairing's pass is still in flight
  const during = await sb.phone.lan("state", { sinceSeq: 0, waitMs: 0 });
  expect(during.reply?.payload).toMatchObject({ ok: true, complete: true, sessions: [] });

  // The parked pass lands, and the next one runs under the new pairing: s1 (old pairing) stays out.
  unlinkSync(`${gates}/pass`);
  await sb.waitFor(() => !existsSync(`${gates}/pass.waiting`), { what: "the parked pass to finish" });
  await Bun.sleep(500); // several 100 ms sweeps, each with its reconcile
  const after = await sb.phone.lan("state", { sinceSeq: 0, waitMs: 0 });
  expect(after.reply?.payload.sessions).toEqual([]);
  expect((await sb.phone.lan("frames", { sinceSeq: 0, waitMs: 0 })).reply?.payload.frames).toEqual([]);
});

spec("BS-TR-42", "the listener takes TCP on lan.json's port; stopping the helper closes it and releases a held frames", { entries: ["cc-watchdog"] }, async (sb) => {
  const port = await startLan(sb);
  const tcp = () => new Promise<void>((resolve, reject) => {
    const s = connect(port, "127.0.0.1").on("connect", () => { s.destroy(); resolve(); }).on("error", reject);
  });
  await tcp();

  const seq = (await sb.phone.lan("frames", { sinceSeq: 0, waitMs: 0 })).reply!.payload.seq;
  const held = sb.phone.lan("frames", { sinceSeq: seq, waitMs: 20_000 }).then((r) => r.status, () => "closed");
  await Bun.sleep(300);
  const t0 = Date.now();
  await sb.helper.stop();
  await held; // answered or socket-closed: what must not happen is the 20 s hang
  expect(Date.now() - t0).toBeLessThan(3_000);
  await expect(tcp()).rejects.toThrow();
});
