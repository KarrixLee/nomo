// TR: `pair wait` and pairing completion (checklist TR-128…TR-136).
import { expect } from "bun:test";
import { crypto, spec } from "../../harness";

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
