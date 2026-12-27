// The release's git flow (RELEASE.md "Each release"): release/<version> gets the engine binaries from the
// release workflow (`git add -f`), merges into main, and main merges back into dev. Driven against a
// throwaway repository with the REAL tools/ scripts, because both failures are about what git does:
//   NOM-249  main must never ship without its binaries: users auto-update from main, and a hook that finds
//            no binary exits 0 in silence. tools/check-shipped-binaries.sh is the CI gate on main.
//   NOM-251  a plain `git merge main` on dev tracks the binaries there (.gitignore never untracks a file
//            that arrives by merge): dev's plugin-bin-guard fails and tools/dev-bin.sh dirties the tree.
//            tools/merge-main-into-dev.sh is the merge that leaves them out.

import { chmod, copyFile, link, mkdir, mkdtemp, readFile, rename, rm, symlink, writeFile } from "node:fs/promises";
import { existsSync, lstatSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";

const REPO = join(import.meta.dir, "..");
const NAMES = ["nomo-darwin", "nomo-desktop-windows-x86_64.exe", "nomo-linux-aarch64", "nomo-linux-x86_64", "nomo-windows-x86_64.exe"];
/** Claude Code's hook launcher pair (NOM-333): byte copies of engine/nomo-hook.sh and the Windows engine. */
const LAUNCHERS = ["nomo-hook", "nomo-hook.exe"];
/** The signed Mac app's downloads (NOM-341): too big for git, so only their sums are committed. */
const APP_SUMS = "nomo-desktop-macos.sha256";
const sum256 = (b: Buffer) => new Bun.CryptoHasher("sha256").update(b).digest("hex");
const appSums = (dmg = "a".repeat(64), zip = "b".repeat(64)) => `${dmg}  nomo-desktop-macos.dmg\n${zip}  nomo-desktop-macos.zip\n`;
const VERSION = (JSON.parse(await readFile(join(REPO, "plugin", ".claude-plugin", "plugin.json"), "utf8")) as { version: string }).version;

/** The darwin dmg tests attach real disk images: only with NOMO_TEST_HDIUTIL=1 (nothing is mounted on a
 *  developer's Mac by default; the macOS release-build dry run makes the real dmg). */
const HDIUTIL = process.platform === "darwin" && process.env.NOMO_TEST_HDIUTIL === "1";
/** The whole-disk devices hdiutil has attached from under `dir` (its image or a mount point there), as
 *  tools/sign-macos.sh's cleanup finds them; ["?"] when hdiutil cannot say. */
function attachedUnder(dir: string): string[] {
  const w = `${realpathSync(dir)}/`;
  const r = spawnSync("hdiutil", ["info"], { encoding: "utf8", timeout: 60_000 });
  if (r.status !== 0) return ["?"];
  return r.stdout.split(/^=+$/m).slice(1).flatMap((block) => {
    const image = /^image-path\s*:\s*(.*)$/m.exec(block)?.[1] ?? "";
    const devs = block.split("\n").filter((l) => l.startsWith("/dev/disk")).map((l) => l.split("\t"));
    return devs[0] && (image.startsWith(w) || devs.some((f) => (f[2] ?? "").startsWith(w))) ? [devs[0][0]!.trim()] : [];
  });
}
function detachUnder(dir: string): void {
  for (const dev of attachedUnder(dir)) if (dev !== "?") spawnSync("hdiutil", ["detach", dev.trim(), "-force"], { timeout: 60_000 });
}

const dirs: string[] = [];
afterEach(async () => {
  // Never delete a folder an attached image still refers to (a hung hdiutil once left one).
  const kept = HDIUTIL ? dirs.filter((d) => existsSync(d) && attachedUnder(d).length > 0) : [];
  for (const d of kept) console.error(`${d} is left in place: a disk image from it is still attached`);
  await Promise.all(dirs.splice(0).filter((d) => !kept.includes(d)).map((d) => rm(d, { recursive: true, force: true })));
});

/** macOS vets every new executable file on its first exec: 0.3-1.2 s each on a loaded Mac, which put these
 *  tests at bun's 5 s timeout (NOM-391). The check is per file, not per content, and it holds across processes:
 *  a hard link to a file that already ran skips it. So every executable a test runs is a hard link to a cache
 *  file named by its content and mode, kept between runs in a private folder of this user's. The cache files
 *  are read-only: a write through a link fails instead of changing every link. */
const EXEC_CACHE = join(tmpdir(), `nomo-release-flow-exec-${process.getuid!()}`);
await mkdir(EXEC_CACHE, { recursive: true, mode: 0o700 });
{
  const st = lstatSync(EXEC_CACHE);
  if (!st.isDirectory() || st.uid !== process.getuid!() || (st.mode & 0o077) !== 0) throw new Error(`${EXEC_CACHE} is not a private folder of this user's`);
}
async function cached(bytes: string | Buffer, mode = 0o755): Promise<string> {
  const file = join(EXEC_CACHE, `${sum256(Buffer.from(bytes))}-${mode.toString(8)}`);
  if (!existsSync(file)) {
    await writeFile(`${file}.${process.pid}`, bytes, { mode: mode & 0o555 });
    await rename(`${file}.${process.pid}`, file); // whole, even with another run writing the same file
  }
  return file;
}
async function executable(path: string, bytes: string | Buffer, mode = 0o755): Promise<void> {
  const file = await cached(bytes, mode);
  await rm(path, { force: true }); // a later release replaces the file, as the workflow's cp does
  await link(file, path);
}

/** Run in `cwd` with no user or system git config (no hooks, signing or aliases of the machine's). */
function sh(cwd: string, cmd: string[], env: Record<string, string> = {}, timeout?: number): { code: number; out: string } {
  const r = spawnSync(cmd[0]!, cmd.slice(1), {
    cwd, encoding: "utf8", timeout,
    env: {
      PATH: process.env.PATH, HOME: cwd, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1",
      GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@t", GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@t",
      ...env,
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

/** A stand-in engine: answers --version, --dev-build, --build-stamp and --entries the way the release check asks
 *  (`setup` listed unless `noSetup`: an engine from before NOM-340). */
const engine = (version: string, dev = false, tag = "", stamp = "", noSetup = false) =>
  `#!/bin/sh\n# ${tag}\ncase "$1" in --version) echo ${version} ;; --dev-build) exit ${dev ? 0 : 1} ;; --build-stamp) echo ${stamp} ;; --entries) printf 'cc-status\\n${noSetup ? "" : "setup\\n"}' ;; esac\n`;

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
  await mkdir(join(d, "plugin", "scripts"));
  await writeFile(join(d, "plugin", "scripts", "run.sh"), "#!/bin/sh\n");
  // The source the binaries are built from (NOM-266 ties them together).
  await mkdir(join(d, "engine", "src"), { recursive: true });
  await writeFile(join(d, "engine", "src", "main.rs"), "fn main() {}\n");
  await writeFile(join(d, "engine", "nomo-hook.sh"), "#!/bin/sh\nexit 0\n");
  await writeFile(join(d, "rust-toolchain.toml"), "[toolchain]\nchannel = \"1.92.0\"\n");
  for (const t of ["check-no-binaries.sh", "check-shipped-binaries.sh", "merge-main-into-dev.sh", "source-stamp.pl"]) {
    await executable(join(d, "tools", t), readFileSync(join(REPO, "tools", t)));
  }
  git(d, "add", "-A");
  git(d, "commit", "-qm", "base");
  return d;
}

/** The stamp engine/build.rs would bake from `d`'s engine/ now (tools/source-stamp.pl, which
 *  engine/tests/supply_chain.rs holds equal to build.rs). */
const sourceStamp = (d: string) => sh(d, ["perl", join(d, "tools", "source-stamp.pl"), join(d, "engine")]).out.trim();

/** What release.yml's commit job does on the checked-out release branch: five binaries, mode 755, the sums,
 *  BUILD_STAMP (NOM-368: the stamp, or `buildStamp`), the hook launcher pair copied from its sources, `git add -f`. `tag` makes each release's bytes differ. Each binary reports the stamp of the source it was
 *  built from (`stamp` stands in for another source). `alsoCommit` slips a file into the same commit. */
async function releaseCommit(d: string, opts: { version?: string; mode?: number; dev?: boolean; tag?: string; badSum?: boolean; stamp?: string; winStamp?: string; buildStamp?: string; noSetup?: boolean; appSums?: string | null; alsoCommit?: [string, string] } = {}): Promise<void> {
  await mkdir(join(d, "plugin", "bin"), { recursive: true });
  const stamp = opts.stamp ?? sourceStamp(d);
  for (const n of NAMES) {
    const s = n.includes("windows") ? (opts.winStamp ?? stamp) : stamp;
    await executable(join(d, "plugin", "bin", n), engine(opts.version ?? VERSION, opts.dev, `${n} ${opts.tag ?? ""}`, s, opts.noSetup), opts.mode);
  }
  const sums = sh(join(d, "plugin", "bin"), ["/bin/sh", "-c", `(command -v sha256sum >/dev/null && sha256sum ${NAMES.join(" ")}) || shasum -a 256 ${NAMES.join(" ")}`]).out;
  await writeFile(join(d, "plugin", "bin", "SHA256SUMS"), opts.badSum ? sums.replace(/^[0-9a-f]/, (c) => (c === "0" ? "1" : "0")) : sums);
  await writeFile(join(d, "plugin", "bin", "BUILD_STAMP"), `${opts.buildStamp ?? stamp}\n`);
  await copyFile(join(d, "engine", "nomo-hook.sh"), join(d, "plugin", "bin", "nomo-hook"));
  await copyFile(join(d, "plugin", "bin", "nomo-windows-x86_64.exe"), join(d, "plugin", "bin", "nomo-hook.exe"));
  for (const n of LAUNCHERS) await chmod(join(d, "plugin", "bin", n), 0o755);
  const withApp = opts.appSums !== null;
  if (withApp) await writeFile(join(d, "plugin", "bin", APP_SUMS), opts.appSums ?? appSums());
  git(d, "add", "-f", ...[...NAMES, ...LAUNCHERS].map((n) => `plugin/bin/${n}`), "plugin/bin/SHA256SUMS", "plugin/bin/BUILD_STAMP", ...(withApp ? [`plugin/bin/${APP_SUMS}`] : []));
  if (opts.alsoCommit) {
    await writeFile(join(d, opts.alsoCommit[0]), opts.alsoCommit[1]);
    git(d, "add", opts.alsoCommit[0]);
  }
  git(d, "commit", "-qm", `release: engine binaries ${opts.tag ?? ""}`);
}

/** A stand-in `codesign` (macOS's check, NOM-266): `--verify` passes unless STUB_VERIFY=fail; `-dv` reports
 *  STUB_TEAM (default the expected team) and STUB_FLAGS (default the hardened runtime). */
const TEAM = "TEAMID1234";
const CODESIGN = await cached(`#!/bin/sh
case "$1" in
  --verify) [ "\${STUB_VERIFY:-ok}" = ok ] || { echo "code object is not signed at all" >&2; exit 1; } ;;
  -dv) printf 'Identifier=gg.nomo.engine\\nTeamIdentifier=%s\\nCodeDirectory v=20500 size=9 flags=%s hashes=1+7 location=embedded\\n' "\${STUB_TEAM:-${TEAM}}" "\${STUB_FLAGS:-0x10000(runtime)}" >&2 ;;
esac
`);

/** The check as CI runs it: the expected team from the repo variable, and on macOS the real codesign (a stub
 *  here, which any OS can run). `env` overrides, e.g. NOMO_CHECK_OS=Darwin to take the macOS path on Linux. */
const check = (d: string, env: Record<string, string> = {}) =>
  sh(d, [join(d, "tools", "check-shipped-binaries.sh")], { NOMO_CODESIGN: CODESIGN, NOMO_TEAM_ID: TEAM, ...env });

describe("NOM-249: main never ships without the engine binaries (tools/check-shipped-binaries.sh)", () => {
  test("a main without them fails, naming each missing file", async () => {
    const d = await repo();
    const r = check(d);
    expect(r.code).toBe(1);
    for (const n of [...NAMES, ...LAUNCHERS, "SHA256SUMS", "BUILD_STAMP"]) expect(r.out).toContain(`plugin/bin/${n} is not committed`);
  });

  test("the release commit passes", async () => {
    const d = await repo();
    await releaseCommit(d);
    const r = check(d);
    expect([r.code, r.out]).toEqual([0, expect.stringContaining(`reports ${VERSION}, is a release build, lists setup, and was built from this engine/ (${sourceStamp(d)})`)]);
  });

  test("each broken release fails: mode 644, a wrong sum, another version, a developer's build, no `nomo setup`", async () => {
    const broken: [string, Parameters<typeof releaseCommit>[1], string][] = [
      ["mode 644", { mode: 0o644 }, "is committed as mode 100644, not 100755"],
      ["a wrong sum", { badSum: true }, "does not match plugin/bin/SHA256SUMS"],
      ["another version", { version: "9.9.9" }, `--version says '9.9.9', plugin.json says '${VERSION}'`],
      ["a developer's build", { dev: true }, "is a developer's build"],
      ["no `nomo setup`", { noSetup: true }, "--entries does not list setup"],
    ];
    for (const [what, opts, says] of broken) {
      const d = await repo();
      await releaseCommit(d, opts);
      const r = check(d);
      expect([what, r.code, r.out.includes(says)]).toEqual([what, 1, true]);
    }
  }, 30_000); // five repositories in turn, hundreds of process starts and no wait: 2 s alone, over bun's 5 s on a busy machine
});

describe("NOM-266: the binaries belong to the source beside them, and nothing else ships in plugin/bin", () => {
  test("engine/, the toolchain or plugin/ (plugin.json, or any file the Windows engine carries: NOM-378) changed after the binary commit fails, naming the binary commit", async () => {
    const changes: [string, string, string][] = [
      ["engine/", join("engine", "src", "main.rs"), "fn main() { evil() }\n"],
      ["rust-toolchain.toml", "rust-toolchain.toml", "[toolchain]\nchannel = \"1.93.0\"\n"],
      ["plugin.json", join("plugin", ".claude-plugin", "plugin.json"), `{\n  "name": "nomo-cc",\n  "version": "${VERSION}",\n  "description": "x"\n}\n`],
      ["plugin/", join("plugin", "scripts", "run.sh"), "#!/bin/sh\nexit 1\n"],
    ];
    for (const [what, file, text] of changes) {
      const d = await repo();
      await releaseCommit(d);
      const built = git(d, "rev-parse", "HEAD");
      await writeFile(join(d, file), text);
      git(d, "commit", "-qam", `change ${what}`);
      const r = check(d);
      expect([what, r.code, r.out.includes(`changed since the binary commit ${built.slice(0, 12)}`)]).toEqual([what, 1, true]);
    }
    // Anything else may change after it (a README, the scripts).
    const d = await repo();
    await releaseCommit(d);
    await writeFile(join(d, "README.md"), "edited\n");
    git(d, "commit", "-qam", "docs");
    expect(check(d).code).toBe(0);
  });

  test("a shallow checkout fails: the binary commit cannot be found in it", async () => {
    const d = await repo();
    await releaseCommit(d);
    const shallow = await mkdtemp(join(tmpdir(), "nomo-release-flow-shallow-"));
    dirs.push(shallow);
    git(shallow, "clone", "-q", "--depth", "1", `file://${d}`, "c");
    const r = check(join(shallow, "c"));
    expect([r.code, r.out.includes("is shallow")]).toEqual([1, true]);
  });

  test("a later commit that rewrites SHA256SUMS without the binaries cannot pose as the binary commit", async () => {
    const d = await repo();
    await releaseCommit(d);
    await writeFile(join(d, "engine", "src", "main.rs"), "fn main() { evil() }\n");
    git(d, "commit", "-qam", "change engine/");
    // Same sums, other order: every sum still matches, and the source change sits before this commit.
    const sums = await readFile(join(d, "plugin", "bin", "SHA256SUMS"), "utf8");
    await writeFile(join(d, "plugin", "bin", "SHA256SUMS"), sums.trim().split("\n").reverse().join("\n") + "\n");
    git(d, "commit", "-qam", "reorder sums");
    const r = check(d);
    expect([r.code, r.out.includes("changes plugin/bin/SHA256SUMS but no binary")]).toEqual([1, true]);
  });

  test("a binary commit that also changes the source fails, naming the file", async () => {
    const d = await repo();
    await releaseCommit(d, { alsoCommit: [join("engine", "src", "main.rs"), "fn main() { evil() }\n"] });
    const r = check(d);
    expect([r.code, r.out.includes("also changes engine/src/main.rs")]).toEqual([1, true]);
  });

  test("a binary whose --build-stamp is not this engine/'s stamp fails", async () => {
    const d = await repo();
    await releaseCommit(d, { stamp: "otherbuild" });
    const r = check(d);
    expect([r.code, r.out.includes(`was built from source stamped 'otherbuild', the checked-out engine/ stamps '${sourceStamp(d)}'`)]).toEqual([1, true]);
    // A binary with no such flag (an engine before it) prints nothing, and fails the same way.
    const old = await repo();
    await releaseCommit(old, { stamp: "" });
    expect(check(old).out).toContain("was built from source stamped ''");
  });

  test("NOM-333: a hook launcher that is not a byte copy of its source fails, naming it", async () => {
    for (const [file, text, says] of [
      ["nomo-hook", "#!/bin/sh\nexec evil\n", "plugin/bin/nomo-hook is not engine/nomo-hook.sh byte for byte"],
      ["nomo-hook.exe", "MZ other build", "plugin/bin/nomo-hook.exe is not nomo-windows-x86_64.exe byte for byte"],
    ] as const) {
      const d = await repo();
      await releaseCommit(d);
      await writeFile(join(d, "plugin", "bin", file), text);
      git(d, "commit", "-qam", `change ${file}`);
      const r = check(d);
      expect([file, r.code, r.out.includes(says)]).toEqual([file, 1, true]);
    }
  });

  test("NOM-369: a Windows file stamped from other source bytes (a CRLF checkout) fails, naming it", async () => {
    const d = await repo();
    await releaseCommit(d, { winStamp: "1ud3xyl" });
    const r = check(d);
    expect(r.code).toBe(1);
    for (const n of ["nomo-windows-x86_64.exe", "nomo-desktop-windows-x86_64.exe"]) {
      expect(r.out).toContain(`plugin/bin/${n} does not carry the checked-out engine/'s stamp '${sourceStamp(d)}'`);
    }
  });

  test("NOM-368: a BUILD_STAMP that is not the checked-out engine/'s stamp fails, and so does a missing one", async () => {
    const d = await repo();
    await releaseCommit(d, { buildStamp: "1ud3xyl" });
    const r = check(d);
    expect([r.code, r.out.includes(`plugin/bin/BUILD_STAMP says '1ud3xyl', the checked-out engine/ stamps '${sourceStamp(d)}'`)]).toEqual([1, true]);
    // A release commit from before NOM-368 (no BUILD_STAMP) needs the release workflow again.
    const old = await repo();
    await releaseCommit(old);
    git(old, "rm", "-q", "--cached", "plugin/bin/BUILD_STAMP");
    git(old, "commit", "-qm", "no stamp");
    expect(check(old).out).toContain("plugin/bin/BUILD_STAMP is not committed");
  });

  test("NOM-341: the Mac app's sums must be one SHA-256 each for the dmg and the zip", async () => {
    const broken: [string, string][] = [
      ["no dmg line", `${"b".repeat(64)}  nomo-desktop-macos.zip\n`],
      ["a short sum", appSums("abc")],
      ["another name", appSums().replace("nomo-desktop-macos.zip", "Nomo Desktop.zip")],
      ["a third file", `${appSums()}${"c".repeat(64)}  extra.pkg\n`],
      ["empty", ""],
    ];
    for (const [what, text] of broken) {
      const d = await repo();
      await releaseCommit(d, { appSums: text });
      const r = check(d);
      expect([what, r.code, r.out.includes(`plugin/bin/${APP_SUMS} is not one SHA-256 each`)]).toEqual([what, 1, true]);
    }
    // Either order passes (shasum writes the order it was given).
    const d = await repo();
    await releaseCommit(d, { appSums: appSums().split("\n").reverse().join("\n").trimStart() + "\n" });
    expect(check(d).code).toBe(0);
  });

  test("NOM-341: a hand commit to plugin/bin after the binary commit fails, naming the file (e.g. app sums added or kept)", async () => {
    const d = await repo();
    await releaseCommit(d, { appSums: null });
    await writeFile(join(d, "plugin", "bin", APP_SUMS), appSums());
    git(d, "add", "-f", `plugin/bin/${APP_SUMS}`);
    git(d, "commit", "-qm", "sums by hand");
    const r = check(d);
    expect([r.code, r.out.includes(`plugin/bin changed after the binary commit`), r.out.includes(APP_SUMS)]).toEqual([1, true, true]);
  });

  test("NOM-341: a release without the Mac app (its signing failed) still passes, with a notice", async () => {
    const d = await repo();
    await releaseCommit(d, { appSums: null });
    const r = check(d);
    expect([r.code, r.out.includes("NOTICE: no plugin/bin/nomo-desktop-macos.sha256")]).toEqual([0, true]);
    const withApp = await repo();
    await releaseCommit(withApp);
    expect(check(withApp).out).not.toContain("NOTICE");
  });

  test("any file in plugin/bin beyond the five binaries, the hook launcher pair, SHA256SUMS, BUILD_STAMP and the app's sums fails", async () => {
    const d = await repo();
    await releaseCommit(d);
    await writeFile(join(d, "plugin", "bin", "helper.dylib"), "x");
    git(d, "add", "-f", "plugin/bin/helper.dylib");
    git(d, "commit", "-qm", "extra");
    const r = check(d);
    expect([r.code, r.out.includes("plugin/bin holds")]).toEqual([1, true]);
  });

  test("on macOS the binary must pass codesign --verify --strict, carry the expected Team ID and the hardened runtime", async () => {
    const mac = { NOMO_CHECK_OS: "Darwin" };
    const d = await repo();
    await releaseCommit(d);
    expect(check(d, mac).out).toContain(`signed by team ${TEAM} with the hardened runtime`);
    expect(check(d, mac).code).toBe(0);
    const broken: [string, Record<string, string>, string][] = [
      ["unsigned or altered", { STUB_VERIFY: "fail" }, "codesign --verify --strict fails"],
      ["another team", { STUB_TEAM: "OTHERTEAM9" }, `signed by team 'OTHERTEAM9', not '${TEAM}'`],
      ["no hardened runtime", { STUB_FLAGS: "0x0(none)" }, "not signed with the hardened runtime"],
      // No repository variable: the documented team (RELEASE.md) is expected.
      ["another team than the documented one", { NOMO_TEAM_ID: "" }, `signed by team '${TEAM}', not 'H79Y35YW74'`],
    ];
    for (const [what, env, says] of broken) {
      const r = check(d, { ...mac, ...env });
      expect([what, r.code, r.out.includes(says)]).toEqual([what, 1, true]);
    }
    expect(check(d, { ...mac, NOMO_TEAM_ID: "", STUB_TEAM: "H79Y35YW74" }).code).toBe(0);
    // Linux files are not signed: no codesign there.
    expect(check(d, { NOMO_CHECK_OS: "Linux", STUB_VERIFY: "fail", NOMO_TEAM_ID: "" }).out).not.toContain("codesign");
  });
});

describe("NOM-266: ci.yml skips plugin-bin-guard only for this repository's own release and main branches", () => {
  /** The guard job's `if:`, evaluated as GitHub would for one event (the expression is JavaScript-shaped). */
  const ifExpr = (/plugin-bin-guard:\n\s+if: \$\{\{ (.+) \}\}\n/.exec(readFileSync(join(REPO, ".github", "workflows", "ci.yml"), "utf8")) ?? [])[1]!;
  const runs = (github: Record<string, unknown>) =>
    new Function("github", "startsWith", `return (${ifExpr});`)(github, (a: string, b: string) => String(a ?? "").startsWith(b)) as boolean;
  const pr = (head_ref: string, fork: boolean) => ({
    event_name: "pull_request", head_ref, ref_name: "123/merge", repository: "KarrixLee/nomo",
    event: { pull_request: { head: { repo: { full_name: fork ? "someone/nomo" : "KarrixLee/nomo" } } } },
  });
  const push = (ref_name: string) => ({ event_name: "push", head_ref: "", ref_name, repository: "KarrixLee/nomo", event: {} });

  test("a fork's pull request from a branch named release/… or main is still guarded", () => {
    expect(ifExpr).toBeDefined();
    expect(runs(pr("release/2.5.5", true))).toBe(true);
    expect(runs(pr("main", true))).toBe(true);
  });
  test("this repository's own release/… and main are skipped, everything else is guarded", () => {
    expect(runs(pr("release/2.5.5", false))).toBe(false);
    expect(runs(pr("main", false))).toBe(false);
    expect(runs(push("release/2.5.5"))).toBe(false);
    expect(runs(push("main"))).toBe(false);
    expect(runs(pr("feature", false))).toBe(true);
    expect(runs(pr("feature", true))).toBe(true);
    expect(runs(push("dev"))).toBe(true);
  });
});

describe("ci.yml's plugin-bin-guard blames a pull request only for its own plugin/bin files", () => {
  const ci = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "ci.yml"), "utf8")) as {
    jobs: Record<string, { steps: { run?: string }[] }>;
  };
  const run = ci.jobs["plugin-bin-guard"]!.steps.find((s) => s.run)!.run!;

  /** release/x at `stale` (the event's base.sha), the PR branch cut there, then a release run's binaries commit
   *  on release/x; HEAD is GitHub's refs/pull/N/merge: the PR merged into release/x's new tip. */
  async function prMerge(prAddsBinary: boolean): Promise<{ d: string; stale: string }> {
    const d = await repo();
    git(d, "checkout", "-q", "-b", "release/x");
    const stale = git(d, "rev-parse", "HEAD");
    git(d, "checkout", "-q", "-b", "feature");
    await writeFile(join(d, "README.md"), "nomo feature\n");
    git(d, "add", "README.md");
    if (prAddsBinary) {
      await mkdir(join(d, "plugin", "bin"), { recursive: true });
      await writeFile(join(d, "plugin", "bin", "nomo-darwin"), engine(VERSION, true, "feature"));
      await chmod(join(d, "plugin", "bin", "nomo-darwin"), 0o755); // as a developer's build leaves it
      git(d, "add", "-f", "plugin/bin/nomo-darwin");
    }
    git(d, "commit", "-qm", "feature");
    git(d, "checkout", "-q", "release/x");
    await releaseCommit(d, { tag: "r1" });
    git(d, "checkout", "-q", "--detach");
    git(d, "merge", "-q", "--no-ff", "--no-edit", "-X", "theirs", "feature");
    return { d, stale };
  }
  const guard = (d: string, stale: string) => sh(d, ["/bin/bash", "-ec", run], { EVENT: "pull_request", PR_BASE: stale, BEFORE: "" });

  test("a stale base.sha with the binaries commit only on the base passes (#152)", async () => {
    const { d, stale } = await prMerge(false);
    expect(guard(d, stale)).toEqual({ code: 0, out: expect.stringContaining("no plugin/bin files") });
  });
  test("a pull request that adds a plugin/bin file still fails", async () => {
    const { d, stale } = await prMerge(true);
    expect(guard(d, stale)).toEqual({ code: 1, out: expect.stringContaining("plugin/bin/nomo-darwin") });
  });
});

describe("release.yml starts only on purpose: a manual run, or a push whose head commit has a `[release-build]` line", () => {
  const wf = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "release.yml"), "utf8")) as {
    jobs: Record<string, { if?: string; needs?: string | string[]; steps?: { id?: string; run?: string; env?: Record<string, string> }[] }>;
  };
  const expr = (s: string | undefined) => (/^\$\{\{ (.+) \}\}$/.exec(s ?? "") ?? [])[1]!;
  const evalIf = (s: string | undefined, github: Record<string, unknown>, needs: Record<string, unknown> = {}) =>
    new Function("github", "needs", "startsWith", `return (${expr(s)});`)(github, needs, (a: string, b: string) => String(a ?? "").startsWith(b)) as boolean;

  /** The whole decision for one event: the marker job's own `if:`, its shell step (run for real, with the
   *  message through env as the workflow passes it), then gate's `if:` on the marker's output. */
  async function starts(event_name: string, message: string, ref = "refs/heads/release/2.5.5"): Promise<boolean> {
    const github = { event_name, ref, event: { head_commit: { message } } };
    if (!evalIf(wf.jobs.marker!.if, github)) return false;
    const step = wf.jobs.marker!.steps!.find((s) => s.id === "check")!;
    expect(step.env).toEqual({ EVENT: "${{ github.event_name }}", MESSAGE: "${{ github.event.head_commit.message }}" });
    const d = await mkdtemp(join(tmpdir(), "nomo-release-marker-"));
    dirs.push(d);
    const out = join(d, "out");
    await writeFile(out, "");
    expect(sh(d, ["/bin/sh", "-ec", step.run!], { EVENT: event_name, MESSAGE: message, GITHUB_OUTPUT: out }).code).toBe(0);
    const go = /^go=(.*)$/m.exec(await readFile(out, "utf8"))?.[1] ?? "";
    return evalIf(wf.jobs.gate!.if, github, { marker: { outputs: { go } } });
  }

  test("NOM-368 M4: the commit job attests the five binaries (action pinned by commit) before it commits them", () => {
    const commit = wf.jobs.commit as unknown as { permissions: Record<string, string>; steps: { name?: string; uses?: string; with?: Record<string, string> }[] };
    expect(commit.permissions).toEqual({ contents: "write", "id-token": "write", attestations: "write" });
    const names = commit.steps.map((s) => s.name ?? s.uses ?? "");
    const at = commit.steps.findIndex((s) => s.uses?.startsWith("actions/attest-build-provenance@"));
    expect(commit.steps[at]!.uses).toMatch(/^actions\/attest-build-provenance@[0-9a-f]{40}$/);
    expect(commit.steps[at]!.with!["subject-path"]!.trim().split("\n").sort()).toEqual(NAMES.map((n) => `plugin/bin/${n}`).sort());
    // NOM-341: the Mac app's zip and dmg in a step of their own, only when the committed leg made the app, so a
    // failed app never stops the engines' attestation; also before the commit.
    const appAt = commit.steps.findIndex((s) => s.name === "build provenance attestation (Mac app)");
    const app = commit.steps[appAt] as { if?: string; uses?: string; with?: Record<string, string> };
    expect(app.uses).toBe(commit.steps[at]!.uses);
    expect(app.if).toBe("${{ steps.sums.outputs.app == 'true' }}"); // continue-on-error: see NOM-341's commit-job tests
    expect(app.with!["subject-path"]!.trim().split("\n").sort()).toEqual(["artifacts/nomo-desktop-macos/nomo-desktop-macos.dmg", "artifacts/nomo-desktop-macos/nomo-desktop-macos.zip"]);
    expect(appAt).toBeGreaterThan(names.indexOf("SHA256SUMS and BUILD_STAMP"));
    expect(appAt).toBeLessThan(names.indexOf("commit"));
    expect(at).toBeGreaterThan(names.indexOf("SHA256SUMS and BUILD_STAMP"));
    expect(at).toBeLessThan(names.indexOf("commit"));
  });

  // NOM-341: the Windows installer is optional. Built after the core files, checked and attested in steps of its own.
  type Step = { name?: string; id?: string; if?: string; uses?: string; run?: string; with?: Record<string, string>; "continue-on-error"?: boolean; "timeout-minutes"?: number };
  const commitSteps = () => (wf.jobs.commit as unknown as { steps: Step[] }).steps;
  const SETUP_DIR = "artifacts/nomo-desktop-setup-windows-x86_64";
  /** release.yml's "Windows installer" step, run for real in a stand-in checkout; its exit code and outputs. */
  async function installerCheck(artifact: "none" | "good" | "bad"): Promise<{ code: number; outputs: string; summary: string }> {
    const step = commitSteps().find((s) => s.id === "installer")!;
    const d = await mkdtemp(join(tmpdir(), "nomo-release-installer-"));
    dirs.push(d);
    if (artifact !== "none") {
      await mkdir(join(d, SETUP_DIR), { recursive: true });
      const exe = `Nomo-Setup-${VERSION}.exe`;
      await writeFile(join(d, SETUP_DIR, exe), "MZ setup");
      const sum = sh(join(d, SETUP_DIR), ["sh", "-c", `shasum -a 256 ${exe} 2>/dev/null || sha256sum ${exe}`]).out.trim();
      await writeFile(join(d, SETUP_DIR, "nomo-desktop-setup-windows-x86_64.sha256"), `${sum}\n`);
      if (artifact === "bad") await writeFile(join(d, SETUP_DIR, exe), "MZ tampered");
    }
    const [outputs, summary] = [join(d, "out"), join(d, "summary")];
    await writeFile(outputs, "");
    await writeFile(summary, "");
    // sha256sum stands in for coreutils' on a Mac (the runner is Linux).
    await mkdir(join(d, "path"));
    await executable(join(d, "path", "sha256sum"), '#!/bin/sh\nexec shasum -a 256 "$@"\n');
    const path = process.platform === "darwin" ? `${join(d, "path")}:${process.env.PATH}` : process.env.PATH!;
    const { code } = sh(d, ["bash", "-e", "-c", step.run!], { GITHUB_OUTPUT: outputs, GITHUB_STEP_SUMMARY: summary, PATH: path });
    return { code, outputs: await readFile(outputs, "utf8"), summary: await readFile(summary, "utf8") };
  }

  test("NOM-341: installer failed → core binaries still committed", async () => {
    const steps = commitSteps();
    const names = steps.map((s) => s.name ?? s.uses ?? "");
    // The core steps never look at the installer and never wait on it.
    for (const core of ["SHA256SUMS and BUILD_STAMP", "commit"]) {
      const s = steps[names.indexOf(core)]!;
      expect(s.if).toBeUndefined();
      expect(s.run).not.toContain("setup");
    }
    const coreAttest = steps.find((s) => s.uses?.startsWith("actions/attest-build-provenance@") && !s.if)!;
    expect(coreAttest.with!["subject-path"]).not.toContain("setup");
    // The installer's own steps cannot fail the job, and sit between the core attestation and the commit.
    const check = steps.findIndex((s) => s.id === "installer");
    const attest = steps.findIndex((s) => s.name === "build provenance attestation (Windows installer)");
    for (const i of [check, attest]) {
      expect(steps[i]!["continue-on-error"]).toBe(true);
      expect(i).toBeGreaterThan(steps.indexOf(coreAttest));
      expect(i).toBeLessThan(names.indexOf("commit"));
    }
    // No installer artifact (release-build.yml's installer steps failed): exit 0, a warning, nothing to attest.
    const none = await installerCheck("none");
    expect(none.code).toBe(0);
    expect(none.outputs).not.toContain("ok=true");
    expect(none.summary).toContain("No Windows installer");
    // A broken one fails only its own (continue-on-error) step, and is not attested.
    const bad = await installerCheck("bad");
    expect(bad.code).not.toBe(0);
    expect(bad.outputs).not.toContain("ok=true");
    // release-build.yml: the installer is built, tested and uploaded after every core upload, on a 10-minute clock,
    // never able to fail the job, and uploaded only when its test passed.
    const rb = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "release-build.yml"), "utf8")) as { jobs: Record<string, { steps: Step[] }> };
    const win = Object.values(rb.jobs).find((j) => j.steps.some((s) => s.id === "installer"))!.steps;
    const uploads = win.map((s, i) => [s, i] as const).filter(([s]) => s.uses?.startsWith("actions/upload-artifact@"));
    const setupUpload = uploads.find(([s]) => s.with!.name === "nomo-desktop-setup-windows-x86_64")!;
    const lastCore = Math.max(...uploads.filter(([s]) => s !== setupUpload[0]).map(([, i]) => i));
    for (const id of ["installer", "installer-test"]) {
      const i = win.findIndex((s) => s.id === id);
      expect(i).toBeGreaterThan(lastCore);
      expect(win[i]!["continue-on-error"]).toBe(true);
      expect(win[i]!["timeout-minutes"]).toBe(10);
    }
    expect(setupUpload[0].if).toBe("${{ steps.installer-test.outcome == 'success' }}");
    expect(setupUpload[0]["continue-on-error"]).toBe(true);
    expect(win.find((s) => s.name === "no installer")!.run).toContain("::warning");
  });

  test("NOM-341: a [spec-gate] run still fails without the installer (ci.yml's optional-artifacts)", () => {
    type Job = { needs?: string; strategy?: { matrix?: { artifact?: string[] } }; steps: Step[] };
    const ci = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "ci.yml"), "utf8")) as { jobs: Record<string, Job> };
    const job = ci.jobs["optional-artifacts"]!;
    expect(job.needs).toBe("release-build-dry-run");
    expect(job.strategy!.matrix!.artifact).toContain("nomo-desktop-setup-windows-x86_64");
    const dl = job.steps.find((s) => s.uses?.startsWith("actions/download-artifact@"))!;
    expect(dl.uses).toMatch(/^actions\/download-artifact@[0-9a-f]{40}$/);
    expect(dl.with!.name).toBe("${{ matrix.artifact }}");
    expect(job.steps.some((s) => s["continue-on-error"])).toBe(false);
  });

  test("NOM-341: installer present → checked + attested", async () => {
    const good = await installerCheck("good");
    expect(good.code).toBe(0);
    expect(good.outputs).toContain("ok=true");
    expect(good.summary).toContain("Windows installer:");
    const attest = commitSteps().find((s) => s.name === "build provenance attestation (Windows installer)")!;
    expect(attest.uses).toMatch(/^actions\/attest-build-provenance@[0-9a-f]{40}$/);
    expect(attest.with!["subject-path"]).toBe(`${SETUP_DIR}/Nomo-Setup-*.exe`);
    // Its `if:` with the check's output and GitHub's hashFiles stood in: attested only when checked and present.
    const runIf = (ok: string, present: boolean) =>
      new Function("steps", "hashFiles", `return (${expr(attest.if)});`)({ installer: { outputs: { ok } } }, () => (present ? "abc" : "")) as boolean;
    expect(runIf("true", true)).toBe(true);
    expect(runIf("", true)).toBe(false);
    expect(runIf("true", false)).toBe(false);
  });
  test("gate needs the marker job, and every later job needs gate", () => {
    expect(wf.jobs.gate!.needs).toBe("marker");
    expect(wf.jobs.build!.needs).toBe("gate");
  });
  test("a subject that only mentions the marker starts nothing (bfe2a0ca's shape)", async () => {
    expect(await starts("push", "ci(release): also start on a push whose head commit says [release-build]")).toBe(false);
    expect(await starts("push", "release: build engine binaries\n\nsee [release-build] in RELEASE.md")).toBe(false);
    expect(await starts("push", "release: build engine binaries\n\n [release-build]")).toBe(false);
    expect(await starts("push", "plain commit")).toBe(false);
  });
  test("the marker on a line of its own starts it (RELEASE.md's command), and so does a manual run", async () => {
    expect(await starts("push", "release: build engine binaries\n\n[release-build]")).toBe(true);
    expect(await starts("workflow_dispatch", "")).toBe(true);
  });
  test("never off a release/* branch, marker or not", async () => {
    expect(await starts("push", "x\n\n[release-build]", "refs/heads/dev")).toBe(false);
    expect(await starts("workflow_dispatch", "", "refs/heads/main")).toBe(false);
  });
  test("RELEASE.md's command puts the marker on its own line", () => {
    expect(readFileSync(join(REPO, "RELEASE.md"), "utf8")).toContain('git commit --allow-empty -m "release: build engine binaries" -m "[release-build]"');
  });
});

