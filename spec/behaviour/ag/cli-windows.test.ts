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
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { rustBinary, type Sandbox, spec } from "../../harness";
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

/** A `claude.exe` on PATH that exits 0 for `plugin …` (see the header). */
const fakeClaude = (sb: Sandbox): void => copyFileSync(rustBinary(), join(sb.binDir, "claude.exe"));

const rows = (out: string) => out.split("\n").filter(Boolean).map((l) => JSON.parse(l));

spec("BS-AG-807", "installer on Windows: Claude Code's leg and one plain line for every other detected agent, Nomo and Nomo Desktop copied into the install folder (a profile with a space and Korean letters), then `status` runs the installed engine", WINDOWS, async (sb) => {
  const p = profile(sb);
  const before = await sb.exec([p.engine, "setup", "status"], { env: p.env });
  expect([before.exitCode, before.stderr]).toEqual([1, "nomo-ai: Nomo is not installed on this computer yet — run `npx nomo-ai` first.\n"]);

  fakeClaude(sb);
  const r = await sb.exec([p.engine, "setup", "--yes"], { env: p.env });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Claude Code\n  $ claude plugin marketplace add KarrixLee/nomo\n  $ claude plugin install nomo-cc@nomo -y\n  ok\n");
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
      agent: "claude", ok: false, action: "failed", error: "no claude.exe on PATH (a claude.cmd is never run: it needs a command shell)",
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
  expect(odd.stderr).toContain("nomo-ai: Nomo — FAILED\n  NOMO_AI_SHA256 is not two SHA-256s, so the files cannot be checked. Run the bootstrap again.\n");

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

spec("BS-AG-812", "installer on Windows, Claude Code: `--claude` runs claude.exe's own `plugin marketplace add` and `plugin install` (no shell), --dry-run runs nothing, a second setup with Nomo in Claude Code's plugin cache prints the update command and runs nothing, and `uninstall --claude` prints Claude Code's own removal command", WINDOWS, async (sb) => {
  const p = profile(sb);
  fakeClaude(sb);
  const dry = await sb.exec([p.engine, "setup", "--claude", "--dry-run"], { env: p.env });
  expect(dry.exitCode).toBe(0);
  expect(dry.stdout).toContain("Claude Code\n  would run: claude plugin marketplace add KarrixLee/nomo\n  would run: claude plugin install nomo-cc@nomo -y\n  ok (dry run)\n");

  const first = await sb.exec([p.engine, "setup", "--claude", "--json"], { env: p.env });
  expect([first.exitCode, rows(first.stdout)]).toEqual([0, [
    { agent: "claude", ok: true, action: "installed" },
    { agent: "nomo", ok: true, action: "installed" },
  ]]);
  expect(first.stderr).toContain("  $ claude plugin marketplace add KarrixLee/nomo\n  $ claude plugin install nomo-cc@nomo -y\n");

  // What `claude plugin install` leaves: Nomo in Claude Code's plugin cache (under the user's marketplace name).
  mkdirSync(join(p.home, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.5.8"), { recursive: true });
  const again = await sb.exec([p.engine, "setup", "--claude", "--json"], { env: p.env });
  expect([again.exitCode, rows(again.stdout)]).toEqual([0, [
    { agent: "claude", ok: true, action: "already-installed", update: "claude plugin update nomo-cc@nomo" },
    { agent: "nomo", ok: true, action: "installed" },
  ]]);
  expect(again.stderr).not.toContain("$ claude plugin");

  const gone = await sb.exec([p.engine, "setup", "uninstall", "--claude", "--json"], { env: p.env });
  expect([gone.exitCode, rows(gone.stdout)]).toEqual([0, [{ agent: "claude", ok: true, action: "manual", update: "claude plugin uninstall nomo-cc@nomo" }]]);
  expect(existsSync(join(p.installed, "nomo.exe"))).toBe(true); // naming an agent never removes Nomo itself
});

spec("BS-AG-813", "installer on Windows, OpenCode: `--opencode --from <plugin folder>` fills ~/.nomo, writes the stub in <profile>\\.config\\opencode\\plugins as a file URL of the copy's bundle and no /nomo-* commands; OpenCode importing that stub starts the copy's Windows engine as its bridge (paired: the plugin is live); `uninstall --opencode` removes the stub and only it", { ...WINDOWS, timeoutMs: 60_000 }, async (sb) => {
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

  // OpenCode's import of the stub: the bundle in ~/.nomo starts ~/.nomo's Windows engine as its bridge, which
  // answers paired, so the plugin hands OpenCode its hooks.
  sb.write(join(p.env.NOMO_CC_DIR, "config.json"), sb.pairing);
  const { r: oc, calls } = await sb.opencode({ mode: "v1", dist: stub, steps: [{ sleep: 300 }] }, { env: { ...env, NOMO_TEST_OPENCODE_BRIDGE: undefined } });
  expect([oc.exitCode, oc.stderr]).toEqual([0, ""]);
  expect(calls.find((c) => c.call === "init")?.hookKeys.length).toBeGreaterThan(0);

  const gone = await sb.exec([p.engine, "setup", "uninstall", "--opencode", "--json"], { env });
  expect([gone.exitCode, rows(gone.stdout)]).toEqual([0, [{ agent: "opencode", ok: true, action: "removed" }]]);
  expect(existsSync(stub)).toBe(false);
  expect(existsSync(join(config, "plugins"))).toBe(true); // the folder may hold the user's own plugins
  expect(existsSync(join(p.home, ".nomo", "plugin", "dist", "opencode.js"))).toBe(true); // the checkout stays
  expect(existsSync(join(p.installed, "nomo.exe"))).toBe(true);
});
