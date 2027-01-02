// The Nomo plugin upgrade test (plan §6.7, NOM-218 / NOM-231): from the released TypeScript plugin 2.5.4 to
// the Rust-engine build, and back, in a sandbox. Development only, never shipped.
//
//   bun tools/upgrade-test/upgrade-test.ts                 build the engine as 2.5.5 and run every scenario
//   bun tools/upgrade-test/upgrade-test.ts --bin <nomo>    use a developer's build you made (tools/dev-bin.sh)
//     --new-version 2.5.5   the version a fresh build reports (default 2.5.5; ignored with --bin)
//     --out <dir>           where report.json and report.md go (default: a new $TMPDIR/nomo-upgrade-* dir)
//     --keep                keep every sandbox (/tmp/nomo-spec-*) to poke at afterwards
//     --only main,shim,idle,raw,activity,codex-trust   run some of the parts
//
// The sandbox is the behaviour suite's (spec/harness/sandbox.ts): a temp HOME with fake ~/.claude, ~/.codex,
// ~/.cursor, ~/.config/devin and ~/.gemini, the fake relay and the fake phone on the loopback, every process
// under the sandbox's own spawner. Nothing touches the real HOME, agents, relay or network.
//
// Both plugin roots are real trees: the 2.5.4 one is `git archive v2.5.4`, the new one is this checkout's
// plugin/ with the engine binary in bin/ and the forwarding dist/<entry>.mjs files (what M13 ships), its
// manifests bumped to the new version. Every agent runs through the hook line its version installs: the
// Claude and Codex manifests, the Cursor/Devin/Antigravity installers' output, the slash commands. The
// binary is never called directly.
//
// Exit 0 when every check passes, 1 otherwise. The report lists each check with its evidence.

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import * as zlib from "node:zlib";
import { Sandbox } from "../../spec/harness/sandbox";

// ── arguments ────────────────────────────────────────────────────────────────────────────────────
const argv = process.argv.slice(2);
const flag = (name: string) => { const i = argv.indexOf(name); return i === -1 ? undefined : argv[i + 1]; };
const REPO = join(import.meta.dir, "..", "..");
/** The shim revision this checkout installs (run.sh's NOMO_SHIM_REV; 8 since D98). */
const SHIM_REV = /^NOMO_SHIM_REV=(\d+)$/m.exec(readFileSync(join(REPO, "plugin", "scripts", "run.sh"), "utf8"))![1]!;
const OLD_TAG = "v2.5.4";
const OLD = "2.5.4";
const OUT = flag("--out") ?? mkdtempSync(join(tmpdir(), "nomo-upgrade-"));
const ONLY = flag("--only")?.split(",");
if (argv.includes("--keep")) process.env.NOMO_SPEC_KEEP = "1";
const BIN_NAME = process.platform === "darwin" ? "nomo-darwin" : `nomo-linux-${sh0("uname -m")}`;
const runs = (part: string) => !ONLY || ONLY.includes(part);

// ── results ──────────────────────────────────────────────────────────────────────────────────────
interface Check { item: string; name: string; pass: boolean; evidence: string[] }
const checks: Check[] = [];
function check(item: string, name: string, pass: boolean, ...evidence: unknown[]): boolean {
  const ev = evidence.map((e) => (typeof e === "string" ? e : JSON.stringify(e)));
  checks.push({ item, name, pass, evidence: ev });
  console.log(`${pass ? "PASS" : "FAIL"}  [${item}] ${name}${pass ? "" : `\n      ${ev.join("\n      ")}`}`);
  return pass;
}
const notes: string[] = [];
const note = (s: string) => { notes.push(s); console.log(`NOTE  ${s}`); };

