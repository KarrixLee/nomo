// AG: `nomo setup` on Windows (engine/src/setup/windows.rs + flow.rs `windows_flow`, NOM-331): Claude Code's leg
// (its own `claude plugin` commands, NOM-333) and OpenCode's (the ~/.nomo copy and its stub, NOM-334), one plain
// line for every other agent, Nomo and Nomo Desktop copied from beside the running engine into the install
// folder (each checked there against the hashes the npx bootstrap passes in NOMO_AI_SHA256), then pairing;
// `usage off|on` is the usage switch; `uninstall` takes it out again. Windows only. The profile folder has a
// space and Korean letters, as a real one can (C:\Users\김 철수), and so does the folder the engine runs from
// (the npx bootstrap's cache is in it).
//
// The sandbox sets NOMO_SKIP_WATCHDOG=1, so Nomo Desktop is never started here (no process escapes the case).
// A stand-in `claude.exe` is this build's engine under that name: `plugin …` is an entry it does not know, which
// exits 0 and touches nothing, and `--version` prints its own version (newer than Claude Code's 2.1.139 floor).
// BS-AG-814 updates a real git checkout (the runner's git.exe) while its engine runs; BS-AG-817 uninstalls while a
// bridge runs the installed engine.
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";
import { INSTALLER, pluginCopy } from "./cli-kit";

const WINDOWS = { ...INSTALLER, platforms: ["win32" as const] };
const DESKTOP = "a stand-in Nomo Desktop (never started: NOMO_SKIP_WATCHDOG=1)";
const sha = (b: string | Buffer) => createHash("sha256").update(b).digest("hex");

/** A profile `<root>\김 철수` with Antigravity's folder (no Claude Code: a `~/.claude` without claude.exe is a
 *  detected agent whose leg fails, as on macOS; the Claude cases plant `fakeClaude`), and this build's engine copied into
 *  `%LOCALAPPDATA%\nomo-ai\<a folder with a space>\` with a stand-in Nomo Desktop beside it, as the bootstrap
 *  leaves them. */
function profile(sb: Sandbox, opts: { companion?: boolean; cache?: string } = {}) {
  const home = join(sb.root, "김 철수");
  const local = join(home, "AppData", "Local");
  const cache = join(local, "nomo-ai", opts.cache ?? "cache 캐시");
  mkdirSync(cache, { recursive: true });
  mkdirSync(join(home, ".gemini", "config"), { recursive: true });
  const engine = join(cache, "nomo-windows-x86_64.exe");
  copyFileSync(rustBinary(), engine);
  if (opts.companion !== false) writeFileSync(join(cache, "nomo-desktop-windows-x86_64.exe"), DESKTOP);
  const env = { USERPROFILE: home, LOCALAPPDATA: local, NOMO_CC_DIR: join(home, ".config", "cc-status"), NO_COLOR: "1" };
  // NOM-328's install folder (desktop/install.rs): nomo.exe and nomo-desktop.exe in it.
  const installed = join(local, "Programs", "Nomo Desktop");
  return { home, local, cache, engine, env, installed };
}

/** A `git.exe` in `dir` (default: on PATH), which Claude Code clones its marketplace with: setup only looks for it
 *  (NOM-400), so this build's engine stands in. */
const fakeGit = (sb: Sandbox, dir = sb.binDir): void => {
  mkdirSync(dir, { recursive: true });
  copyFileSync(rustBinary(), join(dir, "git.exe"));
};
/** A `claude.exe` on PATH that exits 0 for `plugin …` (see the header), and the Git it needs. */
const fakeClaude = (sb: Sandbox): void => {
  copyFileSync(rustBinary(), join(sb.binDir, "claude.exe"));
  fakeGit(sb);
};

const rows = (out: string) => out.split("\n").filter(Boolean).map((l) => JSON.parse(l));

spec("BS-AG-807", "installer on Windows: Claude Code's leg and one plain line for every other detected agent, Nomo and Nomo Desktop copied into the install folder (a profile with a space and Korean letters), then `status` runs the installed engine", WINDOWS, async (sb) => {
  const p = profile(sb);
  const before = await sb.exec([p.engine, "setup", "status"], { env: p.env });
  expect([before.exitCode, before.stderr]).toEqual([1, "nomo-ai: Nomo is not installed on this computer yet — run `npx nomo-ai` first.\n"]);

  fakeClaude(sb);
  const r = await sb.exec([p.engine, "setup", "--yes"], { env: p.env });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Claude Code\n  $ claude plugin marketplace add KarrixLee/nomo\n  $ claude plugin marketplace update nomo\n  $ claude plugin install nomo-cc@nomo -y\n  ok\n");
  expect(r.stdout).not.toContain("Warning:");
  expect(r.stdout).toContain("Restart Claude Code so Nomo's hooks load.");
  expect(r.stdout).toContain("Antigravity: usage limits only (through agy); its sessions are not on Windows yet\n");
  expect(r.stdout).toContain("not starting Nomo Desktop (NOMO_SKIP_WATCHDOG=1)\n");
  expect(r.stdout).toContain("  ok\n");
  expect(r.stdout).toContain("Pair your phone: run `npx nomo-ai pair` from any folder");
  expect(readFileSync(join(p.installed, "nomo.exe")).equals(readFileSync(p.engine))).toBe(true);
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe(DESKTOP);

  const after = await sb.exec([p.engine, "setup", "status"], { env: p.env });
  expect(after.exitCode).toBe(0);
  expect(after.stdout).toContain("NOT PAIRED");

  // `npx nomo-ai usage off|on|status` (no short command on Windows): the installed engine's `usage` entry and
  // its no-usage file, which the helper reads at its next check.
  const noUsage = join(p.env.NOMO_CC_DIR, "no-usage");
  const off = await sb.exec([p.engine, "setup", "usage", "off"], { env: p.env });
  expect([off.exitCode, off.stdout, existsSync(noUsage)]).toEqual([0, expect.stringContaining("Usage from this computer is OFF"), true]);
  const status = await sb.exec([p.engine, "setup", "usage"], { env: p.env });
  expect([status.exitCode, status.stdout]).toEqual([0, expect.stringContaining("Usage from this computer: OFF")]);
  const on = await sb.exec([p.engine, "setup", "usage", "on"], { env: p.env });
  expect([on.exitCode, on.stdout, existsSync(noUsage)]).toEqual([0, expect.stringContaining("Usage from this computer is ON"), false]);
});

