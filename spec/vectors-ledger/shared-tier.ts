// applyTierFromResponse rows the ledger had no vector for: with a free-mode marker present, only a 2xx
// clears it; 409/429/5xx and a non-suspended 403 leave it; and without a marker, only the suspended 403 marks.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { applyTierFromResponse, isNotProResponse, lanBlockedByFreeMode } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const family: LedgerFamily = {
  source: "src/core/shared.ts applyTierFromResponse(res, path), isNotProResponse(status, body), lanBlockedByFreeMode(path)",
  note: "input.markerBefore: a free-mode marker file exists before the response. expected.markerAfter: it exists afterwards (= the LAN gate is blocked). expected.notPro is isNotProResponse(status, body).",
  rows: async () => {
    const rows: LedgerRow[] = [];
    const responses: [number, string][] = [
      [409, '{"error":"pairing not claimed"}'], [503, ""], [403, '{"error":"forbidden"}'], [429, ""], [404, "{}"],
      [403, '{"error":"entitlement suspended"}'], [200, '{"ok":true}'], [204, ""],
    ];
    const root = mkdtempSync(join(tmpdir(), "nomo-ledger-tier-"));
    try {
      let n = 0;
      for (const markerBefore of [true, false]) {
        for (const [status, body] of responses) {
          const path = join(root, `free-mode-${n++}`);
          if (markerBefore) writeFileSync(path, "1795960992221");
          await applyTierFromResponse(new Response(status === 204 ? null : body, { status }), path);
          rows.push({
            name: `applyTierFromResponse ${markerBefore ? "marker present" : "no marker"} ${status} ${JSON.stringify(body)}`,
            input: { markerBefore, status, body },
            expected: { markerAfter: lanBlockedByFreeMode(path), notPro: isNotProResponse(status, body) },
          });
        }
      }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
    return rows;
  },
};
export default family;
