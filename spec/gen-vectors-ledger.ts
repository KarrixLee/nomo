// gen-vectors-ledger — golden vectors for the pure functions the test ledger marks V with no vector before
// (spec/test-ledger.csv, plan §6.4, Linear NOM-226). Same file shape as spec/gen-vectors-m2.ts:
//
//   bun spec/gen-vectors-ledger.ts            write every spec/vectors/ledger-<family>.json
//   bun spec/gen-vectors-ledger.ts --check    exit 1 if any committed file differs from a fresh generation
//   bun spec/gen-vectors-ledger.ts <family>…  only the named families (as named in spec/vectors-ledger/)
//
// One module per family in spec/vectors-ledger/<family>.ts, default-exporting a LedgerFamily. `expected` is
// always what the TS function returned, never a value typed in by hand. Inputs are deterministic (fixed
// keys and clocks, temp paths rewritten to "<root>"). The rows mirror the TS tests the ledger names.

import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export interface LedgerRow { name: string; input: unknown; expected: unknown }
export interface LedgerFamily { source: string; note?: string; rows: () => LedgerRow[] | Promise<LedgerRow[]> }

const DIR = join(import.meta.dir, "vectors");
const SRC = join(import.meta.dir, "vectors-ledger");

export const families = readdirSync(SRC).filter((f) => f.endsWith(".ts")).map((f) => f.slice(0, -3)).sort();
export const vectorPath = (family: string) => join(DIR, `ledger-${family}.json`);

/** Run `fn` with Date.now pinned to `at`. */
export async function atClock<T>(at: number, fn: () => T | Promise<T>): Promise<T> {
  const real = Date.now;
  Date.now = () => at;
  try { return await fn(); } finally { Date.now = real; }
}

export async function generate(family: string): Promise<string> {
  const f = (await import(join(SRC, `${family}.ts`))).default as LedgerFamily;
  const rows = await f.rows();
  const dup = rows.map((r) => r.name).find((n, i, all) => all.indexOf(n) !== i);
  if (dup) throw new Error(`ledger-${family}: duplicate row name ${JSON.stringify(dup)}`);
  return `${JSON.stringify({ family: `ledger-${family}`, source: f.source, ...(f.note ? { note: f.note } : {}), rows }, null, 2)}\n`;
}

if (import.meta.main) {
  const check = process.argv.includes("--check");
  const named = process.argv.slice(2).filter((a) => !a.startsWith("--")).map((a) => a.replace(/^ledger-/, ""));
  const unknown = named.filter((f) => !families.includes(f));
  if (unknown.length) throw new Error(`unknown family: ${unknown.join(", ")}`);
  let stale = 0;
  for (const family of named.length ? named : families) {
    const text = await generate(family);
    let old = "";
    try { old = readFileSync(vectorPath(family), "utf8"); } catch { /* new family */ }
    if (check) {
      if (old !== text) { stale++; console.error(`stale: spec/vectors/ledger-${family}.json (run bun spec/gen-vectors-ledger.ts)`); }
    } else if (old !== text) {
      writeFileSync(vectorPath(family), text);
      console.log(`wrote spec/vectors/ledger-${family}.json`);
    }
  }
  process.exit(stale ? 1 : 0);
}
