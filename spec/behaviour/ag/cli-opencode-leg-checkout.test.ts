// AG: OpenCode leg and the ~/.nomo checkout (`nomo setup`, engine/src/setup/checkout.rs). Every git here is a
// fake that answers like git would; the real one would reach github.com. A clone that must leave a working
// checkout copies this plugin folder and engine (pluginCopySh): the checkout's own engine runs its leg.
import { expect } from "bun:test";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";
import { ENGINE, INSTALLER, installer, legLine, pluginCopy, pluginCopySh } from "./cli-kit";

const OURS = "https://github.com/KarrixLee/nomo.git";
interface GitScript { origin?: string; branch?: string | null; describe?: string; pullExit?: number; cloneExit?: number; cloneMakes?: string }
/** A fake git: `-C <dir> <query>` answers from `s`; `clone` makes `<dest>/.git` (plus `cloneMakes`, shell
 *  run with $d = dest) unless it fails. */
function fakeGit(sb: Sandbox, s: GitScript = {}): void {
  sb.fakeBin("git", `case "$1" in
  clone) for d; do :; done; ${s.cloneExit ? `exit ${s.cloneExit}` : `mkdir -p "$d/.git"; ${s.cloneMakes ?? ":"}`} ;;
  -C) case "$3" in
    remote) echo '${s.origin ?? OURS}' ;;
    symbolic-ref) ${s.branch === null ? "exit 1" : `echo '${s.branch ?? "main"}'`} ;;
    describe) echo '${s.describe ?? "v0.0.0"}' ;;
    pull) exit ${s.pullExit ?? 0} ;;
  esac ;;
esac`);
}
const gitArgs = (sb: Sandbox) => sb.fakeCalls("git").map((a) => a.join(" "));
const OLDER_HINT = `The published Nomo on GitHub is older than this installer (${PLUGIN_VERSION}). Try again later, or\n  pin this version:\n      bunx nomo-ai --ref v${PLUGIN_VERSION}\n`;
const backups = (sb: Sandbox) => readdirSync(sb.home).filter((n) => n.startsWith(".nomo.git-backup-"));

spec("BS-AG-76", "installer: a fresh OpenCode install clones ~/.nomo and runs its engine's opencode-install with no args; a checkout without an engine fails", INSTALLER, async (sb) => {
  const cli = installer(sb);
  fakeGit(sb, { cloneMakes: pluginCopySh('"$d"') });
  const r = await cli.run(["--opencode", "-y", "--no-global"]);

  expect(r.exitCode).toBe(0);
  expect(gitArgs(sb)).toEqual([`clone --depth 1 ${OURS} ${sb.home}/.nomo`]);
  expect(r.stdout).toContain(`  $ ${legLine(sb, "opencode-install")}\n`);
  expect(sb.file("~/.config/opencode/plugins/nomo.js").text).toContain(`${sb.home}/.nomo/plugin/dist/opencode.js`);
  expect(r.stdout).toContain("Restart OpenCode (it loads Nomo only when it starts).");

  rmSync(`${sb.home}/.nomo`, { recursive: true });
  fakeGit(sb); // a checkout that does not ship the engine
  const bare = await cli.run(["--opencode", "-y", "--no-global"]);
  expect(bare.exitCode).toBe(1);
  // Never "delete ~/.nomo": a fresh clone of the default branch would be just as old.
  expect(bare.stderr).toContain(`  ${sb.home}/.nomo/plugin/bin/${ENGINE} is missing from the checkout\n  ${OLDER_HINT}`);
  expect(bare.stderr).not.toContain("Delete");
});

spec("BS-AG-77", "installer: an existing ~/.nomo is pulled only when its origin is exactly KarrixLee/nomo on github.com", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.nomo/.git/HEAD", "ref: refs/heads/main\n");
  fakeGit(sb, { origin: "https://github.com/KarrixLee/nomo-evil.git" });
  const evil = await cli.run(["--cursor", "-y", "--no-global"]);
  expect(evil.exitCode).toBe(1);
  expect(evil.stderr).toContain(`  ${sb.home}/.nomo is a git checkout of something else (origin: https://github.com/KarrixLee/nomo-evil.git)\n`);
  expect(gitArgs(sb).some((a) => a.includes("pull"))).toBe(false);

  for (const origin of ["git@github.com:karrixlee/NOMO.git/", "ssh://git@github.com/KarrixLee/nomo"]) {
    fakeGit(sb, { origin });
    await cli.run(["--cursor", "-y", "--no-global"]);
    expect([origin, gitArgs(sb).at(-1)]).toEqual([origin, `-C ${sb.home}/.nomo pull --ff-only`]);
  }
});

