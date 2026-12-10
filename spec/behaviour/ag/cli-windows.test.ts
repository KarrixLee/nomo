// AG: `nomo setup` on Windows (engine/src/setup/windows.rs + flow.rs `windows_flow`, NOM-331), the usage-only
// 2.5.8 release: one plain line per agent, Nomo and Nomo Desktop copied from beside the running engine into the
// install folder (each checked there against the hashes the npx bootstrap passes in NOMO_AI_SHA256), then
// pairing; `usage off|on` is the usage switch; `uninstall` takes it out again. Windows only. The profile folder has a space and Korean letters, as a real one
// can (C:\Users\김 철수), and so does the folder the engine runs from (the npx bootstrap's cache is in it).
//
// The sandbox sets NOMO_SKIP_WATCHDOG=1, so Nomo Desktop is never started here (no process escapes the case).
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { rustBinary, type Sandbox, spec } from "../../harness";
import { INSTALLER } from "./cli-kit";

const WINDOWS = { ...INSTALLER, platforms: ["win32" as const] };
const DESKTOP = "a stand-in Nomo Desktop (never started: NOMO_SKIP_WATCHDOG=1)";
const sha = (b: string | Buffer) => createHash("sha256").update(b).digest("hex");

/** A profile `<root>\김 철수` with Claude Code's and Antigravity's folders, and this build's engine copied into
 *  `%LOCALAPPDATA%\nomo-ai\<a folder with a space>\` with a stand-in Nomo Desktop beside it, as the bootstrap
 *  leaves them. */
function profile(sb: Sandbox, opts: { companion?: boolean; cache?: string } = {}) {
  const home = join(sb.root, "김 철수");
  const local = join(home, "AppData", "Local");
  const cache = join(local, "nomo-ai", opts.cache ?? "cache 캐시");
  mkdirSync(cache, { recursive: true });
  mkdirSync(join(home, ".claude"), { recursive: true });
  mkdirSync(join(home, ".gemini", "config"), { recursive: true });
  const engine = join(cache, "nomo-windows-x86_64.exe");
  copyFileSync(rustBinary(), engine);
  if (opts.companion !== false) writeFileSync(join(cache, "nomo-desktop-windows-x86_64.exe"), DESKTOP);
  const env = { USERPROFILE: home, LOCALAPPDATA: local, NOMO_CC_DIR: join(home, ".config", "cc-status"), NO_COLOR: "1" };
  // NOM-328's install folder (desktop/install.rs): nomo.exe and nomo-desktop.exe in it.
  const installed = join(local, "Programs", "Nomo Desktop");
  return { home, local, cache, engine, env, installed };
}

spec("BS-AG-807", "installer on Windows: one plain line per detected agent, Nomo and Nomo Desktop copied into the install folder (a profile with a space and Korean letters), then `status` runs the installed engine", WINDOWS, async (sb) => {
  const p = profile(sb);
  const before = await sb.exec([p.engine, "setup", "status"], { env: p.env });
  expect([before.exitCode, before.stderr]).toEqual([1, "nomo-ai: Nomo is not installed on this computer yet — run `npx nomo-ai` first.\n"]);

  const r = await sb.exec([p.engine, "setup", "--yes"], { env: p.env });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Claude Code: not on Windows yet\n");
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

spec("BS-AG-808", "installer on Windows: --json gives one `unsupported` result per named agent and exits 0; --dry-run writes nothing; no Nomo Desktop beside the engine fails with exit 1", WINDOWS, async (sb) => {
  const p = profile(sb);
  const dry = await sb.exec([p.engine, "setup", "--yes", "--dry-run"], { env: p.env });
  expect(dry.exitCode).toBe(0);
  expect(dry.stdout).toContain("  would start Nomo Desktop\n");
  expect(existsSync(p.installed)).toBe(false);

  const json = await sb.exec([p.engine, "setup", "--json", "--claude", "--antigravity"], { env: p.env });
  expect(json.exitCode).toBe(0);
  expect(json.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l))).toEqual([
    { agent: "claude", ok: false, action: "unsupported", error: "not on Windows yet" },
    { agent: "antigravity", ok: false, action: "unsupported", error: "usage limits only (through agy); its sessions are not on Windows yet" },
    { agent: "nomo", ok: true, action: "installed" },
  ]);
  expect(existsSync(join(p.installed, "nomo.exe"))).toBe(true);

  const bare = profile(sb, { companion: false, cache: "bare 빈" });
  const missing = await sb.exec([bare.engine, "setup", "--yes"], { env: bare.env });
  expect(missing.exitCode).toBe(1);
  expect(missing.stderr).toContain("nomo-ai: Nomo — FAILED\n  Nomo Desktop (nomo-desktop-windows-x86_64.exe) is missing beside ");
});

spec("BS-AG-809", "installer on Windows: each copy is checked in the install folder against the bootstrap's NOMO_AI_SHA256; a second setup with a new Nomo Desktop replaces it; a swapped file is refused and the old pair kept; `uninstall --<agent>` removes nothing; a bare uninstall stops Nomo, removes its files and the install folder (a test run never touches the real sign-in entry), and a second one finds nothing to remove", WINDOWS, async (sb) => {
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

  const rows = (out: string) => out.split("\n").filter(Boolean).map((l) => JSON.parse(l));

  // Naming an agent never removes Nomo itself.
  const named = await sb.exec([p.engine, "setup", "uninstall", "--opencode", "--claude", "--json"], { env: p.env });
  expect(named.exitCode).toBe(0);
  expect(rows(named.stdout)).toEqual([
    { agent: "claude", ok: true, action: "manual", update: "claude plugin uninstall nomo-cc@nomo" },
    { agent: "opencode", ok: false, action: "unsupported", error: "not on Windows yet" },
  ]);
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