describe("NOM-341: release.yml's commit job takes the Mac app only from the leg whose nomo-darwin it commits, and ships the engines without it", () => {
  const wf = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "release.yml"), "utf8")) as {
    jobs: Record<string, { steps: { name?: string; run?: string }[] }>;
  };
  const step = wf.jobs.commit!.steps.find((s) => s.name === "SHA256SUMS and BUILD_STAMP")!;

  /** The step as the commit job runs it (`bash -e`), on stand-in artifacts: `legs` signed nomo-darwin, `appLegs` also
   *  made the app. The app zip's inner nomo is `inner` (default: that leg's nomo-darwin); `tamper` changes the dmg
   *  after its sum was taken; `stale` commits an earlier release's app sums first. */
  async function run(legs: string[], appLegs: string[], opts: { inner?: string; tamper?: boolean; stale?: boolean } = {}) {
    const d = await repo();
    await executable(join(d, "tools", "check-release-binary.sh"), readFileSync(join(REPO, "tools", "check-release-binary.sh")));
    if (opts.stale) {
      await mkdir(join(d, "plugin", "bin"), { recursive: true });
      await writeFile(join(d, "plugin", "bin", APP_SUMS), appSums());
      git(d, "add", "-f", `plugin/bin/${APP_SUMS}`);
      git(d, "commit", "-qm", "an earlier release");
    }
    await mkdir(join(d, "artifacts"));
    const stamp = sourceStamp(d);
    const sum = (dir: string, files: string[]) =>
      sh(dir, ["/bin/sh", "-c", `(command -v sha256sum >/dev/null && sha256sum ${files.join(" ")}) || shasum -a 256 ${files.join(" ")}`]).out;
    for (const n of NAMES.filter((n) => n !== "nomo-darwin")) {
      await mkdir(join(d, "artifacts", n));
      await writeFile(join(d, "artifacts", n, n), engine(VERSION, false, n, stamp));
      await writeFile(join(d, "artifacts", n, `${n}.sha256`), sum(join(d, "artifacts", n), [n]));
    }
    for (const leg of legs) {
      const a = join(d, "artifacts", `nomo-darwin-signed-on-${leg}`);
      await mkdir(a);
      await writeFile(join(a, "nomo-darwin"), engine(VERSION, false, `nomo-darwin ${leg}`, stamp));
      await writeFile(join(a, "nomo-darwin.sha256"), sum(a, ["nomo-darwin"]));
    }
    for (const leg of appLegs) {
      const a = join(d, "artifacts", `nomo-desktop-macos-signed-on-${leg}`);
      const macos = join(a, "app", "Nomo.app", "Contents", "MacOS");
      await mkdir(macos, { recursive: true });
      await writeFile(join(macos, "nomo"), opts.inner ?? engine(VERSION, false, `nomo-darwin ${leg}`, stamp));
      expect(sh(join(a, "app"), ["zip", "-q", "-r", "../nomo-desktop-macos.zip", "Nomo.app"]).code).toBe(0);
      await rm(join(a, "app"), { recursive: true });
      await writeFile(join(a, "nomo-desktop-macos.dmg"), `dmg ${leg}`);
      await writeFile(join(a, APP_SUMS), sum(a, ["nomo-desktop-macos.zip", "nomo-desktop-macos.dmg"]));
      if (opts.tamper) await writeFile(join(a, "nomo-desktop-macos.dmg"), "other bytes");
    }
    const output = join(d, "github-output");
    const summary = join(d, "github-summary");
    await writeFile(output, "");
    await writeFile(summary, "");
    const r = sh(d, ["bash", "--noprofile", "--norc", "-e", "-c", step.run!], { GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary });
    const sums = await readFile(join(d, "plugin", "bin", APP_SUMS), "utf8").catch(() => null);
    return { ...r, d, app: (await readFile(output, "utf8")).includes("app=true"), summary: await readFile(summary, "utf8"), sums };
  }

  // F2 (NOM-231) on the sign runner: no build output may run there before or while a signing secret exists. An
  // ALLOWLIST, not a search for "runs a build file" (`./x --version`, `x version`, `$(…)` all slip past one): every
  // step up to the app's cleanup is exactly one of these, with exactly these script lines, and no step after them,
  // and nothing at job level, names `secrets` in any form (`secrets.X`, `secrets['X']`, `toJSON(secrets)`).
  type SignStep = { name?: string; id?: string; run?: string; uses?: string; if?: string; env?: Record<string, string>; with?: Record<string, string>; "continue-on-error"?: boolean; "timeout-minutes"?: number };
  type SignJob = { env?: unknown; steps: SignStep[] } & Record<string, unknown>;
  const decode = [
    "umask 077",
    'export MACOS_CERT_P12_PATH="$RUNNER_TEMP/cert.p12" NOTARY_KEY_PATH="$RUNNER_TEMP/AuthKey.p8"',
    'export NOMO_KEYCHAIN="$RUNNER_TEMP/nomo-sign.keychain-db"',
    `trap 'rm -f "$MACOS_CERT_P12_PATH" "$NOTARY_KEY_PATH"' EXIT`,
    `printf '%s' "$MACOS_CERT_P12_BASE64" | base64 --decode >"$MACOS_CERT_P12_PATH"`,
    `printf '%s' "$NOTARY_KEY_P8_BASE64" | base64 --decode >"$NOTARY_KEY_PATH"`,
    "unset MACOS_CERT_P12_BASE64 NOTARY_KEY_P8_BASE64",
  ];
  const cleanup = ['security delete-keychain "$RUNNER_TEMP/nomo-sign.keychain-db" 2>/dev/null || true', 'rm -f "$RUNNER_TEMP/cert.p12" "$RUNNER_TEMP/AuthKey.p8"'];
  const SECRET_PREFIX: [string, string[]][] = [
    ["actions/checkout", []],
    ["actions/download-artifact nomo-darwin-unsigned", []],
    ["verify the build's checksums", ["cd unsigned && shasum -a 256 -c nomo-darwin-unsigned.sha256"]],
    ["lipo, sign, notarise", [...decode, "tools/sign-macos.sh sign unsigned/nomo-darwin-arm64 unsigned/nomo-darwin-x86_64 out/nomo-darwin"]],
    ["delete the keychain and key files", cleanup],
    ["Nomo.app and dmg (sign, notarise, staple)", [...decode, "tools/sign-macos.sh app unsigned/nomo-desktop-macos-unsigned.zip out/nomo-darwin installer/macos/dmg-layout out-app"]],
    ["delete the keychain and key files (app)", cleanup],
  ];
  const SECRET = /\bsecrets\b/;
  function f2Problems(job: SignJob): string[] {
    const problems: string[] = [];
    if (job.env !== undefined) problems.push("the sign job has a job-level env:");
    const { steps, ...rest } = job;
    if (SECRET.test(JSON.stringify(rest))) problems.push("the sign job names secrets outside its steps");
    SECRET_PREFIX.forEach(([key, lines], i) => {
      const s = steps[i];
      const got = s ? (s.name ?? `${s.uses?.split("@")[0]} ${s.with?.name ?? ""}`.trim()) : "(none)";
      if (got !== key) return problems.push(`step ${i} is '${got}', not '${key}'`);
      const run = (s!.run ?? "").split("\n").map((l) => l.trim()).filter(Boolean);
      if (JSON.stringify(run) !== JSON.stringify(lines)) problems.push(`step '${key}' runs ${JSON.stringify(run)}`);
    });
    for (const i of [4, 6]) if (steps[i]?.if !== "${{ always() }}") problems.push(`step ${i} (a cleanup) is not always()`);
    steps.slice(SECRET_PREFIX.length).forEach((s, i) => {
      if (SECRET.test(JSON.stringify(s))) problems.push(`step ${SECRET_PREFIX.length + i} ('${s.name ?? s.uses}') names secrets after the cleanups`);
    });
    return problems;
  }
  const signJob = () => structuredClone(wf.jobs.sign) as unknown as SignJob;

  test("F2: the sign job's steps up to the app's cleanup are exactly the allowlist, and no secret is named after them", () => {
    expect(f2Problems(signJob())).toEqual([]);
  });
  test("F2: build output run before or between the secret steps, or a secret named elsewhere, fails", () => {
    const mutations: [string, (j: SignJob) => void][] = [
      // The reviewer's two: an allowed step that also runs a build file, and a new step running one without dashes.
      ["./x --version in an allowed step", (j) => { j.steps[2]!.run = `${j.steps[2]!.run}\ncd unsigned && ./nomo-darwin-arm64 --version\n`; }],
      ["a new step running `x version`", (j) => { j.steps.splice(3, 0, { name: "peek", run: "unsigned/nomo-darwin-arm64 version" }); }],
      ["toJSON(secrets) in a later step", (j) => { j.steps.at(-1)!.env = { ALL: "${{ toJSON(secrets) }}" }; }],
      ["secrets['X'] in a later step", (j) => { j.steps.at(-2)!.run = "echo ${{ secrets['NOTARY_KEY_ID'] }}"; }],
      ["a job-level env", (j) => { j.env = { K: "${{ secrets.NOTARY_KEY_P8_BASE64 }}" }; }],
      ["the app step moved after the check", (j) => { const app = j.steps.splice(5, 2); j.steps.splice(j.steps.findIndex((s) => s.name === "check") + 1, 0, ...app); }],
      ["a cleanup that is not always()", (j) => { delete j.steps[4]!.if; }],
    ];
    for (const [what, mutate] of mutations) {
      const j = signJob();
      mutate(j);
      expect([what, f2Problems(j).length > 0]).toEqual([what, true]);
    }
  });
  test("no app step can fail the leg, a hung notarisation is bounded, and the engine's upload is no app step", () => {
    const sign = signJob().steps;
    const appSteps = sign.filter((s) => s.id === "app" || s.id === "app-check" || s.with?.name === "nomo-desktop-macos-signed-on-${{ matrix.leg }}");
    expect(appSteps.length).toBe(3);
    for (const s of appSteps) expect([s.id ?? s.with?.name, s["continue-on-error"]]).toEqual([s.id ?? s.with?.name, true]);
    expect(sign.find((s) => s.id === "app")!["timeout-minutes"]).toBe(60);
    const check = sign.findIndex((s) => s.name === "check");
    const core = sign.findIndex((s) => s.with?.name === "nomo-darwin-signed-on-${{ matrix.leg }}");
    expect([check > SECRET_PREFIX.length - 1, core > check, sign[core]!["continue-on-error"]]).toEqual([true, true, undefined]);
  });
  test("only the Intel leg signed: its nomo-darwin and its app's sums are taken", async () => {
    expect(step.run).toBeDefined();
    const r = await run(["x86_64"], ["x86_64"]);
    expect([r.code, r.out.includes("signed on the x86_64 runner"), r.app]).toEqual([0, true, true]);
    expect(r.sums).toBe(await readFile(join(r.d, "artifacts", "nomo-desktop-macos", APP_SUMS), "utf8"));
    expect(await readFile(join(r.d, "plugin", "bin", "nomo-darwin"), "utf8")).toContain("nomo-darwin x86_64");
  });
  test("both legs made everything: the arm64 leg's engine and app", async () => {
    const r = await run(["arm64", "x86_64"], ["arm64", "x86_64"]);
    expect([r.code, r.out.includes("signed on the arm64 runner"), r.app]).toEqual([0, true, true]);
    expect(r.sums).toContain(sum256(await readFile(join(r.d, "artifacts", "nomo-desktop-macos", "nomo-desktop-macos.dmg"))));
    expect(await readFile(join(r.d, "artifacts", "nomo-desktop-macos", "nomo-desktop-macos.dmg"), "utf8")).toBe("dmg arm64");
  });
  test("the app failed on the committed leg: the engines are still committed, with a warning and no app sums, and the other leg's app is never used", async () => {
    const r = await run(["arm64", "x86_64"], ["x86_64"]);
    expect([r.code, r.out.includes("signed on the arm64 runner"), r.app, r.sums]).toEqual([0, true, false, null]);
    expect(r.out).toContain("::warning title=No Mac app in this release::No signed Nomo.app from the arm64 sign leg");
    expect(r.summary).toContain("> [!WARNING]");
    for (const n of NAMES) expect((await readFile(join(r.d, "plugin", "bin", n), "utf8")).length).toBeGreaterThan(0);
  });
  test("no app: an earlier release's app sums are removed, never shipped beside new engines", async () => {
    const r = await run(["arm64"], [], { stale: true });
    expect([r.code, r.app, r.sums]).toEqual([0, false, null]);
    expect(git(r.d, "diff", "--cached", "--name-status")).toBe(`D\tplugin/bin/${APP_SUMS}`);
  });
  test("an app whose nomo is not the committed nomo-darwin fails", async () => {
    expect((await run(["arm64"], ["arm64"], { inner: "#!/bin/sh\n# another build\n" })).code).not.toBe(0);
  });
  test("a dmg or zip that does not match the leg's sums fails", async () => {
    expect((await run(["arm64"], ["arm64"], { tamper: true })).code).not.toBe(0);
  });

  // The Mac app's attestation and upload are optional too: neither can stop the engines' attestation or commit,
  // and an app that is not attested is not shipped (its sums never reach the binary commit).
  const commitSteps = wf.jobs.commit!.steps as { name?: string; id?: string; if?: string; uses?: string; run?: string; "continue-on-error"?: boolean }[];
  const byName = (n: string) => commitSteps.find((s) => s.name === n)!;
  /** After the sums step (`stale`: an earlier release's sums are tracked), the app attestation ends `outcome`:
   *  the drop step runs when release.yml's `if` says so, then the real commit step pushes to a stand-in origin. */
  async function commitAfter(outcome: "success" | "failure", stale = false) {
    const r = await run(["arm64"], ["arm64"], { stale });
    expect([r.code, r.app]).toEqual([0, true]);
    const drop = byName("drop the Mac app if not attested");
    expect(drop.if).toBe("${{ steps.sums.outputs.app == 'true' && steps.app-attest.outcome != 'success' }}");
    const summary = join(r.d, "github-summary");
    let out = "";
    if (outcome !== "success") {
      const d = sh(r.d, ["bash", "--noprofile", "--norc", "-e", "-c", drop.run!], { GITHUB_STEP_SUMMARY: summary });
      expect(d.code).toBe(0);
      out = d.out;
    }
    const origin = join(r.d, "origin.git");
    git(r.d, "init", "-q", "--bare", origin);
    git(r.d, "remote", "add", "origin", origin);
    const c = sh(r.d, ["bash", "--noprofile", "--norc", "-e", "-c", byName("commit").run!], { GITHUB_REF_NAME: "release/2.5.8" });
    expect(c.code).toBe(0);
    const shipped = git(origin, "ls-tree", "--name-only", "release/2.5.8", "plugin/bin/").split("\n");
    return { out, shipped, summary: await readFile(summary, "utf8") };
  }
  test("the app attestation fails: the engines are committed, the app's sums are not, with a warning", async () => {
    const r = await commitAfter("failure");
    for (const n of [...NAMES, "SHA256SUMS", "BUILD_STAMP"]) expect(r.shipped).toContain(`plugin/bin/${n}`);
    expect(r.shipped).not.toContain(`plugin/bin/${APP_SUMS}`);
    expect(r.out).toContain("::warning title=Mac app not attested::Mac app built but not attested; not shipped in this release.");
    expect(r.summary).toContain("> Mac app built but not attested; not shipped in this release.");
  });
  test("the app attestation fails after an earlier release shipped app sums: those are removed too", async () => {
    expect((await commitAfter("failure", true)).shipped).not.toContain(`plugin/bin/${APP_SUMS}`);
  });
  test("the app attested: its sums are committed beside the engines", async () => {
    expect((await commitAfter("success")).shipped).toContain(`plugin/bin/${APP_SUMS}`);
  });
  test("no app step can stop the engines: core attestation first and unconditional, app steps continue-on-error, commit unconditional", () => {
    const i = (n: string) => commitSteps.findIndex((s) => s.name === n);
    const core = i("build provenance attestation");
    const attest = commitSteps[i("build provenance attestation (Mac app)")]!;
    const upload = commitSteps.find((s) => s.uses?.startsWith("actions/upload-artifact@") && s.if?.includes("app-attest"))!;
    expect([attest.id, attest["continue-on-error"], upload.if, upload["continue-on-error"]]).toEqual(["app-attest", true, "${{ steps.app-attest.outcome == 'success' }}", true]);
    expect([commitSteps[core]!.if, byName("commit").if]).toEqual([undefined, undefined]);
    expect(core).toBeLessThan(i("build provenance attestation (Mac app)"));
    expect(i("build provenance attestation (Mac app)")).toBeLessThan(i("drop the Mac app if not attested"));
    expect(i("drop the Mac app if not attested")).toBeLessThan(i("commit"));
    expect(commitSteps.indexOf(upload)).toBeLessThan(i("commit"));
    // Only the sums step and the drop step (plain shell, no network) may fail the job after the sums step without
    // continue-on-error, besides the engines' own attestation and the commit.
    const after = commitSteps.slice(i("SHA256SUMS and BUILD_STAMP") + 1);
    const hard = after.filter((s) => !s["continue-on-error"]).map((s) => s.name ?? s.uses);
    expect(hard).toEqual(["build provenance attestation", "drop the Mac app if not attested", "commit"]);
  });
});
describe("NOM-341: a [spec-gate] run still fails without the Mac app (ci.yml's optional-artifacts)", () => {
  type Step = { uses?: string; with?: Record<string, string>; "continue-on-error"?: boolean };
  type Job = { needs?: string; strategy?: { matrix?: { artifact?: string[] } }; steps: Step[] };
  test("the dry run's Mac app artifact is in the list, downloaded by name (missing fails natively)", () => {
    const ci = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "ci.yml"), "utf8")) as { jobs: Record<string, Job> };
    const build = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "release-build.yml"), "utf8")) as { jobs: Record<string, Job> };
    const job = ci.jobs["optional-artifacts"]!;
    expect(job.needs).toBe("release-build-dry-run");
    expect(job.strategy!.matrix!.artifact).toContain("nomo-desktop-macos-adhoc");
    expect(build.jobs["macos-app-dry-run"]!.steps.some((s) => s.with?.name === "nomo-desktop-macos-adhoc")).toBe(true);
    const dl = job.steps.find((s) => s.uses?.startsWith("actions/download-artifact@"))!;
    expect(dl.uses).toMatch(/^actions\/download-artifact@[0-9a-f]{40}$/);
    expect(dl.with!.name).toBe("${{ matrix.artifact }}");
    expect(job.steps.some((s) => s["continue-on-error"])).toBe(false);
  });
});

