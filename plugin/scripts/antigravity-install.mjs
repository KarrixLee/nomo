#!/usr/bin/env node
// antigravity-install.mjs — wire Nomo into Google Antigravity (desktop app/IDE AND the `agy` CLI).
//
//   node plugin/scripts/antigravity-install.mjs              install / refresh
//   node plugin/scripts/antigravity-install.mjs --uninstall  remove exactly what install wrote
//
// Antigravity reads ONE global hooks file, ~/.gemini/config/hooks.json, whose top level is a set of
// NAMED hook blocks. Nomo owns exactly one, "nomo": install rewrites it wholesale, uninstall deletes
// it, and every other block (and its formatting-independent data) is left as it was. Never
// ~/.gemini/antigravity-cli/ — that is runtime data and is not read for hooks.
//
// The status events (SessionStart, PreInvocation, PostInvocation, Stop, PostToolUse) run
// plugin/scripts/antigravity-hook.sh, which prints `{}` before doing anything — observe only.
// PreToolUse (phone approvals, NOM-96 v2) runs plugin/scripts/antigravity-approve.sh, ONLY for the
// tools in APPROVAL_MATCHER (shell + file writes/edits). PreToolUse is FAIL-CLOSED (`{}`, a crash or a
// timeout BLOCK the tool), so that wrapper always prints a valid decision — `{"decision":"allow"}`,
// Antigravity's own policy, whenever the phone has not answered — and its timeout is Claude Code's
// PermissionRequest one (86400 s), with every internal deadline strictly inside it.
//
// SHAPES (a wrong one invalidates the WHOLE file): non-tool events take a FLAT handler list; only the
// tool events take `[{ matcher, hooks: [...] }]`.
//
// Refuses — writing nothing — on a hooks.json that is not valid JSON, not an object, or a dangling
// symlink. Writes through a live symlink (dotfiles), via temp file + rename, so a crash never leaves
// half a file. Zero dependencies, plain node >= 18, runs straight out of a fresh clone.

