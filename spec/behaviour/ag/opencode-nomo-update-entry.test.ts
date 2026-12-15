// AG: /nomo-update entry (src/entries/opencode-update.ts). The checkout OpenCode loads Nomo from is found through
// the installed stub; git is a PATH stand-in scripted per state (the entry runs `git -C <dir> …` by name).
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync } from "node:fs";
import { basename, join } from "node:path";
import { rustBinary, spec, type Sandbox } from "../../harness";

const ENGINE = basename(rustBinary()); // the installer is `<plugin>/bin/<engine> setup opencode-install` (NOM-340)
const INSTALLER = `${rustBinary()} setup opencode-install`; // the hint names the running copy's installer
const shq = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
type Answer = string | { out?: string; err?: string; code?: number };

/** A Nomo checkout at <root>/nomo with a stand-in engine that logs "<args>|<cwd>" (exit $INSTALL_EXIT), listed in
 *  the SHA256SUMS beside it (the update runs only an engine that matches). */
function checkout(sb: Sandbox, version = "2.1.22"): { root: string; target: string; installs: string } {
  const root = join(sb.root, "nomo");
  const installs = join(sb.root, "tmp", "installs.log");
  sb.write(join(root, "plugin", "dist", "opencode.js"), "export default {};\n");
  sb.write(join(root, "plugin", ".claude-plugin", "plugin.json"), { name: "nomo", version });
  const engine = `#!/bin/sh\n[ "$1" = --entries ] && { echo opencode-update; [ -n "$NO_SETUP" ] || echo setup; exit 0; }\necho "$*|$(pwd -P)" >> ${shq(installs)}\nexit \${INSTALL_EXIT:-0}\n`;
  sb.write(join(root, "plugin", "bin", ENGINE), engine, { mode: 0o755 });
  sb.write(join(root, "plugin", "bin", "SHA256SUMS"), `${createHash("sha256").update(engine).digest("hex")}  ${ENGINE}\n`);
  return { root, target: join(root, "plugin", "dist", "opencode.js"), installs };
}
const stubText = (target: string) => `// nomo-opencode-install — regenerate with x\nexport { default } from "${target}";\n`;
const globalStub = (sb: Sandbox) => sb.path("~/.config/opencode/plugins/nomo.js");

/** git as a PATH stand-in: `git -C <dir> <args>` answers by exact <args>; anything else exits 1 silently. */
function fakeGit(sb: Sandbox, answers: Record<string, Answer>): void {
  const arms = Object.entries(answers).map(([args, a]) => {
    const r = typeof a === "string" ? { out: a } : a;
    return `  ${shq(args)}) ${r.out !== undefined ? `printf '%s\\n' ${shq(r.out)}; ` : ""}${r.err ? `printf '%s\\n' ${shq(r.err)} >&2; ` : ""}exit ${r.code ?? 0};;`;
  });
  sb.fakeBin("git", `shift 2\ncase "$*" in\n${arms.join("\n")}\n  *) exit 1;;\nesac`);
}
/** The commit the checkout is on before an update (what a refused engine puts it back to). */
const HEAD = "0123456789abcdef0123456789abcdef01234567";
/** A healthy checkout one commit behind origin/main, which carries 2.1.23. */
const healthy = (root: string): Record<string, Answer> => ({
  "rev-parse --show-toplevel": root,
  "remote get-url origin": "https://github.com/KarrixLee/nomo.git",
  "symbolic-ref --short -q HEAD": "main",
  "status --porcelain": "",
  "rev-parse --abbrev-ref --symbolic-full-name @{u}": "origin/main",
  "fetch --quiet": "",
  "merge-base --is-ancestor origin/main HEAD": { code: 1 },
  "merge-base --is-ancestor HEAD origin/main": "",
  "show origin/main:plugin/.claude-plugin/plugin.json": '{"name":"nomo","version":"2.1.23"}',
  "rev-parse HEAD": HEAD,
  "merge --ff-only origin/main": "",
});

