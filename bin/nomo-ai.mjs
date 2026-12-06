#!/usr/bin/env node
// nomo-ai — one-command installer for the Nomo plugin.
//
// A BOOTSTRAPPER, NOT A PACKAGE MANAGER. Claude Code and Codex already own install *and* update
// through their own marketplaces, and both keep the plugin in a VERSION-PINNED cache directory they
// evict on upgrade. Writing their plugin files from here would put this script in a fight with
// `claude plugin update` and leave two installs at different versions arguing over one shared
// watchdog daemon. So every leg below drives the host's own native command; nothing here writes into
// ~/.claude or ~/.codex. OpenCode is the one agent with no marketplace, and even there the work is
// delegated to plugin/scripts/opencode-install.sh in a real git checkout — not reimplemented here.
//
// NO POSTINSTALL HOOK, deliberately. A package that writes into an agent's config merely because
// someone `npm install`ed it is the exact shape supply-chain scanners flag. This must be a command a
// human typed. (OpenCode also sets ignoreScripts: true, so a postinstall would not even fire there.)
//
// LOUD ON FAILURE, unlike the plugin's hooks. run.sh and every hook exit 0 on any problem so a broken
// install never disturbs a session. This is the opposite: the user typed it on purpose, so every
// failure names the step, the command, and what to run by hand.
//
// IT UPDATES TOO, BUT ONLY ONE LEG DOES IT FOR YOU. Detection already knows which agents are here; for
// an agent that ALREADY has Nomo the useful action is update, not install — so the row becomes one.
// The value is not evenly spread, though, and the asymmetry is deliberate:
//
//   * OpenCode is the only agent with no host update path at all (no marketplace, no `plugin update`),
//     which is the entire reason this exists. That leg really does fetch, compare and pull, by handing
//     off to the checkout's own dist/opencode-update.mjs — the SAME code /nomo-update runs, because
//     two implementations of "is there an update" drift.
//   * Claude Code and Codex already update in one command the user owns, so their row PRINTS that
//     command and runs nothing. Running it would buy almost nothing and can do real damage: install
//     starts with `marketplace add`, and re-adding a marketplace someone deliberately repointed at a
//     local checkout silently sends their next `claude plugin update` somewhere else. Repointing a
//     marketplace is install-time behaviour; it has no business in an update.

import { spawnSync } from "node:child_process";
import { accessSync, constants, existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmdirSync, unlinkSync, writeFileSync } from "node:fs";
import { emitKeypressEvents } from "node:readline";
import { createInterface } from "node:readline/promises";
// No named `machine`: os.machine() arrived in Node 18.9, and a missing named export fails at link time on
// 18.0–18.8, before any line runs (NOM-263). package.json says node >=18, so it is looked up at call time.
import os, { homedir, type as osType } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "KarrixLee/nomo";
const CLONE_URL = `https://github.com/${REPO}.git`;
// The OpenCode stub is a re-export of an ABSOLUTE path, so that path has to outlive this process.
// A bunx/npx cache directory does not, which is why the OpenCode leg clones instead of shipping
// plugin/ inside the tarball. ~/.nomo is also deliberately NOT a host's plugin cache: those are
// version-pinned and deleted on upgrade, which would dangle the stub on the next `claude plugin
// update`. A checkout we own upgrades with `git pull` and never moves.
const CHECKOUT = join(homedir(), ".nomo");

// THE HOSTS' OWN UPDATE COMMANDS — printed for the user to run, never executed here (see the header).
//
// Claude has a first-class `plugin update`, and it is the ONLY thing that moves a Nomo install. Claude
// Code does auto-update plugins, but per-marketplace behind an `autoUpdate` flag that defaults ON for
// Anthropic-official marketplaces and OFF for third-party and local ones — measured, not assumed: on a
// machine here an official plugin moved 6.2.0 → 6.3.0 unattended while three third-party marketplaces
// had no `.git/FETCH_HEAD` at all, i.e. nothing had ever pulled them since clone. Nomo is third-party.
// Dropping this row would strand every user.
//
// Codex has no update verb whatsoever — `codex plugin` is add/list/marketplace/remove — so its row is
// GATED on how the marketplace was added and is built in preflight(); see codexMarketplaceSourceType.
/** Set on Windows (NOM-305): the line the installer and its commands print there instead of running. The
 *  same words as scripts/run.sh says to a command under Git Bash. */
const WINDOWS = process.platform === "win32" || process.platform === "cygwin"
  ? "Nomo doesn't support Windows yet. It runs on macOS and Linux. Details: https://docs.nomo.gg/setup/install"
  : "";

const CLAUDE_UPDATE = "claude plugin update nomo-cc@nomo";
/** The plan lines for a host that already has Nomo. A two-space prefix marks a line to TYPE. */
const CLAUDE_ROW = ["already installed — update it yourself with:", `  ${CLAUDE_UPDATE}`];

const VERSION = JSON.parse(
  readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "package.json"), "utf8"),
).version;

/** The name this was run as: `nomo` (the short bin, after `bun add -g nomo-ai`) or `nomo-ai`. Only the
 *  help text uses it. Never suggest `bunx nomo`/`npx nomo`: the npm package `nomo` is someone else's. */
const INVOKED = (process.argv[1] ?? "").split("/").pop() === "nomo" ? "nomo" : "nomo-ai";
/** The long form for this run: `npx nomo-ai` when it came through npm (npx sets npm_config_user_agent
 *  to `npm/…`), else `bunx nomo-ai` — an npx user may have no bun at all. */
const RUNNER = /^npm\//.test(process.env.npm_config_user_agent || "") ? "npx nomo-ai" : "bunx nomo-ai";
/** How the help names commands: `nomo` when run as it or when ours is on PATH, else RUNNER. */
const CMD = INVOKED === "nomo" || ["ours", "old"].includes(shortCommandState()) ? "nomo" : RUNNER;
/** One help row: the command, padded so the descriptions line up whichever name is shown. */
const row = (/** @type {string} */ c, /** @type {string} */ what) => `  ${`${CMD}${c}`.padEnd(CMD.length + 12)} ${what}`;

const USAGE = `${INVOKED} ${VERSION} — install (or update) the Nomo plugin for your coding agents.

${row("", "detect agents (ticked), press Enter, install, then pair")}
${CMD === "bunx nomo-ai" ? `  ${"npx nomo-ai".padEnd(CMD.length + 12)} same, without bun\n` : ""}
Commands (from any folder; they run your installed Nomo, shared by every agent here):
${row(" pair", "pair this computer with your phone (opens the QR page, then waits")}
${row("", "for the scan); `pair code` prints the typeable code instead").replace(CMD, " ".repeat(CMD.length))}
${row(" status", "is this computer paired, and is each agent set up")}
${row(" reset", "clear stuck sessions and send your activity summary now")}
${row(" unpair", "disconnect this computer from your phone (every agent here)")}
${row(" uninstall", "remove Nomo from the agents you name (see below)")}

An agent that already has Nomo shows an update instead of an install. OpenCode's is
done for you — it has no marketplace, so its checkout is its version. Claude Code and
Codex own their own updates, so their command is printed for you to run.

Agents (naming any one of these skips the picker):
  --claude                Claude Code
  --codex                 OpenAI Codex
  --opencode              OpenCode
  --cursor                Cursor (desktop app + cursor-agent CLI)
  --antigravity           Google Antigravity (desktop app + agy CLI)
  --devin                 Devin (CLI + Devin Desktop's Devin Local)
  --all                   all of them (Cursor/Antigravity/Devin only if on this machine)

Options:
  -y, --yes               no prompts; install every agent detected on this machine
                          (never pairs — run \`${CMD} pair\` after)
      --uninstall         same as the \`uninstall\` command
  -n, --dry-run           print the commands that would run, run nothing
      --no-global         do not install the short \`nomo\` command (installed by default
                          once an agent is set up, so \`nomo pair\` works from any folder)
      --ref <branch|tag>  OpenCode, Cursor, Antigravity and Devin only: install from this ref of the
                          repo instead of its default branch. Claude Code and Codex
                          install through their own marketplaces, which read the
                          default branch and take no ref — --ref cannot pin them.
      --approvals on|off  Cursor only: send Cursor's shell commands to your phone
                          (needs Cursor's Run Everything mode), e.g. ${CMD} --cursor --approvals on
  -h, --help              this
  -v, --version           print the version

In a terminal, the install ends with one question: "Pair your phone now? [Y/n]" (Enter
is yes; skipped when this computer is already paired). It never pairs without that
answer — --yes, --dry-run, CI and piped runs never ask and never pair. Pair any time
with \`${CMD} pair\`, or from inside the agent (/nomo-cc:pair, $nomo-pair, /nomo-pair).
${CMD === "nomo" ? "" : "\nShort form: the installer also adds the `nomo` command, so `nomo pair`, `nomo status`, …\nwork too. Never `bunx nomo` / `npx nomo`: that package is not ours.\n"}
Uninstall (removes only what Nomo wrote; your phone stays paired for your other agents):
  ${CMD} uninstall --cursor        Nomo's entries in ~/.cursor/hooks.json + /nomo-* skills
  ${CMD} uninstall --antigravity   the "nomo" block in ~/.gemini/config/hooks.json + plugin
  ${CMD} uninstall --devin         Nomo's hooks in ~/.config/devin/config.json + /nomo-* skills
  (the same as: node ~/.nomo/plugin/scripts/<agent>-install.mjs --uninstall)
  ${CMD} uninstall --opencode      the plugin stub ~/.config/opencode/plugins/nomo.js + /nomo-* commands
Not covered — each host removes its own install:
  Claude Code   claude plugin uninstall nomo-cc@nomo
  Codex         codex plugin remove nomo@nomo
  Devin plugin  devin plugins remove nomo`;

// ── plumbing ─────────────────────────────────────────────────────────────────────────────────────

let DRY = false;
// --ref pins the OpenCode checkout to one branch or tag; null means the repo's default branch, which
// is also the ONLY thing the other two legs can ever install (their marketplaces take an owner/repo
// and read the default branch — there is no ref to pass them). So this is deliberately not a global
// "install this version": it is scoped to the one leg that owns its own checkout.
/** @type {string | null} */
let REF = null;
// --approvals on|off: forwarded to cursor-install.mjs, the Cursor leg only (main refuses it anywhere
// else). null = not given, so the script keeps whatever the user chose before.
/** @type {"on" | "off" | null} */
let APPROVALS = null;

/** One colour decision for the whole file, so NO_COLOR turns off the banner and the bold/dim runs
 *  together instead of half of them. NO_COLOR is honoured as the convention defines it — set and
 *  non-empty disables, which is exactly what a falsy check on an env var already gives. FORCE_COLOR
 *  is the counterweight, for a caller that wants ANSI down a pipe anyway (`0` still means off). */
const COLOR =
  !process.env.NO_COLOR &&
  (process.stdout.isTTY || (!!process.env.FORCE_COLOR && process.env.FORCE_COLOR !== "0"));
const bold = (/** @type {string} */ s) => (COLOR ? `\u001b[1m${s}\u001b[0m` : s);
const dim = (/** @type {string} */ s) => (COLOR ? `\u001b[2m${s}\u001b[0m` : s);
const say = (s = "") => console.log(s);
const err = (/** @type {string} */ s) => console.error(s);

/** Is `name` an executable on PATH? A scan, not a `command -v` fork: no subprocess, and a test can
 *  point PATH at a throwaway directory and get a truthful answer. @param {string} name */
