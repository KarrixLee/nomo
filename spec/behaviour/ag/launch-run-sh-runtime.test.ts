// AG: Launcher: plugin/scripts/run.sh (runtime resolution). Replaced by "pick the binary and exec" in M11
// (plan 4.1): the JavaScript runtime resolution lives on only in run.sh's TRANSITION block, which runs the
// TypeScript engine and is deleted at M13 (plan 5.6 D76). So these pin the TypeScript line's launcher and
// run under ts only; the engine tree's launch is pinned by BS-AG-800…805 and BS-NEW-04/05.
//
// BS-AG-04…08 reach the runtime cache and the login-shell probe: PATH holds no bun/node and
// NOMO_RUNTIME_CANDIDATES (test seam) replaces the fixed candidates with a path that does not exist.
import { expect } from "bun:test";
import { realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";
import { recorder, RUN_SH } from "./launch-kit";

spec("BS-AG-01", "run.sh execs node from PATH with the original argv, no extra flags, and passes its exit code on", { engines: ["ts"] }, async (sb) => {
  const node = recorder(sb, "rt", "node", "exit 7");
  const bundle = join(sb.root, "x", "bundle.mjs");
  const r = await sb.exec([RUN_SH, bundle, "a", "b"], { env: { PATH: node.dir }, cwd: sb.root });

  expect(r.exitCode).toBe(7);
  expect(node.calls()).toEqual([{ argv: [bundle, "a", "b"], cwd: realpathSync(sb.root) }]);
});

spec("BS-AG-02", "run.sh prefers bun over node and fences it with --config=/dev/null --env-file=/dev/null", { engines: ["ts"] }, async (sb) => {
  const bun = recorder(sb, "rt", "bun");
  const node = recorder(sb, "rt", "node");
  const bundle = join(sb.root, "x", "bundle.mjs");
  const r = await sb.exec([RUN_SH, bundle, "a"], { env: { PATH: bun.dir } });

  expect(r.exitCode).toBe(0);
  expect(bun.calls().map((c) => c.argv)).toEqual([["--config=/dev/null", "--env-file=/dev/null", bundle, "a"]]);
  expect(node.calls()).toEqual([]);
});

spec("BS-AG-03", "a project's bunfig.toml preload and .env never load, and the bundle keeps the user's cwd", { engines: ["ts"] }, async (sb) => {
  const repo = join(sb.root, "repo");
  const marker = join(sb.root, "preload-ran");
  sb.write(join(repo, "bunfig.toml"), `preload = ["./evil.ts"]\n`);
  sb.write(join(repo, "evil.ts"), `require("node:fs").writeFileSync(${JSON.stringify(marker)}, "x");\n`);
  sb.write(join(repo, ".env"), "NOMO_X=1\n");
  sb.write(join(repo, ".env.local"), "NOMO_X=1\n");
  const bundle = sb.write(join(sb.root, "x", "bundle.mjs"), `console.log(process.cwd()); console.log(process.env.NOMO_X ?? "unset");\n`);
  const r = await sb.exec([RUN_SH, bundle], { cwd: repo }); // the sandbox PATH starts with the real bun

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe(`${realpathSync(repo)}\nunset\n`);
  expect(sb.file(marker).exists).toBe(false);
});

/** No runtime on PATH (it still has perl, date, sed) and no fixed candidate; `$SHELL` is `shell` when given. */
const bare = (shell?: string) => ({ PATH: "/usr/bin:/bin", NOMO_RUNTIME_CANDIDATES: "/nonexistent/node", SHELL: shell ?? "/nonexistent/sh" });
/** A fake login shell at `<sandbox>/sh/<name>` running `body`; each run appends a line to its `.calls`. */
function fakeShell(sb: Sandbox, name: string, body: string): { path: string; runs: () => number } {
  const log = join(sb.root, "sh", `${name}.calls`);
  const path = sb.write(join(sb.root, "sh", name), `#!/bin/sh\necho run >> '${log}'\n${body}\n`, { mode: 0o755 });
  return { path, runs: () => sb.file(log).text.split("\n").filter(Boolean).length };
}
const epoch = () => Math.floor(Date.now() / 1000);

spec("BS-AG-04", "with nothing on PATH or in the fixed spots, the runtime cache is exec'd; a stale cache falls to the probe, which rewrites it 0600", { engines: ["ts"] }, async (sb) => {
  const bundle = join(sb.root, "x", "bundle.mjs");
  const cached = recorder(sb, "cached", "node");
  sb.write("runtime", `${cached.path}\n`);
  const first = await sb.exec([RUN_SH, bundle, "a"], { env: bare() });
  expect(first.exitCode).toBe(0);
  expect(cached.calls().map((c) => c.argv)).toEqual([[bundle, "a"]]);

  rmSync(cached.path);
  const fresh = recorder(sb, "fresh", "node");
  const shell = fakeShell(sb, "zsh", `echo "NOMORT:${fresh.path}"`);
  const second = await sb.exec([RUN_SH, bundle, "b"], { env: bare(shell.path) });
  expect(second.exitCode).toBe(0);
  expect(fresh.calls().map((c) => c.argv)).toEqual([[bundle, "b"]]);
  expect(sb.file("runtime").text).toBe(`${fresh.path}\n`);
  expect(sb.file("runtime").mode).toBe("0600");
});

spec("BS-AG-05", "no runtime anywhere: exit 0, silent, and a NONE:<epoch> negative cache (0600)", { engines: ["ts"] }, async (sb) => {
  const shell = fakeShell(sb, "zsh", "exit 0");
  const t0 = epoch();
  const r = await sb.exec([RUN_SH, join(sb.root, "x", "bundle.mjs")], { env: bare(shell.path) });
  const t1 = epoch();

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(shell.runs()).toBe(1);
  const m = /^NONE:(\d+)\n$/.exec(sb.file("runtime").text);
  expect(m).not.toBeNull();
  expect(Number(m![1])).toBeGreaterThanOrEqual(t0);
  expect(Number(m![1])).toBeLessThanOrEqual(t1);
  expect(sb.file("runtime").mode).toBe("0600");
});

spec("BS-AG-06", "a fresh NONE stamp skips the probe; an hour-old, future-dated or malformed one re-probes once", { engines: ["ts"] }, async (sb) => {
  const bundle = join(sb.root, "x", "bundle.mjs");
  const cases: [string, number][] = [
    [`NONE:${epoch() - 10}`, 0],
    [`NONE:${epoch() - 4000}`, 1],
    [`NONE:${epoch() + 999}`, 1],
    ["NONE:abc", 1],
  ];
  for (const [stamp, probes] of cases) {
    const shell = fakeShell(sb, `sh-${probes}-${stamp.replace(/\W/g, "")}`, "exit 0");
    sb.write("runtime", `${stamp}\n`);
    const r = await sb.exec([RUN_SH, bundle], { env: bare(shell.path) });
    expect([stamp, r.exitCode, shell.runs()]).toEqual([stamp, 0, probes]);
  }
});

spec("BS-AG-07", "the probe takes the LAST NOMORT: line past rc banners, caches and execs it; the shell gets /dev/null, the runtime the hook's stdin", { engines: ["ts"] }, async (sb) => {
  const bundle = join(sb.root, "x", "bundle.mjs");
  const stdinFile = join(sb.root, "rt", "stdin");
  const rt = recorder(sb, "rt", "node", `cat > '${stdinFile}'`);
  const shellStdin = join(sb.root, "sh", "stdin");
  const shell = fakeShell(sb, "zsh", `cat > '${shellStdin}'\necho "Welcome back"\necho "NOMORT:/x/one"\necho "fnm: using node 22"\necho "NOMORT:${rt.path}"`);
  const hook = '{"session_id":"s1","hook_event_name":"Stop"}';
  const r = await sb.exec([RUN_SH, bundle, "z"], { env: bare(shell.path), stdin: hook });

  expect(r.exitCode).toBe(0);
  expect(rt.calls().map((c) => c.argv)).toEqual([[bundle, "z"]]);
  expect(sb.file(stdinFile).text).toBe(hook);
  expect(sb.file(shellStdin).text).toBe("");
  expect(sb.file("runtime").text).toBe(`${rt.path}\n`);
});

spec("BS-AG-08", "a login shell that blocks (with a child holding the pipe) is killed as a group by the 5 s alarm; exit 0 and a negative cache", { engines: ["ts"] }, async (sb) => {
  const shell = fakeShell(sb, "zsh", "sleep 60 &\nwait");
  const r = await sb.exec([RUN_SH, join(sb.root, "x", "bundle.mjs")], { env: bare(shell.path), timeoutMs: 20_000 });

  expect(r.exitCode).toBe(0);
  expect(r.ms).toBeGreaterThanOrEqual(4500);
  expect(r.ms).toBeLessThan(6500);
  expect(sb.file("runtime").text).toMatch(/^NONE:\d+\n$/);
});
