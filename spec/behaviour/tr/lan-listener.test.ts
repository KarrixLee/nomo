// TR: LAN listener — HTTP server and envelope (checklist TR-60…TR-76).
import { expect } from "bun:test";
import { crypto, expectJson, spec } from "../../harness";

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
