// AG: Skill command template — the installed SKILL.md files carry the exact shell lines Nomo's
// approval hook later recognises byte for byte (BS-AG-198).
import { expect } from "bun:test";
import { mkdirSync, readFileSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, setupArgv, spec } from "../../harness";

/** key → [dist script, args] (AG-260). */
const COMMANDS: Record<string, [string, string]> = {
  "status": ["status-cmd.mjs", "antigravity --plain"],
  "status-verbose": ["status-cmd.mjs", "antigravity"],
  "approvals-status": ["cc-permission.mjs", "status"],
  "approvals-on": ["cc-permission.mjs", "on"],
  "approvals-off": ["cc-permission.mjs", "off"],
  "usage-status": ["usage.mjs", "status"],
  "usage-on": ["usage.mjs", "on"],
  "usage-off": ["usage.mjs", "off"],
  "reset": ["reset.mjs", ""],
  "unpair": ["unpair.mjs", ""],
  "pair": ["pair.mjs", ""],
  "pair-code": ["pair.mjs", "--show-code"],
  "pair-wait": ["pair.mjs", "wait --timeout 60"],
};
const KEYS: Record<string, string[]> = {
  "nomo-approvals": ["approvals-on", "approvals-off", "approvals-status"],
  "nomo-pair": ["pair", "pair-code", "pair-wait"],
  "nomo-reset": ["reset"],
  "nomo-status": ["status", "status-verbose"],
  "nomo-unpair": ["unpair"],
  "nomo-usage": ["usage-on", "usage-off", "usage-status"],
};

spec("BS-AG-227", "each installed SKILL.md has its keys expanded to the exact run.sh line and no template left", { paired: false }, async (sb) => {
  mkdirSync(sb.path("~/.gemini/config"), { recursive: true });
  const R = realpathSync(sb.pluginCopy());
  expect((await sb.exec(setupArgv(R, "antigravity-install"))).exitCode).toBe(0);

  const line = (key: string) => { const [script, args] = COMMANDS[key]!; return `'${R}/scripts/run.sh' '${R}/dist/${script}'${args ? ` ${args}` : ""}`; };
  for (const [skill, keys] of Object.entries(KEYS)) {
    const template = readFileSync(join(PLUGIN, "antigravity-plugin/skills", skill, "SKILL.md"), "utf8");
    const used = [...template.matchAll(/\{\{nomo-command ([a-z-]+)\}\}/g)].map((m) => m[1]).sort();
    expect([skill, used]).toEqual([skill, [...keys].sort()]);
    const installed = sb.file(`~/.gemini/config/plugins/nomo/skills/${skill}/SKILL.md`).text;
    expect(installed).toBe(template.replace(/\{\{nomo-command ([a-z-]+)\}\}/g, (_, k: string) => line(k)));
    expect(installed).not.toContain("{{nomo-command");
  }
});