// ── small tools ──────────────────────────────────────────────────────────────────────────────────
function sh0(cmd: string, cwd = REPO): string {
  const r = spawnSync("/bin/sh", ["-c", cmd], { cwd, encoding: "utf8" });
  if (r.status !== 0) throw new Error(`${cmd}: exit ${r.status}\n${r.stderr}`);
  return r.stdout.trim();
}
const sha = (b: string | Buffer) => createHash("sha256").update(b).digest("hex");
const fileSha = (p: string) => (existsSync(p) ? sha(readFileSync(p)).slice(0, 16) : "(missing)");
const h12 = (s: string) => createHash("sha1").update(s).digest("base64").slice(0, 12);
const argsOf = (pid: number) => spawnSync("/bin/ps", ["-o", "args=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim();
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const DAY = 86_400_000;

/** Every file under `dir` → {sha, mtime, size}, for "nothing was rewritten" checks. */
function snapshot(dir: string): Map<string, string> {
  const out = new Map<string, string>();
  const walk = (rel: string) => {
    for (const n of readdirSync(join(dir, rel))) {
      const r = rel ? `${rel}/${n}` : n;
      const st = statSync(join(dir, r));
      if (st.isDirectory()) walk(r);
      else out.set(r, `${sha(readFileSync(join(dir, r))).slice(0, 16)} ${st.mtimeMs} ${st.size}`);
    }
  };
  walk("");
  return out;
}
function snapDiff(a: Map<string, string>, b: Map<string, string>): string[] {
  const keys = new Set([...a.keys(), ...b.keys()]);
  return [...keys].filter((k) => a.get(k) !== b.get(k)).sort().map((k) => `${k}: ${a.get(k) ?? "(absent)"} -> ${b.get(k) ?? "(absent)"}`);
}

// ── the two plugin trees ─────────────────────────────────────────────────────────────────────────
interface Trees { old: string; neu: string; version: string; bin: string }

function prepare(): Trees {
  const work = mkdtempSync(join(tmpdir(), "nomo-upgrade-trees-"));
  // 2.5.4, from its tag: the plugin folder and the repo-root hooks.json (the native Devin plugin).
  try { sh0(`git rev-parse -q --verify refs/tags/${OLD_TAG}`); } catch { throw new Error(`no ${OLD_TAG} tag here: run \`git fetch --tags\` first`); }
  const old = join(work, "old");
  mkdirSync(old);
  sh0(`git archive ${OLD_TAG} plugin hooks.json | tar -x -C '${old}'`);

  // The engine: --bin, or a developer's build of this checkout reporting the new version (tools/dev-bin.sh's
  // recipe with engine/VERSION set to it, into its own target dir so plugin/bin and the suite's build stay
  // untouched). A developer's build skips the shim upkeep unless NOMO_DEV_UPKEEP=1, which every sandbox
  // process gets (as the behaviour suite does); a release build does it unasked.
  let bin = flag("--bin");
  if (!bin) {
    const version = flag("--new-version") ?? "2.5.5";
    const versionFile = join(REPO, "engine", "VERSION");
    if (existsSync(versionFile)) throw new Error("engine/VERSION exists: another build is running in this checkout");
    writeFileSync(versionFile, `${version}\n`);
    try {
      console.log(`building the engine as ${version} (engine/target/upgrade-test)…`);
      const r = spawnSync(join(REPO, "engine", "build-release.sh"), [], {
        cwd: REPO, stdio: ["ignore", "inherit", "inherit"],
        env: { ...process.env, NOMO_DEV_BUILD: "1", CARGO_TARGET_DIR: join(REPO, "engine", "target", "upgrade-test") },
      });
      if (r.status !== 0) throw new Error("engine build failed");
    } finally {
      rmSync(versionFile, { force: true });
    }
    bin = join(REPO, "engine", "target", "upgrade-test", "release", "nomo");
  }
  // The sandbox steers the engine with test seams (the fake relay, no browser), which a release build ignores:
  // it would pair with api.nomo.gg (NOM-389).
  const dev = spawnSync(bin, ["--dev-build"]);
  if (dev.status !== 0) throw new Error(`${bin} is not a developer's build (--dev-build exited ${dev.status ?? dev.signal}): use tools/dev-bin.sh's recipe, or leave out --bin`);
  const version = spawnSync(bin, ["--version"], { encoding: "utf8" }).stdout.trim();
  if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error(`${bin} --version said "${version}"`);

  // The new tree: this checkout's plugin (its dist/ holds the forwarding files), the binary in bin/, manifests
  // at `version`.
  const neu = join(work, "new");
  mkdirSync(neu);
  cpSync(join(REPO, "plugin"), join(neu, "plugin"), { recursive: true });
  cpSync(join(REPO, "hooks.json"), join(neu, "hooks.json"));
  rmSync(join(neu, "plugin", "bin"), { recursive: true, force: true });
  mkdirSync(join(neu, "plugin", "bin"));
  cpSync(bin, join(neu, "plugin", "bin", BIN_NAME));
  chmodSync(join(neu, "plugin", "bin", BIN_NAME), 0o755);
  // Claude Code's hook launcher (NOM-333), as the release workflow ships it.
  cpSync(join(REPO, "engine", "nomo-hook.sh"), join(neu, "plugin", "bin", "nomo-hook"));
  chmodSync(join(neu, "plugin", "bin", "nomo-hook"), 0o755);
  for (const m of [".claude-plugin/plugin.json", ".codex-plugin/plugin.json", "antigravity-plugin/plugin.json"]) {
    const p = join(neu, "plugin", m);
    writeFileSync(p, readFileSync(p, "utf8").replace(/"version": "[0-9.]+"/, `"version": "${version}"`));
  }
  console.log(`trees: ${old} (2.5.4)  ${neu} (${version}, ${BIN_NAME} sha256 ${fileSha(bin)})`);
  return { old, neu, version, bin };
}

// ── the sandbox machine ──────────────────────────────────────────────────────────────────────────
/** A user's machine: hooks may spawn the helper, no pre-installed shim (2.5.4's run.sh installs its own), and the shim upkeep of a developer's
 *  engine build switched on (a release build does it unasked). The usage collector is off: a release build ignores the sandbox's
 *  NOMO_AGY_BIN (NOM-359), so its helper would otherwise look for the real agy. */
async function machine(opts: { paired?: boolean; env?: Record<string, string | undefined> } = {}): Promise<Sandbox> {
  return Sandbox.create({ paired: opts.paired ?? true, helper: true, installShim: false, env: { NOMO_DEV_UPKEEP: "1", NOMO_NO_SERVICES: "usage", ...opts.env } });
}

class Machine {
  constructor(readonly sb: Sandbox, readonly t: Trees) {}
  get V() { return this.t.version; }
  // Where each host keeps the plugin (the shim's cache scan reads the same globs).
  claudeRoot(v: string) { return this.sb.path(`~/.claude/plugins/cache/nomo/nomo-cc/${v}`); }
  codexRoot(v: string) { return this.sb.path(`~/.codex/plugins/cache/nomo/nomo/${v}`); }
  get clone() { return this.sb.path("~/.nomo"); } // `bunx nomo-ai`'s checkout: Cursor, Devin, Antigravity
  get cloneRoot() { return join(this.clone, "plugin"); }
  tree(v: string) { return v === OLD ? this.t.old : this.t.neu; }

  /** Install version `v` for Claude, Codex and the clone (replacing whatever was there). */
  install(v: string, what: ("claude" | "codex" | "clone")[] = ["claude", "codex", "clone"]) {
    const put = (src: string, dest: string) => { rmSync(dest, { recursive: true, force: true }); mkdirSync(dirname(dest), { recursive: true }); cpSync(src, dest, { recursive: true }); };
    if (what.includes("claude")) put(join(this.tree(v), "plugin"), this.claudeRoot(v));
    if (what.includes("codex")) put(join(this.tree(v), "plugin"), this.codexRoot(v));
    if (what.includes("clone")) put(this.tree(v), this.clone);
  }
  /** The host removing a version's folder after an update (Claude and Codex both do; running sessions and
   *  the Codex daemon keep the old path). */
  remove(v: string, what: ("claude" | "codex")[] = ["claude", "codex"]) {
    if (what.includes("claude")) rmSync(this.claudeRoot(v), { recursive: true, force: true });
    if (what.includes("codex")) rmSync(this.codexRoot(v), { recursive: true, force: true });
  }

  /** A hook line from a version's manifest (read from the tree, so it outlives a deleted root). An exec-form
   *  hook (Claude Code since NOM-333: the command plus `args`, no shell) comes back as the shell line that
   *  execs the same argv, so every caller can keep running it through /bin/sh. */
  line(v: string, host: "claude" | "codex", event: string): string {
    const m = JSON.parse(readFileSync(join(this.tree(v), "plugin", "hooks", host === "claude" ? "hooks.json" : "codex-hooks.json"), "utf8"));
    const { command, args } = m.hooks[event][0].hooks[0] as { command: string; args?: string[] };
    return args ? `exec "${command}"${args.map((a) => ` '${a}'`).join("")}` : command;
  }
  /** A slash command's n-th code block (the command the agent runs), from a version's commands/*.md. */
  slashCmd(v: string, name: string, n = 0): string {
    const md = readFileSync(join(this.tree(v), "plugin", "commands", `${name}.md`), "utf8");
    const blocks = [...md.matchAll(/^```\n([\s\S]*?)\n```$/gm)].map((m) => m[1]!);
    return blocks[n]!;
  }
  shell(cmd: string, opts: Parameters<Sandbox["exec"]>[1] = {}) { return this.sb.exec(["/bin/sh", "-c", cmd], { timeoutMs: 60_000, ...opts }); }
  claude(v: string, root: string, event: string, stdin: unknown, env: Record<string, string> = {}) {
    return this.shell(this.line(v, "claude", event), { env: { CLAUDE_PLUGIN_ROOT: root, ...env }, stdin });
  }
  codex(v: string, root: string, event: string, stdin: unknown) {
    return this.shell(this.line(v, "codex", event), { env: { PLUGIN_ROOT: root }, stdin });
  }
  slash(v: string, root: string, name: string, n = 0, env: Record<string, string> = {}) {
    return this.shell(this.slashCmd(v, name, n), { env: { CLAUDE_PLUGIN_ROOT: root, ...env } });
  }

  // Installer-written lines (Cursor, Devin, Antigravity), read back from the agents' own config files.
  installers(): { cursor: number | null; devin: number | null; agy: number | null; out: string } {
    // 2.5.4's tree has the JavaScript installers; since NOM-340 (2.5.8) they are the engine's `nomo setup <leg>`.
    const run = (leg: string) => {
      const script = join(this.cloneRoot, "scripts", `${leg}.mjs`);
      const [cmd, ...args] = existsSync(script) ? ["node", script] : [join(this.cloneRoot, "bin", BIN_NAME), "setup", leg];
      return spawnSync(cmd!, args, { env: this.envFor(), encoding: "utf8", timeout: 60_000 });
    };
    const c = run("cursor-install"), d = run("devin-install"), a = run("antigravity-install");
    return { cursor: c.status, devin: d.status, agy: a.status, out: [c, d, a].map((r) => `${r.stdout}${r.stderr}`.trim()).join("\n---\n") };
  }
  /** The sandbox env for a process run outside the spawner (the installers: no hooks). */
  envFor(): Record<string, string> {
    return { PATH: `${this.sb.binDir}:/usr/bin:/bin:/usr/sbin:/sbin`, HOME: this.sb.home, NOMO_CC_DIR: this.sb.ccDir, CODEX_HOME: this.sb.codexHome, TZ: "UTC", LANG: "en_US.UTF-8", NOMO_NO_OPEN: "1" };
  }
  cursorLines(event: string): string[] {
    const f = this.sb.file("~/.cursor/hooks.json");
    return f.exists ? (f.json().hooks?.[event] ?? []).map((h: { command: string }) => h.command).filter((c: string) => c.includes("cursor-status")) : [];
  }
  devinLines(event: string): string[] {
    const f = this.sb.file("~/.config/devin/config.json");
    return f.exists ? (f.json().hooks?.[event] ?? []).flatMap((e: { hooks: { command: string }[] }) => e.hooks.map((h) => h.command)).filter((c: string) => /devin-(status|approve)/.test(c)) : [];
  }
  /** An Antigravity conversation starting: SessionStart and PreInvocation through the installed wrappers. */
  async agy(conversation: string) {
    for (const ev of ["SessionStart", "PreInvocation"]) for (const l of this.agyLines(ev)) await this.shell(l, { stdin: agyStatus(conversation) });
  }
  agyLines(event: string): string[] {
    const f = this.sb.file("~/.gemini/config/hooks.json");
    if (!f.exists) return [];
    const block = f.json().nomo?.[event] ?? [];
    return block.flatMap((e: { command?: string; hooks?: { command: string }[] }) => (e.hooks ? e.hooks.map((h) => h.command) : [e.command!]));
  }

  // ── evidence ───────────────────────────────────────────────────────────────────────────────────
  pidfile() { const [pid, version, build] = this.sb.file("watchdog.pid").text.split(" "); return { pid: Number(pid), version, build, args: pid ? argsOf(Number(pid)) : "" }; }
  /** A session's events sent by hooks or their courier since request `after` (the helper's own beats carry
   *  `x-cc-role: watchdog` and are left out): one per hook that ran. */
  hookEvents(sid: string, after: number) { return this.events(sid).filter((q) => q.n > after && q.headers["x-cc-role"] === undefined); }
  events(sid?: string) { return this.sb.relay.find("POST /v1/cc/event").filter((q) => !sid || q.json?.sessionId === sid); }
  async frame(q: { n: number; status?: number; headers: Record<string, string>; json: any }) {
    const blob = q.json?.blob ? await this.sb.phone.open(q.json.blob).catch((e) => ({ unopenable: String(e) })) : null;
    return { n: q.n, status: q.status, v: q.headers["x-cc-version"], role: q.headers["x-cc-role"], sid: q.json?.sessionId, op: q.json?.op, blob: blob && { status: blob.status, agent: blob.agent, pluginVersion: blob.pluginVersion, ...(blob.unopenable ? { unopenable: blob.unopenable } : {}) } };
  }
  async waitEvent(sid: string, pred: (f: Awaited<ReturnType<Machine["frame"]>>) => boolean, what: string, timeoutMs = 15_000) {
    return this.sb.waitFor(async () => {
      for (const q of this.events(sid)) { if (q.answeredAt === undefined) continue; const f = await this.frame(q); if (pred(f)) return f; }
      return null;
    }, { what, timeoutMs });
  }

  /** One approval through a hook line, answered from the fake phone. Returns stdout and the card's version. */
  async approve(cmd: string | undefined, env: Record<string, string>, stdin: unknown, answer: { decision: string; [k: string]: unknown }) {
    if (!cmd) return { stdout: "", exit: null, cardVersion: "(no card)", error: "no installed hook line for this approval", stderr: "" };
    const count = this.sb.relay.find("POST /v1/cc/decision").length + 1;
    const p = this.sb.startExec(["/bin/sh", "-c", cmd], { env, stdin, timeoutMs: 90_000 });
    let post: any;
    try { post = await this.sb.phone.answerNextDecision(answer, { count, timeoutMs: 30_000 }); } catch (e) { p.kill("SIGKILL"); const r = await p.done; return { stdout: r.stdout, exit: r.exitCode, cardVersion: "(no card)", error: String(e).split("\n")[0], stderr: r.stderr.slice(0, 300) }; }
    const r = await p.done;
    const card = this.sb.relay.find("POST /v1/cc/decision").find((q) => q.json?.requestId === post.requestId);
    return { stdout: r.stdout, exit: r.exitCode, cardVersion: card?.headers["x-cc-version"], ms: r.ms, stderr: r.stderr.slice(0, 300) };
  }
}

// ── agent inputs ─────────────────────────────────────────────────────────────────────────────────
const cc = (sid: string, event: string, extra: Record<string, unknown> = {}) => ({ session_id: sid, hook_event_name: event, cwd: "/tmp/proj", transcript_path: "", ...extra });
const ccPrompt = (sid: string) => cc(sid, "UserPromptSubmit", { prompt: "Fix the bug" });
const ccTool = (sid: string, ev = "PreToolUse") => cc(sid, ev, { tool_name: "Bash", tool_input: { command: "ls" } });
const ccPerm = (m: Machine, sid: string) => cc(sid, "PermissionRequest", { tool_name: "Bash", tool_input: { command: "rm -rf build" }, permission_mode: "default", transcript_path: m.sb.path("~/t.jsonl") });
function cxRollout(m: Machine, id: string) {
  return m.sb.codexRollout(id, [{ type: "session_meta", payload: { id } }, { type: "turn_context", payload: { turn_id: "u1", approval_policy: "untrusted" } }]);
}
const cxPrompt = (m: Machine, id: string) => ({ session_id: id, turn_id: "u1", hook_event_name: "UserPromptSubmit", prompt: "Fix the bug", cwd: "/tmp/proj", transcript_path: cxRollout(m, id) });
const cxStop = (m: Machine, id: string) => ({ session_id: id, turn_id: "u1", hook_event_name: "Stop", cwd: "/tmp/proj", transcript_path: cxRollout(m, id) });
const cxPerm = (m: Machine, id: string) => ({ ...ccPerm(m, id), turn_id: "u1", transcript_path: cxRollout(m, id) });
const cursorPrompt = (id: string) => ({ cursor_version: "2026.08.11", hook_event_name: "beforeSubmitPrompt", conversation_id: id, generation_id: "G1", prompt: "Fix the flaky retry test", workspace_roots: ["/tmp/x/api"] });
const devinPrompt = (id: string) => ({ hook_event_name: "UserPromptSubmit", session_id: id, prompt_id: "p1", prompt: "fix the login bug" });
const devinPerm = (id: string) => ({ hook_event_name: "PermissionRequest", session_id: id, tool_name: "exec", tool_input: { command: "rm -rf build" } });
const DEVIN_ENV = { DEVIN_PROJECT_DIR: "/tmp/proj/api" };
const agyStatus = (conv: string) => ({ conversationId: conv, workspacePaths: ["/w/proj"] });
const agyPerm = (conv: string) => ({ conversationId: conv, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro", stepIdx: 2, transcriptPath: "/nowhere/transcript_full.jsonl", toolCall: { name: "run_command", args: { CommandLine: "rm -rf build", WaitMsBeforeAsync: 5000, toolSummary: "Clean the build dir" } } });
let convN = 100;
const conv = (n: number) => `c0ffee00-0000-4000-8000-${String(n).padStart(12, "0")}`;
const CLAUDE_ALLOW = '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n';
const CODEX_ALLOW = '{"continue":true,"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n';
const DEVIN_APPROVE = '{"decision":"approve"}\n';
const AGY_AUTO = '{"decision":"auto_approve"}\n';

/** One approval in each of Claude, Codex, Devin and Antigravity through the lines installed right now. */
/** `agyConv`: an Antigravity conversation already started (its status hooks are not run here, so the step
 *  starts no helper of its own); without it one is started first. `beforeEach` records state right before each hold. */
async function fourApprovals(m: Machine, item: string, phase: string, claude: { v: string; root: string }, codex: { v: string; root: string }, tag: string, opts: { agyConv?: string; beforeEach?: () => string; devinAnswer?: string } = {}) {
  const c = opts.agyConv ?? conv(convN++);
  if (!opts.agyConv) await m.agy(c);
  const agents: [string, () => Promise<Awaited<ReturnType<Machine["approve"]>>>, string][] = [
    ["claude", () => m.approve(m.line(claude.v, "claude", "PermissionRequest"), { CLAUDE_PLUGIN_ROOT: claude.root }, ccPerm(m, `cl-${tag}`), { decision: "allow" }), CLAUDE_ALLOW],
    ["codex", () => m.approve(m.line(codex.v, "codex", "PermissionRequest"), { PLUGIN_ROOT: codex.root }, cxPerm(m, `cx-${tag}`), { decision: "allow" }), CODEX_ALLOW],
    ["devin", () => m.approve(m.devinLines("PermissionRequest")[0]!, DEVIN_ENV, devinPerm(`dv-${tag}`), { decision: opts.devinAnswer ?? "allow" }), DEVIN_APPROVE],
    ["antigravity", () => m.approve(m.agyLines("PreToolUse")[0]!, {}, agyPerm(c), { decision: "allow_always" }), AGY_AUTO],
  ];
  for (const [agent, run, want] of agents) {
    const before = opts.beforeEach?.() ?? "";
    const r = await run();
    check(item, `${phase}: ${agent} approval answered from the phone`, r.exit === 0 && r.stdout === want, { stdout: r.stdout, card: r.cardVersion, ms: r.ms, ...(r.error ? { error: r.error, stderr: r.stderr } : {}) }, before);
  }
}

/** Devin runs every matching hook: start every installed PermissionRequest line at once, answer every
 *  card that appears, and count the cards. */
async function devinCards(m: Machine, sid: string) {
  const sb = m.sb;
  const cardsBefore = sb.relay.find("POST /v1/cc/decision").length;
  const lines = m.devinLines("PermissionRequest");
  const procs = lines.map((l) => sb.startExec(["/bin/sh", "-c", l], { env: DEVIN_ENV, stdin: devinPerm(sid), timeoutMs: 90_000 }));
  await sb.waitFor(() => sb.relay.find("POST /v1/cc/decision").length - cardsBefore >= lines.length || null, { what: "every Devin hold's card", timeoutMs: 20_000 }).catch(() => undefined);
  await Bun.sleep(1000); // a card from a second hook would land in this window
  const cards = sb.relay.find("POST /v1/cc/decision").slice(cardsBefore);
  for (const c of cards) sb.relay.answer(c.json.requestId, await sb.phone.answer({ requestId: c.json.requestId, decision: "allow" }));
  const outs = await Promise.all(procs.map((p) => p.done));
  return { cards: cards.length, hookLines: lines.length, outputs: outs.map((o) => o.stdout) };
}

// ── scenario: the main machine (items 1, 2, 3, 6, 7, 8) ─────────────────────────────────────────
async function mainFlow(t: Trees) {
  const sb = await machine({ paired: false });
  const m = new Machine(sb, t);
  const V = t.version;
  try {
    // ── 2.5.4 installed: Claude and Codex plugins, the clone for Cursor/Devin/Antigravity, Codex notify ──
    for (const d of ["~/.cursor", "~/.config/devin", "~/.gemini/config", "~/.codex"]) mkdirSync(sb.path(d), { recursive: true });
    m.install(OLD);
    const inst = m.installers();
    check("setup", "2.5.4 installers wire Cursor, Devin and Antigravity", inst.cursor === 0 && inst.devin === 0 && inst.agy === 0, inst);
    sb.write("~/.codex/config.toml", `notify = ${JSON.stringify([sb.path("hook-shim.sh"), "codex-notify"])}\n`, { mode: 0o644 });
    const oldLines = { cursor: m.cursorLines("beforeSubmitPrompt"), devin: m.devinLines("PermissionRequest"), agy: m.agyLines("PreToolUse") };

    // ── pairing, by 2.5.4's own /nomo-cc:pair (step 1, the phone claims, step 2 waits) ──
    const pair = await m.slash(OLD, m.claudeRoot(OLD), "pair", 0);
    await sb.phone.claim({ deviceName: "Upgrade iPhone" });
    const wait = await m.slash(OLD, m.claudeRoot(OLD), "pair", 2);
    const cfg0 = sb.file("config.json");
    check("1", "2.5.4 pairs (config.json complete, 0600)", pair.exitCode === 0 && wait.exitCode === 0 && !!cfg0.json().e2eKeyB64 && cfg0.mode === "0600", { pair: pair.stdout.slice(-200), wait: wait.stdout.slice(-200), keys: Object.keys(cfg0.json()), mode: cfg0.mode });
    const H0 = sha(cfg0.text);

    // ── a day on 2.5.4: every agent once ──
    await m.claude(OLD, m.claudeRoot(OLD), "SessionStart", cc("s-a", "SessionStart"));
    await m.claude(OLD, m.claudeRoot(OLD), "UserPromptSubmit", ccPrompt("s-a"));
    await m.claude(OLD, m.claudeRoot(OLD), "Stop", cc("s-a", "Stop"));
    await m.codex(OLD, m.codexRoot(OLD), "UserPromptSubmit", cxPrompt(m, "t-a"));
    for (const l of oldLines.cursor) await m.shell(l, { stdin: cursorPrompt("cur-a") });
    for (const l of m.devinLines("UserPromptSubmit")) await m.shell(l, { env: DEVIN_ENV, stdin: devinPrompt("dv-a") });
    await m.agy(conv(1));
    const oldHelper = await sb.waitFor(() => { const p = m.pidfile(); return p.version === OLD && alive(p.pid) ? p : null; }, { what: "the 2.5.4 helper", timeoutMs: 20_000 });
    check("setup", "the 2.5.4 helper runs (spawned by a 2.5.4 hook)", oldHelper.args.includes(`/dist/cc-watchdog.mjs`), oldHelper);
    const stamp0 = sb.file("hook-shim.stamp").text.trim();
    check("7", "2.5.4 installed its rev-4 shim", stamp0.startsWith("4 ") && fileSha(sb.path("hook-shim.sh")) === fileSha(join(t.old, "plugin/scripts/hook-shim.sh")), { stamp: stamp0, shim: fileSha(sb.path("hook-shim.sh")) });
    const agentsSeen: Record<string, string> = {};
    for (const s of ["s-a", "t-a", "cur-a", "dv-a", conv(1)]) agentsSeen[s] = await m.waitEvent(s, (f) => f.status === 200, `${s} delivered`).then((f) => `${f.blob?.agent}/${f.blob?.status}@${f.v}`, () => "NOT DELIVERED");
    check("setup", "every agent delivered on 2.5.4", Object.values(agentsSeen).every((v) => v !== "NOT DELIVERED"), agentsSeen);

    // Baseline: the sandbox drives 2.5.4's approvals (so a later failure is the engine's, not the harness's).
    await fourApprovals(m, "3", "baseline on 2.5.4", { v: OLD, root: m.claudeRoot(OLD) }, { v: OLD, root: m.codexRoot(OLD) }, "base", { devinAnswer: "allow_always" });

    // ── state before the update ──
    const midConv = conv(50); // an Antigravity conversation started on 2.5.4, asked for approval after the update
    await m.agy(midConv);
    await m.claude(OLD, m.claudeRoot(OLD), "UserPromptSubmit", ccPrompt("s-x")); // the turn that spans the update
    await m.claude(OLD, m.claudeRoot(OLD), "PreToolUse", ccTool("s-x"));
    // An approval left open across the update, on 2.5.4.
    const decisionsBefore = sb.relay.find("POST /v1/cc/decision").length;
    const openHold = sb.startExec(["/bin/sh", "-c", m.line(OLD, "claude", "PermissionRequest")], { env: { CLAUDE_PLUGIN_ROOT: m.claudeRoot(OLD) }, stdin: ccPerm(m, "s-hold"), timeoutMs: 180_000 });
    const holdPost = await sb.relay.waitFor("POST /v1/cc/decision", { count: decisionsBefore + 1, timeoutMs: 20_000 });
    await sb.waitFor(() => sb.file("sessions/s-hold.hold").exists, { what: "the 2.5.4 hold marker" });

    // Item 6 runs on a frozen copy of this state dir, so the live helpers cannot race it. An outbox frame
    // written by a 2.5.4 hook goes in too: the 2.5.4 helper is paused for the length of one hook.
    process.kill(oldHelper.pid, "SIGSTOP");
    await m.claude(OLD, m.claudeRoot(OLD), "PostToolUse", ccTool("s-x", "PostToolUse"));
    const copy = join(sb.root, "state-copy");
    cpSync(sb.ccDir, copy, { recursive: true, preserveTimestamps: true });
    process.kill(oldHelper.pid, "SIGCONT");
    await sb.waitFor(() => sb.ls("outbox").length === 0 || null, { what: "the 2.5.4 courier to drain the paused frame", timeoutMs: 15_000 });
    await oldFilesAreRead(m, copy);

    // ── THE UPDATE: new folders for Claude and Codex (the old ones deleted, as both hosts do), the clone
    // pulled. Live sessions and the Codex daemon keep the old paths; installers are not re-run yet. ──
    check("1", "config.json unchanged by a day on 2.5.4", sha(sb.file("config.json").text) === H0, { sha: H0.slice(0, 16) });
    const updateAt = sb.relay.requests.length;
    m.install(V);
    m.remove(OLD);
    check("3", "the 2.5.4 helper is still alive after the files changed", alive(oldHelper.pid) && m.pidfile().pid === oldHelper.pid, m.pidfile());

    // Item 3, first half: one approval per agent while the 2.5.4 helper still runs.
    await fourApprovals(m, "3", "after update, 2.5.4 helper alive", { v: V, root: m.claudeRoot(V) }, { v: V, root: m.codexRoot(V) }, "mid",
      { agyConv: midConv, beforeEach: () => { const p = m.pidfile(); return `before: watchdog.pid ${p.pid} ${p.version} alive=${alive(p.pid)}`; } });
    const afterMid = m.pidfile();
    check("3", "the Rust holds left the 2.5.4 helper running (helper not yet taken over)", afterMid.pid === oldHelper.pid && alive(oldHelper.pid), afterMid);
    const midCards = sb.relay.find("POST /v1/cc/decision").slice(-4).map((q) => q.headers["x-cc-version"]);
    check("3", "those four cards were posted by the new engine", midCards.every((v) => v === V), midCards);

    // The approval opened on 2.5.4 before the update, answered now.
    sb.relay.answer(holdPost.json.requestId, await sb.phone.answer({ requestId: holdPost.json.requestId, decision: "allow" }));
    const held = await openHold.done;
    check("3", "an approval opened on 2.5.4 before the update is answered after it", held.exitCode === 0 && held.stdout === CLAUDE_ALLOW, { stdout: held.stdout, card: holdPost.headers["x-cc-version"] });

    // ── Item 2: the turn finishes on the new build, through the stale 2.5.4 path the session still holds ──
    const r1 = await m.claude(OLD, m.claudeRoot(OLD), "PostToolUse", ccTool("s-x", "PostToolUse"));
    const r2 = await m.claude(OLD, m.claudeRoot(OLD), "Stop", cc("s-x", "Stop"));
    check("2", "the stale-root hooks exit 0 in silence", [r1, r2].every((r) => r.exitCode === 0 && r.stdout === ""), [r1, r2].map((r) => ({ exit: r.exitCode, stdout: r.stdout, stderr: r.stderr.slice(0, 200) })));
    const done = await m.waitEvent("s-x", (f) => f.op === "done" && f.status === 200, "s-x's done to be delivered").catch((e) => String(e));
    const xFrames = await Promise.all(m.events("s-x").map((q) => m.frame(q)));
    const statuses = xFrames.filter((f) => f.status === 200).map((f) => `${f.blob?.status}@${f.v}`);
    check("2", "the phone sees working → done across the update", typeof done === "object" && statuses[0]?.startsWith("working@2.5.4") === true && statuses.at(-1) === `done@${V}`, statuses);
    // The hook writes the done with its debt key; the courier removes the key once the relay has it.
    const t2 = Date.now();
    const settled = await sb.waitFor(() => { const f = sb.file("sessions/s-x.json"); return !f.exists || !f.text.includes("donePending") ? f : null; }, { what: "s-x's donePending to clear", timeoutMs: 15_000 }).catch(() => sb.file("sessions/s-x.json"));
    check("2", "the record has no donePending", !settled.exists || !settled.text.includes("donePending"),
      settled.exists ? { op: settled.json().op, sentDone: settled.json().sentDone, pluginVersion: settled.json().pluginVersion, keys: Object.keys(settled.json()).join(","), clearedWithinMs: Date.now() - t2 } : "record retired");

    // ── Item 1: the first event after the update ──
    const firstAfter = sb.relay.requests.slice(updateAt).find((q) => q.route === "POST /v1/cc/event");
    if (firstAfter) await sb.relay.answered(firstAfter);
    const f1 = firstAfter ? await m.frame(firstAfter) : null;
    check("1", "the first event after the update returns 200 with a blob the phone opens", !!f1 && f1.status === 200 && !!f1.blob && !("unopenable" in f1.blob), f1);

    // ── the helper hands over to the new engine ──
    const rust = await sb.waitFor(() => { const p = m.pidfile(); return p.version === V && alive(p.pid) ? p : null; }, { what: `a ${V} helper`, timeoutMs: 20_000 }).catch(() => m.pidfile());
    const t3 = Date.now();
    await sb.waitFor(() => !alive(oldHelper.pid) || null, { what: "the 2.5.4 helper to exit", timeoutMs: 15_000 }).catch(() => undefined);
    check("3", "the new engine's helper took over (watchdog.pid version and process)", rust.version === V && rust.args.includes(`/bin/${BIN_NAME} cc-watchdog`) && !alive(oldHelper.pid),
      { pidfile: `${rust.pid} ${rust.version} ${rust.build}`, ps: rust.args, oldHelperAlive: alive(oldHelper.pid), oldHelperGoneWithinMs: Date.now() - t3 });

    // Installers re-run (`bunx nomo-ai`): new lines replace the old ones, never added beside them.
    const inst2 = m.installers();
    const counts = { cursor: m.cursorLines("beforeSubmitPrompt").length, devin: m.devinLines("PermissionRequest").length, agy: m.agyLines("PreToolUse").length };
    check("3", "new installers replace their 2.5.4 lines (one Nomo line per event)", inst2.cursor === 0 && inst2.devin === 0 && inst2.agy === 0 && counts.cursor === 1 && counts.devin === 1 && counts.agy === 1,
      counts, { devinLine: m.devinLines("PermissionRequest")[0]?.slice(0, 120) });

    // Item 3, second half: one approval per agent with the new helper in charge.
    await fourApprovals(m, "3", "new helper in charge", { v: V, root: m.claudeRoot(V) }, { v: V, root: m.codexRoot(V) }, "late");
    const lateCards = sb.relay.find("POST /v1/cc/decision").slice(-4).map((q) => q.headers["x-cc-version"]);
    check("3", "those four cards were posted by the new engine", lateCards.every((v) => v === V), lateCards);

    // Every agent delivers through the new build: the old Cursor line (before the re-run, through run.sh), the
    // new lines, the stale Codex line the daemon still holds, and notify.
    const curOld = await m.shell(oldLines.cursor[0]!, { stdin: cursorPrompt("cur-old-line") });
    const curNew = await m.shell(m.cursorLines("beforeSubmitPrompt")[0]!, { stdin: cursorPrompt("cur-new-line") });
    for (const l of m.devinLines("UserPromptSubmit")) await m.shell(l, { env: DEVIN_ENV, stdin: devinPrompt("dv-b") });
    await m.agy(conv(2));
    await m.codex(V, m.codexRoot(V), "UserPromptSubmit", cxPrompt(m, "t-new"));
    const staleCx = await m.codex(OLD, m.codexRoot(OLD), "UserPromptSubmit", cxPrompt(m, "t-stale"));
    const notify = await sb.exec([sb.path("hook-shim.sh"), "codex-notify", JSON.stringify({ type: "agent-turn-complete", "thread-id": "t-stale", "turn-id": "u1", cwd: "/tmp/proj", "input-messages": ["Fix the bug"] })]);
    const delivered: Record<string, unknown> = {};
    for (const s of ["cur-old-line", "cur-new-line", "dv-b", conv(2), "t-new", "t-stale"]) {
      delivered[s] = await m.waitEvent(s, (f) => f.status === 200 && f.v === V, `${s} delivered by ${V}`).then((f) => `${f.blob?.agent}/${f.blob?.status}@${f.v}`, () => "NOT DELIVERED");
    }
    const notifyDone = await m.waitEvent("t-stale", (f) => f.op === "done" && f.status === 200, "notify's done").then((f) => `${f.op}@${f.v}`, () => "NOT DELIVERED");
    check("7", "after the update every agent delivers through the new engine (old Cursor line, new lines, stale Codex daemon line, notify)",
      Object.values(delivered).every((v) => v !== "NOT DELIVERED") && notifyDone !== "NOT DELIVERED" && [curOld, curNew, staleCx, notify].every((r) => r.exitCode === 0), { ...delivered, notify: notifyDone });
    const stamp1 = sb.file("hook-shim.stamp").text.trim();
    check("7", `the engine upgraded the installed shim to rev ${SHIM_REV}`, stamp1.startsWith(`${SHIM_REV} `) && fileSha(sb.path("hook-shim.sh")) === fileSha(join(t.neu, "plugin/scripts/hook-shim.sh")), { stamp: stamp1, shim: fileSha(sb.path("hook-shim.sh")) });
    check("1", "config.json byte-identical after the update", sha(sb.file("config.json").text) === H0, { before: H0.slice(0, 16), after: sha(sb.file("config.json").text).slice(0, 16) });

    // ── Item 8: DOWNGRADE to 2.5.4 over the new build, by the rollback recipe (owner decision, plan 5.5):
    //   1. `bunx nomo-ai@2.5.5 uninstall --cursor --devin` while ~/.nomo is still 2.5.5 (nomo-ai runs
    //      ~/.nomo's installers, and only 2.5.5's recognise both line shapes);
    //   2. install 2.5.4 (its installers then add one line each).
    // Re-running 2.5.4's installers without step 1 doubles the lines: the raw path (rawDowngradeFlow). ──
    const rustHelper = m.pidfile();
    const un = spawnSync(t.bin, ["setup", "uninstall", "--cursor", "--devin"], { env: m.envFor(), encoding: "utf8", timeout: 60_000 }); // `nomo setup` (NOM-340), what `nomo-ai uninstall` runs since 2.5.8
    const left = { cursor: Object.values(sb.file("~/.cursor/hooks.json").json().hooks ?? {}).flat().length, devin: m.devinLines("PermissionRequest").length + m.devinLines("UserPromptSubmit").length };
    check("8", "rollback step 1: 2.5.5's `nomo-ai uninstall --cursor --devin` leaves no Nomo line in either config", un.status === 0 && left.cursor === 0 && left.devin === 0,
      { exit: un.status, nomoLinesLeft: left, out: `${un.stdout}${un.stderr}`.split("\n").filter((l) => /removed|nothing|FAILED|no Nomo/i.test(l)).slice(0, 6) });
    m.install(OLD);
    m.remove(V);
    const inst3 = m.installers();
    const dcounts = { cursor: m.cursorLines("beforeSubmitPrompt"), devin: m.devinLines("PermissionRequest"), agy: m.agyLines("PreToolUse").length };
    const oldShape = (c: string) => c.startsWith("'") && c.includes("/scripts/run.sh' ");
    check("8", "rollback step 2: 2.5.4's installers add exactly one (2.5.4-shape) line each", inst3.cursor === 0 && inst3.devin === 0 && inst3.agy === 0 && dcounts.cursor.length === 1 && dcounts.devin.length === 1 && [...dcounts.cursor, ...dcounts.devin].every(oldShape),
      { cursor: dcounts.cursor.map((c) => c.slice(0, 90)), devin: dcounts.devin.map((c) => c.slice(0, 90)), agy: dcounts.agy });
    const one = await devinCards(m, "dv-one");
    check("8", "after the rollback one Devin approval shows one card", one.cards === 1, one);

    const downAt = sb.relay.requests.length;
    await m.claude(OLD, m.claudeRoot(OLD), "UserPromptSubmit", ccPrompt("s-down"));
    for (const l of m.cursorLines("beforeSubmitPrompt")) await m.shell(l, { stdin: cursorPrompt("cur-down") });
    for (const l of m.devinLines("UserPromptSubmit")) await m.shell(l, { env: DEVIN_ENV, stdin: devinPrompt("dv-down") });
    await m.agy(conv(3));
    // A Codex daemon still holding the NEW line, its root deleted: the rev-6 shim must launch the 2.5.4 layout.
    const staleNew = await m.codex(V, m.codexRoot(V), "UserPromptSubmit", cxPrompt(m, "t-down"));
    const down: Record<string, unknown> = {};
    for (const s of ["s-down", "cur-down", "dv-down", conv(3), "t-down"]) {
      down[s] = await m.waitEvent(s, (f) => f.status === 200 && f.v === OLD, `${s} delivered by 2.5.4`).then((f) => `${f.blob?.agent}/${f.blob?.status}@${f.v}`, () => "NOT DELIVERED");
    }
    await Bun.sleep(1500); // a second delivery of the same hook would land in this window
    const perHook1 = Object.fromEntries(["cur-down", "dv-down"].map((s) => [s, m.hookEvents(s, downAt).length]));
    check("8", "after the rollback every agent delivers through 2.5.4, once per hook (Codex through the rev-6 shim)", Object.values(down).every((v) => v !== "NOT DELIVERED") && staleNew.exitCode === 0 && Object.values(perHook1).every((n) => n === 1), down, { eventsPerSingleHook: perHook1 });
    const stamp2 = sb.file("hook-shim.stamp").text.trim();
    check("8", `2.5.4 leaves the rev-${SHIM_REV} shim in place (the rev only moves forward)`, stamp2.startsWith(`${SHIM_REV} `) && fileSha(sb.path("hook-shim.sh")) === fileSha(join(t.neu, "plugin/scripts/hook-shim.sh")), { stamp: stamp2 });
    const stillRust = m.pidfile();
    check("8", "2.5.4 hooks leave the newer helper running", stillRust.pid === rustHelper.pid && alive(rustHelper.pid), { before: `${rustHelper.pid} ${rustHelper.version}`, now: `${stillRust.pid} ${stillRust.version}` });
    const downAppr = await m.approve(m.line(OLD, "claude", "PermissionRequest"), { CLAUDE_PLUGIN_ROOT: m.claudeRoot(OLD) }, ccPerm(m, "cl-down"), { decision: "allow" });
    check("8", "a 2.5.4 approval works next to the newer helper", downAppr.exit === 0 && downAppr.stdout === CLAUDE_ALLOW, downAppr);

    const reset = await m.slash(OLD, m.claudeRoot(OLD), "reset");
    const gone = await sb.waitFor(() => !alive(rustHelper.pid) || null, { what: "the new helper to stop at reset", timeoutMs: 10_000 }).then(() => true, () => false);
    await m.claude(OLD, m.claudeRoot(OLD), "UserPromptSubmit", ccPrompt("s-down2"));
    const back = await sb.waitFor(() => { const p = m.pidfile(); return p.version === OLD && alive(p.pid) ? p : null; }, { what: "a 2.5.4 helper after reset", timeoutMs: 20_000 }).catch(() => m.pidfile());
    check("8", "at /nomo-cc:reset the new helper stops and 2.5.4 starts its own", reset.exitCode === 0 && gone && back.version === OLD && back.args.includes(`${m.claudeRoot(OLD)}/dist/cc-watchdog.mjs`),
      { reset: reset.stdout.split("\n").slice(0, 4).join(" | "), newHelperGone: gone, pidfile: `${back.pid} ${back.version}`, ps: back.args });
    check("8", "still paired after the downgrade (config.json byte-identical)", sha(sb.file("config.json").text) === H0);
  } catch (e) {
    check("main", "the main scenario ran to the end", false, String((e as Error).stack ?? e));
    writeFileSync(join(OUT, "main-sandbox-report.txt"), await sb.report());
    note(`main sandbox report: ${join(OUT, "main-sandbox-report.txt")}`);
  } finally {
    await sb.close().catch((e) => note(`main sandbox close: ${e}`));
  }
}

// ── item 6: every 2.5.4 file is read by the new engine, nothing rewritten, status-cmd the same ──────
async function oldFilesAreRead(m: Machine, copy: string) {
  // Approvals paused by 2.5.4's own /nomo-cc:approvals off (the no-hold flag), in the copy only.
  const off = await m.shell(m.slashCmd(OLD, "approvals").replaceAll("<on|off|status>", "off"), { env: { CLAUDE_PLUGIN_ROOT: m.claudeRoot(OLD), NOMO_CC_DIR: copy } });
  if (off.exitCode !== 0) note(`item 6: 2.5.4 approvals off exited ${off.exitCode}: ${off.stdout}`);
  const present = snapshot(copy);
  check("6", "2.5.4 files present in the frozen state dir", true, [...present.keys()].join(", "));
  const agents = ["claude", "codex", "cursor", "devin", "antigravity"];
  const statusOf = async (v: string, root: string) => {
    const out: string[] = [];
    for (const a of agents) {
      const cmd = m.slashCmd(v, "status").replace(/status-cmd\.mjs" claude/, `status-cmd.mjs" ${a}`).replace(/status-cmd claude/, `status-cmd ${a}`);
      const r = await m.shell(cmd, { env: { CLAUDE_PLUGIN_ROOT: root, NOMO_CC_DIR: copy } });
      out.push(`── ${a} (exit ${r.exitCode})\n${r.stdout}`);
    }
    return out.join("\n");
  };
  // The 2.5.4 root is still installed; the new one is a separate copy until the update.
  const newRoot = join(m.sb.root, "status-new-root");
  cpSync(join(m.t.neu, "plugin"), newRoot, { recursive: true });
  const oldOut = await statusOf(OLD, m.claudeRoot(OLD));
  const s1 = snapshot(copy);
  const newOut = await statusOf(m.V, newRoot);
  const s2 = snapshot(copy);
  writeFileSync(join(OUT, "status-cmd-2.5.4.txt"), oldOut);
  writeFileSync(join(OUT, `status-cmd-${m.V}.txt`), newOut);
  const upkeep = (d: string) => d.startsWith("hook-shim.");
  const ctl = snapDiff(present, s1);
  const changed = snapDiff(s1, s2);
  check("6", "the new engine reads every 2.5.4 file without rewriting one (status-cmd for 5 agents)", changed.filter((d) => !upkeep(d)).length === 0,
    { changedByNew: changed, changedBy254Itself: ctl });
  if (changed.some(upkeep)) note(`item 6: the new status-cmd refreshed the shim (upkeep, not a rewrite-on-read): ${changed.filter(upkeep).join("; ")}`);
  // Same lines apart from the Engine row and the version in the header line.
  // The two runs are seconds apart: relative ages ("30s ago") are normalised, so are the header's version.
  const norm = (s: string) => s.split("\n").map((l) => l.replace(new RegExp(`Nomo ${m.V.replace(/\./g, "\\.")}`, "g"), `Nomo ${OLD}`).replace(/\d+(s|m|h|d) ago/g, "N ago").replace(/oldest \d+ s/g, "oldest N s"));
  // Intended 2.5.5 changes, matched as whole lines so any other difference still fails.
  const gone = new Set([
    // NOM-289: Cursor phone approvals, so the "Cursor sessions are read-only" hint is gone.
    "              → run /nomo-cc:approvals on (in Claude Code — Cursor sessions are read-only)",
    // NOM-347 (2.5.8): a hold's loopback answer-poll is this computer asking itself, never the phone.
    "              phone last reached this Mac N ago (answer-poll)",
  ]);
  const added = new Set([
    // NOM-292: the Cursor Questions row (the sandbox has no Cursor app data).
    "  Questions   unavailable (Cursor's app data not found)",
    // NOM-347 (2.5.8): with the answer-polls no longer counted, this sandbox's phone never came over LAN.
    "              phone has NEVER reached this Mac — LAN has not worked yet on this machine",
    // 2.5.10: the Usage row's second line (the sandbox has no muse).
    "              Muse Code: not read yet (the watchdog runs `muse usage` while it is up)",
  ]);
  // NOM-307 (2.5.8): the Usage row (the sandbox has no agy, so it says "not read yet").
  const newRow = /^(Engine|Usage)\s/;
  const a = norm(oldOut).filter((l) => !gone.has(l)), b = norm(newOut).filter((l) => !newRow.test(l) && !added.has(l));
  const onlyOld = a.filter((l) => !b.includes(l)), onlyNew = b.filter((l) => !a.includes(l));
  const engineRows = norm(newOut).filter((l) => /^Engine\s/.test(l));
  check("6", "status-cmd prints the same lines apart from the new Engine row", onlyOld.length === 0 && onlyNew.length === 0 && engineRows.length > 0,
    { onlyIn254: onlyOld, onlyInNew: onlyNew, engineRows: engineRows.slice(0, 1) });
}

// ── item 7: the rev-4 shim's first contact, a stray rev 5, the stale Codex daemon path ──────────
async function shimFlow(t: Trees) {
  const sb = await machine();
  const m = new Machine(sb, t);
  const V = t.version;
  try {
    mkdirSync(sb.path("~/.codex"), { recursive: true });
    m.install(OLD, ["codex"]);
    sb.write("~/.codex/config.toml", `notify = ${JSON.stringify([sb.path("hook-shim.sh"), "codex-notify"])}\n`, { mode: 0o644 });
    await m.codex(OLD, m.codexRoot(OLD), "UserPromptSubmit", cxPrompt(m, "t1"));
    const rev4 = sb.file("hook-shim.stamp").text.trim();
    check("7", "shim: 2.5.4 installed rev 4, stamped with its Codex root", rev4 === `4 ${m.codexRoot(OLD)}`, rev4);
    // Codex updates and deletes the old folder; the daemon keeps running the old line with the old root.
    m.install(V, ["codex"]);
    m.remove(OLD, ["codex"]);
    const r = await m.codex(OLD, m.codexRoot(OLD), "UserPromptSubmit", cxPrompt(m, "t2"));
    const f = await m.waitEvent("t2", (x) => x.status === 200, "t2 delivered through the rev-4 shim").catch(() => null);
    check("7", "a stale Codex daemon line reaches the new engine through the installed rev-4 shim", r.exitCode === 0 && f?.v === V && f?.blob?.agent === "codex", f ?? "NOT DELIVERED");
    check("7", `that first engine start refreshed the shim to rev ${SHIM_REV}`, sb.file("hook-shim.stamp").text.trim() === `${SHIM_REV} ${m.codexRoot(V)}` && fileSha(sb.path("hook-shim.sh")) === fileSha(join(t.neu, "plugin/scripts/hook-shim.sh")), sb.file("hook-shim.stamp").text.trim());
    const n = await sb.exec([sb.path("hook-shim.sh"), "codex-notify", JSON.stringify({ type: "agent-turn-complete", "thread-id": "t2", "turn-id": "u1", cwd: "/tmp/proj", "input-messages": ["Fix the bug"] })]);
    const nd = await m.waitEvent("t2", (x) => x.op === "done" && x.status === 200, "notify's done").catch(() => null);
    check("7", "Codex notify (config.toml names the shim) delivers the done through the rev-6 shim", n.exitCode === 0 && nd?.v === V, nd ?? "NOT DELIVERED");
    // A stray rev-5 shim (the unreleased omg-cloud-box build) is replaced by rev 6 on the next engine start.
    sb.write("hook-shim.sh", readFileSync(join(t.old, "plugin/scripts/hook-shim.sh")), { mode: 0o700 });
    sb.write("hook-shim.stamp", `5 ${m.codexRoot(V)}\n`);
    await m.codex(V, m.codexRoot(V), "UserPromptSubmit", cxPrompt(m, "t3"));
    check("7", `a stray rev-5 shim is upgraded to rev ${SHIM_REV}`, sb.file("hook-shim.stamp").text.trim() === `${SHIM_REV} ${m.codexRoot(V)}` && fileSha(sb.path("hook-shim.sh")) === fileSha(join(t.neu, "plugin/scripts/hook-shim.sh")), sb.file("hook-shim.stamp").text.trim());
  } catch (e) {
    check("7", "the shim scenario ran to the end", false, String((e as Error).stack ?? e));
  } finally {
    await sb.close().catch((e) => note(`shim sandbox close: ${e}`));
  }
}

// ── item 8, the raw path: 2.5.4's installers re-run WITHOUT the rollback recipe. A known limitation,
// expected per the owner's decision (keep the fast lines, document the recipe): 2.5.4's ownership check
// only knows its own line shape, so it adds a second line beside 2.5.5's. Asserted so the doc stays honest. ──
async function rawDowngradeFlow(t: Trees) {
  const sb = await machine();
  const m = new Machine(sb, t);
  const RAW = "8-raw (known limitation, expected per owner decision)";
  try {
    for (const d of ["~/.cursor", "~/.config/devin", "~/.gemini/config"]) mkdirSync(sb.path(d), { recursive: true });
    m.install(t.version, ["clone"]);
    const a = m.installers();
    m.install(OLD, ["clone"]);
    // Between the two: the 2.5.5 lines over the 2.5.4 tree (no bin/) still deliver, once per hook.
    const preAt = sb.relay.requests.length;
    for (const l of m.cursorLines("beforeSubmitPrompt")) await m.shell(l, { stdin: cursorPrompt("cur-pre") });
    for (const l of m.devinLines("UserPromptSubmit")) await m.shell(l, { env: DEVIN_ENV, stdin: devinPrompt("dv-pre") });
    const pre: Record<string, unknown> = {};
    for (const s of ["cur-pre", "dv-pre"]) pre[s] = await m.waitEvent(s, (f) => f.status === 200 && f.v === OLD, `${s} by 2.5.4`).then((f) => `${f.blob?.agent}/${f.blob?.status}@${f.v}`, () => "NOT DELIVERED");
    await Bun.sleep(1500); // a second delivery of the same hook would land in this window
    const preCounts = Object.fromEntries(["cur-pre", "dv-pre"].map((s) => [s, m.hookEvents(s, preAt).length]));
    check("8", "downgrade before any installer re-run: the 2.5.5 Cursor/Devin lines run 2.5.4, once per hook", a.cursor === 0 && a.devin === 0 && Object.values(pre).every((v) => v !== "NOT DELIVERED") && Object.values(preCounts).every((n) => n === 1), pre, preCounts);

    const b = m.installers();
    const lines = { cursor: m.cursorLines("beforeSubmitPrompt"), devin: m.devinLines("PermissionRequest") };
    check(RAW, "2.5.4's installers re-run without the recipe: two Nomo lines per Cursor/Devin event", b.cursor === 0 && b.devin === 0 && lines.cursor.length === 2 && lines.devin.length === 2,
      { cursor: lines.cursor.map((c) => c.slice(0, 70)), devin: lines.devin.map((c) => c.slice(0, 70)) });
    const at = sb.relay.requests.length;
    for (const l of m.cursorLines("beforeSubmitPrompt")) await m.shell(l, { stdin: cursorPrompt("cur-raw") });
    await m.waitEvent("cur-raw", (f) => f.status === 200, "cur-raw").catch(() => undefined);
    await Bun.sleep(1500); // the second line's delivery
    const twice = m.hookEvents("cur-raw", at).length;
    const dv = await devinCards(m, "dv-raw");
    check(RAW, "…so each Cursor hook delivers twice and one Devin approval shows two cards", twice === 2 && dv.cards === 2, { cursorEventsPerHook: twice, devin: dv });
  } catch (e) {
    check(RAW, "the raw-downgrade scenario ran to the end", false, String((e as Error).stack ?? e));
  } finally {
    await sb.close().catch((e) => note(`raw-downgrade sandbox close: ${e}`));
  }
}

// ── item 8, the other way out: the new helper's idle exit, then 2.5.4 runs its own ──────────────
async function idleFlow(t: Trees) {
  const sb = await machine();
  const m = new Machine(sb, t);
  const V = t.version;
  try {
    m.install(V, ["claude"]);
    // The idle window is 30 minutes; NOMO_IDLE_GRACE_MS (a test seam) shortens it for this helper only.
    await m.claude(V, m.claudeRoot(V), "UserPromptSubmit", ccPrompt("s1"), { NOMO_IDLE_GRACE_MS: "3000", NOMO_POLL_MS: "500" });
    const rust = await sb.waitFor(() => { const p = m.pidfile(); return p.version === V && alive(p.pid) ? p : null; }, { what: "the new helper" });
    await m.claude(V, m.claudeRoot(V), "SessionEnd", cc("s1", "SessionEnd", { reason: "exit" }));
    // Downgrade while it runs.
    m.install(OLD, ["claude"]);
    m.remove(V, ["claude"]);
    const exited = await sb.waitFor(() => !alive(rust.pid) || null, { what: "the new helper's idle exit", timeoutMs: 30_000 }).then(() => true, () => false);
    await m.claude(OLD, m.claudeRoot(OLD), "UserPromptSubmit", ccPrompt("s2"));
    const old = await sb.waitFor(() => { const p = m.pidfile(); return p.version === OLD && alive(p.pid) ? p : null; }, { what: "a 2.5.4 helper", timeoutMs: 20_000 }).catch(() => m.pidfile());
    check("8", "downgrade: the new helper leaves at its idle exit and the next 2.5.4 hook starts a 2.5.4 helper", exited && old.version === OLD, { newHelperExited: exited, pidfile: `${old.pid} ${old.version}`, ps: old.args });
  } catch (e) {
    check("8", "the idle scenario ran to the end", false, String((e as Error).stack ?? e));
  } finally {
    await sb.close().catch((e) => note(`idle sandbox close: ${e}`));
  }
}

// ── item 4: token history ────────────────────────────────────────────────────────────────────────
async function activityFlow(t: Trees) {
  const sb = await machine({ env: { TZ: "Asia/Tokyo" } });
  const m = new Machine(sb, t);
  const V = t.version;
  try {
    m.install(OLD, ["claude"]);
    const now = Date.now();
    // A row that a check names by its Tokyo date gets turns at a fixed Tokyo time on that date, never at
    // "now − N h": run between 00:00 and ~00:30 JST, s2's now−2d−1h and now−2d−30min fell on the day before d2
    // and the check found no row (48578217771). Tokyo has no DST, so +09:00 is exact; 12:00 on a day ≥ 1 back is
    // always past, and in UTC it is the same calendar date (03:00), so rollout folders match too.
    const tokyoDay = (ago: number) => new Intl.DateTimeFormat("en-CA", { timeZone: "Asia/Tokyo" }).format(now - ago * DAY);
    const onDay = (ago: number, hhmm: string) => Date.parse(`${tokyoDay(ago)}T${hhmm}:00+09:00`);
    const usage = (o: number) => ({ input_tokens: 3, output_tokens: o, cache_creation_input_tokens: 7, cache_read_input_tokens: 11 });
    const turn = (s: string, ts: number, n: number) => [
      { type: "user", userType: "external", sessionId: s, uuid: `${s}-u${n}`, timestamp: new Date(ts).toISOString(), message: { role: "user", content: "Fix it" } },
      { type: "assistant", sessionId: s, requestId: `${s}-r${n}`, timestamp: new Date(ts + 1000).toISOString(), message: { id: `${s}-m${n}`, model: "claude-test-1", usage: usage(10 + n) } },
    ];
    // Hot days (today, 2 and 9 days ago) and days that freeze (60 and 100 days ago), all read on the first scan.
    // Today's turns stay relative (no fixed hour today is always past); no check names today's row.
    for (const [s, ago] of [["s0", 0], ["s2", 2], ["s9", 9], ["s60", 60], ["s100", 100]] as const) {
      const [t1, t2] = ago === 0 ? [now - 3_600_000, now - 1_800_000] : [onDay(ago, "12:00"), onDay(ago, "12:30")];
      sb.write(`~/.claude/projects/p/${s}.jsonl`, [...turn(s, t1, 1), ...turn(s, t2, 2)].map((l) => JSON.stringify(l)).join("\n") + "\n");
    }
    const codexThread = (created: number, id: string, turnId: string, total: number) => [
      { timestamp: new Date(created).toISOString(), type: "session_meta", payload: { id } },
      { timestamp: new Date(created).toISOString(), type: "turn_context", payload: { model: "gpt-5" } },
      { timestamp: new Date(created + 1000).toISOString(), type: "event_msg", payload: { type: "task_started", turn_id: turnId } },
      { timestamp: new Date(created + 2000).toISOString(), type: "event_msg", payload: { type: "token_count", info: { total_token_usage: { total_tokens: total }, last_token_usage: { input_tokens: total, cached_input_tokens: 0, output_tokens: 0 } } } },
    ];
    mkdirSync(sb.codexHome, { recursive: true });
    sb.codexRollout("019abcde-0000-7000-8000-00000000c0de", codexThread(onDay(1, "12:00"), "019abcde-0000-7000-8000-00000000c0de", "turn-plain", 70), new Date(onDay(1, "12:00")));

    const r1 = await m.slash(OLD, m.claudeRoot(OLD), "reset");
    const days0 = sb.file("activity-days.json");
    check("4", "2.5.4 wrote activity-days.json and activity-cursor.json", r1.exitCode === 0 && days0.exists && sb.file("activity-cursor.json").exists, r1.stdout.split("\n").slice(0, 3));

    // D4: a thread 2.5.4 counted from SQLite as cx:th (its .jsonl.zst rollout unreadable on old Node), added
    // the way such a 2.5.4 wrote it; the rollout now sits on disk, readable by the new engine.
    const st = days0.json();
    const thId = "019abcde-0000-7000-8000-000000000400";
    const thAt = onDay(3, "12:00");
    const thDay = new Intl.DateTimeFormat("en-CA", { timeZone: st.tz }).format(thAt);
    st.days.push({ d: thDay, a: "codex", s: 1, t: 1, b: Buffer.alloc(36).toString("base64"), u: { "gpt-5": { i: 500, o: 0, cw: 0, cr: 0 } }, k: [h12(`cx:th:${thId}`), h12("cx:t:turn-th")], ss: [h12(thId)], ko: {} });
    sb.write("activity-days.json", JSON.stringify(st));
    const zst = (zlib as unknown as { zstdCompressSync: (b: Buffer) => Buffer }).zstdCompressSync(Buffer.from(codexThread(thAt, thId, "turn-th", 500).map((l) => JSON.stringify(l)).join("\n") + "\n"));
    const d3 = new Date(thAt).toISOString();
    sb.write(`${sb.codexHome}/sessions/${d3.slice(0, 4)}/${d3.slice(5, 7)}/${d3.slice(8, 10)}/rollout-${d3.slice(0, 19).replace(/:/g, "-")}-${thId}.jsonl.zst`, zst);

    const beforeText = sb.file("activity-days.json").text;
    const before = JSON.parse(beforeText);
    const cursorBefore = sb.file("activity-cursor.json").json();
    const hotCut = new Intl.DateTimeFormat("en-CA", { timeZone: before.tz }).format(now - 40 * DAY);
    const old = before.days.filter((r: any) => r.d < hotCut);

    m.install(V, ["claude"]);
    m.remove(OLD, ["claude"]);
    const r2 = await m.slash(V, m.claudeRoot(V), "reset");
    const afterText = sb.file("activity-days.json").text;
    const after = JSON.parse(afterText);
    check("4", "the new engine's reset scans and uploads", r2.exitCode === 0 && r2.stdout.includes("activity summary"), r2.stdout.split("\n").slice(0, 3));
    check("4", "rows older than 40 days are byte-identical", old.length >= 2 && old.every((r: any) => afterText.includes(JSON.stringify(r))),
      { oldRows: old.map((r: any) => `${r.d}/${r.a} sha ${sha(JSON.stringify(r)).slice(0, 12)}`), frozen: old.every((r: any) => r.k === undefined) });
    check("4", "tz is unchanged", after.tz === before.tz, { before: before.tz, after: after.tz });
    const key = (r: any) => `${r.d}|${r.a}`;
    const sum = (r: any) => JSON.stringify({ s: r.s, t: r.t, b: r.b, u: r.u });
    const bmap = new Map(before.days.map((r: any) => [key(r), r]));
    const amap = new Map(after.days.map((r: any) => [key(r), r]));
    const diffs = [...new Set([...bmap.keys(), ...amap.keys()])].filter((k) => !bmap.has(k) || !amap.has(k) || sum(bmap.get(k)) !== sum(amap.get(k)))
      .map((k) => ({ row: k, before: bmap.has(k) ? sum(bmap.get(k)) : "(absent)", after: amap.has(k) ? sum(amap.get(k)) : "(absent)" }));
    check("4", "nothing is counted twice (every row's s, t, bitmap and tokens unchanged, the cx:th thread's .zst included)", diffs.length === 0, diffs.length ? diffs : `${after.days.length} rows equal`);
    const thRow = after.days.find((r: any) => r.d === thDay && r.a === "codex");
    check("4", "D4: the cx:th row is kept and its rollout adds no tokens", thRow?.u?.["gpt-5"]?.i === 500 && thRow?.k?.includes(h12(`cx:th:${thId}`)), thRow ? { u: thRow.u, k: thRow.k?.length } : "row missing");
    const cursorAfter = sb.file("activity-cursor.json").json();
    // Kept field for field; the new engine may add `inoExact` (NOM-353), and then it is that file's exact id.
    const keptCursor = Object.entries(cursorBefore).every(([p, v]) => {
      const { inoExact, ...rest } = cursorAfter[p] ?? {};
      return JSON.stringify(rest) === JSON.stringify(v) && (inoExact === undefined || inoExact === statSync(p, { bigint: true }).ino.toString());
    });
    check("4", "2.5.4's cursor entries are kept as they were", keptCursor, { before: Object.keys(cursorBefore).length, after: Object.keys(cursorAfter).length });
    const full = sb.relay.find("POST /v1/cc/full").at(-1);
    const summary = full ? await sb.phone.open(full.json.blob) : null;
    check("4", "the uploaded summary opens on the phone and carries the old days", !!summary && summary.tz === before.tz && old.every((r: any) => summary.days.some((d: any) => d.d === r.d && d.a === r.a)),
      summary ? { tz: summary.tz, days: summary.days.length, v: full!.headers["x-cc-version"] } : "no upload");
    // New work after the update counts exactly once: one more turn on a hot day (2 days ago).
    const s2 = sb.path("~/.claude/projects/p/s2.jsonl");
    writeFileSync(s2, readFileSync(s2, "utf8") + turn("s2", onDay(2, "12:45"), 3).map((l) => JSON.stringify(l)).join("\n") + "\n");
    const r3 = await m.slash(V, m.claudeRoot(V), "reset");
    const again = JSON.parse(sb.file("activity-days.json").text);
    const d2 = new Intl.DateTimeFormat("en-CA", { timeZone: before.tz }).format(onDay(2, "12:00"));
    const changedRows = again.days.filter((r: any) => sum(r) !== sum(amap.get(key(r)) ?? {})).map((r: any) => ({ row: key(r), t: `${(amap.get(key(r)) as any)?.t}→${r.t}`, u: r.u }));
    const row2 = again.days.find((r: any) => r.d === d2 && r.a === "claude");
    const was2 = amap.get(`${d2}|claude`) as any;
    check("4", "a turn added after the update counts once, and only on its own row", r3.exitCode === 0 && changedRows.length === 1 && changedRows[0].row === `${d2}|claude` && row2.t === was2.t + 1
      && row2.u["claude-test-1"].o === was2.u["claude-test-1"].o + 13, changedRows);
    writeFileSync(join(OUT, "activity-days.before.json"), beforeText);
    writeFileSync(join(OUT, "activity-days.after.json"), afterText);
  } catch (e) {
    check("4", "the activity scenario ran to the end", false, String((e as Error).stack ?? e));
  } finally {
    await sb.close().catch((e) => note(`activity sandbox close: ${e}`));
  }
}

// ── item 5: what Codex sees change (trust is a hash of the plugin content) ───────────────────────
function codexTrust(t: Trees) {
  const files = (root: string) => {
    const out = new Map<string, string>();
    const walk = (d: string) => { for (const n of readdirSync(d)) { const p = join(d, n); statSync(p).isDirectory() ? walk(p) : out.set(relative(root, p), fileSha(p)); } };
    walk(root);
    return out;
  };
  const a = files(join(t.old, "plugin")), b = files(join(t.neu, "plugin"));
  const added = [...b.keys()].filter((k) => !a.has(k)).sort();
  const removed = [...a.keys()].filter((k) => !b.has(k)).sort();
  const changed = [...a.keys()].filter((k) => b.has(k) && a.get(k) !== b.get(k)).sort();
  const hooks = (root: string) => JSON.parse(readFileSync(join(root, "plugin/hooks/codex-hooks.json"), "utf8")).hooks as Record<string, { matcher?: string; hooks: { command: string; timeout?: number }[] }[]>;
  const ho = hooks(t.old), hn = hooks(t.neu);
  const events = Object.keys(hn);
  const perEvent = events.map((e) => ({ event: e, commandChanged: ho[e]?.[0]?.hooks[0]?.command !== hn[e]![0]!.hooks[0]!.command, timeout: `${ho[e]?.[0]?.hooks[0]?.timeout}→${hn[e]![0]!.hooks[0]!.timeout}`, matcher: `${ho[e]?.[0]?.matcher ?? "-"}→${hn[e]![0]!.matcher ?? "-"}` }));
  // Each 2.5.4 line changes in exactly two ways: (1) the binary clause goes in front of the run.sh clause, and
  // runs the engine directly only once run.sh has proved it (the engine-ok stamp newer than the binary,
  // NOM-250); (2) the shim fallback also requires the shim to be ours ([ -O ], NOM-266). Nothing else moves.
  const RUNSH = "[ -n \"$NOMOR\" ] && [ -x \"$NOMOR/scripts/run.sh\" ]";
  const lineOk = (o: string, n: string) => {
    const tail = o.slice(o.indexOf(RUNSH)).replace("[ -x \"$NOMOS\" ] && exec", "[ -x \"$NOMOS\" ] && [ -O \"$NOMOS\" ] && exec");
    const head = o.slice(0, o.indexOf(RUNSH));
    const mid = n.slice(head.length, n.length - tail.length);
    return n.startsWith(head) && n.endsWith(tail) && tail.includes("[ -O \"$NOMOS\" ]")
      && mid.includes("[ -x \"$NOMOR/bin/$NOMOB\" ]")
      && mid.includes("[ \"$HOME/.config/cc-status/engine-ok$NOMOR/bin/$NOMOB\" -nt \"$NOMOR/bin/$NOMOB\" ] && exec \"$NOMOR/bin/$NOMOB\"");
  };
  check("5", "codex-hooks.json: same 10 events, each command gains the stamped binary clause and the owned-shim test, nothing else", events.length === 10 && Object.keys(ho).sort().join() === events.sort().join()
    && events.every((e) => lineOk(ho[e]![0]!.hooks[0]!.command, hn[e]![0]!.hooks[0]!.command)),
    perEvent);
  writeFileSync(join(OUT, "codex-plugin-diff.json"), JSON.stringify({ added, removed, changed, perEvent }, null, 1));
  check("5", "the Codex plugin content changes (so Codex re-asks trust once, as on every update)", added.length + removed.length + changed.length > 0,
    { added: added.length, removed: removed.length, changed: changed.length, addedSample: added.slice(0, 6), manifest: changed.filter((c) => c.includes("plugin.json") || c.includes("hooks")) });
}

// ── run ──────────────────────────────────────────────────────────────────────────────────────────
mkdirSync(OUT, { recursive: true });
const t0 = Date.now();
const trees = prepare();
if (runs("codex-trust")) codexTrust(trees);
if (runs("main")) await mainFlow(trees);
if (runs("shim")) await shimFlow(trees);
if (runs("idle")) await idleFlow(trees);
if (runs("raw")) await rawDowngradeFlow(trees);
if (runs("activity")) await activityFlow(trees);

if (!process.env.NOMO_SPEC_KEEP) rmSync(dirname(trees.old), { recursive: true, force: true });
const failed = checks.filter((c) => !c.pass);
const md = [
  `# Nomo upgrade test: ${OLD} → ${trees.version} → ${OLD}`,
  "",
  `${process.platform} ${process.arch}, ${new Date().toISOString()}, ${Math.round((Date.now() - t0) / 1000)} s. Engine ${BIN_NAME} sha256 ${fileSha(trees.bin)}.`,
  "",
  "| item | check | result |", "| -- | -- | -- |",
  ...checks.map((c) => `| ${c.item} | ${c.name} | ${c.pass ? "PASS" : "**FAIL**"} |`),
  "", "## Evidence", "",
  ...checks.flatMap((c) => [`### [${c.item}] ${c.name}: ${c.pass ? "PASS" : "FAIL"}`, "", ...c.evidence.map((e) => `    ${e}`), ""]),
  ...(notes.length ? ["## Notes", "", ...notes.map((n) => `- ${n}`)] : []),
].join("\n");
writeFileSync(join(OUT, "report.md"), md);
writeFileSync(join(OUT, "report.json"), JSON.stringify({ platform: `${process.platform}-${process.arch}`, version: trees.version, checks, notes }, null, 1));
console.log(`\n${checks.length - failed.length}/${checks.length} checks passed. Report: ${join(OUT, "report.md")}`);
process.exit(failed.length ? 1 : 0);