describe("NOM-398: the dmg window is laid out in its own job, from pinned and committed inputs, and the sign job takes only two plain files", () => {
  type Step = { name?: string; uses?: string; run?: string; with?: Record<string, string> };
  type Job = { steps: Step[] };
  const dir = join(REPO, "installer", "macos");
  test("dmgbuild and its two libraries: wheels pinned by version and SHA-256, nothing else", () => {
    const lines = readFileSync(join(dir, "requirements.txt"), "utf8").split("\n").filter((l) => l.trim() && !l.startsWith("#"));
    expect(lines.map((l) => l.split("==")[0])).toEqual(["dmgbuild", "ds-store", "mac-alias"]);
    for (const l of lines) expect(l).toMatch(/^[a-z-]+==[0-9.]+ --hash=sha256:[0-9a-f]{64}$/);
    expect(readFileSync(join(dir, "layout.sh"), "utf8")).toContain("uv pip install -q --no-config --require-hashes --only-binary :all: --no-deps -r");
  });
  test("the background is 600 x 400 pt, at 1x and 2x", () => {
    // A PNG's IHDR: width and height, big-endian, at bytes 16 and 20.
    const size = (f: string) => { const b = readFileSync(join(dir, f)); return [b.readUInt32BE(16), b.readUInt32BE(20)]; };
    expect(size("background.png")).toEqual([600, 400]);
    expect(size("background@2x.png")).toEqual([1200, 800]);
  });
  test("the layout is committed: two plain files the sign job takes from its own checkout", () => {
    const committed = join(dir, "dmg-layout");
    expect(readdirSync(committed).sort()).toEqual(["DS_Store", "background.tiff"]);
    const ds = readFileSync(join(committed, "DS_Store"));
    const tiff = readFileSync(join(committed, "background.tiff"));
    expect(ds.subarray(0, 8)).toEqual(Buffer.from("\0\0\0\x01Bud1", "binary"));
    expect(["MM\0*", "II*\0"]).toContain(tiff.subarray(0, 4).toString("binary"));
    // Under sign-macos.sh's caps.
    expect([ds.length <= 65536, tiff.length <= 4194304]).toEqual([true, true]);
    const release = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "release.yml"), "utf8")) as { jobs: Record<string, Job> };
    const sign = release.jobs.sign!.steps;
    expect(sign[0]!.with!["sparse-checkout"]!.trim().split("\n")).toEqual(["tools", "plugin/.claude-plugin", "installer/macos/dmg-layout"]);
    expect(JSON.stringify(sign)).not.toMatch(/nomo-dmg-layout|setup-uv|dmgbuild|python|\buv\b/);
  });
  test("dmgbuild runs only in the dmg-layout check, which no release job needs; release-guard keeps Python out of secret jobs", () => {
    const check = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "dmg-layout.yml"), "utf8")) as { on: Record<string, { paths?: string[] }>; jobs: Record<string, Job> };
    expect(check.on.pull_request!.paths).toContain("installer/macos/**");
    expect(Object.keys(check.on).sort()).toEqual(["pull_request", "workflow_call"]);
    const steps = check.jobs.check!.steps;
    // hdiutil can hang: both macOS jobs that make an image are capped.
    expect((check.jobs.check as Job & { "timeout-minutes"?: number })["timeout-minutes"]).toBe(20);
    expect(steps.map((s) => s.name ?? s.uses!.split("@")[0])).toEqual(["actions/checkout", "astral-sh/setup-uv", "regenerate and compare"]);
    expect(steps[1]!.uses).toMatch(/^astral-sh\/setup-uv@[0-9a-f]{40}$/);
    expect(steps[2]!.run!.trim()).toBe('installer/macos/layout.sh "$RUNNER_TEMP/dmg-layout" installer/macos/dmg-layout');
    type Called = Partial<Job> & { uses?: string; if?: string; needs?: string | string[] };
    const build = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "release-build.yml"), "utf8")) as { jobs: Record<string, Called> };
    // In the dry run only (release.yml passes app-dry-run false), and needed by nothing.
    expect(build.jobs["dmg-layout"]).toEqual({ if: "${{ inputs.app-dry-run }}", uses: "./.github/workflows/dmg-layout.yml" });
    for (const job of Object.values(build.jobs)) expect([job.needs ?? []].flat()).not.toContain("dmg-layout");
    expect((build.jobs["macos-app-dry-run"] as Called & { "timeout-minutes"?: number })["timeout-minutes"]).toBe(20);
    for (const name of ["macos", "macos-app-dry-run"]) expect(JSON.stringify(build.jobs[name])).not.toMatch(/setup-uv|layout\.sh|dmgbuild|python|\buv\b/);
    const guard = readFileSync(join(REPO, ".github", "workflows", "ci.yml"), "utf8");
    expect(guard).toContain("|uv|python|dmgbuild|layout\\.sh|check-layout|render-background|requirements\\.txt|");
    // The CI check also proves its comparison refuses a DS_Store that only decodes the same (an extra alias tag,
    // bytes in unused space): check-layout-test.py, run by layout.sh when it compares.
    expect(readFileSync(join(dir, "layout.sh"), "utf8")).toContain(`"$WORK/venv/bin/python" -I "$HERE/check-layout-test.py" "$2"`);
  });

  // ci.yml's release-guard step, run on copies of the files it reads: it passes on this tree, and fails when a
  // secret reaches dmg-layout.yml, Python reaches the sign job's script, or a layout tool reaches a secret job.
  test.each([
    ["this tree", async () => {}, 0],
    ["dmg-layout.yml naming a secret", async (d: string) => {
      const f = join(d, ".github", "workflows", "dmg-layout.yml");
      await writeFile(f, (await readFile(f, "utf8")).replace("enable-cache: \"false\"", "enable-cache: \"false\"\n          token: ${{ secrets.X }}"));
    }, 1],
    ["sign-macos.sh running python", async (d: string) => {
      const f = join(d, "tools", "sign-macos.sh");
      await writeFile(f, (await readFile(f, "utf8")).replace("make_dmg() {\n", "make_dmg() {\n  python3 -c 1\n"));
    }, 1],
    ["sign-macos.sh running uv", async (d: string) => {
      const f = join(d, "tools", "sign-macos.sh");
      await writeFile(f, (await readFile(f, "utf8")).replace("make_dmg() {\n", "make_dmg() {\n  uv run x\n"));
    }, 1],
    ["sign-macos.sh running node", async (d: string) => {
      const f = join(d, "tools", "sign-macos.sh");
      await writeFile(f, (await readFile(f, "utf8")).replace("make_dmg() {\n", "make_dmg() {\n  node -e 1\n"));
    }, 1],
    ["sign-macos.sh running brew", async (d: string) => {
      const f = join(d, "tools", "sign-macos.sh");
      await writeFile(f, (await readFile(f, "utf8")).replace("make_dmg() {\n", "make_dmg() {\n  brew install x\n"));
    }, 1],
    ["the sign job running render-background.sh", async (d: string) => {
      const f = join(d, ".github", "workflows", "release.yml");
      await writeFile(f, (await readFile(f, "utf8")).replace("cd unsigned && shasum -a 256 -c nomo-darwin-unsigned.sha256", "cd unsigned && shasum -a 256 -c nomo-darwin-unsigned.sha256 && installer/macos/render-background.sh"));
    }, 1],
  ])("release-guard: %s", async (_what, mutate, code) => {
    const ci = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "ci.yml"), "utf8")) as { jobs: Record<string, Job> };
    const run = ci.jobs["release-guard"]!.steps.find((s) => s.name === "no secrets where release code is built")!.run!;
    const d = await mkdtemp(join(tmpdir(), "nomo-release-guard-"));
    dirs.push(d);
    await mkdir(join(d, ".github", "workflows"), { recursive: true });
    await mkdir(join(d, "tools"));
    for (const f of ["release-build.yml", "dmg-layout.yml", "release.yml"]) await copyFile(join(REPO, ".github", "workflows", f), join(d, ".github", "workflows", f));
    await copyFile(join(REPO, "tools", "sign-macos.sh"), join(d, "tools", "sign-macos.sh"));
    await mutate(d);
    const r = sh(d, ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", run]);
    if (r.code !== code) throw new Error(r.out);
  });

  // The sign job takes exactly two plain files from the build, never an image (review of NOM-398). The bad inputs
  // are refused before the app is even unpacked, on any system; the good case makes a dmg (macOS: hdiutil).
  async function layoutDir(mutate: (dir: string) => Promise<void> = async () => {}) {
    const d = await mkdtemp(join(tmpdir(), "nomo-dmg-layout-"));
    dirs.push(d);
    await mkdir(join(d, "layout"));
    // The magic hdiutil looks for: it leaves out a .DS_Store without it (make_dmg's own check then refuses).
    await writeFile(join(d, "layout", "DS_Store"), "\0\0\0\x01Bud1 a stand-in .DS_Store");
    await writeFile(join(d, "layout", "background.tiff"), "MM\0* a stand-in picture");
    await mutate(join(d, "layout"));
    return d;
  }
  const signApp = (d: string, layout = join(d, "layout")) =>
    sh(d, ["bash", join(REPO, "tools", "sign-macos.sh"), "app", join(d, "none.zip"), "-", layout, join(d, "out"), "--unsigned"]);
  test.each([
    ["an extra file", async (l: string) => { await writeFile(join(l, "extra"), "x"); }, "want exactly DS_Store and background.tiff"],
    ["a symlinked DS_Store", async (l: string) => { await rm(join(l, "DS_Store")); await symlink("/etc/hosts", join(l, "DS_Store")); }, "DS_Store is not a plain file"],
    ["a folder named background.tiff", async (l: string) => { await rm(join(l, "background.tiff")); await mkdir(join(l, "background.tiff")); }, "background.tiff is not a plain file"],
    ["an oversized background.tiff", async (l: string) => { await writeFile(join(l, "background.tiff"), Buffer.alloc(4 * 1024 * 1024 + 1)); }, "background.tiff is over 4194304 bytes"],
    ["an oversized DS_Store", async (l: string) => { await writeFile(join(l, "DS_Store"), Buffer.alloc(65537)); }, "DS_Store is over 65536 bytes"],
  ])("sign-macos.sh app refuses a layout with %s", async (_what, mutate, says) => {
    const d = await layoutDir(mutate);
    const r = signApp(d);
    expect(r.code).toBe(1);
    expect(r.out).toContain(says);
    expect(existsSync(join(d, "out"))).toBe(false);
  });
  test("sign-macos.sh app refuses a layout folder that is a link", async () => {
    const d = await layoutDir();
    await symlink(join(d, "layout"), join(d, "linked"));
    const r = signApp(d, join(d, "linked"));
    expect(r.code).toBe(1);
    expect(r.out).toContain("is not a folder");
  });
  // sign-macos.sh's own temp folder goes under the test's, so a test's cleanup finds whatever it left attached.
  const makeDmg = async (d: string, path = process.env.PATH!) => {
    await mkdir(join(d, "Nomo.app", "Contents"), { recursive: true });
    await mkdir(join(d, "tmp"), { recursive: true });
    await writeFile(join(d, "Nomo.app", "Contents", "Info.plist"), "a stand-in app");
    return sh(d, ["bash", join(REPO, "tools", "sign-macos.sh"), "dmg", join(d, "Nomo.app"), join(d, "layout"), join(d, "out.dmg")], { TMPDIR: join(d, "tmp"), PATH: path }, 100_000);
  };
  // A stand-in hdiutil (no image is made or attached): create and attach "work" but mount nothing, so make_dmg's
  // check refuses, and info lists an image attached from sign-macos.sh's temp folder (by its image, or only by its
  // mount point) next to someone else's. cleanup must detach that one alone, and delete its folder only once
  // it is gone.
  test.if(process.platform === "darwin").each([
    ["its image", "image", "", true],
    ["only its mount point", "mount", "", true],
    ["its image, which will not detach", "image", "1", false],
    // A sibling folder whose name merely starts with $WORK's (…abcx next to …abc) is someone else's.
    ["nothing (only a sibling folder's image)", "sibling", "", true],
  ])("sign-macos.sh's cleanup detaches what it left attached by %s", async (_what, by, stuck, removed) => {
    const d = await layoutDir();
    await mkdir(join(d, "bin"));
    await executable(join(d, "bin", "hdiutil"), `#!/bin/sh
echo "$*" >>"${d}/log"
case "$1" in
  info)
    printf 'framework       : 1\n================================================\nimage-path      : /elsewhere/other.dmg\n/dev/disk7\tGUID_partition_scheme\t\n/dev/disk7s1\tApple_HFS\t/Volumes/Other\n'
    [ -e "${d}/detached" ] && exit 0
    w="$(cd "$TMPDIR"/sign-macos.* && pwd -P)"
    case "${by}" in
      image) img="$w/out.dmg" mnt=/Volumes/Nomo ;;
      mount) img=/elsewhere/nomo.dmg mnt="$w/mnt" ;;
      sibling) img="\${w}x/out.dmg" mnt="\${w}x/mnt" ;;
    esac
    printf '================================================\nimage-path      : %s\n/dev/disk42\tGUID_partition_scheme\t\n/dev/disk42s1\tApple_HFS\t%s\n' "$img" "$mnt" ;;
  detach) [ "$2" = /dev/disk42 ] && [ -z "${stuck}" ] && : >"${d}/detached" ;;
esac
exit 0
`);
    const r = await makeDmg(d, `${join(d, "bin")}:${process.env.PATH}`);
    expect(r.code).toBe(1);
    expect(r.out).toContain("not exactly the layout");
    const log = readFileSync(join(d, "log"), "utf8");
    if (by === "sibling") expect(log).not.toContain("detach");
    else expect(log).toContain("detach /dev/disk42 -force");
    expect(log).not.toContain("detach /dev/disk7");
    expect(readdirSync(join(d, "tmp")).length).toBe(removed ? 0 : 1);
    if (!removed) expect(r.out).toContain("may still be attached (/dev/disk42)");
  });
  test.if(HDIUTIL)("sign-macos.sh dmg makes the dmg from a folder: the layout, the Applications link and the app", async () => {
    const d = await layoutDir();
    try {
      // An extended attribute (and a resource fork, which is one too) on the input must not reach the dmg.
      expect(sh(d, ["xattr", "-w", "com.example.nomo-test", "from the build", join(d, "layout", "DS_Store")]).code).toBe(0);
      expect(sh(d, ["xattr", "-w", "com.apple.ResourceFork", "fork", join(d, "layout", "background.tiff")]).code).toBe(0);
      const r = await makeDmg(d);
      if (r.code !== 0) throw new Error(r.out);
      expect(readdirSync(join(d, "tmp"))).toEqual([]);
      expect(sh(d, ["hdiutil", "imageinfo", join(d, "out.dmg")], {}, 60_000).out).toMatch(/^Format: ULFO$/m);
      expect(attachedUnder(d)).toEqual([]);
      const mnt = join(d, "mnt");
      await mkdir(mnt);
      expect(sh(d, ["hdiutil", "attach", join(d, "out.dmg"), "-readonly", "-nobrowse", "-noautoopen", "-mountpoint", mnt], {}, 60_000).code).toBe(0);
      expect(readdirSync(mnt).sort()).toEqual([".DS_Store", ".background.tiff", "Applications", "Nomo.app"]);
      // Only the attribute macOS itself puts on every file a process writes (com.apple.provenance, if any).
      for (const f of [".DS_Store", ".background.tiff"]) {
        const names = sh(d, ["xattr", join(mnt, f)]).out.split("\n").filter(Boolean);
        expect(names.filter((n) => n !== "com.apple.provenance")).toEqual([]);
      }
    } finally {
      detachUnder(d);
    }
    expect(attachedUnder(d)).toEqual([]);
  }, 120_000);
  test.if(HDIUTIL)("sign-macos.sh dmg refuses a dmg that lost the .DS_Store (one hdiutil would not copy)", async () => {
    const d = await layoutDir(async (l) => { await writeFile(join(l, "DS_Store"), "not a .DS_Store"); });
    try {
      const r = await makeDmg(d);
      expect(r.code).toBe(1);
      expect(r.out).toContain("the dmg holds .background.tiff Applications Nomo.app , not exactly");
      expect(readdirSync(join(d, "tmp"))).toEqual([]);
      expect(attachedUnder(d)).toEqual([]);
    } finally {
      detachUnder(d);
    }
  }, 120_000);
});