spec("BS-AG-821", "installer on Windows: --agents-only (Nomo Desktop's own runs) sets up the agents and never touches Nomo itself: no Nomo row, nothing in the install folder, Nomo Desktop never started", WINDOWS, async (sb) => {
  const p = profile(sb);
  fakeClaude(sb);
  const r = await sb.exec([p.engine, "setup", "--json", "--yes", "--agents-only"], { env: p.env });

  expect(r.exitCode).toBe(0);
  expect(rows(r.stdout)).toEqual([
    { agent: "claude", ok: true, action: "installed" },
    { agent: "antigravity", ok: false, action: "unsupported", error: expect.any(String) },
  ]);
  expect(existsSync(p.installed)).toBe(false);
  expect(r.stderr).not.toContain("not starting Nomo Desktop");
  expect(readFileSync(join(p.env.NOMO_CC_DIR, "desktop-setup"), "utf8")).toMatch(new RegExp(`^${PLUGIN_VERSION.replaceAll(".", "\\.")} \\S+$`)); // "<version> <build>"
});

spec("BS-AG-808", "installer on Windows: --json gives one `unsupported` result per named agent that is not set up on Windows, a `failed` Claude Code row with no claude.exe on PATH (Nomo still installed, exit 1); --dry-run writes nothing; no Nomo Desktop beside the engine fails with exit 1", WINDOWS, async (sb) => {
  const p = profile(sb);
  const dry = await sb.exec([p.engine, "setup", "--yes", "--dry-run"], { env: p.env });
  expect(dry.exitCode).toBe(0);
  expect(dry.stdout).toContain("  would start Nomo Desktop\n");
  expect(existsSync(p.installed)).toBe(false);

  const json = await sb.exec([p.engine, "setup", "--json", "--claude", "--antigravity", "--codex"], { env: p.env });
  expect(json.exitCode).toBe(1);
  expect(rows(json.stdout)).toEqual([
    {
      agent: "claude", ok: false, action: "failed", error: "no claude.exe on PATH",
      hint: "Install the Claude Code CLI, or from inside Claude Code run:\n    /plugin marketplace add KarrixLee/nomo\n    /plugin install nomo-cc@nomo",
    },
    { agent: "codex", ok: false, action: "unsupported", error: "not on Windows yet" },
    { agent: "antigravity", ok: false, action: "unsupported", error: "usage limits only (through agy); its sessions are not on Windows yet" },
    { agent: "nomo", ok: true, action: "installed" },
  ]);
  expect(existsSync(join(p.installed, "nomo.exe"))).toBe(true);

  const bare = profile(sb, { companion: false, cache: "bare 빈" });
  const missing = await sb.exec([bare.engine, "setup", "--yes"], { env: bare.env });
  expect(missing.exitCode).toBe(1);
  expect(missing.stderr).toContain("nomo-ai: Nomo — FAILED\n  Nomo Desktop (nomo-desktop-windows-x86_64.exe) is missing beside ");
});

