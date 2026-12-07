// `bunx nomo-ai --cursor` (bin/nomo-ai.mjs): how the top-level installer plans the Cursor leg. The leg itself,
// the merge into Cursor's hooks.json, is `nomo setup cursor-install` since NOM-340 (engine/src/setup/cursor.rs),
// tested in spec/behaviour/ag/cursor-installer-*.test.ts and its Rust unit tests.
//
// The real ~/.cursor is never read or written — CURSOR_CONFIG_DIR and HOME both point into the temp dir.

import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { createProcessHygiene, isolatedTestEnv } from "../src/test/process-hygiene";

const { spawnTestProcess } = createProcessHygiene();
const NOMO_AI = join(import.meta.dir, "../bin/nomo-ai.mjs");

const tmps: string[] = [];
afterEach(async () => {
  await Promise.all(tmps.splice(0).map((d) => rm(d, { recursive: true, force: true })));
});

/** A temp dir with an empty Cursor config dir and a HOME path. */
async function box(): Promise<{ tmp: string; cursor: string; home: string }> {
  const tmp = await realpath(await mkdtemp(join(tmpdir(), "nomo-cursor-install-")));
  tmps.push(tmp);
  const cursor = join(tmp, "cursor-config");
  await mkdir(cursor, { recursive: true });
  return { tmp, cursor, home: join(tmp, "home") };
}

/** Today's Cursor status line for `root` (installer_lines.rs cursor_command). */
const ours = (root: string) =>
  `if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ` +
  `[ -x '${root}/bin/'"$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok"'${root}/bin/'"$NOMOB" -nt '${root}/bin/'"$NOMOB" ] && exec '${root}/bin/'"$NOMOB" cursor-status; '${root}/scripts/run.sh' '${root}/dist/cursor-status.mjs'`;

describe("bunx nomo-ai --cursor", () => {
  async function plan(setup: (home: string, cursor: string) => Promise<void>): Promise<string> {
    const b = await box();
    await mkdir(b.home, { recursive: true });
    await setup(b.home, b.cursor);
    const proc = spawnTestProcess({
      cmd: ["node", NOMO_AI, "--dry-run", "--cursor"],
      cwd: b.tmp,
      env: isolatedTestEnv(b.home, { NO_COLOR: "1", CURSOR_CONFIG_DIR: b.cursor }),
      stdout: "pipe",
      stderr: "pipe",
    });
    const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    await proc.exited;
    return `${out}${err}`;
  }

  /** `nomo-ai --dry-run <flags>` on a machine that has Claude Code and Codex but NO Cursor: PATH is a
   *  temp bin (stub `claude`/`codex`) plus the system dirs (for git), and CURSOR_CONFIG_DIR is absent. */
  async function noCursor(flags: string[]): Promise<{ code: number; out: string }> {
    const b = await box();
    await rm(b.cursor, { recursive: true });
    const bin = join(b.tmp, "bin");
    await mkdir(bin, { recursive: true });
    await mkdir(b.home, { recursive: true });
    for (const name of ["claude", "codex"]) await writeFile(join(bin, name), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    const proc = spawnTestProcess({
      cmd: [Bun.which("node")!, NOMO_AI, "--dry-run", ...flags],
      cwd: b.tmp,
      env: isolatedTestEnv(b.home, { NO_COLOR: "1", CURSOR_CONFIG_DIR: b.cursor, PATH: `${bin}:/usr/bin:/bin` }),
      stdout: "pipe",
      stderr: "pipe",
    });
    const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    return { code: await proc.exited, out: `${out}${err}` };
  }

  test("--all on a machine without Cursor skips it with a note instead of failing the run", async () => {
    const r = await noCursor(["--all"]);
    expect(r.out).toContain("Cursor was not found on this machine — skipped");
    expect(r.out).toContain("--cursor");
    expect(r.out).not.toContain("cursor-install.mjs"); // neither planned nor run
    expect(r.out).not.toContain("FAILED");
    expect(r.code).toBe(0);
    // The agents that ARE there are still installed.
    expect(r.out).toContain("claude plugin install nomo-cc@nomo");
    expect(r.out).toContain("opencode-install.sh");
  });

  test("an explicit --cursor is never skipped, with or without --all", async () => {
    for (const flags of [["--cursor"], ["--all", "--cursor"]]) {
      const r = await noCursor(flags);
      expect(r.out).not.toContain("Cursor was not found");
      expect(r.out).toContain("cursor-install.mjs");
    }
  });

  test("fresh: clones the checkout and runs the Cursor installer from it (dry run writes nothing)", async () => {
    const out = await plan(async () => {});
    expect(out).toContain("git clone --depth 1 https://github.com/KarrixLee/nomo.git");
    expect(out).toContain(".nomo/plugin/scripts/cursor-install.mjs");
    expect(out).not.toContain("claude plugin");
  });

  test("already installed (our command is in hooks.json): the row says it refreshes", async () => {
    const out = await plan(async (_home, cursor) => {
      await writeFile(join(cursor, "hooks.json"), JSON.stringify({ version: 1, hooks: { stop: [{ command: ours("/somewhere/plugin") }] } }));
    });
    expect(out).toContain("already installed");
  });
});
