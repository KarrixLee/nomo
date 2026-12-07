#!/usr/bin/env node
// nomo-ai — the npm bootstrap for `nomo setup` (NOM-340).
//
// The installer itself is Rust: the Nomo engine's `nomo setup` (engine/src/setup/), the same program the Nomo
// app runs on first launch and the Windows installer runs. This file only gets that program and hands over:
//
//   1. pick the engine file for this computer (nomo-darwin, nomo-linux-x86_64, …);
//   2. take its SHA-256 from SHA256SUMS, which ships INSIDE this npm package (plugin/bin/SHA256SUMS of the
//      release the package was published from);
//   3. use the cached copy when its hash matches, else download it from that release's tag on GitHub and
//      check the hash before it is ever run (a mismatch is refused, never run);
//   4. run `<engine> setup <the same arguments>` with the terminal attached, and exit with its status.
//
// NO INSTALL LOGIC HERE, and no postinstall hook: everything an install does is in the engine, and it only runs
// because a person typed the command.

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { constants, homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "KarrixLee/nomo";
const PKG = join(dirname(fileURLToPath(import.meta.url)), "..");
const VERSION = JSON.parse(readFileSync(join(PKG, "package.json"), "utf8")).version;
// Tests point this at a local server; users never set it. Whatever it serves must still match the hash.
const BASE = process.env.NOMO_AI_DOWNLOAD_BASE || `https://raw.githubusercontent.com/${REPO}/v${VERSION}/plugin/bin`;

/** @param {string} msg @returns {never} */
function die(msg) {
  process.stderr.write(`nomo-ai: ${msg}\n`);
  process.exit(1);
}

/** The engine file for this computer, or null. */
function engineName() {
  const { platform, arch } = process;
  if (platform === "darwin") return "nomo-darwin"; // one universal file
  if (platform === "linux" && arch === "x64") return "nomo-linux-x86_64";
  if (platform === "linux" && arch === "arm64") return "nomo-linux-aarch64";
  if (platform === "win32" && arch === "x64") return "nomo-windows-x86_64.exe";
  return null;
}

/** @param {Buffer} bytes */
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

/** @param {string} file @param {string} want */
function matches(file, want) {
  try {
    return sha256(readFileSync(file)) === want;
  } catch {
    return false;
  }
}

/** @param {string} name */
function expectedHash(name) {
  let sums = "";
  try {
    sums = readFileSync(join(PKG, "plugin", "bin", "SHA256SUMS"), "utf8");
  } catch {
    die("this copy of nomo-ai has no SHA256SUMS, so it cannot check the Nomo program. Reinstall nomo-ai.");
  }
  for (const line of sums.split("\n")) {
    const [hash, file] = line.trim().split(/\s+\*?/);
    if (file === name && /^[0-9a-f]{64}$/.test(hash)) return hash;
  }
  return die(`SHA256SUMS lists no ${name}. Reinstall nomo-ai.`);
}

function cacheRoot() {
  if (process.platform === "win32") return join(process.env.LOCALAPPDATA || join(homedir(), "AppData", "Local"), "nomo-ai", "cache");
  return join(process.env.XDG_CACHE_HOME || join(homedir(), ".cache"), "nomo-ai");
}

/** The verified engine: a repo clone's own committed one, else the cache, else a fresh download. */
async function engine() {
  const name = engineName();
  if (!name) die(`Nomo has no program for this system (${process.platform} ${process.arch}). It runs on macOS, Linux (x86_64, arm64) and Windows (x64).`);
  const want = expectedHash(name);
  // Run from a clone of the repo: the committed engine sits beside SHA256SUMS. Used only when it matches.
  const local = join(PKG, "plugin", "bin", name);
  if (matches(local, want)) return local;
  const dir = join(cacheRoot(), want);
  const file = join(dir, name);
  if (matches(file, want)) return file;

  process.stderr.write(`nomo-ai: downloading the Nomo program ${VERSION} (${name})…\n`);
  let bytes;
  try {
    const res = await fetch(`${BASE}/${name}`);
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    bytes = Buffer.from(await res.arrayBuffer());
  } catch (e) {
    return die(`could not download ${BASE}/${name}: ${e instanceof Error ? e.message : e}\n  Check network access to raw.githubusercontent.com and try again.`);
  }
  const got = sha256(bytes);
  if (got !== want) die(`the downloaded ${name} does not match its SHA-256 (expected ${want}, got ${got}). Nothing was run.`);
  const tmp = `${file}.${process.pid}.tmp`;
  try {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    writeFileSync(tmp, bytes, { mode: 0o755 });
    chmodSync(tmp, 0o755);
    renameSync(tmp, file);
  } catch (e) {
    rmSync(tmp, { force: true });
    return die(`could not save ${file}: ${e instanceof Error ? e.message : e}`);
  }
  return file;
}

const bin = await engine();
// `nomo setup …` (the short command) and `nomo …` are the same thing: the engine adds `setup` itself.
const args = process.argv.slice(2);
if (args[0] === "setup") args.shift();
// Ctrl-C reaches the engine too (same terminal) and it decides what Ctrl-C means; this process only waits.
process.on("SIGINT", () => {});
const r = spawnSync(bin, ["setup", ...args], {
  stdio: "inherit",
  env: {
    ...process.env,
    // `nomo pair` vs `bunx nomo-ai pair` in what it prints; the runtime for the CVE floor warning.
    NOMO_AI_INVOKED: (process.argv[1] ?? "").split(/[\\/]/).pop() === "nomo" ? "nomo" : "nomo-ai",
    NOMO_AI_RUNTIME: process.versions.bun ? `bun ${process.versions.bun}` : `node ${process.versions.node}`,
  },
});
if (r.error) die(`could not run ${bin}: ${r.error.message}`);
if (r.status !== null) process.exit(r.status);
// Killed by a signal: report it the way a shell would (128 + its number).
const signals = /** @type {Record<string, number>} */ (constants.signals);
process.exit(128 + ((r.signal && signals[r.signal]) || 1));
