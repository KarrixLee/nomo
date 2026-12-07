// AG: Installer: hooks.json merge (`nomo setup cursor-install`, engine/src/setup/cursor.rs) — shared file, foreign entries untouched.
import { expect } from "bun:test";
import { chmodSync, cpSync, existsSync, linkSync, lstatSync, mkdirSync, readlinkSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, setupArgv, spec, type Sandbox } from "../../harness";

const EVENTS = ["sessionStart", "beforeSubmitPrompt", "postToolUse", "postToolUseFailure", "afterShellExecution", "afterFileEdit", "stop", "sessionEnd"];

function pluginRoot(sb: Sandbox, name = "plugin"): string {
  const root = join(sb.root, name);
  mkdirSync(join(root, "scripts"), { recursive: true });
  mkdirSync(join(root, "dist"), { recursive: true });
  cpSync(join(PLUGIN, "cursor-skills"), join(root, "cursor-skills"), { recursive: true });
  writeFileSync(join(root, "dist", "cursor-status.mjs"), "// stub bundle\n");
  writeFileSync(join(root, "scripts", "run.sh"), '#!/bin/sh\necho "$@"\n', { mode: 0o755 });
  return realpathSync(root);
}
const runInstaller = (sb: Sandbox, root: string, args: string[] = [], env: Record<string, string> = {}) =>
  sb.exec(setupArgv(root, "cursor-install", args), { env: { CURSOR_CONFIG_DIR: sb.path("~/.cursor"), ...env } });
/** 2.5.4's entry: still ours, so a re-install replaces it (NOM-245). */
const oursOld = (root: string) => ({ command: `'${root}/scripts/run.sh' '${root}/dist/cursor-status.mjs'`, timeout: 10 });
/** Today's entry: the engine binary first (a fork-free platform pick) once run.sh has seen it answer
 *  --version (NOM-250), then 2.5.4's command byte for byte. */
const ours = (root: string) => ({
  command: `if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; [ -x '${root}/bin/'"$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok"'${root}/bin/'"$NOMOB" -nt '${root}/bin/'"$NOMOB" ] && exec '${root}/bin/'"$NOMOB" cursor-status; '${root}/scripts/run.sh' '${root}/dist/cursor-status.mjs'`,
  timeout: 10,
});
const pretty = (doc: unknown) => `${JSON.stringify(doc, null, 2)}\n`;
/** The Cursor config dir with a hooks.json holding `doc` (2-space JSON unless a string is given). */
function cursorDir(sb: Sandbox, doc?: unknown): { dir: string; hooks: string } {
  const dir = sb.path("~/.cursor");
  mkdirSync(dir, { recursive: true });
  const hooks = join(dir, "hooks.json");
  if (doc !== undefined) writeFileSync(hooks, typeof doc === "string" ? doc : pretty(doc));
  return { dir, hooks };
}
const tmpFiles = (sb: Sandbox) => sb.ls("~/.cursor").filter((n) => n.endsWith(".tmp"));

const FOREIGN = {
  version: 1,
  hooks: {
    sessionStart: [{ command: "herdr hook cursor session-start" }],
    afterFileEdit: [{ command: "./fmt.sh", matcher: "*.ts" }],
    beforeShellExecution: [{ command: "./guard.sh", failClosed: true }],
    preCompact: [],
  },
  someOtherTool: { keep: true },
};

