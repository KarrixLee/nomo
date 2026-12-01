// The pressure test (NOM-246, plan §7): four rounds against the Rust engine, then the tables and checks against
// the plan's targets. Sandbox only (tools/pressure/README.md).
//
//   bun tools/pressure/run.ts                        all four rounds, full length (about 75 minutes)
//   bun tools/pressure/run.ts --rounds pressure,storm --scale 0.2 --out <dir>
//
// Build the engine first (`tools/dev-bin.sh`) and leave plugin/ alone while it runs.
import { execFileSync, spawn } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { analyzePressure, analyzeSamples, analyzeStorm, print, type Report } from "./analyze";
import { PLAN as mixedPlan } from "./mixed";
import { PLAN as steadyPlan } from "./steady";

const arg = (n: string) => { const i = process.argv.indexOf(n); return i > 0 ? process.argv[i + 1] : undefined; };
const ROUNDS = (arg("--rounds") ?? "steady,mixed,pressure,storm").split(",");
const SCALE = Number(arg("--scale") ?? 1);
const OUT = arg("--out") ?? mkdtempSync(join(tmpdir(), "nomo-pressure-"));
const sh = (cmd: string, args: string[]) => { try { return execFileSync(cmd, args, { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim(); } catch { return ""; } };
mkdirSync(OUT, { recursive: true });
writeFileSync(join(OUT, "run.json"), JSON.stringify({ scale: SCALE, rounds: ROUNDS, commit: sh("git", ["-C", join(import.meta.dir, "../.."), "rev-parse", "--short", "HEAD"]), started: new Date().toISOString(), pmset: sh("pmset", ["-g"]), load: sh("sysctl", ["-n", "vm.loadavg"]) }, null, 1));
console.log(`pressure test → ${OUT} (scale ${SCALE}); power: ${/Now drawing from '([^']+)'/.exec(sh("pmset", ["-g", "batt"]))?.[1] ?? "?"}; load ${sh("sysctl", ["-n", "vm.loadavg"])}`);

/** One helper's footprint, RSS, CPU seconds, threads and open files. */
function sampleHelper(pid: number) {
  const fp = process.platform === "darwin" ? sh("footprint", ["-p", String(pid), "--noCategories"]) : "";
  const time = /^(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)$/.exec(sh("ps", ["-o", "time=", "-p", String(pid)]));
  return {
    fp: /phys_footprint:\s+(\S+ \S+)/.exec(fp)?.[1], peak: /phys_footprint_peak:\s+(\S+ \S+)/.exec(fp)?.[1],
    rssKB: Number(sh("ps", ["-o", "rss=", "-p", String(pid)])),
    cpu: time ? Number(time[1] ?? 0) * 3600 + Number(time[2]) * 60 + Number(time[3]) : NaN,
    threads: sh("ps", ["-M", "-p", String(pid)]).split("\n").length - 1,
    fds: sh("lsof", ["-p", String(pid)]).split("\n").length - 1,
  };
}

/** One round's driver; samples its helper every `everyS` while it runs. */
async function round(name: string, everyS?: number): Promise<string> {
  const dir = join(OUT, name);
  mkdirSync(dir, { recursive: true });
  const kid = spawn("bun", [join(import.meta.dir, `${name}.ts`), dir], {
    env: { ...process.env, PRESSURE_SCALE: String(SCALE) }, stdio: ["ignore", "inherit", "inherit"],
  });
  const done = () => existsSync(join(dir, "rust.done"));
  const exited = () => kid.exitCode !== null;
  console.log(`\n${name}: started ${new Date().toISOString()}`);
  while (!existsSync(join(dir, "rust.pid")) && !exited()) await Bun.sleep(500);
  if (!existsSync(join(dir, "rust.pid"))) throw new Error(`${name}: the driver exited before starting its helper; see ${dir}/rust.log`);
  const pid = Number(readFileSync(join(dir, "rust.pid"), "utf8"));
  const t0 = Date.now();
  const sample = (label: string) => appendFileSync(join(dir, "samples.log"), `${JSON.stringify({ engine: "rust", t: Math.round((Date.now() - t0) / 1000), label, ...sampleHelper(pid) })}\n`);
  for (let i = 0; !done() && !exited(); i++) {
    if (everyS) sample(`m${i}`);
    const next = Date.now() + (everyS ?? 2) * 1000;
    while (Date.now() < next && !done() && !exited()) await Bun.sleep(500);
  }
  if (everyS) sample("final");
  kid.kill("SIGTERM");
  if (kid.exitCode === null) await new Promise((r) => kid.once("exit", r));
  if (!done()) throw new Error(`${name}: the driver exited before finishing; see ${dir}/rust.log`);
  return dir;
}

const reports: Report[] = [];
for (const name of ROUNDS) {
  const dir = await round(name, name === "steady" ? 60 * SCALE : name === "mixed" ? 30 * SCALE : undefined);
  const rep = name === "steady" ? analyzeSamples(dir, "Round 1, steady state", steadyPlan, SCALE)
    : name === "mixed" ? analyzeSamples(dir, "Round 2, mixed providers", mixedPlan, SCALE)
    : name === "pressure" ? analyzePressure(dir) : analyzeStorm(dir);
  print(rep);
  reports.push(rep);
}
writeFileSync(join(OUT, "finished.json"), JSON.stringify({ finished: new Date().toISOString(), load: sh("sysctl", ["-n", "vm.loadavg"]), failures: reports.flatMap((r) => r.failures.map((f) => `${r.title}: ${f}`)) }, null, 1));
console.log(`\n${reports.every((r) => !r.failures.length) ? "ALL ROUNDS PASS" : `FAILURES in ${reports.filter((r) => r.failures.length).map((r) => r.title).join(", ")}`}  (output: ${OUT})`);
process.exit(reports.some((r) => r.failures.length) ? 1 : 0);
