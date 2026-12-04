// AG: the OpenCode bundle carries no engine (plan 3.9, checklist NEW-18). `dist/opencode.js` runs inside the
// user's editor; since M10 it asks `nomo opencode-bridge` for every sealing, record write and relay request.
// This pins that it can never grow them back: no WebCrypto, no fetch, no relay route, no pairing key.
import { expect } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";

spec("BS-AG-702", "dist/opencode.js contains no crypto.subtle, no fetch(, no relay route and no pairing key, and is a fraction of the engine it used to inline", async () => {
  const bundle = readFileSync(join(PLUGIN, "dist", "opencode.js"), "utf8");
  for (const needle of ["crypto.subtle", "fetch(", "/v1/cc/", "e2eKey", "x-cc-auth", "node:crypto"]) {
    expect([needle, bundle.includes(needle)]).toEqual([needle, false]);
  }
  expect(bundle.length).toBeLessThan(100 * 1024); // 247 KB with the engine inlined (M1)
});
