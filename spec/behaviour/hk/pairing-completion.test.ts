// HK: Pairing completion (shared by `pair wait` and the watchdog self-heal) — what a claimed, tampered or
// vanished pairing leaves on disk, and the flush of the event stashed while the QR was on screen.
import { expect } from "bun:test";
import { crypto, expectJson, type Sandbox, spec } from "../../harness";

/** Start a fresh pairing (`pair`); returns the pending config it wrote. */
async function startPairing(sb: Sandbox) {
  expect((await sb.run("pair")).exitCode).toBe(0);
  const pending = sb.file("config.json").json();
  expect(pending).toHaveProperty("qrSecretB64");
  return pending;
}
/** The phone claims the LATEST pending pairing by scripting /pair/status (`phone.claim` only knows the
 *  first /pair/start of a sandbox). `wrongKey` seals the claim under a secret other than the QR's. */
async function claimLatest(sb: Sandbox, o: { suspended?: boolean; wrongKey?: boolean } = {}) {
  const start = sb.relay.find("POST /v1/cc/pair/start").at(-1)!.json;
  const ikm = o.wrongKey ? crypto.randomBytes(16) : crypto.fromB64url(sb.file("config.json").json().qrSecretB64);
  const c = await crypto.phoneClaim({ pairingId: start.pairingId, pcEphPubB64url: start.pcEphPub, ikm, deviceName: "Test iPhone" });
  sb.relay.on("GET /v1/cc/pair/status", {
    json: { state: "claimed", phoneNonce: c.phoneNonce, deviceNameEnc: c.deviceNameEnc, phoneEphPub: c.phoneEphPub, path: "qr", suspended: o.suspended ?? false },
  });
}
const wait = (sb: Sandbox) => sb.run("pair", { args: ["wait", "--timeout", "5"] });
const lastLine = (s: string) => s.trim().split("\n").at(-1);

spec("BS-HK-58", "a claimed pairing completes config.json (0600), clears pair.html and Devin grants, sets the tier, and acks", { paired: false }, async (sb) => {
  const pending = await startPairing(sb);
  sb.write("sessions/old.devin-allow", "{}");
  sb.write("sessions/other.devin-allow", "{}");
  sb.write("free-mode", String(Date.now())); // left over from an earlier free pairing
  await sb.phone.claim();
  const done = await wait(sb);

  expect(done.exitCode).toBe(0);
  const config = sb.file("config.json");
  expect(config.mode).toBe("0600");
  expectJson(config.json(), {
    url: pending.url, pairingId: pending.pairingId, pcSecret: pending.pcSecret, e2eKeyB64: crypto.b64url(sb.phone.key),
    ...(pending.machineName ? { machineName: pending.machineName } : {}),
  });
  expect(sb.file("pair.html").exists).toBe(false);
  expect(sb.ls("sessions").filter((f) => f.endsWith(".devin-allow"))).toEqual([]);
  expect(sb.file("free-mode").exists).toBe(false); // a Pro claim clears the marker
  const acks = sb.relay.find("POST /v1/cc/pair/ack");
  expect(acks).toHaveLength(1);
  const { "x-cc-pairing": pairingHdr, "x-cc-auth": auth, "x-cc-version": version } = acks[0]!.headers;
  expect([pairingHdr, auth, typeof version]).toEqual([pending.pairingId, pending.pcSecret, "string"]);

  // A free (suspended) claim marks free mode from the very first hook.
  await startPairing(sb);
  await claimLatest(sb, { suspended: true });
  expect((await wait(sb)).exitCode).toBe(0);
  expect(Number(sb.file("free-mode").text)).toBeGreaterThan(0);

  // A claim sealed under the wrong key fails the device-name gate: tampered, nothing written.
  const tampered = await startPairing(sb);
  await claimLatest(sb, { wrongKey: true });
  const refused = await wait(sb);
  expect(refused.exitCode).toBe(1);
  expect(lastLine(refused.stdout)).toContain("could not be decrypted");
  expect(sb.file("config.json").json()).toEqual(tampered);

  // The worker no longer knows the pairing (404): gone, and the stale pending config is removed.
  await startPairing(sb);
  sb.relay.on("GET /v1/cc/pair/status", { status: 404, json: { error: "not found" } });
  const gone = await wait(sb);
  expect(gone.exitCode).toBe(1);
  expect(lastLine(gone.stdout)).toContain("expired or was removed");
  expect(sb.file("config.json").exists).toBe(false);
});

spec("BS-HK-59", "completion flushes the stashed event as a sealed POST and tracks it; a stale or dead-pid stash is dropped", { paired: false }, async (sb) => {
  // The hook itself stashes while pairing is pending; its pid (the hook's parent) is this live runner.
  await startPairing(sb);
  await sb.run("codex-status", { stdin: { session_id: "c1", turn_id: "t1", hook_event_name: "UserPromptSubmit", prompt: "Fix the parser", cwd: "/tmp/p", transcript_path: "" } });
  const stash = sb.file("pending-event.json").json();
  expect(stash).toMatchObject({ sessionId: "c1", op: "update", pid: process.pid, blob: { agent: "codex", title: "Fix the parser" } });
  await sb.phone.claim();
  expect((await wait(sb)).exitCode).toBe(0);

  const [env] = sb.relay.events();
  expectJson(env, { v: 2, sessionId: "c1", op: "update", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  expectJson(await sb.phone.open(env.blob), stash.blob);
  const rec = sb.file("sessions/c1.json");
  expect(rec.mode).toBe("0600");
  expectJson(rec.json(), {
    pid: process.pid, machine: stash.blob.machine, label: "p", ts: expect.any(Number), lastEvent: "working", sentDone: false,
    op: "update", prio: 0, blob: env.blob, agent: "codex", title: "Fix the parser", pairingId: sb.phone.pairingId,
  });
  expect(sb.file("pending-event.json").exists).toBe(false);

  // Too old, or its session's process is gone: deleted without a POST or a record.
  for (const stale of [{ stashedAt: Date.now() - 600_000 }, { pid: await sb.deadPid() }]) {
    await startPairing(sb);
    sb.write("pending-event.json", { ...stash, sessionId: "ghost", stashedAt: Date.now(), ...stale });
    await claimLatest(sb);
    expect((await wait(sb)).exitCode).toBe(0);
    expect(sb.file("pending-event.json").exists).toBe(false);
    expect(sb.file("sessions/ghost.json").exists).toBe(false);
  }
  expect(sb.relay.events()).toHaveLength(1);
});
