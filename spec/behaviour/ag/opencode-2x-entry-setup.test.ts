// AG: OpenCode 2.x entry `setup()` (src/opencode/plugin.ts) — the built plugin driven by opencode-driver.mjs.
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
const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });

spec("BS-AG-318", "a session first met mid-flight is looked up once: ours opens a row, a subagent, another folder or an unknown id does not", async (sb) => {
  const D = join(sb.root, "work", "api");
  const infos = {
    ses_ours: { id: "ses_ours", title: "Old work", location: { directory: D }, time: { created: 1700000000000 } },
    ses_sub: { id: "ses_sub", parentID: "ses_ours", title: "sub", location: { directory: D } },
    ses_far: { id: "ses_far", title: "far", location: { directory: "/elsewhere" } },
  };
  const started = (sid: string) => v2ev("session.execution.started", { sessionID: sid });
  for (const wrap of [false, true]) {
    const { calls } = await oc(sb, {
      mode: "v2", ctx: { get: infos, wrap },
      steps: [started("ses_ours"), started("ses_sub"), started("ses_far"), started("ses_nope"), started("ses_ours"), started("ses_sub"), started("ses_far"), { sleep: 200 }],
    });
    expect([wrap, calls.filter((c) => c.call === "get").map((c) => c.sessionID).sort()]).toEqual([wrap, ["ses_far", "ses_nope", "ses_ours", "ses_sub"]]);
  }
  const bySession = (sid: string) => sb.relay.events().filter((e) => e.sessionId === sid);
  for (const sid of ["ses_sub", "ses_far", "ses_nope"]) expect([sid, bySession(sid)]).toEqual([sid, []]);
  const ours = bySession("ses_ours");
  expect(ours.map((e) => e.op)).toEqual(["start", "end", "start", "end"]); // one row per run (bare Info, then {data})
  for (const e of ours.filter((x) => x.op === "start")) {
    expect(e.startedAt).toBe(1700000000000);
    expect((await sb.phone.open(e.blob)).title).toBe("Old work");
  }
});

spec("BS-AG-319", "a stream that fails is subscribed again after a second; cleanup aborts it and still ends the rows", async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_319";
  const { calls } = await oc(sb, {
    mode: "v2", ctx: { subscribe: "throwFirst" },
    steps: [{ sleep: 1400 }, v2ev("session.created", { sessionID: S, title: "T" }, D), v2ev("session.execution.started", { sessionID: S }), { sleep: 200 }],
  });
  const subs = calls.filter((c) => c.call === "subscribe");
  expect(subs.map((c) => c.n)).toEqual([1, 2]);
  expect(subs[1].at - subs[0].at).toBeGreaterThanOrEqual(1000);
  const aborted = calls.find((c) => c.call === "aborted");
  expect(aborted).toBeDefined();
  expect(calls.filter((c) => c.call === "subscribe" && c.at > aborted.at)).toEqual([]);
  expect(sb.relay.events().filter((e) => e.sessionId === S).map((e) => e.op)).toEqual(["start", "end"]);
});

spec("BS-AG-321", "a phone Interrupt flag is consumed: fresh interrupts once, stale or unreadable is dropped, no interrupt is `unsupported`", async (sb) => {
  const D = join(sb.root, "work", "api");
  const opened = (sid: string) => [v2ev("session.created", { sessionID: sid, title: "T" }, D), v2ev("session.execution.started", { sessionID: sid })];
  sb.write("sessions/ses_fresh.oc-interrupt", { at: Date.now() });
  sb.write("sessions/ses_stale.oc-interrupt", { at: Date.now() - 121_000 });
  sb.write("sessions/ses_junk.oc-interrupt", "nope");
  const { calls } = await oc(sb, { mode: "v2", steps: [...opened("ses_fresh"), ...opened("ses_stale"), ...opened("ses_junk"), { sleep: 2500 }] });
  expect(calls.filter((c) => c.call === "interrupt").map((c) => c.input)).toEqual([{ sessionID: "ses_fresh" }]);

  sb.write("sessions/ses_noint.oc-interrupt", { at: Date.now() });
  const without = await oc(sb, { mode: "v2", ctx: { interrupt: false }, steps: [...opened("ses_noint"), { sleep: 2500 }] });
  expect(without.calls.filter((c) => c.call === "interrupt")).toEqual([]);

  expect(sb.ls("sessions").filter((n) => n.endsWith(".oc-interrupt"))).toEqual([]);
  const results = Object.fromEntries(sb.trace("oc-interrupt", "permission-trace.log").map((t) => [t.sessionId, t.result]));
  expect(results).toEqual({ ses_fresh: "interrupted", ses_stale: "stale", ses_junk: "stale", ses_noint: "unsupported" });
});
