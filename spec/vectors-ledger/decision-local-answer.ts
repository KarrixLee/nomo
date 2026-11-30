// localAnswerProbe (src/core/permission.ts, checklist HD-57) is stateful: one probe is built from
// (agent, toolName, transcriptPath) and then called once per entry of `reads`; call i's transcript read
// returns reads[i] (a string tail) or throws ({throws: message}). `expected.results` is what each call
// resolved to; `expected.readCalls` is every (path, maxBytes) the probe asked readTail for.
import { localAnswerProbe } from "../../src/core/permission";
import type { AgentKind } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

type Read = string | { throws: string };

const tail = (name: string) => JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "toolu_1", name }] } });
const answered = (pending: string) =>
  [pending, JSON.stringify({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "toolu_1" }] } })].join("\n");
const ASK_PENDING = tail("AskUserQuestion");
const ASK_ANSWERED = answered(ASK_PENDING);
const PLAN_PENDING = tail("ExitPlanMode");
const PLAN_ANSWERED = answered(PLAN_PENDING);
const ENOENT = { throws: "ENOENT" };

async function probe(name: string, agent: AgentKind, toolName: string, transcriptPath: string, reads: Read[]): Promise<LedgerRow> {
  const readCalls: Array<{ path: string; maxBytes: number }> = [];
  let i = 0;
  const run = localAnswerProbe(agent, toolName, transcriptPath, async (path, maxBytes) => {
    readCalls.push({ path, maxBytes });
    const r = reads[i++];
    if (typeof r !== "string") throw new Error(r.throws);
    return r;
  });
  const results: boolean[] = [];
  for (let n = 0; n < reads.length; n += 1) results.push(await run());
  return { name: `localAnswerProbe ${name}`, input: { agent, toolName, transcriptPath, reads }, expected: { results, readCalls } };
}

const T = "/tmp/t.jsonl";

const family: LedgerFamily = {
  source: "src/core/permission.ts localAnswerProbe (+ src/core/adapter.ts claudeTailPendingApproval on each tail)",
  note: "Input: the probe's (agent, toolName, transcriptPath) and one transcript read per call (string tail, or {throws}). Expected: each call's result and every readTail(path, maxBytes) request.",
  rows: async () => [
    await probe("pending then answered flips true", "claude", "AskUserQuestion", T, [ASK_PENDING, ASK_ANSWERED]),
    await probe("a first read already not pending never releases", "claude", "AskUserQuestion", T, [ASK_ANSWERED, ASK_ANSWERED]),
    await probe("unreadable transcript", "claude", "AskUserQuestion", T, [ENOENT]),
    await probe("throw after a pending read stays false", "claude", "AskUserQuestion", T, [ASK_PENDING, ENOENT]),
    await probe("a throw between pending and answered does not reset the latch", "claude", "AskUserQuestion", T, [ASK_PENDING, ENOENT, ASK_ANSWERED]),
    await probe("tool gate ExitPlanMode is watched", "claude", "ExitPlanMode", T, [PLAN_PENDING, PLAN_ANSWERED]),
    await probe("tool gate Bash never reads or releases", "claude", "Bash", T, [ASK_PENDING, ASK_ANSWERED]),
    await probe("disabled without a path", "claude", "AskUserQuestion", "", [ASK_PENDING, ASK_ANSWERED]),
    await probe("disabled for codex", "codex", "AskUserQuestion", T, [ASK_PENDING, ASK_ANSWERED]),
  ],
};
export default family;
