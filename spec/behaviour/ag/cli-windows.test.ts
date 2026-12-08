// AG: `nomo setup` on Windows (engine/src/setup/windows.rs + flow.rs `install_windows`, NOM-331), the usage-only
// 2.5.8 release: one plain line per agent, Nomo and Nomo Desktop copied from beside the running engine into the
// install folder, then pairing. Windows only. The profile folder has a space and Korean letters, as a real one
// can (C:\Users\김 철수), and so does the folder the engine runs from (the npx bootstrap's cache is in it).
//
// The sandbox sets NOMO_SKIP_WATCHDOG=1, so Nomo Desktop is never started here (no process escapes the case).
import { expect } from "bun:test";
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { rustBinary, type Sandbox, spec } from "../../harness";
import { INSTALLER } from "./cli-kit";

const WINDOWS = { ...INSTALLER, platforms: ["win32" as const] };
const DESKTOP = "a stand-in Nomo Desktop (never started: NOMO_SKIP_WATCHDOG=1)";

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
  // TODO(NOM-328): the install folder and engine name come from NOM-328's install function.
  const installed = join(local, "Programs", "Nomo Desktop");
  return { home, local, engine, env, installed };
}

spec("BS-AG-807", "installer on Windows: one plain line per detected agent, Nomo and Nomo Desktop copied into the install folder (a profile with a space and Korean letters), then `status` runs the installed engine", WINDOWS, async (sb) => {
  const p = profile(sb);
  const before = await sb.exec([p.engine, "setup", "status"], { env: p.env });
  expect([before.exitCode, before.stderr]).toEqual([1, "nomo-ai: Nomo is not installed on this computer yet — run `bunx nomo-ai` first.\n"]);

  const r = await sb.exec([p.engine, "setup", "--yes"], { env: p.env });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Claude Code: not on Windows yet\n");
  expect(r.stdout).toContain("Antigravity: usage limits only (through agy); its sessions are not on Windows yet\n");
  expect(r.stdout).toContain("not starting Nomo Desktop (NOMO_SKIP_WATCHDOG=1)\n");
  expect(r.stdout).toContain("  ok\n");
  expect(r.stdout).toContain("Pair your phone: run `bunx nomo-ai pair` from any folder");
  expect(readFileSync(join(p.installed, "nomo.exe")).equals(readFileSync(p.engine))).toBe(true);
  expect(readFileSync(join(p.installed, "nomo-desktop.exe"), "utf8")).toBe(DESKTOP);

  const after = await sb.exec([p.engine, "setup", "status"], { env: p.env });
  expect(after.exitCode).toBe(0);
  expect(after.stdout).toContain("NOT PAIRED");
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
  ]);
  expect(json.stderr).not.toContain("Pair your phone");
  expect(existsSync(join(p.installed, "nomo.exe"))).toBe(true);

  const bare = profile(sb, { companion: false, cache: "bare 빈" });
  const missing = await sb.exec([bare.engine, "setup", "--yes"], { env: bare.env });
  expect(missing.exitCode).toBe(1);
  expect(missing.stderr).toContain("nomo-ai: Nomo — FAILED\n  Nomo Desktop (nomo-desktop-windows-x86_64.exe) is missing beside ");
});