spec("BS-AG-140", "install and uninstall leave a foreign hooks.json's entries, keys and order exactly as they were", async (sb) => {
  const root = pluginRoot(sb);
  const { hooks } = cursorDir(sb, FOREIGN);
  const original = pretty(FOREIGN);

  expect((await runInstaller(sb, root)).exitCode).toBe(0);
  const h = FOREIGN.hooks;
  expect(sb.file(hooks).text).toBe(pretty({
    version: 1,
    hooks: {
      sessionStart: [...h.sessionStart, ours(root)], afterFileEdit: [...h.afterFileEdit, ours(root)],
      beforeShellExecution: h.beforeShellExecution, preCompact: [],
      beforeSubmitPrompt: [ours(root)], postToolUse: [ours(root)], postToolUseFailure: [ours(root)],
      afterShellExecution: [ours(root)], stop: [ours(root)], sessionEnd: [ours(root)],
    },
    someOtherTool: { keep: true },
  }));
  const installed = sb.file(hooks).text;

  const again = await runInstaller(sb, root);
  expect(again.stdout).toContain(`-> ${hooks} (already up to date)`);
  expect(sb.file(hooks).text).toBe(installed);

  const un = await runInstaller(sb, root, ["--uninstall"]);
  expect(un.stdout).toContain(`removed Nomo's entries from ${hooks}`);
  expect(sb.file(hooks).text).toBe(original);
  const un2 = await runInstaller(sb, root, ["--uninstall"]);
  expect(un2.stdout).toContain("cursor-install: hooks    -> no Nomo entries found");
  expect(sb.file(hooks).text).toBe(original);
});

spec("BS-AG-141", "version is added only when missing, never rewritten", async (sb) => {
  const root = pluginRoot(sb);
  const { hooks } = cursorDir(sb, { hooks: {} });
  await runInstaller(sb, root);
  expect(sb.file(hooks).json().version).toBe(1);

  writeFileSync(hooks, pretty({ version: 2, hooks: {} }));
  await runInstaller(sb, root);
  expect(sb.file(hooks).json().version).toBe(2);
});

spec("BS-AG-142", "a symlinked hooks.json is written through; a dangling one is refused untouched", async (sb) => {
  const root = pluginRoot(sb);
  const { hooks } = cursorDir(sb);
  const target = sb.write("~/dotfiles/hooks.json", pretty({ version: 1, hooks: {} }), { mode: 0o644 });
  symlinkSync(target, hooks);
  expect((await runInstaller(sb, root)).exitCode).toBe(0);
  expect(lstatSync(hooks).isSymbolicLink()).toBe(true);
  expect(sb.file(target).json().hooks.stop).toEqual([ours(root)]);

  const gone = sb.path("~/dotfiles/gone.json");
  rmSync(hooks);
  symlinkSync(gone, hooks);
  const listed = sb.ls("~/.cursor");
  const r = await runInstaller(sb, root);
  expect([r.exitCode, r.stderr]).toEqual([1, expect.stringContaining("symlink whose target does not exist")]);
  expect(r.stderr).toContain("nothing was changed");
  expect(readlinkSync(hooks)).toBe(gone);
  expect(sb.ls("~/.cursor")).toEqual(listed); // nothing written beside it
  expect(existsSync(gone)).toBe(false);
});

spec("BS-AG-143", "the file's mode survives install and uninstall; a hard-linked hooks.json is refused", async (sb) => {
  const root = pluginRoot(sb);
  const { hooks } = cursorDir(sb, { version: 1, hooks: {} });
  chmodSync(hooks, 0o600);
  await runInstaller(sb, root);
  expect(sb.file(hooks).mode).toBe("0600");
  await runInstaller(sb, root, ["--uninstall"]);
  expect(sb.file(hooks).mode).toBe("0600");

  rmSync(sb.path("~/.cursor"), { recursive: true, force: true });
  cursorDir(sb, { version: 1, hooks: {} });
  const other = sb.path("~/hooks-other-name.json");
  linkSync(hooks, other);
  const before = sb.file(hooks).text;
  const r = await runInstaller(sb, root);
  expect([r.exitCode, r.stderr]).toEqual([1, expect.stringContaining("hard link")]);
  expect(r.stderr).toContain("nothing was changed");
  expect(statSync(hooks).ino).toBe(statSync(other).ino);
  expect(sb.file(hooks).text).toBe(before);
  expect(sb.ls("~/.cursor")).toEqual(["hooks.json"]); // no skills
});

