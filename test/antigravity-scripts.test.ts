// Tests for the Antigravity shell wrappers and installer that ship beside the engine: antigravity-hook.sh
// (what ~/.gemini/config/hooks.json runs), antigravity-approve.sh (the PreToolUse hold's wrapper),
// antigravity-install.mjs and the plugin/antigravity-plugin folder. Kept from the TypeScript engine's test
// files (src/core/antigravity*.test.ts, class K in spec/test-ledger.csv) when the engine moved to Rust (M13).
// The wrappers are driven against a throwaway root whose scripts/run.sh is a stub; such a root has no bin/,
// so each wrapper takes its run.sh fallback and the stub plays the engine.

import { chmod, cp, mkdir, mkdtemp, readdir, readFile, realpath, rm, symlink, writeFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterEach, describe, expect, test, setDefaultTimeout } from "bun:test";
import { execFileSync } from "node:child_process";
import { createProcessHygiene, isolatedTestEnv } from "../src/test/process-hygiene";

// These spawn real processes; under a loaded full `bun test` run they can outlast bun's 5 s default.
setDefaultTimeout(30_000);

const { spawnTestProcess } = createProcessHygiene();
const PLUGIN = join(import.meta.dir, "../plugin");
const CONV = "c0ffee00-0000-4000-8000-000000000001";
const WS = "/Users/x/proj";
/** The engine's answers the wrappers let through (twins: engine/src/agents/antigravity/hook.rs TERMINATE_LINE
 *  and REPLY_NUDGE, approval.rs's fallback decision). */
const ANTIGRAVITY_TERMINATE = '{"terminationBehavior":"terminate"}';
const ANTIGRAVITY_REPLY_NUDGE = "The user just sent a new message from their phone. It follows as the next user message.";
const ANTIGRAVITY_FALLBACK = '{"decision":"allow"}';

const payload = (name: string, args: Record<string, unknown>) => ({
  conversationId: CONV, workspacePaths: [WS], modelName: "gemini-3.8-flash-high", stepIdx: 2,
  transcriptPath: "/nowhere/transcript_full.jsonl", toolCall: { name, args },
});
const RUN = payload("run_command", { CommandLine: "rm -rf build", WaitMsBeforeAsync: 5000, toolSummary: "Clean the build dir" });

const tmps: string[] = [];
afterEach(async () => {
  await Promise.all(tmps.splice(0).map((d) => rm(d, { recursive: true, force: true })));
});
async function tmp(): Promise<string> {
  const d = await realpath(await mkdtemp(join(tmpdir(), "nomo-antigravity-")));
  tmps.push(d);
  return d;
}

