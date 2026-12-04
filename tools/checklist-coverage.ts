// checklist-coverage — which checklist rows are verified, and which still need a case (plan §6.2, M1).
//
//   bun tools/checklist-coverage.ts                 rows whose cited cases / vectors do not exist yet
//   bun tools/checklist-coverage.ts --run           also run `bun test spec/` (the Rust engine in plugin/bin)
//                                                   and count a case only when it passes
//   bun tools/checklist-coverage.ts --part HK       one part only (HK HD AD TR WDA WDB AG NEW)
//   bun tools/checklist-coverage.ts --list          print every uncovered row, not just the count per part
//   bun tools/checklist-coverage.ts --rust --junit r1.xml --junit r2.xml --junit r3.xml [--cargo-log <f>] [--tick]
//                                                   the M12 rust tick: which rows the Rust engine verifies, from
//                                                   the gate's sequential `bun test spec/
//                                                   --reporter=junit --reporter-outfile=rN.xml` runs and one
//                                                   `cargo test --locked` (run here unless --cargo-log names
//                                                   its saved output); --tick writes ☑ / ☐ / "n/a (rust: why)"
//                                                   into the Rust column (rules at rustGate below)
//   bun tools/checklist-coverage.ts --seed-ledger <junit.xml>
//                                                   add every test in a `bun test --reporter=junit` report
//                                                   to spec/test-ledger.csv (existing rows keep their class;
//                                                   rows whose test is gone are removed and printed). A
//                                                   filter that matches nothing lists without running:
//                                                   bun test test/ src/ -t '^NO_MATCH$' --reporter=junit --reporter-outfile=x.xml
//                                                   The ledger is M1's record of the TypeScript engine's tests;
//                                                   that engine is gone (M13), so re-seeding would drop its
//                                                   src/core and src/entries rows. Keep it as it is.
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
interface Row { id: string; part: string; cell: string; none: boolean; cases: string[]; vectors: string[]; unitOnly: boolean; at: number }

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
  for (const [lineNo, line] of readFileSync(CHECKLIST, "utf8").split("\n").entries()) {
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
      at: lineNo,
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
    cwd: REPO, stdio: ["ignore", "ignore", "inherit"],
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

// ── the rust tick (M12) ─────────────────────────────────────────────────────────────────────────
// A row's Rust cell is ticked (☑) only when every check it cites passes for the Rust engine:
//   BS-* cases       passed in EVERY junit report given (the gate is three
//                    sequential runs); a case skipped as "[ts only]" is n/a for rust, any other skip
//                    ("[rust lacks: …]") or a missing result blocks the tick;
//   vector `name`    spec/vectors/<name>.json is loaded by a Rust test (engine/src, engine/tests) and
//                    `cargo test` passed as a whole;
//   Rust test `name` that test passed in `cargo test`;
//   UNIT-ONLY        a Rust test module that names the row id, with `cargo test` green, or the cases the
//                    cell cites ("observed through BS-HK-12") passed;
//   n/a for rust: …  the row has no Rust code (a repository property, code that stays shell or JS): n/a;
//   PENDING (what: …) verified only outside these runs (e.g. the first real release): stays ☐, named.
// A row whose rust-applicable citations are all n/a is written "n/a (rust: …)" with the reason; anything
// else stays ☐ and is listed with why.
type CaseRun = "pass" | "fail" | "ts-only" | "lacks" | "skipped";

/** Case id → combined rust result over several junit reports (pass only if it passed in all of them). */
function junitResults(files: string[]): Map<string, { run: CaseRun; title: string; passes: number }> {
  const out = new Map<string, { run: CaseRun; title: string; passes: number }>();
  const rank: Record<CaseRun, number> = { pass: 0, "ts-only": 1, skipped: 2, lacks: 3, fail: 4 };
  for (const f of files) {
    const xml = readFileSync(f, "utf8");
    for (const m of xml.matchAll(/<testcase\b[^>]*\bname="((BS-[A-Z]+-\d+)[^"]*)"[^>]*?(\/>|>([\s\S]*?)<\/testcase>)/g)) {
      const title = m[1]!.replace(/&quot;/g, '"').replace(/&amp;/g, "&");
      const body = m[4] ?? "";
      const run: CaseRun = /<(failure|error)\b/.test(body) ? "fail"
        : !/<skipped\b/.test(body) ? "pass"
        : /\[ts only\]/.test(title) ? "ts-only" : /\[rust lacks:/.test(title) ? "lacks" : "skipped";
      const prev = out.get(m[2]!);
      const worse = !prev || rank[run] > rank[prev.run] ? run : prev.run;
      out.set(m[2]!, { run: worse, title, passes: (prev?.passes ?? 0) + (run === "pass" ? 1 : 0) });
    }
  }
  return out;
}

/** `cargo test` output → passed / failed test names (last path segment) and whether the run was green. */
function cargoResults(log: string): { passed: Set<string>; failed: Set<string>; ignored: Set<string>; green: boolean; summary: string[] } {
  const passed = new Set<string>(), failed = new Set<string>(), ignored = new Set<string>();
  for (const m of log.matchAll(/^test (\S+) \.\.\. (ok|FAILED|ignored)/gm)) {
    const name = m[1]!.split("::").pop()!;
    (m[2] === "ok" ? passed : m[2] === "FAILED" ? failed : ignored).add(name);
  }
  const summary = [...log.matchAll(/^test result: .*$/gm)].map((m) => m[0]);
  return { passed, failed, ignored, green: summary.length > 0 && failed.size === 0 && summary.every((l) => l.startsWith("test result: ok")), summary };
}

function rustGate(): never {
  const junits = args.flatMap((a, i) => (a === "--junit" ? [args[i + 1]!] : []));
  if (!junits.length) {
    console.error("--rust needs one or more --junit <report.xml> from `bun test spec/ --reporter=junit --reporter-outfile=<f>`");
    process.exit(2);
  }
  const cases = junitResults(junits);
  let cargoLog = value("--cargo-log") ? readFileSync(value("--cargo-log")!, "utf8") : "";
  if (!cargoLog) {
    const r = spawnSync("cargo", ["test", "--locked"], { cwd: join(REPO, "engine"), encoding: "utf8", maxBuffer: 1 << 28 });
    cargoLog = `${r.stdout}\n${r.stderr}`;
  }
  const cargo = cargoResults(cargoLog);
  const rustFiles = [...walk(join(REPO, "engine", "src")), ...walk(join(REPO, "engine", "tests"))].filter((f) => f.endsWith(".rs"));
  const rustText = new Map(rustFiles.map((f) => [f, readFileSync(f, "utf8")]));
  const vectorLoaded = (v: string) => [...rustText.values()].some((t) => t.includes(`${v}.json"`));
  /** The row id named inside a Rust test: in engine/tests, or below a `#[cfg(test)]` in engine/src. */
  const unitTestNames = (id: string) => [...rustText].some(([f, t]) => {
    const re = new RegExp(`\\b${id}\\b`, "g");
    const testFrom = f.includes("/engine/tests/") ? 0 : t.indexOf("#[cfg(test)]");
    return testFrom >= 0 && [...t.matchAll(re)].some((m) => m.index! >= testFrom);
  });
  const defined = definedCases();
  const tsOnlyWhy = (id: string) => {
    const f = defined.get(id);
    const head = f ? (readFileSync(join(REPO, f), "utf8").match(/^(\/\/.*\n)+/)?.[0] ?? "") : "";
    const d = head.match(/\bD\d+\b/)?.[0];
    return d ? `plan 5.6 ${d}` : "TypeScript-only behaviour";
  };

  type Verdict = { tick: "☑" | "☐" | "n/a"; why: string[] };
  const verdict = (r: Row): Verdict => {
    const why: string[] = [], na: string[] = [];
    let ok = 0;
    const rustTests = [...r.cell.matchAll(/Rust test `([^`]+)`/g)].map((m) => m[1]!);
    if (r.cell.startsWith("DEFERRED")) return { tick: "☐", why: [`deferred: ${r.cell.slice(0, 80)}`] };
    // "PENDING (<what it waits for>: …)": verified only outside this repository's runs (a real release).
    if (r.cell.startsWith("PENDING")) return { tick: "☐", why: [`pending: ${/^PENDING \(([^:)]+)/.exec(r.cell)?.[1] ?? r.cell.slice(0, 80)}`] };
    for (const c of r.cases) {
      const res = cases.get(c);
      if (!res) { why.push(`${c}: no result in the rust reports`); continue; }
      if (res.run === "pass" && res.passes === junits.length) ok++;
      else if (res.run === "ts-only") na.push(c);
      else why.push(`${c}: ${res.run === "pass" ? `passed ${res.passes} of ${junits.length} runs` : res.run}`);
    }
    for (const v of r.vectors) {
      if (!existsSync(join(SPEC, "vectors", `${v}.json`))) why.push(`vector ${v}: no spec/vectors/${v}.json`);
      else if (!vectorLoaded(v)) why.push(`vector ${v}: no Rust test loads it`);
      else if (!cargo.green) why.push(`vector ${v}: cargo test is not green`);
      else ok++;
    }
    for (const t of rustTests) {
      if (cargo.passed.has(t)) ok++;
      else why.push(`Rust test ${t}: ${cargo.failed.has(t) ? "FAILED" : cargo.ignored.has(t) ? "ignored" : "not in the cargo test run"}`);
    }
    // "n/a for rust: <why>" in the cell: the row has no Rust code (a repository property, kept shell or JS)
    const naWhy = /n\/a for rust: ([^;|]+)/.exec(r.cell)?.[1]?.trim();
    if (naWhy && !r.cases.length && !rustTests.length && r.vectors.every((v) => !vectorLoaded(v))) return { tick: "n/a", why: [naWhy] };
    if (r.unitOnly && !r.cases.length && !r.vectors.length && !rustTests.length) {
      if (unitTestNames(r.id) && cargo.green) ok++;
      else why.push(unitTestNames(r.id) ? "cargo test is not green" : `UNIT-ONLY: no Rust test names ${r.id} and the cell cites no case`);
    }
    if (!r.cases.length && !r.vectors.length && !rustTests.length && !r.unitOnly) why.push(`not checkable here: "${r.cell.slice(0, 60)}"`);
    if (why.length) return { tick: "☐", why };
    if (ok) return { tick: "☑", why: na.length ? [`ts-only part n/a: ${na.join(", ")}`] : [] };
    return { tick: "n/a", why: [`${na.join(", ")} run under ts only (${[...new Set(na.map(tsOnlyWhy))].join("; ")})`] };
  };

  const all = readChecklist();
  const lines = readFileSync(CHECKLIST, "utf8").split("\n");
  const count: Record<string, Record<string, number>> = {};
  const open: [Row, Verdict][] = [];
  for (const r of all) {
    const v = verdict(r);
    (count[r.part] ??= { "☑": 0, "☐": 0, "n/a": 0 })[v.tick]!++;
    if (v.tick === "☐") open.push([r, v]);
    if (flag("--tick")) {
      const cells = lines[r.at]!.split(" | ");
      cells[cells.length - 1] = v.tick === "n/a" ? `n/a (rust: ${v.why[0]}) |` : `${v.tick} |`;
      lines[r.at] = cells.join(" | ");
    }
  }
  if (flag("--tick")) writeFileSync(CHECKLIST, lines.join("\n"));

  console.log(`Rust tick: ${junits.length} junit report(s); cargo test ${cargo.green ? "green" : "NOT green"} (${cargo.passed.size} passed, ${cargo.failed.size} failed, ${cargo.ignored.size} ignored)\n`);
  console.log("part    rows      ☑      ☐    n/a");
  for (const p of PARTS) {
    const c = count[p];
    if (c) console.log(`${p.padEnd(5)} ${String(c["☑"]! + c["☐"]! + c["n/a"]!).padStart(6)} ${String(c["☑"]).padStart(6)} ${String(c["☐"]).padStart(6)} ${String(c["n/a"]).padStart(6)}`);
  }
  const t = Object.values(count).reduce((a, c) => ({ y: a.y + c["☑"]!, n: a.n + c["☐"]!, x: a.x + c["n/a"]! }), { y: 0, n: 0, x: 0 });
  console.log(`\n${t.y} ticked, ${t.n} not ticked, ${t.x} n/a for rust, of ${all.length} rows${flag("--tick") ? " (written to the checklist)" : " (--tick writes them)"}.`);
  for (const r of all) { const v = verdict(r); if (v.tick === "n/a") console.log(`  n/a ${r.id.padEnd(7)} ${v.why[0]}`); }
  for (const [r, v] of open) console.log(`  ☐   ${r.id.padEnd(7)} ${v.why.join("; ")}`);
  if (cargo.failed.size) console.log(`\ncargo test failures: ${[...cargo.failed].join(", ")}`);
  // Gate item 3: every golden vector file passes in cargo test, so each must be loaded by a Rust test, unless
  // the one row citing it is n/a for rust (a family Rust has no function for, its reason in that row).
  const naVector = new Set(all.filter((r) => verdict(r).tick === "n/a").flatMap((r) => r.vectors));
  const unloaded = readdirSync(join(SPEC, "vectors")).filter((f) => f.endsWith(".json")).map((f) => f.slice(0, -5))
    .filter((v) => !vectorLoaded(v) && !naVector.has(v));
  console.log(unloaded.length ? `\n! ${unloaded.length} vector file(s) no Rust test loads: ${unloaded.join(", ")}` : "\nEvery spec/vectors file is loaded by a Rust test (or its row is n/a for rust).");
  process.exit(t.n || unloaded.length ? 1 : 0);
}

// ── report ───────────────────────────────────────────────────────────────────────────────────────
if (value("--seed-ledger")) { seedLedger(value("--seed-ledger")!); process.exit(0); }
if (flag("--rust")) rustGate();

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
console.log(`Checklist coverage${results ? " (cases must PASS)" : " (cases must EXIST; --run checks they pass)"}\n`);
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
