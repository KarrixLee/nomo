// The TypeScript side of the M2 golden vectors: every committed spec/vectors/m2-*.json must equal a fresh
// generation from the TS functions (the Rust side loads the same files in `cargo test`).
// Regenerate: bun spec/gen-vectors-m2.ts
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { ENGINE } from "../harness/engine";
import { families, generate, vectorPath } from "../gen-vectors-m2";

describe.skipIf(ENGINE !== "ts")("M2 golden vectors match the TypeScript engine", () => {
  for (const family of families) {
    test(`vector ${family}`, async () => {
      expect(readFileSync(vectorPath(family), "utf8")).toBe(await generate(family));
    });
  }
});
