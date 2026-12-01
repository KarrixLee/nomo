// NEW: an engine binary that is there and executable but cannot start (NOM-250). A corrupt download keeps
// its mode 755, another machine's build can land under this machine's name, and a proxy's error page can be
// saved in its place. `exec` cannot fail softly: binary bytes exit 126 (bash and dash alike, with an error on
// stderr every event), and a text file is run as a shell script (ENOEXEC) and exits 2 on its syntax, which
// BLOCKS a PreToolUse hook. Every launch path has to come out as a hook's usual silence: exit 0, no output,
// the agent untouched. Real files: the engine's own bytes with the header overwritten, the same with its
// architecture fields rewritten to one no machine here runs, and an HTML page.
import { expect } from "bun:test";
import { chmodSync, mkdirSync, readFileSync, renameSync, utimesSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";
import { SHIM_REV, shell } from "../ag/launch-kit";

type Manifest = { hooks: Record<string, { hooks: { command: string }[] }[]> };
const line = (file: string, event: string) =>
  (JSON.parse(readFileSync(file, "utf8")) as Manifest).hooks[event]![0]!.hooks[0]!.command;
const commands = (v: unknown): string[] =>
  typeof v !== "object" || v === null ? [] : Object.entries(v).flatMap(([k, x]) => (k === "command" && typeof x === "string" ? [x] : commands(x)));

/** The engine with its first 64 bytes overwritten: what an interrupted write leaves. */
function corrupt(good: Buffer): Buffer {
  const out = Buffer.from(good);
  for (let i = 0; i < 64; i++) out[i] = (i * 197 + 89) & 0xff;
  return out;
}

/** The engine for an architecture this machine cannot run: ELF x86_64 ⇄ aarch64 (e_machine); Mach-O, thin
 *  or universal, every cputype → PowerPC 64, which no Mac runs (not even through Rosetta). */
function wrongArch(good: Buffer): Buffer {
  const out = Buffer.from(good);
  const PPC64 = 0x01000012;
  if (out.readUInt32BE(0) === 0x7f454c46) out.writeUInt16LE(out.readUInt16LE(18) === 0x3e ? 0xb7 : 0x3e, 18);
  else if (out.readUInt32BE(0) === 0xcafebabe) for (let i = 0; i < out.readUInt32BE(4); i++) out.writeUInt32BE(PPC64, 8 + 20 * i);
  else if (out.readUInt32LE(0) === 0xfeedfacf) out.writeUInt32LE(PPC64, 4);
  else throw new Error("wrongArch: not an ELF or Mach-O file");
  return out;
}

/** Put `bytes` in place of the engine, mode 755, dated `ahead` seconds from now (a replaced file is newer). */
function plant(bin: string, bytes: Buffer, ahead = 0): void {
  writeFileSync(bin, bytes);
  chmodSync(bin, 0o755);
  const t = Date.now() / 1000 + ahead;
  utimesSync(bin, t, t);
}

spec("BS-NEW-250", "a corrupt or wrong-architecture engine binary: every hook line, the shim and run.sh exit 0 with no output (never 2, never 126); the commands say it cannot run; a good binary in its place delivers again", {
  env: { NOMO_OUTBOX: "0", DEVIN_PROJECT_DIR: "/tmp/proj/api" },
  entries: ["cc-status", "cc-permission", "codex-status", "devin-status", "devin-approve", "cursor-status", "status-cmd"],
}, async (sb: Sandbox) => {
  // One copy serves every path: the Devin plugin's repo layout (<repo>/plugin), which is also the root
  // the Claude and Codex lines, the shim and both installers name.
  const repo = join(sb.root, "repo");
  const root = join(repo, "plugin");
  mkdirSync(dirname(root), { recursive: true });
  renameSync(sb.pluginCopy(PLUGIN_VERSION, "copy"), root);
  sb.write("hook-shim.stamp", `${SHIM_REV} ${root}\n`);
  mkdirSync(sb.path("~/.cursor"), { recursive: true });
  mkdirSync(sb.path("~/.config/devin"), { recursive: true });
  expect((await sb.exec(["node", join(root, "scripts", "cursor-install.mjs")])).exitCode).toBe(0);
  expect((await sb.exec(["node", join(root, "scripts", "devin-install.mjs")])).exitCode).toBe(0);
  const cursorLine = commands(JSON.parse(readFileSync(sb.path("~/.cursor/hooks.json"), "utf8"))).find((c) => c.includes("cursor-status"))!;
  const devinLines = commands(JSON.parse(readFileSync(sb.path("~/.config/devin/config.json"), "utf8")));
  const devinRoot = JSON.parse(readFileSync(join(PLUGIN, "..", "hooks.json"), "utf8")) as Manifest["hooks"];

  const claude = { session_id: "s1", hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" };
  const devin = { hook_event_name: "PreToolUse", session_id: "brawny-shirt", tool_name: "ask_user_question", tool_input: {} };
  const paths: { name: string; argv?: string[]; command?: string; env?: Record<string, string>; stdin: unknown }[] = [
    { name: "claude PreToolUse", command: line(join(PLUGIN, "hooks", "hooks.json"), "PreToolUse"), env: { CLAUDE_PLUGIN_ROOT: root }, stdin: claude },
    { name: "claude PermissionRequest", command: line(join(PLUGIN, "hooks", "hooks.json"), "PermissionRequest"), env: { CLAUDE_PLUGIN_ROOT: root }, stdin: { ...claude, hook_event_name: "PermissionRequest" } },
    { name: "codex PreToolUse", command: line(join(PLUGIN, "hooks", "codex-hooks.json"), "PreToolUse"), env: { PLUGIN_ROOT: root }, stdin: { ...claude, turn_id: "u1" } },
    { name: "devin plugin status", command: devinRoot.UserPromptSubmit![0]!.hooks[0]!.command, env: { DEVIN_PLUGIN_ROOT: repo }, stdin: { ...devin, hook_event_name: "UserPromptSubmit", prompt: "hi" } },
    { name: "devin plugin approve", command: devinRoot.PreToolUse![0]!.hooks[0]!.command, env: { DEVIN_PLUGIN_ROOT: repo }, stdin: devin },
    { name: "cursor installed", command: cursorLine, stdin: { hook_event_name: "beforeSubmitPrompt", conversation_id: "c1", generation_id: "G1", prompt: "hi", workspace_roots: ["/tmp/x"] } },
    { name: "devin installed status", command: devinLines.find((c) => c.includes("devin-status"))!, stdin: { ...devin, hook_event_name: "PostToolUse" } },
    { name: "devin installed approve", command: devinLines.find((c) => c.includes("devin-approve"))!, stdin: devin },
    { name: "the shim", argv: [sb.path("hook-shim.sh"), "cc-status"], stdin: claude },
    { name: "run.sh", argv: [join(root, "scripts", "run.sh"), "cc-status"], stdin: claude },
    { name: "a forwarding file", argv: ["node", join(root, "dist", "cc-status.mjs")], stdin: claude },
  ];
  const run = (p: (typeof paths)[number]) =>
    p.command === undefined ? sb.exec(p.argv!, { env: p.env, stdin: p.stdin }) : shell(sb, p.command, { env: p.env, stdin: p.stdin });

  const bin = rustBinary(root);
  const good = readFileSync(bin);
  // The page a proxy or captive portal serves in place of the download: text, so bash and dash both run it
  // as a shell script (ENOEXEC) and exit 2 on its syntax. Binary bytes get 126 from both instead.
  const page = Buffer.from("<html><head><title>404 Not Found</title></head><body>Not Found</body></html>\n");
  const broken: [string, Buffer][] = [["corrupt", corrupt(good)], ["wrong arch", wrongArch(good)], ["a text page", page]];
  for (const [kind, bytes] of broken) {
    plant(bin, bytes);
    for (const p of paths) {
      const r = await run(p);
      expect([kind, p.name, r.exitCode, r.stdout, r.stderr]).toEqual([kind, p.name, 0, "", ""]);
    }
    // A command is the opposite of a hook: silence would read as "did nothing".
    const status = await sb.exec([join(root, "scripts", "run.sh"), "status-cmd"]);
    expect([kind, status.exitCode, status.stdout, status.stderr]).toEqual([kind, 1, `! The Nomo engine cannot run: ${bin}\n→ Reinstall the plugin.\n`, ""]);
  }
  expect(sb.relay.events()).toEqual([]);

  // The real engine back: the line delivers, and keeps delivering once it no longer asks first.
  plant(bin, good);
  const prompt = (id: string) => ({ session_id: id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });
  const claudePrompt = line(join(PLUGIN, "hooks", "hooks.json"), "UserPromptSubmit");
  for (const id of ["g1", "g2"]) {
    const r = await shell(sb, claudePrompt, { env: { CLAUDE_PLUGIN_ROOT: root }, stdin: prompt(id) });
    expect([id, r.exitCode, r.stdout, r.stderr]).toEqual([id, 0, "", ""]);
  }
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["g1", "g2"]);

  // Broken again AFTER a good run: the newer file is asked again, never trusted on the old answer.
  plant(bin, corrupt(good), 5);
  for (const p of paths) {
    const r = await run(p);
    expect(["corrupt after a good run", p.name, r.exitCode, r.stdout, r.stderr]).toEqual(["corrupt after a good run", p.name, 0, "", ""]);
  }
  expect(sb.relay.events()).toHaveLength(2);
});
