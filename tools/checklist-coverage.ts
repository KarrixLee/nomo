// checklist-coverage — which checklist rows are verified, and which still need a case (plan §6.2, M1).
//
//   bun tools/checklist-coverage.ts                 rows whose cited cases / vectors do not exist yet
//   bun tools/checklist-coverage.ts --run           also run `bun test spec/` (NOMO_ENGINE as set, default
//                                                   ts) and count a case only when it passes
//   bun tools/checklist-coverage.ts --part HK       one part only (HK HD AD TR WDA WDB AG NEW)
//   bun tools/checklist-coverage.ts --list          print every uncovered row, not just the count per part
//   bun tools/checklist-coverage.ts --seed-ledger <junit.xml>
//                                                   add every test in a `bun test --reporter=junit` report
//                                                   to spec/test-ledger.csv (existing rows keep their class;
//                                                   rows whose test is gone are removed and printed). A
//                                                   filter that matches nothing lists without running:
//                                                   bun test src/ -t '^NO_MATCH$' --reporter=junit --reporter-outfile=x.xml
//
// A row is covered when every BS-* case it cites exists in spec/behaviour (and passes, with --run), every
// `vector \`name\`` it cites exists as spec/vectors/<name>.json, or it is UNIT-ONLY. Rows verified outside
// the suite ("Rust test …", "build check in M10") and rows whose cell starts with "DEFERRED (M<n>: why)" are
// listed as external. With --run, a case skipped because it is for the other engine ("[rust only]") counts
// as passing. Exit 1 while anything is uncovered,
// a cited case fails, or the ledger has an invalid row: no class or an unknown one, a B/V/R/K row with no
// target (B must cite existing BS-* cases, V existing spec/vectors/<family>.json files, R an engine/src/…
// module), or a D row with no note saying why it is dropped.

import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";

const REPO = join(import.meta.dir, "..");
const CHECKLIST = join(REPO, "docs", "rust-parity-checklist.md");
const SPEC = join(REPO, "spec");
const LEDGER = join(SPEC, "test-ledger.csv");
const PARTS = ["NEW", "HK", "HD", "AD", "TR", "WDA", "WDB", "AG"];
const LEDGER_HEADER = ["file", "describe", "test", "class", "target", "note"];
const CLASSES = new Set(["B", "V", "R", "K", "D"]);

const args = process.argv.slice(2);
const flag = (name: string) => args.includes(name);
const value = (name: string) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : undefined; };

// ── checklist ────────────────────────────────────────────────────────────────────────────────────
interface Row { id: string; part: string; cell: string; none: boolean; cases: string[]; vectors: string[]; unitOnly: boolean }

/** A table line's cells. Job texts contain stray pipes and backticks, so the columns are read from the
 *  RIGHT (the last columns — tests, cases, Rust tick — are well-formed) and the ID from the left. */
function cells(line: string, width: number): string[] {
  const raw = line.trim().replace(/^\|/, "").replace(/\|$/, "").split("|").map((c) => c.trim());
  return raw.length <= width ? raw : [raw[0]!, raw.slice(1, raw.length - (width - 2)).join("|"), ...raw.slice(raw.length - (width - 2))];
}

/** BS ids in a cell, expanding "BS-NEW-16…22" ranges. */
function caseIds(cell: string): string[] {
  const ids: string[] = [];
  for (const m of cell.matchAll(/BS-([A-Z]+)-(\d+)(?:\s*(?:…|\.\.\.)\s*(\d+))?/g)) {
    const [, part, from, to] = m;
    for (let n = Number(from); n <= Number(to ?? from); n++) ids.push(`BS-${part}-${String(n).padStart(from!.length, "0")}`);
  }
  return ids;
}

