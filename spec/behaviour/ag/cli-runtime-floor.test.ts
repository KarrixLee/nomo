// AG: Runtime floor (CVE-2026-111497) in `nomo setup`: a warning, never a block. It is about what is still
// JavaScript (the npm bootstrap, the short command): the bootstrap names its runtime in NOMO_AI_RUNTIME; without
// it the engine asks `bun --version` (bun on PATH) or else `node --version`.
import { expect } from "bun:test";
import { spec } from "../../harness";
import { INSTALLER, installer } from "./cli-kit";

spec("BS-AG-59", "installer: a bun on PATH below 1.4.4 gets a warning naming the fix, and the install still goes ahead", INSTALLER, async (sb) => {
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

spec("BS-AG-378", "installer: node 22 below 22.23.4 (the bootstrap's NOMO_AI_RUNTIME, or `node --version` when no bun) gets the Node.js warning; other nodes do not", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("codex");
  const NODE_WARNING = "Warning: node 22.22.0 is affected by CVE-2026-111497 (brotli decompression).\n  Nomo still installs and runs; upgrade Node.js to 22.23.4 or newer\n\n";
  const plan = async (env: Record<string, string> = {}) => {
    const r = await cli.run(["--dry-run", "--codex"], { env });
    expect(r.exitCode).toBe(0);
    expect(r.stdout).toContain("would run: codex plugin add nomo@nomo");
    return r.stdout;
  };

  expect(await plan({ NOMO_AI_RUNTIME: "node 22.22.0" })).toContain(NODE_WARNING);
  expect(await plan({ NOMO_AI_RUNTIME: "node 22.23.4" })).not.toContain("CVE-2026-111497");
  expect(await plan({ NOMO_AI_RUNTIME: "node 20.1.0" })).not.toContain("CVE-2026-111497");

  sb.fakeBin("node", "echo v22.22.0");
  expect(await plan()).toContain(NODE_WARNING);
  sb.fakeBin("node", "echo v24.1.0");
  expect(await plan()).not.toContain("CVE-2026-111497");
  sb.fakeBin("bun", "echo 1.4.4"); // bun on PATH wins over node
  sb.fakeBin("node", "echo v22.22.0");
  expect(await plan()).not.toContain("CVE-2026-111497");
  expect(sb.fakeCalls("node").every((argv) => argv.join(" ") === "--version")).toBe(true);
});
