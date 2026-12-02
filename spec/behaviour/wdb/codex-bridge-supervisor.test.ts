// WDB: Codex remote-input bridge supervisor — while paired and the Codex app-server control socket is
// missing, the helper says so once in the trace, tries `codex app-server daemon start` at most once per
// 5 minutes, and marks Codex blobs `cxbridge:down`. Unpaired, it never touches codex.
import { expect } from "bun:test";
import { crypto, spec } from "../../harness";

const bridgeOn = { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_POLL_MS: "100" };

spec("BS-WDB-38", "with no Codex daemon the helper starts one at most once per cooldown, names the outage once, and flags Codex blobs", async (sb) => {
  // A Codex row with a blank title gets a title-repair frame: a Codex blob sealed while the daemon is down.
  const rollout = sb.codexRollout("cx1", [{ type: "event_msg", payload: { type: "user_message", message: "Fix it" } }]);
  sb.record("cx1", { agent: "codex", title: "", ts: Date.now() - 60_000, transcript: rollout });
  const SCALE = 0.01; // NOMO_TIME_SCALE: the 300 s cooldown becomes 3 s
  const t0 = Date.now();
  await sb.helper.start({ env: { ...bridgeOn, NOMO_TIME_SCALE: String(SCALE) } });
  const repair = await sb.waitFor(() => sb.relay.find("POST /v1/cc/event").find((r) => r.json.sessionId === "cx1"), { what: "cx1's frame" });
  await Bun.sleep(Math.max(0, t0 + 500_000 * SCALE - Date.now())); // 50 sweeps over "8 minutes": two cooldown windows
  await sb.helper.stop();

  expect(sb.fakeCalls("codex")).toEqual([["app-server", "daemon", "start"], ["app-server", "daemon", "start"]]);
  const attempts = sb.trace("codex-daemon-start").filter((l) => l.outcome === "attempt");
  expect(attempts).toHaveLength(2);
  expect(attempts[1]!.ts - attempts[0]!.ts).toBeGreaterThanOrEqual(300_000 * SCALE);
  const down = sb.trace("codex-bridge-down");
  expect(down).toEqual([expect.objectContaining({ cause: "socket-unavailable", socket: "absent" })]);
  expect((await sb.phone.open(repair.json.blob)).dbg).toContain("cxbridge:down");

  // Unpaired (a pairing in progress keeps the helper looping): codex is never run.
  const pending = { pairingId: "fedcba9876543210fedcba9876543210", pcSecret: "pending-secret-0000000000000000" };
  await sb.relay.addPairing(pending.pairingId, pending.pcSecret, "pending");
  sb.write("config.json", { url: sb.relay.url, ...pending, qrSecretB64: crypto.b64url(crypto.randomBytes(16)), createdAt: Date.now() });
  await sb.helper.start({ env: bridgeOn });
  await sb.waitFor(() => sb.relay.find("GET /v1/cc/pair/status").length >= 3, { what: "three self-heal cycles" });
  await sb.helper.stop();
  expect(sb.fakeCalls("codex")).toHaveLength(2); // none since
});
