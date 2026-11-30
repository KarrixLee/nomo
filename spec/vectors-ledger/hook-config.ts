// parseConfig rows the ledger had no vector for: a v2 config missing each required field is refused.
import { parseConfig } from "../../src/core/shared";
import type { LedgerFamily } from "../gen-vectors-ledger";

const e2eKeyB64 = Buffer.from(new Uint8Array(32).fill(3)).toString("base64url");
const valid: Record<string, string> = { url: "https://x.dev/", pairingId: "pair-1", pcSecret: "secret-1", e2eKeyB64 };

const family: LedgerFamily = {
  source: "src/core/shared.ts parseConfig(raw)",
  note: "expected config null = refused; a parsed config has e2eKey as hex.",
  rows: () => ["url", "pairingId", "pcSecret", "e2eKeyB64"].map((missing) => {
    const raw = JSON.stringify(Object.fromEntries(Object.entries(valid).filter(([k]) => k !== missing)));
    const c = parseConfig(raw);
    return { name: `parseConfig missing ${missing}`, input: { raw }, expected: { config: c ? { ...c, e2eKey: Buffer.from(c.e2eKey).toString("hex") } : null } };
  }),
};
export default family;
