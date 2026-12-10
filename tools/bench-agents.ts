// bench-agents — how long each agent waits for one Nomo status hook, per launch shape (NOM-245, plan 4.1):
//
//   old     2.5.4's line → run.sh → the engine binary              (the Rust engine behind option A)
//   direct  the new line → the engine binary                       (option B, this release)
//
// then the plan §7 "binary alone" reading: the `/usr/bin/true` floor and `<bin> cc-status` with no shell or
// run.sh. (The 2.5.4 TypeScript column was measured on feat/2.5.5-rust-engine before the M13 switch-over;
// the numbers are in the plan, section 8 M12.)
//
// for Claude (PreToolUse), Codex (PreToolUse), Cursor (postToolUse, the installer's line), Devin (the native
// plugin's PostToolUse line) and Antigravity (the wrapper hooks.json runs; it answers `{}` and detaches the
// engine, so its number is the wrapper's own). Each sample is one `/bin/sh -c <line>` with the event on
// stdin, wall time to exit; shapes interleaved, outbox emptied between samples. A hook in Claude Code's exec
// form (`command` + `args`, plugin/hooks/hooks.json since NOM-333) is spawned as Claude Code spawns it: its
// argv with ${CLAUDE_PLUGIN_ROOT} substituted as plain text, no shell.
//
//   bun tools/bench-agents.ts --bin <release nomo binary> [--runs 40]
//
// Pass a RELEASE build (tools/sign-macos.sh --unsigned, or the release workflow's file): a developer's
// build skips the shim upkeep a real hook does. FULLY SANDBOXED: temp HOME and NOMO_CC_DIR, a local fake
// relay, a stand-in helper holding each sandbox's pidfile (so hooks take the outbox path and spawn
// nothing). Nothing touches ~/.config/cc-status or a real relay.

import { execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";

const REPO = join(import.meta.dir, "..");
const arg = (n: string) => { const i = process.argv.indexOf(n); return i > 0 ? process.argv[i + 1] : undefined; };
const RUNS = Number(arg("--runs") ?? 40);
const BIN = arg("--bin");
if (!BIN) throw new Error("usage: bun tools/bench-agents.ts --bin <release nomo binary> [--runs N]");
const OLD = "012602a"; // the tree before NOM-245: its hook lines and Antigravity wrapper
const version = JSON.parse(readFileSync(join(REPO, "plugin/.claude-plugin/plugin.json"), "utf8")).version as string;
const root = mkdtempSync(join(tmpdir(), "nomo-bench-agents-"));
const git = (path: string) => execFileSync("git", ["-C", REPO, "show", `${OLD}:${path}`], { encoding: "utf8" });

const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: async (req) => (await req.text(), Response.json({ ok: true })) });
const helper = join(root, "fake-cc-watchdog.mjs");
writeFileSync(helper, "setInterval(() => {}, 1 << 30);\n");
const fake = Bun.spawn(["bun", helper], { stdio: ["ignore", "ignore", "ignore"] });

