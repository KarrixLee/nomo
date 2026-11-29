// HD: Codex remote-input bridge — the helper's connection to the shared Codex app-server: the handshake,
// subscribing every loaded thread, and retiring phone cards the app-server or a shutdown made stale.
import { expect } from "bun:test";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, spec, type Sandbox } from "../../harness";

const FAKE = join(import.meta.dir, "fake-codex.ts");
const T = "thread-1";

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
const userInput = (id: number, question: string, autoResolutionMs: number | null) => ({
  method: "item/tool/requestUserInput", id,
  params: {
    threadId: T, turnId: "turn-1", itemId: `item-${id}`, autoResolutionMs,
    questions: [{ id: "q1", header: "Pick", question, isOther: false, isSecret: false, options: [{ label: "A", description: "" }, { label: "B", description: "" }] }],
  },
});

spec("BS-HD-53", "the bridge introduces itself, then subscribes every loaded thread page by page (never history)", { timeoutMs: 30_000 }, async (sb) => {
  const app = await codexAppServer(sb, { loaded: [[T, "thread-2"], ["thread-3"]] });
  await sb.helper.start({ env: { ...app.env, NOMO_NO_SERVICES: "lan,activity,presence" } });
  await app.waitFor("thread/resume thread-3", (m) => m.method === "thread/resume" && m.params?.threadId === "thread-3");

  const wire = app.received().slice(0, 7).map((m) => JSON.stringify(m));
  expect(wire).toEqual([
    JSON.stringify({ method: "initialize", id: 1, params: { clientInfo: { name: "nomo", title: "Nomo Remote Input", version: PLUGIN_VERSION }, capabilities: { experimentalApi: true, requestAttestation: false } } }),
    '{"method":"initialized"}',
    '{"method":"thread/loaded/list","id":2,"params":{"cursor":null,"limit":100}}',
    `{"method":"thread/resume","id":3,"params":{"threadId":"${T}"}}`,
    '{"method":"thread/resume","id":4,"params":{"threadId":"thread-2"}}',
    '{"method":"thread/loaded/list","id":5,"params":{"cursor":"p1","limit":100}}',
    '{"method":"thread/resume","id":6,"params":{"threadId":"thread-3"}}',
  ]);
  expect(app.received().some((m) => m.method === "thread/list" || "jsonrpc" in m)).toBe(false);
  expect(sb.fakeCalls("codex")[0]).toEqual(["app-server", "proxy"]);
});

spec("BS-HD-56", "a question the app-server auto-resolves, or a helper shutting down, retires the phone card", { timeoutMs: 40_000 }, async (sb) => {
  sb.record(T, { agent: "codex", label: "proj", op: "update", prio: 1, lastEvent: "needsAttention" });
  const app = await codexAppServer(sb, { loaded: [[T]] });
  const helper = await sb.helper.start({ env: { ...app.env, NOMO_NO_SERVICES: "lan,activity,presence", NOMO_HOLD_POLL_MS: "100" } });
  await app.waitFor(`thread/resume ${T}`, (m) => m.method === "thread/resume");

  // app-server drops the prompt after autoResolutionMs; the helper mirrors that deadline locally.
  app.send(userInput(7, "Timed?", 2_000));
  const timed = await sb.relay.waitFor("POST /v1/cc/decision");
  const retired = await sb.relay.waitFor("POST /v1/cc/decision/resolve", { timeoutMs: 8_000 });
  expect(retired.json).toEqual({ requestId: timed.json.requestId });
  expect(retired.at - timed.at).toBeGreaterThanOrEqual(1_800);
  expect(retired.at - timed.at).toBeLessThan(4_000);

  // A live card when the helper is stopped: its resolve goes out before the helper exits.
  app.send(userInput(8, "Live?", null));
  const live = await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  await sb.waitFor(() => sb.file(`sessions/${T}.hold`).exists || null, { what: "the live hold" });
  const stopped = await sb.helper.stop();
  expect(stopped?.pid).toBe(helper.pid);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((r) => r.json.requestId)).toEqual([timed.json.requestId, live.json.requestId]);
});
