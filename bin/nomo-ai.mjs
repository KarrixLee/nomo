#!/usr/bin/env node
// nomo-ai — the npm bootstrap for `nomo setup` (NOM-340).
//
// The installer itself is Rust: the Nomo engine's `nomo setup` (engine/src/setup/), the same program the Nomo
// app runs on first launch and the Windows installer runs. This file only gets that program and hands over:
//
//   1. pick the engine file for this computer (nomo-darwin, nomo-linux-x86_64, nomo-windows-x86_64.exe, …);
//      on Windows also Nomo Desktop (nomo-desktop-windows-x86_64.exe), which `nomo setup` installs beside it;
//   2. take its SHA-256 from SHA256SUMS, which ships INSIDE this npm package (plugin/bin/SHA256SUMS of the
//      release the package was published from);
//   3. use the cached copy when its hash matches, else download it from that release's tag on GitHub (fetch,
//      or curl behind a proxy) and check the hash before it is ever run (a mismatch is refused, never run);
//   4. refuse an engine that has no `setup` (`--entries`), then run `<engine> setup <the same arguments>`
//      with the terminal attached, and exit with its status.
//
// WINDOWS (NOM-331): no Git for Windows, no shell. Only the verified .exe is ever run (and System32's curl.exe
// behind a proxy, by its full path: Windows looks in the current folder first), never a .cmd (CVE-2024-27980),
// and the cache is %LOCALAPPDATA%\nomo-ai: the user's own by its access list, so the owner and mode checks below
// are Unix-only. `nomo setup` is told both hashes (NOMO_AI_SHA256) and checks its copies in the install folder.
//
// MACOS (NOM-341): `nomo setup` installs Nomo Desktop.app from the release's zip, and is told the zip's SHA-256
// (NOMO_AI_APP_SHA256) from plugin/bin/nomo-desktop-macos.sha256 in this package; empty when the package has none,
// which refuses the app (the agents are still set up).
//
// NO INSTALL LOGIC HERE, and no postinstall hook: everything an install does is in the engine, and it only runs
// because a person typed the command.

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { constants, homedir, userInfo } from "node:os";
import { dirname, isAbsolute, join } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "KarrixLee/nomo";
const WINDOWS = process.platform === "win32";
/** Nomo Desktop on Windows: downloaded and checked like the engine, saved beside it. */
const COMPANION = "nomo-desktop-windows-x86_64.exe";
const PKG = join(dirname(fileURLToPath(import.meta.url)), "..");
const VERSION = JSON.parse(readFileSync(join(PKG, "package.json"), "utf8")).version;
// Tests point this at a local server; users never set it. Whatever it serves must still match the hash.
const BASE = process.env.NOMO_AI_DOWNLOAD_BASE || `https://raw.githubusercontent.com/${REPO}/v${VERSION}/plugin/bin`;

/** @param {string} msg @returns {never} */
function die(msg) {
  process.stderr.write(`nomo-ai: ${msg}\n`);
  process.exit(1);
}

/** @param {unknown} e */
const why = (e) => (e instanceof Error ? e.message : String(e));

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

/** A full Windows drive path: `C:\…` or `C:/…` (not `\cache`, which is on the current drive, nor `C:cache`).
 *  @param {string} p */
const driveAbsolute = (p) => /^[A-Za-z]:[\\/]/.test(p);
/** A Windows path that names one place whatever the current folder and drive: a drive path or
 *  `\\server\share\…` (a roaming LOCALAPPDATA). The engine's rule too (Rust's is_absolute).
 *  @param {string} p */
const windowsAbsolute = (p) => driveAbsolute(p) || /^[\\/]{2}[^\\/]+[\\/][^\\/]+/.test(p);

/** The cache base: XDG_CACHE_HOME when it is absolute (the XDG spec: a relative one is invalid, ignored),
 *  else ~/.cache. Windows: %LOCALAPPDATA% only, where `nomo setup` installs too, so both refuse the same
 *  missing or odd value (XDG_CACHE_HOME is a Unix convention, ignored there). */
function cacheBase() {
  if (WINDOWS) {
    const local = process.env.LOCALAPPDATA ?? "";
    if (!windowsAbsolute(local)) die(`LOCALAPPDATA is ${local ? `not a full path (${local})` : "not set"}, so there is no folder to put Nomo in. Sign in to Windows normally (it sets LOCALAPPDATA) and try again.`);
    return local;
  }
  const xdg = process.env.XDG_CACHE_HOME;
  if (xdg && isAbsolute(xdg)) return xdg;
  return join(homedir(), ".cache");
}
const cacheRoot = () => join(cacheBase(), "nomo-ai");

