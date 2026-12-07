// spec/windows-skip.txt (NOM-320): the cases that cannot run on Windows yet, each by name with its reason.
// On Windows a case listed there is skipped with the reason in its title; any OTHER skip (a platform gate, an
// entry the binary lacks, no binary) fails instead, so nothing is skipped there in silence. A listed case is
// still run when NOMO_SPEC_WINDOWS_ALL=1, to find entries that no longer apply. windows-skip.test.ts checks
// the file on every platform: every id is a real case, listed once, with a reason.

import { readFileSync } from "node:fs";
import { join } from "node:path";

export const WINDOWS_SKIP_FILE = join(import.meta.dir, "..", "windows-skip.txt");

/** `<id> <reason>` lines; `#` starts a comment line. Keys are case ids, or `harness:<name>` for a harness test. */
export function parseWindowsSkip(text: string): { entries: Map<string, string>; problems: string[] } {
  const entries = new Map<string, string>();
  const problems: string[] = [];
  text.split(/\r?\n/).forEach((raw, i) => {
    const line = raw.trim();
    if (!line || line.startsWith("#")) return;
    const m = /^(\S+)\s+(.+)$/.exec(line);
    if (!m) return void problems.push(`line ${i + 1}: "${line}" has no reason`);
    if (entries.has(m[1]!)) problems.push(`line ${i + 1}: ${m[1]} is listed twice`);
    entries.set(m[1]!, m[2]!);
  });
  return { entries, problems };
}

let cached: Map<string, string> | undefined;
/** Why `key` does not run on Windows, or undefined when it must. */
export function windowsSkipReason(key: string): string | undefined {
  cached ??= parseWindowsSkip(readFileSync(WINDOWS_SKIP_FILE, "utf8")).entries;
  return cached.get(key);
}

/** On Windows with NOMO_SPEC_WINDOWS_ALL=1, listed cases run too. */
export const RUN_LISTED = process.env.NOMO_SPEC_WINDOWS_ALL === "1";
