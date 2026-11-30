// parsePendingConfig rows the ledger had no vector for: a missing required field, non-JSON, a JSON number.
import { b64url } from "../../src/core/crypto";
import { parsePendingConfig } from "../../src/core/shared";
import type { LedgerFamily } from "../gen-vectors-ledger";

const WORKER = "https://worker.test";
const QR = b64url(Uint8Array.from({ length: 16 }, (_, i) => 200 + i));

const family: LedgerFamily = {
  source: "src/core/shared.ts parsePendingConfig(raw)",
  note: "Same shape as m2-config's parsePendingConfig rows; every row here is not pending (pending null).",
  rows: () => ([
    ["no qrSecretB64", JSON.stringify({ url: WORKER, pairingId: "x", pcSecret: "y" })],
    ["no url", JSON.stringify({ pairingId: "x", pcSecret: "y", qrSecretB64: QR })],
    ["not json", "not json"],
    ["json number", "42"],
  ] as const).map(([name, raw]) => {
    const p = parsePendingConfig(raw);
    if (p) throw new Error(`shared-config ${name}: expected not pending`);
    return { name: `parsePendingConfig ${name}`, input: { raw }, expected: { pending: null } };
  }),
};
export default family;