/** `dir`, made 0700 (with its missing parents when `parents`) if it did not exist. @param {string} dir
 *  @param {boolean} parents */
function makeDir(dir, parents) {
  try {
    mkdirSync(dir, { mode: 0o700, recursive: parents });
  } catch (e) {
    if (/** @type {NodeJS.ErrnoException} */ (e).code !== "EEXIST") die(`could not create ${dir}: ${why(e)}`);
  }
  return lstatSync(dir);
}

/** @param {string} dir @param {string} problem @param {string} [advice] @returns {never} */
const refuse = (dir, problem, advice = "Remove it (or fix it) and try again.") =>
  die(`${dir} ${problem}, so nothing is run from it. ${advice}`);

/** Our own folders (`nomo-ai/`, `<sha256>/`): a real folder (not a symbolic link), ours, writable by no one
 *  else. Anything else is refused, never followed or fixed. @param {string} dir */
function ownDir(dir) {
  const st = makeDir(dir, false);
  const problem = !st.isDirectory() ? "is not a plain folder (a symbolic link or a file)"
    : WINDOWS ? "" // no uid or mode bits there (see the top)
    : st.uid !== process.getuid?.() ? "belongs to another user"
    : st.mode & 0o022 ? "can be written by other users"
    : "";
  if (problem) refuse(dir, problem);
}

/** Is `gid` this user's own private group (Fedora/RHEL: umask 002, a group per user)? Its primary group,
 *  named after the user, with no other member. macOS's shared `staff` is not (and macOS has no getent: no).
 *  @param {number} gid */
