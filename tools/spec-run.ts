// spec-run — the behaviour suite on several `bun test` processes at once.
//
//   bun tools/spec-run.ts                 the files split into 4 groups balanced by measured duration
//                                         (spec/spec-durations.json), run concurrently: the quick check
//   bun tools/spec-run.ts -j 6            6 groups
//   bun tools/spec-run.ts --stress 3      3 full copies of the suite at once: a race detector (every
//                                         sandbox is isolated, so copies must not see each other)
//   bun tools/spec-run.ts --record        also rewrite spec/spec-durations.json from this run's timings
//   bun tools/spec-run.ts spec/behaviour/hd   only the files under these paths
//   bun tools/spec-run.ts --keep-logs d   also copy each failing group's log and junit report into d (CI
//                                         points it at spec-gate/, the folder it uploads)
//   bun tools/spec-run.ts -- --bail       anything after `--` goes to every `bun test`
//
// CI's per-push check runs this tool with -j 4 on all three platforms; the sequential `bun test spec/` runs
// once per release and on demand (`[spec-gate]` in a commit message, see spec/README.md).
// Each group writes a junit report; a failing group's log is kept and its path printed. Exit 1 when any
// group fails.

import { spawn } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, relative, resolve } from "node:path";

const REPO = join(import.meta.dir, "..");
const SPEC = join(REPO, "spec");
const DURATIONS = join(SPEC, "spec-durations.json");

const argv = process.argv.slice(2);
const dash = argv.indexOf("--");
const own = dash >= 0 ? argv.slice(0, dash) : argv;
const passthrough = dash >= 0 ? argv.slice(dash + 1) : [];
const num = (flag: string, fallback: number) => {
  const i = own.indexOf(flag);
  if (i < 0 || own[i + 1] === undefined || own[i + 1]!.startsWith("-")) return fallback;
  const n = Number(own[i + 1]);
  if (!Number.isInteger(n) || n < 1) throw new Error(`${flag} needs a positive whole number`);
  return n;
};
const stress = own.includes("--stress") ? num("--stress", 3) : 0;
const jobs = num("-j", 4);
const record = own.includes("--record");
// Only a failing group's files are copied there: the logs themselves stay under the system tmpdir, where the
// sandboxes live too (macOS caps a unix socket path at 104 bytes, so TMPDIR must stay short).
const keepAt = own.indexOf("--keep-logs");
const keepLogs = keepAt >= 0 ? own[keepAt + 1] : undefined;
if (keepAt >= 0 && (!keepLogs || keepLogs.startsWith("-"))) throw new Error("--keep-logs needs a folder");
// Positional arguments narrow the run to files under those paths (e.g. spec/behaviour/hk).
const only = own.filter((a, i) => !a.startsWith("-") && !["-j", "--stress", "--keep-logs"].includes(own[i - 1] ?? "")).map((a) => relative(REPO, resolve(a)));

// Every file `bun test spec/` would run (bun's own test-file name patterns), relative to the repo.
const files = [...new Bun.Glob("spec/**/*{.test,_test,.spec,_spec}.{ts,tsx,js,jsx,mjs,cjs}").scanSync({ cwd: REPO })]
  .filter((f) => !f.includes("/fixtures/") && !f.includes("node_modules/"))
  .filter((f) => !only.length || only.some((p) => f === p || f.startsWith(`${p}/`))).sort();
for (const p of only) if (!files.some((f) => f === p || f.startsWith(`${p}/`))) throw new Error(`spec-run: no test files under ${p}`);

let known: Record<string, number> = {};
try { known = JSON.parse(readFileSync(DURATIONS, "utf8")); } catch { /* none yet: every file weighs the same */ }
const weights = Object.values(known).sort((a, b) => a - b);
const fallback = weights.length ? weights[Math.floor(weights.length / 2)]! : 1;
const weight = (f: string) => known[f] ?? fallback;

/** Longest file first onto the lightest group (LPT): close to balanced for a few hundred files. */
function balance(list: string[], n: number): string[][] {
  const groups = Array.from({ length: Math.min(n, list.length) }, () => ({ files: [] as string[], load: 0 }));
  for (const f of [...list].sort((a, b) => weight(b) - weight(a))) {
    const g = groups.reduce((min, x) => (x.load < min.load ? x : min));
    g.files.push(f);
    g.load += weight(f);
  }
  return groups.map((g) => g.files);
}