import {
  chmodSync, cpSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { expandSkillTemplate } from "./antigravity-skill-command.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const HOOK = join(ROOT, "scripts", "antigravity-hook.sh");
const APPROVE = join(ROOT, "scripts", "antigravity-approve.sh");
const BUNDLE = join(ROOT, "dist", "antigravity-status.mjs");
const APPROVE_BUNDLE = join(ROOT, "dist", "antigravity-approve.mjs");
const BLOCK = "nomo";
/** Seconds. Our own work is hard-capped at 4 s; the slack covers run.sh's first-ever runtime probe. */
const TIMEOUT = 10;
const FLAT_EVENTS = ["SessionStart", "PreInvocation", "PostInvocation", "Stop"];
const TOOL_EVENTS = ["PostToolUse"];
/** Mirrors ANTIGRAVITY_APPROVAL_MATCHER / ANTIGRAVITY_APPROVAL_TIMEOUT_S in core/antigravity-approval.ts
 *  (pinned equal by antigravity-approval.test.ts) — this script runs from a clone with no build step. */
const APPROVAL_MATCHER = "^(run_command|write_file|write_to_file|edit_file|replace_file_content|multi_replace_file_content)$";
const APPROVAL_TIMEOUT = 86400;

const fail = (msg) => {
  console.error(`antigravity-install: ${msg}`);
  process.exit(1);
};

const args = process.argv.slice(2);
const UNINSTALL = args.includes("--uninstall");
const VERBOSE = args.includes("--verbose");
for (const a of args) {
  if (a === "-h" || a === "--help") {
    console.log("usage: antigravity-install.mjs [--uninstall] [--verbose]");
    process.exit(0);
  }
  if (a !== "--uninstall" && a !== "--verbose") fail(`unknown argument: ${a}`);
}
/** The technical lines, for --verbose. The default output is for people (see the end of this file). */
const detail = (line) => { if (VERBOSE) console.log(`antigravity-install: ${line}`); };

const CONFIG_DIR = join(homedir(), ".gemini", "config");
const HOOKS = join(CONFIG_DIR, "hooks.json");

// ── the "nomo" plugin: /nomo-pair, /nomo-status, /nomo-approvals, /nomo-usage, /nomo-reset, /nomo-unpair
//
// Antigravity's global plugin folder, read by the app, the IDE and the CLI. The plugin carries SKILLS
// only: plugin-packaged hooks are CLI-only, so the hooks stay in hooks.json (the desktop app needs
// them). COPIED, like Cursor's skills, with the checkout path written into each SKILL.md; a marker file
// says the folder is ours, so a same-named folder we did not write is never touched.
const PLUGIN_SRC = join(ROOT, "antigravity-plugin");
const PLUGIN_DEST = join(CONFIG_DIR, "plugins", "nomo");
const PLUGIN_MARK = ".installed-by-nomo";

function claimPlugin() {
  if (!existsSync(join(PLUGIN_SRC, "plugin.json"))) fail(`${PLUGIN_SRC} is missing — this does not look like a nomo plugin directory`);
  if (existsSync(PLUGIN_DEST) && !existsSync(join(PLUGIN_DEST, PLUGIN_MARK))) {
    fail(`${PLUGIN_DEST} already exists and was not installed by Nomo — move it aside and run this again`);
  }
}

/** Build the folder beside its final place, then swap it in, so a crash never leaves half a plugin. */
function writePlugin() {
  const tmp = `${PLUGIN_DEST}.${process.pid}.tmp`;
  rmSync(tmp, { recursive: true, force: true });
  try {
    mkdirSync(dirname(PLUGIN_DEST), { recursive: true });
    cpSync(PLUGIN_SRC, tmp, { recursive: true });
    for (const name of readdirSync(join(tmp, "skills"))) {
      const f = join(tmp, "skills", name, "SKILL.md");
      if (!existsSync(f)) continue;
      // The same template the approval hook rebuilds Nomo's own commands from (antigravity-skill-command.mjs).
      writeFileSync(f, expandSkillTemplate(readFileSync(f, "utf8"), ROOT));
    }
    writeFileSync(join(tmp, PLUGIN_MARK), "Installed by Nomo (antigravity-install.mjs). Remove with --uninstall.\n");
    // Swap: the old folder steps aside, the new one moves in, then the old one is deleted — at no
    // moment is there no plugin, and a failed move-in puts the old one back.
    const old = `${PLUGIN_DEST}.${process.pid}.old`;
    const hadOld = existsSync(PLUGIN_DEST);
    if (hadOld) renameSync(PLUGIN_DEST, old);
    try {
      renameSync(tmp, PLUGIN_DEST);
    } catch (e) {
      if (hadOld) renameSync(old, PLUGIN_DEST);
      throw e;
    }
    rmSync(old, { recursive: true, force: true });
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

function removePlugin() {
  if (!existsSync(join(PLUGIN_DEST, PLUGIN_MARK))) return false;
  rmSync(PLUGIN_DEST, { recursive: true, force: true });
  return true;
}

/** An imported copy of Nomo's CLAUDE CODE plugin ("nomo-cc") would run its Claude hooks inside
 *  Antigravity and report every session twice. Found, never touched: the user removes it. */
function findClaudePluginImports(home = homedir()) {
  const found = [];
  for (const dir of [join(home, ".gemini", "config", "plugins"), join(home, ".gemini", "antigravity-cli", "plugins"), join(home, ".gemini", "antigravity", "plugins")]) {
    let names = [];
    try { names = readdirSync(dir); } catch { continue; }
    for (const name of names) {
      const names_ = [name];
      for (const f of ["plugin.json", join(".claude-plugin", "plugin.json")]) {
        try { names_.push(JSON.parse(readFileSync(join(dir, name, f), "utf8")).name); } catch { /* not a plugin manifest */ }
      }
      if (names_.includes("nomo-cc")) found.push(join(dir, name));
    }
  }
  return found;
}

/** A command that answers `fallback` itself when the script is gone (the checkout moved or was deleted
 *  without --uninstall): a missing script would exit 127, and PreToolUse is FAIL-CLOSED — every routed
 *  tool would be blocked. `exec` keeps the script the hook's direct child. */
const guarded = (script, args, fallback) =>
  `[ -x '${script}' ] && exec '${script}'${args} || printf '%s\\n' '${fallback}'`;
const handler = (event) => ({ type: "command", command: guarded(HOOK, ` ${event}`, "{}"), timeout: TIMEOUT });
const block = () => ({
  enabled: true,
  ...Object.fromEntries(FLAT_EVENTS.map((e) => [e, [handler(e)]])),
  ...Object.fromEntries(TOOL_EVENTS.map((e) => [e, [{ matcher: "*", hooks: [handler(e)] }]])),
  PreToolUse: [{ matcher: APPROVAL_MATCHER, hooks: [{ type: "command", command: guarded(APPROVE, "", '{"decision":"allow"}'), timeout: APPROVAL_TIMEOUT }] }],
});

/** { doc, target, mode } — `doc` is `{}` when there is no file yet. */
function readHooks() {
  let link = null;
  try { link = lstatSync(HOOKS); } catch { /* no file */ }
  if (link === null) return { doc: {}, before: null, target: HOOKS, mode: undefined };
  if (link.isSymbolicLink() && !existsSync(HOOKS)) fail(`${HOOKS} is a symlink whose target does not exist — nothing was changed`);
  const target = realpathSync(HOOKS);
  const info = statSync(target);
  if (!info.isFile()) fail(`${HOOKS} is not a regular file — nothing was changed`);
  const before = readFileSync(target, "utf8");
  let doc;
  try {
    doc = before.trim() === "" ? {} : JSON.parse(before);
  } catch (e) {
    fail(`${HOOKS} is not valid JSON (${e.message}) — fix or move it, nothing was changed`);
  }
  if (typeof doc !== "object" || doc === null || Array.isArray(doc)) fail(`${HOOKS} is not a JSON object — nothing was changed`);
  return { doc, before, target, mode: info.mode & 0o7777 };
}

/** Apply `edit` to the parsed file; write only if the DATA changed. Returns whether it wrote. */
function update(edit) {
  const { doc, before, target, mode } = readHooks();
  edit(doc);
  if (before !== null && before.trim() !== "" && JSON.stringify(JSON.parse(before)) === JSON.stringify(doc)) return false;
  const tmp = `${target}.${process.pid}.tmp`;
  try {
    writeFileSync(tmp, `${JSON.stringify(doc, null, 2)}\n`, mode === undefined ? undefined : { mode });
    if (mode !== undefined) chmodSync(tmp, mode);
    renameSync(tmp, target);
  } finally {
    rmSync(tmp, { force: true });
  }
  return true;
}

const paired = () => {
  const dir = process.env.NOMO_CC_DIR || join(homedir(), ".config", "cc-status");
  try { return typeof JSON.parse(readFileSync(join(dir, "config.json"), "utf8")).e2eKeyB64 === "string"; } catch { return false; }
};

try {
  if (UNINSTALL) {
    const changed = existsSync(HOOKS) && update((doc) => { delete doc[BLOCK]; });
    const plugin = removePlugin();
    detail(`hooks -> ${changed ? `removed the "${BLOCK}" block from ${HOOKS}` : "no Nomo block found"}`);
    detail(`plugin -> ${plugin ? `removed ${PLUGIN_DEST}` : "none found"}`);
    console.log(changed || plugin
      ? "✅ Nomo is removed from Antigravity. Restart Antigravity to finish. Your phone stays connected for your other coding apps."
      : "Nomo wasn't set up in Antigravity, so there was nothing to remove.");
  } else {
    // The root is written inside single quotes in every hook command (and double quotes in the skills).
    if (/['"$\\`\r\n]/.test(ROOT)) fail(`the plugin path contains one of ' " $ \\ \` or a line break and cannot be written into a command: ${ROOT}`);
    for (const f of [BUNDLE, APPROVE_BUNDLE]) if (!existsSync(f)) fail(`${f} is missing — run 'bun build.ts' from the repo root first`);
    if (!existsSync(HOOK) || !existsSync(APPROVE)) fail(`${HOOK} is missing — this does not look like a nomo plugin directory`);
    if (!existsSync(CONFIG_DIR)) fail("Antigravity doesn't seem to be set up on this computer yet — open it once, then run this again.");
    claimPlugin(); // every refusal before the first write
    const changed = update((doc) => { doc[BLOCK] = block(); });
    writePlugin();
    detail(`hooks -> ${HOOKS}${changed ? "" : " (already up to date)"}`);
    detail(`         block "${BLOCK}": ${[...FLAT_EVENTS, ...TOOL_EVENTS].join(", ")}, PreToolUse (phone approvals: shell commands + file writes)`);
    detail(`plugin -> ${PLUGIN_DEST} (/nomo-pair /nomo-status /nomo-approvals /nomo-usage /nomo-reset /nomo-unpair)`);
    console.log(paired()
      ? "✅ Antigravity is connected to Nomo. Restart Antigravity, then type /nomo-status to check."
      : "✅ Antigravity is connected to Nomo. Restart Antigravity, then type /nomo-pair.");
  }
  for (const dir of findClaudePluginImports()) {
    detail(`found an imported Claude Code plugin: ${dir}`);
    console.log("⚠️ Antigravity also has the Claude Code version of Nomo (\"nomo-cc\") imported. It would show every session twice — please remove it by running: agy plugin uninstall nomo-cc");
    break;
  }
} catch (e) {
  fail(`could not finish — ${e?.message ?? e}`);
}
