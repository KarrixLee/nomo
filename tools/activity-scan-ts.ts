// Development driver (never shipped): one TypeScript activity scan of the real agent data on this computer
// into a given state dir, with no upload. The TypeScript half of the plan 6.5 step 5 differential; the
// Rust half is `engine/examples/activity_scan.rs` (same arguments, same output files).
//
//   bun tools/activity-scan-ts.ts <state dir> <now ms> [--wait]
//
// Reads <state dir>/activity-days.json and activity-cursor.json when present (a seeded run), scans every
// agent root the environment names, freezes, writes both files back. `--wait` keeps the process alive
// after the save until stdin closes, so `footprint -p <pid>` can read its phys_footprint_peak.
import { readFileSync, writeFileSync } from "node:fs";
import { type Cursor, defaultRoots, freeze, parseState, scanAll, serializeState } from "../src/core/activity.ts";

const [dir, nowArg] = process.argv.slice(2);
const now = Number(nowArg);
if (!dir || !Number.isFinite(now)) { console.error("usage: activity-scan-ts <state dir> <now ms> [--wait]"); process.exit(2); }
const days = `${dir}/activity-days.json`;
const cursorPath = `${dir}/activity-cursor.json`;
const started = Date.now();
const read = (p: string) => { try { return readFileSync(p, "utf8"); } catch { return ""; } };
const state = parseState(read(days));
let cursor: Cursor = {};
try { cursor = JSON.parse(read(cursorPath)) ?? {}; } catch { /* fresh */ }
const save = async () => {
  writeFileSync(days, serializeState(state), { mode: 0o600 });
  writeFileSync(cursorPath, JSON.stringify(cursor), { mode: 0o600 });
};
await scanAll(state, cursor, await defaultRoots(), now, save);
freeze(state, now);
await save();
console.log(`ts scan: ${state.rows.size} rows, ${Object.keys(cursor).length} cursor entries, ${Date.now() - started} ms`);
if (process.argv.includes("--wait")) {
  console.log(`done ${process.pid}`);
  for await (const _ of process.stdin) { /* until closed */ }
}