function ownPrivateGroup(gid) {
  if (gid !== process.getgid?.()) return false;
  const r = spawnSync("getent", ["group", String(gid)], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
  if (r.status !== 0) return false;
  const [name, , id, members = ""] = (r.stdout ?? "").trim().split(":");
  const me = userInfo().username;
  return Number(id) === gid && name === me && members.split(",").every((m) => m === "" || m === me);
}

/** The cache base (~/.cache, $XDG_CACHE_HOME): not ours alone the way our folders are, so the bar is
 *  "nobody else can swap `nomo-ai/` out": a real folder, owned by us or root (a ~/.cache a sudo left); writable
 *  by others only with the sticky bit (/tmp), by its group only when that is our private group.
 *  @param {string} dir */
function baseDir(dir) {
  const st = makeDir(dir, true);
  const me = process.getuid?.();
  const sticky = (st.mode & 0o1000) !== 0;
  const problem = !st.isDirectory() ? "is not a plain folder (a symbolic link or a file)"
    : WINDOWS ? ""
    : st.uid !== me && st.uid !== 0 ? "belongs to another user"
    : sticky ? ""
    : st.mode & 0o002 ? "can be written by other users"
    : st.mode & 0o020 && !ownPrivateGroup(st.gid) ? "can be written by a group other than your own"
    : "";
  // Never "remove it": the base holds every app's cache. Write access is fixable in place; the rest is not.
  if (problem) refuse(dir, problem, problem.startsWith("can be written")
    ? `Run \`chmod go-w ${shellQuote(dir)}\` (or set XDG_CACHE_HOME to a folder only you can write), then try again.`
    : "Set XDG_CACHE_HOME to a folder only you can write, then try again.");
}

/** `s` as one POSIX shell word, for advice the user pastes. @param {string} s */
const shellQuote = (s) => `'${s.replaceAll("'", "'\\''")}'`;

/** Old engines in the cache: every other `<sha256>` folder that is ours. Never fatal. @param {string} keep */
function prune(keep) {
  const root = cacheRoot();
  for (const name of readdirSync(root)) {
    if (name === keep || !/^[0-9a-f]{64}$/.test(name)) continue;
    const dir = join(root, name);
    try {
      const st = lstatSync(dir);
      if (st.isDirectory() && (WINDOWS || st.uid === process.getuid?.())) rmSync(dir, { recursive: true, force: true });
    } catch (e) {
      process.stderr.write(`nomo-ai: warning: could not remove the old ${dir}: ${why(e)}\n`);
    }
  }
}

// Node's fetch (18–22) ignores these; curl honours them.
const PROXIED = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"].some((v) => process.env[v]);

/** The largest file taken: the engines are ~10 MB, so anything near this is not one of ours. */
const MAX_BYTES = 100 * 1024 * 1024;
/** Only this scheme, redirects included: https (a test's local NOMO_AI_DOWNLOAD_BASE: its own). */
const SCHEME = new URL(BASE).protocol.replace(":", "");

/** curl: Windows' own (System32, since 1803) by its full path, as Windows would otherwise look in the current
 *  folder first; elsewhere the one on PATH. SystemRoot counts only as a drive path: Windows is never on a
 *  network share, so `\\host\share` there is not its own folder (the engine's `windows_folder` agrees). */
function curlProgram() {
  if (!WINDOWS) return "curl";
  const root = process.env.SystemRoot ?? "";
  return join(driveAbsolute(root) ? root : "C:\\Windows", "System32", "curl.exe");
}

/** Write `url` to `out`: fetch, or curl when a proxy is set or fetch cannot connect. Returns the error, or "".
 *  @param {string} url @param {string} out */
async function download(url, out) {
  let failed = "";
  if (!PROXIED) {
    try {
      const res = await fetch(url);
      if (!res.ok) return `HTTP ${res.status}`; // the server answered: curl would get the same
      if (new URL(res.url).protocol !== `${SCHEME}:`) return `redirected to ${res.url}, which is not ${SCHEME}`;
      if (Number(res.headers.get("content-length")) > MAX_BYTES) return "the file is too large to be Nomo";
      // Read in chunks and stop past the cap: a server that sends no Content-Length is never buffered whole.
      /** @type {Uint8Array[]} */
      const chunks = [];
      let size = 0;
      for await (const chunk of res.body ?? []) {
        size += chunk.length;
        if (size > MAX_BYTES) return "the file is too large to be Nomo"; // leaving the loop cancels the stream
        chunks.push(chunk);
      }
      writeFileSync(out, Buffer.concat(chunks), { mode: 0o700 });
      return "";
    } catch (e) {
      failed = `${why(e)}; `;
    }
  }
  // -q first: the user's .curlrc (a `-k`, say) never applies. --max-filesize is checked against Content-Length
  // alone by older curl, so a body with none can run past it there: the SHA-256 check after is the real guard.
  const r = spawnSync(CURL, ["-q", "-fsSL", "--proto", `=${SCHEME}`, "--proto-redir", `=${SCHEME}`, "--max-filesize", String(MAX_BYTES), "--output", out, url], {
    cwd: dirname(out), // our private folder, never wherever the user ran this from
    stdio: ["ignore", "ignore", "pipe"],
    encoding: "utf8",
  });
  if (r.status === 0) return "";
  return `${failed}curl: ${r.error ? r.error.message : r.stderr.trim() || `exit ${r.status}`}`;
}
const CURL = curlProgram();

/** `renameSync`, retried a few times over ~2.5 s while Windows refuses it: a scanner (Defender) holds a freshly
 *  written .exe open for a moment. @param {string} from @param {string} to */
async function renameRetried(from, to) {
  for (let pause = 10; ; pause *= 2) {
    try {
      return renameSync(from, to);
    } catch (e) {
      const code = /** @type {NodeJS.ErrnoException} */ (e).code ?? "";
      if (!WINDOWS || pause > 1280 || !["EPERM", "EBUSY", "EACCES"].includes(code)) throw e;
      await new Promise((r) => setTimeout(r, pause));
    }
  }
}

/** Downloads a killed run left in `dir` (`<file>.<pid>.tmp`), more than ten minutes old: a run still
 *  downloading next to this one keeps its own. @param {string} dir */
function pruneTmp(dir) {
  for (const name of readdirSync(dir)) {
    if (!/\.\d+\.tmp$/.test(name)) continue;
    const tmp = join(dir, name);
    try {
      const st = lstatSync(tmp);
      if (st.isFile() && Date.now() - st.mtimeMs > 10 * 60 * 1000) rmSync(tmp, { force: true });
    } catch { /* gone already, or not ours to remove */ }
  }
}

/** `name` at `file`, matching `want`: the cached copy, else a fresh download checked before it is kept.
 *  Returns whether it downloaded. @param {string} name @param {string} want @param {string} file */
async function verified(name, want, file) {
  if (matches(file, want)) return false;
  process.stderr.write(`nomo-ai: downloading the Nomo program ${VERSION} (${name})…\n`);
  const tmp = `${file}.${process.pid}.tmp`;
  const failed = await download(`${BASE}/${name}`, tmp);
  if (failed) {
    rmSync(tmp, { force: true });
    die(`could not download ${BASE}/${name}: ${failed}\n  Check network access to raw.githubusercontent.com (behind a proxy: set HTTPS_PROXY) and try again.`);
  }
  const got = sha256(readFileSync(tmp));
  if (got !== want) {
    rmSync(tmp, { force: true });
    die(`the downloaded ${name} does not match its SHA-256 (expected ${want}, got ${got}). Nothing was run.`);
  }
  try {
    chmodSync(tmp, 0o755);
    await renameRetried(tmp, file);
  } catch (e) {
    rmSync(tmp, { force: true });
    return die(`could not save ${file}: ${why(e)}${WINDOWS ? ". Something (an antivirus scan?) kept it open; try again in a moment." : ""}`);
  }
  return true;
}

/** The verified engine (and the hashes `nomo setup` checks its copies against): a repo clone's own committed
 *  one, else the cache, else a fresh download. On Windows Nomo Desktop is verified into the same folder, beside
 *  the engine, where `nomo setup` looks for it. */
async function engine() {
  const name = engineName();
  if (!name) {
    // Windows on Arm runs the x64 build under emulation; only a native arm64 Node.js asks for an arm64 one.
    const arm = process.platform === "win32" && process.arch === "arm64" ? " On Windows on Arm, install the x64 Node.js; it runs under emulation, and so does Nomo." : "";
    die(`Nomo has no program for this system (${process.platform} ${process.arch}). It runs on macOS, Linux (x86_64, arm64) and Windows (x86_64).${arm}`);
  }
  const want = expectedHash(name);
  // Before anything is downloaded: a package that cannot check the companion installs nothing.
  const companion = WINDOWS ? expectedHash(COMPANION) : "";
  // Run from a clone of the repo: the committed engine sits beside SHA256SUMS. Used only when it matches.
  const local = join(PKG, "plugin", "bin", name);
  if (matches(local, want) && (!WINDOWS || matches(join(PKG, "plugin", "bin", COMPANION), companion))) return { bin: local, want, companion };
  // The base too: whoever can write there can swap our folder for theirs.
  baseDir(cacheBase());
  const root = cacheRoot();
  ownDir(root);
  const dir = join(root, want);
  ownDir(dir);
  pruneTmp(dir);
  const file = join(dir, name);
  const fresh = await verified(name, want, file);
  const freshCompanion = WINDOWS && (await verified(COMPANION, companion, join(dir, COMPANION)));
  if (fresh || freshCompanion) prune(want);
  return { bin: file, want, companion };
}

/** macOS: Nomo Desktop's zip hash from the sums the release committed (see the top), or "". */
function appHash() {
  let sums = "";
  try {
    sums = readFileSync(join(PKG, "plugin", "bin", "nomo-desktop-macos.sha256"), "utf8");
  } catch {
    return "";
  }
  for (const line of sums.split("\n")) {
    const [hash, file] = line.trim().split(/\s+\*?/);
    if (file === "nomo-desktop-macos.zip" && /^[0-9a-f]{64}$/.test(hash)) return hash;
  }
  return "";
}

const { bin, want, companion } = await engine();
// A pre-2.5.8 engine has no `setup` and exits 0 in silence on a name it does not know: ask it first.
const listed = spawnSync(bin, ["--entries"], { encoding: "utf8" });
if (!(listed.stdout ?? "").split("\n").some((l) => l.trim() === "setup")) {
  die(`the Nomo program in this nomo-ai ${VERSION} (${bin}) has no \`nomo setup\`, so it cannot install anything. Nothing was changed. Upgrade nomo-ai (${WINDOWS ? "npx" : "bunx"} nomo-ai@latest) and try again.`);
}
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
    // Windows: what `nomo setup` checks its copies in the install folder against (engine, then Nomo Desktop).
    ...(WINDOWS ? { NOMO_AI_SHA256: `${want} ${companion}` } : {}),
    // macOS: what `nomo setup` checks Nomo Desktop's zip against (always set, so a caller's value never counts).
    ...(process.platform === "darwin" ? { NOMO_AI_APP_SHA256: appHash() } : {}),
  },
});
if (r.error) die(`could not run ${bin}: ${r.error.message}`);
if (r.status !== null) process.exit(r.status);
// Killed by a signal: report it the way a shell would (128 + its number).
const signals = /** @type {Record<string, number>} */ (constants.signals);
process.exit(128 + ((r.signal && signals[r.signal]) || 1));
