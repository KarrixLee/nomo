// AG: OpenCode leg and the ~/.nomo checkout (`nomo setup`, engine/src/setup/checkout.rs). Every git here is a
// fake that answers like git would; the real one would reach github.com. A clone that must leave a working
// checkout copies this plugin folder and engine (pluginCopySh): the checkout's own engine runs its leg.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { type Sandbox, spec } from "../../harness";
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
  expect(bare.stderr).toContain(`  ${sb.home}/.nomo/plugin/bin/${ENGINE} is missing from the checkout\n  Delete ${sb.home}/.nomo and re-run.\n`);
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
  expect(noGit.stderr).toContain("  `git` is not on PATH\n");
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

spec("BS-AG-377", "installer: --ref is refused on an app-held ~/.nomo; --from replaces a git checkout of ours once, and refuses someone else's checkout or a foreign folder", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const app = pluginCopy(sb.path("~/App/plugin"));
  sb.write("~/.config/devin/.keep", "");

  // A git checkout of ours (origin read from .git/config, never by running git) is replaced, once.
  sb.write("~/.nomo/.git/config", `[remote "origin"]\n\turl = ${OURS}\n`);
  sb.write("~/.nomo/plugin/old.txt", "from git");
  const replaced = await cli.run(["--devin", "-y", "--no-global", "--from", app]);
  expect(replaced.exitCode).toBe(0);
  expect(replaced.stdout).toContain(`  replaced the git checkout in ${sb.home}/.nomo with the Nomo app's copy\n`);
  expect([sb.file("~/.nomo/.git").exists, sb.file("~/.nomo/plugin/old.txt").exists, sb.file("~/.nomo/.nomo-app").exists]).toEqual([false, false, true]);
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
