// AG: Short `nomo` command (bin/nomo-ai.mjs). Engine-independent: the installer stays JS. npm and bun are fakes;
// nothing is ever installed globally for real.
import { expect } from "bun:test";
import { rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";
import { fakeCopySh, INSTALLER, installer, NOMO_AI } from "./cli-kit";

const USABLE = "type nomo pair, nomo status or nomo reset from any folder.";
/** A global bin folder on PATH after the sandbox bin, and a fake `claude` whose install leaves a plugin copy. */
function machine(sb: Sandbox) {
  const cli = installer(sb);
  const gbin = join(sb.root, "gbin");
  sb.write(join(gbin, ".keep"), "");
  sb.fakeBin("claude", `case "$*" in *"plugin install"*) ${fakeCopySh(sb.path("~/.claude/plugins/cache/nomo/nomo-cc/2.5.0"))} ;; esac`);
  const env = { PATH: `${sb.binDir}:${gbin}:/usr/bin:/bin` };
  return { cli, gbin, env, run: (args: string[], extra: Record<string, string> = {}) => cli.run(args, { env: { ...env, ...extra } }) };
}

spec("BS-AG-98", "installer (engine-independent): another program called `nomo` on PATH is never run and never replaced", INSTALLER, async (sb) => {
  const m = machine(sb);
  const marker = join(sb.root, "foreign-ran");
  sb.write(join(m.gbin, "nomo"), `#!/bin/sh\ntouch '${marker}'\n`, { mode: 0o755 });
  sb.fakeBin("npm");
  const r = await m.run(["--claude"]);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Another program called `nomo` is already on your PATH — keep using `bunx nomo-ai`.\n");
  expect(sb.file(marker).exists).toBe(false);
  expect(sb.fakeCalls("npm")).toEqual([]);
});

spec("BS-AG-99", "installer (engine-independent): ours at this version already on PATH: nothing installed, and the list says `nomo pair`", INSTALLER, async (sb) => {
  const m = machine(sb);
  symlinkSync(NOMO_AI, join(m.gbin, "nomo"));
  sb.fakeBin("npm");
  const r = await m.run(["--claude"]);

  expect(sb.fakeCalls("npm")).toEqual([]);
  expect(r.stdout).toContain(`The short command is already installed: ${USABLE}\n`);
  expect(r.stdout).toContain("Pair your phone: run `nomo pair` from any folder");
  expect(sb.file("short-command").text).toBe("1\n");
});

spec("BS-AG-100", "installer (engine-independent): ours at another version is reinstalled; a `nomo` only in node_modules/.bin counts as missing", INSTALLER, async (sb) => {
  const m = machine(sb);
  const old = join(sb.root, "oldpkg");
  sb.write(join(old, "package.json"), { name: "nomo-ai", version: "0.0.1" });
  sb.write(join(old, "bin", "nomo-ai.mjs"), "#!/usr/bin/env node\n", { mode: 0o755 });
  symlinkSync(join(old, "bin", "nomo-ai.mjs"), join(m.gbin, "nomo"));
  sb.fakeBin("npm");
  const installs = () => sb.fakeCalls("npm").filter((a) => a[0] === "install");
  await m.run(["--claude"]);
  expect(installs()).toEqual([["install", "-g", "nomo-ai"]]);

  rmSync(join(m.gbin, "nomo"));
  const npx = join(sb.root, "x", "node_modules", ".bin");
  sb.write(join(npx, ".keep"), "");
  symlinkSync(NOMO_AI, join(npx, "nomo"));
  await m.run(["--claude"], { PATH: `${sb.binDir}:${npx}:/usr/bin:/bin` });
  expect(installs()).toEqual([["install", "-g", "nomo-ai"], ["install", "-g", "nomo-ai"]]);
});

spec("BS-AG-101", "installer (engine-independent): the short command is installed after the agent with npm, or bun when the run came from bun or npm is absent", INSTALLER, async (sb) => {
  const m = machine(sb);
  const link = `ln -sf '${NOMO_AI}' '${join(m.gbin, "nomo")}'`;
  sb.fakeBin("npm", `[ "$1" = install ] && ${link}; exit 0`);
  const cc = sb.path("~/cc");
  const r = await m.run(["--claude"], { NOMO_CC_DIR: cc });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("  $ npm install -g nomo-ai\n");
  expect(r.stdout).toContain(`Installed the short command: ${USABLE}\n`);
  expect(sb.fakeCalls("npm")).toEqual([["install", "-g", "nomo-ai"]]);
  expect(sb.file(join(cc, "short-command")).text).toBe("1\n");

  sb.fakeBin("bun", `[ "$1" = add ] && ${link}; exit 0`);
  rmSync(join(m.gbin, "nomo"));
  await m.run(["--claude"], { npm_config_user_agent: "bun/1.4.4 npm/? node/v24.3.0 darwin arm64" });
  expect(sb.fakeCalls("bun").filter((a) => a[0] === "add")).toEqual([["add", "-g", "nomo-ai"]]);

  rmSync(join(sb.binDir, "npm"));
  rmSync(join(m.gbin, "nomo"));
  await m.run(["--claude"]);
  expect(sb.fakeCalls("bun").filter((a) => a[0] === "add")).toHaveLength(2);
  expect(sb.fakeCalls("npm")).toHaveLength(1);
});

spec("BS-AG-102", "installer (engine-independent): --no-global installs and says nothing, records 0, and hints name the runner", INSTALLER, async (sb) => {
  const m = machine(sb);
  sb.fakeBin("npm");
  const r = await m.run(["--claude", "--no-global"]);

  expect(sb.fakeCalls("npm")).toEqual([]);
  expect(r.stdout).not.toContain("short");
  expect(sb.file("short-command").text).toBe("0\n");
  expect(r.stdout).toContain("Pair your phone: run `bunx nomo-ai pair` from any folder");
});

spec("BS-AG-103", "installer (engine-independent): a failed short-command install is one calm line; the package manager's noise is hidden and the exit stays 0", INSTALLER, async (sb) => {
  const m = machine(sb);
  sb.fakeBin("npm", `echo 'npm ERR! boom' >&2; echo 'npm ERR! boom'; exit 1`);
  const r = await m.run(["--claude"]);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Could not install the short nomo command — bunx nomo-ai pair works the same.\n");
  expect(r.stdout + r.stderr).not.toContain("npm ERR!");
  expect(sb.file("short-command").text).toBe("0\n");
});

spec("BS-AG-104", "installer (engine-independent): installed but its bin folder is not on PATH: the folder is named", INSTALLER, async (sb) => {
  const m = machine(sb);
  sb.fakeBin("npm", `[ "$1" = prefix ] && echo '${sb.home}/elsewhere'; exit 0`);
  const r = await m.run(["--claude"]);

  expect(r.stdout).toContain(`Installed, but ${sb.home}/elsewhere/bin is not on your PATH — add it, or keep using \`bunx nomo-ai\`.\n`);
  expect(sb.file("short-command").text).toBe("0\n");
});
