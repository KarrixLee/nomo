// AG: Launcher: plugin/scripts/run.sh (runtime resolution). Replaced by "pick the binary and exec" in M11;
// until then these pin what the TypeScript line's launcher does.
//
// BS-AG-04…08 (runtime cache, negative cache, login-shell probe, its 5 s alarm) are not here: run.sh tries
// the fixed candidates /opt/homebrew/bin/node, /usr/local/bin/node, … BEFORE the cache and the probe, and
// a developer Mac has them, so those paths cannot be reached without an override seam (AG seams).
import { expect } from "bun:test";
import { realpathSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";
import { recorder, RUN_SH } from "./launch-kit";

spec("BS-AG-01", "run.sh execs node from PATH with the original argv, no extra flags, and passes its exit code on", async (sb) => {
  const node = recorder(sb, "rt", "node", "exit 7");
  const bundle = join(sb.root, "x", "bundle.mjs");
  const r = await sb.exec([RUN_SH, bundle, "a", "b"], { env: { PATH: node.dir }, cwd: sb.root });

  expect(r.exitCode).toBe(7);
  expect(node.calls()).toEqual([{ argv: [bundle, "a", "b"], cwd: realpathSync(sb.root) }]);
});

spec("BS-AG-02", "run.sh prefers bun over node and fences it with --config=/dev/null --env-file=/dev/null", async (sb) => {
  const bun = recorder(sb, "rt", "bun");
  const node = recorder(sb, "rt", "node");
  const bundle = join(sb.root, "x", "bundle.mjs");
  const r = await sb.exec([RUN_SH, bundle, "a"], { env: { PATH: bun.dir } });

  expect(r.exitCode).toBe(0);
  expect(bun.calls().map((c) => c.argv)).toEqual([["--config=/dev/null", "--env-file=/dev/null", bundle, "a"]]);
  expect(node.calls()).toEqual([]);
});

spec("BS-AG-03", "a project's bunfig.toml preload and .env never load, and the bundle keeps the user's cwd", async (sb) => {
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
