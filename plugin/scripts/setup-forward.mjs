// The shared half of cursor-install.mjs, devin-install.mjs and antigravity-install.mjs: forwards to this copy's
// own engine, `<root>/bin/<engine> setup <leg> <args>`, which replaced those scripts in 2.5.8 (NOM-340).
// Installers from before 2.5.8 (a 2.5.6 global `nomo`, a cached `npx`/`bunx nomo-ai@2.5.6`, the old docs'
// `node ~/.nomo/plugin/scripts/<agent>-install.mjs --uninstall`) still run those paths after they pull ~/.nomo.
// No install logic here. Node ≥ 18 or bun, no dependencies. Remove once those installers are out of use, with the three scripts.

import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { constants } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/** The engine file for this computer, as plugin/bin names it, or null. */
function engineName() {
  const { platform, arch } = process;
  if (platform === "darwin") return "nomo-darwin";
  if (platform === "linux" && arch === "x64") return "nomo-linux-x86_64";
  if (platform === "linux" && arch === "arm64") return "nomo-linux-aarch64";
  if (platform === "win32" && arch === "x64") return "nomo-windows-x86_64.exe";
  return null;
}

/** @param {string} leg e.g. "cursor-install" @returns {never} */
export function forward(leg) {
  /** @param {string} msg @returns {never} */
  const die = (msg) => {
    process.stderr.write(`${leg}: ${msg}\n`);
    process.exit(1);
  };
  const name = engineName();
  if (!name) die(`Nomo has no engine for this system (${process.platform} ${process.arch})`);
  const bin = join(dirname(dirname(fileURLToPath(import.meta.url))), "bin", name);
  if (!existsSync(bin)) die(`${bin} is missing — this copy of Nomo has no engine for this computer`);
  // An engine older than 2.5.8 has no `setup` and exits 0 in silence on a name it does not know.
  const listed = spawnSync(bin, ["--entries"], { encoding: "utf8" });
  if (!(listed.stdout ?? "").split("\n").some((l) => l.trim() === "setup")) {
    die(`${bin} has no \`nomo setup\` (older than 2.5.8), so nothing was changed — update Nomo (bunx nomo-ai@latest) and try again`);
  }
  process.on("SIGINT", () => {}); // Ctrl-C reaches the engine too (same terminal); it decides what it means
  const r = spawnSync(bin, ["setup", leg, ...process.argv.slice(2)], { stdio: "inherit" });
  if (r.error) die(`could not run ${bin}: ${r.error.message}`);
  if (r.status !== null) process.exit(r.status);
  const signals = /** @type {Record<string, number>} */ (constants.signals);
  process.exit(128 + ((r.signal && signals[r.signal]) || 1));
}
