// transcriptStartMs rows the ledger had no vector for: a byte-sliced first line, bad timestamp values, and a
// Codex session_meta whose payload.timestamp differs from the top-level one (the top-level one wins).
import { transcriptStartMs } from "../../src/core/hook";
import type { LedgerFamily } from "../gen-vectors-ledger";

const line = (o: unknown) => JSON.stringify(o);

const family: LedgerFamily = {
  source: "src/core/hook.ts transcriptStartMs(prefix)",
  note: "expected startedAt is epoch ms, null = unknown.",
  rows: () => ([
    ["torn first line is skipped, the next valid timestamp wins", `{"type":"attachment","timestamp":"2026-07-07T16:14:10.1\n${line({ type: "user", timestamp: "2026-07-07T16:20:00.000Z" })}`],
    ["bad timestamp values: a number and an unparseable string are ignored", [line({ timestamp: 12345 }), line({ timestamp: "not-a-date" })].join("\n")],
    ["codex session_meta: the top-level timestamp wins over a differing payload.timestamp", line({ timestamp: "2026-06-02T23:34:34.587Z", type: "session_meta", payload: { id: "019e8ab0", timestamp: "2026-06-02T23:34:34.452Z" } })],
    ["bad timestamp values then a good one", [line({ timestamp: 12345 }), line({ timestamp: "not-a-date" }), line({ timestamp: "2026-06-02T23:34:34.587Z" })].join("\n")],
  ] as const).map(([name, prefix]) => ({ name, input: { prefix }, expected: { startedAt: transcriptStartMs(prefix) ?? null } })),
};
export default family;
