// Tests for the pre-2.5.7 installer paths kept as forwarders (NOM-340): plugin/scripts/{cursor,devin,antigravity}-
// install.mjs (through setup-forward.mjs) and opencode-install.sh. Installers from before 2.5.7 run these paths
// after they pull ~/.nomo; each must hand over to its copy's own engine as `<engine> setup <leg> <args>`, and
// refuse, in one line and without running it, an engine that has no `setup` (a pre-2.5.7 engine exits 0 in
// silence on a name it does not know) or no engine at all.
//
// Each case runs from a throwaway plugin root (scripts/ + bin/<engine>) with a sandbox HOME. "Current" is the
// developer's build in plugin/bin (tools/dev-bin.sh; CI builds it before `bun test test/`).

import { chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { createProcessHygiene, isolatedTestEnv } from "../src/test/process-hygiene";

const { spawnTestProcess } = createProcessHygiene();
const SCRIPTS = join(import.meta.dir, "../plugin/scripts");
const ENGINE = process.platform === "darwin" ? "nomo-darwin" : `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`;
const CURRENT = join(import.meta.dir, "../plugin/bin", ENGINE);
const NODE = Bun.which("node") ?? "node";

/** Each leg and the first line its own `--uninstall` prints on an empty machine. */
const LEGS = [
  ["cursor", "cursor-install: hooks    -> no Nomo entries found\n"],
  ["devin", "devin-install: no Nomo hooks found in Devin's config\n"],
  ["antigravity", "Nomo wasn't set up in Antigravity, so there was nothing to remove.\n"],
] as const;

/** A pre-2.5.7 engine: `--entries` without `setup`; anything else leaves a mark and exits 0, as 2.5.6 did. */
const stale = (mark: string) => `#!/bin/sh\nif [ "$1" = --entries ]; then printf 'cc-status\\npair\\n'; exit 0; fi\ntouch '${mark}'\nexit 0\n`;
/** An engine with `setup` that shows what it was handed and exits 7 (or kills itself with SIGTERM). */
const ECHO = `#!/bin/sh\nif [ "$1" = --entries ]; then printf 'cc-status\\nsetup\\n'; exit 0; fi\necho "ran: $*"\n[ "$3" = --term ] && kill -TERM $$\nexit 7\n`;

let dirs: string[] = [];
afterEach(() => {
  for (const d of dirs) rmSync(d, { recursive: true, force: true });
  dirs = [];
});

/** A plugin root holding the forwarders and `engine` (a file to copy, a script body, or none). */
function box(engine: { copy: string } | { script: string } | null) {
  const tmp = realpathSync(mkdtempSync(join(tmpdir(), "nomo-forwarders-"))); // node reports the script's real path
  dirs.push(tmp);
  const root = join(tmp, "root");
  cpSync(SCRIPTS, join(root, "scripts"), { recursive: true });
  mkdirSync(join(root, "bin"));
  const bin = join(root, "bin", ENGINE);
  if (engine && "copy" in engine) copyFileSync(engine.copy, bin);
  if (engine && "script" in engine) writeFileSync(bin, engine.script);
  if (engine) chmodSync(bin, 0o755);
  const home = join(tmp, "home");
  mkdirSync(home);
  return { tmp, root, bin, home, mark: join(tmp, "ran") };
}

async function run(b: ReturnType<typeof box>, argv: string[]) {
  const proc = spawnTestProcess({
    cmd: argv,
    cwd: b.tmp,
    env: isolatedTestEnv(b.home, { XDG_CACHE_HOME: join(b.home, ".cache"), CURSOR_CONFIG_DIR: join(b.home, ".cursor") }),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  return { code: await proc.exited, out, err };
}

describe.skipIf(process.platform === "win32")("pre-2.5.7 installer paths forward to `nomo setup`", () => {
  test("the developer's build lists `setup` (run tools/dev-bin.sh)", async () => {
    const r = Bun.spawnSync([CURRENT, "--entries"]);
    expect(r.stdout.toString().split("\n")).toContain("setup");
  });

  for (const [agent, line] of LEGS) {
    for (const runtime of ["node", "bun"] as const) {
      test(`${agent}-install.mjs --uninstall under ${runtime} runs the engine's own leg`, async () => {
        const b = box({ copy: CURRENT });
        const r = await run(b, [runtime === "node" ? NODE : process.execPath, join(b.root, "scripts", `${agent}-install.mjs`), "--uninstall"]);
        expect([r.code, r.out.split("\n")[0] + "\n"]).toEqual([0, line]);
        expect(readdirSync(b.home)).toEqual([]);
      });
    }

    test(`${agent}-install.mjs refuses a pre-2.5.7 engine in one line and never runs it`, async () => {
      const b = box(null);
      writeFileSync(b.bin, stale(b.mark), { mode: 0o755 });
      const r = await run(b, [NODE, join(b.root, "scripts", `${agent}-install.mjs`), "--uninstall"]);
      expect([r.code, r.out, r.err]).toEqual([1, "", `${agent}-install: ${b.bin} has no \`nomo setup\` (older than 2.5.7), so nothing was changed — update Nomo (bunx nomo-ai@latest) and try again\n`]);
      expect(existsSync(b.mark)).toBe(false);
      expect(readdirSync(b.home)).toEqual([]);
    });

    test(`${agent}-install.mjs with no engine says so in one line`, async () => {
      const b = box(null);
      const r = await run(b, [NODE, join(b.root, "scripts", `${agent}-install.mjs`)]);
      expect([r.code, r.out, r.err]).toEqual([1, "", `${agent}-install: ${b.bin} is missing — this copy of Nomo has no engine for this computer\n`]);
    });
  }

  test("arguments, exit status and a killing signal pass through", async () => {
    const b = box({ script: ECHO });
    let r = await run(b, [NODE, join(b.root, "scripts", "devin-install.mjs"), "--uninstall", "a b"]);
    expect([r.code, r.out, r.err]).toEqual([7, "ran: setup devin-install --uninstall a b\n", ""]);
    r = await run(b, [NODE, join(b.root, "scripts", "cursor-install.mjs"), "--term"]);
    expect([r.code, r.out]).toEqual([128 + 15, "ran: setup cursor-install --term\n"]);
  });

  test("opencode-install.sh refuses a pre-2.5.7 engine in one line and never runs it", async () => {
    const b = box(null);
    writeFileSync(b.bin, stale(b.mark), { mode: 0o755 });
    const r = await run(b, [join(b.root, "scripts", "opencode-install.sh")]);
    expect([r.code, r.out, r.err]).toEqual([1, "", expect.stringMatching(/^opencode-install: .*\/bin\/nomo-[^ ]+ has no `nomo setup` \(older than 2\.5\.7\), so nothing was changed — [^\n]*\n$/)]);
    expect(existsSync(b.mark)).toBe(false);
    expect(readdirSync(b.home)).toEqual([]);
  });
});
