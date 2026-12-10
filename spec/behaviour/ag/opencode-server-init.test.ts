// AG: OpenCode 1.x entry `server()` init (src/opencode/plugin.ts) — driven through the built plugin by
// opencode-driver.mjs (a stand-in OpenCode server process).
import { expect } from "bun:test";
import { join } from "node:path";
import { expectRecentMs, spec } from "../../harness";

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });

spec("BS-AG-285", "a paired 1.x server opens a row on the first busy, closes it on idle, and records the server pid", async (sb) => {
  const S = "ses_285";
  const t0 = Date.now();
  const go = join(sb.root, "tmp", "go");
  const run = sb.opencode({
    mode: "v1", serverUrl: sb.relay.url,
    steps: [ev("session.created", { info: { id: S, title: "Real", time: { created: 1700000000000 } } }), busy(S), ev("session.idle", { sessionID: S }), { waitFile: go }],
  });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 2 });
  const rec = sb.file(`sessions/${S}.json`).json(); // read before dispose ends (and deletes) the row
  sb.write(go, "");
  const { r, directory } = await run;

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  const events = sb.relay.events();
  expect(events.slice(0, 2).map((e) => e.op)).toEqual(["start", "done"]);
  expect(events[0].startedAt).toBe(1700000000000);
  const [start, done] = [await sb.phone.open(events[0].blob), await sb.phone.open(events[1].blob)];
  expect(start).toMatchObject({ status: "working", agent: "opencode", title: "Real" });
  expect(start.turnStartedAt).toBeGreaterThanOrEqual(Math.floor(t0 / 1000));
  expect(start.turnStartedAt).toBeLessThanOrEqual(Math.floor(Date.now() / 1000));
  expect(done).toMatchObject({ status: "done", turnStartedAt: start.turnStartedAt });

  expect(rec).toMatchObject({ pid: r.pid, agent: "opencode", transcript: "" });
  expect(rec.origin).toEqual({ hook_event_name: "opencode", cwd: directory, ppid: sb.parentPid });
  expect(sb.file("last-hook-opencode").text).toMatch(/^\d+$/);
  expectRecentMs(Number(sb.file("last-hook-opencode").text), t0);
  expect(sb.file("last-send").exists).toBe(true);
});

const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });

spec("BS-AG-314", "a 2.x setup() reports the host's controls first among the extra blob keys and drops other folders", async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_314";
  const turn = (sid: string) => [
    v2ev("session.created", { sessionID: sid, title: "T", model: { providerID: "anthropic", id: "claude-sonnet-4-5" } }, D),
    v2ev("session.execution.started", { sessionID: sid }),
    v2ev("session.execution.succeeded", { sessionID: sid }),
  ];
  await sb.opencode({
    mode: "v2",
    steps: [...turn(S), v2ev("session.created", { sessionID: "ses_else", title: "X" }, "/elsewhere"), v2ev("session.execution.started", { sessionID: "ses_else" }, "/elsewhere"), { sleep: 100 }],
  });
  const ours = sb.relay.events().filter((e) => e.sessionId === S);
  expect(ours.map((e) => e.op)).toEqual(["start", "done", "end"]);
  const [start, done] = [await sb.phone.open(ours[0].blob), await sb.phone.open(ours[1].blob)];
  expect(start).toMatchObject({ status: "working", model: "claude-sonnet-4-5", controls: ["reply", "interrupt", "denyNote"] });
  expect(done).toMatchObject({ status: "done", controls: ["reply", "interrupt", "denyNote"] });
  for (const blob of [start, done]) expect(Object.keys(blob).at(-1)).toBe("controls"); // appended last, first of the extras
  expect(sb.relay.events().filter((e) => e.sessionId === "ses_else")).toEqual([]);

  const S2 = "ses_314b";
  await sb.opencode({ mode: "v2", ctx: { get: false, prompt: false, interrupt: false }, steps: [...turn(S2).slice(0, 2), { sleep: 100 }] });
  const only = sb.relay.events().find((e) => e.sessionId === S2 && e.op === "start");
  expect((await sb.phone.open(only.blob)).controls).toEqual(["denyNote"]);
});

spec("BS-AG-302", "with no client the reply goes to serverUrl over HTTP; with neither, a prompt only paints needsAttention", { env: { NOMO_HOLD_POLL_MS: "100" } }, async (sb) => {
  const got: { path: string; type: string | null; body: string }[] = [];
  const go = join(sb.root, "tmp", "replied");
  const opencode = Bun.serve({
    port: 0, hostname: "127.0.0.1",
    async fetch(req) {
      got.push({ path: `${req.method} ${new URL(req.url).pathname}`, type: req.headers.get("content-type"), body: await req.text() });
      sb.write(go, "");
      return Response.json(true);
    },
  });
  try {
    const S = "ses_302";
    const ask = ev("permission.asked", { id: "per_1", sessionID: S, permission: "bash", patterns: ["ls"], metadata: { command: "ls" }, always: [] });
    const run = sb.opencode({ mode: "v1", serverUrl: `http://127.0.0.1:${opencode.port}`, steps: [ev("session.created", { info: { id: S } }), busy(S), ask, { waitFile: go }] });
    await sb.phone.answerNextDecision({ decision: "allow" });
    await run;
    expect(got).toEqual([{ path: "POST /permission/per_1/reply", type: "application/json", body: '{"reply":"once"}' }]);
  } finally {
    opencode.stop(true);
  }

  const T = "ses_302b";
  const ask = ev("permission.asked", { id: "per_2", sessionID: T, permission: "bash", patterns: ["ls"], metadata: { command: "ls" }, always: [] });
  // The stand-in OpenCode stays up until the relay has the needsAttention update. The repaint is decided when
  // the plugin's send chain reaches it: after a fixed 300 ms, a chain still busy with the start POST on a
  // loaded runner was overtaken by dispose, which ends the row, so the update was rightly never sent and no
  // wait after the run could see it (NOM-363: the relay had start, end).
  const shown = join(sb.root, "tmp", "shown");
  const run = sb.opencode({ mode: "v1", steps: [ev("session.created", { info: { id: T } }), busy(T), ask, { waitFile: shown }] });
  const attentionOf = () => sb.relay.events().filter((e) => e.sessionId === T && e.prio === 1);
  await sb.waitFor(() => attentionOf().length > 0 || null, { what: "the needsAttention update" });
  sb.write(shown, "");
  await run;
  const attention = attentionOf();
  expect(sb.relay.find("POST /v1/cc/decision").filter((q) => q.json.sessionId === T)).toEqual([]);
  expect(attention.map((e) => e.op)).toEqual(["update"]);
  expect((await sb.phone.open(attention[0].blob)).status).toBe("needsAttention");
});

spec("BS-AG-329", "with no machineName in the config the blob's machine is the hostname without .local (NOMO_TEST_HOSTNAME)", { machineName: null }, async (sb) => {
  const S = "ses_329";
  await sb.opencode({ mode: "v1", steps: [ev("session.created", { info: { id: S, title: "T" } }), busy(S), { sleep: 300 }] }, { env: { NOMO_TEST_HOSTNAME: "mac.local" } });
  const start = sb.relay.events().find((e) => e.sessionId === S && e.op === "start");

  expect(start).toBeDefined();
  expect((await sb.phone.open(start.blob)).machine).toBe("mac");
});
