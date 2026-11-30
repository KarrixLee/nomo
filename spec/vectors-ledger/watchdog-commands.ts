// extractCommands (src/entries/cc-watchdog.ts): the opaque shape check of a /cc/event response's optional
// `commands` key. Inputs mirror src/entries/cc-watchdog.test.ts.
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { commandIsFresh, COMMAND_FUTURE_SKEW_MS, COMMAND_TTL_MS, extractCommands } from "../../src/entries/cc-watchdog";

const family: LedgerFamily = {
  source: "src/entries/cc-watchdog.ts (extractCommands, commandIsFresh)",
  note: "input.body is the parsed response body (any JSON value; the \"no body\" row stands for undefined and has no body key). commandIsFresh rows: ts = the sealed tap time (epoch ms), now = the helper's clock.",
  rows: () => {
    const cases: [string, unknown][] = [
      ["clear kind/sessionId fields are discarded", { commands: [{ id: "c1", blob: "SEALED", kind: "focus-terminal", sessionId: "spoofed" }] }],
      ["key absent → none", { ok: true }],
      ["commands null → none", { ok: true, commands: null }],
      ["commands a string → none", { ok: true, commands: "focus" }],
      ["commands an object → none", { ok: true, commands: { id: "c1", blob: "SEALED" } }],
      ["body a string → none", "not json at all"],
      ["body null → none", null],
      ["body an array → none", [{ id: "c1", blob: "SEALED" }]],
      ["malformed entries dropped one by one", { commands: [null, "c1", { blob: "SEALED" }, { id: "", blob: "SEALED" }, { id: 7, blob: "SEALED" }, { id: "c1" }, { id: "c2", blob: "" }, { id: "c3", blob: 9 }, { id: "c4", blob: "SEALED" }] }],
    ];
    const rows: LedgerRow[] = cases.map(([name, body]) => ({ name: `extractCommands ${name}`, input: { body }, expected: extractCommands(body) }));
    rows.push({ name: "extractCommands no body → none", input: {}, expected: extractCommands(undefined) });
    const NOW = 1_700_000_000_000;
    for (const [name, ts] of [
      ["exactly at the 120 s TTL → fresh", NOW - COMMAND_TTL_MS],
      ["1 ms past the TTL → stale", NOW - COMMAND_TTL_MS - 1],
      ["now → fresh", NOW],
      ["exactly 30 s in the future → fresh", NOW + COMMAND_FUTURE_SKEW_MS],
      ["1 ms beyond the 30 s skew → stale", NOW + COMMAND_FUTURE_SKEW_MS + 1],
    ] as const) rows.push({ name: `commandIsFresh ${name}`, input: { ts, now: NOW }, expected: commandIsFresh(ts, NOW) });
    return rows;
  },
};
export default family;
