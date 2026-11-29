// The TypeScript side of the golden vectors: every committed file must equal a fresh generation from the
// TS functions. (The Rust side loads the same files in `cargo test`.) Regenerate: bun spec/gen-vectors.ts
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { ENGINE } from "../harness/engine";
import { families, generate, vectorPath } from "../gen-vectors";

describe.skipIf(ENGINE !== "ts")("golden vectors match the TypeScript engine", () => {
  for (const family of families) {
    test(`vector ${family}`, async () => {
      expect(readFileSync(vectorPath(family), "utf8")).toBe(await generate(family));
    });
  }
});