spec("BS-AG-809", "installer on Windows: each copy is checked in the install folder against the bootstrap's NOMO_AI_SHA256; a second setup with a new Nomo Desktop replaces it; a swapped file is refused and the old pair kept; `uninstall --<agent>` never removes Nomo itself; a bare uninstall stops Nomo, removes its files and the install folder (a test run never touches the real sign-in entry), and a second one finds nothing to remove", WINDOWS, async (sb) => {
  const p = profile(sb);
  const companion = join(p.cache, "nomo-desktop-windows-x86_64.exe");
  const engineSha = sha(readFileSync(p.engine));
  const setup = (desktop: string, args: string[] = ["--yes"]) =>
    sb.exec([p.engine, "setup", ...args], { env: { ...p.env, NOMO_AI_SHA256: `${engineSha} ${sha(desktop)}` } });

  expect((await setup(DESKTOP)).exitCode).toBe(0);
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe(DESKTOP);

  // The update path: a new release's Nomo Desktop replaces the installed one; nothing is left aside.
  const v2 = "Nomo Desktop, the next release";
  writeFileSync(companion, v2);
  const update = await setup(v2);
  expect(update.exitCode).toBe(0);
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe(v2);
  expect(readdirSync(p.installed).sort()).toEqual(["build-stamp", "nomo-desktop.exe", "nomo.exe"]);

  // Naming an agent never removes Nomo itself.
  const named = await sb.exec([p.engine, "setup", "uninstall", "--opencode", "--claude", "--json"], { env: p.env });
  expect(named.exitCode).toBe(0);
  expect(rows(named.stdout)).toEqual([
    { agent: "claude", ok: true, action: "manual", update: "claude plugin uninstall nomo-cc@nomo" },
    { agent: "opencode", ok: true, action: "removed" },
  ]);
  expect(named.stdout + named.stderr).toContain("nothing of Nomo's in ");
  expect(readdirSync(p.installed).sort()).toEqual(["build-stamp", "nomo-desktop.exe", "nomo.exe"]);

  // The file beside the engine is not the one the bootstrap checked: refused, the installed pair and its
  // build-stamp put back (desktop/install.rs `install_staged`).
  const stampBefore = readFileSync(join(p.installed, "build-stamp"), "utf8");
  writeFileSync(companion, "something put there after the check");
  const swapped = await setup("the release the bootstrap checked");
  expect(swapped.exitCode).toBe(1);
  expect(swapped.stderr).toContain("is not the file that was checked");
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe(v2);
  expect(readdirSync(p.installed).some((n) => n.endsWith(".new"))).toBe(false);
  expect(readFileSync(join(p.installed, "build-stamp"), "utf8")).toBe(stampBefore);

  // Hashes that are not two SHA-256s are refused, never read as "unchecked".
  const odd = await sb.exec([p.engine, "setup", "--yes"], { env: { ...p.env, NOMO_AI_SHA256: "not-a-hash" } });
  expect(odd.exitCode).toBe(1);
  expect(odd.stderr).toContain("nomo-ai: Nomo — FAILED\n  NOMO_AI_SHA256 (or --sha256) is not two SHA-256s, so the files cannot be checked. Run the bootstrap or the installer again.\n");

  const dry = await sb.exec([p.engine, "setup", "uninstall", "--dry-run"], { env: p.env });
  expect(dry.exitCode).toBe(0);
  expect(dry.stdout).toContain("would stop Nomo Desktop and the helper, remove the sign-in entry and Nomo's files in ");
  const dryJson = await sb.exec([p.engine, "setup", "uninstall", "--dry-run", "--json"], { env: p.env });
  expect(rows(dryJson.stdout)).toEqual([{ agent: "nomo", ok: true, action: "would-remove", reason: "sign-in entry left alone: NOMO_SKIP_WATCHDOG=1" }]);
  expect(existsSync(p.installed)).toBe(true);

  const gone = await sb.exec([p.engine, "setup", "uninstall", "--json"], { env: p.env });
  expect(gone.exitCode).toBe(0);
  expect(rows(gone.stdout)).toEqual([{ agent: "nomo", ok: true, action: "removed", reason: "sign-in entry left alone: NOMO_SKIP_WATCHDOG=1" }]);
  expect(gone.stderr).toContain("left the sign-in entry alone (NOMO_SKIP_WATCHDOG=1, a test run)");
  expect(existsSync(p.installed)).toBe(false);

  const again = await sb.exec([p.engine, "setup", "uninstall", "--json"], { env: p.env });
  expect(again.exitCode).toBe(0);
  expect(rows(again.stdout)).toEqual([{ agent: "nomo", ok: true, action: "skipped", reason: "nothing to remove" }]);
  // A sign-in entry left behind with the folder gone is still removed (here: left alone, a test run).
  expect(again.stderr).toContain("left the sign-in entry alone (NOMO_SKIP_WATCHDOG=1, a test run)");
});