function onPath(name) {
  for (const dir of (process.env.PATH || "").split(":")) {
    if (!dir) continue;
    try {
      accessSync(join(dir, name), constants.X_OK);
      return true;
    } catch {}
  }
  return false;
}

/** CVE-2026-111497 (brotli decompression) runtime floor — a DELIBERATE TWIN of runtime_floor_warning in
 *  engine/src/commands/status.rs (this file ships alone, so it cannot share it). Any bun below 1.4.4, and
 *  node 22.x below 22.23.4; other node lines have no verified fix version and are not flagged. */
/** @param {string} name @param {string} version @returns {{ what: string, fix: string } | undefined} */
function runtimeFloorWarning(name, version) {
  const v = String(version).replace(/^v/, "").split(/[.+-]/).slice(0, 3).map(Number);
  if (v.length < 3 || v.some((n) => !Number.isInteger(n))) return undefined;
  const below = (/** @type {number[]} */ f) => (v[0] !== f[0] ? v[0] < f[0] : v[1] !== f[1] ? v[1] < f[1] : v[2] < f[2]);
  const what = `${name} ${version} is affected by CVE-2026-111497 (brotli decompression)`;
  if (name === "bun" && below([1, 4, 4])) return { what, fix: "upgrade to bun 1.4.4 or newer: bun upgrade" };
  if (name === "node" && v[0] === 22 && below([22, 23, 4])) return { what, fix: "upgrade Node.js to 22.23.4 or newer" };
  return undefined;
}

/** The JavaScript runtime this computer will use for what is still JavaScript (this installer, the short
 *  `nomo` command): bun when there is one, else node. Since 2.5.5 the hooks run the engine binary and
 *  use neither. A WARNING only — the install goes ahead either way. */
function hookRuntimeFloor() {
  if (process.versions.bun) return runtimeFloorWarning("bun", process.versions.bun);
  if (onPath("bun")) {
    const r = spawnSync("bun", ["--version"], { encoding: "utf8", timeout: 5000 });
    const v = (r.stdout || "").trim();
    return v ? runtimeFloorWarning("bun", v) : undefined;
  }
  return runtimeFloorWarning("node", process.versions.node);
}

/** A step failed if it returns a message. stdio is inherited so the host's own output — which is
 *  usually the real explanation — reaches the user unfiltered.
 *  @param {string} cmd @param {string[]} args @param {import("node:child_process").SpawnSyncOptions} [opts]
 *  @returns {string | null} */
function run(cmd, args, opts = {}) {
  const line = [cmd, ...args].join(" ");
  if (DRY) {
    say(`  ${dim("would run:")} ${line}`);
    return null;
  }
  say(`  ${dim("$")} ${line}`);
  const r = spawnSync(cmd, args, { stdio: "inherit", ...opts });
  if (r.error) return `${line}\n  ${r.error.message}`;
  if (r.status !== 0) return `${line}\n  exited ${r.status ?? `on signal ${r.signal}`}`;
  return null;
}

/** A read-only git query inside CHECKOUT. Empty string on any failure — every caller treats
 *  "could not tell" the same as "not the thing I asked about", which is the safe reading. */
const git = (/** @type {string[]} */ ...args) =>
  (spawnSync("git", ["-C", CHECKOUT, ...args], { encoding: "utf8" }).stdout || "").trim();

/** Does this `git remote get-url origin` output name EXACTLY our repo? Anchored at BOTH ends on a
 *  github.com host — what follows this check is a `git pull` aimed at that checkout, so another host,
 *  a GitLab-style subgroup path, or `KarrixLee/nomo-evil` must all fail. The three spellings git writes
 *  are accepted (`https://github.com/…`, `ssh://git@github.com/…`, `git@github.com:…`), each with an
 *  optional `.git` and trailing slash, case-insensitively (GitHub names are).
 *  engine/src/base/paths.rs `remote_is_ours` carries the same rule for opencode-update (test/manifests.test.ts
 *  pins the two together). */
const REMOTE_IS_OURS = new RegExp(`^(https://github\\.com/|ssh://git@github\\.com/|git@github\\.com:)${REPO}(\\.git)?/?$`, "i");
/** @param {string} remote */
const isOurCheckout = (remote) => REMOTE_IS_OURS.test(remote.trim());

/** THE one interactivity gate. Both ends have to be a terminal: with stdin piped there is nobody to
 *  answer the arrow menu, and with stdout piped the menu is painted into a file. Checking only one of
 *  them (stdin here, stdout there) is how the same piped run took two different paths. */
const interactive = () => Boolean(process.stdin.isTTY && process.stdout.isTTY);

/** The bundle that owns the OpenCode fetch/compare/pull. Present only from 2.1.22 on, so an older
 *  ~/.nomo simply takes the install path below — which pulls, and thereby installs this file for next
 *  time. Nothing to migrate. */
const UPDATE_ENTRY = join(CHECKOUT, "plugin", "dist", "opencode-update.mjs");
/** How this installer runs that updater: GLOBAL scope (`--global`), from $HOME. It only ever installs
 *  globally, so the directory somebody ran `bunx nomo-ai` from must not steer which checkout gets pulled
 *  and whose installer gets executed — the cwd stub is `/nomo-update`'s business, inside OpenCode. The
 *  cwd also covers an older updater that predates `--global` and ignores it. */
const UPDATE_ARGS = [UPDATE_ENTRY, "--global"];
const UPDATE_OPTS = { cwd: homedir() };

/** Cursor's installer inside the checkout, and Cursor's config dir (`$CURSOR_CONFIG_DIR` is the CLI's
 *  own documented override — the installer honours the same variable). */
const CURSOR_SCRIPT = join(CHECKOUT, "plugin", "scripts", "cursor-install.mjs");
const cursorDir = () => process.env.CURSOR_CONFIG_DIR || join(homedir(), ".cursor");
/** What the Cursor leg passes its installer: `--approvals on|off` when given, else nothing. */
const cursorArgs = () => (APPROVALS ? ["--approvals", APPROVALS] : []);
/** Antigravity's installer, and its global customization dir (holds hooks.json). */
const ANTIGRAVITY_SCRIPT = join(CHECKOUT, "plugin", "scripts", "antigravity-install.mjs");
const antigravityDir = () => join(homedir(), ".gemini", "config");
/** Devin's installer, and its user config dir (holds config.json, whose "hooks" key it merges into). */
const DEVIN_SCRIPT = join(CHECKOUT, "plugin", "scripts", "devin-install.mjs");
const devinDir = () => join(homedir(), ".config", "devin");
/** Already installed as the native Devin plugin (`devin plugins install KarrixLee/nomo`)? Read from
 *  Devin's plugin lock.json — the twin of devin-install.mjs devinPluginInstalled (this file ships
 *  alone, so it cannot import it). That install's skills are /nomo:*, not the installer's /nomo-*. */
function devinPluginInstalled() {
  try {
    const resolved = JSON.parse(readFileSync(join(homedir(), ".local", "share", "devin", "cli", "plugins", "lock.json"), "utf8"))?.resolved;
    return Array.isArray(resolved) && resolved.some((r) => r?.name === "nomo");
  } catch {
    return false;
  }
}
const DEVIN_PLUGIN_ROW = ["already installed as a Devin plugin (devin plugins) — nothing to install here"];

/** Is Nomo already installed for this host? Answered from the host's OWN plugin cache
 *  (`<cache>/<marketplace>/<plugin>/`): the MARKETPLACE directory name is whatever the user called it,
 *  so it is scanned, while the PLUGIN directory name is derived from our manifest and is an exact
 *  literal. Same discovery the plugin's hook-shim relies on in production.
 *
 *  DELIBERATELY BIASED TOWARDS "yes". A cache directory can outlive an uninstall, so this can read an
 *  uninstalled plugin as installed — and the consequence of that is a printed update command the user
 *  can read and ignore. The opposite mistake runs `marketplace add` over a source they repointed by
 *  hand, which is silent and wrong for every later update. Only one of those is recoverable by
 *  reading the screen.
 *
 *  NO VERSION IS REPORTED, on purpose: the cache keeps every version a host has ever fetched and the
 *  enabled one is recorded elsewhere, so the newest directory is a guess. A wrong version number here
 *  is worse than none.
 *
 *  Returns the MARKETPLACE NAME rather than a boolean, because Codex's update command names it and
 *  that name is user-chosen — `nomo` is only what our own install happens to produce. It falls out of
 *  the same scan for free, so nothing here guesses it.
 *  @param {string} cacheDir @param {string} plugin @returns {string | undefined} */
function hostHasNomo(cacheDir, plugin) {
  try {
    return readdirSync(cacheDir).find((marketplace) => existsSync(join(cacheDir, marketplace, plugin)));
  } catch {
    return undefined; // no cache directory at all — nothing installed
  }
}

/** `source_type` for one Codex marketplace, read out of ~/.codex/config.toml.
 *
 *  WHY IT DECIDES THE CODEX ROW. There is no `codex plugin update` verb at all, and what "update"
 *  means depends entirely on how the marketplace was added — which is exactly what this key records:
 *
 *    "git"   → Codex holds a SNAPSHOT, and `codex plugin marketplace upgrade <name>` refreshes it.
 *              That refresh IS the plugin update, so it is worth printing.
 *    "local" → Codex reads the plugin LIVE from the path; there is no snapshot and no versioned cache
 *              to refresh. A `git pull` in that directory is the whole update and there is nothing for
 *              the user to run, so printing a command would send them chasing a no-op.
 *
 *  Missing, unreadable, or any other value is treated as "not git" for the same reason: a missing line
 *  is invisible, a wrong one costs somebody an afternoon.
 *
 *  A five-line scan, not a TOML parser. This package's only real security claim is that it has zero
 *  dependencies, and one key out of one section does not justify spending it. Both spellings Codex can
 *  write are accepted — bare `[marketplaces.nomo]` and quoted `[marketplaces."my nomo"]`.
 *  @param {string} name @returns {string | undefined} */
function codexMarketplaceSourceType(name) {
  let text;
  try {
    text = readFileSync(join(homedir(), ".codex", "config.toml"), "utf8");
  } catch {
    return undefined;
  }
  let inSection = false;
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (line.startsWith("[")) {
      inSection = line === `[marketplaces.${name}]` || line === `[marketplaces."${name}"]`;
      continue;
    }
    if (!inSection) continue;
    const m = /^source_type\s*=\s*"([^"]*)"/.exec(line);
    if (m) return m[1];
  }
  return undefined;
}

/** What preflight() learned, keyed by agent id: `{ installed, lines }`. Read by plan(), which the
 *  arrow menu calls on EVERY keypress — so nothing in here may fork or touch the network. That is the
 *  whole reason it is a cache and not a function. */
const STATUS = new Map();

/** An agent that owns its own updates: say what the plan row already said, and run nothing. Returns
 *  null because from the caller's point of view this leg succeeded — there was simply nothing for us
 *  to do. The two-space prefix marks a line the user is meant to TYPE, which is the same convention
 *  the plan rows use, so a row with no command to type simply has no bold line.
 *  @param {string[]} lines */
function showUpdate(lines) {
  for (const l of lines) say(l.startsWith("  ") ? `    ${bold(l.trim())}` : `  ${dim(l)}`);
  return null;
}

/** Clone ~/.nomo, or bring an existing one up to date (or onto --ref). Shared by the two agents that
 *  install from a checkout we own rather than through a host marketplace — OpenCode and Cursor — so
 *  selecting both pulls twice, and the second pull is a no-op. Returns a failure, or null.
 *  @param {string} label @param {string} script the installer under plugin/scripts/, for the hints */