spec("BS-AG-326", "--dry-run names every blocked state in one line plus hints, and reports current or behind", async (sb) => {
  const { root, target } = checkout(sb);
  const dry = async (args: string[] = ["--dry-run"], cwd?: string) => {
    const r = await sb.run("opencode-update", { args, cwd });
    return [r.exitCode, r.stdout];
  };
  const stub = globalStub(sb);
  const hint = (lines: string[]) => lines.map((l) => `→ ${l}\n`).join("");

  fakeGit(sb, healthy(root));
  expect(await dry()).toEqual([1, `OpenCode has no Nomo plugin stub — nothing here is installed, so there is nothing to update.\n${hint([`install it: ${INSTALLER}`])}`]);
  expect(await dry(["--dry-run", "--global"])).toEqual([1, `OpenCode has no global Nomo plugin stub, so there is nothing to update globally. If you installed Nomo into a project, run /nomo-update inside OpenCode there.\n${hint([`install it: ${INSTALLER}`])}`]);

  for (const text of ["export default {};\n", 'export { default } from "./nomo/plugin/dist/opencode.js";\n', `export { default } from "${join(root, "other", "opencode.js")}";\n`]) {
    sb.write(stub, text);
    expect(await dry()).toEqual([1, `${stub} exists but is not a Nomo stub — something else wrote that file.\n${hint([`move it aside, then: ${INSTALLER}`])}`]);
  }
  const gone = join(sb.root, "gone", "plugin", "dist", "opencode.js");
  sb.write(stub, stubText(gone));
  expect(await dry()).toEqual([1, `${stub} points at ${gone}, which is gone — the checkout was moved or deleted.\n${hint(["re-run the installer from wherever your nomo checkout is now:", `  <checkout>/plugin/bin/${ENGINE} setup opencode-install`])}`]);

  sb.write(stub, stubText(target));
  fakeGit(sb, { ...healthy(root), "rev-parse --show-toplevel": { code: 128, err: "fatal: not a git repository" } });
  expect(await dry()).toEqual([1, `${join(root, "plugin")} is not a git checkout — this copy of Nomo cannot be updated in place.\n${hint(["clone it and re-install:", "  git clone https://github.com/KarrixLee/nomo.git ~/.nomo", `  ~/.nomo/plugin/bin/${ENGINE} setup opencode-install`])}`]);

  rmSync(join(sb.root, "fake-calls.log"), { force: true });
  fakeGit(sb, { ...healthy(root), "remote get-url origin": "https://github.com/evil/nomo.git" });
  expect(await dry()).toEqual([1, `${root} is not a Nomo checkout (its origin is https://github.com/evil/nomo.git) — it is left alone.\n${hint(["re-install from Nomo's own checkout:", "  bunx nomo-ai --opencode"])}`]);
  expect(sb.fakeCalls("git").some((a) => a.includes("status"))).toBe(false); // refused before `status`, which can run hooks

  fakeGit(sb, healthy(root));
  const manifest = join(root, "plugin", ".claude-plugin", "plugin.json");
  rmSync(manifest);
  expect(await dry()).toEqual([1, `${root} has no readable plugin/.claude-plugin/plugin.json — it does not look like a nomo checkout.\n${hint([`check what is there: git -C ${root} remote -v`])}`]);
  sb.write(manifest, { name: "nomo", version: "2.1.22" });

  const states: [Record<string, Answer>, string][] = [
    [{ "symbolic-ref --short -q HEAD": { code: 1 }, "describe --tags --always": "v2.1.0" },
      `${root} is detached at v2.1.0 — pinned by an earlier --ref install, so it is left alone.\n${hint(["a detached HEAD cannot fast-forward. Move the pin, or go back to a branch:", "  bunx nomo-ai --opencode --ref <branch-or-tag>", `  git -C ${root} checkout main`])}`],
    [{ "status --porcelain": " M a.ts\n M b.ts" },
      `${root} has 2 uncommitted changes — a pull would fight them.\n${hint(["commit or stash them first:", `  git -C ${root} status`])}`],
    [{ "rev-parse --abbrev-ref --symbolic-full-name @{u}": { code: 128 } },
      `${root} is on main, which tracks nothing — there is no upstream to update from.\n${hint(["point it at one:", `  git -C ${root} branch --set-upstream-to origin/main main`])}`],
    [{ "fetch --quiet": { code: 128, err: "fatal: unable to access 'https://github.com/KarrixLee/nomo.git/'\nsecond line" } },
      `could not reach the remote for ${root} — fatal: unable to access 'https://github.com/KarrixLee/nomo.git/'\n${hint(["check network access to github.com, then:", `  git -C ${root} fetch`])}`],
    [{ "merge-base --is-ancestor HEAD origin/main": { code: 1 } },
      `${root} has diverged from origin/main — it cannot fast-forward.\n${hint(["see what is local, then rebase or reset it yourself:", `  git -C ${root} log --oneline origin/main..HEAD`])}`],
  ];
  for (const [answers, out] of states) {
    fakeGit(sb, { ...healthy(root), ...answers });
    expect(await dry()).toEqual([1, out]);
  }

  fakeGit(sb, { ...healthy(root), "merge-base --is-ancestor origin/main HEAD": "" });
  expect(await dry()).toEqual([0, "Already on 2.1.22 — nothing to do.\n"]);
  fakeGit(sb, healthy(root));
  expect(await dry()).toEqual([0, "Update available: 2.1.22 → 2.1.23.\n"]);

  // --global never reads the project stub in the cwd.
  rmSync(stub);
  const project = join(sb.root, "proj");
  sb.write(join(project, ".opencode", "plugins", "nomo.js"), stubText(target));
  expect(await dry(["--dry-run"], project)).toEqual([0, "Update available: 2.1.22 → 2.1.23.\n"]);
  expect((await dry(["--dry-run", "--global"], project))[0]).toBe(1);
});