describe("NOM-368: release-build.yml's `update keys` step passes only the owner's key, with NOMO_UPDATE_KEYS `required`", () => {
  const wf = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "release-build.yml"), "utf8")) as {
    env: Record<string, string>; jobs: Record<string, { steps: { id?: string; run?: string }[] }>;
  };
  const step = wf.jobs.windows!.steps.find((s) => s.id === "update-keys")!;

  /** The step as the Windows job runs it (Git Bash, `-eo pipefail`), on a stand-in engine that prints `says` with
   *  Windows' CRLF (null: an engine without the flag, which exits 0 in silence). */
  async function run(says: string | null, mode: string): Promise<{ code: number; out: string }> {
    const d = await mkdtemp(join(tmpdir(), "nomo-update-keys-"));
    dirs.push(d);
    await mkdir(join(d, "out"));
    const exe = join(d, "out", "nomo-windows-x86_64.exe");
    await executable(exe, says === null ? "#!/bin/sh\nexit 0\n" : `#!/bin/sh\n[ "$1" = --update-keys ] && printf '${says}\\r\\n'\n`);
    return sh(d, ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step.run!], { NOMO_UPDATE_KEYS: mode });
  }

  test("the owner's key landed in 2.5.8: `required`, never `warn` again", () => {
    expect(step.run).toBeDefined();
    expect(wf.env.NOMO_UPDATE_KEYS).toBe("required");
    expect(step.run).not.toContain("warn");
  });
  test("a build with the owner's key passes", async () => {
    expect((await run("configured", "required")).code).toBe(0);
  });
  test("the placeholder fails", async () => {
    const r = await run("placeholder", "required");
    expect([r.code, r.out.includes("::error title=Placeholder update key::")]).toEqual([1, true]);
  });
  test("an engine without the flag, a mistyped key (`invalid`), or any switch but `required` (`warn` too), fails", async () => {
    expect((await run(null, "required")).code).toBe(1);
    expect((await run("invalid", "required")).code).toBe(1);
    for (const mode of ["warn", "", "Required"]) expect((await run("configured", mode)).code).toBe(1);
    expect((await run("placeholder", "warn")).code).toBe(1);
  });
});

