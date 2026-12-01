// The release's git flow (RELEASE.md "Each release"): release/<version> gets the engine binaries from the
// release workflow (`git add -f`), merges into main, and main merges back into dev. Driven against a
// throwaway repository with the REAL tools/ scripts, because both failures are about what git does:
//   NOM-249  main must never ship without its binaries: users auto-update from main, and a hook that finds
//            no binary exits 0 in silence. tools/check-shipped-binaries.sh is the CI gate on main.
//   NOM-251  a plain `git merge main` on dev tracks the binaries there (.gitignore never untracks a file
//            that arrives by merge): dev's plugin-bin-guard fails and tools/dev-bin.sh dirties the tree.
//            tools/merge-main-into-dev.sh is the merge that leaves them out.

import { chmod, copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";

const REPO = join(import.meta.dir, "..");
const NAMES = ["nomo-darwin", "nomo-linux-aarch64", "nomo-linux-x86_64"];
const VERSION = (JSON.parse(await readFile(join(REPO, "plugin", ".claude-plugin", "plugin.json"), "utf8")) as { version: string }).version;

const dirs: string[] = [];
afterEach(async () => {
  await Promise.all(dirs.splice(0).map((d) => rm(d, { recursive: true, force: true })));
});

/** Run in `cwd` with no user or system git config (no hooks, signing or aliases of the machine's). */
function sh(cwd: string, cmd: string[]): { code: number; out: string } {
  const r = spawnSync(cmd[0]!, cmd.slice(1), {
    cwd, encoding: "utf8",
    env: {
      PATH: process.env.PATH, HOME: cwd, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1",
      GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@t", GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@t",
    },
  });
  return { code: r.status ?? -1, out: `${r.stdout}${r.stderr}` };
}
const git = (cwd: string, ...args: string[]) => {
  const r = sh(cwd, ["git", "-c", "init.defaultBranch=main", "-c", "merge.conflictStyle=merge", ...args]);
  if (r.code !== 0) throw new Error(`git ${args.join(" ")}: ${r.out}`);
  return r.out.trim();
};
const tracked = (cwd: string) => git(cwd, "ls-files", "plugin/bin");

/** A stand-in engine: answers --version and --dev-build the way the release check asks. */
const engine = (version: string, dev = false, tag = "") =>
  `#!/bin/sh\n# ${tag}\ncase "$1" in --version) echo ${version} ;; --dev-build) exit ${dev ? 0 : 1} ;; esac\n`;

/** The repository on main: what the release flow needs of the real one (its .gitignore line, plugin.json,
 *  and the scripts under test). */
async function repo(): Promise<string> {
  const d = await mkdtemp(join(tmpdir(), "nomo-release-flow-"));
  dirs.push(d);
  git(d, "init", "-q");
  await mkdir(join(d, "tools"));
  await mkdir(join(d, "plugin", ".claude-plugin"), { recursive: true });
  await writeFile(join(d, ".gitignore"), "plugin/bin/\n");
  await writeFile(join(d, "plugin", ".claude-plugin", "plugin.json"), `{\n  "name": "nomo-cc",\n  "version": "${VERSION}"\n}\n`);
  await writeFile(join(d, "README.md"), "nomo\n");
  for (const t of ["check-no-binaries.sh", "check-shipped-binaries.sh", "merge-main-into-dev.sh"]) {
    await copyFile(join(REPO, "tools", t), join(d, "tools", t));
    await chmod(join(d, "tools", t), 0o755);
  }
  git(d, "add", "-A");
  git(d, "commit", "-qm", "base");
  return d;
}

/** What release.yml's commit job does on the checked-out release branch: three binaries, mode 755, the sums,
 *  `git add -f`. `tag` makes each release's bytes differ. */
async function releaseCommit(d: string, opts: { version?: string; mode?: number; dev?: boolean; tag?: string; badSum?: boolean } = {}): Promise<void> {
  await mkdir(join(d, "plugin", "bin"), { recursive: true });
  for (const n of NAMES) {
    await writeFile(join(d, "plugin", "bin", n), engine(opts.version ?? VERSION, opts.dev, `${n} ${opts.tag ?? ""}`));
    await chmod(join(d, "plugin", "bin", n), opts.mode ?? 0o755);
  }
  const sums = sh(join(d, "plugin", "bin"), ["/bin/sh", "-c", `(command -v sha256sum >/dev/null && sha256sum ${NAMES.join(" ")}) || shasum -a 256 ${NAMES.join(" ")}`]).out;
  await writeFile(join(d, "plugin", "bin", "SHA256SUMS"), opts.badSum ? sums.replace(/^[0-9a-f]/, (c) => (c === "0" ? "1" : "0")) : sums);
  git(d, "add", "-f", ...NAMES.map((n) => `plugin/bin/${n}`), "plugin/bin/SHA256SUMS");
  git(d, "commit", "-qm", `release: engine binaries ${opts.tag ?? ""}`);
}

const check = (d: string) => sh(d, [join(d, "tools", "check-shipped-binaries.sh")]);

describe("NOM-249: main never ships without the engine binaries (tools/check-shipped-binaries.sh)", () => {
  test("a main without them fails, naming each missing file", async () => {
    const d = await repo();
    const r = check(d);
    expect(r.code).toBe(1);
    for (const n of [...NAMES, "SHA256SUMS"]) expect(r.out).toContain(`plugin/bin/${n} is not committed`);
  });

  test("the release commit passes", async () => {
    const d = await repo();
    await releaseCommit(d);
    const r = check(d);
    expect([r.code, r.out]).toEqual([0, expect.stringContaining(`reports ${VERSION} and is a release build`)]);
  });

  test("each broken release fails: mode 644, a wrong sum, another version, a developer's build", async () => {
    const broken: [string, Parameters<typeof releaseCommit>[1], string][] = [
      ["mode 644", { mode: 0o644 }, "is committed as mode 100644, not 100755"],
      ["a wrong sum", { badSum: true }, "does not match plugin/bin/SHA256SUMS"],
      ["another version", { version: "9.9.9" }, `--version says '9.9.9', plugin.json says '${VERSION}'`],
      ["a developer's build", { dev: true }, "is a developer's build"],
    ];
    for (const [what, opts, says] of broken) {
      const d = await repo();
      await releaseCommit(d, opts);
      const r = check(d);
      expect([what, r.code, r.out.includes(says)]).toEqual([what, 1, true]);
    }
  });
});

describe("NOM-251: main → dev leaves the binaries untracked on dev (tools/merge-main-into-dev.sh)", () => {
  /** main after a release merged in; dev cut from main before it, never holding a binary. */
  async function released(): Promise<string> {
    const d = await repo();
    git(d, "branch", "dev");
    git(d, "checkout", "-q", "-b", "release/x");
    await releaseCommit(d, { tag: "r1" });
    git(d, "checkout", "-q", "main");
    git(d, "merge", "-q", "--no-ff", "--no-edit", "release/x");
    git(d, "checkout", "-q", "dev");
    return d;
  }
  const guard = (d: string, base: string) => sh(d, [join(d, "tools", "check-no-binaries.sh"), base, "HEAD"]);

  test("a plain `git merge main` tracks them on dev, and dev's plugin-bin-guard fails (the bug)", async () => {
    const d = await released();
    const before = git(d, "rev-parse", "HEAD");
    git(d, "merge", "-q", "--no-edit", "main");
    expect(tracked(d)).not.toBe("");
    expect(guard(d, before).code).toBe(1);
  });

  test("the script merges main without them, the guard passes, and a developer's build leaves the tree clean", async () => {
    const d = await released();
    const before = git(d, "rev-parse", "HEAD");
    const r = sh(d, [join(d, "tools", "merge-main-into-dev.sh"), "main"]);
    expect([r.code, r.out]).toEqual([0, expect.stringContaining("merged main into dev without plugin/bin/")]);
    expect(git(d, "rev-parse", "HEAD^2")).toBe(git(d, "rev-parse", "main")); // a real merge of main
    expect(tracked(d)).toBe("");
    expect(guard(d, before).code).toBe(0);
    // tools/dev-bin.sh writes plugin/bin/<engine>: ignored, not a change.
    await writeFile(join(d, "plugin", "bin", "nomo-darwin"), engine(VERSION, true, "dev-bin"));
    expect(git(d, "status", "--porcelain")).toBe("");
  });

  test("the next release (main changes them, dev deleted them: a modify/delete conflict) merges the same way", async () => {
    const d = await released();
    expect(sh(d, [join(d, "tools", "merge-main-into-dev.sh"), "main"]).code).toBe(0);
    git(d, "checkout", "-q", "-b", "release/y");
    await releaseCommit(d, { tag: "r2" });
    git(d, "checkout", "-q", "main");
    git(d, "merge", "-q", "--no-ff", "--no-edit", "release/y");
    expect(check(d).code).toBe(0); // main holds release y's binaries
    git(d, "checkout", "-q", "dev");
    const before = git(d, "rev-parse", "HEAD");
    const r = sh(d, [join(d, "tools", "merge-main-into-dev.sh"), "main"]);
    expect(r.code).toBe(0);
    expect(tracked(d)).toBe("");
    expect(guard(d, before).code).toBe(0);
    expect(git(d, "status", "--porcelain")).toBe("");
  });

  test("off dev, or with uncommitted changes, it refuses and merges nothing", async () => {
    const d = await released();
    git(d, "checkout", "-q", "main");
    expect(sh(d, [join(d, "tools", "merge-main-into-dev.sh"), "main"]).code).toBe(2);
    git(d, "checkout", "-q", "dev");
    await writeFile(join(d, "README.md"), "edited\n");
    const head = git(d, "rev-parse", "HEAD");
    expect(sh(d, [join(d, "tools", "merge-main-into-dev.sh"), "main"]).code).toBe(2);
    expect(git(d, "rev-parse", "HEAD")).toBe(head);
  });
});
