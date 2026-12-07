// Which helper processes (cc-watchdog) belong to a sandbox — the one place that decides it, used by
// `sb.helperProcesses()`, by close() (kill them all, fail the case if one survives) and by the suite's
// after-all check (preload.ts), which fails the run if any sandbox this process made left a helper behind.
//
// A helper is "a sandbox's" when it runs a plugin from this checkout or from a copy under the sandbox
// (TypeScript: "<runtime> … <plugin>/dist/cc-watchdog.mjs"; Rust: "<plugin>/bin/nomo-… cc-watchdog") AND its
// command line or working directory lies inside the sandbox (a hook's helper inherits the hook's cwd, the
// sandbox HOME). The developer's own helper, and other test runs' helpers, never match.

import { spawnSync } from "node:child_process";
import { readlinkSync, realpathSync } from "node:fs";
import { resolve } from "node:path";

const REPO = resolve(import.meta.dir, "../..");
const REPO_PATHS = [...new Set([REPO, realpathSync(REPO)])];

/** Every sandbox root this test process created, each with its real path (/tmp is /private/tmp on macOS). */
export const sandboxRoots = new Map<string, string[]>();
export function registerSandbox(root: string): void {
  // Windows: the native call also spells out an 8.3 short name (C:\Users\RUNNER~1 on CI) the way process paths read.
  sandboxRoots.set(root, [...new Set([root, realpathSync(root), ...(process.platform === "win32" ? [realpathSync.native(root)] : [])])]);
}

export interface HelperProcess { pid: number; args: string; cwd?: string }

/** Helper processes belonging to any of the sandboxes `roots` (registered root paths). */
export function helpersOf(roots: Iterable<string>): HelperProcess[] {
  const dirs = [...roots].flatMap((r) => sandboxRoots.get(r) ?? [r]);
  if (!dirs.length) return [];
  if (process.platform === "win32") return windowsHelpers(dirs);
  const under = (p: string | undefined, bases: string[]) => !!p && bases.some((b) => p === b || p.startsWith(`${b}/`));
  // pgrep first narrows the table to command lines that mention cc-watchdog (both engines' helpers do): a
  // full `ps -ax` takes ~50 ms on a busy Mac and runs twice per case. The filter below still decides, on
  // ps's view of each candidate. pgrep exits 1 for "none"; anything else falls back to the full table.
  const pg = spawnSync("/usr/bin/pgrep", ["-f", "cc-watchdog"], { encoding: "utf8" });
  if (pg.status === 1) return [];
  const pids = pg.status === 0 ? pg.stdout.split("\n").map((l) => l.trim()).filter((l) => /^\d+$/.test(l)) : [];
  const out = spawnSync("/bin/ps", pids.length ? ["-o", "pid=,args=", "-p", pids.join(",")] : ["-axo", "pid=,args="], { encoding: "utf8" }).stdout ?? "";
  return out.split("\n").map((l) => /^\s*(\d+)\s+(.*)$/.exec(l)).filter((m): m is RegExpExecArray => !!m)
    .map((m) => ({ pid: Number(m[1]), args: m[2]!.trim() }))
    .filter((p) => {
      const tokens = p.args.split(/\s+/);
      const plugin = (t: string) => under(t, REPO_PATHS) || under(t, dirs);
      return tokens.some((t) => plugin(t) && t.endsWith("/cc-watchdog.mjs")) || (plugin(tokens[0]!) && tokens.includes("cc-watchdog"));
    })
    .map((p) => ({ ...p, cwd: cwdOf(p.pid) }))
    .filter((p) => p.args.split(/\s+/).some((t) => under(t, dirs)) || under(p.cwd, dirs));
}

/** SIGKILL every helper of `roots`; returns the ones still alive shortly after (should be none). */
export async function killHelpersOf(roots: Iterable<string>): Promise<HelperProcess[]> {
  const list = [...roots];
  for (const h of helpersOf(list)) try { process.kill(h.pid, "SIGKILL"); } catch { /* gone */ }
  for (let i = 0; i < 20; i++) {
    const left = helpersOf(list);
    if (!left.length) return [];
    await Bun.sleep(25);
  }
  return helpersOf(list);
}

/** Windows (NOM-320): helpers whose executable lies in this checkout's plugin or a sandbox copy. No process's
 *  working folder can be read without native calls, so a helper is not tied to ONE sandbox the way the POSIX
 *  filter ties it.
 *  ponytail: one suite run at a time on a Windows machine (CI runs it sequentially); tie by cwd if that changes. */
function windowsHelpers(dirs: string[]): HelperProcess[] {
  const bases = [...REPO_PATHS, ...dirs].map((b) => `${b.toLowerCase()}\\`);
  const query = `Get-CimInstance Win32_Process -Filter "CommandLine LIKE '%cc-watchdog%'" | ForEach-Object { "$($_.ProcessId)\`t$($_.ExecutablePath)\`t$($_.CommandLine)" }`;
  const out = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", query], { encoding: "utf8" }).stdout ?? "";
  return out.split(/\r?\n/).map((l) => l.split("\t")).filter((f) => f.length >= 3 && /^\d+$/.test(f[0]!))
    .filter(([, exe]) => bases.some((b) => exe!.toLowerCase().startsWith(b)))
    // The raw command line quotes its program (`"C:\…\nomo-….exe" cc-watchdog`); ps shows argv unquoted.
    .map(([pid, , ...args]) => ({ pid: Number(pid), args: args.join("\t").replace(/"/g, "") }));
}

/** A process's working directory as the kernel reports it, or undefined. */
function cwdOf(pid: number): string | undefined {
  if (process.platform === "linux") try { return readlinkSync(`/proc/${pid}/cwd`); } catch { return undefined; }
  const out = spawnSync("/usr/sbin/lsof", ["-a", "-p", String(pid), "-d", "cwd", "-Fn"], { encoding: "utf8" }).stdout ?? "";
  return out.split("\n").find((l) => l.startsWith("n"))?.slice(1);
}