function ensureCheckout(label, script) {
  if (!onPath("git")) {
    return { error: "`git` is not on PATH", hint: `${label} installs from a checkout; install git and re-run.` };
  }
  if (existsSync(join(CHECKOUT, ".git"))) {
    // Somebody else's ~/.nomo would get a `git pull` aimed at it. Prove it is ours first.
    const remote = git("remote", "get-url", "origin");
    if (!isOurCheckout(remote)) {
      return {
        error: `${CHECKOUT} is a git checkout of something else (origin: ${remote || "?"})`,
        hint: `Move it aside, then re-run. Or install from a checkout you already have:\n    <checkout>/plugin/scripts/${script}`,
      };
    }
    // Which ref is it on? A branch checkout fast-forwards; a --ref checkout is deliberately
    // DETACHED and cannot. Confusing the two is how `git pull --ff-only` on a tag produces the
    // unreadable git error this flag exists to avoid.
    const branch = git("symbolic-ref", "--short", "-q", "HEAD");
    const at = branch || `detached at ${git("describe", "--tags", "--always") || "?"}`;
    if (REF) {
      // Pinning is one path for a branch AND a tag: fetch exactly that ref, detach onto it. No
      // local branch to fast-forward means no --ff-only, so the tag case cannot fail weirdly, and
      // a re-run is idempotent — it lands on whatever origin says that ref is right now.
      say(`  ${dim(`${CHECKOUT} already exists (${at}) — pinning to ${REF}`)}`);
      const fail =
        run("git", ["-C", CHECKOUT, "fetch", "--depth", "1", "origin", REF]) ||
        run("git", ["-C", CHECKOUT, "checkout", "--detach", "FETCH_HEAD"]);
      if (fail) {
        return {
          error: fail,
          hint: `Does \`${REF}\` exist in ${REPO}? Otherwise it is local changes in ${CHECKOUT} —\n` +
            `check \`git -C ${CHECKOUT} status\`, or move it aside and re-run.`,
        };
      }
    } else if (!branch) {
      // Refusing beats guessing: silently fast-forwarding a pin back onto the default branch
      // would undo a deliberate --ref with no way to notice.
      return {
        error: `${CHECKOUT} is ${at} — pinned by an earlier --ref run`,
        hint: "`git pull --ff-only` cannot update a detached HEAD. Re-run with --ref <branch-or-tag>\n" +
          `to move the pin, or delete ${CHECKOUT} to go back to the default branch.`,
      };
    } else {
      say(`  ${dim(`${CHECKOUT} already exists (${at}) — updating`)}`);
      const fail = run("git", ["-C", CHECKOUT, "pull", "--ff-only"]);
      if (fail) {
        return {
          error: fail,
          hint: `Local commits or a dirty tree in ${CHECKOUT}? Sort it out there, then re-run.`,
        };
      }
    }
  } else if (existsSync(CHECKOUT)) {
    return {
      error: `${CHECKOUT} exists but is not a git checkout`,
      hint: `Move it aside and re-run, or run the installer from a checkout you already have:\n    <checkout>/plugin/scripts/${script}`,
    };
  } else {
    // `--branch` takes a tag as happily as a branch. A clone that fails removes the directory it
    // made, so a bad ref leaves nothing half-written behind.
    //
    // The detach afterwards is load-bearing, not cosmetic: DETACHED IS HOW A PIN IS RECOGNISED
    // on a later run. A tag clone detaches on its own but a branch clone does not, and an
    // attached feature branch is indistinguishable from the default branch — a plain `bunx
    // nomo-ai` months later would fast-forward it and silently keep installing from a branch
    // nobody asked for. Detaching both makes the refusal above catch every pin.
    const fail =
      run("git", ["clone", "--depth", "1", ...(REF ? ["--branch", REF] : []), CLONE_URL, CHECKOUT]) ||
      (REF ? run("git", ["-C", CHECKOUT, "checkout", "--detach", "HEAD"]) : null);
    if (fail) {
      return {
        error: fail,
        hint: REF
          ? `Check network access to github.com, and that \`${REF}\` exists in ${REPO}.`
          : "Check network access to github.com and re-run.",
      };
    }
  }
  return null;
}

// ── the four agents ───────────────────────────────────────────────────────────────────────────────
//
// `detect` is "is this agent on this machine at all" (binary or config dir — a user who has run the
// agent once has the dir even if the binary lives behind a shell alias). `install` is what actually
// needs to be runnable, and each one checks its own prerequisite loudly rather than assuming detect
// implied it.

const AGENTS = [
  {
    id: "claude",
    label: "Claude Code",
    plan: () =>
      STATUS.get("claude")?.lines ??
      [`claude plugin marketplace add ${REPO}`, `claude plugin install nomo-cc@nomo -y`],
    // `next` is what is left AFTER the install, as whole sentences for the numbered "What's left" list.
    // No pairing step in any of them: one pairing covers every agent, so it is one shared step (or the
    // Pair-now question) instead of one per agent.
    next: () =>
      STATUS.get("claude")?.installed
        ? [`Run \`${CLAUDE_UPDATE}\`, then restart Claude Code.`]
        : ["Restart Claude Code so Nomo's hooks load."],
    // The in-agent pair command — only printed when no installed copy can run `nomo pair` (see summary()).
    pair: "/nomo-cc:pair in Claude Code",
    manualUninstall: "claude plugin uninstall nomo-cc@nomo",
    detect: () => onPath("claude") || existsSync(join(homedir(), ".claude")),
    installed: () => hostHasNomo(join(homedir(), ".claude", "plugins", "cache"), "nomo-cc"),
    install() {
      if (STATUS.get("claude")?.installed) return showUpdate(CLAUDE_ROW);
      if (!onPath("claude")) {
        return {
          error: "`claude` is not on PATH",
          hint: "Install the Claude Code CLI, or from inside Claude Code run:\n" +
            `    /plugin marketplace add ${REPO}\n    /plugin install nomo-cc@nomo`,
        };
      }
      // -y on install: it is only consumed by marketplaces that declare an install command (nomo does
      // not), but it is REQUIRED whenever stdin/stdout is not a TTY, which is exactly the CI shape.
      const fail =
        run("claude", ["plugin", "marketplace", "add", REPO]) ||
        run("claude", ["plugin", "install", "nomo-cc@nomo", "-y"]);
      return fail
        ? {
            error: fail,
            hint: "Run that command by hand, or from inside Claude Code:\n" +
              `    /plugin marketplace add ${REPO}\n    /plugin install nomo-cc@nomo`,
          }
        : null;
    },
  },
  {
    id: "codex",
    label: "OpenAI Codex",
    plan: () =>
      STATUS.get("codex")?.lines ?? [`codex plugin marketplace add ${REPO}`, `codex plugin add nomo@nomo`],
    // The /hooks step is Codex's own safety gate and nothing here can pre-approve it. Skipping it
    // leaves the plugin installed and silently doing nothing, so it is spelled out. No count: the
    // number of hooks changes between releases (status-cmd's CODEX_PLUGIN_HOOK_COUNT).
    next: () =>
      STATUS.get("codex")?.installed
        ? STATUS.get("codex").lines.some((/** @type {string} */ l) => l.startsWith("  "))
          ? ["Run the Codex command above, then restart Codex."]
          : [] // read live from a local marketplace — nothing to run, so nothing to list
        : ["Restart Codex, then type /hooks in it and trust the Nomo entries (Nomo stays off until you do)."],
    pair: "$nomo-pair in Codex",
    manualUninstall: "codex plugin remove nomo@nomo",
    detect: () => onPath("codex") || existsSync(join(homedir(), ".codex")),
    installed: () => hostHasNomo(join(homedir(), ".codex", "plugins", "cache"), "nomo"),
    install() {
      if (STATUS.get("codex")?.installed) return showUpdate(STATUS.get("codex").lines);
      if (!onPath("codex")) {
        return {
          error: "`codex` is not on PATH",
          hint: "Install the Codex CLI (>= 0.142), then run:\n" +
            `    codex plugin marketplace add ${REPO}\n    codex plugin add nomo@nomo`,
        };
      }
      const fail =
        run("codex", ["plugin", "marketplace", "add", REPO]) ||
        run("codex", ["plugin", "add", "nomo@nomo"]);
      return fail
        ? { error: fail, hint: "Run that command by hand. Codex >= 0.142 is required for `codex plugin`." }
        : null;
    },
  },
  {
    id: "opencode",
    label: "OpenCode",
    plan: () =>
      STATUS.get("opencode")?.lines ?? [
        `git clone --depth 1 ${REF ? `--branch ${REF} ` : ""}${CLONE_URL} ${CHECKOUT}`,
        `${CHECKOUT}/plugin/scripts/opencode-install.sh`,
      ],
    // Plugins load once at server start, and so does the pairing: this is the one agent where pairing
    // has to come BEFORE the restart, which is why the pair step leads the "What's left" list.
    next: () => ["Restart OpenCode (it loads Nomo only when it starts)."],
    pair: "/nomo-pair in OpenCode",
    uninstall: uninstallOpencode,
    detect: () =>
      onPath("opencode") ||
      existsSync(join(process.env.XDG_CONFIG_HOME || join(homedir(), ".config"), "opencode")),
    // Updatable means "there is a bundle here that knows how to update" — an older ~/.nomo predating
    // 2.1.22 has none, and takes the install path, which pulls and thereby installs it.
    installed: () => existsSync(UPDATE_ENTRY),
    install() {
      // --ref is a re-PIN, which is install-time behaviour: it detaches deliberately, and the update
      // path refuses a detached checkout precisely so it can never undo one. So the flag keeps the
      // clone/pin leg below, and only a plain run hands off to the updater.
      if (!REF && STATUS.get("opencode")?.installed) {
        const fail = run(process.execPath, UPDATE_ARGS, UPDATE_OPTS);
        return fail
          ? { error: fail, hint: `The updater prints what it refused to do and the command to run by hand.\n    git -C ${CHECKOUT} status` }
          : null;
      }
      const script = join(CHECKOUT, "plugin", "scripts", "opencode-install.sh");
      const checkout = ensureCheckout("OpenCode", "opencode-install.sh");
      if (checkout) return checkout;
      if (!DRY && !existsSync(script)) {
        return {
          error: `${script} is missing from the checkout`,
          hint: REF
            ? `Does \`${REF}\` have OpenCode support? Older refs do not ship that script.`
            : `Delete ${CHECKOUT} and re-run.`,
        };
      }
      const fail = run(script, []);
      return fail
        ? {
            error: fail,
            hint: "The script prints what it refused to do. A same-named file it did not write?\n" +
              `    ${script} --force`,
          }
        : null;
    },
  },
  {
    // No marketplace leg: Cursor's plugin docs cover the desktop app only, and one hook binary has to
    // serve the app AND the `cursor-agent` CLI. So, like OpenCode, it installs from the ~/.nomo
    // checkout — plugin/scripts/cursor-install.mjs merges Nomo's entries into Cursor's user-level
    // hooks.json (leaving every other tool's entries alone) and writes the /nomo-* skills.
    id: "cursor",
    label: "Cursor",
    plan: () =>
      STATUS.get("cursor")?.installed
        ? [`already installed — updates ${CHECKOUT}, then refreshes hooks.json and the /nomo-* skills` +
            (APPROVALS ? ` (phone approvals ${APPROVALS})` : "")]
        : [
            `git clone --depth 1 ${REF ? `--branch ${REF} ` : ""}${CLONE_URL} ${CHECKOUT}`,
            `node ${[CURSOR_SCRIPT, ...cursorArgs()].join(" ")}`,
          ],
    next: () => [
      "Restart Cursor (and any open cursor-agent) so it re-reads hooks.json.",
      ...(APPROVALS === "on"
        ? ["Phone approvals are on. They need Cursor's Run Everything mode: turn it on in Cursor's settings, or Cursor asks again on this computer after you tap Allow."]
        : []),
    ],
    pair: "/nomo-pair in Cursor",
    uninstallScript: CURSOR_SCRIPT,
    detect: () => onPath("cursor-agent") || onPath("cursor") || existsSync(cursorDir()),
    // The one agent whose installer NEEDS the host's own directory to exist (it merges into a file
    // there). Claude and Codex go through their CLI and say so when it is missing; OpenCode's script
    // creates what it needs. So `--all` on a machine without Cursor would fail the whole run on an
    // agent nobody there uses — it is skipped instead. Naming `--cursor` still tries, and fails clearly.
    skipUndetectedUnderAll: true,
    // Our own command sitting in Cursor's hooks.json — the bundle name is one only Nomo ships.
    installed: () => {
      try {
        return readFileSync(join(cursorDir(), "hooks.json"), "utf8").includes("cursor-status.mjs");
      } catch {
        return false;
      }
    },
    install() {
      const checkout = ensureCheckout("Cursor", "cursor-install.mjs");
      if (checkout) return checkout;
      if (!DRY && !existsSync(CURSOR_SCRIPT)) {
        return {
          error: `${CURSOR_SCRIPT} is missing from the checkout`,
          hint: REF
            ? `Does \`${REF}\` have Cursor support? Older refs do not ship that script.`
            : `Delete ${CHECKOUT} and re-run.`,
        };
      }
      // process.execPath, not `node`: whatever is running this script can run that one.
      const fail = run(process.execPath, [CURSOR_SCRIPT, ...cursorArgs()]);
      return fail
        ? {
            error: fail,
            hint: "The script's own line above says what it refused and why. Fix that and re-run;\n" +
              `    ${[process.execPath, CURSOR_SCRIPT, ...cursorArgs()].join(" ")}`,
          }
        : null;
    },
  },
  {
    // Cursor's twin: installs from the ~/.nomo checkout; antigravity-install.mjs writes ONE "nomo"
    // block into ~/.gemini/config/hooks.json (read by the app/IDE and the `agy` CLI) and the "nomo"
    // plugin (/nomo-* skills) into ~/.gemini/config/plugins/nomo.
    id: "antigravity",
    label: "Antigravity",
    plan: () =>
      STATUS.get("antigravity")?.installed
        ? [`already installed — updates ${CHECKOUT}, then refreshes hooks.json`]
        : [
            `git clone --depth 1 ${REF ? `--branch ${REF} ` : ""}${CLONE_URL} ${CHECKOUT}`,
            `node ${ANTIGRAVITY_SCRIPT}`,
          ],
    next: () => ["Restart Antigravity (and any open agy)."],
    pair: "/nomo-pair in Antigravity",
    uninstallScript: ANTIGRAVITY_SCRIPT,
    detect: () => onPath("agy") || existsSync(antigravityDir()),
    skipUndetectedUnderAll: true,
    installed: () => {
      try {
        return readFileSync(join(antigravityDir(), "hooks.json"), "utf8").includes("antigravity-hook.sh");
      } catch {
        return false;
      }
    },
    install() {
      const checkout = ensureCheckout("Antigravity", "antigravity-install.mjs");
      if (checkout) return checkout;
      if (!DRY && !existsSync(ANTIGRAVITY_SCRIPT)) {
        return {
          error: `${ANTIGRAVITY_SCRIPT} is missing from the checkout`,
          hint: REF
            ? `Does \`${REF}\` have Antigravity support? Older refs do not ship that script.`
            : `Delete ${CHECKOUT} and re-run.`,
        };
      }
      const fail = run(process.execPath, [ANTIGRAVITY_SCRIPT]);
      return fail
        ? { error: fail, hint: `The script's own line above says what it refused and why. Fix that and re-run;\n    ${process.execPath} ${ANTIGRAVITY_SCRIPT}` }
        : null;
    },
  },
  {
    // Antigravity's twin: installs from the ~/.nomo checkout; devin-install.mjs merges Nomo's hooks
    // into ~/.config/devin/config.json (read by the CLI and Devin Desktop's Devin Local) and writes
    // the user-level /nomo-* skills into ~/.config/devin/skills.
    id: "devin",
    label: "Devin",
    plan: () =>
      STATUS.get("devin")?.installed === "plugin"
        ? DEVIN_PLUGIN_ROW
        : STATUS.get("devin")?.installed
          ? [`already installed — updates ${CHECKOUT}, then refreshes config.json`]
          : [
              `git clone --depth 1 ${REF ? `--branch ${REF} ` : ""}${CLONE_URL} ${CHECKOUT}`,
              `node ${DEVIN_SCRIPT}`,
            ],
    next: () => (STATUS.get("devin")?.installed === "plugin" ? [] : ["Restart devin (and Devin Desktop)."]),
    // The native Devin plugin's skills are /nomo:*, and its copy is not one installedEntry can find.
    get pair() { return STATUS.get("devin")?.installed === "plugin" ? "/nomo:pair in devin" : "/nomo-pair in devin"; },
    uninstallScript: DEVIN_SCRIPT,
    detect: () => onPath("devin") || existsSync(devinDir()),
    skipUndetectedUnderAll: true,
    // "plugin" = the native Devin plugin owns it (its own skills, /nomo:*); true = this installer's hooks.
    installed: () => {
      if (devinPluginInstalled()) return "plugin";
      try {
        return readFileSync(join(devinDir(), "config.json"), "utf8").includes("devin-status.mjs");
      } catch {
        return false;
      }
    },
    install() {
      if (STATUS.get("devin")?.installed === "plugin") return showUpdate(DEVIN_PLUGIN_ROW);
      const checkout = ensureCheckout("Devin", "devin-install.mjs");
      if (checkout) return checkout;
      if (!DRY && !existsSync(DEVIN_SCRIPT)) {
        return {
          error: `${DEVIN_SCRIPT} is missing from the checkout`,
          hint: REF
            ? `Does \`${REF}\` have Devin support? Older refs do not ship that script.`
            : `Delete ${CHECKOUT} and re-run.`,
        };
      }
      const fail = run(process.execPath, [DEVIN_SCRIPT]);
      return fail
        ? { error: fail, hint: `The script's own line above says what it refused and why. Fix that and re-run;\n    ${process.execPath} ${DEVIN_SCRIPT}` }
        : null;
    },
  },
];