spec("BS-AG-811", "Nomo Desktop follows the plugin on Windows: `desktop-update` (what a hook of a newer build starts instead of the helper) replaces an older version's installed copy with the engine and Nomo Desktop beside it, checked against the SHA256SUMS beside them, and traces the builds; the same build is left alone, a newer one is never replaced, and a pair SHA256SUMS does not list is never copied", WINDOWS, async (sb) => {
  const p = profile(sb);
  const companion = join(p.cache, "nomo-desktop-windows-x86_64.exe");
  const stampFile = join(p.installed, "build-stamp");
  const trace = join(p.env.NOMO_CC_DIR, "session-trace.log");
  const updates = (result: string) =>
    existsSync(trace)
      ? readFileSync(trace, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l)).filter((l) => l.event === "desktop-update" && l.result === result)
      : [];
  // The release's checksums beside the plugin's pair, as plugin/bin/SHA256SUMS ships them.
  const sums = () =>
    writeFileSync(join(p.cache, "SHA256SUMS"), `${sha(readFileSync(p.engine))}  nomo-windows-x86_64.exe\n${sha(readFileSync(companion))}  nomo-desktop-windows-x86_64.exe\n`);
  const update = () => sb.exec([p.engine, "desktop-update"], { env: p.env });
  expect((await sb.exec([p.engine, "setup", "--yes"], { env: p.env })).exitCode).toBe(0);
  const mine = `${(await sb.exec([p.engine, "--version"])).stdout.trim()} ${(await sb.exec([p.engine, "--build-stamp"])).stdout.trim()}`;
  expect(readFileSync(stampFile, "utf8").trim()).toBe(mine);

  // This very build is installed: nothing to do (one `kept` line).
  writeFileSync(companion, "Nomo Desktop, the next build");
  sums();
  expect((await update()).exitCode).toBe(0);
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe(DESKTOP);
  expect(updates("kept").length).toBe(1);

  // An older version: a pair SHA256SUMS does not list is never copied.
  writeFileSync(stampFile, "0.0.1 older");
  writeFileSync(companion, "a Nomo Desktop from a half-done pull");
  expect((await update()).exitCode).toBe(0);
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe(DESKTOP);
  expect(readFileSync(stampFile, "utf8").trim()).toBe("0.0.1 older");
  expect(updates("failed")).toEqual([expect.objectContaining({ from: "0.0.1 older", to: mine, attempt: 1 })]);

  // The listed pair: replaced (its retry), nothing left aside, one `updated` line.
  writeFileSync(companion, "Nomo Desktop, the next build");
  sums();
  expect((await update()).exitCode).toBe(0);
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe("Nomo Desktop, the next build");
  expect(readFileSync(join(p.installed, "nomo.exe")).equals(readFileSync(p.engine))).toBe(true);
  expect(readFileSync(stampFile, "utf8").trim()).toBe(mine);
  expect(readdirSync(p.installed).sort()).toEqual(["build-stamp", "nomo-desktop.exe", "nomo.exe"]);
  expect(updates("updated")).toEqual([expect.objectContaining({ from: "0.0.1 older", to: mine, attempt: 2, desktop: "skipped" })]);

  // A newer version installed: never replaced by this older one.
  writeFileSync(stampFile, "999.0.0 newer");
  writeFileSync(companion, "an older Nomo Desktop");
  sums();
  expect((await update()).exitCode).toBe(0);
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe("Nomo Desktop, the next build");
  expect(readFileSync(stampFile, "utf8").trim()).toBe("999.0.0 newer");
  expect(updates("updated").length).toBe(1);
});