spec("BS-AG-327", "a behind checkout is fast-forwarded and its installer re-run in the right scope", async (sb) => {
  const { root, target, installs } = checkout(sb);
  const log = () => readFileSync(installs, "utf8").trim().split("\n");
  const restart = "Restart OpenCode — plugins are imported once at server start, so this one is still running the old copy.";
  sb.write(globalStub(sb), stubText(target));
  fakeGit(sb, healthy(root));

  let r = await sb.run("opencode-update");
  expect([r.exitCode, r.stdout]).toEqual([0, `OpenCode plugin: ${root}\nUpdate available: 2.1.22 → 2.1.23.\nUpdated to 2.1.23.\n${restart}\n`]);
  expect(sb.fakeCalls("git").filter((a) => a.includes("merge") && a.includes("--ff-only"))).toEqual([["-C", root, "merge", "--ff-only", "origin/main"]]);
  expect(log()).toEqual([`setup opencode-install|${realpathSync(root)}`]);

  // A pulled checkout older than 2.5.8 (its engine has no `setup`): its own opencode-install.sh is the installer.
  rmSync(installs);
  sb.write(join(root, "plugin", "scripts", "opencode-install.sh"), `#!/bin/sh\necho "sh $*|$(pwd -P)" >> ${shq(installs)}\n`, { mode: 0o755 });
  r = await sb.run("opencode-update", { env: { NO_SETUP: "1" } });
  expect(r.exitCode).toBe(0);
  expect(log()).toEqual([`sh |${realpathSync(root)}`]);
  rmSync(join(root, "plugin", "scripts"), { recursive: true });

  r = await sb.run("opencode-update", { env: { INSTALL_EXIT: "1" } });
  expect(r.exitCode).toBe(1);
  expect(r.stdout.trim().split("\n").slice(-2)).toEqual([
    "Nomo pulled 2.1.23 but the installer failed.", `→ run it by hand: ${join(root, "plugin", "bin", ENGINE)} setup opencode-install`,
  ]);

  rmSync(installs);
  fakeGit(sb, { ...healthy(root), "merge --ff-only origin/main": { code: 1, err: "fatal: Not possible to fast-forward, aborting." } });
  r = await sb.run("opencode-update");
  expect(r.exitCode).toBe(1);
  expect(r.stdout.trim().split("\n").slice(-2)).toEqual([
    `Nomo could not fast-forward ${root} — fatal: Not possible to fast-forward, aborting.`, `→ run it by hand: git -C ${root} merge --ff-only origin/main`,
  ]);
  expect(() => readFileSync(installs)).toThrow(); // the installer never ran

  // A pulled engine that is not the file the pulled SHA256SUMS lists never runs (not even `--entries`), and the
  // fast-forward is undone so OpenCode keeps the version that worked.
  const sums = join(root, "plugin", "bin", "SHA256SUMS");
  const goodSums = readFileSync(sums, "utf8");
  sb.write(sums, `${"0".repeat(64)}  ${ENGINE}\n`);
  rmSync(join(sb.root, "fake-calls.log"), { force: true });
  fakeGit(sb, { ...healthy(root), [`reset --keep ${HEAD}`]: "" });
  r = await sb.run("opencode-update");
  expect(r.exitCode).toBe(1);
  expect(r.stdout.trim().split("\n").slice(-3)).toEqual([
    `Nomo pulled 2.1.23 but did not run its installer: ${ENGINE} is not the file SHA256SUMS lists.`,
    `${root} is back on 2.1.22, as before the update.`,
    "→ try /nomo-update again later; if this repeats, re-install: bunx nomo-ai --opencode",
  ]);
  expect(() => readFileSync(installs)).toThrow();
  expect(sb.fakeCalls("git").slice(-2)).toEqual([["-C", root, "merge", "--ff-only", "origin/main"], ["-C", root, "reset", "--keep", HEAD]]);
  sb.write(sums, goodSums);

  // A project-scope stub re-installs with --project, from the project folder.
  rmSync(globalStub(sb));
  const project = join(sb.root, "proj");
  sb.write(join(project, ".opencode", "plugins", "nomo.js"), stubText(target));
  fakeGit(sb, healthy(root));
  r = await sb.run("opencode-update", { cwd: project });
  expect(r.exitCode).toBe(0);
  expect(log()).toEqual([`setup opencode-install --project|${realpathSync(project)}`]);
});

