// AG: Detection and installed state (preflight) in `nomo setup` (engine/src/setup/agents.rs).
import { expect } from "bun:test";
import { realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";
import { fakeEngine, INSTALLER, installer } from "./cli-kit";

const DECOY = `[marketplaces.openai-bundled]\nsource_type = "git"\nsource = "/x"\n\n`;
/** Nomo installed for Codex from marketplace `acme-mp`, whose config.toml section says `sourceType`. */
function codexInstalled(sb: Sandbox, section: string | undefined, sourceType = "git"): void {
  sb.write("~/.codex/plugins/cache/acme-mp/nomo/2.5.4/.keep", "");
  if (section) sb.write("~/.codex/config.toml", `${DECOY}${section}\nlast_updated = "2026-08-17T12:55:41Z"\nsource_type = "${sourceType}"\nsource = "/somewhere"\n`);
}

spec("BS-AG-60", "installer: Codex already installed from a git marketplace gets the upgrade line for THAT marketplace and is never re-added", INSTALLER, async (sb) => {
  const cli = installer(sb);
  codexInstalled(sb, "[marketplaces.acme-mp]");
  sb.fakeBin("codex");
  const plan = await cli.run(["--dry-run", "--codex"]);
  expect(plan.stdout).toContain("already installed — update it yourself with:\n");
  expect(plan.stdout).toContain("codex plugin marketplace upgrade acme-mp");
  expect(plan.stdout).not.toContain("codex plugin marketplace add");

  const real = await cli.run(["--codex", "--no-global"]);
  expect(real.exitCode).toBe(0);
  expect(real.stdout).toContain("    codex plugin marketplace upgrade acme-mp\n");
  expect(sb.fakeCalls("codex")).toEqual([]);
});

spec("BS-AG-61", "installer: Cursor counts as installed when its hooks.json (CURSOR_CONFIG_DIR honoured) runs cursor-status.mjs", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const dir = join(sb.root, "cursor");
  sb.write(join(dir, "hooks.json"), { version: 1, hooks: { stop: [{ command: "/x/.nomo/plugin/scripts/run.sh /x/.nomo/plugin/dist/cursor-status.mjs" }] } });
  const r = await cli.run(["--dry-run", "--cursor"], { env: { CURSOR_CONFIG_DIR: dir } });

  expect(r.stdout).toContain(`already installed — updates ${sb.home}/.nomo, then refreshes hooks.json and the /nomo-* skills\n`);

  // Today's line (installer_lines.rs: the engine first, run.sh behind it) counts too.
  const root = "/somewhere/plugin";
  const today = `if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ` +
    `[ -x '${root}/bin/'"$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok"'${root}/bin/'"$NOMOB" -nt '${root}/bin/'"$NOMOB" ] && exec '${root}/bin/'"$NOMOB" cursor-status; '${root}/scripts/run.sh' '${root}/dist/cursor-status.mjs'`;
  sb.write(join(dir, "hooks.json"), { version: 1, hooks: { stop: [{ command: today }] } });
  const direct = await cli.run(["--dry-run", "--cursor"], { env: { CURSOR_CONFIG_DIR: dir } });
  expect(direct.stdout).toContain("         already installed — updates ");
});

spec("BS-AG-62", "installer: Antigravity counts as installed when ~/.gemini/config/hooks.json runs antigravity-hook.sh", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.gemini/config/hooks.json", { nomo: { PreInvocation: [{ command: "/x/antigravity-hook.sh" }] } });
  const r = await cli.run(["--dry-run", "--antigravity"]);

  expect(r.stdout).toContain(`already installed — updates ${sb.home}/.nomo, then refreshes hooks.json\n`);
});

spec("BS-AG-63", "installer: Devin installed as a native plugin needs nothing here; installed by the installer it refreshes config.json", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.local/share/devin/cli/plugins/lock.json", { resolved: [{ name: "nomo" }] });
  const plan = await cli.run(["--dry-run", "--devin"]);
  expect(plan.stdout).toContain("already installed as a Devin plugin (devin plugins) — nothing to install here\n");
  expect(plan.stdout).not.toContain("devin-install.mjs");

  const real = await cli.run(["--devin", "-y", "--no-global"]);
  expect(real.exitCode).toBe(0);
  expect(sb.file("~/.nomo").exists).toBe(false);
  expect(real.stdout).toContain("/nomo:pair in devin");
  expect(real.stdout).not.toContain("/nomo-pair");
  expect(sb.fakeCalls("git")).toEqual([]);

  sb.write("~/.local/share/devin/cli/plugins/lock.json", { resolved: [{ name: "someone-else" }] });
  sb.write("~/.config/devin/config.json", { hooks: { Stop: [{ command: "node /x/.nomo/plugin/dist/devin-status.mjs" }] } });
  const viaConfig = await cli.run(["--dry-run", "--devin"]);
  expect(viaConfig.stdout).toContain(`already installed — updates ${sb.home}/.nomo, then refreshes config.json\n`);
});