spec("BS-AG-78", "installer: a ~/.nomo that is not a git checkout, or no git at all, is refused", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.nomo/notes.txt", "mine");
  const plain = await cli.run(["--opencode", "-y", "--no-global"]);
  expect(plain.exitCode).toBe(1);
  expect(plain.stderr).toContain(`  ${sb.home}/.nomo exists but is not a git checkout\n`);
  expect(sb.file("~/.nomo/notes.txt").text).toBe("mine");

  rmSync(`${sb.binDir}/git`);
  const noGit = await cli.run(["--opencode", "-y", "--no-global"], { env: { PATH: sb.binDir } });
  expect(noGit.exitCode).toBe(1);
  expect(noGit.stderr).toContain("  Git isn't installed on this computer, and setting up OpenCode needs it\n");
});

spec("BS-AG-79", "installer: an existing checkout on a branch is fast-forwarded before the leg's installer runs; a failed pull stops it", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.nomo/.git/HEAD", "ref: refs/heads/main\n");
  pluginCopy(sb.path("~/.nomo/plugin"));
  sb.write("~/.cursor/.keep", "");
  fakeGit(sb, { branch: "main" });
  const r = await cli.run(["--cursor", "-y", "--no-global"]);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain(`  ${sb.home}/.nomo already exists (main) — updating\n  $ git -C ${sb.home}/.nomo pull --ff-only\n  $ ${legLine(sb, "cursor-install")}\n`);
  expect(gitArgs(sb)).toContain(`-C ${sb.home}/.nomo pull --ff-only`);
  const hooks = sb.file("~/.cursor/hooks.json").text;
  expect(hooks).toContain("cursor-status");

  fakeGit(sb, { branch: "main", pullExit: 1 });
  const failed = await cli.run(["--cursor", "-y", "--no-global"]);
  expect(failed.exitCode).toBe(1);
  expect(failed.stderr).toContain(`  Local commits or a dirty tree in ${sb.home}/.nomo? Sort it out there, then re-run.\n`);
  expect(failed.stdout).not.toContain(legLine(sb, "cursor-install"));
  expect(sb.file("~/.cursor/hooks.json").text).toBe(hooks);
});

spec("BS-AG-80", "installer: a detached (pinned) checkout is not pulled; --ref moves the pin with fetch + detached checkout", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.nomo/.git/HEAD", "0123456789abcdef0123456789abcdef01234567\n");
  fakeGit(sb, { branch: null, describe: "v2.5.0" });
  const pinned = await cli.run(["--cursor", "-y", "--no-global"]);
  expect(pinned.exitCode).toBe(1);
  expect(pinned.stderr).toContain(`  ${sb.home}/.nomo is detached at v2.5.0 — pinned by an earlier --ref run\n`);
  expect(gitArgs(sb).some((a) => a.includes("pull"))).toBe(false);

  const moved = await cli.run(["--cursor", "-y", "--no-global", "--ref", "v2.5.1"]);
  expect(moved.stdout).toContain(`  ${sb.home}/.nomo already exists (detached at v2.5.0) — pinning to v2.5.1\n`);
  const writes = gitArgs(sb).filter((a) => /fetch|checkout/.test(a));
  expect(writes).toEqual([`-C ${sb.home}/.nomo fetch --depth 1 origin v2.5.1`, `-C ${sb.home}/.nomo checkout --detach FETCH_HEAD`]);
});

spec("BS-AG-81", "installer: a fresh clone for --ref is always left detached; a failed clone names the ref and github.com", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.config/devin/.keep", "");
  fakeGit(sb);
  await cli.run(["--devin", "--ref", "feat/x", "-y", "--no-global"]);
  expect(gitArgs(sb)).toEqual([
    `clone --depth 1 --branch feat/x ${OURS} ${sb.home}/.nomo`,
    `-C ${sb.home}/.nomo checkout --detach HEAD`,
  ]);

  rmSync(`${sb.home}/.nomo`, { recursive: true });
  fakeGit(sb, { cloneExit: 128 });
  const failed = await cli.run(["--devin", "--ref", "feat/x", "-y", "--no-global"]);
  expect(failed.exitCode).toBe(1);
  expect(failed.stderr).toContain("    exited 128\n  Check network access to github.com, and that `feat/x` exists in KarrixLee/nomo.\n");
});

