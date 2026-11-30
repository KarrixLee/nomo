// Ledger vectors: src/qr/qr.ts — module matrices for the pinned qrcode@1.5.4 fixtures, Reed-Solomon and the
// byte-mode data codewords (mirrors src/qr/qr.test.ts).
import fixtures from "../../src/qr/qr-fixtures.json";
import { buildDataCodewords, type ECLevel, qrModules, reedSolomon } from "../../src/qr/qr";
import type { LedgerFamily } from "../gen-vectors-ledger";

const fx = fixtures as Record<string, { text: string; level?: ECLevel; data: string }>;

const family: LedgerFamily = {
  source: "src/qr/qr.ts (qrModules, reedSolomon, buildDataCodewords); src/qr/qr-fixtures.json (qrcode@1.5.4)",
  note: "qrModules expected.data is the row-major module string (1 = dark); it equals the qrcode@1.5.4 fixture.",
  rows: () => [
    ...["short", "pairUrl", "pairUrlQ"].map((k) => {
      const level = fx[k].level ?? "L";
      const m = qrModules(fx[k].text, level);
      if (m.data.join("") !== fx[k].data) throw new Error(`qr fixture ${k} drifted`);
      return { name: `qrModules ${k} level ${level}`, input: { text: fx[k].text, level }, expected: { size: m.size, data: m.data.join("") } };
    }),
    (() => {
      const data = [32, 91, 11, 120, 209, 114, 220, 77, 67, 64, 236, 17, 236, 17, 236, 17];
      return { name: "reedSolomon HELLO WORLD v1-M", input: { data, ecLen: 10 }, expected: reedSolomon(data, 10) };
    })(),
    { name: "buildDataCodewords hello v1-L", input: { text: "hello", version: 1, level: "L" },
      expected: buildDataCodewords(new TextEncoder().encode("hello"), 1, "L") },
  ],
};
export default family;