const groups = stress ? Array.from({ length: stress }, () => files) : balance(files, jobs);
const dir = mkdtempSync(join(tmpdir(), "nomo-spec-run-"));
console.log(stress
  ? `spec-run: ${stress} full copies of ${files.length} files at once (stress)`
  : `spec-run: ${files.length} files in ${groups.length} groups (≈${groups.map((g) => Math.round(g.reduce((s, f) => s + weight(f), 0))).join(" / ")} s by spec-durations.json)`);

interface Outcome { i: number; code: number | null; s: number; log: string; junit: string; tests: number; failures: number; skipped: number; failed: string[] }

function runGroup(list: string[], i: number): Promise<Outcome> {
  const log = join(dir, `group-${i + 1}.log`);
  const junit = join(dir, `group-${i + 1}.xml`);
  const out = openSync(log, "w");
  const t0 = performance.now();
  // Absolute paths: a bare argument would be a name filter, not a file.
  const child = spawn(process.execPath, ["test", ...list.map((f) => join(REPO, f)), "--reporter=junit", `--reporter-outfile=${junit}`, ...passthrough],
    { cwd: REPO, stdio: ["ignore", out, out], env: process.env });
  return new Promise((resolve) => {
    child.on("close", (code) => {
      let xml = "";
      try { xml = readFileSync(junit, "utf8"); } catch { /* bun died before writing it */ }
      const top = /<testsuites\b[^>]*>/.exec(xml)?.[0] ?? "";
      const attr = (name: string) => Number(new RegExp(`\\b${name}="(\\d+)"`).exec(top)?.[1] ?? 0);
      const failed = [...xml.matchAll(/<testcase\s+name="([^"]*)"[^>]*>\s*<failure/g)].map((m) => m[1]!);
      resolve({ i, code, s: (performance.now() - t0) / 1000, log, junit, tests: attr("tests"), failures: attr("failures"), skipped: attr("skipped"), failed });
    });
  });
}

const t0 = performance.now();
const outcomes = await Promise.all(groups.map(runGroup));
const wall = (performance.now() - t0) / 1000;
let bad = false;
for (const o of outcomes) {
  const ok = o.code === 0 && o.failures === 0;
  bad ||= !ok;
  console.log(`  ${stress ? "copy" : "group"} ${o.i + 1}: ${groups[o.i]!.length} files, ${o.tests} tests, ${o.skipped} skipped, ${o.failures} failed, exit ${o.code}, ${o.s.toFixed(1)} s${ok ? "" : `  → ${o.log}`}`);
  // bun's own summary lines for the group, as printed at the end of its log.
  const summary = readFileSync(o.log, "utf8").split("\n").filter((l) => /^ \d+ (pass|fail|skip|todo)$|^Ran \d+ tests? across/.test(l)).map((l) => l.trim());
  if (summary.length) console.log(`      bun: ${summary.join(" · ")}`);
  for (const name of o.failed) console.log(`      (fail) ${name.replace(/&quot;/g, '"').replace(/&amp;/g, "&").replace(/&lt;/g, "<").replace(/&gt;/g, ">")}`);
  if (!ok && keepLogs) {
    mkdirSync(keepLogs, { recursive: true });
    for (const f of [o.log, o.junit]) if (existsSync(f)) copyFileSync(f, join(keepLogs, basename(f)));
    console.log(`      kept: ${join(keepLogs, basename(o.log))}`);
  }
}
console.log(`spec-run: ${bad ? "FAILED" : "passed"} in ${wall.toFixed(1)} s wall`);

if (record && !stress && !bad) {
  // Per-file time = the sum of its cases' times in the group's junit report.
  const next: Record<string, number> = {};
  for (const o of outcomes) {
    for (const m of readFileSync(o.junit, "utf8").matchAll(/<testcase\b([^>]*)>/g)) {
      const file = /\bfile="([^"]+)"/.exec(m[1]!)?.[1];
      const time = Number(/\btime="([\d.]+)"/.exec(m[1]!)?.[1] ?? 0);
      if (!file) continue;
      const f = relative(REPO, resolve(REPO, file));
      next[f] = (next[f] ?? 0) + time;
    }
    for (const f in next) next[f] = Math.round(next[f]! * 10) / 10;
  }
  writeFileSync(DURATIONS, `${JSON.stringify(Object.fromEntries(Object.entries(next).sort()), null, 1)}\n`);
  console.log(`spec-run: wrote ${relative(REPO, DURATIONS)}`);
}
if (!bad) rmSync(dir, { recursive: true, force: true });
process.exit(bad ? 1 : 0);
