// Ledger vectors: src/core/pair-page.ts renderPairPage — the whole pairing page, byte for byte (mirrors
// src/core/pair-page.test.ts; every `toContain` there is a substring of these strings).
import { renderPairPage } from "../../src/core/pair-page";
import { renderQRSVG } from "../../src/qr/qr-svg";
import type { LedgerFamily } from "../gen-vectors-ledger";

const SVG_TEXT = "nomo://pair?v=1&p=00112233&s=AAAA";
const SVG = renderQRSVG(SVG_TEXT);
const POLL = { workerURL: "https://worker.test", pairingId: "abc123", pcSecret: "pc-secret-xyz" };
const CODE = "4823-ocean-sunset-mango-river-atlas-cabin";

const row = (name: string, opts: { code: string | null; expiresAt: number; poll?: typeof POLL }) => ({
  name, input: { svg: SVG, ...opts }, expected: renderPairPage({ svg: SVG, ...opts }),
});

const family: LedgerFamily = {
  source: "src/core/pair-page.ts renderPairPage",
  note: `input.svg is renderQRSVG(${JSON.stringify(SVG_TEXT)}) (embedded verbatim). The logo is src/core/icon-data.ts NOMO_ICON_DATA_URI, inlined. No poll key = a static page.`,
  rows: () => [
    row("renderPairPage code, no poll", { code: CODE, expiresAt: 1_700_000_600_000 }),
    row("renderPairPage code null (QR only)", { code: null, expiresAt: 1_700_000_600_000 }),
    row("renderPairPage code is HTML-escaped", { code: "1-<script>-x", expiresAt: 1 }),
    row("renderPairPage with live-status poll", { code: CODE, expiresAt: 1_700_000_600_000, poll: POLL }),
    row("renderPairPage poll values with < are JSON-escaped", { code: CODE, expiresAt: 1_700_000_600_000,
      poll: { workerURL: "https://w.test/</script>", pairingId: "ab\"c", pcSecret: "s<e>c\\" } }),
  ],
};
export default family;