// ── from src/core/antigravity.test.ts ──
describe("antigravity-hook.sh (what hooks.json runs)", () => {
  async function runWrapper(stdin: string, home: string, root = join(PLUGIN, "scripts")) {
    const proc = spawnTestProcess({
      cmd: [join(root, "antigravity-hook.sh"), "PreInvocation"],
      env: isolatedTestEnv(home), stdin: new Blob([stdin]), stdout: "pipe", stderr: "pipe",
    });
    const out = await new Response(proc.stdout).text();
    return { code: await proc.exited, out };
  }

  test("prints {} and exits 0 on malformed stdin and with no pairing (temp HOME)", async () => {
    const home = await tmp();
    for (const input of ["", "garbage", JSON.stringify({ conversationId: CONV, workspacePaths: ["/w"] })]) {
      const r = await runWrapper(input, home);
      expect(r.code).toBe(0);
      expect(r.out).toBe("{}\n");
    }
  });

  test("PostInvocation: passes ONLY the exact terminate line through; anything else → {}", async () => {
    const home = await tmp();
    const cases: [string, string][] = [
      [`printf '%s\\n' '${ANTIGRAVITY_TERMINATE}'`, `${ANTIGRAVITY_TERMINATE}\n`],
      ["", "{}\n"],
      ["echo garbage", "{}\n"],
      [`printf '%s\\n%s\\n' noise '${ANTIGRAVITY_TERMINATE}'`, "{}\n"],
      ["echo '{\"terminationBehavior\":\"terminate\"}'; exit 3", `${ANTIGRAVITY_TERMINATE}\n`],
      ["kill -9 $$", "{}\n"],
    ];
    await mkdir(join(home, ".config", "cc-status", "sessions"), { recursive: true });
    await writeFile(join(home, ".config", "cc-status", "sessions", `${CONV}.agy-interrupt`), "{}");
    for (const [script, want] of cases) {
      const root = join(await tmp(), "plugin");
      await mkdir(join(root, "scripts"), { recursive: true });
      await cp(join(PLUGIN, "scripts", "antigravity-hook.sh"), join(root, "scripts", "antigravity-hook.sh"));
      await writeFile(join(root, "scripts", "run.sh"), `#!/bin/sh\ncat >/dev/null\n${script}\n`, { mode: 0o755 });
      const proc = spawnTestProcess({
        cmd: [join(root, "scripts", "antigravity-hook.sh"), "PostInvocation"],
        env: isolatedTestEnv(home), stdin: new Blob([`{"conversationId":"${CONV}"}`]), stdout: "pipe", stderr: "pipe",
      });
      const out = await new Response(proc.stdout).text();
      expect(await proc.exited).toBe(0);
      expect(out).toBe(want);
    }
  });


  test("non-blocking: with no stop pending the wrapper answers and exits before the bundle finishes", async () => {
    const home = await tmp();
    // Claude Code's own `.interrupt` flags must not drag Antigravity's PostInvocation onto the slow path
    await mkdir(join(home, ".config", "cc-status", "sessions"), { recursive: true });
    await writeFile(join(home, ".config", "cc-status", "sessions", "claude-sess.interrupt"), "{}");
    // …nor may ANOTHER Antigravity conversation's pending Stop (only the flagged conversation goes sync)
    await writeFile(join(home, ".config", "cc-status", "sessions", "c0ffee00-0000-4000-8000-0000000000ff.agy-interrupt"), "{}");
    const root = join(await tmp(), "plugin");
    const got = join(root, "got");
    await mkdir(join(root, "scripts"), { recursive: true });
    await cp(join(PLUGIN, "scripts", "antigravity-hook.sh"), join(root, "scripts", "antigravity-hook.sh"));
    await writeFile(join(root, "scripts", "run.sh"), `#!/bin/sh\nsleep 2\ncat > '${got}'\n`, { mode: 0o755 });
    for (const event of ["PreInvocation", "PostInvocation", "PostToolUse", "Stop"]) {
      const started = Date.now();
      const proc = spawnTestProcess({
        cmd: [join(root, "scripts", "antigravity-hook.sh"), event], env: isolatedTestEnv(home),
        stdin: new Blob([`{"conversationId":"${CONV}"}`]), stdout: "pipe", stderr: "pipe",
      });
      expect(await new Response(proc.stdout).text()).toBe("{}\n");
      expect(await proc.exited).toBe(0);
      expect(Date.now() - started).toBeLessThan(1_000);
    }
    for (let i = 0; i < 80 && !(await readFile(got, "utf8").catch(() => "")); i++) await Bun.sleep(50);
    expect(await readFile(got, "utf8")).toBe(`{"conversationId":"${CONV}"}`); // the payload still reached the bundle
  });

  test("prints {} and exits 0 even when the bundle crashes", async () => {
    const home = await tmp();
    const root = join(await tmp(), "plugin");
    await mkdir(join(root, "scripts"), { recursive: true });
    await mkdir(join(root, "dist"), { recursive: true });
    await cp(join(PLUGIN, "scripts", "antigravity-hook.sh"), join(root, "scripts", "antigravity-hook.sh"));
    await writeFile(join(root, "scripts", "run.sh"), "#!/bin/sh\necho noise; echo err >&2; exit 3\n", { mode: 0o755 });
    const r = await runWrapper("{}", home, join(root, "scripts"));
    expect(r.code).toBe(0);
    expect(r.out).toBe("{}\n");
  });
});

