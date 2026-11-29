// AG: OpenCode event POST (src/opencode/state.ts `postOcEvent`) — the built plugin driven by opencode-driver.mjs.
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Env, type Sandbox } from "../../harness";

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

spec("BS-AG-298", "in free mode no frame is sent, the record is still written, and a done counts as delivered", async (sb) => {
  const S = "ses_298";
  sb.write("free-mode", String(Date.now()));
  const go = join(sb.root, "tmp", "go");
  const run = oc(sb, { mode: "v1", steps: [ev("session.created", { info: { id: S, title: "T" } }), busy(S), { sleep: 150 }, { waitFile: `${go}1` }, ev("session.idle", { sessionID: S }), { sleep: 150 }, { waitFile: go }] });
  await sb.waitFor(() => sb.file(`sessions/${S}.json`).exists, { what: "the working record" });
  expect(sb.file(`sessions/${S}.json`).json()).toMatchObject({ agent: "opencode", op: "start" });
  sb.write(`${go}1`, "");
  await sb.waitFor(() => sb.file(`sessions/${S}.json`).json().op === "done", { what: "the done record" });
  await Bun.sleep(200);
  const done = sb.file(`sessions/${S}.json`).json();
  sb.write(go, "");
  await run;
  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]);
  expect(done.donePending).toBeUndefined(); // settled: nothing is owed to a relay we were told not to use
});