/** A plugin tree at <root>/<name>/repo/plugin (the Devin plugin root is <…>/repo), with its own HOME. */
function tree(name: string) {
  const repo = join(root, name, "repo"), plugin = join(repo, "plugin"), home = join(root, name, "home");
  cpSync(join(REPO, "plugin"), plugin, { recursive: true });
  // The copied dist/ already holds the forwarding files; bin/ gets the binary under test, not the dev build.
  rmSync(join(plugin, "bin"), { recursive: true, force: true });
  mkdirSync(join(plugin, "bin"));
  const bin = join(plugin, "bin", process.platform === "darwin" ? "nomo-darwin" : `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`);
  copyFileSync(BIN!, bin);
  chmodSync(bin, 0o755);
  // Claude Code's launcher (NOM-333), as the release workflow ships it.
  copyFileSync(join(REPO, "engine", "nomo-hook.sh"), join(plugin, "bin", "nomo-hook"));
  chmodSync(join(plugin, "bin", "nomo-hook"), 0o755);
  const cc = join(home, ".config", "cc-status");
  mkdirSync(join(cc, "sessions"), { recursive: true, mode: 0o700 });
  writeFileSync(join(cc, "config.json"), JSON.stringify({ url: `http://127.0.0.1:${server.port}`, pairingId: randomBytes(16).toString("hex"), pcSecret: "s".repeat(32), e2eKeyB64: randomBytes(32).toString("base64url"), machineName: "bench" }), { mode: 0o600 });
  // The engine's build stamp is baked in at compile time: a pidfile naming the version only is confirmed.
  writeFileSync(join(cc, "watchdog.pid"), `${fake.pid} ${version}`);
  copyFileSync(join(plugin, "scripts/hook-shim.sh"), join(cc, "hook-shim.sh"));
  chmodSync(join(cc, "hook-shim.sh"), 0o700);
  const rev = /^NOMO_SHIM_REV=(\d+)$/m.exec(readFileSync(join(plugin, "scripts/run.sh"), "utf8"))![1];
  writeFileSync(join(cc, "hook-shim.stamp"), `${rev} ${plugin}\n`, { mode: 0o600 });
  // A Codex rollout for the session (the hook ignores a Codex prompt with no transcript file).
  const rollout = join(home, ".codex", "sessions", "rollout-t1.jsonl");
  mkdirSync(join(home, ".codex", "sessions"), { recursive: true });
  writeFileSync(rollout, `${JSON.stringify({ type: "session_meta", payload: { id: "t1" } })}\n`);
  return { repo, plugin, bin, home, cc, rollout };
}
type Tree = ReturnType<typeof tree>;

/** A hook as a launch: a shell line (shell form), or the argv of exec form with the root still a placeholder. */
type Launch = string | string[];
const manifest = (text: string, event: string): Launch => {
  const h = (JSON.parse(text) as { hooks: Record<string, { hooks: { command: string; args?: string[] }[] }[]> }).hooks[event]![0]!.hooks[0]!;
  return h.args ? [h.command, ...h.args] : h.command;
};
/** The argv Bun spawns for a launch: exec form with the root substituted, else `/bin/sh -c <line>`. */
const argv = (launch: Launch, root: string): string[] =>
  typeof launch === "string" ? ["/bin/sh", "-c", launch] : launch.map((a) => a.replaceAll("${CLAUDE_PLUGIN_ROOT}", root));
const devinHooks = (text: string) => (JSON.parse(text) as Record<string, { hooks: { command: string }[] }[]>).PostToolUse![0]!.hooks[0]!.command;
const PICK = "if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ";
const lines = {
  old: {
    claude: manifest(git("plugin/hooks/hooks.json"), "PreToolUse"),
    codex: manifest(git("plugin/hooks/codex-hooks.json"), "PreToolUse"),
    cursor: (p: string) => `'${p}/scripts/run.sh' '${p}/dist/cursor-status.mjs'`,
    devin: devinHooks(git("hooks.json")),
  },
  direct: {
    claude: manifest(readFileSync(join(REPO, "plugin/hooks/hooks.json"), "utf8"), "PreToolUse"),
    codex: manifest(readFileSync(join(REPO, "plugin/hooks/codex-hooks.json"), "utf8"), "PreToolUse"),
    cursor: (p: string) => `${PICK}[ -x '${p}/bin/'"$NOMOB" ] && exec '${p}/bin/'"$NOMOB" cursor-status; '${p}/scripts/run.sh' '${p}/dist/cursor-status.mjs'`,
    devin: devinHooks(readFileSync(join(REPO, "hooks.json"), "utf8")),
  },
};

const rust = tree("rust");
// The old Antigravity wrapper next to the new one.
writeFileSync(join(rust.plugin, "scripts/antigravity-hook-old.sh"), git("plugin/scripts/antigravity-hook.sh"));
chmodSync(join(rust.plugin, "scripts/antigravity-hook-old.sh"), 0o755);

