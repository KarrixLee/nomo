// AG: Cursor, Antigravity and Devin legs (`nomo setup`): each runs as `<checkout engine> setup <agent>-install`.
// The Devin native-plugin leg is BS-AG-63.
import { expect } from "bun:test";
import { spec } from "../../harness";
import { INSTALLER, installer, legLine, pluginCopy } from "./cli-kit";

spec("BS-AG-82", "installer: each checkout leg pulls ~/.nomo and runs its own installer with the checkout's engine; a failing one is FAILED with the command to retry", INSTALLER, async (sb) => {
  const cli = installer(sb);
  pluginCopy(sb.path("~/.nomo/plugin"));
  for (const dir of ["~/.cursor/.keep", "~/.gemini/config/.keep", "~/.config/devin/.keep"]) sb.write(dir, "");
  sb.write("~/.nomo/.git/HEAD", "ref: refs/heads/main\n");
  sb.fakeBin("git", `case "$3" in remote) echo https://github.com/KarrixLee/nomo.git ;; symbolic-ref) echo main ;; esac`);
  const r = await cli.run(["--cursor", "--antigravity", "--devin", "-y", "--no-global"]);

  expect(r.exitCode).toBe(0);
  const ran = r.stdout.split("\n").filter((l) => l.startsWith("  $ ") && l.includes(" setup "));
  expect(ran).toEqual(["cursor", "antigravity", "devin"].map((name) => `  $ ${legLine(sb, `${name}-install`)}`));
  expect(sb.file("~/.cursor/hooks.json").text).toContain("cursor-status");
  expect(sb.file("~/.gemini/config/hooks.json").text).toContain("antigravity");
  expect(sb.file("~/.config/devin/config.json").text).toContain("devin-status");
  expect(sb.fakeCalls("git").filter((a) => a.includes("pull"))).toHaveLength(3);
  for (const step of ["Restart Cursor (and any open cursor-agent) so it re-reads hooks.json.", "Restart Antigravity (and any open agy).", "Restart devin (and Devin Desktop)."]) {
    expect(r.stdout).toContain(step);
  }

  sb.write("~/.gemini/config/hooks.json", "{ not json"); // the leg refuses to merge into it: exit 1
  const failed = await cli.run(["--antigravity", "-y", "--no-global"]);
  expect(failed.exitCode).toBe(1);
  expect(failed.stdout).toContain("Antigravity\n");
  expect(failed.stdout).toContain("  FAILED\n");
  expect(failed.stderr).toContain(`nomo-ai: Antigravity — FAILED\n`);
  expect(failed.stderr).toContain(`\n      ${legLine(sb, "antigravity-install")}\n`);
});
