// spec/windows-skip.txt stays honest on every platform (NOM-320): each entry names a case that exists, once,
// with a reason. (On Windows, index.ts makes every unlisted skip a failure.)
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { parseWindowsSkip, WINDOWS_SKIP_FILE } from "./windows-skip";

test("spec/windows-skip.txt lists only real cases, each once, each with a reason", () => {
  const { entries, problems } = parseWindowsSkip(readFileSync(WINDOWS_SKIP_FILE, "utf8"));
  const ids = new Set<string>(["harness:isolation", "harness:stdin-fifo"]);
  for (const f of new Bun.Glob("behaviour/**/*.test.ts").scanSync({ cwd: join(import.meta.dir, "..") })) {
    for (const m of readFileSync(join(import.meta.dir, "..", f), "utf8").matchAll(/\bspec\(\s*"(BS-[A-Z]+-\d+)"/g)) ids.add(m[1]!);
  }
  expect(problems).toEqual([]);
  expect([...entries.keys()].filter((k) => !ids.has(k))).toEqual([]);
});