function readChecklist(): Row[] {
  const rows: Row[] = [];
  let header: string[] | undefined;
  for (const line of readFileSync(CHECKLIST, "utf8").split("\n")) {
    if (!line.startsWith("|")) { header = undefined; continue; }
    if (/^\|\s*ID\s*\|/.test(line)) { header = cells(line, 99); continue; }
    const c = cells(line, header?.length ?? 99);
    if (!header || !/^[A-Z]+-\d+$/.test(c[0] ?? "")) continue;
    const at = header.findIndex((h) => h.startsWith("Behaviour case") || h === "Verified by");
    const testsAt = header.indexOf("Existing tests");
    const cell = c[at] ?? "";
    rows.push({
      id: c[0]!, part: c[0]!.replace(/-\d+$/, ""), cell,
      none: testsAt >= 0 && /^NONE\b/.test(c[testsAt] ?? ""), // the checklist's own count: the cell starts with NONE
      cases: caseIds(cell), vectors: [...cell.matchAll(/vector `([^`]+)`/g)].map((m) => m[1]!), unitOnly: cell.startsWith("UNIT-ONLY"),
    });
  }
  return rows;
}

// ── spec side ────────────────────────────────────────────────────────────────────────────────────
function walk(dir: string): string[] {
  if (!existsSync(dir)) return [];
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? walk(join(dir, e.name)) : [join(dir, e.name)]));
}

/** Case id → the file that defines it. */
function definedCases(): Map<string, string> {
  const found = new Map<string, string>();
  for (const f of walk(join(SPEC, "behaviour")).filter((f) => f.endsWith(".test.ts"))) {
    for (const m of readFileSync(f, "utf8").matchAll(/spec\(\s*"(BS-[A-Z]+-\d+)"/g)) {
      if (found.has(m[1]!)) console.error(`! ${m[1]} is defined twice: ${relative(REPO, found.get(m[1]!)!)} and ${relative(REPO, f)}`);
      found.set(m[1]!, relative(REPO, f));
    }
  }
  return found;
}

/** Case id → passed? from one `bun test spec/` run (junit). */
function runSuite(): Map<string, boolean> {
  const out = join(mkdtempSync(join(tmpdir(), "nomo-coverage-")), "spec-junit.xml");
  const r = spawnSync("bun", ["test", "spec/", "--reporter=junit", `--reporter-outfile=${out}`], {
    cwd: REPO, stdio: ["ignore", "ignore", "inherit"], env: { ...process.env, NOMO_ENGINE: process.env.NOMO_ENGINE ?? "ts" },
  });
  if (!existsSync(out)) throw new Error(`bun test produced no junit report (exit ${r.status})`);
  const results = new Map<string, boolean>();
  for (const m of readFileSync(out, "utf8").matchAll(/<testcase\b[^>]*\bname="((BS-[A-Z]+-\d+)[^"]*)"[^>]*?(\/>|>([\s\S]*?)<\/testcase>)/g)) {
    const body = m[4] ?? "";
    const otherEngine = /\[(rust|ts)(, \w+)* only\]/.test(m[1]!);
    results.set(m[2]!, !/<(failure|error)\b/.test(body) && (otherEngine || !/<skipped\b/.test(body)));
  }
  return results;
}

// ── ledger ───────────────────────────────────────────────────────────────────────────────────────
function parseCsv(text: string): string[][] {
  const rows: string[][] = [];
  let row: string[] = [];
  let cur = "";
  let quoted = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i]!;
    if (quoted) {
      if (ch === '"' && text[i + 1] === '"') { cur += '"'; i++; } else if (ch === '"') quoted = false; else cur += ch;
    } else if (ch === '"') quoted = true;
    else if (ch === ",") { row.push(cur); cur = ""; }
    else if (ch === "\n") { row.push(cur); rows.push(row); row = []; cur = ""; }
    else if (ch !== "\r") cur += ch;
  }
  if (cur || row.length) { row.push(cur); rows.push(row); }
  return rows;
}
const csvField = (s: string) => (/[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s);
const csvLine = (r: string[]) => r.map(csvField).join(",");

function readLedger(): string[][] {
  if (!existsSync(LEDGER)) return [];
  const [head, ...rows] = parseCsv(readFileSync(LEDGER, "utf8"));
  if (head?.join(",") !== LEDGER_HEADER.join(",")) throw new Error(`${relative(REPO, LEDGER)}: header must be ${LEDGER_HEADER.join(",")}`);
  return rows;
}

function seedLedger(junit: string): void {
  const rows = readLedger();
  const key = (r: string[]) => `${r[0]}\u0000${r[1]}\u0000${r[2]}`;
  const have = new Set(rows.map(key));
  const xml = readFileSync(junit, "utf8");
  const unxml = (s: string) => s.replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&lt;/g, "<").replace(/&gt;/g, ">")
    .replace(/&#x([0-9a-f]+);/gi, (_, h) => String.fromCodePoint(parseInt(h, 16))).replace(/&#(\d+);/g, (_, d) => String.fromCodePoint(Number(d)))
    .replace(/&amp;/g, "&");
  // Walk testsuite nesting: the suite named after its file is the file; nested suites are describes.
  const stack: { name: string; file?: string }[] = [];
  const seen = new Set<string>();
  let added = 0;
  for (const m of xml.matchAll(/<testsuite\b([^>]*)>|<\/testsuite>|<testcase\b([^>]*?)\/?>/g)) {
    if (m[0].startsWith("</")) { stack.pop(); continue; }
    const attrs = m[1] ?? m[2] ?? "";
    const attr = (n: string) => { const a = new RegExp(`\\b${n}="([^"]*)"`).exec(attrs); return a ? unxml(a[1]!) : undefined; };
    if (m[0].startsWith("<testsuite")) { stack.push({ name: attr("name") ?? "", file: attr("file") }); continue; }
    const file = attr("file") ?? stack.find((s) => s.file)?.file ?? "";
    const describe = stack.filter((s) => s.name !== s.file).map((s) => s.name).join(" › ");
    const row = [file, describe, attr("name") ?? "", "", "", ""];
    seen.add(key(row));
    if (!have.has(key(row))) { rows.push(row); have.add(key(row)); added++; }
  }
  // A test that was renamed or deleted leaves a stale row: drop it, and say so (its class moves by hand).
  const stale = rows.filter((r) => !seen.has(key(r)));
  for (const r of stale) console.log(`removed stale row${r[3] ? ` (class ${r[3]})` : ""}: ${r[0]} › ${r[1]} › ${r[2]}`);
  const kept = rows.filter((r) => seen.has(key(r)));
  writeFileSync(LEDGER, [LEDGER_HEADER, ...kept].map(csvLine).join("\n") + "\n");
  console.log(`spec/test-ledger.csv: ${added} tests added, ${stale.length} stale removed, ${kept.length} rows in total`);
}