// ── from src/core/antigravity.test.ts ──
describe("antigravity-install.mjs", () => {
  /** A throwaway plugin root with the real installer + wrapper and a stub bundle, and a temp HOME. */
  async function box() {
    const t = await tmp();
    const root = join(t, "nomo", "plugin");
    await mkdir(join(root, "scripts"), { recursive: true });
    await mkdir(join(root, "dist"), { recursive: true });
    for (const f of ["antigravity-install.mjs", "antigravity-hook.sh", "antigravity-approve.sh", "antigravity-skill-command.mjs"]) await cp(join(PLUGIN, "scripts", f), join(root, "scripts", f));
    for (const f of ["antigravity-status.mjs", "antigravity-approve.mjs"]) await writeFile(join(root, "dist", f), "// stub\n");
    await cp(join(PLUGIN, "antigravity-plugin"), join(root, "antigravity-plugin"), { recursive: true });
    const home = join(t, "home");
    await mkdir(join(home, ".gemini", "config"), { recursive: true });
    const hooks = join(home, ".gemini", "config", "hooks.json");
    const run = async (...args: string[]) => {
      const proc = spawnTestProcess({
        cmd: ["node", join(root, "scripts", "antigravity-install.mjs"), ...args],
        env: isolatedTestEnv(home), stdout: "pipe", stderr: "pipe",
      });
      const [o, e] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
      return { code: await proc.exited, out: o + e };
    };
    return { root, home, hooks, run, read: async () => JSON.parse(await readFile(hooks, "utf8")) };
  }
  const FOREIGN = { herdr: { PreInvocation: [{ type: "command", command: "bash '/x/herdr.sh' session", timeout: 10 }] }, other: { enabled: false } };

  test("creates the file, writes one flat/matcher-correct 'nomo' block; PreToolUse only for the approval tools", async () => {
    const b = await box();
    expect((await b.run()).code).toBe(0);
    const doc = await b.read();
    expect(Object.keys(doc)).toEqual(["nomo"]);
    const hook = join(b.root, "scripts", "antigravity-hook.sh");
    const cmd = (e: string) => `[ -x '${hook}' ] && exec '${hook}' ${e} || printf '%s\\n' '{}'`;
    const approve = join(b.root, "scripts", "antigravity-approve.sh");
    expect(doc.nomo).toEqual({
      enabled: true,
      SessionStart: [{ type: "command", command: cmd("SessionStart"), timeout: 10 }],
      PreInvocation: [{ type: "command", command: cmd("PreInvocation"), timeout: 10 }],
      PostInvocation: [{ type: "command", command: cmd("PostInvocation"), timeout: 10 }],
      Stop: [{ type: "command", command: cmd("Stop"), timeout: 10 }],
      PostToolUse: [{ matcher: "*", hooks: [{ type: "command", command: cmd("PostToolUse"), timeout: 10 }] }],
      PreToolUse: [{
        matcher: "^(run_command|write_file|write_to_file|edit_file|replace_file_content|multi_replace_file_content)$",
        hooks: [{ type: "command", command: `[ -x '${approve}' ] && exec '${approve}' || printf '%s\\n' '{"decision":"allow"}'`, timeout: 86400 }],
      }],
    });
    for (const e of ["SessionStart", "PreInvocation", "PostInvocation", "Stop"]) {
      expect(doc.nomo[e][0]).not.toHaveProperty("matcher");
      expect(doc.nomo[e][0]).not.toHaveProperty("hooks");
    }
  });

  test("a plugin dir deleted without --uninstall: every registered command still answers, exit 0", async () => {
    const b = await box();
    await b.run();
    const doc = await b.read();
    const sh = async (command: string) => {
      const proc = spawnTestProcess({ cmd: ["sh", "-c", command], env: isolatedTestEnv(b.home), stdin: new Blob(["{}"]), stdout: "pipe", stderr: "pipe" });
      const out = await new Response(proc.stdout).text();
      return { code: await proc.exited, out };
    };
    // installed: the real wrapper runs (the stub bundle prints nothing → the wrapper's own reply)
    expect(await sh(doc.nomo.Stop[0].command)).toEqual({ code: 0, out: "{}\n" });
    await rm(join(b.root, "scripts"), { recursive: true, force: true });
    for (const e of ["SessionStart", "PreInvocation", "PostInvocation", "Stop"]) {
      expect(await sh(doc.nomo[e][0].command)).toEqual({ code: 0, out: "{}\n" });
    }
    expect(await sh(doc.nomo.PostToolUse[0].hooks[0].command)).toEqual({ code: 0, out: "{}\n" });
    expect(await sh(doc.nomo.PreToolUse[0].hooks[0].command)).toEqual({ code: 0, out: '{"decision":"allow"}\n' });
  });

  test("installs the /nomo-* plugin (checkout path filled in), says so in plain words, and removes only it", async () => {
    const b = await box();
    const plugins = join(b.home, ".gemini", "config", "plugins");
    await mkdir(join(plugins, "someone-else"), { recursive: true });
    await writeFile(join(plugins, "someone-else", "plugin.json"), '{"name":"someone-else"}');
    const r = await b.run();
    expect(r.code).toBe(0);
    expect(r.out.trim()).toBe("✅ Antigravity is connected to Nomo. Restart Antigravity, then type /nomo-pair.");
    const dest = join(plugins, "nomo");
    expect(JSON.parse(await readFile(join(dest, "plugin.json"), "utf8")).name).toBe("nomo");
    const skills = (await readdir(join(dest, "skills"))).sort();
    expect(skills).toEqual(["nomo-approvals", "nomo-pair", "nomo-reset", "nomo-status", "nomo-unpair", "nomo-usage"]);
    for (const name of skills) {
      const body = await readFile(join(dest, "skills", name, "SKILL.md"), "utf8");
      expect(body).not.toContain("{{nomo-command");
      expect(body).toContain(`'${b.root}/scripts/run.sh' '${b.root}/dist/`);
    }
    // paired → points at /nomo-status instead; a second install is a no-op refresh
    await mkdir(join(b.home, ".config", "cc-status"), { recursive: true });
    await writeFile(join(b.home, ".config", "cc-status", "config.json"), '{"e2eKeyB64":"x"}');
    const before = await readFile(join(dest, "skills", "nomo-pair", "SKILL.md"), "utf8");
    expect((await b.run()).out.trim()).toBe("✅ Antigravity is connected to Nomo. Restart Antigravity, then type /nomo-status to check.");
    expect(await readFile(join(dest, "skills", "nomo-pair", "SKILL.md"), "utf8")).toBe(before);
    // --verbose adds the technical lines
    expect((await b.run("--verbose")).out).toContain("antigravity-install: plugin ->");
    const u = await b.run("--uninstall");
    expect(u.out.trim()).toBe("✅ Nomo is removed from Antigravity. Restart Antigravity to finish. Your phone stays connected for your other coding apps.");
    expect(await readdir(plugins)).toEqual(["someone-else"]);
  });

  test("a 'nomo' plugin folder Nomo did not write → refuses and writes nothing", async () => {
    const b = await box();
    const dest = join(b.home, ".gemini", "config", "plugins", "nomo");
    await mkdir(dest, { recursive: true });
    await writeFile(join(dest, "plugin.json"), '{"name":"nomo"}');
    const r = await b.run();
    expect(r.code).toBe(1);
    expect(r.out).toContain("was not installed by Nomo");
    expect(await readdir(dest)).toEqual(["plugin.json"]);
    expect(await readFile(b.hooks, "utf8").catch(() => "absent")).toBe("absent");
    expect((await b.run("--uninstall")).code).toBe(0);
    expect(await readdir(dest)).toEqual(["plugin.json"]); // never removed either
  });

  test("an imported Claude Code plugin (nomo-cc) → a plain warning to remove it; never deleted", async () => {
    for (const [dir, manifest] of [
      [join(".gemini", "antigravity-cli", "plugins", "nomo-cc"), null],
      [join(".gemini", "config", "plugins", "imported-x"), join(".claude-plugin", "plugin.json")],
      [join(".gemini", "antigravity-cli", "plugins", "y"), "plugin.json"],
    ] as const) {
      const b = await box();
      const at = join(b.home, dir);
      await mkdir(join(at, ".claude-plugin"), { recursive: true });
      if (manifest) await writeFile(join(at, manifest), '{"name":"nomo-cc"}');
      const r = await b.run();
      expect(r.code).toBe(0);
      expect(r.out).toContain("agy plugin uninstall nomo-cc");
      expect(existsSync(at)).toBe(true);
    }
    const clean = await box();
    expect((await clean.run()).out).not.toContain("nomo-cc");
  });

  test("a checkout path with a line break is refused, nothing written", async () => {
    const b = await box();
    const odd = join(dirname(dirname(b.root)), "odd\nname", "plugin");
    await mkdir(dirname(odd), { recursive: true });
    await cp(b.root, odd, { recursive: true });
    const proc = spawnTestProcess({ cmd: ["node", join(odd, "scripts", "antigravity-install.mjs")], env: isolatedTestEnv(b.home), stdout: "pipe", stderr: "pipe" });
    const out = (await new Response(proc.stdout).text()) + (await new Response(proc.stderr).text());
    expect(await proc.exited).toBe(1);
    expect(out).toContain("line break");
    expect(existsSync(b.hooks)).toBe(false);
  });

  test("idempotent: a second install does not rewrite the file", async () => {
    const b = await box();
    await b.run();
    const first = await readFile(b.hooks, "utf8");
    const r = await b.run("--verbose");
    expect(r.out).toContain("already up to date");
    expect(await readFile(b.hooks, "utf8")).toBe(first);
  });

  test("preserves foreign blocks; rewrites a stale nomo block wholesale; uninstall removes only nomo", async () => {
    const b = await box();
    await writeFile(b.hooks, JSON.stringify({ ...FOREIGN, nomo: { PreToolUse: [{ matcher: "*", hooks: [] }], Bogus: [] } }));
    await b.run();
    const doc = await b.read();
    expect(doc.herdr).toEqual(FOREIGN.herdr);
    expect(doc.other).toEqual(FOREIGN.other);
    expect(doc.nomo.Bogus).toBeUndefined();
    expect(doc.nomo.PreToolUse[0].matcher).not.toBe("*");
    expect((await b.run("--uninstall")).code).toBe(0);
    expect(await b.read()).toEqual(FOREIGN);
    expect((await b.run("--uninstall")).out).toContain("nothing to remove");
  });

  test("refuses invalid JSON / non-object and writes nothing; writes through a symlink", async () => {
    const b = await box();
    for (const bad of ["{oops", "[1]"]) {
      await writeFile(b.hooks, bad);
      const r = await b.run();
      expect(r.code).toBe(1);
      expect(await readFile(b.hooks, "utf8")).toBe(bad);
    }
    const real = join(b.home, "dotfiles-hooks.json");
    await writeFile(real, JSON.stringify(FOREIGN));
    await rm(b.hooks);
    await symlink(real, b.hooks);
    await b.run();
    expect(JSON.parse(await readFile(real, "utf8")).nomo).toBeDefined();
  });

  test("no ~/.gemini/config → refuses (Antigravity not installed)", async () => {
    const b = await box();
    await rm(join(b.home, ".gemini"), { recursive: true });
    const r = await b.run();
    expect(r.code).toBe(1);
    expect(r.out).toContain("open it once");
  });
});