/** Fill STATUS, ONCE, before anything is rendered. Everything expensive lives here for one reason:
 *  the arrow menu repaints the plan on every keypress, and a network round-trip per arrow key would
 *  be unusable. It runs before the prompt rather than after it because the whole point is that the
 *  user decides with the answer already on screen.
 *
 *  ONLY OpenCode costs a round-trip, and only when it already has an updater to ask. `--dry-run` DOES
 *  still make that call, which is not a contradiction: the flag means "install nothing", and the check
 *  is read-only — it fetches and compares, it never touches the working tree. Skipping it would make
 *  the dry run's whole reason for existing (showing what the real run would do) the one thing it
 *  could not show.
 *  @param {Set<string>} selected @param {boolean} explicit */
function preflight(selected, explicit) {
  for (const a of AGENTS) STATUS.set(a.id, { installed: a.installed() });

  if (STATUS.get("claude").installed) STATUS.get("claude").lines = CLAUDE_ROW;

  // THE CODEX GATE. `installed` carries the marketplace NAME, and its source_type says whether an
  // update is a command at all. A local marketplace is read live, so there is genuinely nothing to
  // run — and every marketplace Codex ships with is local, which makes that the common case rather
  // than the corner one. Saying "installed" and stopping is the honest row; a command that no-ops is
  // not a smaller mistake for being well meant.
  const codex = STATUS.get("codex");
  if (codex.installed) {
    // Three answers, not two: an UNKNOWN source_type must not borrow local's explanation. Claiming
    // "Codex reads it live" when the file could not be read is the same wrong-line mistake, one level
    // up. It says the one thing it is sure of and stops.
    const kind = codexMarketplaceSourceType(codex.installed);
    codex.lines =
      kind === "git"
        ? ["already installed — update it yourself with:", `  codex plugin marketplace upgrade ${codex.installed}`]
        : kind === "local"
          ? ["already installed — Codex reads this one live from a local marketplace, so pulling that", "checkout is the whole update and there is no Codex command to run"]
          : ["already installed"];
  }

  const oc = STATUS.get("opencode");
  // The menu shows every agent, so the answer is needed whether or not OpenCode is ticked — but a
  // caller who named their agents will never see that row, and owes nobody a network call.
  if (!oc.installed || REF || (explicit && !selected.has("opencode"))) return;
  say(dim(`  checking ${CHECKOUT} for updates…`));
  // --dry-run on the updater is its READ-ONLY half: fetch, compare, report, change nothing. Its stdout
  // is already the one line a human should read (plus a `→` fix line when it refuses), so it is shown
  // verbatim rather than re-worded here — the plan preview and /nomo-update must not describe the same
  // state in two different sentences.
  const r = spawnSync(process.execPath, [...UPDATE_ARGS, "--dry-run"], { encoding: "utf8", ...UPDATE_OPTS });
  const out = `${r.stdout || ""}${r.stderr || ""}`.trim();
  oc.lines = out.length > 0 ? out.split("\n") : [`could not check ${CHECKOUT} for updates`];
}

// ── argv ─────────────────────────────────────────────────────────────────────────────────────────

/** @param {string[]} argv */
function parseArgs(argv) {
  const picked = new Set();
  /** The agents spelled out by flag — as opposed to swept in by --all. */
  const named = new Set();
  let all = false;
  let yes = false;
  let uninstall = false;
  let noGlobal = false;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "-h" || a === "--help") return { help: true };
    else if (a === "-v" || a === "--version") return { showVersion: true };
    else if (a === "-y" || a === "--yes") yes = true;
    else if (a === "-n" || a === "--dry-run") DRY = true;
    else if (a === "--uninstall") uninstall = true;
    // --global was the opt-in when the short command was asked about; it is the default now, so the
    // flag is still accepted (old scripts and docs) and does nothing.
    else if (a === "--global") {}
    else if (a === "--no-global") noGlobal = true;
    else if (a === "--all") {
      all = true;
      for (const ag of AGENTS) picked.add(ag.id);
    }
    else if (a === "--ref" || a.startsWith("--ref=")) {
      // A missing value would otherwise swallow the next flag and pin the checkout to "--opencode".
      REF = a === "--ref" ? argv[++i] : a.slice("--ref=".length);
      if (!REF || REF.startsWith("-")) return { needsValue: "--ref" };
    } else if (a === "--approvals" || a.startsWith("--approvals=")) {
      const v = a === "--approvals" ? argv[++i] : a.slice("--approvals=".length);
      if (v !== "on" && v !== "off") return { badApprovals: true };
      APPROVALS = v;
    } else if (a.startsWith("--") && AGENTS.some((ag) => ag.id === a.slice(2))) {
      picked.add(a.slice(2));
      named.add(a.slice(2));
    } else return { bad: a };
  }
  return { picked, yes, all, named, uninstall, noGlobal };
}

/** --ref reaches exactly one leg. Saying so out loud is the whole point: a flag that reads as
 *  "install this version" while two of three legs quietly ignore it is worse than no flag.
 *  @param {Set<string>} selected */