type Shape = "old" | "direct";
// The tool alternates between samples so every one changes the session and queues a frame (a hook that
// sees no change sends nothing, which would time the lighter path).
let flip = false;
const tool = () => ((flip = !flip) ? { tool_name: "Bash", tool_input: { command: "ls" } } : { tool_name: "Read", tool_input: { file_path: "/tmp/p/a.ts" } });
const events = {
  claude: (_t: Tree) => ({ session_id: "s1", hook_event_name: "PreToolUse", ...tool(), cwd: "/tmp/p", transcript_path: "" }),
  codex: (t: Tree) => ({ session_id: "t1", turn_id: "u1", hook_event_name: "PreToolUse", ...tool(), cwd: "/tmp/p", transcript_path: t.rollout }),
  cursor: (_t: Tree) => ({ cursor_version: "2026.08.11", hook_event_name: "postToolUse", conversation_id: "c1", generation_id: "G1", workspace_roots: ["/tmp/x/api"], ...(flip = !flip, { tool_name: flip ? "Shell" : "Read" }) }),
  devin: (_t: Tree) => ({ hook_event_name: "PostToolUse", session_id: "brawny-shirt", ...(flip = !flip, { tool_name: flip ? "exec" : "read" }) }),
  antigravity: (_t: Tree) => ({ conversationId: "c0ffee00-0000-4000-8000-000000000001", workspacePaths: ["/w/proj"] }),
};
type Agent = keyof typeof events;
function command(agent: Agent, shape: Shape): { cmd: Launch; t: ReturnType<typeof tree> } {
  const t = rust;
  const which = shape;
  if (agent === "antigravity") return { cmd: `'${t.plugin}/scripts/${which === "old" ? "antigravity-hook-old.sh" : "antigravity-hook.sh"}' PostToolUse`, t };
  if (agent === "cursor") return { cmd: lines[which].cursor(t.plugin), t };
  return { cmd: lines[which][agent], t };
}
const noFrame: string[] = [];
async function once(agent: Agent, shape: Shape): Promise<number> {
  const { cmd, t } = command(agent, shape);
  const env = { HOME: t.home, NOMO_CC_DIR: t.cc, PATH: process.env.PATH!, CLAUDE_PLUGIN_ROOT: t.plugin, PLUGIN_ROOT: t.plugin, DEVIN_PLUGIN_ROOT: t.repo, DEVIN_PROJECT_DIR: "/tmp/proj/api", TMPDIR: tmpdir() };
  const startedAt = Date.now() - 1;
  const t0 = performance.now();
  const p = Bun.spawn(argv(cmd, t.plugin), { env, stdin: new Blob([JSON.stringify(events[agent](t))]), stdout: "ignore", stderr: "ignore" });
  await p.exited;
  const ms = performance.now() - t0;
  // Honest numbers only: a hook that exited early would look fast. Claude and Codex queue one frame per
  // sample; a Cursor or Devin tool event in a running session updates its record and sends nothing, so for
  // them the proof is that the hook ran to its liveness stamp. Antigravity's wrapper detaches the engine.
  if (agent === "claude" || agent === "codex") {
    const frames = existsSync(join(t.cc, "outbox")) ? readdirSync(join(t.cc, "outbox")).filter((f) => f.endsWith(".json")).length : 0;
    if (frames !== 1) noFrame.push(`${agent}/${shape}: ${frames} frames`);
  } else if (agent !== "antigravity") {
    const stamp = Number(readFileSync(join(t.cc, `last-hook-${agent}`), "utf8"));
    if (!(stamp >= startedAt)) noFrame.push(`${agent}/${shape}: liveness stamp not advanced`);
  }
  rmSync(join(t.cc, "outbox"), { recursive: true, force: true });
  return ms;
}

