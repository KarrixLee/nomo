// The TypeScript side of the ledger's golden vectors: every committed spec/vectors/ledger-*.json must equal a
// fresh generation from the TS functions (the Rust side loads the same files in `cargo test`).
// Regenerate: bun spec/gen-vectors-ledger.ts
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { ENGINE } from "../harness/engine";
import { families, generate, vectorPath } from "../gen-vectors-ledger";

describe.skipIf(ENGINE !== "ts")("ledger golden vectors match the TypeScript engine", () => {
  for (const family of families) {
    test(`vector ledger-${family}`, async () => {
      expect(readFileSync(vectorPath(family), "utf8")).toBe(await generate(family));
    });
  }
});
