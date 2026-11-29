// HK: Pending-pairing stash (no completed config) — while a QR is on screen the hook stashes its
// plaintext event for the pairing completer; otherwise an unpaired machine stays inert.
import { expect } from "bun:test";
import { crypto, expectJson, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

/** A pending (QR on screen, not yet claimed) config.json. */
function writePendingConfig(sb: Sandbox, qrSecretBytes = 16) {
  sb.write("config.json", {
    url: sb.relay.url, pairingId: TEST_PAIRING.pairingId, pcSecret: TEST_PAIRING.pcSecret,
    qrSecretB64: crypto.b64url(new Uint8Array(qrSecretBytes).fill(7)), machineName: "Test Mac",
  });
}

const stop = { session_id: "s1", hook_event_name: "Stop", cwd: "/tmp/p", transcript_path: "" };

spec("BS-HK-12", "mid-pairing, a Stop is stashed 0600 as plaintext for the completer; nothing is posted or tracked", { paired: false }, async (sb) => {
  writePendingConfig(sb);
  const t0 = Date.now();
  const r = await sb.run("cc-status", { stdin: stop });

  expect(r.exitCode).toBe(0);
  const stash = sb.file("pending-event.json");
  expect(stash.mode).toBe("0600");
  const s = stash.json();
  expectJson(s, {
    sessionId: "s1", op: "done", prio: 0,
    blob: {
      status: "done", title: "", machine: "Test Mac", label: "p", at: expect.any(Number),
      folderKey: expect.stringMatching(/^[0-9a-f]{12}$/), sid: "s1", pluginVersion: PLUGIN_VERSION,
    },
    stashedAt: expect.any(Number), pid: process.pid, // the hook's parent: here, the test runner
  });
  expect(s.stashedAt).toBeGreaterThanOrEqual(t0);
  expect(s.blob.at).toBe(Math.floor(s.stashedAt / 1000));
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-HK-13", "mid-pairing, an end or an ignored event stashes nothing; a malformed pending config is inert", { paired: false }, async (sb) => {
  writePendingConfig(sb);
  await sb.run("cc-status", { stdin: { ...stop, hook_event_name: "SessionEnd" } });
  await sb.run("cc-status", { stdin: { ...stop, hook_event_name: "Notification", notification_type: "idle_prompt", message: "Claude is waiting for your input" } });
  expect(sb.file("pending-event.json").exists).toBe(false);

  writePendingConfig(sb, 15); // qrSecretB64 must decode to exactly 16 bytes
  await sb.run("cc-status", { stdin: stop });
  expect(sb.file("pending-event.json").exists).toBe(false);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});