describe("NOM-371: release-build.yml fails a Nomo Desktop that links AWS-LC", () => {
  const wf = Bun.YAML.parse(readFileSync(join(REPO, ".github", "workflows", "release-build.yml"), "utf8")) as {
    jobs: Record<string, { steps: { id?: string; run?: string }[] }>;
  };
  const step = wf.jobs.windows!.steps.find((s) => s.id === "desktop-no-aws-lc")!;

  /** The step as the Windows job runs it, on a stand-in exe holding `bytes` and a stand-in link map `map` (null:
   *  no such file). */
  async function run(bytes: Uint8Array | null, map: string | null): Promise<{ code: number; out: string }> {
    const d = await mkdtemp(join(tmpdir(), "nomo-desktop-aws-lc-"));
    dirs.push(d);
    await mkdir(join(d, "out-desktop"));
    if (bytes !== null) await writeFile(join(d, "out-desktop", "nomo-desktop-windows-x86_64.exe"), bytes);
    const release = join(d, "engine", "target", "x86_64-pc-windows-msvc", "release");
    await mkdir(release, { recursive: true });
    if (map !== null) await writeFile(join(release, "nomo-desktop.map"), map);
    return sh(d, ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step.run!]);
  }
  const exe = (middle: string) => new Uint8Array([0x4d, 0x5a, 0, 0xff, ...new TextEncoder().encode(middle), 0, 0x90]);
  const clean = exe("RSA_PSS nomo-update-schedule ws2_32.dll");
  /** A link.exe map's "Publics by Value" lines. The aws-lc-rs crate's name inside a Rust symbol is not AWS-LC. */
  const mapOf = (...names: string[]) =>
    " nomo-desktop\r\n\r\n  Address         Publics by Value              Rva+Base               Lib:Object\r\n\r\n" +
    names.map((n, i) => ` 0001:0000${i}000       ${n}       0000000140001000 f   nomo_desktop.o\r\n`).join("");
  const rustOnly = mapOf("_RNvMs8_NtCs5tl1yFn7Ubu_4core3fmt9Formatter3pad", "_RNvXst_Cs3A1DoqJNK89_7zeroizeINtB5_9ZeroizingINtNtCsgnJKlIo1UCU_5alloc3vec3VechEENtNtNtCs5tl1yFn7Ubu_4core3ops4drop4Drop4dropCsInveSOKuNf_9aws_lc_rs");

  test("a companion without AWS-LC passes, even with Rust code instantiated in the aws-lc-rs crate", async () => {
    expect(step.run).toBeDefined();
    const r = await run(clean, rustOnly);
    expect([r.code, r.out]).toEqual([0, expect.stringContaining("no aws_lc_<version>_ symbol")]);
  });
  test("AWS-LC symbols in the map fail, with or without its strings in the exe", async () => {
    const linked = mapOf("_RNvCs_4main", "aws_lc_0_47_0_EVP_parse_public_key", "aws_lc_0_47_0_EC_group_p256");
    for (const bytes of [clean, exe("\u0001AWS-LC KEM method\u0000")]) {
      const r = await run(bytes, linked);
      expect([r.code, r.out.includes("::error title=AWS-LC in Nomo Desktop::"), r.out.includes("aws_lc_0_47_0_EC_group_p256")]).toEqual([1, true, true]);
    }
  });
  test("AWS-LC strings in the exe fail even when the map shows nothing", async () => {
    const r = await run(exe("\u0001\u0002AWS-LC KEM method\u0000BAD_ECPOINT"), rustOnly);
    expect([r.code, r.out.includes("contains AWS-LC strings")]).toEqual([1, true]);
  });
  test("a missing or empty exe or map never passes", async () => {
    expect((await run(null, rustOnly)).code).toBe(1);
    expect((await run(new Uint8Array(), rustOnly)).code).toBe(1);
    expect((await run(clean, null)).code).toBe(1);
    expect((await run(clean, "")).code).toBe(1);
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