// ── from src/core/antigravity.test.ts ──
describe("the Antigravity plugin (plugin/antigravity-plugin)", () => {
  const SRC = join(PLUGIN, "antigravity-plugin");
  test("plugin.json + one SKILL.md per /nomo-* command, frontmatter name = folder, no model auto-run", async () => {
    const manifest = JSON.parse(await readFile(join(SRC, "plugin.json"), "utf8"));
    expect(manifest.name).toBe("nomo");
    expect(manifest.name).toMatch(/^[a-zA-Z0-9-_]+$/);
    expect(manifest.$schema).toBe("https://antigravity.google/schemas/v1/plugin.json");
    // agy lists a plugin in its marketplace only with a version (the value is pinned by shared.test.ts),
    // and the logo must be a file inside the plugin folder, which is copied whole.
    expect(manifest.version).toMatch(/^\d+\.\d+\.\d+$/);
    expect(existsSync(join(SRC, manifest.logo))).toBe(true);
    const names = (await readdir(join(SRC, "skills"))).sort();
    expect(names).toEqual(["nomo-approvals", "nomo-pair", "nomo-reset", "nomo-status", "nomo-unpair", "nomo-usage"]);
    for (const name of names) {
      const body = await readFile(join(SRC, "skills", name, "SKILL.md"), "utf8");
      const fm = /^---\n([\s\S]*?)\n---\n/.exec(body)?.[1] ?? "";
      expect(fm).toContain(`name: ${name}\n`);
      expect(fm).toMatch(/\ndescription: .*Run ONLY when the user types \/nomo-/);
      expect(body).toContain("{{nomo-command ");
      expect(body).not.toContain("hook-shim"); // no fallback a reviewer can't see from the template
      expect(body).toContain("please choose Allow");
      // no Claude Code / Codex command names leak into Antigravity's skills
      expect(body).not.toMatch(/nomo-cc:|\$nomo-|codex plugin list/);
    }
  });

  test("agy's own validator accepts the installed plugin with no findings (skipped without agy)", async () => {
    const agy = join(process.env.HOME ?? "", ".local", "bin", "agy");
    if (!existsSync(agy)) return;
    const home = await tmp();
    const dest = join(await tmp(), "nomo");
    await cp(join(SRC), dest, { recursive: true });
    const out = execFileSync(agy, ["plugin", "validate", dest, "--strict", "--json"], { env: isolatedTestEnv(home), encoding: "utf8", timeout: 30_000 });
    const report = JSON.parse(out);
    expect(report.name).toBe("nomo");
    expect(report.components.skills).toBe(6);
    // agy 1.4.9 added an advisory "no logo" NOTE; notes are not findings against the plugin's validity.
    expect(report.findings.filter((f: { severity?: string }) => f.severity !== "note")).toEqual([]);
  }, 40_000);
});

