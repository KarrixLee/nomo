// HK: Pairing completion — ledger GAP fills (checklist HK-119, HK-121): a code-path claim against a
// QR-only pending config, and whether a flushed stash attaches the helper.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const TAMPERED = "The phone's response could not be decrypted — the QR may have been tampered with. Run /nomo-cc:pair again.";
const wait = (sb: Sandbox) => sb.run("pair", { args: ["wait", "--timeout", "5"] });
const lastLine = (s: string) => s.trim().split("\n").at(-1);

spec("BS-HK-120", "a claim marked path:\"code\" against a QR-only pending config (no codeIkm) is tampered and writes nothing", { paired: false }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  const before = sb.file("config.json").text;
  expect(JSON.parse(before)).not.toHaveProperty("codeIkmB64");
  await sb.phone.claim();
  // The same claim, keyed off the QR secret, but saying it came through the one-time code.
  const claim = sb.relay.pairings.get(sb.phone.pairingId)!.claim!;
  claim.path = "code";

  const r = await wait(sb);
  expect(r.exitCode).toBe(1);
  expect(lastLine(r.stdout)).toBe(TAMPERED);
  expect(sb.file("config.json").text).toBe(before);
  expect(sb.relay.find("POST /v1/cc/pair/ack")).toEqual([]);

  // Control: the very same claim on the QR path completes.
  claim.path = "qr";
  expect((await wait(sb)).exitCode).toBe(0);
  expect(sb.file("config.json").json()).toHaveProperty("e2eKeyB64");
});

spec("BS-HK-121", "a flushed stash with no pid is POSTed but writes no record and starts no helper; a live one also starts the helper", { paired: false, helper: true, env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } }, async (sb) => {
  const blob = { status: "working", title: "Stashed turn", machine: "Test Mac", label: "proj", sid: "s1" };
  /** `pair` (spawning no helper itself), the stash, the claim, then `pair wait` with helpers allowed. */
  const pairWithStash = async (stash: Record<string, unknown>) => {
    expect((await sb.run("pair", { env: { NOMO_SKIP_WATCHDOG: "1" } })).exitCode).toBe(0);
    sb.write("pending-event.json", { sessionId: "s1", op: "update", prio: 0, blob, stashedAt: Date.now(), ...stash });
    await sb.phone.claim();
    expect((await wait(sb)).exitCode).toBe(0);
    expect(sb.file("pending-event.json").exists).toBe(false);
  };

  await pairWithStash({});
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["s1"]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
  await Bun.sleep(1000); // a detached helper would have written its pidfile by now
  expect(sb.helperProcesses()).toEqual([]);
  expect(sb.file("watchdog.pid").exists).toBe(false);

  await pairWithStash({ pid: sb.livePid() });
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["s1", "s1"]);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ pid: sb.livePid(), title: "Stashed turn" });
  await sb.waitFor(() => sb.helperProcesses().length > 0 && sb.file("watchdog.pid").exists, { what: "the helper the flush ensured", timeoutMs: 10_000 });
});
