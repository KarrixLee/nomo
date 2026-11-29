// AG: OpenCode plugin module shape and load (src/opencode/plugin.ts) — the built plugin driven by
// opencode-driver.mjs (a stand-in OpenCode server process).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, TEST_PAIRING, spec, type Env, type Sandbox } from "../../harness";

const DRIVER = join(import.meta.dir, "opencode-driver.mjs");
let seq = 0;
/** Run one OpenCode scenario (see opencode-driver.mjs) and return its exit and the host calls it logged. */
async function oc(sb: Sandbox, scenario: Record<string, unknown>, opts: { env?: Env; argv?: string[] } = {}) {
  const n = ++seq;
  const dir = join(sb.root, "tmp");
  const log = join(dir, `oc-${n}.calls.jsonl`);
  const directory = join(sb.root, "work", "api");
  mkdirSync(directory, { recursive: true });
  sb.write(join(dir, `oc-${n}.json`), { dist: join(PLUGIN, "dist", "opencode.js"), log, directory, ...scenario });
  const r = await sb.exec([process.execPath, DRIVER, join(dir, `oc-${n}.json`), ...(opts.argv ?? [])], { env: { BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0", ...opts.env }, timeoutMs: 60_000 });
  const calls: any[] = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  return { r, calls, directory };
}
const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });
const opened = (sessionID: string) => [ev("session.created", { info: { id: sessionID, title: "Work" } }), busy(sessionID)];

/** Every path under `dir`, recursively (directories end in /). */
function tree(dir: string, rel = ""): string[] {
  if (!existsSync(dir)) return [];
  return readdirSync(dir).sort().flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? [`${rel}${n}/`, ...tree(p, `${rel}${n}/`)] : [`${rel}${n}`];
  });
}

spec("BS-AG-283", "the module exports one default {id:'nomo', server, setup} and does no work on import", { paired: false }, async (sb) => {
  const before = tree(sb.home);
  const { r, calls } = await oc(sb, { mode: "import" });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(calls.find((c) => c.call === "init")).toEqual({
    call: "init", exportKeys: ["default"], id: "nomo", server: "function", setup: "function", defaultKeys: ["id", "server", "setup"],
  });
  expect(tree(sb.home)).toEqual(before);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-284", "unpaired, server() returns no event hook and setup() returns nothing and subscribes to nothing", { paired: false }, async (sb) => {
  const before = tree(sb.home);
  const v1 = await oc(sb, { mode: "v1", steps: [...opened("ses_284")] });
  const v2 = await oc(sb, { mode: "v2", steps: [{ sleep: 50 }] });
  const empty = await oc(sb, { mode: "v2", setupArg: "empty" });
  const undef = await oc(sb, { mode: "v2", setupArg: "undefined" });

  expect(v1.calls.find((c) => c.call === "init")).toEqual({ call: "init", hookKeys: [] });
  for (const run of [v2, empty, undef]) {
    expect(run.calls.find((c) => c.call === "init")).toEqual({ call: "init", setupReturns: "undefined" });
    expect(run.calls.filter((c) => c.call === "subscribe")).toEqual([]);
  }
  for (const { r } of [v1, v2, empty, undef]) expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(tree(sb.home)).toEqual(before);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-299", "event POSTs carry the pairing, auth, plugin version and approvals headers, and give up at 2 s", async (sb) => {
  const S = "ses_299";
  await oc(sb, { mode: "v1", steps: opened(S) });
  sb.write("no-hold", "");
  await oc(sb, { mode: "v1", steps: opened("ses_299b") });
  const [on, off] = sb.relay.find("POST /v1/cc/event").filter((q) => q.json.op === "start");
  const pluginVersion = JSON.parse(readFileSync(join(PLUGIN, ".claude-plugin", "plugin.json"), "utf8")).version;
  expect(pluginVersion).toBe(PLUGIN_VERSION);
  expect(on!.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret,
    "x-cc-version": pluginVersion, "x-cc-approvals": "on",
  });
  expect(off!.headers["x-cc-approvals"]).toBe("off");

  // A relay that answers after 3 s: the POST is abandoned at ~2 s and the frame counts as undelivered,
  // so the very next identical busy is sent again.
  const slow = "ses_299c";
  let first = true;
  sb.relay.on("POST /v1/cc/event", (q) => (q.json.sessionId === slow && first ? ((first = false), { delayMs: 3000 }) : undefined));
  await oc(sb, { mode: "v1", steps: [...opened(slow), { sleep: 2600 }, busy(slow), { sleep: 200 }] });
  const sent = sb.relay.find("POST /v1/cc/event").filter((q) => q.json.sessionId === slow);
  expect(sent.map((q) => q.json.op)).toEqual(["start", "update", "end"]); // the identical busy is sent again
  expect((await sb.phone.open(sent[1]!.json.blob)).status).toBe("working");
  expect(sent[0]!.abortedAt! - sent[0]!.at).toBeGreaterThanOrEqual(1900);
  expect(sent[0]!.abortedAt! - sent[0]!.at).toBeLessThan(2900);
});

spec("BS-AG-312", "a full answered hold adds no process listener, and the host keeps its own SIGINT", { env: { NOMO_HOLD_POLL_MS: "100" } }, async (sb) => {
  const S = "ses_312";
  const ask = ev("permission.asked", { id: "per_1", sessionID: S, permission: "bash", patterns: ["ls"], metadata: { command: "ls" }, always: [] });
  const run = oc(sb, { mode: "v1", client: {}, steps: [...opened(S), { listeners: "before" }, ask, { waitCall: "post" }, { sleep: 300 }, { listeners: "after" }, { sigint: true }] });
  await sb.phone.answerNextDecision({ decision: "allow" });
  const { r, calls } = await run;

  const counts = Object.fromEntries(calls.filter((c) => c.call === "listeners").map((c) => [c.label, c.counts]));
  expect(counts.after).toEqual(counts.before);
  expect(counts.before).toEqual(counts.boot);
  expect(calls.filter((c) => c.call === "sigint")).toHaveLength(1); // the host's handler ran…
  expect(calls.at(-1)).toEqual({ call: "exit" }); // …and the process was not ended by plugin code
  expect(r.exitCode).toBe(0);
});