function refCaveat(selected) {
  /** The two that install from ~/.nomo. @param {{id: string}} a */
  const pinned = (a) => a.id === "opencode" || a.id === "cursor" || a.id === "antigravity" || a.id === "devin";
  const ignoring = AGENTS.filter((a) => !pinned(a) && selected.has(a.id)).map((a) => a.label);
  say(`${bold("Note:")} --ref ${REF} pins the ${CHECKOUT} checkout (OpenCode, Cursor, Antigravity, Devin) only.`);
  if (ignoring.length > 0) {
    say(dim(`  ${ignoring.join(" and ")} install through their own marketplace, which takes an`));
    say(dim(`  owner/repo and reads ${REPO}'s default branch. There is no ref to pass it, so`));
    say(dim(`  ${ignoring.length > 1 ? "those legs" : "that leg"} will install from the default branch regardless.`));
  }
  if (!AGENTS.some((a) => pinned(a) && selected.has(a.id))) say(dim("  None of them is selected, so --ref changes nothing in this run."));
  say();
}

// ── the prompt ───────────────────────────────────────────────────────────────────────────────────

/** @param {Set<string>} selected */
function render(selected) {
  say();
  AGENTS.forEach((a, i) => {
    const on = selected.has(a.id);
    say(`  ${i + 1}. [${on ? "*" : " "}] ${bold(a.label)}${a.detect() ? "" : dim("  (not detected)")}`);
    if (on) for (const line of a.plan()) say(`         ${dim(line)}`);
  });
  say();
}

// The arrow-key list. Hand-rolled on raw mode + ANSI rather than a prompt library: this package's
// only real security claim is that it has zero dependencies and no postinstall, and a transitive dep
// in the thing a user runs to wire up their agents would spend exactly that claim. The one piece not
// hand-rolled is the key DECODER — node:readline's own emitKeypressEvents, which already carries the
// two things a hand-written one gets wrong: an escape sequence split across `data` events, and a
// paste that delivers fifty keys in one chunk.

const HIDE_CURSOR = "\u001b[?25l";
const SHOW_CURSOR = "\u001b[?25h";
// Esc is `\u001b`, and so is the first byte of every arrow key. The two ways to tell them apart are
// to look at chunk boundaries (a `data` event that is exactly one Esc byte) or to wait a moment for
// a continuation. This takes the timer, because the chunk shape is the thing the decoder above is
// deliberately hiding — reading it back would mean hand-writing the parser after all, and the split
// arrow key is a worse bug than a 50ms Esc. 50 rather than node's 500 default because half a second
// of nothing after a keypress reads as a hang; it is still ~40x the gap between the bytes of one
// arrow key on any link you would type over. A stray Esc INSIDE a paste never gets here: the
// decoder pairs it with whatever follows and reports meta+that key, so only a trailing one asks.
const KEYS = { escapeCodeTimeout: 50 };

/** One terminal row per line, so the cursor-up count below stays true: a line that wrapped would
 *  make the next redraw start mid-block and walk the list down the screen. ANSI runs are copied
 *  through and cost no width. The width comes back with the line because the redraw needs it later,
 *  at a window size that may no longer be this one.
 *  @param {string} s @param {number} w @returns {[string, number]} the line, and its visible width */
function fit(s, w) {
  let out = "";
  let n = 0;
  for (let i = 0; i < s.length; i++) {
    if (s[i] === "\u001b") {
      const end = s.indexOf("m", i);
      if (end < 0) break;
      out += s.slice(i, end + 1);
      i = end;
    } else if (n < w) {
      out += s[i];
      n++;
    } else return [out + (COLOR ? "\u001b[0m…" : "…"), n + 1];
  }
  return [out, n];
}

/** The frame as lines. `cursor < 0` is the settled frame left on screen after the prompt ends —
 *  same list, no marker, no key hints to read as still-live.
 *  @param {Set<string>} selected @param {Map<string, unknown>} detected @param {number} cursor */
function frame(selected, detected, cursor) {
  const rows = [""];
  AGENTS.forEach((a, i) => {
    const on = selected.has(a.id);
    const here = i === cursor;
    // Detected agents open ticked (so the common case is a single Enter), but detection still carries
    // itself visually: a found agent is bold and says so, one that is missing is dimmed whole.
    const found = !!detected.get(a.id);
    const label = found ? `${bold(a.label)}${dim("  (detected)")}` : dim(`${a.label}  (not detected)`);
    rows.push(`  ${here ? bold("❯") : " "} ${dim(`${i + 1}.`)} [${on ? "*" : " "}] ${label}`);
    // The plan follows the CURSOR as well as the tick, so an unticked row still shows what it would
    // run before anyone ticks it.
    if (on || here) for (const line of a.plan()) rows.push(`         ${dim(line)}`);
  });
  rows.push("");
  if (cursor >= 0) rows.push(`  ${dim("enter install the ticked agents · space tick/untick · ↑↓ move · q quit")}`);
  return rows;
}

/** The visible width of every line in the frame currently on screen — not a count of them. See
 *  paint: after a resize those are different numbers, and it is the widths that survive. */
let painted = /** @type {number[]} */ ([]);

/** Redraw in place: back up over the last frame, overwrite it line by line, then erase whatever the
 *  old frame had below the new one (the block shrinks every time an agent is unticked). Never a
 *  screen clear and never a reprint — the banner above must survive and the scrollback must not
 *  collect one copy of the list per keypress.
 *  @param {string[]} rows */