// ── --from <plugin folder>: ~/.nomo filled from the Nomo app's own copy, no git (NOM-340) ──

const KEPT = (sb: Sandbox) => `  ${sb.home}/.nomo is kept by the Nomo app — using it as is\n`;

spec("BS-AG-376", "installer: --from fills ~/.nomo from the app's plugin folder with a .nomo-app marker and runs the leg from it with no git; a later plain run uses it as is", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const app = pluginCopy(sb.path("~/App/plugin"));
  sb.write("~/.cursor/.keep", "");
  const r = await cli.run(["--cursor", "-y", "--no-global", "--from", app]);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain(`         copy ${app} to ${sb.home}/.nomo/plugin\n`); // the plan
  expect(r.stdout).toContain(`Cursor\n  copied the Nomo app's plugin into ${sb.home}/.nomo\n  $ ${legLine(sb, "cursor-install")}\n`);
  expect(sb.file("~/.nomo/.nomo-app").text).toContain(`Copied from ${app}, version `);
  expect(sb.file(`~/.nomo/plugin/bin/${ENGINE}`).exists).toBe(true);
  expect(sb.file("~/.nomo/.git").exists).toBe(false);
  expect(sb.file("~/.cursor/hooks.json").text).toContain(`${sb.home}/.nomo/plugin`);
  expect(gitArgs(sb)).toEqual([]);

  const again = await cli.run(["--cursor", "-y", "--no-global"]);
  expect(again.exitCode).toBe(0);
  expect(again.stdout).toContain(`Cursor\n${KEPT(sb)}  $ ${legLine(sb, "cursor-install")}\n`);
  expect(again.stdout).toContain("already installed — refreshes hooks.json and the /nomo-* skills\n"); // no "updates ~/.nomo"
  expect(gitArgs(sb)).toEqual([]);
});

spec("BS-AG-820", "installer: --from a plugin copy without bin/ (how the Mac app ships it) puts the engine running setup into ~/.nomo/plugin/bin, and the leg runs from it; a dangling link at that name is replaced, never written through", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const app = pluginCopy(sb.path("~/App/plugin"));
  rmSync(join(app, "bin"), { recursive: true });
  sb.write("~/.cursor/.keep", "");
  const r = await cli.run(["--cursor", "-y", "--no-global", "--from", app]);

  expect(r.exitCode).toBe(0);
  expect(readFileSync(sb.path(`~/.nomo/plugin/bin/${ENGINE}`)).equals(readFileSync(rustBinary()))).toBe(true);
  expect(r.stdout).toContain(`  $ ${legLine(sb, "cursor-install")}\n`);
  expect(sb.file("~/.cursor/hooks.json").text).toContain(`${sb.home}/.nomo/plugin`);
  expect(existsSync(join(app, "bin"))).toBe(false); // the app's copy is never written to

  // A dangling link at that name in the app's copy is replaced, never written through.
  mkdirSync(join(app, "bin"));
  const elsewhere = sb.path("~/elsewhere/engine");
  symlinkSync(elsewhere, join(app, "bin", ENGINE));
  const again = await cli.run(["--cursor", "-y", "--no-global", "--from", app]);
  expect(again.exitCode).toBe(0);
  expect(existsSync(elsewhere)).toBe(false);
  expect(readFileSync(sb.path(`~/.nomo/plugin/bin/${ENGINE}`)).equals(readFileSync(rustBinary()))).toBe(true);

  // Still refused: a folder that is not a plugin at all.
  const bad = await cli.run(["--cursor", "-y", "--no-global", "--from", sb.path("~/App")]);
  expect(bad.exitCode).toBe(1);
  expect(bad.stderr).toContain("does not look like a Nomo plugin folder (no scripts/run.sh)");
});

spec("BS-AG-829", "installer: --from-engine on an engine that carries no plugin copy (every engine but Windows', NOM-378) fails with what to use instead, and ~/.nomo stays as it was", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.cursor/.keep", "");
  sb.write("~/.nomo/.nomo-app", "old");
  const r = await cli.run(["--cursor", "-y", "--no-global", "--from-engine"]);
  expect(r.exitCode).toBe(1);
  expect(r.stderr).toContain("this engine carries no plugin copy (only the Windows engine does)");
  expect(r.stderr).toContain("Use --from <plugin folder> instead.");
  expect(readdirSync(sb.path("~/.nomo"))).toEqual([".nomo-app"]);
  expect(sb.file("~/.nomo/.nomo-app").text).toBe("old");
  expect(gitArgs(sb)).toEqual([]);
});