// ── from src/core/antigravity.test.ts ──
describe("FIX 2 — the owner is the process that ran the hook", () => {
  test("the wrapper hands its own parent pid to the bundle, before run.sh adds layers", async () => {
    const root = join(await tmp(), "plugin");
    const seen = join(root, "seen");
    await mkdir(join(root, "scripts"), { recursive: true });
    await cp(join(PLUGIN, "scripts", "antigravity-hook.sh"), join(root, "scripts", "antigravity-hook.sh"));
    await writeFile(join(root, "scripts", "run.sh"), `#!/bin/sh\nprintf '%s' "$NOMO_HOOK_PPID" > '${seen}'\n`, { mode: 0o755 });
    const proc = spawnTestProcess({ cmd: [join(root, "scripts", "antigravity-hook.sh"), "Stop"], env: isolatedTestEnv(await tmp()), stdin: new Blob(["{}"]), stdout: "pipe" });
    expect(await new Response(proc.stdout).text()).toBe("{}\n");
    await proc.exited;
    for (let i = 0; i < 40 && !(await readFile(seen, "utf8").catch(() => "")); i++) await Bun.sleep(50); // detached
    expect(Number(await readFile(seen, "utf8"))).toBe(process.pid); // this test process spawned the wrapper
  });
});

// ── from src/core/antigravity-approval.test.ts ──
describe("antigravity-approve.sh — always exactly one valid decision, exit 0", () => {
  /** A throwaway plugin root: the real wrapper, and a run.sh stub whose body is `script`. */
  async function wrapperWith(script: string, env: Record<string, string> = {}) {
    const t = await tmp();
    const root = join(t, "plugin");
    await mkdir(join(root, "scripts"), { recursive: true });
    await mkdir(join(root, "dist"), { recursive: true });
    await cp(join(PLUGIN, "scripts", "antigravity-approve.sh"), join(root, "scripts", "antigravity-approve.sh"));
    await writeFile(join(root, "scripts", "run.sh"), `#!/bin/sh\n${script}\n`, { mode: 0o755 });
    const started = Date.now();
    const proc = spawnTestProcess({
      cmd: [join(root, "scripts", "antigravity-approve.sh")],
      env: { ...isolatedTestEnv(join(t, "home")), ...env }, stdin: new Blob([JSON.stringify(RUN)]), stdout: "pipe", stderr: "pipe",
    });
    const out = await new Response(proc.stdout).text();
    return { code: await proc.exited, out, ms: Date.now() - started };
  }

  test("crash / empty / garbage / `{}` / two lines / unknown decision → the fallback", async () => {
    for (const script of [
      "echo noise; echo err >&2; exit 3",
      "exit 0",
      "echo garbage",
      "echo '{}'",
      `echo '{"decision":"auto_approve"}'; echo '{"decision":"auto_approve"}'`,
      `echo '{"decision":"force_ask"}'`,
      `echo '{"decision":"auto_approve","overwrite":{}}'`,
    ]) {
      const r = await wrapperWith(script);
      expect(r.code).toBe(0);
      expect(r.out).toBe(`${ANTIGRAVITY_FALLBACK}\n`);
    }
  });

  test("the three shapes Nomo sends pass through unchanged, and stdin reaches the bundle", async () => {
    for (const line of ['{"decision":"auto_approve"}', '{"decision":"deny","reason":"no \\"thanks\\""}', ANTIGRAVITY_FALLBACK]) {
      const r = await wrapperWith(`cat >/dev/null; printf '%s\\n' '${line}'`);
      expect(r.out).toBe(`${line}\n`);
    }
    const r = await wrapperWith(`grep -q run_command && echo '{"decision":"auto_approve"}'`);
    expect(r.out).toBe('{"decision":"auto_approve"}\n');
  });

  test("a bundle that hangs is killed by the guard → the fallback, well inside the hook timeout", async () => {
    const r = await wrapperWith(`sleep 30; echo '{"decision":"auto_approve"}'`, { NOMO_AGY_GUARD_S: "1" });
    expect(r.code).toBe(0);
    expect(r.out).toBe(`${ANTIGRAVITY_FALLBACK}\n`);
    expect(r.ms).toBeLessThan(10_000);
  });

  test("TERM/INT/HUP from Antigravity: one fallback line, exit 0, bundle and guard both gone", async () => {
    for (const sig of ["SIGTERM", "SIGINT", "SIGHUP"] as const) {
      const t = await tmp();
      const root = join(t, "plugin");
      await mkdir(join(root, "scripts"), { recursive: true });
      await cp(join(PLUGIN, "scripts", "antigravity-approve.sh"), join(root, "scripts", "antigravity-approve.sh"));
      await writeFile(join(root, "scripts", "run.sh"), `#!/bin/sh\necho $$ > '${t}/bundle.pid'\nexec sleep 30\n`, { mode: 0o755 });
      const proc = spawnTestProcess({
        cmd: [join(root, "scripts", "antigravity-approve.sh")],
        env: isolatedTestEnv(join(t, "home")), stdin: new Blob([JSON.stringify(RUN)]), stdout: "pipe", stderr: "pipe",
      });
      let bundle = 0;
      for (let i = 0; i < 50 && !bundle; i++) {
        await Bun.sleep(50);
        bundle = Number(await readFile(join(t, "bundle.pid"), "utf8").catch(() => "0"));
      }
      const children = execFileSync("pgrep", ["-P", String(proc.pid)], { encoding: "utf8" }).trim().split("\n").map(Number);
      expect(children).toContain(bundle);
      process.kill(proc.pid, sig);
      expect(await new Response(proc.stdout).text()).toBe(`${ANTIGRAVITY_FALLBACK}\n`);
      expect(await proc.exited).toBe(0);
      await Bun.sleep(300);
      for (const pid of children) expect(() => process.kill(pid, 0)).toThrow(); // no orphans
    }
  });


});

