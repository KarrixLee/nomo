// The TypeScript side of the M4 golden vectors: every committed spec/vectors/m4-*.json must equal a fresh
// generation from the TS engine (the Rust side loads the same files in `cargo test`).
// Regenerate: bun spec/gen-vectors-m4.ts
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { ENGINE } from "../harness/engine";
import { families, generate, vectorPath } from "../gen-vectors-m4";

describe.skipIf(ENGINE !== "ts")("M4 golden vectors match the TypeScript engine", () => {
  for (const family of families) {
    test(`vector ${family}`, async () => {
      expect(readFileSync(vectorPath(family), "utf8")).toBe(await generate(family));
    });
  }
});
