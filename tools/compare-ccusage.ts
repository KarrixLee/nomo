// Dev check (not shipped): compare the activity scanner's per-agent token totals with ccusage's.
// Usage: bun tools/compare-ccusage.ts [days=30] [--days-file <activity-days.json>]
// Scans fresh into an in-memory state (never touches ~/.config/cc-status), or with --days-file reads the
// rows a scan already wrote there (the Rust engine's, for the M8 differential), runs ccusage locally with
// telemetry off, and compares the last `days` complete days in the scanner's zone. Exits 1 when an agent
// both tools read differs by more than 0.1%. Agents only one side reads (e.g. Devin) are listed, not judged.
import { readFileSync } from "node:fs";
import { scanAll, defaultRoots, emptyState, localDate, parseState, type Cursor } from "../src/core/activity.ts";

const fileAt = process.argv.indexOf("--days-file");
const daysFile = fileAt > 0 ? process.argv[fileAt + 1] : undefined;
const days = Number(process.argv.slice(2).find((a, i, all) => /^\d+$/.test(a) && all[i - 1] !== "--days-file") ?? 30);
const state = daysFile ? parseState(readFileSync(daysFile, "utf8")) : emptyState();
const cursor: Cursor = {};
if (!daysFile) await scanAll(state, cursor, await defaultRoots(), Date.now());

const tz = state.tz;
const end = localDate(Date.now() - 86_400_000, tz); // yesterday: today is still moving
const start = new Date(Date.parse(`${end}T00:00:00Z`) - (days - 1) * 86_400_000).toISOString().slice(0, 10);
const inWindow = (d: string) => d >= start && d <= end;

const nomo: Record<string, number> = {};
for (const r of state.rows.values()) {
  if (!inWindow(r.d)) continue;
  for (const u of Object.values(r.u)) nomo[r.a] = (nomo[r.a] ?? 0) + u.i + u.cr + u.cw + u.o + (u.r ?? 0);
}

const proc = Bun.spawnSync(
  ["bunx", "ccusage@latest", "daily", "--json", "--by-agent", "--offline", "--timezone", tz],
  { env: { ...process.env, DO_NOT_TRACK: "1" }, stderr: "inherit" },
);
if (proc.exitCode !== 0) { console.error("ccusage failed"); process.exit(2); }
const cc: Record<string, number> = {};
for (const day of JSON.parse(proc.stdout.toString()).daily as { period: string; agents: { agent: string; totalTokens: number }[] }[]) {
  if (!inWindow(day.period)) continue;
  for (const a of day.agents) cc[a.agent] = (cc[a.agent] ?? 0) + a.totalTokens;
}

console.log(`window ${start}..${end} (${tz})`);
let bad = false;
for (const agent of [...new Set([...Object.keys(nomo), ...Object.keys(cc)])].sort()) {
  const n = nomo[agent], c = cc[agent];
  if (n === undefined || c === undefined) { console.log(`${agent.padEnd(12)} nomo ${n ?? "—"}  ccusage ${c ?? "—"}  (one side only)`); continue; }
  const gap = c === 0 ? (n === 0 ? 0 : 100) : ((n - c) / c) * 100;
  if (Math.abs(gap) > 0.1) bad = true;
  console.log(`${agent.padEnd(12)} nomo ${n}  ccusage ${c}  gap ${gap.toFixed(3)}%${Math.abs(gap) > 0.1 ? "  <-- MISMATCH" : ""}`);
}
process.exit(bad ? 1 : 0);
