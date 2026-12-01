// gen-vectors — checks the golden vectors in spec/vectors/ (plan §6.1).
//
//   bun spec/gen-vectors.ts --check    exit 1 if any vector file is malformed or no longer loaded by a Rust test
//
// FROZEN SINCE THE M13 SWITCH-OVER. Every file was generated from the TypeScript engine (or hand-written
// where a planned difference says Rust must not copy it, plan §5.6), and the generators called that engine's
// functions, so they went with it. The files are now committed fixtures: nothing regenerates them, and a
// change to one is a deliberate, reviewed edit. The generators and the TypeScript side of each family are in
// the history (git show <the commit before the switch-over>:spec/gen-vectors.ts).
//
// What this checks, for every spec/vectors/<family>.json:
//   - the shape `cargo test` relies on: {family: <file name>, source, note?, rows: [{name, input, expected, …}]},
//     at least one row, every row named;
//   - that a Rust test still loads it (its file name appears as a path in engine/src or engine/tests), so no
//     family is silently orphaned. The one exception is FRONT_END_ONLY below.

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

const DIR = join(import.meta.dir, "vectors");
const ENGINE = join(import.meta.dir, "..", "engine");

/** Families with no Rust consumer, and why. */
const FRONT_END_ONLY: Record<string, string> = {
  "full-text-open": "the phone's opener (NOM-239 contract the iOS app shares); the engine only seals, checklist TR-159 n/a",
};

function engineSources(): string {
  const out: string[] = [];
  const walk = (dir: string): void => {
    for (const name of readdirSync(dir)) {
      const p = join(dir, name);
      if (statSync(p).isDirectory()) walk(p);
      else if (name.endsWith(".rs")) out.push(readFileSync(p, "utf8"));
    }
  };
  walk(join(ENGINE, "src"));
  walk(join(ENGINE, "tests"));
  return out.join("\n");
}

const rust = engineSources();
const problems: string[] = [];
const files = readdirSync(DIR).filter((f) => f.endsWith(".json")).sort();
for (const file of files) {
  const family = file.slice(0, -".json".length);
  const bad = (what: string) => problems.push(`spec/vectors/${file}: ${what}`);
  let doc: any;
  try { doc = JSON.parse(readFileSync(join(DIR, file), "utf8")); } catch (e) { bad(`not JSON (${e})`); continue; }
  if (doc === null || typeof doc !== "object" || Array.isArray(doc)) { bad("not an object"); continue; }
  if (doc.family !== family) bad(`family is ${JSON.stringify(doc.family)}, not the file name`);
  if (typeof doc.source !== "string" || !doc.source) bad("no source");
  if ("note" in doc && typeof doc.note !== "string") bad("note is not a string");
  if (!Array.isArray(doc.rows) || doc.rows.length === 0) { bad("no rows"); continue; }
  doc.rows.forEach((row: any, i: number) => {
    if (row === null || typeof row !== "object" || Array.isArray(row)) return bad(`row ${i} is not an object`);
    if (typeof row.name !== "string" || !row.name) bad(`row ${i} has no name`);
    for (const k of ["input", "expected"]) if (!(k in row)) bad(`row ${JSON.stringify(row.name ?? i)} has no ${k}`);
  });
  const loaded = new RegExp(`["/]${family.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\.json"`).test(rust);
  if (!loaded && !(family in FRONT_END_ONLY)) bad("no Rust test loads it (engine/src, engine/tests)");
  if (loaded && family in FRONT_END_ONLY) bad("listed in FRONT_END_ONLY but a Rust test loads it: drop it from the list");
}

if (problems.length) {
  for (const p of problems) console.error(p);
  console.error(`gen-vectors: ${problems.length} problem(s) in ${files.length} vector files`);
  process.exit(1);
}
console.log(`gen-vectors: ${files.length} vector files well formed, ${files.length - Object.keys(FRONT_END_ONLY).length} loaded by Rust tests (frozen since M13)`);
