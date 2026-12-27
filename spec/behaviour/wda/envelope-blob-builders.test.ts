// WDA: Envelope / blob builders — what the helper's rebuilt blobs and re-sent envelopes carry: key
// order, the Codex dbg breadcrumb, Antigravity's surface, unknown agents, ambient plans, the live
// branch, and the heartbeat's key-rotation guard and question mark.
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const eventsFor = (sb: { relay: { events(): any[] } }, id: string) => sb.relay.events().filter((e) => e.sessionId === id);
/** A record whose done the hook wrote but never delivered: the helper re-posts a rebuilt done. */
const owedDone = { lastEvent: "done", op: "done", prio: 0, sentDone: true, donePending: true, ts: Date.now() - 60_000 };

async function gitRepo(sb: { path(p: string): string; exec(argv: string[], o?: object): Promise<{ exitCode: number | null }> }, branch: string) {
  const dir = sb.path("~/w/repo");
  expect((await sb.exec(["/bin/mkdir", "-p", dir])).exitCode).toBe(0);
  expect((await sb.exec(["git", "init", "-q", "-b", branch, dir])).exitCode).toBe(0);
  return dir;
}

spec("BS-WDA-37", "a rebuilt Codex done keeps the hook's key order and ends in dbg (cxbridge:down); Antigravity's ends in surface", async (sb) => {
  const repo = await gitRepo(sb, "main");
  const rollout = sb.codexRollout("cx", [
    { timestamp: new Date().toISOString(), type: "event_msg", payload: { type: "task_started" } },
    { timestamp: new Date().toISOString(), type: "event_msg", payload: { type: "turn_aborted" } },
  ]);
  sb.record("cx", {
    agent: "codex", title: "T", model: "gpt-5-codex", turnStartedAt: 1700000000, folderKey: "0123456789ab",
    cwd: repo, gitDir: `${repo}/.git`, transcript: rollout, lastEvent: "needsAttention", op: "update", prio: 1,
  });
  sb.record("agy", { agent: "antigravity", pid: await sb.deadPid(), title: "A", transcript: sb.path("~/.gemini/antigravity-cli/brain/c1/transcript.jsonl") });
  await sb.helper.sweepOnce({ env: quiet });

  const [cx] = eventsFor(sb, "cx");
  expect(cx).toMatchObject({ op: "done", prio: 0 });
  const blob = await sb.phone.open(cx.blob);
  expectJson(blob, {
    status: "done", title: "T", machine: TEST_PAIRING.machineName, label: "proj", agent: "codex", turnStartedAt: 1700000000,
    model: "gpt-5-codex", at: expect.any(Number), folderKey: "0123456789ab", branch: "main", sid: "cx", pluginVersion: PLUGIN_VERSION,
    outcome: "interrupted", dbg: expect.any(String),
  });
  expect(blob.dbg.startsWith(`${PLUGIN_VERSION} `)).toBe(true);
  expect(blob.dbg).toContain("ev:done cls:done");
  expect(blob.dbg.endsWith(" cxbridge:down")).toBe(true); // no Codex app-server socket in the sandbox

  const agyDone = eventsFor(sb, "agy").find((e) => e.op === "done");
  const agy = await sb.phone.open(agyDone.blob);
  expect(agy).toMatchObject({ status: "done", agent: "antigravity", surface: "cli" });
  expect(Object.keys(agy).at(-1)).toBe("surface");
});

spec("BS-WDA-38", "an unknown agent kind survives a rebuild verbatim; OpenCode's ambient plan rides the rebuilt done", async (sb) => {
  sb.record("fa", { agent: "futureagent", title: "F", ...owedDone });
  sb.record("oc", { agent: "opencode", title: "O", planFull: "1. read\n2. write", ...owedDone });
  sb.record("cl", { title: "C", planFull: "1. a one-shot proposal", ...owedDone });
  await sb.helper.sweepOnce({ env: quiet });

  const open = async (id: string) => sb.phone.open(eventsFor(sb, id).find((e) => e.op === "done").blob);
  expect(await open("fa")).toMatchObject({ status: "done", agent: "futureagent" });
  const oc = await open("oc");
  expect(oc).toMatchObject({ status: "done", agent: "opencode", plan: "1. read\n2. write" });
  const cl = await open("cl");
  expect(cl).not.toHaveProperty("plan");
  expect(cl).not.toHaveProperty("agent");
});

spec("BS-WDA-39", "a rebuilt blob reads the folder's branch live, so a checkout since the last hook reaches the phone", async (sb) => {
  const repo = await gitRepo(sb, "a");
  sb.record("s1", { title: "T", cwd: repo, gitDir: `${repo}/.git`, ...owedDone });
  sb.record("s2", { title: "T", ...owedDone }); // no pinned folder: no branch key at all
  expect((await sb.exec(["git", "-C", repo, "checkout", "-q", "-b", "b"])).exitCode).toBe(0);
  await sb.helper.sweepOnce({ env: quiet });

  const open = async (id: string) => sb.phone.open(eventsFor(sb, id).find((e) => e.op === "done").blob);
  expect((await open("s1")).branch).toBe("b");
  expect(await open("s2")).not.toHaveProperty("branch");
});

spec("BS-WDA-40", "a heartbeat never re-sends an old pairing's blob, and restates a question's mark unless a hold is live", async (sb) => {
  const old = await sb.phone.seal({ status: "working", title: "old key" }, new Uint8Array(32).fill(7));
  sb.record("rotated", { blob: old, pairingId: "ffffffffffffffffffffffffffffffff", ts: Date.now() - 6 * 60_000 });
  const question = { op: "update", prio: 1, lastEvent: "needsAttention", attentionKind: "userInput", ts: Date.now() - 6 * 60_000, sessionStartedAt: 1700000000000 };
  const blob = await sb.phone.seal({ status: "needsAttention", title: "Q" });
  sb.record("q", { ...question, blob });
  sb.record("qheld", { ...question, blob });
  sb.write("sessions/qheld.hold", { blob: "x", at: Date.now(), pid: sb.livePid() });
  await sb.helper.sweepOnce({ env: quiet });

  expect(eventsFor(sb, "rotated").filter((e) => e.blob === old)).toEqual([]);
  const [beat, ...more] = eventsFor(sb, "q");
  expect(more).toEqual([]);
  expectJson(beat, { v: 2, sessionId: "q", op: "update", prio: 1, ts: expect.any(Number), blob, startedAt: 1700000000000, attentionKind: "userInput" });
  const [heldBeat] = eventsFor(sb, "qheld");
  expectJson(heldBeat, { v: 2, sessionId: "qheld", op: "update", prio: 1, ts: expect.any(Number), blob, startedAt: 1700000000000 });
});
