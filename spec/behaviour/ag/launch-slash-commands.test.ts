// AG: Slash commands and skills (Claude / Codex). The command lines in plugin/commands/*.md and
// plugin/codex-skills/*/SKILL.md, run as the agent runs them; engine-independent shell.
import { expect } from "bun:test";
import { readdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";
import { ran, SHIM_REV, shell, standinRoot } from "./launch-kit";

const LOUD = `echo "Nomo could not find its installed files - reinstall the nomo plugin."; exit 1`;

/** [file, command line] for every runnable block, in file order. */
function commandLines(): [string, string][] {
  const files = [
    ...readdirSync(join(PLUGIN, "commands")).sort().map((f) => `commands/${f}`),
    ...readdirSync(join(PLUGIN, "codex-skills")).sort().map((d) => `codex-skills/${d}/SKILL.md`),
  ];
  return files.flatMap((f) => readFileSync(join(PLUGIN, f), "utf8").split("\n").filter((l) => l.startsWith("NOMOR=")).map((l) => [f, l] as [string, string]));
}

spec("BS-AG-33", "every command and skill block reaches the right entry and argv through the shim, and fails loudly without one", async (sb) => {
  const gone = join(sb.root, "deleted", "nomo", "2.5.2");
  const live = standinRoot(sb, "~/.claude/plugins/cache/nomo/nomo-cc/2.5.4", ["cc-permission", "codex-permission", "status-cmd", "pair", "reset", "unpair", "usage"]);
  sb.write("hook-shim.stamp", `${SHIM_REV} ${live}\n`);
  const lines = commandLines();
  const concrete = (line: string) => line.replaceAll("<on|off|status>", "off").replaceAll("<ROOT>", gone);

  const got: [string, string, string[]][] = [];
  for (const [file, line] of lines) {
    expect([file, line.endsWith(LOUD)]).toEqual([file, true]);
    const before = ran(sb).length;
    const r = await shell(sb, concrete(line), { env: { CLAUDE_PLUGIN_ROOT: gone } });
    expect([file, r.exitCode]).toEqual([file, 0]);
    const runs = ran(sb).slice(before);
    expect(runs).toHaveLength(1);
    got.push([file, runs[0]!.bundle.split("/").pop()!.replace(/\.mjs$/, ""), runs[0]!.args]);
  }
  expect(got).toEqual([
    ["commands/approvals.md", "cc-permission", ["off"]],
    ["commands/pair.md", "pair", []],
    ["commands/pair.md", "pair", ["--show-code"]],
    ["commands/pair.md", "pair", ["wait"]],
    ["commands/reset.md", "reset", []],
    ["commands/status.md", "status-cmd", ["claude"]],
    ["commands/unpair.md", "unpair", []],
    ["commands/usage.md", "usage", ["off"]],
    ["codex-skills/nomo-approvals/SKILL.md", "codex-permission", ["off"]],
    ["codex-skills/nomo-pair/SKILL.md", "pair", []],
    ["codex-skills/nomo-pair/SKILL.md", "pair", ["--show-code"]],
    ["codex-skills/nomo-pair/SKILL.md", "pair", ["wait", "--timeout", "60"]],
    ["codex-skills/nomo-pair/SKILL.md", "pair", ["wire-notify", gone]],
    ["codex-skills/nomo-reset/SKILL.md", "reset", []],
    ["codex-skills/nomo-status/SKILL.md", "status-cmd", ["codex"]],
    ["codex-skills/nomo-unpair/SKILL.md", "unpair", []],
    ["codex-skills/nomo-usage/SKILL.md", "usage", ["off"]],
  ]);

  rmSync(sb.path("hook-shim.sh"));
  for (const [file, line] of lines) {
    const r = await shell(sb, concrete(line), { env: { CLAUDE_PLUGIN_ROOT: gone } });
    expect([file, r.exitCode, r.stdout]).toEqual([file, 1, "Nomo could not find its installed files - reinstall the nomo plugin.\n"]);
  }
  expect(ran(sb)).toHaveLength(lines.length);
});

spec("BS-AG-34", "pair wire-notify points Codex's notify at the version-stable shim, keeps the original command, and is idempotent", { installShim: false }, async (sb) => {
  const toml = join(sb.codexHome, "config.toml");
  sb.write(toml, `model = "o3"\nnotify = ["prev","x"]\n\n[tui]\ntheme = "dark"\n`);
  // run.sh's own shim upkeep writes under NOMO_CC_DIR; only wire-notify writes $HOME/.config/cc-status.
  const env = { NOMO_CC_DIR: join(sb.root, "cc") };
  const first = await sb.run("pair", { args: ["wire-notify", PLUGIN], env });

  expect(first.exitCode).toBe(0);
  expect(first.stdout).toBe("Codex notify backstop wired (your original notify command is preserved and still runs).\n");
  const shim = sb.file("~/.config/cc-status/hook-shim.sh");
  expect(shim.mode).toBe("0700");
  expect(shim.text).toBe(readFileSync(join(PLUGIN, "scripts", "hook-shim.sh"), "utf8"));
  const wired = `notify = ${JSON.stringify([shim.path, "codex-notify", "--", "prev", "x"])}`;
  expect(sb.file(toml).text).toBe(`model = "o3"\n${wired}\n\n[tui]\ntheme = "dark"\n`);
  expect(sb.file(`${toml}.bak-nomo`).text).toBe(`model = "o3"\nnotify = ["prev","x"]\n\n[tui]\ntheme = "dark"\n`);

  const NEWER = "#!/bin/sh\n# a newer shim\nexit 0\n";
  sb.write(shim.path, NEWER, { mode: 0o700 });
  const again = await sb.run("pair", { args: ["wire-notify", PLUGIN], env });
  expect([again.exitCode, again.stdout]).toEqual([0, "Codex notify backstop already wired — no change.\n"]);
  expect(sb.file(toml).text).toContain(wired);
  expect(sb.file(shim.path).text).toBe(NEWER); // an existing shim is never overwritten
});
