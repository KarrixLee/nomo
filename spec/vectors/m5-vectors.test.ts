// The TypeScript side of the M5 golden vectors: every committed spec/vectors/m5-*.json must equal a fresh
// generation from the TS functions (the Rust side loads the same files in `cargo test`).
// Regenerate: bun spec/gen-vectors-m5.ts
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { ENGINE } from "../harness/engine";
import { families, generate, vectorPath } from "../gen-vectors-m5";

describe.skipIf(ENGINE !== "ts")("M5 golden vectors match the TypeScript engine", () => {
  for (const family of families) {
    test(`vector ${family}`, async () => {
      expect(readFileSync(vectorPath(family), "utf8")).toBe(await generate(family));
    });
  }
});