// ── report ───────────────────────────────────────────────────────────────────────────────────────
if (value("--seed-ledger")) { seedLedger(value("--seed-ledger")!); process.exit(0); }

const part = value("--part");
const rows = readChecklist().filter((r) => !part || r.part === part);
const defined = definedCases();
const results = flag("--run") ? runSuite() : undefined;
const vectorOk = (v: string) => existsSync(join(SPEC, "vectors", `${v}.json`));
const caseOk = (id: string) => defined.has(id) && (!results || results.get(id) === true);

type Status = "case" | "vector" | "unit-only" | "external" | "missing";
const statusOf = (r: Row): Status => {
  if (r.unitOnly) return "unit-only"; // "UNIT-ONLY: pure; observed through BS-HK-12" is still unit-only
  if (r.cell.startsWith("DEFERRED")) return "external"; // "DEFERRED (M10: …) BS-NEW-16…22"
  if (r.cases.length || r.vectors.length) return r.cases.every(caseOk) && r.vectors.every(vectorOk) ? (r.cases.length ? "case" : "vector") : "missing";
  return r.cell.trim() ? "external" : "missing";
};

const byPart = new Map<string, { total: number; s: Record<Status, number>; none: number; noneMissing: number; missing: Row[] }>();
for (const r of rows) {
  const p = byPart.get(r.part) ?? { total: 0, s: { case: 0, vector: 0, "unit-only": 0, external: 0, missing: 0 }, none: 0, noneMissing: 0, missing: [] };
  const st = statusOf(r);
  p.total++;
  p.s[st]++;
  if (r.none) { p.none++; if (st === "missing") p.noneMissing++; }
  if (st === "missing") p.missing.push(r);
  byPart.set(r.part, p);
}

