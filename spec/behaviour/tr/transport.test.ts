// TR: outbox, LAN and pairing.
import { expect } from "bun:test";
import { crypto, expectJson, PLUGIN_VERSION, spec, TEST_PAIRING } from "../../harness";

spec("BS-TR-01", "with the outbox forced on, a hook queues one frame and sends nothing itself", { env: { NOMO_OUTBOX: "force" } }, async (sb) => {
  const r = await sb.run("cc-status", {
    stdin: { session_id: "s1", hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" },
  });

  expect(r.exitCode).toBe(0);
  expect(sb.file("outbox").mode).toBe("0700");
  const frames = sb.ls("outbox");
  expect(frames).toHaveLength(1);
  expect(frames[0]).toMatch(/^\d{13}-\d+-\d+\.json$/);
  const frame = sb.file(`outbox/${frames[0]}`);
  expect(frame.mode).toBe("0600");
  expectJson(frame.json(), {
    v: 1, sessionId: "s1", op: "update", prio: 0, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse",
    version: PLUGIN_VERSION, writtenAt: expect.any(Number), body: expect.any(Object),
  });
  expectJson(frame.json().body, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-TR-34", "the helper's LAN listener answers a sealed ping, and a bad op, under K_lan", async (sb) => {
  // K_lan for the test pairing is the `lan` vector's key (src/core/cc-e2e-test-vectors.json).
  expect(crypto.toHex(await crypto.lanKey(sb.phone.key, sb.phone.pairingId))).toBe("7a682e7a0a1164f46d87f4a5c9e0b57fee0b0a7357e123e7274971a631b5e0ea");
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence" } });
  await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json" });

  const ping = await sb.phone.lan("ping");
  expect(ping.status).toBe(200);
  expectJson(ping.reply, { v: 1, reqNonce: ping.nonce, ts: expect.any(Number), payload: { ok: true } });

  const bogus = await sb.phone.lan("bogus");
  expect(bogus.reply?.payload).toEqual({ ok: false, err: "bad-op" });
});

spec("BS-TR-50", "pair, the phone claims, pair wait completes the config with the phone's key and acks", { paired: false }, async (sb) => {
  const start = await sb.run("pair");
  expect(start.exitCode).toBe(0);
  expect(sb.file("config.json").json()).toHaveProperty("qrSecretB64");

  await sb.phone.claim({ deviceName: "Karrix's iPhone" });
  const wait = await sb.run("pair", { args: ["wait", "--timeout", "5"] });

  expect(wait.exitCode).toBe(0);
  expect(wait.stdout.trim().split("\n").at(-1)).toBe("Paired with Karrix's iPhone ✓");
  const config = sb.file("config.json");
  expect(config.mode).toBe("0600");
  expect(config.json()).toMatchObject({ url: sb.relay.url, pairingId: sb.phone.pairingId, e2eKeyB64: crypto.b64url(sb.phone.key) });
  expect(sb.file("pair.html").exists).toBe(false);
  const acks = sb.relay.find("POST /v1/cc/pair/ack");
  expect(acks).toHaveLength(1);
  expect(Object.keys(acks[0]!.headers)).toEqual(expect.arrayContaining(["x-cc-pairing", "x-cc-auth", "x-cc-version"]));
});
