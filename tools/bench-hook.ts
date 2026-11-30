// bench-hook — how long the agent waits for one status hook, against a fake relay that answers in 0,
// 300 or 2500 ms (docs/hook-outbox-design.md §4). Run from the repo root after `bun run build`:
//
//   bun tools/bench-hook.ts            # outbox on (a live helper drains it) and the no-outbox fallback
//   bun tools/bench-hook.ts --runs 40  # more runs per row
//   NOMO_ENGINE=rust bun tools/bench-hook.ts --runs 40
//                                      # the Rust engine (plugin/bin, built by tools/dev-bin.sh) through a
//                                      # scratch plugin root whose run.sh has the planned tail (plan 4.1),
//                                      # plus the binary alone against the /usr/bin/true floor (plan 7)
//
// FULLY SANDBOXED: HOME and NOMO_CC_DIR point at a fresh temp dir with a fake config.json whose url is a
// local Bun.serve; NOMO_RUNTIME=/usr/bin/true makes any watchdog spawn inert; a stand-in process named
// fake-cc-watchdog.mjs holds the sandbox pidfile stamped with the real version and build, so
// ensureWatchdog takes its normal "already running" path (pidfile, `ps`, bundle hash). The outbox is
// drained by a real courier (src/core/courier.ts) running in THIS process — the live helper. Nothing
// touches ~/.config/cc-status, the real watchdog, or a real relay.

import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createCourier } from "../src/core/courier";
import { writeScratchRunSh } from "./run-sh-tail";

const REPO = join(import.meta.dir, "..");
const RUST = process.env.NOMO_ENGINE === "rust";
const argRuns = process.argv.indexOf("--runs");
const RUNS = argRuns > 0 ? Number(process.argv[argRuns + 1]) || 20 : 20;
const ROOT = mkdtempSync(join(tmpdir(), "nomo-bench-"));
const HOME = join(ROOT, "home");
const CC = join(HOME, ".config", "cc-status");
mkdirSync(join(CC, "sessions"), { recursive: true, mode: 0o700 });

let delayMs = 0;
const ops: string[] = [];
const server = Bun.serve({
  port: 0, hostname: "127.0.0.1", idleTimeout: 30,
  async fetch(req) {
    const body = await req.json().catch(() => ({})) as { op?: string; prio?: number };
    ops.push(`${body.op}/${body.prio}`);
    if (delayMs) await Bun.sleep(delayMs);
    return Response.json({ ok: true });
  },
});
writeFileSync(join(CC, "config.json"), JSON.stringify({
  url: `http://127.0.0.1:${server.port}`, pairingId: randomBytes(16).toString("hex"), // 32 hex, what `pair` mints (the Rust engine refuses any other shape, plan 5.6 D15)
  pcSecret: "s".repeat(32),
  e2eKeyB64: randomBytes(32).toString("base64url"), machineName: "bench",
}), { mode: 0o600 });

// The stand-in helper: alive, identifiable as a watchdog, stamped with THIS build. The Rust engine's build
// stamp is baked in at compile time, so its pidfile names the version only (an unknown build falls back to
// the version rule: confirmed).
const fnv = (b: Uint8Array) => { let h = 0x811c9dc5; for (let i = 0; i < b.length; i++) { h ^= b[i]!; h = Math.imul(h, 0x01000193); } return (h >>> 0).toString(36); };
const version = JSON.parse(readFileSync(join(REPO, "package.json"), "utf8")).version as string;
const fakeHelper = join(ROOT, "fake-cc-watchdog.mjs");
writeFileSync(fakeHelper, "setInterval(() => {}, 1 << 30);\n");
const fake = Bun.spawn(["bun", fakeHelper], { stdio: ["ignore", "ignore", "ignore"] });
writeFileSync(join(CC, "watchdog.pid"), RUST ? `${fake.pid} ${version}` : `${fake.pid} ${version} ${fnv(readFileSync(join(REPO, "plugin/dist/cc-watchdog.mjs")))}`);

// Under rust: a scratch plugin root (scripts/run.sh with the planned tail, the shim, bin/<platform>).
const PLUGIN = join(ROOT, "plugin");
const BIN_NAME = process.platform === "darwin" ? "nomo-darwin" : `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`;
const BIN = join(PLUGIN, "bin", BIN_NAME);
let RUN_SH = join(REPO, "plugin/scripts/run.sh");
if (RUST) {
  mkdirSync(join(PLUGIN, "scripts"), { recursive: true });
  mkdirSync(join(PLUGIN, "bin"), { recursive: true });
  RUN_SH = writeScratchRunSh(REPO, PLUGIN);
  copyFileSync(join(REPO, "plugin/scripts/hook-shim.sh"), join(PLUGIN, "scripts/hook-shim.sh"));
  copyFileSync(join(REPO, "plugin/bin", BIN_NAME), BIN);
  chmodSync(BIN, 0o755);
}

