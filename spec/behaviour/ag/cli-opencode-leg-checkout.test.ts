// AG: OpenCode leg and the ~/.nomo checkout (bin/nomo-ai.mjs). Engine-independent: the installer stays JS.
// Every git here is a fake that answers like git would; the real one would reach github.com.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { type Sandbox, spec } from "../../harness";
import { INSTALLER, installer } from "./cli-kit";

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
/** The opencode-install.sh a fresh clone leaves, logging its argv to <root>/oc-install.log. */
const ocInstallSh = (sb: Sandbox) =>
  `mkdir -p "$d/plugin/scripts"; printf '#!/bin/sh\\necho "argc=$# $*" >> ${sb.root}/oc-install.log\\n' > "$d/plugin/scripts/opencode-install.sh"; chmod +x "$d/plugin/scripts/opencode-install.sh"`;
const gitArgs = (sb: Sandbox) => sb.fakeCalls("git").map((a) => a.join(" "));

spec("BS-AG-76", "installer (engine-independent): a fresh OpenCode install clones ~/.nomo and runs its opencode-install.sh with no args; a checkout without it fails", INSTALLER, async (sb) => {
  const cli = installer(sb);
  fakeGit(sb, { cloneMakes: ocInstallSh(sb) });
  const r = await cli.run(["--opencode", "-y", "--no-global"]);

  expect(r.exitCode).toBe(0);
  expect(gitArgs(sb)).toEqual([`clone --depth 1 ${OURS} ${sb.home}/.nomo`]);
  expect(r.stdout).toContain(`  $ ${sb.home}/.nomo/plugin/scripts/opencode-install.sh\n`);
  expect(sb.file(`${sb.root}/oc-install.log`).text).toBe("argc=0 \n");
  expect(r.stdout).toContain("Restart OpenCode (it loads Nomo only when it starts).");

  rmSync(`${sb.home}/.nomo`, { recursive: true });
  fakeGit(sb); // a checkout that does not ship the script
  const bare = await cli.run(["--opencode", "-y", "--no-global"]);
  expect(bare.exitCode).toBe(1);
  expect(bare.stderr).toContain(`  ${sb.home}/.nomo/plugin/scripts/opencode-install.sh is missing from the checkout\n  Delete ${sb.home}/.nomo and re-run.\n`);
});

spec("BS-AG-77", "installer (engine-independent): an existing ~/.nomo is pulled only when its origin is exactly KarrixLee/nomo on github.com", INSTALLER, async (sb) => {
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

spec("BS-AG-78", "installer (engine-independent): a ~/.nomo that is not a git checkout, or no git at all, is refused", INSTALLER, async (sb) => {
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

spec("BS-AG-79", "installer (engine-independent): an existing checkout on a branch is fast-forwarded before the leg's installer runs; a failed pull stops it", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.nomo/.git/HEAD", "ref: refs/heads/main\n");
  sb.write("~/.nomo/plugin/scripts/cursor-install.mjs", `(await import("node:fs")).appendFileSync(${JSON.stringify(`${sb.root}/cursor.log`)}, "ran\\n");\n`);
  fakeGit(sb, { branch: "main" });
  const r = await cli.run(["--cursor", "-y", "--no-global"]);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain(`  ${sb.home}/.nomo already exists (main) — updating\n  $ git -C ${sb.home}/.nomo pull --ff-only\n`);
  expect(gitArgs(sb)).toContain(`-C ${sb.home}/.nomo pull --ff-only`);
  expect(sb.file(`${sb.root}/cursor.log`).text).toBe("ran\n");

  fakeGit(sb, { branch: "main", pullExit: 1 });
  const failed = await cli.run(["--cursor", "-y", "--no-global"]);
  expect(failed.exitCode).toBe(1);
  expect(failed.stderr).toContain(`  Local commits or a dirty tree in ${sb.home}/.nomo? Sort it out there, then re-run.\n`);
  expect(sb.file(`${sb.root}/cursor.log`).text).toBe("ran\n");
});

spec("BS-AG-80", "installer (engine-independent): a detached (pinned) checkout is not pulled; --ref moves the pin with fetch + detached checkout", INSTALLER, async (sb) => {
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

spec("BS-AG-81", "installer (engine-independent): a fresh clone for --ref is always left detached; a failed clone names the ref and github.com", INSTALLER, async (sb) => {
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