spec("BS-AG-144", "look-alike entries are not ours; a re-install from a moved checkout replaces its old entries", async (sb) => {
  const r1 = pluginRoot(sb, "plugin-one");
  const elsewhere = ours("/elsewhere/plugin");
  const lookalikes = {
    stop: [{ command: "'/a/plugin/scripts/run.sh' '/b/plugin/dist/cursor-status.mjs'" }], // two different roots
    postToolUse: [{ ...elsewhere, matcher: "*" }], // our shape plus a key of its own
    preCompact: [elsewhere], // not an event we register
  };
  const { hooks } = cursorDir(sb, { version: 1, hooks: { ...lookalikes, sessionEnd: [ours("/old/plugin"), { command: "./theirs.sh" }], sessionStart: [oursOld("/older/plugin")] } });

  await runInstaller(sb, r1);
  let doc = sb.file(hooks).json();
  expect(doc.hooks.stop).toEqual([...lookalikes.stop, ours(r1)]);
  expect(doc.hooks.postToolUse).toEqual([...lookalikes.postToolUse, ours(r1)]);
  expect(doc.hooks.preCompact).toEqual(lookalikes.preCompact);
  expect(doc.hooks.sessionEnd).toEqual([{ command: "./theirs.sh" }, ours(r1)]);
  expect(doc.hooks.sessionStart).toEqual([ours(r1)]); // 2.5.4's line replaced, not doubled

  const r2 = pluginRoot(sb, "plugin-two");
  await runInstaller(sb, r2);
  doc = sb.file(hooks).json();
  for (const event of EVENTS) {
    const mine = doc.hooks[event].filter((e: { command: string }) => e.command.includes("/plugin-"));
    expect([event, mine]).toEqual([event, [ours(r2)]]);
  }
  expect(sb.file("~/.cursor/skills/nomo-status/SKILL.md").text).toContain(`NOMOR="${r2}"`);

  await runInstaller(sb, r2, ["--uninstall"]);
  expect(sb.file(hooks).json<object>()).toEqual({ version: 1, hooks: { ...lookalikes, sessionEnd: [{ command: "./theirs.sh" }] } });
});

spec("BS-AG-145", "uninstall drops an event only when removing our entry emptied it", async (sb) => {
  const root = pluginRoot(sb);
  const { hooks } = cursorDir(sb, { version: 1, hooks: { stop: [], preCompact: [], sessionEnd: [ours("/gone/plugin")] } });
  expect((await runInstaller(sb, root, ["--uninstall"])).exitCode).toBe(0);
  expect(sb.file(hooks).json<object>()).toEqual({ version: 1, hooks: { stop: [], preCompact: [] } });
});

spec("BS-AG-146", "a hooks.json of the wrong shape is refused by install and uninstall, nothing changed", async (sb) => {
  const root = pluginRoot(sb);
  const bad: [string, string | null][] = [
    ["invalid JSON", "{nope"], ["array", "[]"], ["hooks array", '{"hooks":[]}'], ["event object", '{"hooks":{"stop":{}}}'], ["directory", null],
  ];
  for (const [what, text] of bad) {
    rmSync(sb.path("~/.cursor"), { recursive: true, force: true });
    const { hooks } = cursorDir(sb);
    if (text === null) mkdirSync(hooks);
    else writeFileSync(hooks, text);
    for (const args of [[], ["--uninstall"]]) {
      const r = await runInstaller(sb, root, args);
      expect([what, args, r.exitCode, r.stderr]).toEqual([what, args, 1, expect.stringContaining("nothing was changed")]);
      expect([what, text === null ? null : sb.file(hooks).text]).toEqual([what, text]);
      expect([what, sb.ls("~/.cursor")]).toEqual([what, ["hooks.json"]]); // no .tmp, no skills
    }
  }
});