spec("BS-AG-812", "installer on Windows, Claude Code: `--claude` runs claude.exe's own `plugin marketplace add`, `marketplace update` and `plugin install` (no shell), --dry-run runs nothing, a second setup with Nomo in Claude Code's installed_plugins.json prints the update command and runs nothing (a cache folder an uninstall left behind is not installed), `uninstall --claude` prints Claude Code's own removal command, and so does a bare uninstall, before it removes Nomo", WINDOWS, async (sb) => {
  const p = profile(sb);
  fakeClaude(sb);
  const dry = await sb.exec([p.engine, "setup", "--claude", "--dry-run"], { env: p.env });
  expect(dry.exitCode).toBe(0);
  expect(dry.stdout).toContain("Claude Code\n  would run: claude plugin marketplace add KarrixLee/nomo\n  would run: claude plugin marketplace update nomo\n  would run: claude plugin install nomo-cc@nomo -y\n  ok (dry run)\n");

  const first = await sb.exec([p.engine, "setup", "--claude", "--json"], { env: p.env });
  expect([first.exitCode, rows(first.stdout)]).toEqual([0, [
    { agent: "claude", ok: true, action: "installed" },
    { agent: "nomo", ok: true, action: "installed" },
  ]]);
  expect(first.stderr).toContain("  $ claude plugin marketplace add KarrixLee/nomo\n  $ claude plugin marketplace update nomo\n  $ claude plugin install nomo-cc@nomo -y\n");

  // What `claude plugin uninstall` leaves behind: the cache folder, marked orphaned. Not installed: the leg runs.
  const cache = join(p.home, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.5.8");
  mkdirSync(cache, { recursive: true });
  writeFileSync(join(cache, ".orphaned_at"), "1765000000000");
  const orphaned = await sb.exec([p.engine, "setup", "--claude", "--json"], { env: p.env });
  expect([orphaned.exitCode, rows(orphaned.stdout)[0]]).toEqual([0, { agent: "claude", ok: true, action: "installed" }]);

  // What `claude plugin install` records: Nomo in Claude Code's own installed_plugins.json (any marketplace name).
  writeFileSync(join(p.home, ".claude", "plugins", "installed_plugins.json"), JSON.stringify({ version: 2, plugins: { "nomo-cc@nomo": [{ scope: "user" }] } }));
  const again = await sb.exec([p.engine, "setup", "--claude", "--json"], { env: p.env });
  expect([again.exitCode, rows(again.stdout)]).toEqual([0, [
    { agent: "claude", ok: true, action: "already-installed", update: "claude plugin update nomo-cc@nomo" },
    { agent: "nomo", ok: true, action: "installed" },
  ]]);
  expect(again.stderr).not.toContain("$ claude plugin");

  const gone = await sb.exec([p.engine, "setup", "uninstall", "--claude", "--json"], { env: p.env });
  expect([gone.exitCode, rows(gone.stdout)]).toEqual([0, [{ agent: "claude", ok: true, action: "manual", update: "claude plugin uninstall nomo-cc@nomo" }]]);
  expect(existsSync(join(p.installed, "nomo.exe"))).toBe(true); // naming an agent never removes Nomo itself

  // A bare uninstall: Claude Code's hooks would start the helper from the plugin's own engine, so its removal
  // command is printed (Claude Code's to run, as `uninstall --claude`), then Nomo itself goes.
  const bare = await sb.exec([p.engine, "setup", "uninstall", "--json"], { env: p.env });
  expect([bare.exitCode, rows(bare.stdout)]).toEqual([0, [
    { agent: "claude", ok: true, action: "manual", update: "claude plugin uninstall nomo-cc@nomo" },
    { agent: "nomo", ok: true, action: "removed", reason: "sign-in entry left alone: NOMO_SKIP_WATCHDOG=1" },
  ]]);
  expect(existsSync(p.installed)).toBe(false);
});

spec("BS-AG-813", "installer on Windows, OpenCode: `--opencode --from <plugin folder>` fills ~/.nomo, writes the stub in <profile>\\.config\\opencode\\plugins as a file URL of the copy's bundle and no /nomo-* commands; OpenCode importing that stub starts Nomo Desktop's installed engine as its bridge, not ~/.nomo's (paired: the plugin is live); `uninstall --opencode` removes the stub and only it; a bare uninstall removes the stub too, then Nomo; with nothing installed the bridge is ~/.nomo's own engine", { ...WINDOWS, timeoutMs: 90_000 }, async (sb) => {
  const p = profile(sb);
  const app = pluginCopy(join(sb.root, "앱 app", "plugin"));
  // OpenCode's own default (global-roots.ts): XDG_CONFIG_HOME unset, so <profile>\.config\opencode.
  const env = { ...p.env, XDG_CONFIG_HOME: "" };
  const r = await sb.exec([p.engine, "setup", "--opencode", "--from", app, "--json"], { env });
  expect([r.exitCode, rows(r.stdout)]).toEqual([0, [
    { agent: "opencode", ok: true, action: "installed" },
    { agent: "nomo", ok: true, action: "installed" },
  ]]);
  expect(r.stderr).toContain("opencode-install: no /nomo-* commands on Windows: run `npx nomo-ai pair` (or status, reset, unpair) from any terminal\n");

  const config = join(p.home, ".config", "opencode");
  const stub = join(config, "plugins", "nomo.js");
  // The leg's engine names its plugin folder by its real path, made plain: C:/…/.nomo/plugin.
  const root = realpathSync.native(join(p.home, ".nomo", "plugin")).replaceAll("\\", "/");
  expect(readFileSync(stub, "utf8")).toBe(`// nomo-opencode-install — regenerate with npx nomo-ai --opencode\nexport { default } from "file:///${root}/dist/opencode.js";\n`);
  expect(existsSync(join(config, "commands"))).toBe(false);

  // OpenCode's import of the stub: the bundle in ~/.nomo starts the engine in Nomo Desktop's install folder as
  // its bridge (a running ~/.nomo engine would stand in the way of that checkout's updates), which answers
  // paired, so the plugin hands OpenCode its hooks. ~/.nomo's own engine is moved away to prove it.
  sb.write(join(p.env.NOMO_CC_DIR, "config.json"), sb.pairing);
  const importStub = async () => {
    const { r: oc, calls } = await sb.opencode({ mode: "v1", dist: stub, steps: [{ sleep: 300 }] }, { env: { ...env, NOMO_TEST_OPENCODE_BRIDGE: undefined } });
    expect([oc.exitCode, oc.stderr]).toEqual([0, ""]);
    return calls.find((c) => c.call === "init")?.hookKeys.length ?? 0;
  };
  const checkoutEngine = join(p.home, ".nomo", "plugin", "bin", "nomo-windows-x86_64.exe");
  renameSync(checkoutEngine, `${checkoutEngine}.away`);
  expect(await importStub()).toBeGreaterThan(0);
  renameSync(`${checkoutEngine}.away`, checkoutEngine);

  const gone = await sb.exec([p.engine, "setup", "uninstall", "--opencode", "--json"], { env });
  expect([gone.exitCode, rows(gone.stdout)]).toEqual([0, [{ agent: "opencode", ok: true, action: "removed" }]]);
  expect(existsSync(stub)).toBe(false);
  expect(existsSync(join(config, "plugins"))).toBe(true); // the folder may hold the user's own plugins
  expect(existsSync(join(p.home, ".nomo", "plugin", "dist", "opencode.js"))).toBe(true); // the checkout stays
  expect(existsSync(join(p.installed, "nomo.exe"))).toBe(true);

  // A bare uninstall takes the stub out too (OpenCode would keep loading Nomo), then Nomo itself.
  expect((await sb.exec([p.engine, "setup", "--opencode", "--from", app], { env })).exitCode).toBe(0);
  expect(existsSync(stub)).toBe(true);
  const bare = await sb.exec([p.engine, "setup", "uninstall", "--json"], { env });
  expect([bare.exitCode, rows(bare.stdout)]).toEqual([0, [
    { agent: "opencode", ok: true, action: "removed" },
    { agent: "nomo", ok: true, action: "removed", reason: "sign-in entry left alone: NOMO_SKIP_WATCHDOG=1" },
  ]]);
  expect([existsSync(stub), existsSync(p.installed)]).toEqual([false, false]);

  // Nothing installed: the bridge falls back to ~/.nomo's own engine (the stub written by that copy's leg).
  expect((await sb.exec([checkoutEngine, "setup", "opencode-install"], { env })).exitCode).toBe(0);
  expect(await importStub()).toBeGreaterThan(0);
});

spec("BS-AG-828", "installer on Windows, OpenCode: `--opencode --from-engine` (Nomo Desktop's runs, NOM-378) fills ~/.nomo from the plugin built into the engine, with no plugin folder anywhere: every file of plugin/ but bin/ byte for byte, the running engine in plugin\\bin, the .nomo-app marker; the stub points at that copy; the next run (the refresh after an update) swaps a whole copy in, so nothing of the old one stays", { ...WINDOWS, timeoutMs: 90_000 }, async (sb) => {
  const p = profile(sb);
  const env = { ...p.env, XDG_CONFIG_HOME: "" };
  const r = await sb.exec([p.engine, "setup", "--opencode", "--from-engine", "--json"], { env });
  expect([r.exitCode, rows(r.stdout)]).toEqual([0, [
    { agent: "opencode", ok: true, action: "installed" },
    { agent: "nomo", ok: true, action: "installed" },
  ]]);
  const copy = join(p.home, ".nomo", "plugin");
  const sameAsPlugin = () => {
    const files = (readdirSync(PLUGIN, { recursive: true }) as string[])
      .filter((rel) => !rel.startsWith(`bin\\`) && rel !== "bin" && statSync(join(PLUGIN, rel)).isFile());
    expect(files).toContain(join(".claude-plugin", "plugin.json"));
    for (const rel of files) expect([rel, readFileSync(join(copy, rel)).equals(readFileSync(join(PLUGIN, rel)))]).toEqual([rel, true]);
    expect(readFileSync(join(copy, "bin", "nomo-windows-x86_64.exe")).equals(readFileSync(p.engine))).toBe(true);
  };
  sameAsPlugin();
  expect(readFileSync(join(p.home, ".nomo", ".nomo-app"), "utf8")).toContain("Copied from the plugin built into this engine, version ");
  const root = realpathSync.native(copy).replaceAll("\\", "/");
  expect(readFileSync(join(p.home, ".config", "opencode", "plugins", "nomo.js"), "utf8")).toContain(`from "file:///${root}/dist/opencode.js";`);

  // The refresh after an update: the same run over the copy swaps a whole one in.
  writeFileSync(join(copy, "dist", "stale.mjs"), "an older version's file");
  const again = await sb.exec([p.engine, "setup", "--opencode", "--from-engine", "--json"], { env });
  expect([again.exitCode, rows(again.stdout)[0]?.agent, rows(again.stdout)[0]?.ok]).toEqual([0, "opencode", true]);
  expect(existsSync(join(copy, "dist", "stale.mjs"))).toBe(false);
  sameAsPlugin();
  expect(readdirSync(p.home).filter((n) => n.startsWith(".nomo"))).toEqual([".nomo"]);
});

spec("BS-AG-814", "installer on Windows, OpenCode through git: a ~/.nomo checkout one commit behind is fast-forwarded while its engine runs (the updater `nomo setup` starts is that file, and a bridge started from it before Nomo Desktop was installed): the changed .exe is moved into the git folder first, so the checkout ends clean, at the new commit, with the new engine, the bridge still running; the next update deletes what the last one moved; with no stub, setup's own pull (the install path) moves it aside too", { ...WINDOWS, timeoutMs: 150_000 }, async (sb) => {
  const p = profile(sb);
  const gitExe = Bun.which("git");
  if (!gitExe) throw new Error("this case needs git on the runner's PATH");
  const sys = process.env.SystemRoot ?? "C:\\Windows";
  const env = { ...p.env, XDG_CONFIG_HOME: "", PATH: [dirname(gitExe), sb.binDir, join(sys, "System32"), sys].join(";") };
  const git = (cwd: string, ...args: string[]) => {
    const r = spawnSync(gitExe, ["-c", "user.name=spec", "-c", "user.email=spec@example.invalid", "-c", "core.autocrlf=false", ...args], { cwd, env: { ...process.env, HOME: p.home, GIT_CONFIG_NOSYSTEM: "1" }, encoding: "utf8" });
    if (r.status !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr}`);
    return r.stdout.trim();
  };
  // The remote: Nomo's plugin folder in a repository of its own. The checkout's origin is Nomo's GitHub URL (the
  // updater accepts no other) but never fetched: its branch tracks a second remote, this folder.
  const up = join(sb.root, "up 원격");
  pluginCopy(join(up, "plugin"));
  writeFileSync(join(up, ".gitattributes"), "* -text\n");
  git(up, "init", "-q", "-b", "main");
  git(up, "add", "-A");
  git(up, "commit", "-q", "-m", "this build");
  const nomo = join(p.home, ".nomo");
  git(sb.root, "clone", "-q", up, nomo);
  git(nomo, "remote", "rename", "origin", "up");
  git(nomo, "remote", "add", "origin", "https://github.com/KarrixLee/nomo.git");
  const leg = join(nomo, "plugin", "bin", "nomo-windows-x86_64.exe");
  expect((await sb.exec([leg, "setup", "opencode-install"], { env })).exitCode).toBe(0);

  const manifest = join(up, "plugin", ".claude-plugin", "plugin.json");
  const from = JSON.parse(readFileSync(manifest, "utf8")).version;
  const release = (version: string) => {
    writeFileSync(manifest, JSON.stringify({ ...JSON.parse(readFileSync(manifest, "utf8")), version }, null, 2));
    const upEngine = join(up, "plugin", "bin", "nomo-windows-x86_64.exe");
    appendFileSync(upEngine, `\nbuild ${version}\n`); // still a program: Windows ignores trailing bytes
    // As a release ships it: the updater runs a pulled engine only when its SHA256SUMS lists it.
    writeFileSync(join(up, "plugin", "bin", "SHA256SUMS"), `${sha(readFileSync(upEngine))}  nomo-windows-x86_64.exe\n`);
    git(up, "add", "-A");
    git(up, "commit", "-q", "-m", version);
  };
  release("9.9.9");

  // A bridge from the checkout's engine, as OpenCode runs one when nothing is installed (it waits for its hello).
  const bridge = spawn(leg, ["opencode-bridge"], { stdio: ["pipe", "ignore", "ignore"], env: { ...process.env, ...env, HOME: p.home, NOMO_SKIP_WATCHDOG: "1" }, windowsHide: true });
  try {
    await Bun.sleep(300);
    expect(bridge.exitCode).toBeNull();
    const r = await sb.exec([p.engine, "setup", "--opencode", "--json"], { env, timeoutMs: 60_000 });
    expect([r.exitCode, rows(r.stdout)]).toEqual([0, [
      { agent: "opencode", ok: true, action: "updated" },
      { agent: "nomo", ok: true, action: "installed" },
    ]]);
    expect(r.stderr).toContain(`Update available: ${from} → 9.9.9.\n`);
    expect(r.stderr).toContain("Updated to 9.9.9.\n");
    expect(git(nomo, "status", "--porcelain")).toBe("");
    expect(git(nomo, "rev-parse", "HEAD")).toBe(git(up, "rev-parse", "HEAD"));
    expect(readFileSync(leg).equals(readFileSync(join(up, "plugin", "bin", "nomo-windows-x86_64.exe")))).toBe(true);
    expect(bridge.exitCode).toBeNull(); // still running its old image, from the git folder
  } finally {
    bridge.kill();
    if (bridge.exitCode === null) await once(bridge, "exit");
  }
  const aside = join(nomo, ".git", "nomo-old");
  const first = readdirSync(aside);
  expect(first).toHaveLength(1);
  expect(first[0]).toStartWith("nomo-windows-x86_64.exe.old-");

  release("9.9.10");
  const next = await sb.exec([p.engine, "setup", "--opencode", "--json"], { env, timeoutMs: 60_000 });
  expect([next.exitCode, rows(next.stdout)[0]]).toEqual([0, { agent: "opencode", ok: true, action: "updated" }]);
  expect(git(nomo, "status", "--porcelain")).toBe("");
  const second = readdirSync(aside);
  expect(second).toHaveLength(1); // the updater's own old image this time; the first one is gone
  expect(second).not.toEqual(first);

  // The install path: with no Nomo stub (`uninstall --opencode` keeps ~/.nomo), setup pulls the checkout itself
  // (fetch, then the fast-forward), and moves the changed engine aside first in the same way, while a bridge runs it.
  expect((await sb.exec([p.engine, "setup", "uninstall", "--opencode"], { env })).exitCode).toBe(0);
  release("9.9.11");
  const again = spawn(leg, ["opencode-bridge"], { stdio: ["pipe", "ignore", "ignore"], env: { ...process.env, ...env, HOME: p.home, NOMO_SKIP_WATCHDOG: "1" }, windowsHide: true });
  try {
    await Bun.sleep(300);
    expect(again.exitCode).toBeNull();
    const r = await sb.exec([p.engine, "setup", "--opencode", "--json"], { env, timeoutMs: 60_000 });
    expect([r.exitCode, rows(r.stdout)[0]]).toEqual([0, { agent: "opencode", ok: true, action: "installed" }]);
    expect(git(nomo, "status", "--porcelain")).toBe("");
    expect(git(nomo, "rev-parse", "HEAD")).toBe(git(up, "rev-parse", "HEAD"));
    expect(readFileSync(leg).equals(readFileSync(join(up, "plugin", "bin", "nomo-windows-x86_64.exe")))).toBe(true);
    expect(again.exitCode).toBeNull();
  } finally {
    again.kill();
    if (again.exitCode === null) await once(again, "exit");
  }
});

spec("BS-AG-817", "installer on Windows: a bare uninstall while OpenCode's bridge runs Nomo Desktop's installed engine ends that bridge first, then removes Nomo's files and the install folder (it used to stop part way: nomo.exe could not be deleted, the stamp already gone)", { ...WINDOWS, timeoutMs: 60_000 }, async (sb) => {
  const p = profile(sb);
  expect((await sb.exec([p.engine, "setup", "--yes"], { env: p.env })).exitCode).toBe(0);
  // What OpenCode runs (bridge.ts `windowsEngine`): the installed engine, held open as long as OpenCode runs.
  const bridge = spawn(join(p.installed, "nomo.exe"), ["opencode-bridge"], { stdio: ["pipe", "ignore", "ignore"], env: { ...process.env, ...p.env, HOME: p.home, NOMO_SKIP_WATCHDOG: "1" }, windowsHide: true });
  const exited = once(bridge, "exit");
  try {
    await Bun.sleep(300);
    expect(bridge.exitCode).toBeNull();
    const gone = await sb.exec([p.engine, "setup", "uninstall", "--json"], { env: p.env, timeoutMs: 30_000 });
    expect([gone.exitCode, rows(gone.stdout)]).toEqual([0, [{ agent: "nomo", ok: true, action: "removed", reason: "sign-in entry left alone: NOMO_SKIP_WATCHDOG=1" }]]);
    expect(gone.stderr).toContain(`ended 1 more program(s) running from ${p.installed} (an OpenCode bridge)`);
    expect(existsSync(p.installed)).toBe(false);
    await exited; // ended by the uninstall, not by this case
  } finally {
    if (bridge.exitCode === null && bridge.signalCode === null) bridge.kill();
  }
});

spec("BS-AG-815", "installer on Windows, Claude Code installed with npm: the `claude.cmd` shim is never run; the native claude.exe npm put behind it (node_modules\\@anthropic-ai\\claude-code\\bin) runs by its absolute path; while that path still holds the package's placeholder (no postinstall), the leg fails and says to update Claude Code", WINDOWS, async (sb) => {
  const p = profile(sb);
  const npm = join(p.home, "AppData", "Roaming", "npm");
  const native = join(npm, "node_modules", "@anthropic-ai", "claude-code", "bin", "claude.exe");
  mkdirSync(dirname(native), { recursive: true });
  writeFileSync(join(npm, "claude.cmd"), "@ECHO off\r\nexit /b 9\r\n");
  writeFileSync(native, 'echo "Error: claude native binary not installed." >&2\nexit 1\n'); // the package's own placeholder
  const sys = process.env.SystemRoot ?? "C:\\Windows";
  const env = { ...p.env, PATH: [npm, sb.binDir, join(sys, "System32"), sys].join(";") };

  const placeholder = await sb.exec([p.engine, "setup", "--claude", "--json"], { env });
  expect(placeholder.exitCode).toBe(1);
  expect(rows(placeholder.stdout)[0]).toEqual({
    agent: "claude", ok: false, action: "failed",
    error: "npm's claude.cmd is on PATH, but no native claude.exe behind it (Nomo never runs a .cmd: it needs a command shell)",
    hint: "Update Claude Code (npm install -g @anthropic-ai/claude-code@latest: 2.1.113 and newer\nship claude.exe; a postinstall that did not run leaves a placeholder), or from inside\nClaude Code run:\n    /plugin marketplace add KarrixLee/nomo\n    /plugin install nomo-cc@nomo",
  });

  copyFileSync(rustBinary(), native); // what the postinstall puts there: the native build (here this engine, see the header)
  fakeGit(sb);
  const r = await sb.exec([p.engine, "setup", "--claude"], { env });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain(`Claude Code\n  $ ${native} plugin marketplace add KarrixLee/nomo\n  $ ${native} plugin marketplace update nomo\n  $ ${native} plugin install nomo-cc@nomo -y\n  ok\n`);
  expect(r.stdout).not.toContain("Warning:");
});

spec("BS-AG-831", "installer on Windows without Git (NOM-400): Claude Code's leg runs nothing and says why and where to get Git for Windows, in the terminal and in --json (`needs: \"git\"`, which Nomo Desktop's menu shows as \"needs Git\"); a Git installed for this user after the caller's PATH was read (%LOCALAPPDATA%\\Programs\\Git\\cmd, not on PATH) is found, so \"Try again\" works", WINDOWS, async (sb) => {
  const p = profile(sb);
  fakeClaude(sb);
  rmSync(join(sb.binDir, "git.exe"));
  const error = "Git isn't installed on this computer, and setting up Claude Code needs it";
  const hint = "Install Git for Windows from https://git-scm.com/download/win (the standard options are fine),\nthen run this again.";

  const json = await sb.exec([p.engine, "setup", "--json", "--claude", "--agents-only"], { env: p.env });
  expect(json.exitCode).toBe(1);
  expect(rows(json.stdout)).toEqual([{ agent: "claude", ok: false, action: "failed", error, hint, needs: "git" }]);

  const terminal = await sb.exec([p.engine, "setup", "--claude", "--agents-only"], { env: p.env });
  expect(terminal.exitCode).toBe(1);
  expect(terminal.stdout).not.toContain("plugin marketplace add");
  expect(terminal.stderr).toContain(`Claude Code — FAILED\n  ${error}\n  ${hint.replace("\n", "\n  ")}\n`);

  fakeGit(sb, join(p.local, "Programs", "Git", "cmd"));
  const after = await sb.exec([p.engine, "setup", "--json", "--claude", "--agents-only"], { env: p.env });
  expect(after.exitCode).toBe(0);
  expect(rows(after.stdout)).toEqual([{ agent: "claude", ok: true, action: "installed" }]);
});
