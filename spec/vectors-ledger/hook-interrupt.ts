// clearsInterruptFlag: which events retire a pending phone interrupt (a turn start or end), and the Stop
// that is not a turn end (a background subagent still in flight) which keeps it.
import { clearsInterruptFlag } from "../../src/core/hook";
import type { LedgerFamily } from "../gen-vectors-ledger";

const subagent = (status: string) => ({ background_tasks: [{ type: "subagent", status }] });

const family: LedgerFamily = {
  source: "src/core/hook.ts clearsInterruptFlag(hookName, input)",
  note: "expected clears = the hook deletes sessions/<id>.interrupt.",
  rows: () => ([
    ["prompt", "UserPromptSubmit", {}],
    ["stop", "Stop", {}],
    ["stop failure", "StopFailure", {}],
    ["session end", "SessionEnd", {}],
    ["stop with a running subagent", "Stop", subagent("running")],
    ["stop with a pending subagent", "Stop", subagent("pending")],
    ["stop with a completed subagent", "Stop", subagent("completed")],
    ["stop with an empty background list", "Stop", { background_tasks: [] }],
    ["stop failure with a running subagent", "StopFailure", subagent("running")],
    ["pre tool use", "PreToolUse", {}],
    ["post tool use", "PostToolUse", {}],
    ["post tool use failure", "PostToolUseFailure", {}],
  ] as const).map(([name, hookName, input]) => ({
    name: `clearsInterruptFlag ${name}`, input: { hookName, input }, expected: { clears: clearsInterruptFlag(hookName, { ...input }) },
  })),
};
export default family;
