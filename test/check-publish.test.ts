// tools/check-publish.ts, the prepublishOnly guard (RELEASE.md "Publish order"): its pure part, check (a).
// The git checks (b)-(d) need origin; `bun tools/check-publish.ts` on a branch without its tag shows them.

import { createHash } from "node:crypto";
import { describe, expect, test } from "bun:test";
import { ENGINES, parseSums, sumProblems } from "../tools/check-publish";

const hash = (n: string) => createHash("sha256").update(n).digest("hex");
const sums = (names: string[], sep = "  ") => names.map((n) => `${hash(n)}${sep}${n}\n`).join("");

describe("check-publish (a): SHA256SUMS lists the five engines and matches plugin/bin", () => {
  test("parses text and *binary lines, flags junk and repeats", () => {
    const r = parseSums(`${hash("x")}  nomo-darwin\n${hash("y")} *nomo-linux-x86_64\n\nnot a sum\n${hash("z")}  nomo-darwin\n`);
    expect([...r.sums]).toEqual([["nomo-darwin", hash("x")], ["nomo-linux-x86_64", hash("y")]]);
    expect(r.bad).toEqual([
      'plugin/bin/SHA256SUMS has a line that is not "<sha256>  <file>": not a sum',
      "plugin/bin/SHA256SUMS lists nomo-darwin twice",
    ]);
  });

  test("all five, every file matching: no problems", () => {
    expect(sumProblems(sums(ENGINES), hash)).toEqual([]);
    expect(sumProblems(sums([...ENGINES].reverse(), " *"), hash)).toEqual([]);
  });

  test("today's three-file SHA256SUMS (2.5.6) is refused", () => {
    const three = ["nomo-darwin", "nomo-linux-aarch64", "nomo-linux-x86_64"];
    expect(sumProblems(sums(three), hash)).toEqual([
      `plugin/bin/SHA256SUMS lists ${three.join(", ")}, not exactly the five release engines (${ENGINES.join(", ")})`,
    ]);
  });

  test("an extra file is refused", () => {
    expect(sumProblems(sums([...ENGINES, "nomo-extra"]), hash)[0]).toContain("not exactly the five release engines");
  });

  test("a missing or different local file is named", () => {
    const hashOf = (n: string) => (n === "nomo-darwin" ? null : n === "nomo-windows-x86_64.exe" ? hash("old") : hash(n));
    expect(sumProblems(sums(ENGINES), hashOf)).toEqual([
      "plugin/bin/nomo-darwin is missing",
      "plugin/bin/nomo-windows-x86_64.exe does not match its SHA256SUMS line",
    ]);
  });
});
