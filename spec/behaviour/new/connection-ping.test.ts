// NEW (NOM-293): the connection-test ping. The phone seals {kind:"ping", ts, nonce} like any command and
// sends it through the worker's command queue (and/or the LAN). The helper checks it like every command
// (tag, freshness, replay, a 10-a-minute budget), does nothing else, and answers with a sealed pong
// {nonce, recvAt, via} on POST /v1/cc/pong, which the phone reads back to time the real delivery.
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" };
const withLan = { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" };
const commandLines = (sb: Sandbox) => sb.trace("focus-terminal");
const ping = (sb: Sandbox, nonce: string, extra: Record<string, unknown> = {}) => sb.phone.seal({ kind: "ping", ts: Date.now(), nonce, ...extra });

let triggers = 0;
/** The worker hands queued commands to the next watchdog POST; a dead row makes that POST at once. */
async function deliverLive(sb: Sandbox, commands: [id: string, blob: string][], total: number): Promise<void> {
  for (const [id, blob] of commands) sb.relay.queueCommand(blob, id);
  sb.record(`trigger-${++triggers}`, { pid: await sb.deadPid() });
  await sb.waitFor(() => commandLines(sb).length >= total, { what: `${total} command trace lines` });
}

spec("BS-NEW-2930", "a ping on the worker is answered on the helper's next contact with one sealed pong {nonce, recvAt, via:relay}, and nothing else happens", async (sb) => {
  sb.record("s1", { lastEvent: "working", op: "update" });
  await sb.helper.start({ env: quiet });
  const t0 = Date.now();
  await deliverLive(sb, [["c1", await ping(sb, "p1")], ["c2", await ping(sb, "p2", { sessionId: "s1" })]], 2);
  const pong = await sb.relay.waitFor("POST /v1/cc/pong", { answered: true });
  await sb.waitFor(() => sb.trace("pong").length > 0, { what: "the pong POST's trace line" });
  await Bun.sleep(300); // a few more sweeps: no second pong

  const carrier = sb.relay.find("POST /v1/cc/event").find((p) => (p.reply as any)?.commands)!;
  expect(pong.at).toBeGreaterThanOrEqual(carrier.answeredAt!); // answered on the contact that carried it
  expect(sb.relay.find("POST /v1/cc/pong")).toHaveLength(1);
  expect(pong.status).toBe(200);
  expect(Object.keys(pong.json)).toEqual(["blob"]);
  expect(Object.keys(pong.headers)).toEqual(expect.arrayContaining(["content-type", "x-cc-pairing", "x-cc-auth", "x-cc-version"]));
  expect(pong.headers).not.toHaveProperty("x-cc-role");
  const plain = JSON.parse(await sb.phone.openText(pong.json.blob));
  expect(Object.keys(plain)).toEqual(["nonce", "recvAt", "via"]);
  expect(plain).toMatchObject({ nonce: "p1", via: "relay" });
  expect(plain.recvAt).toBeGreaterThanOrEqual(t0);
  expect(plain.recvAt).toBeLessThanOrEqual(pong.at);

  const lines = commandLines(sb);
  expect(lines.map((t) => [t.id, t.kind, t.result])).toEqual([["c1", "ping", "pong"], ["c2", undefined, "malformed"]]);
  expect(lines[0]).not.toHaveProperty("sessionId");
  expect(sb.trace("pong")).toEqual([expect.objectContaining({ id: "c1", status: 200 })]);
  // No flag, receipt, hold or any other marker: only session records.
  expect(sb.ls("sessions").filter((n) => !n.endsWith(".json"))).toEqual([]);
});

spec("BS-NEW-2931", "a LAN ping gets the same pong (via:lan) at once, and its worker twin reads as a replay: one pong in all", async (sb) => {
  await sb.helper.start({ env: withLan });
  await sb.lanReady();
  const blob = await ping(sb, "p1");

  const lan = await sb.phone.lan("command", { blob });
  expect(lan.reply?.payload).toEqual({ ok: true });
  const pong = await sb.relay.waitFor("POST /v1/cc/pong", { answered: true, timeoutMs: 2000 });
  expect(JSON.parse(await sb.phone.openText(pong.json.blob))).toMatchObject({ nonce: "p1", via: "lan" });

  await deliverLive(sb, [["c1", blob]], 2);
  await Bun.sleep(300);
  expect(commandLines(sb).map((t) => [t.id, t.result])).toEqual([[`lan:${lan.nonce}`, "pong"], ["c1", "replay"]]);
  expect(sb.relay.find("POST /v1/cc/pong")).toHaveLength(1);
});
