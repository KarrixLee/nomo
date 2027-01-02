// build.ts — write the plugin's committed dist/ (plan 4.6). Run with `bun build.ts` from the repo root.
//
// The engine is the Rust binary in plugin/bin/ (built by CI at release, by tools/dev-bin.sh for development).
// dist/ holds only what still has to be JavaScript:
//   1. one forwarding file per engine entry (`dist/<entry>.mjs`), for the older callers that still name
//      those paths;
//   2. the OpenCode plugin (`dist/opencode.js`), which runs inside OpenCode and talks to the engine's
//      `opencode-bridge`.
//
// dist/ IS committed: users install the plugin by a git clone, and nothing is built at install time. Re-run
// this after changing src/opencode/ or a manifest's version, so dist/ stays reproducible from source.

import { mkdir, rm, writeFile } from "node:fs/promises";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const OUTDIR = join(HERE, "plugin", "dist");

/** Every manifest that carries the plugin version, and how to pull it out. The Claude plugin manifest is the
 *  source of truth (see readVersion); the rest must agree with it, or hosts would install a version that
 *  disagrees with what the engine reports. So the build refuses on any disagreement.
 *  - package.json: the `nomo-ai` npm bootstrapper. It ships no plugin code, but `bunx nomo-ai --version` is
 *    what a user quotes in a bug report, so it moves with the rest.
 *  - .devin-plugin/plugin.json: the native Devin plugin (`devin plugins install KarrixLee/nomo`), whose
 *    plugin root is the repo root.
 *  - plugin/antigravity-plugin/plugin.json: the Antigravity plugin (skills only); agy (1.5.20+) will not
 *    list a plugin without a "version".
 *  engine/Cargo.toml is not read here: the engine's reported version comes from plugin.json at build time
 *  (engine/build-release.sh, tools/dev-bin.sh), and `--version` is checked against it in the release build. */
const VERSION_MANIFESTS: { path: string; versions: (doc: any) => (string | undefined)[] }[] = [
  { path: join("plugin", ".claude-plugin", "plugin.json"), versions: (d) => [d.version] },
  { path: join("plugin", ".codex-plugin", "plugin.json"), versions: (d) => [d.version] },
  { path: join(".claude-plugin", "marketplace.json"), versions: (d) => (d.plugins ?? []).map((p: any) => p.version) },
  { path: join(".agents", "plugins", "marketplace.json"), versions: (d) => (d.plugins ?? []).map((p: any) => p.version) },
  { path: "package.json", versions: (d) => [d.version] },
  { path: join(".devin-plugin", "plugin.json"), versions: (d) => [d.version] },
  { path: join("plugin", "antigravity-plugin", "plugin.json"), versions: (d) => [d.version] },
];

/** The Claude plugin manifest's version, after proving every other manifest agrees with it. */
function readVersion(): string {
  const readings = VERSION_MANIFESTS.map(({ path, versions }) => {
    const doc = JSON.parse(readFileSync(join(HERE, path), "utf8"));
    return { path, found: versions(doc) };
  });

  const source = readings[0].found[0];
  if (!source) throw new Error(`build: ${VERSION_MANIFESTS[0].path} has no "version"`);

  const disagree = readings.flatMap(({ path, found }) =>
    found.filter((v) => v !== source).map((v) => `  ${path}: ${v ?? "(missing)"}`));
  if (disagree.length > 0) {
    throw new Error(`build: manifest versions disagree — expected ${source} from ${VERSION_MANIFESTS[0].path}:\n${disagree.join("\n")}`);
  }
  return source;
}

/** Every engine entry that has a `dist/<entry>.mjs`: the 16 the TypeScript engine shipped, plus
 *  opencode-bridge (plan 3.9), which the 2.5.5 OpenCode plugin's fallback launcher names, cursor-approve
 *  (NOM-289), whose installer line falls back to run.sh with this path like cursor-status's, and usage
 *  (NOM-337), so its skills run the same lines as every other command's. */
const ENTRY_NAMES = [
  "cc-status", "cc-permission", "codex-status", "codex-permission", "codex-notify", "cc-watchdog",
  "pair", "unpair", "reset", "status-cmd", "opencode-update", "cursor-status", "antigravity-status",
  "antigravity-approve", "devin-status", "devin-approve", "opencode-bridge", "cursor-approve",
  "muse-status", "muse-ask", "muse-approve",
  "usage",
];

/** A forwarding file (plan 4.1). Old holders still name these paths: rev ≤ 4 shims, Codex daemons holding
 *  old hook lines, Cursor/Devin installs not re-run, old `nomo-ai` (which runs `node dist/opencode-update.mjs`).
 *  Named to run.sh, the file is never executed; run directly by node or bun, it hands its argv and stdio to
 *  run.sh, which execs bin/nomo-<platform>, and exits with its status. No engine code, ever. One template for
 *  all of them, so they cannot drift. A missing run.sh (a broken install) exits 0 in silence, like every hook. */
export function forwardingFile(entry: string): string {
  // NOMO_FORWARDED: run.sh drops it before the engine starts; kept so a forwarded call is recognisable.
  return `// Nomo forwarding file (plan 4.1): the engine is bin/nomo-<platform>; this path stays for older callers.
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
const run = fileURLToPath(new URL("../scripts/run.sh", import.meta.url));
const r = spawnSync(run, [${JSON.stringify(entry)}, ...process.argv.slice(2)], { stdio: "inherit", env: { ...process.env, NOMO_FORWARDED: "1" } });
process.exit(r.status ?? 0);
`;
}

/** The OpenCode plugin. OpenCode auto-discovers plugins with the glob `{plugin,plugins}/*.{ts,js}`, so the
 *  bundle is `.js`. It is imported once and stays resident inside OpenCode's server process. The installed
 *  file at ~/.config/opencode/plugins/nomo.js is a one-line stub re-exporting this absolute path (see
 *  README), which is also what keeps an install from going stale across plugin upgrades. */
const OPENCODE_ENTRY = join(HERE, "src", "opencode", "plugin.ts");

async function main(): Promise<void> {
  // Read (and cross-check) BEFORE the clean below: a build that refuses must leave the committed dist/ intact.
  const version = readVersion();

  // Clean so a removed entry can never leave a stale file behind.
  await rm(OUTDIR, { recursive: true, force: true });
  await mkdir(OUTDIR, { recursive: true });
  for (const entry of ENTRY_NAMES) await writeFile(join(OUTDIR, `${entry}.mjs`), forwardingFile(entry));

  // Target node keeps the output free of Bun-only globals. `naming` is the literal "opencode.js" (the entry
  // is plugin.ts, so "[name]" would emit plugin.js); safe because there is exactly one entrypoint.
  // __NOMO_VERSION__ becomes the manifest version, which the plugin reports to the bridge.
  const oc = await Bun.build({
    entrypoints: [OPENCODE_ENTRY],
    outdir: OUTDIR,
    target: "node",
    format: "esm",
    naming: "opencode.js",
    sourcemap: "none",
    minify: false,
    define: { __NOMO_VERSION__: JSON.stringify(version) },
  });
  if (!oc.success) {
    for (const log of oc.logs) console.error(log);
    throw new Error("bun build failed (opencode)");
  }

  console.log(`Wrote ${ENTRY_NAMES.length} forwarding files and opencode.js (${version}) into ${OUTDIR}`);
}

await main();
