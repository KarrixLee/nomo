// AG: OpenCode approvals (src/opencode/approvals.ts) — the built plugin driven by opencode-driver.mjs.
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
const opened = (sessionID: string) => [ev("session.created", { info: { id: sessionID, title: "Work" } }), busy(sessionID)];
const FAST = { env: { NOMO_HOLD_POLL_MS: "100" } };
const bash = (id: string, sessionID: string) =>
  ev("permission.asked", { id, sessionID, permission: "bash", patterns: ["ls -la"], metadata: { command: "ls -la" }, always: ["ls *"] });

spec("BS-AG-301", "Always-allow replies `always`; a 1.x deny replies `reject` and drops the phone's note", FAST, async (sb) => {
  const S = "ses_301";
  const run = oc(sb, { mode: "v1", client: {}, steps: [...opened(S), bash("per_1", S), { waitCall: "post" }, bash("per_2", S), { waitCall: "post", count: 2 }] });
  await sb.phone.answerNextDecision({ decision: "allow_always" });
  await sb.phone.answerNextDecision({ decision: "deny", message: "use x" }, { count: 2 });
  const { calls } = await run;
  expect(calls.filter((c) => c.call === "post")).toEqual([
    { call: "post", url: "/permission/per_1/reply", body: { reply: "always" } },
    { call: "post", url: "/permission/per_2/reply", body: { reply: "reject" } },
  ]);
});

spec("BS-AG-311", "an unmapped permission names its patterns on the card; one with no patterns has no detail", FAST, async (sb) => {
  const S = "ses_311";
  await oc(sb, {
    mode: "v1", client: {},
    steps: [
      ...opened(S),
      ev("permission.asked", { id: "per_1", sessionID: S, permission: "external_directory", patterns: ["/Users/x/secrets", "/etc"], metadata: {}, always: [] }),
      ev("permission.asked", { id: "per_2", sessionID: S, permission: "doom_loop", patterns: [], metadata: {}, always: [] }),
      { sleep: 500 },
    ],
  });
  const cards = await Promise.all(sb.relay.find("POST /v1/cc/decision").map((q) => sb.phone.open(q.json.blob)));
  const byTool = Object.fromEntries(cards.map((c) => [c.permissionToolName, c]));
  expect(byTool.external_directory.permissionDetail).toBe("/Users/x/secrets /etc");
  expect(byTool.doom_loop).not.toHaveProperty("permissionDetail");
});

spec("BS-AG-303", "a 1.x question is a `question` card; the phone's answer, deny and bare allow map onto OpenCode's question calls", FAST, async (sb) => {
  const S = "ses_303";
  const q = (id: string) => ev("question.asked", { id, sessionID: S, questions: [{ question: "Pick a color", options: [{ label: "Red" }, { label: "Blue" }] }] });
  const go = join(sb.root, "tmp", "go");
  const run = oc(sb, { mode: "v1", client: {}, steps: [...opened(S), q("que_1"), { waitCall: "post" }, q("que_2"), { waitCall: "post", count: 2 }, q("que_3"), { waitFile: go }] });
  const card = await sb.phone.open((await sb.phone.answerNextDecision({ decision: "answer", answers: ["Red"] })).blob);
  await sb.phone.answerNextDecision({ decision: "deny" }, { count: 2 });
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 3 });
  await sb.waitFor(() => sb.trace("oc-no-reply", "permission-trace.log").length > 0, { what: "the bare allow ending without a reply" });
  sb.write(go, "");
  const { calls } = await run;

  expect(card.permissionToolName).toBe("question");
  expect(calls.filter((c) => c.call === "post")).toEqual([
    { call: "post", url: "/question/que_1/reply", body: { answers: [["Red"]] } },
    { call: "post", url: "/question/que_2/reject" },
  ]);
});

// BS-AG-313 is not landed: the row says every permission-trace line carries agent:"opencode", but the hold's
// own `start` line is {event:"start", …, agent:false} — runPermissionHook traces `agent: agentId.length > 0`
// (src/core/permission.ts:2031) and ocTrace spreads the event after its own agent key. Handed to the coordinator.
