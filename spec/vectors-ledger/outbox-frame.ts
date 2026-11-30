// checkOutboxFrame — the three-way verdict on a frame file's text: the frame, "malformed" (ours but wrong,
// dropped at once), or null (another format / half-written, left alone). Mirrors src/core/outbox.test.ts
// ("checkOutboxFrame: a frame claiming this format but wrong is MALFORMED…").
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { checkOutboxFrame, OUTBOX_FRAME_MAX_BYTES } from "../../src/core/outbox";
import type { OutboxFrame } from "../../src/core/outbox";

const SID = "11111111-2222-3333-4444-555555555555";
const envelope = (op: "start" | "update" | "done" | "end", prio: 0 | 1 = 0, extra: Record<string, unknown> = {}) =>
  ({ v: 2, sessionId: SID, op, prio, ts: 1_800_000_000_000, ...(op === "end" ? {} : { blob: `blob-${op}-${prio}` }), ...extra });

const family: LedgerFamily = {
  source: "src/core/outbox.ts (checkOutboxFrame)",
  note: "input.raw is the file text, except the oversized row: input.oversized = {frame, padChars} means raw = JSON.stringify({...frame, pad: \"x\".repeat(padChars)}) (kept out of the file to stay small).",
  rows: () => {
    const rows: LedgerRow[] = [];
    const good: OutboxFrame = { v: 1, sessionId: SID, op: "update", prio: 0, pairingId: "p", agent: "claude", event: "e", version: "2.5.4", writtenAt: 1, body: envelope("update", 1, { startedAt: 5, attentionKind: "userInput" }) };
    const check = (name: string, f: unknown) => {
      const raw = typeof f === "string" ? f : JSON.stringify(f);
      rows.push({ name: `checkOutboxFrame ${name}`, input: { raw }, expected: checkOutboxFrame(raw) });
    };
    check("accepted: good", good);
    check("accepted: dev version", { ...good, version: "0.0.0-dev+abc_1" });
    check("accepted: /clear retire body shape", { ...good, body: { v: 2, sessionId: SID, op: "update", prio: 0, ts: 1 } });
    check("malformed: extra body key", { ...good, body: { ...good.body, pcSecret: "x" } });
    check("malformed: array body", { ...good, body: [] });
    check("malformed: blob not a string", { ...good, body: { ...good.body, blob: 1 } });
    check("malformed: startedAt not a number", { ...good, body: { ...good.body, startedAt: "soon" } });
    check("malformed: header-breaking version", { ...good, version: "2.5.4\r\nx-cc-role: watchdog" });
    check("malformed: empty version", { ...good, version: "" });
    check("malformed: 65-char version", { ...good, version: "1".repeat(65) });
    check("malformed: no version", { ...good, version: undefined });
    check("malformed: bad op", { ...good, op: "bogus" });
    check("malformed: empty sessionId", { ...good, sessionId: "" });
    check("malformed: prio 2", { ...good, prio: 2 });
    check("malformed: body prio 2", { ...good, body: { ...good.body, prio: 2 } });
    check("malformed: empty attentionKind", { ...good, body: { ...good.body, attentionKind: "" } });
    check("malformed: writtenAt not a number", { ...good, writtenAt: "1" });
    check("malformed: 65-char event", { ...good, event: "e".repeat(65) });
    const padChars = OUTBOX_FRAME_MAX_BYTES;
    rows.push({ name: "checkOutboxFrame malformed: oversized", input: { oversized: { frame: good, padChars } }, expected: checkOutboxFrame(JSON.stringify({ ...good, pad: "x".repeat(padChars) })) });
    check("null: newer format", { ...good, v: 2, body: { anything: true } });
    check("null: torn JSON", "{half");
    check("null: JSON null", "null");
    return rows;
  },
};
export default family;