spec("BS-AG-377", "installer: --ref is refused on an app-held ~/.nomo; --from replaces a git checkout of ours once, and refuses someone else's checkout or a foreign folder", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const app = pluginCopy(sb.path("~/App/plugin"));
  sb.write("~/.config/devin/.keep", "");

  // A git checkout of ours (origin read from .git/config, never by running git) is replaced, once.
  sb.write("~/.nomo/.git/config", `[remote "origin"]\n\turl = ${OURS}\n`);
  sb.write("~/.nomo/plugin/old.txt", "from git");
  const replaced = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  expect(replaced.exitCode).toBe(0);
  // Never deleted: the checkout moves to ~/.nomo.git-backup-<time>, whole.
  const [backup] = backups(sb);
  expect(backup).toMatch(/^\.nomo\.git-backup-\d{8}-\d{6}$/);
  expect(replaced.stdout).toContain(`  replaced the git checkout in ${sb.home}/.nomo with the Nomo app's copy; the checkout is kept in ${sb.home}/${backup}\n`);
  expect([sb.file("~/.nomo/.git").exists, sb.file("~/.nomo/plugin/old.txt").exists, sb.file("~/.nomo/.nomo-app").exists]).toEqual([false, false, true]);
  expect(sb.file(`~/${backup}/plugin/old.txt`).text).toBe("from git");
  const refreshed = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  expect(refreshed.stdout).toContain(`  refreshed ${sb.home}/.nomo from the Nomo app\n`);
  expect(gitArgs(sb)).toEqual([]);

  const pinned = await cli.run(["--devin", "-y", "--no-global", "--ref", "v2.5.6"]);
  expect(pinned.exitCode).toBe(1);
  expect(pinned.stderr).toContain(`  ${sb.home}/.nomo is kept by the Nomo app, so --ref cannot pin it\n`);
  expect(gitArgs(sb)).toEqual([]);

  rmSync(sb.path("~/.nomo"), { recursive: true });
  sb.write("~/.nomo/.git/config", `[remote "origin"]\n\turl = https://github.com/someone/nomo.git\n`);
  const theirs = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  expect(theirs.exitCode).toBe(1);
  expect(theirs.stderr).toContain(`  ${sb.home}/.nomo is a git checkout of something else\n`);
  expect(sb.file("~/.nomo/.nomo-app").exists).toBe(false);

  rmSync(sb.path("~/.nomo"), { recursive: true });
  sb.write("~/.nomo/notes.txt", "mine");
  const foreign = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  expect(foreign.exitCode).toBe(1);
  expect(foreign.stderr).toContain(`  ${sb.home}/.nomo exists but is neither a git checkout of Nomo nor the Nomo app's copy\n`);
  expect(sb.ls("~/.nomo")).toEqual(["notes.txt"]);
  expect(gitArgs(sb)).toEqual([]);
});

spec("BS-AG-381", "installer: --from keeps a dirty or pinned git checkout whole as ~/.nomo.git-backup-<time>, refuses a symbolic-link ~/.nomo, and a copy that fails leaves ~/.nomo as it was", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const app = pluginCopy(sb.path("~/App/plugin"));
  sb.write("~/.config/devin/.keep", "");

  // Local work in a detached (pinned) checkout: uncommitted file, a stash-like ref. All of it survives.
  sb.write("~/.nomo/.git/config", `[remote "origin"]\n\turl = ${OURS}\n`);
  sb.write("~/.nomo/.git/HEAD", "0123456789abcdef0123456789abcdef01234567\n");
  sb.write("~/.nomo/.git/refs/stash", "fedcba9876543210fedcba9876543210fedcba98\n");
  sb.write("~/.nomo/plugin/WIP.md", "my uncommitted notes");
  const r = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  expect(r.exitCode).toBe(0);
  const [backup] = backups(sb);
  expect([sb.file(`~/${backup}/plugin/WIP.md`).text, sb.file(`~/${backup}/.git/refs/stash`).exists]).toEqual(["my uncommitted notes", true]);
  expect(r.stdout).toContain(`the checkout is kept in ${sb.home}/${backup}\n`);
  expect(gitArgs(sb)).toEqual([]);

  // A symbolic link: refused, the link and the folder it names left exactly as they were.
  rmSync(sb.path("~/.nomo"), { recursive: true });
  sb.write("~/elsewhere/.git/config", `[remote "origin"]\n\turl = ${OURS}\n`);
  symlinkSync(sb.path("~/elsewhere"), sb.path("~/.nomo"));
  const linked = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  expect(linked.exitCode).toBe(1);
  expect(linked.stderr).toContain(`  ${sb.home}/.nomo is a symbolic link, so the Nomo app will not replace it\n`);
  expect([sb.ls("~/elsewhere"), backups(sb).length]).toEqual([[".git"], 1]);

  // The copy fails (an unreadable file in the app's folder): ~/.nomo untouched, no temporary folder left.
  rmSync(sb.path("~/.nomo"));
  sb.write("~/.nomo/.nomo-app", "app copy\n");
  sb.write("~/.nomo/plugin/marker", "previous");
  sb.write(`${app}/locked`, "x", { mode: 0o000 });
  const failed = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  rmSync(`${app}/locked`);
  expect(failed.exitCode).toBe(1);
  expect(failed.stderr).toContain(`  ${sb.home}/.nomo was not changed. Check free disk space, then open the Nomo app again.\n`);
  expect(sb.file("~/.nomo/plugin/marker").text).toBe("previous");
  expect(readdirSync(sb.home).filter((n) => /^\.nomo\.\d+\.tmp$/.test(n))).toEqual([]);
});

