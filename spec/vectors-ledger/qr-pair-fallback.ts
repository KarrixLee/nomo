// Ledger vectors: src/qr/qr-svg.ts renderQRSVG at ecLevel "Q" on REAL pairing URLs (src/entries/pair.ts
// buildPairURL), the way pairStart calls it. The production URL (no u=, with the 65-byte e= key) is 165
// bytes: past level-Q capacity at v10, so it falls back to level L (v8, 49x49). That fallback had no
// fixture before M9 (TR-117); a self-hosted worker's u= URL is pinned beside it.
import { buildPairURL, bytesToHex, DEFAULT_WORKER_URL } from "../../src/entries/pair";
import { qrModules } from "../../src/qr/qr";
import { renderQRSVG } from "../../src/qr/qr-svg";
import type { LedgerFamily } from "../gen-vectors-ledger";

const PAIRING_ID = bytesToHex(Uint8Array.from({ length: 16 }, (_, i) => 0xa0 + i));
const QR_SECRET = Uint8Array.from({ length: 16 }, (_, i) => 31 * i + 7);
/** A fixed 65-byte SEC1-shaped point (0x04 ‖ 64 bytes): buildPairURL only b64url-encodes it. */
const PC_EPH_PUB = Uint8Array.from({ length: 65 }, (_, i) => (i === 0 ? 4 : (i * 37 + 11) % 256));

const row = (name: string, workerUrl: string) => {
  const text = buildPairURL(workerUrl, PAIRING_ID, QR_SECRET, PC_EPH_PUB);
  let qVersion: number | null = null;
  try { qVersion = (qrModules(text, "Q").size - 17) / 4; } catch { /* overflows Q at v10 */ }
  return {
    name,
    input: { text, ecLevel: "Q" },
    expected: { bytes: new TextEncoder().encode(text).length, qVersion, lVersion: (qrModules(text, "L").size - 17) / 4, svg: renderQRSVG(text, { ecLevel: "Q" }) },
  };
};

const family: LedgerFamily = {
  source: "src/qr/qr-svg.ts renderQRSVG(buildPairURL(...), { ecLevel: \"Q\" })",
  note: "qVersion null = the payload overflows level Q at v10, so svg is the level-L symbol (lVersion).",
  rows: () => [
    row("production URL (no u=) falls back to level L", DEFAULT_WORKER_URL),
    row("self-hosted worker URL (u=) at level Q", "https://cc.example.com"),
  ],
};
export default family;
