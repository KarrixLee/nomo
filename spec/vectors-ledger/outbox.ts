// The outbox helpers: the helper-version drain gate, the frame parser, and frame-file names. Mirrors
// src/core/outbox.test.ts ("a helper at or above 2.5.4 drains…", "parseOutboxFrame refuses…", "names: …").
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { helperCanDrain, parseOutboxFrame, parseOutboxName } from "../../src/core/outbox";
import type { OutboxFrame } from "../../src/core/outbox";

const SID = "11111111-2222-3333-4444-555555555555";
const envelope = (op: "start" | "update" | "done" | "end", prio: 0 | 1 = 0, extra: Record<string, unknown> = {}) =>
  ({ v: 2, sessionId: SID, op, prio, ts: 1_800_000_000_000, ...(op === "end" ? {} : { blob: `blob-${op}-${prio}` }), ...extra });

const family: LedgerFamily = {
  source: "src/core/outbox.ts (helperCanDrain, parseOutboxFrame, parseOutboxName)",
  note: "helperCanDrain: input.version absent = undefined; input.mine is this build's PLUGIN_VERSION (always passed). parseOutboxFrame: input.raw is the file text; null = not sent.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const drain = (name: string, input: { version?: string; mine: string }) =>
      rows.push({ name: `helperCanDrain ${name}`, input, expected: helperCanDrain(input.version, input.mine) });
    drain("2.5.4", { version: "2.5.4", mine: "9.9.9" });
    drain("2.6.0", { version: "2.6.0", mine: "9.9.9" });
    drain("3.0.0+codex.1", { version: "3.0.0+codex.1", mine: "9.9.9" });
    drain("2.5.4.1 (longer core)", { version: "2.5.4.1", mine: "9.9.9" });
    drain("2.5.3", { version: "2.5.3", mine: "9.9.9" });
    drain("2.5 (short core)", { version: "2.5", mine: "9.9.9" });
    drain("dev helper, release build", { version: "0.0.0-dev", mine: "2.5.4" });
    drain("dev helper, dev build", { version: "0.0.0-dev", mine: "0.0.0-dev" });
    drain("own build, below the floor", { version: "2.5.0", mine: "2.5.0" });
    drain("absent", { mine: "9.9.9" });
    drain("empty", { version: "", mine: "9.9.9" });
    drain("garbage", { version: "banana", mine: "9.9.9" });

    const good: OutboxFrame = { v: 1, sessionId: SID, op: "update", prio: 0, pairingId: "p", agent: "claude", event: "e", version: "2.5.4", writtenAt: 1, body: envelope("update") };
    const frame = (name: string, raw: string) => rows.push({ name: `parseOutboxFrame ${name}`, input: { raw }, expected: parseOutboxFrame(raw) });
    frame("good", JSON.stringify(good));
    frame("refuses v 2", JSON.stringify({ ...good, v: 2 }));
    frame("refuses a bad op", JSON.stringify({ ...good, op: "bogus" }));
    frame("refuses body.sessionId mismatch", JSON.stringify({ ...good, body: { ...good.body, sessionId: "other" } }));
    frame("refuses body.op mismatch", JSON.stringify({ ...good, body: { ...good.body, op: "done" } }));
    frame("refuses non-number body.ts", JSON.stringify({ ...good, body: { ...good.body, ts: "x" } }));
    frame("refuses an extra body key (malformed)", JSON.stringify({ ...good, body: { ...good.body, pcSecret: "x" } }));
    frame("refuses torn JSON", "{half");

    for (const name of ["1800000000000-42-0.json", "1800000000000-42-3.held.json", "1800000000000-42-0.json.42.tmp", "notes.json", "180000000000-42-0.json", "1800000000000-42.json"]) {
      rows.push({ name: `parseOutboxName ${name}`, input: { name }, expected: parseOutboxName(name) });
    }
    return rows;
  },
};
export default family;
