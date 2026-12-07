// AG: Devin installer: skills (plugin/scripts/devin-install.mjs) — the /nomo-* user skills, generated from
// the plugin's own skills, never over a skill of the user's.
import { expect } from "bun:test";
import { cpSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";
import type { Sandbox } from "../../harness";

function checkout(sb: Sandbox): { root: string; install: (...args: string[]) => Promise<{ exitCode: number | null; stdout: string }> } {
  const at = join(sb.root, "nomo/plugin");
  cpSync(join(PLUGIN, "scripts/devin-install.mjs"), join(at, "scripts/devin-install.mjs"));
  cpSync(join(PLUGIN, "devin-skills"), join(at, "devin-skills"), { recursive: true });
  sb.write(join(at, "scripts/run.sh"), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  for (const b of ["devin-status", "devin-approve"]) sb.write(join(at, `dist/${b}.mjs`), "", { mode: 0o644 });
  const root = realpathSync(at); // node reports the script's resolved path (TMPDIR /var is a symlink on macOS)
  return { root, install: (...args) => sb.exec([join(sb.binDir, "node"), join(root, "scripts/devin-install.mjs"), ...args]) };
}
const SKILLS = "~/.config/devin/skills";
const NAMES = ["approvals", "pair", "reset", "status", "unpair", "usage"];

spec("BS-AG-277", "install writes the five /nomo-* skills for this checkout, skips the user's own, and uninstall removes only Nomo's", async (sb) => {
  const { root, install } = checkout(sb);
  expect((await install()).exitCode).toBe(0);
  for (const n of NAMES) {
    const text = sb.file(`${SKILLS}/nomo-${n}/SKILL.md`).text;
    expect(text).toContain(`name: nomo-${n}\n`);
    expect(text).toContain(`for NOMOR in "${root}"; do`);
    for (const gone of ["plugins/cache", "/nomo:", "devin plugins install"]) expect([n, text.includes(gone)]).toEqual([n, false]);
    expect(text.endsWith("\n\n<!-- nomo-devin-install -->\n")).toBe(true);
  }
  expect(sb.file(`${SKILLS}/nomo-status/SKILL.md`).text).toContain("suggest `/nomo-pair`");
  await install("--uninstall");
  expect(sb.ls(SKILLS)).toEqual([]);

  // A same-named skill without Nomo's mark is the user's.
  sb.write(`${SKILLS}/nomo-reset/SKILL.md`, "mine\n", { mode: 0o644 });
  const r = await install();
  expect(r.stdout).toContain(`devin-install: skipped /nomo-reset: you already have your own skill with that name (${sb.path(`${SKILLS}/nomo-reset/SKILL.md`)}) — left as is\n`);
  expect(sb.file(`${SKILLS}/nomo-reset/SKILL.md`).text).toBe("mine\n");

  const u = await install("--uninstall");
  expect(u.stdout).toContain("devin-install: removed the /nomo-approvals /nomo-pair /nomo-status /nomo-unpair /nomo-usage skills\n");
  expect(sb.ls(SKILLS)).toEqual(["nomo-reset"]);
  expect(sb.file(`${SKILLS}/nomo-reset/SKILL.md`).text).toBe("mine\n");
});