const q = (xs: number[], p: number) => [...xs].sort((a, b) => a - b)[Math.min(xs.length - 1, Math.floor(p * xs.length))]!;
const agents = Object.keys(events) as Agent[];
const shapes: Shape[] = ["old", "direct"];
const samples = new Map<string, number[]>();
// Each session starts first, as in real use (a tool event for a session never seen starting queues nothing
// for Codex, Cursor and Devin); then a round of warm-up samples.
const starts: Partial<Record<Agent, (t: Tree) => object>> = {
  claude: (t) => ({ ...events.claude(t), hook_event_name: "UserPromptSubmit", prompt: "Fix the bug" }),
  codex: (t) => ({ ...events.codex(t), hook_event_name: "UserPromptSubmit", prompt: "Fix the bug" }),
  cursor: (t) => ({ ...events.cursor(t), hook_event_name: "beforeSubmitPrompt", prompt: "Fix the bug" }),
  devin: (t) => ({ ...events.devin(t), hook_event_name: "UserPromptSubmit", prompt_id: "p1", prompt: "Fix the bug" }),
};
for (const a of agents) for (const s of shapes) {
  const start = starts[a];
  if (start) {
    const { cmd, t } = command(a, s);
    const env = { HOME: t.home, NOMO_CC_DIR: t.cc, PATH: process.env.PATH!, CLAUDE_PLUGIN_ROOT: t.plugin, PLUGIN_ROOT: t.plugin, DEVIN_PLUGIN_ROOT: t.repo, DEVIN_PROJECT_DIR: "/tmp/proj/api", TMPDIR: tmpdir() };
    await Bun.spawn(argv(cmd, t.plugin), { env, stdin: new Blob([JSON.stringify(start(t))]), stdout: "ignore", stderr: "ignore" }).exited;
    rmSync(join(t.cc, "outbox"), { recursive: true, force: true });
  }
}
for (const a of agents) for (const s of shapes) await once(a, s); // warm caches
noFrame.length = 0;
for (let i = 0; i < RUNS; i++) {
  for (const a of agents) for (const s of shapes) {
    const k = `${a}/${s}`;
    samples.set(k, [...(samples.get(k) ?? []), await once(a, s)]);
  }
}
console.log(`bench-agents: ${RUNS} runs per row, ${process.platform} ${process.arch}, bun ${Bun.version}, binary ${BIN}`);
console.log("| Agent | Rust behind run.sh (old line) p50 / p90 | Rust direct (new line) p50 / p90 |");
console.log("| -- | -- | -- |");
for (const a of agents) {
  const cell = (s: Shape) => { const xs = samples.get(`${a}/${s}`)!; return `${q(xs, 0.5).toFixed(1)} / ${q(xs, 0.9).toFixed(1)} ms`; };
  console.log(`| ${a} | ${cell("old")} | ${cell("direct")} |`);
}

// Plan §7 "binary alone": the floor of starting any process, then the binary with no shell or run.sh, on the
// Claude PreToolUse event in the same sandbox (each sample queues one frame; outbox emptied between samples).
const alone: Record<string, number[]> = { floor: [], binary: [] };
const claudeEnv = { HOME: rust.home, NOMO_CC_DIR: rust.cc, PATH: process.env.PATH!, CLAUDE_PLUGIN_ROOT: rust.plugin, TMPDIR: tmpdir() };
async function bare(cmd: string[]): Promise<number> {
  const t0 = performance.now();
  await Bun.spawn(cmd, { env: claudeEnv, stdin: new Blob([JSON.stringify(events.claude(rust))]), stdout: "ignore", stderr: "ignore" }).exited;
  const ms = performance.now() - t0;
  if (cmd[0] === rust.bin) {
    const frames = existsSync(join(rust.cc, "outbox")) ? readdirSync(join(rust.cc, "outbox")).filter((f) => f.endsWith(".json")).length : 0;
    if (frames !== 1) noFrame.push(`binary alone: ${frames} frames`);
  }
  rmSync(join(rust.cc, "outbox"), { recursive: true, force: true });
  return ms;
}
await bare(["/usr/bin/true"]);
await bare([rust.bin, "cc-status"]);
for (let i = 0; i < RUNS; i++) {
  alone.floor!.push(await bare(["/usr/bin/true"]));
  alone.binary!.push(await bare([rust.bin, "cc-status"]));
}
console.log(`floor /usr/bin/true: ${q(alone.floor!, 0.5).toFixed(1)} / ${q(alone.floor!, 0.9).toFixed(1)} ms (p50 / p90)`);
console.log(`binary alone, cc-status PreToolUse: ${q(alone.binary!, 0.5).toFixed(1)} / ${q(alone.binary!, 0.9).toFixed(1)} ms (p50 / p90)`);
if (noFrame.length) console.log(`WARNING: ${noFrame.length} samples did not do the full work: ${[...new Set(noFrame)].join(", ")}`);
else console.log("every Claude/Codex and binary-alone sample queued exactly one outbox frame; every Cursor/Devin sample ran to its liveness stamp");
fake.kill();
server.stop(true);
if (!process.env.NOMO_BENCH_KEEP) rmSync(root, { recursive: true, force: true }); else console.log(`kept ${root}`);
