// AG: Cursor, Antigravity and Devin legs (bin/nomo-ai.mjs). Engine-independent: the installer stays JS.
// The Devin native-plugin leg is BS-AG-63.
import { expect } from "bun:test";
import { realpathSync } from "node:fs";
import { spec } from "../../harness";
import { INSTALLER, installer, NODE } from "./cli-kit";

spec("BS-AG-82", "installer (engine-independent): each checkout leg pulls ~/.nomo and runs its own installer on the installer's runtime; a failing one is FAILED with the command to retry", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const log = `${sb.root}/legs.log`;
  const leg = (name: string, exit = 0) => sb.write(`~/.nomo/plugin/scripts/${name}-install.mjs`,
    `(await import("node:fs")).appendFileSync(${JSON.stringify(log)}, JSON.stringify({ name: ${JSON.stringify(name)}, argv: process.argv.slice(2), execPath: process.execPath }) + "\\n");\nprocess.exit(${exit});\n`);
  for (const name of ["cursor", "antigravity", "devin"]) leg(name);
  for (const dir of ["~/.cursor/.keep", "~/.gemini/config/.keep", "~/.config/devin/.keep"]) sb.write(dir, "");
  sb.write("~/.nomo/.git/HEAD", "ref: refs/heads/main\n");
  sb.fakeBin("git", `case "$3" in remote) echo https://github.com/KarrixLee/nomo.git ;; symbolic-ref) echo main ;; esac`);
  const r = await cli.run(["--cursor", "--antigravity", "--devin", "-y", "--no-global"]);

  expect(r.exitCode).toBe(0);
  const node = realpathSync(NODE);
  expect(sb.file(log).text.trim().split("\n").map((l) => JSON.parse(l))).toEqual(
    ["cursor", "antigravity", "devin"].map((name) => ({ name, argv: [], execPath: node })),
  );
  expect(sb.fakeCalls("git").filter((a) => a.includes("pull"))).toHaveLength(3);
  for (const step of ["Restart Cursor (and any open cursor-agent) so it re-reads hooks.json.", "Restart Antigravity (and any open agy).", "Restart devin (and Devin Desktop)."]) {
    expect(r.stdout).toContain(step);
  }

  leg("antigravity", 1);
  const failed = await cli.run(["--antigravity", "-y", "--no-global"]);
  expect(failed.exitCode).toBe(1);
  expect(failed.stdout).toContain("Antigravity\n");
  expect(failed.stdout).toContain("  FAILED\n");
  const script = `${sb.home}/.nomo/plugin/scripts/antigravity-install.mjs`;
  expect(failed.stderr).toContain(`nomo-ai: Antigravity — FAILED\n`);
  expect(failed.stderr).toMatch(new RegExp(`\\n      \\S+node ${script.replace(/[.]/g, "\\.")}\\n`));
});