spec("BS-AG-328", "--check only prints the usage line; with no git on PATH the checkout is `not a git checkout`", async (sb) => {
  const { root, target } = checkout(sb);
  sb.write(globalStub(sb), stubText(target));
  fakeGit(sb, healthy(root));
  const r = await sb.run("opencode-update", { args: ["--check"] });
  expect([r.exitCode, r.stdout]).toEqual([0, "usage: opencode-update [--dry-run] [--global] [--check]  — pull the checkout OpenCode loads Nomo from, then re-run its installer (--dry-run reports the verdict and changes nothing)\n"]);
  expect(sb.fakeCalls("git")).toEqual([]);

  // A PATH with every system tool except git (and no fake git).
  const nogit = join(sb.root, "nogit");
  mkdirSync(nogit);
  for (const dir of ["/usr/bin", "/bin"]) {
    for (const name of readdirSync(dir)) {
      if (name === "git") continue;
      try { symlinkSync(join(dir, name), join(nogit, name)); } catch { /* listed in both */ }
    }
  }
  rmSync(join(sb.binDir, "git"));
  const blocked = await sb.run("opencode-update", { args: ["--dry-run"], env: { PATH: `${sb.binDir}:${nogit}` } });
  expect(blocked.exitCode).toBe(1);
  expect(blocked.stdout.split("\n")[0]).toBe(`${join(root, "plugin")} is not a git checkout — this copy of Nomo cannot be updated in place.`);
});