function paint(rows) {
  const cols = process.stdout.columns ?? 80;
  // How many ROWS the last frame occupies right now, which is its line count only until the window
  // narrows under one of those lines: the terminal has since reflowed that line into two, and a
  // plain line count would move up too few and start redrawing inside the old frame. Both misses are
  // bounded and neither survives the next keypress, but they are not equally tidy — counting high
  // walks the block up over the banner and the trailing erase leaves that clean, while counting low
  // strands the old frame's top rows on screen. So when the two models disagree, this counts high.
  //
  // ponytail: assumes the emulator reflows on resize — Terminal.app, iTerm2, VS Code, Ghostty, vte
  // and Windows Terminal all do. One that clips instead (xterm) loses the banner for one frame.
  // Exact for both would need a cursor-position report round-tripped through the key decoder.
  const up = painted.reduce((n, w) => n + Math.max(1, Math.ceil(w / Math.max(cols, 1))), 0);
  const lines = rows.map((r) => fit(r, Math.max(cols - 2, 8)));
  painted = lines.map(([, w]) => w);
  process.stdout.write(
    `${up > 0 ? `\u001b[${up}A` : ""}\r${lines.map(([text]) => `\u001b[2K${text}`).join("\n")}\n\u001b[0J`,
  );
}

/** @param {Set<string>} selected @returns {Promise<"install"|"quit"|"interrupt"|"fallback">} */
function chooseArrows(selected) {
  // Fixed for the life of the prompt, and this runs per keypress — a PATH scan per arrow key is a
  // waste even when it is a fast one.
  const detected = new Map(AGENTS.map((a) => [a.id, a.detect()]));
  const stdin = process.stdin;
  // Open on the first agent this machine actually has (already ticked — see main), so its plan is the
  // one on screen. All-missing falls back to the top.
  let cursor = Math.max(AGENTS.findIndex((a) => detected.get(a.id)), 0);
  let live = true;
  painted = [];

  return new Promise((resolve) => {
    // ONE teardown, reached by every exit there is: Enter, q, Esc, Ctrl-C, Ctrl-D, a SIGINT sent
    // from somewhere else, and `exit` for an uncaught throw on the way out. Idempotent, so the
    // paths that overlap cost nothing. A CLI that hands back a terminal with no cursor, or still in
    // raw mode, is the kind of bug people remember the name of.
    const teardown = () => {
      if (!live) return;
      live = false;
      stdin.off("keypress", onKey);
      stdin.off("end", onEnd);
      process.stdout.off("resize", onResize);
      process.off("SIGINT", onSigint);
      process.off("exit", teardown);
      try {
        stdin.setRawMode(false);
      } catch {}
      stdin.pause();
      process.stdout.write(SHOW_CURSOR);
    };
    const finish = (/** @type {"install"|"quit"|"interrupt"} */ result) => {
      if (!live) return;
      paint(frame(selected, detected, -1));
      teardown();
      resolve(result);
    };
    // Raw mode is why this one is safe where permission.ts's process-wide handler was not: this
    // script owns its process, the handler is only alive while the prompt is, and teardown removes
    // it. It is also nearly unreachable — in raw mode Ctrl-C is delivered as the \u0003 byte below,
    // not as a signal — so it is here for a `kill -INT` from elsewhere.
    const onSigint = () => finish("interrupt");
    const onEnd = () => finish("quit");
    // A resize is not a keypress, so without this the frame sits at the old width until the user
    // happens to touch a key — every line in it fitted to a window that no longer exists. It goes
    // through the same teardown as the rest: node keeps a SIGWINCH handler alive for as long as one
    // `resize` listener is attached, and this stream outlives the prompt by the whole install.
    //
    // It cannot interleave with a keypress redraw. Both are ordinary callbacks on one thread and
    // paint is a single synchronous write, so one always finishes before the other starts and a lock
    // here would be theatre. What DOES cross between them is `painted`, which is why that is the
    // widths of what is on screen rather than a count of lines — see paint.
    const onResize = () => paint(frame(selected, detected, cursor));
    /** @param {string} str @param {{name?: string, ctrl?: boolean}} [key] */
    const onKey = (str, key) => {
      const n = AGENTS.length;
      const name = key?.name;
      const toggle = (/** @type {number} */ i) => {
        const id = AGENTS[i].id;
        selected.has(id) ? selected.delete(id) : selected.add(id);
      };
      // Ctrl-C in raw mode is not a signal, it is this byte, and the process has to do the exiting
      // itself — including the non-zero status a shell expects from an interrupted command.
      if (key?.ctrl && name === "c") return finish("interrupt");
      if (name === "return" || name === "enter") return finish(selected.size > 0 ? "install" : "quit");
      // Ctrl-D is the same "no" it was when this prompt was a readline question.
      if (name === "escape" || name === "q" || (key?.ctrl && name === "d")) return finish("quit");
      if (name === "up" || name === "k") cursor = (cursor + n - 1) % n;
      else if (name === "down" || name === "j") cursor = (cursor + 1) % n;
      else if (name === "space") toggle(cursor);
      // The numbered list this replaced is muscle memory for anyone who ran an earlier version.
      else if (/^[1-9]$/.test(str) && Number(str) <= n) toggle((cursor = Number(str) - 1));
      else return; // unknown key: no repaint, no "not a choice" noise
      paint(frame(selected, detected, cursor));
    };

    process.stdout.on("resize", onResize);
    process.on("SIGINT", onSigint);
    process.on("exit", teardown);
    emitKeypressEvents(stdin, /** @type {any} */ (KEYS));
    stdin.on("keypress", onKey);
    // In raw mode Ctrl-D is a key (handled above); a stdin that actually ENDS (pty hangup) would
    // otherwise leave this promise pending and node would exit 13 on the unsettled await.
    stdin.once("end", onEnd);
    try {
      stdin.setRawMode(true);
    } catch {
      // A TTY that will not go raw (some CI shims, an odd pty). Hand back the numbered list rather
      // than a prompt that cannot read a key — and unwind everything set up above first.
      teardown();
      return resolve("fallback");
    }
    stdin.resume();
    process.stdout.write(HIDE_CURSOR);
    paint(frame(selected, detected, cursor));
  });
}

/** @param {Set<string>} selected @returns {Promise<"install"|"quit"|"interrupt">} */
async function choose(selected) {
  // NOMO_TEST_NUMBERED_PROMPT=1 (test seam, README "Tests"): the numbered prompt, as if raw mode threw.
  if (interactive() && process.env.NOMO_TEST_NUMBERED_PROMPT !== "1" && typeof process.stdin.setRawMode === "function") {
    const result = await chooseArrows(selected);
    if (result !== "fallback") return result;
  }
  return (await chooseNumbered(selected)) ? "install" : "quit";
}

/** The pre-arrow prompt, kept for a terminal that cannot go raw. Nothing here is dead code by
 *  choice: it is the only path left when setRawMode is missing or throws.
 *  @param {Set<string>} selected */
async function chooseNumbered(selected) {
  // `terminal: false` is the load-bearing word. readline turns it on from output.isTTY and then
  // sets raw mode ITSELF to do its own line editing — which on the one terminal this function
  // exists for is the call that just threw, and it would throw again out of createInterface and
  // take the whole install down with a stack trace. Off, the tty stays canonical and does the
  // echoing and the backspace handling in the kernel, which is all this prompt ever needed.
  const rl = createInterface({ input: process.stdin, output: process.stdout, terminal: false });
  try {
    for (;;) {
      render(selected);
      // Ctrl+D (end of input) is a user saying "no", not a crash — see ask() for why it needs help.
      const line = await ask(rl, `${bold("Enter")} to install the ticked agents, a number to tick/untick, ${bold("q")} to quit: `);
      if (line === null) {
        say();
        return false;
      }
      const answer = line.trim();
      if (answer === "") return selected.size > 0;
      if (answer === "q" || answer === "quit") return false;
      let understood = false;
      for (const tok of answer.split(/[\s,]+/)) {
        const n = Number(tok);
        if (Number.isInteger(n) && n >= 1 && n <= AGENTS.length) {
          const id = AGENTS[n - 1].id;
          selected.has(id) ? selected.delete(id) : selected.add(id);
          understood = true;
        }
      }
      if (!understood) say(`  ${dim(`not a choice: ${answer}`)}`);
    }
  } finally {
    rl.close();
  }
}

// ── the banner ───────────────────────────────────────────────────────────────────────────────────
//
// TYPOGRAPHIC, not pictorial — and that is a finding, not a shortcut. The Nomo mark is a soft
// pastel gradient with no strong silhouette: pre-rendered into the 6–9 rows that can sit above a
// 15-line install plan it collapses into a coral smudge beside a blue lump, whichever technique
// draws it (half-blocks, character density, arc-only, a redrawn thin sweep — all four were
// rendered and looked at; tools/make-banner.py still generates the block form if that call is
// ever revisited). What survives at terminal resolution is the icon's COLOUR, so that is all the
// banner keeps: the coral→periwinkle sweep, run across the wordmark and a rule under it.

const CORAL = [222, 152, 131]; // sampled straight off assets/icon.png — the arc's far end...
const PERI = [150, 158, 240]; //  ...and the blob, which is periwinkle, not the blue it looks at 1px
// Both source tones are pale enough to vanish on a white terminal, so every step is darkened by
// this much. At 0.78 the worst letter clears 4.5 : 1 against white AND against #1a1b1e, which is
// what lets ONE banner ship for light and dark terminals both.
const SWEEP_DIM = 0.78;
const TAGLINE = "Nomo plugin installer";

/** `s` painted with the icon's gradient, one 24-bit escape per character. Short strings only —
 *  this is ~15 bytes a char and the whole banner is under 40 of them.
 *  @param {string} s @param {boolean} [isBold] */
function sweep(s, isBold) {
  const n = Math.max(s.length - 1, 1);
  const body = [...s]
    .map((ch, i) => {
      const [r, g, b] = CORAL.map((a, k) => Math.round((a + ((PERI[k] - a) * i) / n) * SWEEP_DIM));
      return `\u001b[38;2;${r};${g};${b}m${ch}`;
    })
    .join("");
  return `${isBold ? "\u001b[1m" : ""}${body}\u001b[0m`;
}

function banner() {
  // Not a TTY means something is READING this — a pipe, a CI log, `| tee`. Colour there is noise,
  // so the whole lockup goes and not merely its colour; NO_COLOR lands in the same branch, because
  // an uncoloured rule under an uncoloured wordmark is just two lines of clutter. A window too
  // narrow to hold the rule gets the same one-liner, which was the entire output before any of
  // this existed.
  if (!COLOR || (process.stdout.columns ?? 0) < TAGLINE.length + 4) {
    say(`${bold("nomo-ai")} ${dim(VERSION)} — ${TAGLINE}`);
    return;
  }
  say();
  say(`  ${sweep("nomo-ai", true)} ${dim(VERSION)}`);
  say(`  ${sweep("─".repeat(TAGLINE.length))}`);
  say(`  ${dim(TAGLINE)}`);
}

// ── uninstall ────────────────────────────────────────────────────────────────────────────────────
//
// An agent flag is REQUIRED: no picker, no "everything detected". Removing is the one action here a
// stray Enter should never be able to do. Each agent's own installer does the removal (it already
// knows exactly what it wrote); an agent whose install belongs to its host gets that host's command
// printed instead — nothing here drives a host's uninstall.

/** OpenCode's install is files opencode-install.sh generated — nothing to hand back to a host CLI and
 *  no checkout needed to undo it (unlike the .mjs installers, whose removal edits a shared JSON file).
 *  Removes ONLY files carrying that script's ownership proof, the same test its `claim` uses: the
 *  stub must re-export a Nomo `dist/opencode.js`, a command file must carry the `nomo-opencode-install`
 *  marker. The user's other plugins, commands and opencode.json are never read. Same config dir the
 *  installer writes to: $XDG_CONFIG_HOME/opencode, else ~/.config/opencode. @returns {string | null} */
function uninstallOpencode() {
  const dir = join(process.env.XDG_CONFIG_HOME || join(homedir(), ".config"), "opencode");
  const mine = (/** @type {string} */ path, /** @type {RegExp} */ proof) => { try { return proof.test(readFileSync(path, "utf8")); } catch { return false; } };
  const targets = [];
  // plugins/ is today's stub; plugin/ is the pre-631f3f2 one the installer migrates away.
  for (const sub of ["plugins", "plugin"]) {
    const stub = join(dir, sub, "nomo.js");
    if (mine(stub, /nomo-opencode-install|dist\/opencode\.js/)) targets.push(stub);
  }
  /** @type {string[]} */
  let commands = [];
  try { commands = readdirSync(join(dir, "commands")).filter((n) => /^nomo-.*\.md$/.test(n)); } catch { /* none */ }
  for (const name of commands) {
    const file = join(dir, "commands", name);
    if (mine(file, /nomo-opencode-install/)) targets.push(file);
  }
  if (targets.length === 0) {
    say(`  ${dim(`nothing of Nomo's in ${dir}`)}`);
    return null;
  }
  for (const file of targets) {
    if (DRY) { say(`  ${dim("would remove:")} ${file}`); continue; }
    try { unlinkSync(file); } catch (e) { return `could not remove ${file}: ${/** @type {Error} */ (e).message}`; }
    say(`  ${dim("removed")} ${file}`);
  }
  if (!DRY) try { rmdirSync(join(dir, "plugin")); } catch { /* not empty, or never there */ }
  say(`  Restart OpenCode to unload it. ${dim("OpenCode 2.x background service: opencode service restart")}`);
  return null;
}

/** @param {Set<string>} selected */
function uninstall(selected) {
  if (selected.size === 0) {
    err("nomo-ai: --uninstall needs to know which agent — name it, e.g.:");
    err(`  ${CMD} uninstall --devin   (or --cursor, --antigravity, --opencode)`);
    return 2;
  }
  if (DRY) say(dim("dry run — nothing will be removed\n"));
  const failures = [];
  for (const agent of AGENTS.filter((a) => selected.has(a.id))) {
    say(bold(agent.label));
    if (agent.uninstall) {
      const fail = agent.uninstall();
      if (fail) {
        failures.push(agent);
        err(`  ${bold("FAILED")}: ${fail}`);
      }
      say();
      continue;
    }
    if (!agent.uninstallScript) {
      say(`  ${dim("not covered by nomo-ai — remove it with:")}`);
      // Every agent without an uninstall script (Claude Code, Codex) names its host command.
      say(`    ${bold(/** @type {string} */ (agent.manualUninstall))}`);
      say();
      continue;
    }
    if (!DRY && !existsSync(agent.uninstallScript)) {
      failures.push(agent);
      err(`  ${agent.uninstallScript} is missing — Nomo was not installed from ${CHECKOUT}.`);
      err(`  Installed from another checkout? Run: node <checkout>/plugin/scripts/${agent.id}-install.mjs --uninstall`);
      say();
      continue;
    }
    const fail = run(process.execPath, [agent.uninstallScript, "--uninstall"]);
    if (fail) {
      failures.push(agent);
      err(`  ${bold("FAILED")}: ${fail}`);
    }
    say();
  }
  // Not removed here: every agent's terminal commands use it, not just the one being removed.
  if (["ours", "old"].includes(shortCommandState())) say(dim(`The short \`nomo\` command stays. To remove it too: ${globalInstallCmd(true).join(" ")}`));
  return failures.length > 0 ? 1 : 0;
}

// ── commands: pair / status / reset / unpair ──────────────────────────────────────────────────────────────
//
// The same plugin entries the agents' slash commands run (/nomo-cc:pair, $nomo-reset, /nomo-status…),
// for a human in any folder. This package ships no plugin code, so each command finds the INSTALLED
// copy the way the rest of the plugin does and runs its dist entry through that copy's run.sh (bun/node
// resolution and bun's --config=/dev/null --env-file=/dev/null live there). Pairing, sessions and the watchdog are one
// shared state folder per computer, so one reset or pairing here covers every agent.

/** command → [dist entry, argv]. `pair` is the start + the wait in one go, as the slash commands do in
 *  two steps; `pair code` is their typeable-code form. */
/** @type {Record<string, (a: string[]) => [string, string[]]>} */
const COMMANDS = {
  pair: (a) => (a[0] === "code" ? ["pair", ["--show-code", ...a.slice(1)]] : ["pair", a]),
  status: (a) => ["status-cmd", a],
  reset: (a) => ["reset", a],
  unpair: (a) => ["unpair", a],
};

const ccDir = () => process.env.NOMO_CC_DIR || join(homedir(), ".config", "cc-status");

/** A plugin copy's version, from its own manifest; "" when unreadable. @param {string} root */
function pluginVersion(root) {
  for (const m of [".claude-plugin", ".codex-plugin"]) {
    try {
      const v = JSON.parse(readFileSync(join(root, m, "plugin.json"), "utf8")).version;
      if (typeof v === "string") return v;
    } catch {}
  }
  return "";
}

/** Is version `a` strictly newer than `b`? Numeric per component; unreadable reads as 0.0.0.
 *  @param {string} a @param {string} b */
function versionNewer(a, b) {
  const p = (/** @type {string} */ v) => v.split(/[-+]/)[0].split(".").map((n) => (/^\d+$/.test(n) ? Number(n) : 0));
  const x = p(a), y = p(b);
  for (let i = 0; i < Math.max(x.length, y.length, 3); i++) if ((x[i] ?? 0) !== (y[i] ?? 0)) return (x[i] ?? 0) > (y[i] ?? 0);
  return !a.includes("-") && b.includes("-"); // equal numbers: a release outranks its prerelease (as the shim)
}

/** Every installed copy the hook shim would launch, plus ~/.nomo, in tie-break order: the stamp root
 *  (both fields, ABSOLUTE root only — a malformed stamp can never mean the current folder), ~/.nomo
 *  (OpenCode, Cursor, Antigravity), then the shim's own cache scan (hook-shim.sh step b):
 *  `~/.codex|.claude/plugins/cache/<marketplace>/<nomo|nomo-cc>/<version>/`, skipping a Codex
 *  `.orphaned_at` (superseded) directory. Marketplace checkouts are never candidates (NOM-134).
 *  @returns {string[]} */
function installedRoots() {
  const roots = [];
  try {
    const m = /^\S+\s+(\/.*)$/.exec(readFileSync(join(ccDir(), "hook-shim.stamp"), "utf8").trim());
    if (m) roots.push(m[1]);
  } catch {}
  roots.push(join(CHECKOUT, "plugin"));
  for (const [host, plugin] of [[".codex", "nomo"], [".claude", "nomo-cc"]]) {
    const cache = join(homedir(), host, "plugins", "cache");
    for (const mp of readdirSafe(cache)) {
      for (const v of readdirSafe(join(cache, mp, plugin))) {
        const root = join(cache, mp, plugin, v);
        if (!existsSync(join(root, ".orphaned_at"))) roots.push(root);
      }
    }
  }
  return roots;
}
/** @param {string} dir */
const readdirSafe = (dir) => {
  try { return readdirSync(dir); } catch { return []; }
};

/** How to run `entry`: the HIGHEST plugin version among installedRoots() that has `scripts/run.sh` and
 *  `dist/<entry>.mjs` (the first such on a tie), through that copy's run.sh. An older copy may lack what
 *  the command is for (a 2.3.x reset sends no activity). Undefined when nothing is installed.
 *  @param {string} entry @returns {[string, string[]] | undefined} */
function installedEntry(entry) {
  const usable = installedRoots().filter((root) =>
    existsSync(join(root, "scripts", "run.sh")) && existsSync(join(root, "dist", `${entry}.mjs`)));
  const version = (/** @type {string} */ root) => pluginVersion(root) || root.slice(root.lastIndexOf("/") + 1);
  const best = usable.reduce((x, y) => (versionNewer(version(y), version(x)) ? y : x), usable[0] ?? "");
  return best ? [join(best, "scripts", "run.sh"), [join(best, "dist", `${entry}.mjs`)]] : undefined;
}

/** The engine binary a plugin copy runs on this machine (plan 4.1): `bin/nomo-darwin`, or
 *  `bin/nomo-linux-<uname -m>`. Why it cannot run, or undefined when it can. A copy without bin/ is a
 *  2.5.4-or-older TypeScript copy, which runs on bun/node and has nothing to report. Hooks never say this
 *  themselves (a hook stays silent whatever happens), so the installer is where a user hears it.
 *  @param {string} root @returns {string | undefined} */
function engineProblem(root) {
  if (!existsSync(join(root, "bin"))) return undefined;
  const arch = /** @type {Record<string, string>} */ ({ x64: "x86_64", arm64: "aarch64" })[process.arch] ?? process.arch;
  const name = process.platform === "darwin" ? "nomo-darwin" : process.platform === "linux" ? `nomo-linux-${arch}` : "";
  const file = join(root, "bin", name);
  if (!name || !existsSync(file)) {
    return `Nomo has no engine for this system (${osType()} ${os.machine?.() ?? process.arch}), so its hooks stay silent on this computer.`;
  }
  try {
    accessSync(file, constants.X_OK);
  } catch {
    return `the Nomo engine cannot run: ${file}\n  Reinstall, or make it executable: chmod +x '${file}'`;
  }
  return undefined;
}

/** Run one command's entry with the terminal attached; its output and exit status are the command's.
 *  @param {string} name @param {string[]} rest */
function runCommand(name, rest) {
  if (rest.includes("-h") || rest.includes("--help")) {
    say(USAGE);
    return 0;
  }
  if (WINDOWS) {
    err(WINDOWS);
    return 1;
  }
  const [entry, args] = COMMANDS[name](rest);
  const how = installedEntry(entry);
  if (!how) {
    err(`nomo-ai: Nomo is not installed on this computer yet — run \`${RUNNER}\` first.`);
    return 1;
  }
  const exec = (/** @type {string[]} */ a) => {
    const r = spawnSync(how[0], [...how[1], ...a], { stdio: "inherit" });
    if (r.error) err(`nomo-ai: could not run ${how[0]}: ${r.error.message}`);
    return r.status ?? 1;
  };
  const code = exec(args);
  // `pair` = start, then wait for the scan, unless the caller already chose a step.
  if (name === "pair" && code === 0 && !args.some((a) => a === "wait" || a === "wire-notify" || a === "--check")) {
    const waited = exec(["wait"]);
    // Codex's $nomo-pair also wires its `notify` backstop (a reliable "done" when a Codex hook
    // misfires); pairing from here has to do the same or Codex users lose it. Same entry, same
    // idempotent command the skill runs. Best-effort: the pairing already succeeded.
    if (waited === 0 && AGENTS.find((a) => a.id === "codex")?.installed()) {
      if (exec(["wire-notify"]) !== 0) say(dim("Codex's notify backstop was not wired — $nomo-pair in Codex retries it."));
    }
    return waited;
  }
  return code;
}

// ── the short `nomo` command ─────────────────────────────────────────────────────────────────────
//
// `nomo pair` instead of `bunx nomo-ai pair`, by installing this same package globally (its second bin
// is `nomo`). Installed after a successful install, asked of nobody; `--no-global` skips it.
// Never `bunx nomo` / `npx nomo`: that npm package is someone else's. No sudo, ever — a failed install
// is one line and the run's exit status is unchanged.

/** Is `nomo` on PATH, and is it THIS package? Decided from the file it resolves to (bin/nomo-ai.mjs
 *  with a package.json named nomo-ai beside it) — a foreign `nomo` is never executed to find out.
 *  `node_modules/.bin` entries are skipped: npx/bunx put the package's own bins there while it runs,
 *  which is not an install. "old" is ours at another version than this run's.
 *  @returns {"ours" | "old" | "foreign" | "missing"} */
function shortCommandState() {
  for (const dir of (process.env.PATH || "").split(":")) {
    if (!dir || dir.endsWith("/node_modules/.bin")) continue;
    const p = join(dir, "nomo");
    try {
      accessSync(p, constants.X_OK);
    } catch {
      continue;
    }
    try {
      const real = realpathSync(p);
      const pkg = JSON.parse(readFileSync(join(dirname(real), "..", "package.json"), "utf8"));
      if (!real.endsWith("/bin/nomo-ai.mjs") || pkg.name !== "nomo-ai") return "foreign";
      return pkg.version === VERSION ? "ours" : "old";
    } catch {
      return "foreign";
    }
  }
  return "missing";
}

/** bun when this run came from bun (bunx / `bun x` say so in npm_config_user_agent), else npm.
 *  @param {boolean} [remove] */
function globalInstallCmd(remove = false) {
  const bun = !!process.versions.bun || /^bun\//.test(process.env.npm_config_user_agent || "") || (!onPath("npm") && onPath("bun"));
  if (bun) return ["bun", remove ? "remove" : "add", "-g", "nomo-ai"];
  return ["npm", remove ? "uninstall" : "install", "-g", "nomo-ai"];
}

/** The folder the package manager links global commands into, for the not-on-PATH line. */
function globalBinDir(/** @type {string} */ pm) {
  const r = pm === "bun"
    ? spawnSync("bun", ["pm", "bin", "-g"], { encoding: "utf8", timeout: 5000 })
    : spawnSync("npm", ["prefix", "-g"], { encoding: "utf8", timeout: 5000 });
  const out = (r.stdout || "").trim().split("\n").pop() || "";
  return out ? (pm === "bun" ? out : join(out, "bin")) : "its global bin folder";
}

/** One line from `rl`, or null at end of input. node:readline/promises leaves `question()` PENDING
 *  forever when stdin ends (Ctrl-D on an empty line, a closed pipe): nothing else keeps the event loop
 *  alive, so node quit with "unsettled top-level await" and exit 13 — after a successful install, with
 *  the "What's left" list never printed. So a close (or a stdin that already ended) settles it as null.
 *  @param {import("node:readline/promises").Interface} rl @param {string} q
 *  @returns {Promise<string | null>} */
function ask(rl, q) {
  if (process.stdin.readableEnded || process.stdin.destroyed) return Promise.resolve(null);
  return new Promise((resolve) => {
    const onClose = () => resolve(null);
    rl.once("close", onClose);
    rl.question(q).then(
      (a) => { rl.off("close", onClose); resolve(a); },
      () => resolve(null), // an abort is the same "no answer"
    );
  });
}

/** Install the short command (or, under -n, show the command). Returns whether `nomo` is now usable
 *  and ours — which decides the form the "What's left" list prints. Never fails the run, never asks.
 *  @param {boolean} noGlobal --no-global: install nothing, say nothing, just report what is there. */
function installShortCommand(noGlobal) {
  const state = shortCommandState();
  if (noGlobal) return state === "ours" || state === "old";
  const usable = "type nomo pair, nomo status or nomo reset from any folder.";
  if (state === "ours") {
    say(dim(`The short command is already installed: ${usable}`));
    say();
    return true;
  }
  if (state === "foreign") {
    say(dim(`Another program called \`nomo\` is already on your PATH — keep using \`${RUNNER}\`.`));
    say();
    return false;
  }
  const [pm, ...rest] = globalInstallCmd();
  // The package manager's own output is noise for an optional extra; the command line above it and
  // the one-line result below are what the user needs.
  const fail = run(pm, rest, { stdio: "ignore" });
  if (DRY) {
    say();
    return false;
  }
  const ok = !fail && shortCommandState() !== "missing";
  if (fail) say(`Could not install the short nomo command — ${RUNNER} pair works the same.`);
  else if (ok) say(`Installed the short command: ${usable}`);
  else say(`Installed, but ${globalBinDir(pm)} is not on your PATH — add it, or keep using \`${RUNNER}\`.`);
  say();
  return ok;
}

// ── pairing offer + what's left ──────────────────────────────────────────────────────────────────
//
// Pairing is still a deliberate act: it happens only on a typed (or Entered) yes to one question, and
// only when there is a human at a terminal to answer it. Pairing BEFORE the restart is fine for every
// agent and REQUIRED for OpenCode: Claude Code, Codex, Cursor, Antigravity and Devin run each hook as
// a fresh process that reads config.json every time, but OpenCode's resident plugin reads it once at
// server start and no-ops for that whole server if it was unpaired then. So the question comes before
// the restart steps, and when pairing is left for later the pair step leads the list.

/** Is this computer already paired? A DELIBERATE TWIN of parse_config in engine/src/base/config.rs (this file
 *  ships alone): a completed config.json carries url, pairingId, pcSecret and e2eKeyB64. A pending one
 *  (QR shown, never scanned) has no e2eKeyB64 and reads as not paired — re-pairing replaces it. */
function isPaired() {
  try {
    const c = JSON.parse(readFileSync(join(ccDir(), "config.json"), "utf8"));
    return ["url", "pairingId", "pcSecret", "e2eKeyB64"].every((k) => typeof c?.[k] === "string");
  } catch {
    return false;
  }
}

/** `CI` set to anything but empty/0/false — the convention every CI provider follows. */
const inCI = () => !!process.env.CI && !/^(0|false)$/i.test(process.env.CI);

/** Ask `Pair your phone now? [Y/n]` — or don't, and say nothing. Never asked under --yes, --dry-run,
 *  CI, or without a terminal on both ends; nor when no installed copy can run the pair entry (the
 *  native Devin plugin), since a yes would only print "not installed". Enter is yes; Ctrl-D is no.
 *  @param {boolean} yes */
async function offerPair(yes) {
  if (yes || DRY || inCI() || !interactive() || !installedEntry("pair")) return false;
  const rl = createInterface({ input: process.stdin, output: process.stdout, terminal: false });
  try {
    const answer = await ask(rl, `${bold("Pair your phone now?")} [Y/n] `);
    say();
    return answer !== null && /^(y|yes)?$/i.test(answer.trim());
  } finally {
    rl.close();
  }
}

/** Ask once whether to turn on Cursor phone approvals (NOM-289), so the opt-in is found without reading
 *  the docs. Asked right before the Cursor leg, and only on a FIRST Cursor install (no Nomo entry in
 *  hooks.json yet): an update keeps what the user chose before. Never asked when --approvals already
 *  answered it, nor under --yes, --dry-run, CI, or without a terminal on both ends (approvals stay off).
 *  Enter, Ctrl-D or anything but y/yes is no. A yes sets APPROVALS = "on", so the leg runs
 *  cursor-install.mjs once with `--approvals on` (that script never asks) and What's left names Run
 *  Everything, exactly as if the flag had been typed. @param {boolean} yes */
async function offerApprovals(yes) {
  if (APPROVALS || yes || DRY || inCI() || !interactive() || STATUS.get("cursor")?.installed) return;
  const rl = createInterface({ input: process.stdin, output: process.stdout, terminal: false });
  /** @type {string | null} */
  let answer;
  try {
    say(bold("Send Cursor's shell commands to your phone for Allow / Deny?"));
    say(`It needs Cursor's "Run Everything" mode. Details: https://docs.nomo.gg/sessions/cursor#phone-approvals`);
    answer = await ask(rl, `${bold("Turn on?")} [y/N] `);
  } finally {
    rl.close();
  }
  if (answer !== null && /^y(es)?$/i.test(answer.trim())) APPROVALS = "on";
  else say(`Phone approvals stay off. To turn them on later: ${CMD} --cursor --approvals on`);
  say();
}

/** Exactly what `nomo pair` runs (runCommand: the installed pair entry, start then wait). Ctrl-C while
 *  it waits stops the pairing, not the installer — the restart steps still need printing. spawnSync
 *  blocks the loop, so the no-op listener only has to exist to stop node's default SIGINT exit. */
function runPair() {
  const keep = () => {};
  process.on("SIGINT", keep);
  try {
    runCommand("pair", []);
  } finally {
    process.off("SIGINT", keep);
  }
  say();
}

/** One numbered list of what is left, naming the agents just installed. The pair step leads it when
 *  this computer is still unpaired (see above for why it goes before the restarts).
 *  @param {typeof AGENTS} done @param {string} cli @param {boolean} wasPaired */
function summary(done, cli, wasPaired) {
  const steps = done.flatMap((a) => a.next());
  if (!isPaired()) {
    // The pair entry can be missing only for the native Devin plugin; its own skill pairs instead.
    const how = installedEntry("pair") ? `run \`${cli} pair\` from any folder` : `type ${done[0].pair}`;
    steps.unshift(`Pair your phone: ${how}, then scan the QR code with the Nomo app. One pairing covers every agent.`);
  } else if (wasPaired) {
    say(dim("This computer is already paired with your phone."));
  }
  if (steps.length > 0) {
    say(bold("What's left:"));
    steps.forEach((s, i) => say(`  ${i + 1}. ${s}`));
  } else {
    say(bold("All set — nothing left to do."));
  }
  say();
  say(dim("Docs: https://docs.nomo.gg"));
}

// ── main ─────────────────────────────────────────────────────────────────────────────────────────
//
// Wrapped in a function purely so every exit is `process.exitCode` + `return`, never `process.exit()`.
// console.log to a PIPE is asynchronous in node and process.exit() does not wait for it — the failure
// report below is the longest thing this script prints and the last thing before a non-zero exit,
// i.e. exactly the output a `bunx nomo-ai | tee install.log` would lose.

async function main() {
  let argv = process.argv.slice(2);
  // A first word that is not a flag is a command. An unknown one fails here — never an install.
  if (argv[0] !== undefined && !argv[0].startsWith("-")) {
    const [name, ...rest] = argv;
    if (name === "uninstall") argv = ["--uninstall", ...rest];
    else if (Object.hasOwn(COMMANDS, name)) return runCommand(name, rest);
    else {
      err(`nomo-ai: unknown command: ${name}\n`);
      err(USAGE);
      return 2;
    }
  }
  const args = parseArgs(argv);
  if (args.needsValue !== undefined) {
    err(`nomo-ai: ${args.needsValue} needs a branch or tag name\n`);
    err(USAGE);
    return 2;
  }
  if (args.bad !== undefined) {
    err(`nomo-ai: unknown argument: ${args.bad}\n`);
    err(USAGE);
    return 2;
  }
  if (args.badApprovals) {
    err(`nomo-ai: --approvals takes on or off, e.g. ${CMD} --cursor --approvals on`);
    return 2;
  }
  if (args.help) {
    say(USAGE);
    return 0;
  }
  if (args.showVersion) {
    say(VERSION);
    return 0;
  }
  // Every return above is a parse without agents; from here on the agent set is always there.
  const picked = /** @type {Set<string>} */ (args.picked);

  // --approvals is cursor-install.mjs's switch, so it goes only where that script runs: an install of
  // Cursor alone. Refused before anything is printed, pulled or written.
  if (APPROVALS && args.uninstall) {
    err("nomo-ai: --approvals cannot be combined with uninstall. `uninstall --cursor` already removes the approvals entry;" +
      ` to keep Nomo and only turn approvals off: ${CMD} --cursor --approvals off`);
    return 2;
  }
  if (APPROVALS && (picked.size !== 1 || !picked.has("cursor"))) {
    err(`nomo-ai: --approvals is for Cursor only. Use it with --cursor and no other agent: ${CMD} --cursor --approvals ${APPROVALS}`);
    return 2;
  }

  // Windows (NOM-305): no engine is built for it, so an install would leave every hook silent. Refused
  // before anything is pulled or written. Uninstall still runs: it only removes what Nomo wrote.
  if (WINDOWS && !args.uninstall) {
    err(WINDOWS);
    return 1;
  }

  banner();

  if (args.uninstall) return uninstall(picked);

  const floor = hookRuntimeFloor();
  if (floor) {
    say(`${bold("Warning:")} ${floor.what}.`);
    say(`  Nomo still installs and runs; ${floor.fix}`);
    say();
  }

  const explicit = picked.size > 0;
  const found = AGENTS.filter((a) => a.detect()).map((a) => a.id);
  // The prompt opens with every DETECTED agent ticked, so the common case is one Enter — the same
  // set --yes installs without asking. Undetected agents stay unticked. Agent flags are a caller who
  // already said what they want, so they replace the detected set.
  const selected = explicit ? picked : new Set(found);

  if (!explicit && found.length === 0) {
    err("\nnomo-ai: found no Claude Code, Codex, OpenCode, Cursor, Antigravity or Devin install on this machine.");
    err("  Looked for `claude`, `codex`, `opencode`, `cursor-agent`, `agy` on PATH and ~/.claude, ~/.codex, ~/.config/opencode, ~/.cursor, ~/.gemini/config.");
    err("  Name one anyway with --claude / --codex / --opencode / --cursor / --antigravity / --devin, or --all.");
    return 1;
  }

  // --all is "everything", but an agent that cannot be installed without its host (see
  // skipUndetectedUnderAll) and is not on this machine is left out rather than failed — unless the
  // caller also named it.
  const skipped = args.all
    ? AGENTS.filter((a) => a.skipUndetectedUnderAll && !args.named.has(a.id) && !a.detect())
    : [];
  for (const a of skipped) selected.delete(a.id);

  preflight(selected, explicit);

  // An agent flag IS the non-interactive signal — asking for confirmation of a selection the caller
  // just spelled out is theatre. Otherwise: prompt unless told not to, and refuse to guess when there
  // is no terminal to ask (a CI run that silently installed three agents is the worse outcome).
  if (!explicit && !args.yes) {
    if (!interactive()) {
      err("\nnomo-ai: not a terminal, so there is nobody to ask.");
      err("  Pass --yes to install everything detected, or name agents: --claude --codex --opencode --cursor --antigravity --devin / --all.");
      return 2;
    }
    const answer = await choose(selected);
    // Ctrl-C is not "no changes made", it is an interrupted command, and a shell expects to hear
    // that in the status. 130 is the conventional 128 + SIGINT, which is what the shell itself
    // would have reported had raw mode not swallowed the signal.
    if (answer === "interrupt") {
      say();
      return 130;
    }
    if (answer !== "install") {
      say("\nnomo-ai: nothing selected — no changes made.");
      return 0;
    }
  } else {
    render(selected);
  }

  for (const a of skipped) {
    say(`${a.label} was not found on this machine — skipped. Name it with --${a.id} to install it anyway.\n`);
  }

  if (REF) refCaveat(selected);

  if (DRY) say(dim("dry run — nothing will be written\n"));

  /** @type {Array<{ agent: (typeof AGENTS)[number], error: string, hint: string }>} */
  const failures = [];
  for (const agent of AGENTS.filter((a) => selected.has(a.id))) {
    if (agent.id === "cursor") await offerApprovals(!!args.yes);
    say(bold(agent.label));
    const fail = agent.install();
    if (fail) {
      failures.push({ agent, ...fail });
      say(`  ${bold("FAILED")}`);
    } else {
      say(`  ${DRY ? "ok (dry run)" : "ok"}`);
    }
    say();
  }

  for (const f of failures) {
    err(`nomo-ai: ${f.agent.label} — FAILED`);
    err(`  ${f.error.split("\n").join("\n  ")}`);
    err(`  ${f.hint.split("\n").join("\n  ")}`);
    err("");
  }

  const done = AGENTS.filter((a) => selected.has(a.id) && !failures.some((f) => f.agent === a));
  // An install that worked but whose engine cannot run here would leave every hook silent: say so once,
  // for the checkout (Cursor, Devin, Antigravity, OpenCode) and the copy the commands run.
  if (done.length > 0 && !DRY) {
    const roots = new Set([join(CHECKOUT, "plugin"), installedEntry("pair")?.[0].replace(/\/scripts\/run\.sh$/, "")].filter(Boolean));
    for (const problem of new Set([...roots].map((r) => engineProblem(/** @type {string} */ (r))).filter(Boolean))) {
      say(`${bold("Warning:")} ${problem}`);
      say();
    }
  }
  // The short command: only once Nomo is actually here (a leg succeeded, or it already was).
  const nomoHere = done.length > 0 || AGENTS.some((a) => STATUS.get(a.id)?.installed);
  const short = nomoHere ? installShortCommand(!!args.noGlobal) : false;
  // Recorded for the plugin's own output (status, reset), which names `nomo …` or `bunx nomo-ai …` from
  // this file instead of probing PATH. The engine reads it in engine/src/commands/mod.rs.
  if (nomoHere && !DRY) {
    try {
      mkdirSync(ccDir(), { recursive: true });
      writeFileSync(join(ccDir(), "short-command"), short ? "1\n" : "0\n");
    } catch {}
  }
  const cli = short ? "nomo" : RUNNER;
  if (done.length > 0 && !DRY) {
    const wasPaired = isPaired();
    if (!wasPaired && (await offerPair(!!args.yes))) runPair();
    summary(done, cli, wasPaired);
  }

  return failures.length > 0 ? 1 : 0;
}

process.exitCode = await main();
