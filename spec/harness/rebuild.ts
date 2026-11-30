// "Same version, another build" for a plugin copy (BS-NEW-08): the copy at `root` becomes a build of the
// same plugin version whose helper build stamp differs from the original's, and nothing else.
//
//   ts    the helper bundle's bytes are the stamp (shared.ts `watchdogBuildStamp`): one comment line is
//         appended to `<root>/dist/cc-watchdog.mjs`.
//   rust  the stamp is baked in at compile time (plan D5: FNV-1a over every file under engine/src, the
//         manifest, the lock, build.rs and the pinned toolchain). The engine sources are copied, one inert
//         file is added under `src/` (the compiler never reads it; the stamp does), and that copy is built.
//         The result is the same code under the same version with a different stamp; it replaces
//         `<root>/bin/nomo-<platform>`.
//
// The Rust build is cached under engine/target/spec-rebuild/ (git-ignored), keyed by a hash of the engine
// sources and the plugin version, so it is built once per engine change and only when a case asks for it.
// Its own target dir keeps the dependencies across keys (only the `nomo` crate recompiles) and never
// touches engine/target/{debug,release}. It is a debug build: the stamp logic is the same in every profile,
// and a release build with fat LTO would cost minutes.

import { spawnSync } from "node:child_process";
import { appendFileSync, copyFileSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join, relative } from "node:path";
import { ENGINE, PLUGIN_VERSION, REPO, rustBinary } from "./engine";

const ENGINE_DIR = join(REPO, "engine");
const CACHE = join(ENGINE_DIR, "target", "spec-rebuild");

/** Make the plugin copy at `root` another build of the same version (see the header). */
export function rebuildPluginCopy(root: string): void {
  if (ENGINE === "ts") {
    appendFileSync(join(root, "dist/cc-watchdog.mjs"), "\n// another build of the same version\n");
    return;
  }
  copyFileSync(anotherRustBuild(), rustBinary(root));
}

/** Every file the build stamp covers, as (path relative to the repo, bytes). */
function stampInputs(): string[] {
  const out: string[] = [];
  const walk = (dir: string): void => {
    for (const name of readdirSync(dir)) {
      if (name.startsWith(".")) continue;
      const p = join(dir, name);
      if (statSync(p).isDirectory()) walk(p);
      else out.push(p);
    }
  };
  walk(join(ENGINE_DIR, "src"));
  out.push(...["Cargo.toml", "Cargo.lock", "build.rs"].map((f) => join(ENGINE_DIR, f)), join(REPO, "rust-toolchain.toml"));
  return out.sort();
}

/** The cached second binary for the current sources, built on first use. */
function anotherRustBuild(): string {
  const h = createHash("sha256").update(`version ${PLUGIN_VERSION}\n`);
  for (const f of stampInputs()) h.update(relative(REPO, f)).update("\0").update(readFileSync(f)).update("\0");
  const key = h.digest("hex").slice(0, 16);
  const done = join(CACHE, key, `nomo-${process.platform}`);
  if (existsSync(done)) return done;

  // A copy of the package at <key>/engine with the toolchain file beside it (build.rs hashes
  // ../rust-toolchain.toml, and rustup picks the pinned compiler from it).
  const work = join(CACHE, key);
  // One key at a time: an older key's binary belongs to sources that no longer exist.
  if (existsSync(CACHE)) for (const name of readdirSync(CACHE)) if (name !== "target") rmSync(join(CACHE, name), { recursive: true, force: true });
  const pkg = join(work, "engine");
  mkdirSync(pkg, { recursive: true });
  for (const f of ["Cargo.toml", "Cargo.lock", "build.rs"]) copyFileSync(join(ENGINE_DIR, f), join(pkg, f));
  cpSync(join(ENGINE_DIR, "src"), join(pkg, "src"), { recursive: true });
  copyFileSync(join(REPO, "rust-toolchain.toml"), join(work, "rust-toolchain.toml"));
  writeFileSync(join(pkg, "VERSION"), `${PLUGIN_VERSION}\n`);
  writeFileSync(join(pkg, "src", "spec-another-build.txt"), "another build of the same version (spec/harness/rebuild.ts)\n");

  const target = join(CACHE, "target");
  const r = spawnSync("cargo", ["build", "--quiet", "--manifest-path", join(pkg, "Cargo.toml"), "--target-dir", target], {
    cwd: work, encoding: "utf8", timeout: 600_000, env: { ...process.env },
  });
  if (r.status !== 0) throw new Error(`rebuildPluginCopy: cargo build of the second binary failed:\n${r.stderr ?? r.error}`);
  const tmp = `${done}.tmp`;
  copyFileSync(join(target, "debug", "nomo"), tmp);
  renameSync(tmp, done);
  rmSync(join(pkg, "src"), { recursive: true, force: true }); // keep only the binary and the manifest
  return done;
}
