// Tests for the bin/nomo-ai.mjs plan preview — specifically the CODEX GATE.
//
// THE REGRESSION THIS GUARDS. There is no `codex plugin update` verb at all, so what "update" means
// depends entirely on how the marketplace was added, which `~/.codex/config.toml` records as
// `source_type`. A "local" marketplace is read LIVE from its path — no snapshot, nothing for the user
// to run — and every marketplace Codex ships with is local, so an unconditional
// `codex plugin marketplace upgrade` line is wrong more often than it is right. A printed no-op costs
// somebody an afternoon; the line has to be gated.
//
// Driven as a SUBPROCESS against a throwaway HOME, because nomo-ai.mjs is a zero-dependency script
// with no exports (it runs main() on import) — the same reason hook-shim.test.ts drives the real shell
// scripts rather than reimplementing them. `--dry-run` guarantees nothing is installed or written.

import { chmod, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { createProcessHygiene, isolatedTestEnv } from "../src/test/process-hygiene";

const { spawnTestProcess } = createProcessHygiene();
const NOMO_AI = join(import.meta.dir, "../bin/nomo-ai.mjs");

const homes: string[] = [];
afterEach(async () => {
  await Promise.all(homes.splice(0).map((h) => rm(h, { recursive: true, force: true })));
});

/** A machine with Nomo already installed for Codex, whose marketplace has this `source_type`.
 *  `undefined` writes no config.toml at all — the unreadable case. */
async function machine(sourceType: string | undefined): Promise<string> {
  const home = await mkdtemp(join(tmpdir(), "nomo-ai-"));
  homes.push(home);
  // The host's own plugin cache is how nomo-ai answers "already installed", and the directory under
  // cache/ is the MARKETPLACE NAME the update command has to quote.
  await mkdir(join(home, ".codex", "plugins", "cache", "acme-mp", "nomo"), { recursive: true });
  await mkdir(join(home, ".config", "opencode"), { recursive: true });
  if (sourceType !== undefined) {
    // A decoy section FIRST: the scan must not leak a neighbouring marketplace's source_type.
    await writeFile(
      join(home, ".codex", "config.toml"),
      `[marketplaces.openai-bundled]\nsource_type = "git"\nsource = "/x"\n\n` +
        `[marketplaces.acme-mp]\nlast_updated = "2026-08-17T12:55:41Z"\nsource_type = "${sourceType}"\nsource = "/somewhere"\n`,
    );
  }
  return home;
}

/** Shell that lays down a fake installed plugin copy at `root`: dist/pair.mjs plus a run.sh that logs
 *  "<entry> <args>" to `root`/../calls.log — enough for installedEntry("pair") to find and run it. */
function fakeCopySh(root: string): string {
  return `mkdir -p '${root}/scripts' '${root}/dist' && : > '${root}/dist/pair.mjs' && ` +
    `printf '#!/bin/sh\\ne=$(basename "$1" .mjs); shift; echo "$e $*" >> "%s"\\n' '${root}/calls.log' > '${root}/scripts/run.sh' && ` +
    `chmod +x '${root}/scripts/run.sh'`;
}

async function plan(home: string): Promise<string> {
  const proc = spawnTestProcess({
    cmd: ["node", NOMO_AI, "--dry-run", "--codex"],
    cwd: home,
    env: isolatedTestEnv(home, { NO_COLOR: "1" }),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  await proc.exited;
  return `${out}${err}`;
}

describe("the Codex row is gated on the marketplace's source_type", () => {
  test("git: the marketplace-upgrade command is printed, quoting the real marketplace name", async () => {
    const out = await plan(await machine("git"));
    expect(out).toContain("codex plugin marketplace upgrade acme-mp");
    // Not the install path — an installed agent must never be re-`marketplace add`ed, which would
    // repoint a source the user aimed somewhere else.
    expect(out).not.toContain("codex plugin marketplace add");
  });

  test("local: NO command at all — Codex reads it live, so anything printed would be a no-op", async () => {
    const out = await plan(await machine("local"));
    expect(out).toContain("already installed");
    expect(out).toContain("live from a local marketplace");
    expect(out).not.toContain("codex plugin marketplace upgrade");
    expect(out).not.toContain("codex plugin marketplace add");
  });

  test("no config.toml: says only what it knows, and borrows neither explanation", async () => {
    const out = await plan(await machine(undefined));
    expect(out).toContain("already installed");
    expect(out).not.toContain("codex plugin marketplace upgrade");
    expect(out).not.toContain("local marketplace");
  });

  test("not installed at all: the install commands are unchanged", async () => {
    const home = await mkdtemp(join(tmpdir(), "nomo-ai-"));
    homes.push(home);
    await mkdir(join(home, ".codex"), { recursive: true });
    const out = await plan(home);
    expect(out).toContain("codex plugin marketplace add KarrixLee/nomo");
    expect(out).toContain("codex plugin add nomo@nomo");
    expect(out).not.toContain("already installed");
  });
});

describe("runtime floor (CVE-2026-111497): a warning, never a block", () => {
  const withBun = async (version: string): Promise<string> => {
    const home = await machine("git");
    const bin = join(home, "fakebin");
    await mkdir(bin, { recursive: true });
    await writeFile(join(bin, "bun"), `#!/bin/sh\necho ${version}\n`);
    await chmod(join(bin, "bun"), 0o755);
    const proc = spawnTestProcess({
      cmd: ["node", NOMO_AI, "--dry-run", "--codex"],
      cwd: home,
      env: isolatedTestEnv(home, { NO_COLOR: "1", PATH: `${bin}:${process.env.PATH}` }),
      stdout: "pipe",
      stderr: "pipe",
    });
    const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    expect(await proc.exited).toBe(0);
    return `${out}${err}`;
  };

  test("bun 1.4.3 on PATH: names the runtime, the version and `bun upgrade`, and still plans the install", async () => {
    const out = await withBun("1.4.3");
    expect(out).toContain("bun 1.4.3 is affected by CVE-2026-111497");
    expect(out).toContain("bun upgrade");
    expect(out).toContain("codex plugin");
  });

  test("bun 1.4.4: no warning", async () => {
    expect(await withBun("1.4.4")).not.toContain("CVE-2026-111497");
  });
});

describe("bunx nomo-ai --uninstall", () => {
  async function nomoAi(flags: string[], setup: (home: string) => Promise<void> = async () => {}): Promise<{ code: number; out: string }> {
    const home = await mkdtemp(join(tmpdir(), "nomo-ai-uninstall-"));
    homes.push(home);
    const bin = join(home, "bin");
    await mkdir(bin, { recursive: true });
    for (const name of ["claude", "codex"]) await writeFile(join(bin, name), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    await setup(home);
    const proc = spawnTestProcess({
      cmd: [Bun.which("node")!, NOMO_AI, ...flags],
      cwd: home,
      env: isolatedTestEnv(home, { NO_COLOR: "1", PATH: `${bin}:/usr/bin:/bin` }),
      stdout: "pipe",
      stderr: "pipe",
    });
    const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    return { code: await proc.exited, out: `${out}${err}` };
  }

  test("--help lists the uninstall lines", async () => {
    const help = await nomoAi(["--help"]);
    expect(help.out).toContain("bunx nomo-ai uninstall --cursor");
    expect(help.out).toContain("bunx nomo-ai unpair");
    expect(help.out).toContain("bunx nomo-ai uninstall --antigravity");
    expect(help.out).toContain("claude plugin uninstall nomo-cc@nomo");
    expect(help.out).toContain("bunx nomo-ai uninstall --opencode");
    expect(help.out).not.toContain("delete ~/.config/opencode");
  });

  test("--uninstall needs an agent flag: no picker, nothing run", async () => {
    const r = await nomoAi(["--uninstall"]);
    expect(r.code).toBe(2);
    expect(r.out).toContain("--uninstall needs to know which agent");
    expect((await nomoAi(["--uninstall", "-y"])).code).toBe(2);
  });

  test("--uninstall --antigravity runs ~/.nomo's antigravity-install.mjs --uninstall; -y is accepted", async () => {
    let log = "";
    const r = await nomoAi(["--uninstall", "--antigravity", "-y"], async (home) => {
      const scripts = join(home, ".nomo", "plugin", "scripts");
      await mkdir(scripts, { recursive: true });
      log = join(home, "argv.log");
      await writeFile(join(scripts, "antigravity-install.mjs"), `import { writeFileSync } from "node:fs";\nwriteFileSync(${JSON.stringify(log)}, process.argv.slice(2).join(" "));\n`);
    });
    expect(r.code).toBe(0);
    expect(await readFile(log, "utf8")).toBe("--uninstall");
    expect(r.out).not.toContain("claude plugin");
  });

  test("--uninstall with no ~/.nomo checkout fails loudly and names the long form", async () => {
    const r = await nomoAi(["--uninstall", "--cursor"]);
    expect(r.code).toBe(1);
    expect(r.out).toContain("cursor-install.mjs --uninstall");
  });

  test("--uninstall for a host-owned install prints the host's command and runs nothing", async () => {
    const r = await nomoAi(["--uninstall", "--claude", "--codex"]);
    expect(r.code).toBe(0);
    expect(r.out).toContain("claude plugin uninstall nomo-cc@nomo");
    expect(r.out).toContain("codex plugin remove nomo@nomo");
    expect(r.out).not.toContain("$ claude");
  });

  /** An OpenCode config dir holding Nomo's install next to the user's own files. */
  async function opencodeInstall(root: string): Promise<string> {
    const dir = join(root, "opencode");
    await mkdir(join(dir, "plugins"), { recursive: true });
    await mkdir(join(dir, "plugin"), { recursive: true });
    await mkdir(join(dir, "commands"), { recursive: true });
    const stub = '// nomo-opencode-install — regenerate with /x/scripts/opencode-install.sh\nexport { default } from "/x/dist/opencode.js";\n';
    await writeFile(join(dir, "plugins", "nomo.js"), stub);
    await writeFile(join(dir, "plugin", "nomo.js"), 'export { default } from "/old/dist/opencode.js";\n'); // pre-631f3f2 stub
    await writeFile(join(dir, "plugins", "theirs.js"), "export default {};\n");
    await writeFile(join(dir, "commands", "nomo-pair.md"), "pair\n\n<!-- nomo-opencode-install -->\n");
    await writeFile(join(dir, "commands", "nomo-status.md"), "status\n\n<!-- nomo-opencode-install -->\n");
    await writeFile(join(dir, "commands", "nomo-mine.md"), "a user command that happens to share the prefix\n");
    await writeFile(join(dir, "commands", "deploy.md"), "deploy\n");
    await writeFile(join(dir, "opencode.json"), "{}\n");
    return dir;
  }

  test("--uninstall --opencode removes only Nomo's stub(s) and /nomo-* commands, and says to restart", async () => {
    let dir = "";
    const r = await nomoAi(["--uninstall", "--opencode"], async (home) => { dir = await opencodeInstall(join(home, ".config")); });
    expect(r.code).toBe(0);
    expect(existsSync(join(dir, "plugins", "nomo.js"))).toBe(false);
    expect(existsSync(join(dir, "plugin"))).toBe(false); // legacy stub gone, and its now-empty folder
    expect(existsSync(join(dir, "commands", "nomo-pair.md"))).toBe(false);
    expect(existsSync(join(dir, "commands", "nomo-status.md"))).toBe(false);
    for (const kept of ["plugins/theirs.js", "commands/nomo-mine.md", "commands/deploy.md", "opencode.json"]) {
      expect(existsSync(join(dir, kept))).toBe(true);
    }
    expect(r.out).toContain("Restart OpenCode");
    expect(r.out).toContain("opencode service restart");
    expect(r.out).not.toContain("not covered");
  });

  test("--uninstall --opencode --dry-run lists what it would remove and removes nothing; XDG_CONFIG_HOME is honoured", async () => {
    let dir = "";
    const r = await nomoAi(["--uninstall", "--opencode", "--dry-run"], async (home) => { dir = await opencodeInstall(join(home, ".config")); });
    expect(r.code).toBe(0);
    expect(r.out).toContain(`would remove: ${join(dir, "plugins", "nomo.js")}`);
    expect(r.out).toContain(`would remove: ${join(dir, "commands", "nomo-pair.md")}`);
    expect(r.out).not.toContain("nomo-mine.md");
    expect(existsSync(join(dir, "plugins", "nomo.js"))).toBe(true);
  });

  test("--uninstall --opencode with nothing installed says so and succeeds", async () => {
    const r = await nomoAi(["--uninstall", "--opencode"]);
    expect(r.code).toBe(0);
    expect(r.out).toContain("nothing of Nomo's");
  });
});

describe("commands: pair / status / reset / uninstall", () => {
  async function cli(home: string, args: string[], bin = NOMO_AI): Promise<{ code: number; out: string }> {
    const proc = spawnTestProcess({
      cmd: [Bun.which("node")!, bin, ...args],
      cwd: home,
      env: isolatedTestEnv(home, { NO_COLOR: "1", PATH: "/usr/bin:/bin" }),
      stdout: "pipe",
      stderr: "pipe",
    });
    const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    return { code: await proc.exited, out: `${out}${err}` };
  }
  const home = async () => {
    const h = await mkdtemp(join(tmpdir(), "nomo-ai-cmd-"));
    homes.push(h);
    return h;
  };
  /** A fake installed plugin at `root`: run.sh logs "<entry> <args>" and exits with $EXIT (default 0). */
  const plugin = async (root: string, log: string, exit = 0, version?: string) => {
    await mkdir(join(root, "scripts"), { recursive: true });
    if (version) {
      await mkdir(join(root, ".claude-plugin"), { recursive: true });
      await writeFile(join(root, ".claude-plugin", "plugin.json"), JSON.stringify({ name: "nomo-cc", version }));
    }
    await mkdir(join(root, "dist"), { recursive: true });
    for (const e of ["pair", "reset", "status-cmd", "unpair"]) await writeFile(join(root, "dist", `${e}.mjs`), "");
    await writeFile(join(root, "scripts", "run.sh"), `#!/bin/sh\ne=$(basename "$1" .mjs); shift\necho "$e $*" >> '${log}'\necho "from-${"$"}e"\nexit ${exit}\n`, { mode: 0o755 });
  };

  test("nothing installed: one plain line naming `bunx nomo-ai`, non-zero exit", async () => {
    for (const c of ["pair", "status", "reset", "unpair"]) {
      const r = await cli(await home(), [c]);
      expect(r.code).toBe(1);
      expect(r.out.trim()).toBe("nomo-ai: Nomo is not installed on this computer yet — run `bunx nomo-ai` first.");
    }
  });

  test("runs the ~/.nomo copy's entry; stdout, args and exit code pass through", async () => {
    const h = await home();
    const log = join(h, "calls.log");
    await plugin(join(h, ".nomo", "plugin"), log, 3);
    const r = await cli(h, ["status", "--plain", "claude"]);
    expect(r.code).toBe(3);
    expect(r.out).toBe("from-status-cmd\n");
    expect(await readFile(log, "utf8")).toBe("status-cmd --plain claude\n");
  });

  test("unpair runs the installed unpair entry; args and exit code pass through", async () => {
    const h = await home();
    const log = join(h, "calls.log");
    await plugin(join(h, ".nomo", "plugin"), log, 4);
    const r = await cli(h, ["unpair", "--check"]);
    expect(r.code).toBe(4);
    expect(r.out).toBe("from-unpair\n");
    expect(await readFile(log, "utf8")).toBe("unpair --check\n");
  });

  test("pair = start then wait; `pair code` is the typeable-code form; a failed start does not wait", async () => {
    const h = await home();
    const log = join(h, "calls.log");
    await plugin(join(h, ".nomo", "plugin"), log);
    expect((await cli(h, ["pair"])).code).toBe(0);
    expect((await cli(h, ["pair", "code"])).code).toBe(0);
    expect(await readFile(log, "utf8")).toBe("pair \npair wait\npair --show-code\npair wait\n");
    const h2 = await home();
    const log2 = join(h2, "calls.log");
    await plugin(join(h2, ".nomo", "plugin"), log2, 1);
    expect((await cli(h2, ["pair"])).code).toBe(1);
    expect(await readFile(log2, "utf8")).toBe("pair \n");
  });

  test("pair with Codex installed also wires Codex's notify backstop; not without Codex, not after a failed pair", async () => {
    const h = await home();
    const log = join(h, "calls.log");
    await plugin(join(h, ".nomo", "plugin"), log);
    await mkdir(join(h, ".codex", "plugins", "cache", "nomo", "nomo"), { recursive: true });
    expect((await cli(h, ["pair"])).code).toBe(0);
    expect(await readFile(log, "utf8")).toBe("pair \npair wait\npair wire-notify\n");
    const noCodex = await home();
    await plugin(join(noCodex, ".nomo", "plugin"), join(noCodex, "calls.log"));
    await cli(noCodex, ["pair"]);
    expect(await readFile(join(noCodex, "calls.log"), "utf8")).toBe("pair \npair wait\n");
    const failed = await home();
    await plugin(join(failed, ".nomo", "plugin"), join(failed, "calls.log"), 1);
    await mkdir(join(failed, ".codex", "plugins", "cache", "nomo", "nomo"), { recursive: true });
    await cli(failed, ["pair"]);
    expect(await readFile(join(failed, "calls.log"), "utf8")).toBe("pair \n");
  });

  test("a failed wire-notify is one quiet line and the pairing still exits 0", async () => {
    const h = await home();
    const log = join(h, "calls.log");
    await plugin(join(h, ".nomo", "plugin"), log);
    // run.sh: everything succeeds except wire-notify.
    await writeFile(join(h, ".nomo", "plugin", "scripts", "run.sh"), `#!/bin/sh\ne=$(basename "$1" .mjs); shift\necho "$e $*" >> '${log}'\n[ "$1" = wire-notify ] && exit 1\nexit 0\n`, { mode: 0o755 });
    await mkdir(join(h, ".codex", "plugins", "cache", "nomo", "nomo"), { recursive: true });
    const r = await cli(h, ["pair"]);
    expect(r.code).toBe(0);
    expect(r.out.trim()).toBe("Codex's notify backstop was not wired — $nomo-pair in Codex retries it.");
  });

  test("the copy hooks last ran (the shim stamp) wins over ~/.nomo", async () => {
    const h = await home();
    const log = join(h, "calls.log");
    await plugin(join(h, ".nomo", "plugin"), join(h, "nomo.log"));
    const stamped = join(h, "cache copy", "2.4.2");
    await plugin(stamped, log);
    await mkdir(join(h, ".config", "cc-status"), { recursive: true });
    await writeFile(join(h, ".config", "cc-status", "hook-shim.stamp"), `4 ${stamped}\n`);
    expect((await cli(h, ["reset"])).code).toBe(0);
    expect(await readFile(log, "utf8")).toBe("reset \n");
  });

  test("stamp copy vs ~/.nomo: the higher plugin version runs, whichever it is", async () => {
    for (const [stampV, nomoV, winner] of [["2.3.53", "2.4.2", "nomo"], ["2.5.0", "2.4.2", "stamp"], ["2.10.0", "2.9.9", "stamp"]] as const) {
      const h = await home();
      const log = join(h, "calls.log");
      await plugin(join(h, ".nomo", "plugin"), join(h, "nomo.log"), 0, nomoV);
      const stamped = join(h, "cache", stampV);
      await plugin(stamped, join(h, "stamp.log"), 0, stampV);
      await mkdir(join(h, ".config", "cc-status"), { recursive: true });
      await writeFile(join(h, ".config", "cc-status", "hook-shim.stamp"), `5 ${stamped}\n`);
      expect((await cli(h, ["reset"])).code).toBe(0);
      expect(await readFile(join(h, `${winner}.log`), "utf8")).toBe("reset \n");
      void log;
    }
  });

  test("stale stamp to an old Codex cache copy loses to a newer Claude Code cache copy", async () => {
    const h = await home();
    const old = join(h, ".codex", "plugins", "cache", "nomo", "nomo", "2.3.53");
    await plugin(old, join(h, "old.log"), 0, "2.3.53");
    await plugin(join(h, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.4.2"), join(h, "new.log"), 0, "2.4.2");
    await plugin(join(h, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.3.6"), join(h, "older.log"), 0, "2.3.6");
    await mkdir(join(h, ".config", "cc-status"), { recursive: true });
    await writeFile(join(h, ".config", "cc-status", "hook-shim.stamp"), `5 ${old}\n`);
    expect((await cli(h, ["reset"])).code).toBe(0);
    expect(await readFile(join(h, "new.log"), "utf8")).toBe("reset \n");
    for (const f of ["old.log", "older.log"]) await expect(readFile(join(h, f), "utf8")).rejects.toThrow();
  });

  test("a superseded (.orphaned_at) cache copy is never run, even when it is the highest version", async () => {
    const h = await home();
    const orphan = join(h, ".codex", "plugins", "cache", "nomo", "nomo", "2.9.0");
    await plugin(orphan, join(h, "orphan.log"), 0, "2.9.0");
    await writeFile(join(orphan, ".orphaned_at"), "1");
    await plugin(join(h, ".codex", "plugins", "cache", "nomo", "nomo", "2.4.2"), join(h, "live.log"), 0, "2.4.2");
    expect((await cli(h, ["status"])).code).toBe(0);
    expect(await readFile(join(h, "live.log"), "utf8")).toBe("status-cmd \n");
    await expect(readFile(join(h, "orphan.log"), "utf8")).rejects.toThrow();
  });

  test("~/.nomo runs when it is the newest copy; a copy missing the entry or run.sh does not count", async () => {
    const h = await home();
    await plugin(join(h, ".nomo", "plugin"), join(h, "nomo.log"), 0, "2.5.0");
    await plugin(join(h, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.4.2"), join(h, "cache.log"), 0, "2.4.2");
    const broken = join(h, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.9.0");
    await plugin(broken, join(h, "broken.log"), 0, "2.9.0");
    await rm(join(broken, "dist", "reset.mjs"));
    expect((await cli(h, ["reset"])).code).toBe(0);
    expect(await readFile(join(h, "nomo.log"), "utf8")).toBe("reset \n");
  });

  test("a malformed stamp (one field, or a relative root) is ignored — never code from the current folder", async () => {
    for (const stamp of ["4", "4 relative/plugin"]) {
      const h = await home();
      // A plugin-shaped folder right where a relative root would resolve from the cwd (the home here).
      await plugin(join(h, "4"), join(h, "evil.log"));
      await plugin(join(h, "relative", "plugin"), join(h, "evil.log"));
      await mkdir(join(h, ".config", "cc-status"), { recursive: true });
      await writeFile(join(h, ".config", "cc-status", "hook-shim.stamp"), `${stamp}\n`);
      const r = await cli(h, ["reset"]);
      expect(r.code).toBe(1);
      expect(r.out).toContain("Nomo is not installed on this computer yet");
      await expect(readFile(join(h, "evil.log"), "utf8")).rejects.toThrow();
    }
  });

  test("an unknown word fails clearly and installs nothing; `<cmd> --help` prints help, runs nothing", async () => {
    const h = await home();
    const r = await cli(h, ["instal", "--claude"]);
    expect(r.code).toBe(2);
    expect(r.out).toContain("unknown command: instal");
    expect(r.out).not.toContain("$ claude");
    expect(r.out).not.toContain("Nomo plugin installer"); // the install banner never printed
    const log = join(h, "calls.log");
    await plugin(join(h, ".nomo", "plugin"), log);
    const help = await cli(h, ["pair", "--help"]);
    expect(help.code).toBe(0);
    expect(help.out).toContain("Commands");
    await expect(readFile(log, "utf8")).rejects.toThrow();
  });

  test("`uninstall` is the --uninstall flag: same agent-required rule, same removal", async () => {
    const h = await home();
    expect((await cli(h, ["uninstall"])).code).toBe(2);
    const r = await cli(h, ["uninstall", "--claude"]);
    expect(r.code).toBe(0);
    expect(r.out).toContain("claude plugin uninstall nomo-cc@nomo");
  });

  test("help names the command after how it was run: `nomo` (global short bin) or `bunx nomo-ai`", async () => {
    const h = await home();
    await symlink(NOMO_AI, join(h, "nomo"));
    const short = await cli(h, ["--help"], join(h, "nomo"));
    expect(short.out).toContain("  nomo pair");
    expect(short.out).not.toContain("bunx nomo-ai pair");
    const long = await cli(h, ["--help"]);
    expect(long.out).toContain("  bunx nomo-ai pair");
    // never point anyone at the `nomo` npm package (not ours)
    for (const o of [short.out, long.out]) expect(o).not.toMatch(/(bunx|npx) nomo (pair|status|reset|uninstall)/);
  });
});


describe("the short `nomo` command", () => {
  /** A machine where the Claude leg succeeds (fake `claude`) and `npm` is a fake that logs its argv —
   *  nothing is ever installed globally. npm modes: ok = links <home>/gbin/nomo → this package's bin;
   *  fail = exits 1; offpath = exits 0 but its bin folder is not on PATH. `foreign` puts some other
   *  program called `nomo` on PATH. */
  async function box(npm: "ok" | "fail" | "offpath", opts: { foreign?: boolean } = {}) {
    const h = await mkdtemp(join(tmpdir(), "nomo-ai-short-"));
    homes.push(h);
    const bin = join(h, "bin");
    const gbin = join(h, "gbin");
    await mkdir(bin, { recursive: true });
    await mkdir(gbin, { recursive: true });
    // Like the real one, `claude plugin install` leaves a copy in the plugin cache — the copy
    // `nomo pair` runs, so the summary can name that command.
    await writeFile(join(bin, "claude"), `#!/bin/sh\ncase "$*" in *"plugin install"*) ${fakeCopySh(join(h, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.5.0"))} ;; esac\nexit 0\n`, { mode: 0o755 });
    const log = join(h, "npm.log");
    const install = npm === "ok" ? `ln -s '${NOMO_AI}' '${gbin}/nomo'; exit 0` : npm === "fail" ? "echo npm ERR! boom >&2; exit 1" : "exit 0";
    await writeFile(join(bin, "npm"), `#!/bin/sh\necho "$*" >> '${log}'\ncase "$1" in\n  prefix) echo '${h}/elsewhere'; exit 0 ;;\n  install) ${install} ;;\nesac\nexit 0\n`, { mode: 0o755 });
    if (opts.foreign) await writeFile(join(bin, "nomo"), "#!/bin/sh\necho not ours\n", { mode: 0o755 });
    return { h, log, path: `${bin}:${gbin}:/usr/bin:/bin` };
  }
  async function cli(b: { h: string; path: string }, flags: string[], ua = "") {
    const env = isolatedTestEnv(b.h, { NO_COLOR: "1", PATH: b.path, npm_config_user_agent: ua, NOMO_CC_DIR: join(b.h, "cc") });
    const proc = spawnTestProcess({
      cmd: [Bun.which("node")!, NOMO_AI, ...flags], cwd: b.h, env, stdin: "ignore", stdout: "pipe", stderr: "pipe",
    });
    const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    return { code: await proc.exited, out: `${out}${err}` };
  }
  const npmCalls = async (log: string) => (await readFile(log, "utf8").catch(() => "")).trim();
  /** What the installer recorded for the plugin's own output: "1", "0", or "" (nothing written). */
  const record = async (b: { h: string }) => (await readFile(join(b.h, "cc", "short-command"), "utf8").catch(() => "")).trim();
  const INSTALLED = "Installed the short command: type nomo pair, nomo status or nomo reset from any folder.";
  const FAILED = "Could not install the short nomo command — bunx nomo-ai pair works the same.";

  test("installed automatically after the agent, no question; the hints switch to `nomo`", async () => {
    const b = await box("ok");
    const r = await cli(b, ["--claude"]);
    expect(r.code).toBe(0);
    expect(r.out).not.toContain("(Y/n)");
    expect(r.out).toContain("$ npm install -g nomo-ai");
    expect(r.out).toContain(INSTALLED);
    expect(await npmCalls(b.log)).toBe("install -g nomo-ai");
    expect(r.out).toContain("`nomo pair` from any folder");
    expect(await record(b)).toBe("1");
    // and from now on the help leads with the short form
    const help = (await cli(b, ["--help"])).out;
    expect(help).toContain("  nomo pair");
    expect(help).not.toContain("bunx nomo-ai pair");
    expect(help).not.toMatch(/(bunx|npx) nomo (pair|status|reset|unpair|uninstall)/);
  });

  test("without the short command, hints name the runner this came through: npx (npm) or bunx", async () => {
    const b = await box("ok");
    const npm = await cli(b, ["--claude", "--no-global"], "npm/11.6.0 node/v22.23.4 darwin arm64 workspaces/false");
    expect(npm.out).toContain("run `npx nomo-ai pair` from any folder");
    expect(npm.out).not.toContain("bunx");
    const npmHelp = (await cli(b, ["--help"], "npm/11.6.0 node/v22.23.4 darwin arm64 workspaces/false")).out;
    expect(npmHelp).toContain("  npx nomo-ai pair");
    expect(npmHelp).not.toContain("bunx nomo-ai");
    const bun = await cli(b, ["--claude", "--no-global"], "bun/1.4.4 npm/? node/v24.3.0 darwin arm64");
    expect(bun.out).toContain("run `bunx nomo-ai pair` from any folder");
    const bunHelp = (await cli(b, ["--help"], "bun/1.4.4 npm/? node/v24.3.0 darwin arm64")).out;
    expect(bunHelp).toContain("  bunx nomo-ai pair");
    expect(bunHelp).toContain("  npx nomo-ai              same, without bun");
  });

  test("-y installs it too", async () => {
    const b = await box("ok");
    const r = await cli(b, ["--claude", "-y"]);
    expect(r.code).toBe(0);
    expect(await npmCalls(b.log)).toBe("install -g nomo-ai");
    expect(r.out).toContain(INSTALLED);
  });

  test("--no-global skips it silently; hints keep `bunx nomo-ai`; --help lists the flag", async () => {
    const b = await box("ok");
    const r = await cli(b, ["--claude", "--no-global"]);
    expect(r.code).toBe(0);
    expect(await npmCalls(b.log)).toBe("");
    expect(r.out).not.toContain("short");
    expect(r.out).toContain("`bunx nomo-ai pair` from any folder");
    expect(await record(b)).toBe("0");
    const help = (await cli(b, ["--help"])).out;
    expect(help).toContain("--no-global");
    expect(help).toContain("  bunx nomo-ai pair");
  });

  test("a failed install is one calm line, the exit status stays 0, hints keep `bunx nomo-ai`", async () => {
    const b = await box("fail");
    const r = await cli(b, ["--claude"]);
    expect(r.code).toBe(0);
    expect(r.out).toContain(FAILED);
    expect(r.out).not.toContain("npm ERR!"); // the package manager's own output is not shown
    expect(r.out).toContain("`bunx nomo-ai pair` from any folder");
    expect(await record(b)).toBe("0");
  });

  test("installed but its bin folder is not on PATH: says which folder, keeps `bunx nomo-ai`", async () => {
    const b = await box("offpath");
    const r = await cli(b, ["--claude"]);
    expect(r.code).toBe(0);
    expect(r.out).toContain(`Installed, but ${b.h}/elsewhere/bin is not on your PATH`);
    expect(r.out).toContain("`bunx nomo-ai pair` from any folder");
  });

  test("another program called `nomo` on PATH: not installed, not run, one line, `bunx nomo-ai` kept", async () => {
    const b = await box("ok", { foreign: true });
    const r = await cli(b, ["--claude"]);
    expect(r.out).toContain("Another program called `nomo` is already on your PATH");
    expect(r.out).not.toContain("not ours"); // never executed
    expect(await npmCalls(b.log)).toBe("");
    expect(r.out).toContain("`bunx nomo-ai pair` from any folder");
  });

  test("ours at this version already on PATH: not reinstalled, one line, hints use `nomo`", async () => {
    const b = await box("ok");
    await symlink(NOMO_AI, join(b.h, "gbin", "nomo"));
    const r = await cli(b, ["--claude"]);
    expect(await npmCalls(b.log)).toBe("");
    expect(r.out).toContain("The short command is already installed");
    expect(r.out).toContain("`nomo pair` from any folder");
  });

  test("ours at another version: reinstalled", async () => {
    const b = await box("ok");
    const pkg = join(b.h, "oldpkg");
    await mkdir(join(pkg, "bin"), { recursive: true });
    await writeFile(join(pkg, "package.json"), JSON.stringify({ name: "nomo-ai", version: "0.0.1" }));
    await writeFile(join(pkg, "bin", "nomo-ai.mjs"), "", { mode: 0o755 });
    await symlink(join(pkg, "bin", "nomo-ai.mjs"), join(b.h, "gbin", "nomo"));
    const r = await cli(b, ["--claude"]);
    expect(await npmCalls(b.log)).toBe("install -g nomo-ai");
    expect(r.out).toContain(INSTALLED);
  });

  test("-n only shows the plan; --global is still accepted", async () => {
    const b = await box("ok");
    const dry = await cli(b, ["--claude", "-n"]);
    expect(dry.code).toBe(0);
    expect(dry.out).toContain("would run: npm install -g nomo-ai");
    expect(dry.out).not.toContain(INSTALLED);
    expect(await npmCalls(b.log)).toBe("");
    expect(await record(b)).toBe(""); // a dry run writes nothing
    const r = await cli(b, ["--claude", "--global"]);
    expect(r.code).toBe(0);
    expect(await npmCalls(b.log)).toBe("install -g nomo-ai");
  });

  test("uninstall leaves the short command and names how to remove it", async () => {
    const b = await box("ok");
    await symlink(NOMO_AI, join(b.h, "gbin", "nomo"));
    const r = await cli(b, ["uninstall", "--claude"]);
    expect(r.code).toBe(0);
    expect(r.out).toContain("The short `nomo` command stays. To remove it too: npm uninstall -g nomo-ai");
    expect(await npmCalls(b.log)).toBe("");
  });
});

describe("bunx nomo-ai --devin", () => {
  async function nomoAi(flags: string[], setup: (home: string, bin: string) => Promise<void> = async () => {}): Promise<{ code: number; out: string }> {
    const home = await mkdtemp(join(tmpdir(), "nomo-ai-devin-"));
    homes.push(home);
    const bin = join(home, "bin");
    await mkdir(bin, { recursive: true });
    for (const name of ["claude", "codex"]) await writeFile(join(bin, name), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    await setup(home, bin);
    const proc = spawnTestProcess({
      cmd: [Bun.which("node")!, NOMO_AI, ...flags],
      cwd: home,
      env: isolatedTestEnv(home, { NO_COLOR: "1", PATH: `${bin}:/usr/bin:/bin` }),
      stdout: "pipe",
      stderr: "pipe",
    });
    const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    return { code: await proc.exited, out: `${out}${err}` };
  }

  test("--devin is a known flag and appears in --help with its uninstall line", async () => {
    const help = await nomoAi(["--help"]);
    expect(help.out).toContain("--devin");
    expect(help.out).toContain("bunx nomo-ai uninstall --devin");
    const r = await nomoAi(["--dry-run", "--devin"]);
    expect(r.out).not.toContain("unknown");
    expect(r.code).toBe(0);
  });

  test("--dry-run plan names the clone + devin-install.mjs, and the pair command for Devin-only users", async () => {
    const r = await nomoAi(["--dry-run", "--devin"]);
    expect(r.out).toContain("git clone --depth 1 https://github.com/KarrixLee/nomo.git");
    expect(r.out).toContain(".nomo/plugin/scripts/devin-install.mjs");
    expect(r.out).not.toContain("claude plugin");
  });

  test("detect: devin on PATH or ~/.config/devin exists; skipped under --all when undetected", async () => {
    const none = await nomoAi(["--dry-run", "--all"]);
    expect(none.out).toContain("Devin was not found on this machine — skipped");
    expect(none.out).not.toContain("devin-install.mjs");
    expect(none.code).toBe(0);
    const onPath = await nomoAi(["--dry-run", "--all"], async (_h, bin) => { await writeFile(join(bin, "devin"), "#!/bin/sh\nexit 0\n", { mode: 0o755 }); });
    expect(onPath.out).toContain("devin-install.mjs");
    const dir = await nomoAi(["--dry-run", "--all"], async (home) => { await mkdir(join(home, ".config", "devin"), { recursive: true }); });
    expect(dir.out).toContain("devin-install.mjs");
  });

  test("installed() reads the devin-status.mjs marker from ~/.config/devin/config.json", async () => {
    const r = await nomoAi(["--dry-run", "--devin"], async (home) => {
      await mkdir(join(home, ".config", "devin"), { recursive: true });
      await writeFile(join(home, ".config", "devin", "config.json"), JSON.stringify({ hooks: { Stop: [{ hooks: [{ type: "command", command: "'/r/scripts/run.sh' '/r/dist/devin-status.mjs'" }] }] } }));
    });
    expect(r.out).toContain("already installed");
    expect(r.out).toContain("config.json");
  });

  test("the native Devin plugin already installed: reported as installed, nothing cloned, /nomo:pair (not /nomo-pair)", async () => {
    const pluginInstall = async (home: string) => {
      const dir = join(home, ".local", "share", "devin", "cli", "plugins");
      await mkdir(dir, { recursive: true });
      await writeFile(join(dir, "lock.json"), JSON.stringify({ resolved: [{ name: "nomo", source: "KarrixLee/nomo" }] }));
    };
    const dry = await nomoAi(["--dry-run", "--devin"], pluginInstall);
    expect(dry.out).toContain("already installed as a Devin plugin");
    expect(dry.out).not.toContain("devin-install.mjs");
    let home = "";
    const real = await nomoAi(["--devin", "-y", "--no-global"], async (h) => { home = h; await pluginInstall(h); });
    expect(real.code).toBe(0);
    expect(real.out).toContain("already installed as a Devin plugin");
    expect(real.out).toContain("/nomo:pair");
    expect(real.out).not.toContain("/nomo-pair");
    expect(existsSync(join(home, ".nomo"))).toBe(false);
  });

  test("--uninstall needs an agent flag: no picker, nothing run", async () => {
    const r = await nomoAi(["--uninstall"]);
    expect(r.code).toBe(2);
    expect(r.out).toContain("--uninstall needs to know which agent");
    expect((await nomoAi(["--uninstall", "-y"])).code).toBe(2);
  });

  test("--uninstall --devin runs ~/.nomo's devin-install.mjs --uninstall; -y is accepted", async () => {
    let log = "";
    const r = await nomoAi(["--uninstall", "--devin", "-y"], async (home) => {
      const scripts = join(home, ".nomo", "plugin", "scripts");
      await mkdir(scripts, { recursive: true });
      log = join(home, "argv.log");
      await writeFile(join(scripts, "devin-install.mjs"), `import { writeFileSync } from "node:fs";\nwriteFileSync(${JSON.stringify(log)}, process.argv.slice(2).join(" "));\n`);
    });
    expect(r.code).toBe(0);
    expect(await readFile(log, "utf8")).toBe("--uninstall");
    expect(r.out).not.toContain("claude plugin");
  });

  test("--uninstall with no ~/.nomo checkout fails loudly and names the long form", async () => {
    const r = await nomoAi(["--uninstall", "--cursor"]);
    expect(r.code).toBe(1);
    expect(r.out).toContain("cursor-install.mjs --uninstall");
  });

  test("--uninstall for a host-owned install prints the host's command and runs nothing", async () => {
    const r = await nomoAi(["--uninstall", "--claude", "--codex"]);
    expect(r.code).toBe(0);
    expect(r.out).toContain("claude plugin uninstall nomo-cc@nomo");
    expect(r.out).toContain("codex plugin remove nomo@nomo");
    expect(r.out).not.toContain("$ claude");
  });

  test("--ref note lists Devin among the pinned agents", async () => {
    const r = await nomoAi(["--dry-run", "--devin", "--ref", "dev"]);
    expect(r.out).toContain("(OpenCode, Cursor, Antigravity, Devin) only");
    expect(r.out).not.toContain("None of them is selected");
  });
});

// Driven through a REAL pseudo-terminal (Bun.spawn's `terminal`), because the picker and the pair
// question only exist when stdin AND stdout are TTYs. The pair entry is the fake copy's run.sh, which
// only logs — no browser, no network.
describe("one step: detected agents open ticked, then `Pair your phone now?`", () => {
  const QUESTION = "Pair your phone now? [Y/n]";
  async function session(flags: string[], opts: { paired?: boolean; env?: Record<string, string | undefined>; tty?: boolean; codex?: boolean } = {}) {
    const h = await mkdtemp(join(tmpdir(), "nomo-ai-tty-"));
    homes.push(h);
    const bin = join(h, "bin");
    const copy = join(h, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.5.0");
    await mkdir(bin, { recursive: true });
    await writeFile(join(bin, "claude"), `#!/bin/sh\ncase "$*" in *"plugin install"*) ${fakeCopySh(copy)} ;; esac\nexit 0\n`, { mode: 0o755 });
    // A fake `codex` whose `plugin add` leaves Codex's cache entry, the way installed() detects it.
    if (opts.codex) await writeFile(join(bin, "codex"), `#!/bin/sh\ncase "$*" in *"plugin add"*) mkdir -p '${join(h, ".codex", "plugins", "cache", "nomo", "nomo")}' ;; esac\nexit 0\n`, { mode: 0o755 });
    const cc = join(h, "cc");
    const pair = async () => {
      await mkdir(cc, { recursive: true });
      await writeFile(join(cc, "config.json"), JSON.stringify({ url: "https://x", pairingId: "p", pcSecret: "s", e2eKeyB64: "k" }));
    };
    if (opts.paired) await pair();
    let out = "";
    const decoder = new TextDecoder();
    const env = isolatedTestEnv(h, { NO_COLOR: "1", PATH: `${bin}:/usr/bin:/bin`, NOMO_CC_DIR: cc, CI: undefined, ...opts.env });
    const cmd = [Bun.which("node")!, NOMO_AI, "--no-global", ...flags];
    const proc = opts.tty === false
      ? spawnTestProcess({ cmd, cwd: h, env, stdin: "ignore", stdout: "pipe", stderr: "pipe" })
      : spawnTestProcess({ cmd, cwd: h, env, terminal: { cols: 160, rows: 50, data: (_t, d) => { out += decoder.decode(d); } } });
    if (opts.tty === false) {
      void Promise.all([new Response(proc.stdout as ReadableStream).text(), new Response(proc.stderr as ReadableStream).text()]).then(([o, e]) => { out = o + e; });
    }
    let exited = false;
    const code = proc.exited.then(async (c) => { await Bun.sleep(100); exited = true; return c; });
    const waitFor = async (text: string) => {
      for (const end = Date.now() + 10_000; !out.includes(text);) {
        if (exited || Date.now() > end) throw new Error(`never saw ${JSON.stringify(text)} in:\n${out}`);
        await Bun.sleep(20);
      }
    };
    return {
      waitFor,
      type: (s: string) => proc.terminal!.write(s),
      done: async () => ({ code: await code, out }),
      calls: async () => (await readFile(join(copy, "calls.log"), "utf8").catch(() => "")),
      pair,
    };
  }

  test("the picker opens with detected agents ticked and undetected ones not; Enter installs them", async () => {
    const s = await session(["--dry-run"]);
    await s.waitFor("enter install the ticked agents · space tick/untick");
    s.type("\r");
    const r = await s.done();
    expect(r.code).toBe(0);
    expect(r.out).toContain("[*] Claude Code  (detected)");
    expect(r.out).toContain("[ ] OpenAI Codex  (not detected)");
    expect(r.out).toContain("would run: claude plugin install nomo-cc@nomo -y");
    expect(r.out).not.toContain("would run: codex");
    expect(r.out).not.toContain(QUESTION); // --dry-run never asks
    expect(await s.calls()).toBe("");
  });

  test("a terminal install asks once; Enter runs exactly `nomo pair` (start, then wait); the list is restarts only", async () => {
    const s = await session([]);
    await s.waitFor("enter install");
    s.type("\r");
    await s.waitFor(QUESTION);
    await s.pair(); // what a successful scan leaves behind
    s.type("\r");
    const r = await s.done();
    expect(r.code).toBe(0);
    expect(await s.calls()).toBe("pair \npair wait\n");
    expect(r.out).toContain("What's left:\r\n  1. Restart Claude Code so Nomo's hooks load.");
    expect(r.out).not.toContain("Pair your phone: run");
    expect(r.out).not.toContain("already paired");
  });

  test("Codex installed in this run: yes pairs, then wires Codex's notify backstop; declining wires nothing", async () => {
    const yes = await session([], { codex: true });
    await yes.waitFor("enter install");
    yes.type("\r");
    await yes.waitFor(QUESTION);
    yes.type("\r");
    await yes.done();
    expect(await yes.calls()).toBe("pair \npair wait\npair wire-notify\n");
    const no = await session([], { codex: true });
    await no.waitFor("enter install");
    no.type("\r");
    await no.waitFor(QUESTION);
    no.type("n\r");
    await no.done();
    expect(await no.calls()).toBe("");
  });

  test("named agent flags still get the question on a terminal", async () => {
    const s = await session(["--claude"]);
    await s.waitFor(QUESTION);
    s.type("y\r");
    await s.done();
    expect(await s.calls()).toBe("pair \npair wait\n");
  });

  test("declining pairs nothing and leads the list with the later command (pair before the restart)", async () => {
    const s = await session([]);
    await s.waitFor("enter install");
    s.type("\r");
    await s.waitFor(QUESTION);
    s.type("n\r");
    const r = await s.done();
    expect(r.code).toBe(0);
    expect(await s.calls()).toBe("");
    expect(r.out).toContain("1. Pair your phone: run `bunx nomo-ai pair` from any folder, then scan the QR code with the Nomo app.");
    expect(r.out).toContain("2. Restart Claude Code so Nomo's hooks load.");
  });

  test("already paired: no question, no pair step, one line saying so", async () => {
    const s = await session(["--claude"], { paired: true });
    const r = await s.done();
    expect(r.out).not.toContain(QUESTION);
    expect(r.out).toContain("This computer is already paired with your phone.");
    expect(r.out).not.toContain("Pair your phone:");
    expect(await s.calls()).toBe("");
  });

  test("--yes, CI and a non-terminal run never ask and never pair", async () => {
    for (const [flags, opts] of [
      [["-y"], {}],
      [["--claude"], { env: { CI: "true" } }],
      [["--claude"], { tty: false }],
    ] as const) {
      const s = await session([...flags], opts);
      const r = await s.done();
      expect(r.code).toBe(0);
      expect(r.out).not.toContain(QUESTION);
      expect(r.out).toContain("1. Pair your phone: run `bunx nomo-ai pair`");
      expect(await s.calls()).toBe("");
    }
  });
});

describe("after an install, an engine that cannot run here is named (plan 4.1)", () => {
  const ENGINE = process.platform === "darwin" ? "nomo-darwin" : `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`;
  /** The Claude leg succeeds and leaves a cache copy; `binSh` then shapes that copy's bin/ ("" = none). */
  async function install(binSh: string, nodeArgs: (h: string) => Promise<string[]> = async () => []): Promise<string> {
    const h = await mkdtemp(join(tmpdir(), "nomo-ai-engine-"));
    homes.push(h);
    const root = join(h, ".claude", "plugins", "cache", "nomo", "nomo-cc", "2.5.5");
    await mkdir(join(h, "bin"), { recursive: true });
    await writeFile(join(h, "bin", "claude"), `#!/bin/sh\ncase "$*" in *"plugin install"*) ${fakeCopySh(root)} && cd '${root}' && ${binSh || ":"} ;; esac\nexit 0\n`, { mode: 0o755 });
    const proc = spawnTestProcess({
      cmd: [Bun.which("node")!, ...(await nodeArgs(h)), NOMO_AI, "--claude", "--no-global"], cwd: h, stdin: "ignore", stdout: "pipe", stderr: "pipe",
      env: isolatedTestEnv(h, { NO_COLOR: "1", PATH: `${join(h, "bin")}:/usr/bin:/bin`, NOMO_CC_DIR: join(h, "cc") }),
    });
    const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    expect(await proc.exited).toBe(0);
    return `${out}${err}`;
  }

  test("a 2.5.5 copy with no binary for this system: one warning, and the install still succeeds", async () => {
    const out = await install("mkdir -p bin && : > bin/nomo-other");
    expect(out).toMatch(/^Warning: Nomo has no engine for this system \(\S+ \S+\), so its hooks stay silent on this computer\.$/m);
  });

  // NOM-263: os.machine() exists only from Node 18.9 (and 16.18), and package.json promises node >=18. A
  // missing NAMED export fails at link time, before any line runs, so a named import of it kills every
  // command on 18.0–18.8. Simulated faithfully: a resolve hook serves node:os without `machine`, exactly
  // the module those versions have, and the import is linked against it.
  test("on Node 18.0–18.8 (no os.machine): the installer still links, installs and names the system", async () => {
    const oldNodeOs = async (h: string) => {
      const hooks = `import os from "node:os";
const names = Object.keys(os).filter((k) => k !== "machine");
const shim = 'import os from "node:os"; export default os; ' + names.map((n) => "export const " + n + " = os." + n + ";").join(" ");
export async function resolve(specifier, context, next) {
  if ((specifier === "node:os" || specifier === "os") && !context.parentURL?.startsWith("data:")) {
    return { url: "data:text/javascript," + encodeURIComponent(shim), shortCircuit: true };
  }
  return next(specifier, context);
}`;
      const file = join(h, "node-18.4-os.mjs");
      await writeFile(file, `import { register } from "node:module";\nregister(${JSON.stringify(`data:text/javascript,${encodeURIComponent(hooks)}`)});\n`);
      return ["--no-deprecation", "--import", file];
    };
    const out = await install("mkdir -p bin && : > bin/nomo-other", oldNodeOs);
    expect(out).not.toContain("does not provide an export named");
    expect(out).toMatch(/^Warning: Nomo has no engine for this system \(\S+ \S+\), so its hooks stay silent on this computer\.$/m);
  });

  test("a binary that is there but not executable: names the file and the fix", async () => {
    const out = await install(`mkdir -p bin && : > bin/${ENGINE}`);
    expect(out).toContain(`Warning: the Nomo engine cannot run: `);
    expect(out).toContain(`/bin/${ENGINE}\n  Reinstall, or make it executable: chmod +x '`);
  });

  test("an executable binary, or a 2.5.4 copy with no bin/ at all: no warning", async () => {
    for (const binSh of [`mkdir -p bin && : > bin/${ENGINE} && chmod +x bin/${ENGINE}`, ""]) {
      const out = await install(binSh);
      expect({ binSh, warned: out.includes("Warning:") }).toEqual({ binSh, warned: false });
    }
  });
});

describe("Windows: the installer and its commands refuse before writing anything (NOM-305)", () => {
  const WINDOWS_LINE = "Nomo doesn't support Windows yet. It runs on macOS and Linux. Details: https://docs.nomo.gg/setup/install\n";
  // process.platform as native Windows reports it, set before nomo-ai.mjs loads.
  const AS_WIN32 = `data:text/javascript,Object.defineProperty(process,"platform",{value:"win32"})`;

  for (const argv of [["--yes", "--claude"], ["--all"], ["pair"], ["status"]]) {
    test(`nomo-ai ${argv.join(" ")}: the Windows line on stderr, exit 1, nothing written`, async () => {
      const home = await mkdtemp(join(tmpdir(), "nomo-ai-win-"));
      homes.push(home);
      const proc = spawnTestProcess({
        cmd: ["node", "--import", AS_WIN32, NOMO_AI, ...argv],
        cwd: home,
        env: isolatedTestEnv(home, { NO_COLOR: "1" }),
        stdout: "pipe",
        stderr: "pipe",
      });
      const [out, err, code] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
      expect({ code, out, err }).toEqual({ code: 1, out: "", err: WINDOWS_LINE });
      expect(existsSync(join(home, ".nomo"))).toBe(false);
      expect(existsSync(join(home, ".config"))).toBe(false);
    });
  }
});
