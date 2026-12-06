// AG: Runtime floor (CVE-2026-111497) in bin/nomo-ai.mjs: a warning, never a block. Engine-independent.
//
// Not covered: the node 22.x branch ("node 22.22.0 → upgrade Node.js to 22.23.4 or newer"). The installer
// reads the running node's own version, so it needs a node 22.22.0 binary or a runtime override seam.
import { expect } from "bun:test";
import { spec } from "../../harness";
import { INSTALLER, installer } from "./cli-kit";

spec("BS-AG-59", "installer (engine-independent): a bun on PATH below 1.4.4 gets a warning naming the fix, and the install still goes ahead", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("codex");
  const withBun = async (version: string) => {
    sb.fakeBin("bun", `echo '${version}'`);
    const r = await cli.run(["--dry-run", "--codex"]);
    expect([version, r.exitCode]).toEqual([version, 0]);
    expect(r.stdout).toContain("would run: codex plugin add nomo@nomo"); // the plan still runs
    return r.stdout;
  };

  expect(await withBun("1.4.3")).toContain(
    "Warning: bun 1.4.3 is affected by CVE-2026-111497 (brotli decompression).\n  Nomo still installs and runs; upgrade to bun 1.4.4 or newer: bun upgrade\n\n",
  );
  expect(await withBun("1.4.4")).not.toContain("CVE-2026-111497");
  expect(await withBun("v1.4.3-canary")).toContain("Warning: bun v1.4.3-canary is affected by CVE-2026-111497 (brotli decompression).\n");
  expect(await withBun("")).not.toContain("CVE-2026-111497"); // no version printed: no verdict
  expect(sb.fakeCalls("bun").every((argv) => argv.join(" ") === "--version")).toBe(true);

  sb.fakeBin("bun", "echo 1.4.3");
  const uninstall = await cli.run(["--uninstall", "--claude"]);
  expect(uninstall.stdout).not.toContain("CVE-2026-111497");
});
