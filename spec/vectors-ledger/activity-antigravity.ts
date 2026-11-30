// Ledger vectors: src/core/activity-antigravity.ts — the one-level protobuf reader's bounds and the model
// names (mirrors src/core/activity-antigravity.test.ts "decoder bounds and model names").
import { agModel, decode } from "../../src/core/activity-antigravity";
import type { LedgerFamily } from "../gen-vectors-ledger";

const hex = (h: string) => Uint8Array.from(h.match(/../g) ?? [], (x) => parseInt(x, 16));
const toHex = (b: Uint8Array) => Buffer.from(b).toString("hex");
/** Protobuf varint bytes (float math, like the decoder). */
const varint = (n: number) => { const out: number[] = []; while (n >= 128) { out.push((n % 128) | 0x80); n = Math.floor(n / 128); } out.push(n); return out; };

/** decode → [[field, number] | [field, {hex}]] or {throws}. */
function dec(name: string, bytesHex: string) {
  let expected: unknown;
  try {
    expected = decode(hex(bytesHex)).map(([n, v]) => [n, v instanceof Uint8Array ? { hex: toHex(v) } : v]);
  } catch (e) { expected = { throws: (e as Error).message }; }
  return { name: `decode ${name}`, input: { bytesHex }, expected };
}

const family: LedgerFamily = {
  source: "src/core/activity-antigravity.ts (decode, agModel)",
  note: "decode expected: [field, varint] or [field, {hex}] for length-delimited; fixed32/fixed64 are skipped (not emitted). agModel null = no name.",
  rows: () => [
    dec("truncated varint", "0880"),
    dec("field 0", "0001"),
    dec("truncated fixed32", "0d0102"),
    dec("2^40 varint is exact", toHex(Uint8Array.from([0x18, ...varint(2 ** 40)]))),
    dec("length-delimited, fixed32 and fixed64 skipped", toHex(Uint8Array.from([0x0a, 2, 0xab, 0xcd, 0x15, 1, 2, 3, 4, 0x19, 1, 2, 3, 4, 5, 6, 7, 8, 0x20, 7]))),
    dec("truncated bytes", "0a05ab"),
    dec("group wire type 3", "0b"),
    dec("varint longer than 10 bytes", `08${"ff".repeat(10)}01`),
    ...([["Gemini 3.8 Flash (Low)", 1320], [undefined, 1320], [undefined, 1999], [undefined, 0], [undefined, 1035], [undefined, 42], ["Claude Opus 4.6 (Thinking)", 0]] as const)
      .map(([label, enumId]) => ({
        name: `agModel ${label ?? "no label"} ${enumId}`, input: { label: label ?? null, enumId }, expected: agModel(label, enumId) ?? null,
      })),
  ],
};
export default family;
