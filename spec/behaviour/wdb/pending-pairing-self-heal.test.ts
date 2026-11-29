// WDB: Pending-pairing self-heal (unpaired loop) — a pairing left half-done keeps the helper checking it;
// once the QR's 10 minutes are up, or the relay no longer knows it, the pending config and pairing page go.
import { expect } from "bun:test";
import { crypto, type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" };
const PENDING = { pairingId: "fedcba9876543210fedcba9876543210", pcSecret: "pending-secret-0000000000000000" };

/** A pending config.json (pairing started, phone not yet scanned) and its pairing page. */
function pendingPairing(sb: Sandbox, createdAt: number): void {
  sb.write("config.json", { url: sb.relay.url, ...PENDING, qrSecretB64: crypto.b64url(crypto.randomBytes(16)), createdAt });
  sb.write("pair.html", "<html>QR</html>");
}

spec("BS-WDB-30", "an expired or forgotten pending pairing is cleaned up; a refused status check stops the helper and keeps it", { paired: false }, async (sb) => {
  const left = () => ["config.json", "pair.html"].filter((f) => sb.file(f).exists);

  pendingPairing(sb, Date.now() - 11 * 60_000);
  let r = await sb.run("cc-watchdog", { env: quiet });
  expect(r.exitCode).toBe(0);
  expect(left()).toEqual([]);
  expect(sb.relay.find("GET /v1/cc/pair/status")).toEqual([]); // expired: not even asked

  pendingPairing(sb, Date.now()); // the relay has never heard of it → gone
  r = await sb.run("cc-watchdog", { env: quiet });
  expect(r.exitCode).toBe(0);
  expect(sb.relay.find("GET /v1/cc/pair/status").map((q) => q.status)).toEqual([404]);
  expect(left()).toEqual([]);

  pendingPairing(sb, Date.now());
  sb.relay.on("GET /v1/cc/pair/status", { status: 403, json: { error: "forbidden" } });
  r = await sb.run("cc-watchdog", { env: quiet });
  expect(r.exitCode).toBe(0);
  expect(left()).toEqual(["config.json", "pair.html"]);
  expect(sb.file("watchdog.pid").exists).toBe(false);
});