const pad = (s: string | number, n: number) => String(s).padStart(n);
console.log(`Checklist coverage${results ? ` (cases must PASS under NOMO_ENGINE=${process.env.NOMO_ENGINE ?? "ts"})` : " (cases must EXIST; --run checks they pass)"}\n`);
console.log("part    rows   case  vector  unit-only  external  MISSING   (NONE rows: total / still missing)");
let missingTotal = 0;
for (const p of PARTS) {
  const x = byPart.get(p);
  if (!x) continue;
  missingTotal += x.s.missing;
  console.log(`${p.padEnd(5)} ${pad(x.total, 6)} ${pad(x.s.case, 6)} ${pad(x.s.vector, 7)} ${pad(x.s["unit-only"], 10)} ${pad(x.s.external, 9)} ${pad(x.s.missing, 8)}   (${x.none} / ${x.noneMissing})`);
}
const total = rows.length;
console.log(`\n${total - missingTotal} of ${total} rows covered; ${missingTotal} still need a case or vector.`);

for (const p of PARTS) {
  const x = byPart.get(p);
  if (!x?.missing.length) continue;
  const wanted = [...new Set(x.missing.flatMap((r) => r.cases.filter((c) => !caseOk(c))))];
  const failing = wanted.filter((c) => defined.has(c));
  if (flag("--list")) {
    console.log(`\n${p}: rows without a passing case/vector`);
    for (const r of x.missing) console.log(`  ${r.id.padEnd(7)} needs ${[...r.cases.filter((c) => !caseOk(c)), ...r.vectors.filter((v) => !vectorOk(v)).map((v) => `vector ${v}`)].join(", ") || `(no case cited: "${r.cell.slice(0, 60)}")`}`);
  } else {
    console.log(`\n${p}: ${wanted.length} cases to write${failing.length ? `, ${failing.length} failing (${failing.join(", ")})` : ""}`);
  }
}

const cited = new Set(readChecklist().flatMap((r) => r.cases));
const orphans = [...defined.keys()].filter((id) => !cited.has(id));
if (orphans.length) console.log(`\n! cases no checklist row cites: ${orphans.join(", ")}`);

/** Why a ledger row is invalid, or undefined. B cites cases that exist, V vector files that exist, R the
 *  Rust module its unit test goes in, K the kept file it tests; D carries the reason it is dropped. */
function ledgerRowError(cls: string, target: string, note: string): string | undefined {
  if (!cls) return "unclassified";
  if (!CLASSES.has(cls)) return `bad class "${cls}"`;
  if (cls === "D") return note ? undefined : "class D needs a note saying why";
  if (!target) return `class ${cls} needs a target`;
  if (cls === "B") {
    const ids = caseIds(target);
    const missing = ids.filter((id) => !defined.has(id));
    if (!ids.length) return "class B target must cite a BS-* case";
    return missing.length ? `class B cites missing case(s) ${missing.join(", ")}` : undefined;
  }
  if (cls === "V") {
    const files = [...target.matchAll(/([\w.-]+)\.json\b/g)].map((m) => m[1]!);
    const missing = files.filter((f) => !existsSync(join(SPEC, "vectors", `${f}.json`)));
    if (!files.length) return "class V target must name spec/vectors/<family>.json";
    return missing.length ? `class V cites missing vector(s) ${missing.join(", ")}` : undefined;
  }
  if (cls === "R" && !target.startsWith("engine/src/")) return "class R target must be the Rust module (engine/src/…)";
  return undefined;
}

let ledgerBad = 0;
const ledger = readLedger();
if (ledger.length) {
  const counts: Record<string, number> = {};
  for (const r of ledger) {
    const cls = r[3] ?? "";
    counts[cls || "unclassified"] = (counts[cls || "unclassified"] ?? 0) + 1;
    const err = ledgerRowError(cls, (r[4] ?? "").trim(), (r[5] ?? "").trim());
    if (err && ++ledgerBad <= 30) console.log(`! ledger: ${err}: ${r[0]} › ${r[2]}`);
  }
  if (ledgerBad > 30) console.log(`! ledger: … ${ledgerBad - 30} more invalid rows`);
  const share = (k: string) => `${k} ${counts[k] ?? 0} (${Math.round(((counts[k] ?? 0) * 100) / ledger.length)}%)`;
  const keys = [...CLASSES, ...Object.keys(counts).filter((k) => !CLASSES.has(k))];
  console.log(`\nLedger: ${ledger.length} tests — ${keys.map(share).join(", ")}`);
}

process.exit(missingTotal || orphans.length || ledgerBad ? 1 : 0);