spec("BS-AG-64", "installer: Claude Code already installed (in its own installed_plugins.json, under any marketplace name) shows the update command under that name, runs nothing, and the list says to run it; a cache folder an uninstall left behind is not installed", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  // What `claude plugin uninstall` leaves: the cache folder, marked orphaned. Not installed: the leg runs.
  sb.write("~/.claude/plugins/cache/anyname/nomo-cc/2.5.8/.orphaned_at", "1765000000000");
  const left = await cli.run(["--claude", "-y", "--no-global"]);
  expect(left.stdout).toContain("  $ claude plugin install nomo-cc@nomo -y\n");
  rmSync(join(sb.root, "fake-calls.log"), { force: true });

  sb.write("~/.claude/plugins/installed_plugins.json", { version: 2, plugins: { "nomo-cc@anyname": [{ scope: "user" }] } });
  const r = await cli.run(["--claude", "-y", "--no-global"]);

  expect(r.exitCode).toBe(0);
  // The command names the key Claude Code lists Nomo by (`claude plugin update` takes <plugin>@<marketplace>).
  expect(r.stdout).toContain("         already installed — update it yourself with:\n           claude plugin update nomo-cc@anyname\n"); // the plan
  expect(r.stdout).toContain("Claude Code\n  already installed — update it yourself with:\n    claude plugin update nomo-cc@anyname\n  ok\n"); // the leg
  expect(r.stdout).toContain("Run `claude plugin update nomo-cc@anyname`, then restart Claude Code.");
  expect(sb.fakeCalls("claude")).toEqual([]);
});

spec("BS-AG-65", "installer: Codex from a local marketplace (bare or quoted section) has nothing to run; no config.toml says only `already installed`", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("codex");
  const plan = async () => (await cli.run(["--dry-run", "--codex"])).stdout;

  codexInstalled(sb, "[marketplaces.acme-mp]", "local");
  const bare = await plan();
  expect(bare).toContain("already installed — Codex reads this one live from a local marketplace, so pulling that\n");
  expect(bare).toContain("checkout is the whole update and there is no Codex command to run\n");
  expect(bare).not.toContain("marketplace upgrade"); // the Codex command; the runtime-floor warning may say "upgrade Node.js" on an old node

  codexInstalled(sb, `[marketplaces."acme-mp"]`, "local");
  expect(await plan()).toBe(bare);

  sb.write("~/.codex/config.toml", ""); // unreadable-as-known: no section at all
  const unknown = await plan();
  expect(unknown).toContain("         already installed\n");
  expect(unknown).not.toContain("local marketplace");
  expect(unknown).not.toContain("marketplace upgrade");
});

spec("BS-AG-66", "installer: an installed OpenCode is checked read-only for updates in the plan, then updated with --global from $HOME", INSTALLER, async (sb) => {
  const cli = installer(sb);
  // The checkout's engine is the updater (`<engine> opencode-update`); only a git checkout is asked.
  const updater = (says: string) => fakeEngine(sb, sb.path("~/.nomo/plugin"), says);
  const { calls } = updater(`echo "behind: 2.5.3 → 2.5.4"`);
  sb.write("~/.nomo/.git/HEAD", "ref: refs/heads/main\n");
  // Installed = OpenCode loads it: Nomo's global stub, re-exporting the checkout's bundle (what the updater follows).
  sb.write("~/.config/opencode/plugins/nomo.js", `// nomo-opencode-install\nexport { default } from "${sb.home}/.nomo/plugin/dist/opencode.js";\n`);
  const home = realpathSync(sb.home);

  const plan = await cli.run(["--dry-run", "--opencode"], { cwd: sb.root });
  expect(plan.stdout).toContain(`  checking ${sb.home}/.nomo for updates…\n`);
  expect(plan.stdout).toContain("         behind: 2.5.3 → 2.5.4\n");
  expect(calls()).toEqual([{ argv: ["opencode-update", "--global", "--dry-run"], cwd: home }]);

  const real = await cli.run(["--opencode", "-y", "--no-global"], { cwd: sb.root });
  expect(real.exitCode).toBe(0);
  expect(calls().slice(1)).toEqual([{ argv: ["opencode-update", "--global", "--dry-run"], cwd: home }, { argv: ["opencode-update", "--global"], cwd: home }]);

  const before = calls().length;
  sb.fakeBin("claude");
  await cli.run(["--dry-run", "--claude"]); // named agents without --opencode: no network check
  expect(calls()).toHaveLength(before);

  sb.fakeBin("git", `case "$3" in remote) echo https://github.com/KarrixLee/nomo.git ;; symbolic-ref) echo main ;; esac`);
  const pinned = await cli.run(["--dry-run", "--opencode", "--ref", "v1"]);
  expect(calls()).toHaveLength(before); // --ref takes the checkout path, not the updater
  expect(pinned.stdout).toContain(`git clone --depth 1 --branch v1 https://github.com/KarrixLee/nomo.git ${sb.home}/.nomo\n`);

  updater("");
  const silent = await cli.run(["--dry-run", "--opencode"]);
  expect(silent.stdout).toContain(`         could not check ${sb.home}/.nomo for updates\n`);
});
