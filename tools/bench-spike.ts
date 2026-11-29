// bench-spike — M0 of docs/rust-engine-plan.md: the start-up floor of a do-nothing `nomo` binary, direct
// and through the planned `run.sh` tail, against the cost of starting any process at all. Spawned and
// timed exactly like tools/bench-hook.ts (Bun.spawn, the hook JSON on stdin, wall time to exit), so its
// rows compare with bench-hook's "outbox PreToolUse relay 0 ms" row (today's TypeScript hook).
//
//   (cd engine && cargo build --release --target aarch64-apple-darwin && cargo build --release --target x86_64-apple-darwin)
//   lipo -create -output engine/target/universal/nomo-darwin engine/target/*-apple-darwin/release/nomo
//   bun tools/bench-spike.ts [--runs 40]
//
// SANDBOXED: the scratch plugin root, HOME and NOMO_CC_DIR are a fresh temp dir. The scratch run.sh is
// the shipped plugin/scripts/run.sh with its runtime-resolution half replaced by the new tail (plan
// section 4.1); the shipped file is never modified. Its hook-shim upkeep block runs against the sandbox
// cc-status dir, so the first call installs the shim there and every timed call takes the no-write path,
// as on a user's machine.

import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, chmodSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const REPO = join(import.meta.dir, "..");
const argRuns = process.argv.indexOf("--runs");
const RUNS = argRuns > 0 ? Number(process.argv[argRuns + 1]) || 40 : 40;
const ROOT = mkdtempSync(join(tmpdir(), "nomo-spike-"));
const PLUGIN = join(ROOT, "plugin");
const HOME = join(ROOT, "home");
const CC = join(HOME, ".config", "cc-status");
mkdirSync(join(PLUGIN, "scripts"), { recursive: true });
mkdirSync(join(PLUGIN, "bin"), { recursive: true });
mkdirSync(CC, { recursive: true, mode: 0o700 });

// The new tail. Everything above the runtime-resolution half (the hook-shim upkeep) is kept verbatim.
const NEW_TAIL = `# ── ENGINE LAUNCH (plan section 4.1) ─────────────────────────────────────────────────────────────
# $1 is an entry name (cc-status) or the old path form (<root>/dist/cc-status.mjs) that every manifest
# holds today; both reduce to the name with built-ins, no fork. The binary ignores names it does not know.
nomo_entry=\${1##*/}
nomo_entry=\${nomo_entry%.mjs}
[ "$#" -gt 0 ] && shift
case "$0" in */*) nomo_bin=\${0%/*}/../bin ;; *) nomo_bin=../bin ;; esac
# macOS ships one universal file, so no uname fork there; Linux names files after uname -m.
if [ -d /System/Library/CoreServices ]; then
  nomo_bin=$nomo_bin/nomo-darwin
else
  nomo_bin=$nomo_bin/nomo-linux-$(uname -m 2>/dev/null)
fi
[ -x "$nomo_bin" ] && exec "$nomo_bin" "$nomo_entry" "$@"
# No engine for this system: hooks stay silent (exit 0), commands say so.
case "$nomo_entry" in
  pair|unpair|reset|status-cmd|opencode-update)
    echo "Nomo has no engine for this system ($(uname -s) $(uname -m))." >&2
    exit 1 ;;
esac
exit 0
`;
const shipped = readFileSync(join(REPO, "plugin/scripts/run.sh"), "utf8");
const cut = shipped.indexOf("# NEVER LET BUN READ THE USER'S REPO");
if (cut < 0) throw new Error("run.sh layout changed: runtime block marker not found");
const RUN_SH = join(PLUGIN, "scripts/run.sh");
writeFileSync(RUN_SH, shipped.slice(0, cut) + NEW_TAIL);
chmodSync(RUN_SH, 0o755);
// The tail alone, to split (b) into "starting a shell" and "the shim-upkeep block" (diagnostic row).
const TAIL_SH = join(PLUGIN, "scripts/tail-only.sh");
writeFileSync(TAIL_SH, "#!/bin/sh\n" + NEW_TAIL);
copyFileSync(join(REPO, "plugin/scripts/hook-shim.sh"), join(PLUGIN, "scripts/hook-shim.sh"));
const BIN = join(PLUGIN, "bin/nomo-darwin");
copyFileSync(join(REPO, "engine/target/universal/nomo-darwin"), BIN);
chmodSync(BIN, 0o755);

const env = { HOME, NOMO_CC_DIR: CC, PATH: process.env.PATH! };
const payload = JSON.stringify({
  session_id: "bench-0000-0000-0000-000000000001", transcript_path: join(ROOT, "t.jsonl"), cwd: REPO,
  permission_mode: "default", hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" },
});

async function run(cmd: string[]): Promise<number> {
  const t0 = performance.now();
  const p = Bun.spawn(cmd, { env, stdin: "pipe", stdout: "ignore", stderr: "ignore" });
  p.stdin!.write(payload);
  p.stdin!.end();
  const code = await p.exited;
  const ms = performance.now() - t0;
  if (code !== 0) throw new Error(`${cmd.join(" ")} exited ${code}`);
  return ms;
}
const pct = (a: number[], p: number) => { const s = [...a].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(p * (s.length - 1) + 0.5))]!; };

const rows: [string, string[]][] = [
  ["/usr/bin/true", ["/usr/bin/true"]],
  ["/bin/sh -c :", ["/bin/sh", "-c", ":"]],
  ["bun -e ''", ["bun", "--config=/dev/null", "--env-file=/dev/null", "-e", ""]],
  ["(a) nomo cc-status, direct", [BIN, "cc-status"]],
  ["(b) scratch run.sh dist/cc-status.mjs", ["/bin/sh", RUN_SH, join(PLUGIN, "dist/cc-status.mjs")]],
  ["(b') scratch run.sh cc-status", ["/bin/sh", RUN_SH, "cc-status"]],
  // Diagnostics: macOS /bin/sh is a launcher that re-execs /var/select/sh (bash), so these show where (b) goes.
  ["/bin/dash -c :", ["/bin/dash", "-c", ":"]],
  ["tail only, /bin/sh (no shim upkeep)", ["/bin/sh", TAIL_SH, "cc-status"]],
  ["(b) under /bin/dash", ["/bin/dash", RUN_SH, join(PLUGIN, "dist/cc-status.mjs")]],
];
// Interleaved rounds, so a background hiccup lands on every row instead of skewing one.
const samples = rows.map(() => [] as number[]);
for (const [, cmd] of rows) await run(cmd); // warm-up (also installs the sandbox shim once)
for (let i = 0; i < RUNS; i++) for (let r = 0; r < rows.length; r++) samples[r]!.push(await run(rows[r]![1]));
for (let r = 0; r < rows.length; r++) {
  const xs = samples[r]!;
  console.log(`${rows[r]![0].padEnd(40)} n=${xs.length}  p50=${pct(xs, .5).toFixed(2).padStart(6)} ms  p90=${pct(xs, .9).toFixed(2).padStart(6)} ms  max=${Math.max(...xs).toFixed(2).padStart(6)} ms`);
}
rmSync(ROOT, { recursive: true, force: true });