spec("BS-AG-148", "an unwritable Cursor dir or skills dir: one named failure, no stack trace, nothing written", async (sb) => {
  const root = pluginRoot(sb);
  const dir = sb.path("~/.cursor");
  const setups: [string, () => string][] = [
    ["dir 0555, no hooks.json", () => { cursorDir(sb); return dir; }],
    ["dir 0555, with hooks.json", () => { cursorDir(sb, { version: 1, hooks: {} }); return dir; }],
    ["skills 0555", () => { cursorDir(sb); mkdirSync(join(dir, "skills")); return join(dir, "skills"); }],
  ];
  for (const [what, setup] of setups) {
    rmSync(dir, { recursive: true, force: true });
    const locked = setup();
    const before = sb.ls(dir);
    const hooksBefore = sb.file(join(dir, "hooks.json")).text;
    chmodSync(locked, 0o555);
    try {
      const r = await runInstaller(sb, root);
      const out = r.stdout + r.stderr;
      expect([what, r.exitCode, out.includes("cursor-install:"), out.includes("not writable")]).toEqual([what, 1, true, true]);
      expect([what, /\n\s+at |node:fs|node:internal/.test(out)]).toEqual([what, false]);
    } finally {
      chmodSync(locked, 0o755);
    }
    expect([what, sb.ls(dir), sb.ls(join(dir, "skills")), sb.file(join(dir, "hooks.json")).text]).toEqual([what, before, [], hooksBefore]);
  }
});

spec("BS-AG-152", "another tool's write between our read and our rename is merged, not overwritten", async (sb) => {
  const root = pluginRoot(sb);
  const { dir, hooks } = cursorDir(sb, FOREIGN);
  // The gate (no timed pause): attempt 1 waits in its gap with its temp file written; the other tool writes;
  // then attempts 1 and 2 are let go (the second one re-merges what landed).
  const gate = join(sb.root, "gate");
  mkdirSync(gate);
  const running = runInstaller(sb, root, [], { NOMO_CURSOR_INSTALL_TEST_GATE: gate });
  await sb.waitFor(() => existsSync(join(gate, "attempt-0")), { what: "the installer in its gap", timeoutMs: 10_000 });
  expect(tmpFiles(sb).length).toBeGreaterThan(0);
  const gap = { command: "./landed-in-the-gap.sh" };
  writeFileSync(hooks, pretty({ ...FOREIGN, hooks: { ...FOREIGN.hooks, stop: [gap] } }));
  writeFileSync(join(gate, "go-0"), "");
  writeFileSync(join(gate, "go-1"), "");

  const r = await running;
  expect(r.exitCode).toBe(0);
  expect(sb.file(hooks).json().hooks.stop).toEqual([gap, ours(root)]);
  expect(sb.ls(dir).filter((n) => n.endsWith(".tmp"))).toEqual([]);
});

spec("BS-AG-153", "a hooks.json that keeps changing under the installer is refused after 5 attempts, no temp file left", async (sb) => {
  const root = pluginRoot(sb);
  const { hooks } = cursorDir(sb, { version: 1, hooks: {} });
  // NOMO_CURSOR_INSTALL_TEST_GATE: each attempt, with its temp file written and before its re-read, waits for
  // our go. "Another tool" rewrites hooks.json (new content every time) inside every one of the five gaps.
  const gate = join(sb.root, "gate");
  mkdirSync(gate);
  const running = runInstaller(sb, root, [], { NOMO_CURSOR_INSTALL_TEST_GATE: gate });
  for (let n = 0; n < 5; n++) {
    await sb.waitFor(() => existsSync(join(gate, `attempt-${n}`)), { what: `the installer's attempt ${n + 1} in its gap`, timeoutMs: 10_000 });
    writeFileSync(hooks, pretty({ version: 1, hooks: {}, n }));
    writeFileSync(join(gate, `go-${n}`), "");
  }
  const r = await running;
  expect(r.exitCode).toBe(1);
  expect(r.stderr).toContain("kept changing while it was being updated");
  expect(existsSync(join(gate, "attempt-5"))).toBe(false); // five attempts, not six
  expect(tmpFiles(sb)).toEqual([]);
});

