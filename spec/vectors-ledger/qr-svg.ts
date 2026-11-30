// Ledger vectors: src/qr/qr-svg.ts renderQRSVG — the exact SVG document (mirrors src/qr/qr-svg.test.ts).
import fixtures from "../../src/qr/qr-fixtures.json";
import { renderQRSVG, type QRSVGOptions } from "../../src/qr/qr-svg";
import type { LedgerFamily } from "../gen-vectors-ledger";

const fx = fixtures as Record<string, { text: string }>;
const row = (name: string, text: string, opts?: QRSVGOptions) => ({
  name, input: { text, ...(opts ? { opts } : {}) }, expected: renderQRSVG(text, opts),
});

const family: LedgerFamily = {
  source: "src/qr/qr-svg.ts renderQRSVG",
  note: "No opts = quiet 4, pixelSize 512, ecLevel L. The matrix is the one ledger-qr-matrix pins.",
  rows: () => [
    row("renderQRSVG pairUrl defaults", fx.pairUrl.text),
    row("renderQRSVG pairUrl quiet 6", fx.pairUrl.text, { quiet: 6 }),
    row("renderQRSVG pairUrl pixelSize 1024", fx.pairUrl.text, { pixelSize: 1024 }),
    row("renderQRSVG pairUrlQ ecLevel Q", fx.pairUrlQ.text, { ecLevel: "Q" }),
    row("renderQRSVG pairUrlQ ecLevel L", fx.pairUrlQ.text, { ecLevel: "L" }),
  ],
};
export default family;