const transcript = join(ROOT, "t.jsonl");
writeFileSync(transcript, [
  JSON.stringify({ type: "user", timestamp: new Date().toISOString(), message: { role: "user", content: "benchmark the hook" } }),
  JSON.stringify({ type: "ai-title", aiTitle: "Benchmark hook latency" }),
].join("\n") + "\n");
const SID = "bench-0000-0000-0000-000000000001";
const env = { ...process.env, HOME, NOMO_CC_DIR: CC, NOMO_RUNTIME: "/usr/bin/true", PATH: process.env.PATH! };
delete (env as Record<string, string | undefined>).NOMO_OUTBOX;
delete (env as Record<string, string | undefined>).NOMO_SKIP_WATCHDOG;
const base = { session_id: SID, transcript_path: transcript, cwd: REPO, permission_mode: "default" };
const payloads: Record<string, object> = {
  SessionStart: { ...base, hook_event_name: "SessionStart", source: "startup" },
  UserPromptSubmit: { ...base, hook_event_name: "UserPromptSubmit", prompt: "benchmark the hook" },
  PreToolUse: { ...base, hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" } },
  PostToolUse: { ...base, hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" }, tool_response: { stdout: "a\nb" } },
};
// The manifests' own shape: run.sh with the old dist path (run.sh reduces it to the entry name under rust).
const hookCmd = ["/bin/sh", RUN_SH, join(RUST ? PLUGIN : join(REPO, "plugin"), "dist/cc-status.mjs")];

async function run(payload: object, cmd: string[] = hookCmd): Promise<number> {
  const t0 = performance.now();
  const p = Bun.spawn(cmd, { env, stdin: "pipe", stdout: "ignore", stderr: "ignore" });
  p.stdin!.write(JSON.stringify(payload));
  p.stdin!.end();
  await p.exited;
  return performance.now() - t0;
}
const pct = (a: number[], p: number) => { const s = [...a].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(p * (s.length - 1) + 0.5))]!; };
const rows: string[] = [];
async function series(label: string, n: number, payload: object, cmd: string[] = hookCmd): Promise<void> {
  await run(payload, cmd); // warm-up
  const xs: number[] = [];
  for (let i = 0; i < n; i++) xs.push(await run(payload, cmd));
  const line = `${label.padEnd(46)} n=${String(n).padStart(2)}  p50=${pct(xs, .5).toFixed(1).padStart(6)} ms  p90=${pct(xs, .9).toFixed(1).padStart(6)} ms  max=${Math.max(...xs).toFixed(1).padStart(6)} ms`;
  rows.push(line);
  console.log(line);
}

const courier = createCourier({ dir: CC });
await courier.start();
const settle = async () => { for (let i = 0; i < 400; i++) { await courier.scan(); await courier.idle(); if (courier.pending() === 0) return; await Bun.sleep(25); } };

await run(payloads.SessionStart!);
await run(payloads.UserPromptSubmit!);
await settle();
console.log(`record created: ${existsSync(join(CC, "sessions", `${SID}.json`))}  relay saw: ${ops.join(",")}`);

console.log(`engine: ${RUST ? `rust (${BIN_NAME} via scratch run.sh)` : "ts (plugin/dist via run.sh)"}`);
if (RUST) {
  // Plan 7 "binary alone": the floor of starting any process, then the binary without run.sh.
  await series("floor /usr/bin/true", RUNS, payloads.PreToolUse!, ["/usr/bin/true"]);
  await series("binary alone, outbox PreToolUse relay 0 ms", RUNS, payloads.PreToolUse!, [BIN, "cc-status"]);
  await settle();
}
for (const outbox of [true, false]) {
  if (!outbox) writeFileSync(join(CC, "no-outbox"), "");
  for (const d of [0, 300, 2500]) {
    delayMs = d;
    for (const ev of ["PreToolUse", "PostToolUse"]) {
      const before = ops.length;
      await series(`${outbox ? "outbox  " : "no-outbox"} ${ev} relay ${d} ms`, d >= 2500 ? Math.min(RUNS, 12) : RUNS, payloads[ev]!);
      await settle();
      if (ops.length === before) console.log("  !! no frame reached the fake relay");
    }
  }
  rmSync(join(CC, "no-outbox"), { force: true });
}
delayMs = 0;
courier.stop();
await courier.idle();
const trace = existsSync(join(CC, "session-trace.log")) ? readFileSync(join(CC, "session-trace.log"), "utf8").trim().split("\n").map((l) => JSON.parse(l) as Record<string, unknown>) : [];
const stats = trace.filter((t) => t.event === "outbox-stats");
for (const s of stats) console.log(`courier: written=${s.written} sent=${s.sent} merged=${s.merged} failed=${s.failed} wait p50/p90/max=${s.waitP50}/${s.waitP90}/${s.waitMax} ms upload p50/p90=${s.uploadP50}/${s.uploadP90} ms fallbacks=${JSON.stringify(s.fallbacks)}`);
console.log(`trace events: ${[...new Set(trace.map((t) => t.event))].join(",") || "none"}`);
console.log(`stand-in helper still alive (never SIGTERMed): ${(() => { try { process.kill(fake.pid, 0); return true; } catch { return false; } })()}`);
fake.kill();
server.stop(true);
rmSync(ROOT, { recursive: true, force: true });
process.exit(0);
