// HD: Codex proxy transport — the websocket the helper speaks over `codex app-server proxy`'s stdio: the
// exact upgrade request, masked client frames, and dropping a connection that breaks the protocol.
import { expect } from "bun:test";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { spec, type Sandbox } from "../../harness";

const FAKE = join(import.meta.dir, "fake-codex.ts");

// The same stand-in as codex-question-relay.test.ts (cases import only the harness, so it is repeated).
/** The stand-in app-server (see fake-codex.ts): its daemon socket under a short CODEX_HOME (a unix socket
 *  path must stay under 104 bytes), a fake `codex` running its proxy, and what the helper sent it. */
async function codexAppServer(sb: Sandbox, script: Record<string, unknown>) {
  const dir = sb.path("~/fake-codex");
  sb.write(`${dir}/script.json`, script);
  const codexHome = `/tmp/nomo-cx-${Math.random().toString(36).slice(2, 10)}`;
  sb.fakeBin("codex", `[ "$1 $2" = "app-server proxy" ] && exec bun '${FAKE}' proxy\nexit 1`);
  void sb.exec([process.execPath, FAKE, "daemon", codexHome], { env: { NOMO_SPEC_FAKE_CODEX: dir }, timeoutMs: 600_000 });
  await sb.waitFor(() => existsSync(`${codexHome}/app-server-control/app-server-control.sock`) || null, { what: "the fake app-server socket" });
  const log = () => sb.file(`${dir}/log.jsonl`).text.split("\n").filter(Boolean).map((l) => JSON.parse(l));
  const received = () => log().filter((e) => e.kind === "recv").map((e) => e.msg);
  let sent = 0;
  return {
    env: { CODEX_HOME: codexHome, NOMO_SPEC_FAKE_CODEX: dir }, log, received,
    send: (msg: unknown) => { sb.write(`${dir}/send/${String(++sent).padStart(4, "0")}.json`, msg); },
    waitFor: (what: string, pred: (msg: any) => boolean) => sb.waitFor(() => received().find(pred), { what: `the app-server to receive ${what}`, timeoutMs: 15_000 }),
  };
}
/** One unmasked server frame, or a masked one (which a server must never send), as base64 for the stand-in. */
function serverFrame(opcode: number, payload: string, masked = false): { $raw: string } {
  const body = Buffer.from(payload);
  const mask = Buffer.from([1, 2, 3, 4]);
  const head = Buffer.from([0x80 | opcode, (masked ? 0x80 : 0) | body.length]);
  return { $raw: Buffer.concat(masked ? [head, mask, body.map((b, i) => b ^ mask[i % 4]!)] : [head, body]).toString("base64") };
}

spec("BS-HD-54", "the upgrade request is exact, client frames are masked, and a broken handshake or frame drops the connection", { timeoutMs: 45_000 }, async (sb) => {
  // Connection 1 answers with a wrong Sec-WebSocket-Accept; the rest complete the handshake.
  const app = await codexAppServer(sb, { connections: ["bad-accept", "ok"] });
  await sb.helper.start({ env: { ...app.env, NOMO_NO_SERVICES: "lan,activity,presence", NOMO_TIME_SCALE: "0.01" } });
  const spawned = () => app.log().filter((e) => e.kind === "spawn").map((e) => e.pid as number);
  const connected = (k: number) => sb.waitFor(() => {
    const pid = spawned()[k - 1];
    return pid !== undefined && app.log().some((e) => e.pid === pid && e.kind === "recv" && e.msg.method === "initialized") && pid;
  }, { what: `connection ${k} to finish its handshake`, timeoutMs: 15_000 });
  const of = (pid: number, kind: string) => app.log().filter((e) => e.pid === pid && e.kind === kind);

  const second = await connected(2);
  const first = spawned()[0]!;
  expect(sb.fakeCalls("codex").slice(0, 2)).toEqual([["app-server", "proxy"], ["app-server", "proxy"]]);
  const upgrade = of(first, "upgrade")[0]!.text as string;
  const m = /^GET \/ HTTP\/1\.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: ([A-Za-z0-9+/]{22}==)\r\n\r\n$/.exec(upgrade);
  expect(m).not.toBeNull();
  expect(Buffer.from(m![1]!, "base64")).toHaveLength(16);
  expect(of(second, "upgrade")[0]!.text).not.toBe(upgrade); // a fresh key per connection
  expect(of(first, "recv")).toEqual([]); // a bad accept: not one message was sent

  // Every client frame is a masked FIN text frame; initialize needs the 16-bit length form.
  const frames = of(second, "frame");
  expect(frames.every((f) => f.masked && f.fin && f.opcode === 1)).toBe(true);
  expect(frames[0]!.len).toBeGreaterThan(125);
  // A ping is answered with a masked pong carrying the same payload.
  app.send(serverFrame(0x9, "hi"));
  await sb.waitFor(() => of(second, "frame").find((f) => f.opcode === 0xa), { what: "the pong" });
  expect(of(second, "frame").find((f) => f.opcode === 0xa)).toMatchObject({ masked: true, payload: Buffer.from("hi").toString("hex") });

  // A masked server frame, then a binary one: each connection is dropped and a new one made.
  app.send(serverFrame(0x1, "{}", true));
  const third = await connected(3);
  app.send(serverFrame(0x2, "{}"));
  const fourth = await connected(4);
  expect(new Set([second, third, fourth]).size).toBe(3);

  // The proxy's stdout ending unbidden is the daemon's death: the helper tries to start it, and reconnects.
  app.send({ $endStdout: true });
  await connected(5);
  expect(sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server daemon start")).toHaveLength(1);
});