// ── from src/core/antigravity-inbox.test.ts ──
describe("antigravity-hook.sh: synchronous only while a reply waits, and only well-formed replies pass", () => {
  /** A plugin copy whose run.sh runs `script`. macOS assesses a freshly written executable on its first exec
   *  (0.4-0.9 s on a busy Mac, ~20 ms after), which is the OS's one-off cost, not the wrapper's work, and used
   *  to land inside the `< 1 s` checks below (as in spec BS-AG-174, 410ab63). So each new file is exec'd once
   *  off the clock: the stub with `__warm` as its event (its first line exits at once), then the wrapper with
   *  `__warm` (no sync path for it: it prints {} and detaches the stub, which exits). */
  async function stubRoot(script: string) {
    const root = join(await tmp(), "plugin");
    await mkdir(join(root, "scripts"), { recursive: true });
    const hook = join(root, "scripts", "antigravity-hook.sh"), runSh = join(root, "scripts", "run.sh");
    await cp(join(PLUGIN, "scripts", "antigravity-hook.sh"), hook);
    await writeFile(runSh, `#!/bin/sh\n[ "$2" = __warm ] && exit 0\ncat >/dev/null\n${script}\n`, { mode: 0o755 });
    const env = isolatedTestEnv(await tmp());
    for (const cmd of [[runSh, "-", "__warm"], [hook, "__warm"]]) {
      const proc = spawnTestProcess({ cmd, env, stdin: "ignore", stdout: "ignore", stderr: "ignore" });
      await proc.exited;
    }
    return root;
  }
  async function run(root: string, home: string, event: string) {
    const started = Date.now();
    const proc = spawnTestProcess({
      cmd: [join(root, "scripts", "antigravity-hook.sh"), event], env: isolatedTestEnv(home),
      stdin: new Blob([`{"conversationId":"${CONV}"}`]), stdout: "pipe", stderr: "pipe",
    });
    const out = await new Response(proc.stdout).text();
    expect(await proc.exited).toBe(0);
    return { out, ms: Date.now() - started };
  }
  const inject = '{"injectSteps":[{"userMessage":"say \\"hi\\"\\nnow"}]}';
  const cont = `{"decision":"continue","reason":"${ANTIGRAVITY_REPLY_NUDGE}"}`;

  test("no inbox → fast path for PreInvocation/Stop even if the bundle would answer", async () => {
    const home = await tmp();
    const root = await stubRoot(`sleep 2; printf '%s\\n' '${inject}'`);
    for (const ev of ["PreInvocation", "Stop"]) {
      const r = await run(root, home, ev);
      expect(r.out).toBe("{}\n");
      expect(r.ms).toBeLessThan(1000);
    }
  });

  test("inbox present → the exact per-event shape passes; anything else is {}", async () => {
    const home = await tmp();
    const sessions = join(home, ".config", "cc-status", "sessions");
    await mkdir(sessions, { recursive: true });
    await writeFile(join(sessions, `${CONV}.mid-aaaaaaaa.agy-inbox`), "{}");
    const cases: [string, string, string][] = [
      ["PreInvocation", `printf '%s\\n' '${inject}'`, `${inject}\n`],
      ["Stop", `printf '%s\\n' '${cont}'`, `${cont}\n`],
      ["PreInvocation", `printf '%s\\n' '${cont}'`, "{}\n"],             // wrong event's shape
      ["Stop", `printf '%s\\n' '${inject}'`, "{}\n"],
      ["PreInvocation", `printf '%s\\n%s\\n' noise '${inject}'`, "{}\n"], // two lines
      ["PreInvocation", "echo garbage", "{}\n"],
      ["PreInvocation", "", "{}\n"],
      ["PreInvocation", "kill -9 $$", "{}\n"],
      ["PostToolUse", `printf '%s\\n' '${inject}'`, "{}\n"],             // never sync for other events
    ];
    for (const [ev, script, want] of cases) expect((await run(await stubRoot(script), home, ev)).out).toBe(want);
  });

  test("a FOREIGN conversation's inbox keeps this one on the fast path", async () => {
    const home = await tmp();
    const sessions = join(home, ".config", "cc-status", "sessions");
    await mkdir(sessions, { recursive: true });
    await writeFile(join(sessions, "other.conv-1.mid-aaaaaaaa.agy-inbox"), "{}");
    const root = await stubRoot(`sleep 2; printf '%s\\n' '${inject}'`);
    for (const ev of ["PreInvocation", "Stop"]) {
      const r = await run(root, home, ev);
      expect(r.out).toBe("{}\n");
      expect(r.ms).toBeLessThan(1000);
    }
  });

  test("sync: the wrapper returns at the bundle's FIRST line, not when the bundle exits", async () => {
    const home = await tmp();
    const sessions = join(home, ".config", "cc-status", "sessions");
    await mkdir(sessions, { recursive: true });
    await writeFile(join(sessions, `${CONV}.mid-aaaaaaaa.agy-inbox`), "{}");
    let r = await run(await stubRoot(`printf '%s\\n' '${inject}'; sleep 2`), home, "PreInvocation");
    expect(r.out).toBe(`${inject}\n`);
    expect(r.ms).toBeLessThan(1000);
    r = await run(await stubRoot("echo; sleep 2"), home, "Stop"); // "nothing to say" → {} at once
    expect(r.out).toBe("{}\n");
    expect(r.ms).toBeLessThan(1000);
  });


});
