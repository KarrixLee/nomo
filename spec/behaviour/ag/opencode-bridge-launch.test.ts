// AG: how the OpenCode plugin starts its bridge (plan 3.9, NOM-245). The plugin is in-process JavaScript, so it
// starts its root's engine binary itself — `<root>/bin/nomo-<platform> opencode-bridge`, no shell in between —
// and falls back to the launcher every older layout has (`scripts/run.sh <root>/dist/opencode-bridge.mjs`)
// when that binary is missing or not executable. Both are observed on a plugin copy whose binary and run.sh
// are stand-ins that record how they were started, so the cases are the same under either engine.
import { expect } from "bun:test";
import { chmodSync, readFileSync, realpathSync, renameSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { spec, type Sandbox } from "../../harness";

/** This system's engine name, by run.sh's rule. */
function engineName(): string {
  if (process.platform === "darwin") return "nomo-darwin";
  return `nomo-linux-${readFileSync("/proc/sys/kernel/arch", "utf8").trim()}`;
}

/** A stand-in that records `$0`, its arguments and its parent's command, then stays unpaired (the plugin
 *  goes inert, which is all the case needs). */
function recorder(sb: Sandbox, path: string, log: string): void {
  sb.write(path, `#!/bin/sh
printf '%s\\n' "$0|$*|$(ps -o args= -p $PPID)" >> '${log}'
read -r line
printf '{"id":1,"proto":1,"paired":false,"version":"0"}\\n'
`, { mode: 0o755 });
}

const run = (sb: Sandbox, root: string, seam?: string) => sb.opencode({ mode: "v1", dist: join(root, "dist", "opencode.js"), steps: [{ sleep: 200 }] },
  { env: { NOMO_TEST_OPENCODE_BRIDGE: seam } });

spec("BS-AG-710", "the plugin starts its root's engine binary directly — `bin/nomo-<platform> opencode-bridge`, its parent the OpenCode process, no run.sh; a test-seam value that is not an absolute path is ignored", { entries: ["opencode-bridge"] }, async (sb) => {
  const root = realpathSync(sb.pluginCopy()); // the bundle sees its real path (/tmp is /private/tmp on macOS)
  // NOM-388: `NOMO_TEST_OPENCODE_BRIDGE` takes an absolute path only; a bare name or a relative one changes nothing.
  for (const seam of [undefined, "standin", "tmp/standin"]) {
    const log = join(sb.root, "tmp", `launch-${seam?.replace("/", "-") ?? "unset"}.log`);
    recorder(sb, join(root, "bin", engineName()), log);
    recorder(sb, join(root, "scripts", "run.sh"), `${log}.runsh`);
    const { r, calls } = await run(sb, root, seam);

    expect([seam, r.exitCode]).toEqual([seam, 0]);
    expect(calls.find((c) => c.call === "init")).toEqual({ call: "init", hookKeys: [] }); // unpaired: inert
    const [launched, ...more] = sb.file(log).text.trim().split("\n");
    expect([seam, more]).toEqual([seam, []]);
    const [argv0, args, parent] = launched!.split("|");
    expect([seam, argv0, args]).toEqual([seam, join(root, "bin", engineName()), "opencode-bridge"]);
    expect(parent).toContain("opencode-driver.mjs"); // the OpenCode process itself, not a shell
    expect([seam, sb.file(`${log}.runsh`).exists]).toEqual([seam, false]);
  }
});

spec("BS-AG-711", "with no runnable binary in its root (missing, or not executable) the plugin falls back to `scripts/run.sh <root>/dist/opencode-bridge.mjs`", { entries: ["opencode-bridge"] }, async (sb) => {
  for (const variant of ["missing", "not executable"]) {
    const copy = sb.pluginCopy();
    const root = join(dirname(copy), variant.replace(" ", "-"));
    renameSync(copy, root);
    const real = realpathSync(root);
    const bin = join(root, "bin", engineName());
    const log = join(sb.root, "tmp", `fallback-${variant.replace(" ", "-")}.log`);
    if (variant === "missing") rmSync(bin, { force: true });
    else { recorder(sb, bin, `${log}.bin`); chmodSync(bin, 0o644); }
    recorder(sb, join(root, "scripts", "run.sh"), log);
    const { r } = await run(sb, root);

    expect([variant, r.exitCode]).toEqual([variant, 0]);
    const [argv0, args] = sb.file(log).text.trim().split("\n")[0]!.split("|");
    expect([variant, argv0, args]).toEqual([variant, join(real, "scripts", "run.sh"), join(real, "dist", "opencode-bridge.mjs")]);
    expect([variant, sb.file(`${log}.bin`).exists]).toEqual([variant, false]);
  }
});
