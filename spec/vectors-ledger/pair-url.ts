// Ledger vectors: src/entries/pair.ts buildPairURL — the nomo://pair deep link (mirrors src/entries/pair.test.ts).
import { buildPairURL, bytesToHex, DEFAULT_WORKER_URL } from "../../src/entries/pair";
import type { LedgerFamily } from "../gen-vectors-ledger";

const toHex = (b: Uint8Array) => Buffer.from(b).toString("hex");
const PAIRING_ID = bytesToHex(Uint8Array.from({ length: 16 }, (_, i) => i));
const QR_SECRET = Uint8Array.from({ length: 16 }, (_, i) => 200 + i);
/** A fixed 65-byte SEC1-shaped point (0x04 ‖ 64 bytes): buildPairURL only b64url-encodes it. */
const PC_EPH_PUB = Uint8Array.from({ length: 65 }, (_, i) => (i === 0 ? 4 : i));

const row = (name: string, workerUrl: string) => ({
  name,
  input: { workerUrl, pairingId: PAIRING_ID, qrSecretHex: toHex(QR_SECRET), pcEphPubHex: toHex(PC_EPH_PUB) },
  expected: buildPairURL(workerUrl, PAIRING_ID, QR_SECRET, PC_EPH_PUB),
});

const family: LedgerFamily = {
  source: "src/entries/pair.ts buildPairURL",
  note: `u= is omitted exactly when workerUrl is DEFAULT_WORKER_URL (${DEFAULT_WORKER_URL}).`,
  rows: () => [
    row("buildPairURL default worker omits u", DEFAULT_WORKER_URL),
    row("buildPairURL non-default worker carries u", "https://worker.test"),
    row("buildPairURL self-hosted worker carries u", "https://cc.example.com"),
    row("buildPairURL default with a trailing slash is not the default", `${DEFAULT_WORKER_URL}/`),
  ],
};
export default family;
