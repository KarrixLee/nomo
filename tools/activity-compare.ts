// Development check (never shipped): are two activity-days.json files the same state? Plan 6.5 step 5.
//
//   bun tools/activity-compare.ts <a/activity-days.json> <b/activity-days.json>
//
// Same state = same header fields and, per (day, agent) row, the same s, t, bitmap, per-model sums and,
// for hot rows, the same k / ss SETS and ko map. Row order and the order inside k/ss follow the order
// files were listed in, which TypeScript's own async recursive readdir does not keep stable from run to
// run, so they are reported but not judged. Prints counts only, never ids or model names' context.
// Exits 1 on any difference.
import { readFileSync } from "node:fs";

type Row = { d: string; a: string; s: number; t: number; b: string; u: Record<string, Record<string, number>>; k?: string[]; ss?: string[]; ko?: Record<string, unknown> };
const load = (p: string) => JSON.parse(readFileSync(p, "utf8")) as { days: Row[] } & Record<string, unknown>;
const [pa, pb] = process.argv.slice(2);
if (!pa || !pb) { console.error("usage: activity-compare <a> <b>"); process.exit(2); }
const a = load(pa), b = load(pb);
const textSame = readFileSync(pa, "utf8") === readFileSync(pb, "utf8");
let bad = 0;
const fail = (what: string) => { bad++; if (bad <= 40) console.log(`  DIFF ${what}`); };

for (const key of ["v", "lastUpload", "lastHash", "lastPairing", "lastVersion", "tz"]) {
  if (JSON.stringify(a[key]) !== JSON.stringify(b[key])) fail(`header ${key}: ${JSON.stringify(a[key])} vs ${JSON.stringify(b[key])}`);
}
const byKey = (rows: Row[]) => new Map(rows.map((r) => [`${r.d}|${r.a}`, r]));
const ra = byKey(a.days), rb = byKey(b.days);
const set = (x?: string[]) => JSON.stringify([...(x ?? [])].sort());
const sortedObj = (o: Record<string, unknown> = {}) => JSON.stringify(Object.keys(o).sort().map((k) => [k, o[k]]));
let hot = 0, ids = 0;
for (const key of new Set([...ra.keys(), ...rb.keys()])) {
  const x = ra.get(key), y = rb.get(key);
  if (!x || !y) { fail(`${key} only in ${x ? "a" : "b"}`); continue; }
  for (const f of ["s", "t", "b"] as const) if (x[f] !== y[f]) fail(`${key} ${f}: ${x[f]} vs ${y[f]}`);
  if (sortedObj(x.u) !== sortedObj(y.u)) fail(`${key} u: ${JSON.stringify(x.u)} vs ${JSON.stringify(y.u)}`);
  if ((x.k === undefined) !== (y.k === undefined)) { fail(`${key} hot in one only`); continue; }
  if (x.k) {
    hot++; ids += x.k.length;
    if (set(x.k) !== set(y.k)) fail(`${key} k: ${x.k.length} vs ${y.k!.length} ids`);
    if (set(x.ss) !== set(y.ss)) fail(`${key} ss: ${x.ss?.length} vs ${y.ss?.length}`);
    if (sortedObj(x.ko) !== sortedObj(y.ko)) fail(`${key} ko differs (${Object.keys(x.ko ?? {}).length} vs ${Object.keys(y.ko ?? {}).length} entries)`);
  }
}
const order = (rows: Row[]) => rows.map((r) => `${r.d}|${r.a}`).join(",");
console.log(`rows ${a.days.length} vs ${b.days.length}, hot ${hot} holding ${ids} ids; byte-identical: ${textSame}; row order identical: ${order(a.days) === order(b.days)}`);
console.log(bad === 0 ? "SAME STATE" : `${bad} difference(s)`);
process.exit(bad === 0 ? 0 : 1);