spec("BS-AG-382", "installer: what a killed --from left beside ~/.nomo is finished by the next run: an orphaned git checkout becomes a backup, a half-built copy is removed", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const app = pluginCopy(sb.path("~/App/plugin"));
  sb.write("~/.config/devin/.keep", "");
  sb.write("~/.nomo/.nomo-app", "app copy\n");
  // pid 999999 is past every kernel's default pid range: no such process.
  sb.write("~/.nomo.999999.tmp/.git/config", `[remote "origin"]\n\turl = ${OURS}\n`);
  sb.write("~/.nomo.999999.tmp/plugin/WIP.md", "kept");
  sb.write("~/.nomo.999998.tmp/plugin/half", "x");
  const r = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  expect(r.exitCode).toBe(0);
  const [backup] = backups(sb);
  expect(r.stdout).toContain(`  an earlier run was interrupted: its git checkout ${sb.home}/.nomo.999999.tmp is now ${sb.home}/${backup}\n`);
  expect(r.stdout).toContain(`  removed ${sb.home}/.nomo.999998.tmp, left by an interrupted run\n`);
  expect(sb.file(`~/${backup}/plugin/WIP.md`).text).toBe("kept");
  expect(readdirSync(sb.home).filter((n) => /^\.nomo\.\d+\.tmp$/.test(n))).toEqual([]);
  expect(sb.file("~/.nomo/.nomo-app").text).toContain("Copied from");
});

spec("BS-AG-383", "installer: a checkout whose engine has no `nomo setup` (older than 2.5.8) fails clearly, never a silent success, and never says to delete ~/.nomo", INSTALLER, async (sb) => {
  const cli = installer(sb);
  fakeGit(sb, { branch: "main" });
  sb.write("~/.cursor/.keep", "");
  sb.write("~/.nomo/.git/HEAD", "ref: refs/heads/main\n");
  sb.write(`~/.nomo/plugin/bin/${ENGINE}`, "#!/bin/sh\n[ \"$1\" = --entries ] && { echo pair; echo status-cmd; exit 0; }\necho ran >> \"$0.log\"\nexit 0\n", { mode: 0o755 });
  const r = await cli.run(["--cursor", "-y", "--no-global"]);
  expect(r.exitCode).toBe(1);
  expect(r.stderr).toContain(`  ${sb.home}/.nomo/plugin/bin/${ENGINE} has no \`nomo setup\` (the checkout is older than 2.5.8)\n  ${OLDER_HINT}`);
  expect(sb.file(`~/.nomo/plugin/bin/${ENGINE}.log`).exists).toBe(false); // the leg was never run
  expect(sb.file("~/.cursor/hooks.json").exists).toBe(false);
});

spec("BS-AG-384", "installer: with HOME unset nothing is written anywhere and it says why", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const cwd = sb.path("~/work");
  mkdirSync(cwd, { recursive: true });
  for (const args of [["--cursor", "-y", "--no-global"], ["cursor-install"]]) {
    const r = await cli.run(args, { cwd, env: { HOME: undefined } });
    expect([args, r.exitCode, r.stderr]).toEqual([args, 1, "nomo setup: HOME is not set, so there is no home folder to install into.\n"]);
  }
  expect([existsSync(`${cwd}/undefined`), sb.ls("~/work")]).toEqual([false, []]);
});
