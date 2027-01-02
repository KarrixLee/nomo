// AG: Host manifests (hook command lines). Engine-independent: these files are what Claude Code, Codex and
// Devin run; under the Rust engine only the entry they name changes (M11).
import { expect } from "bun:test";
import { chmodSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, REPO, spec } from "../../harness";
import { ran, shell, standinRoot } from "./launch-kit";

/** The command every Codex hook runs (plan 4.1, NOM-245): the engine binary under the live root
 *  (a fork-free platform pick) once run.sh has seen it answer --version (NOM-250), then the live root's run.sh with the old path spelling, then the
 *  version-stable shim, only while it is this user's own file (`-O`, NOM-266). Codex trusts a hook by a hash of the whole plugin, so a change re-asks once, like
 *  every update; the bytes are pinned so a change is always deliberate. */
const template = (rootVar: string, entry: string) =>
  `NOMOR="\${${rootVar}}"; NOMOS="$HOME/.config/cc-status/hook-shim.sh"; ` +
  `if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ` +
  `[ -n "$NOMOR" ] && [ -x "$NOMOR/bin/$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok$NOMOR/bin/$NOMOB" -nt "$NOMOR/bin/$NOMOB" ] && exec "$NOMOR/bin/$NOMOB" ${entry}; ` +
  `[ -n "$NOMOR" ] && [ -x "$NOMOR/scripts/run.sh" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/${entry}.mjs"; [ -x "$NOMOS" ] && [ -O "$NOMOS" ] && exec "$NOMOS" ${entry}; exit 0`;

/** Every Claude Code hook (NOM-333): exec form, the launcher bin/nomo-hook with the entry as its one argument.
 *  On macOS and Linux that file is engine/nomo-hook.sh (the same three clauses as the Codex line); Windows
 *  completes the name with .exe, the engine. One file for every platform, no shell on any. */
const CLAUDE_COMMAND = "${CLAUDE_PLUGIN_ROOT}/bin/nomo-hook";

type Row = [event: string, matcher: string | undefined, entry: string, timeout: number | undefined];
const table = (file: string): Row[] =>
  Object.entries(JSON.parse(readFileSync(file, "utf8")).hooks as Record<string, { matcher?: string; hooks: { type: string; command: string; args?: string[]; timeout?: number }[] }[]>)
    .map(([event, [block]]) => {
      const [h] = block!.hooks;
      return [event, block!.matcher, h!.args?.[0] ?? /dist\/([a-z-]+)\.mjs/.exec(h!.command)![1]!, h!.timeout] as Row;
    });

spec("BS-AG-31", "the Claude and Codex hook manifests: events, matchers, entries, timeouts and byte-stable commands", async () => {
  const claude = join(PLUGIN, "hooks", "hooks.json");
  expect(table(claude)).toEqual([
    ["SessionStart", undefined, "cc-status", undefined],
    ["UserPromptSubmit", undefined, "cc-status", undefined],
    ["PreToolUse", "*", "cc-status", undefined],
    ["PostToolUse", "*", "cc-status", undefined],
    ["Notification", undefined, "cc-status", undefined],
    ["PermissionRequest", undefined, "cc-permission", 86400],
    ["Stop", undefined, "cc-status", undefined],
    ["SessionEnd", undefined, "cc-status", undefined],
    ["StopFailure", undefined, "cc-status", undefined],
    ["PostToolUseFailure", "*", "cc-status", undefined],
    ["PreCompact", undefined, "cc-status", 10],
    ["PostCompact", undefined, "cc-status", undefined],
    ["Elicitation", undefined, "cc-status", 10],
    ["ElicitationResult", undefined, "cc-status", undefined],
  ]);
  // Its own file: an older Claude Code drops a whole file over one unknown event name.
  expect(table(join(PLUGIN, "hooks", "interrupt-hooks.json"))).toEqual([["Interrupt", undefined, "cc-status", undefined]]);
  const codex = join(PLUGIN, "hooks", "codex-hooks.json");
  expect(table(codex)).toEqual([
    ["SessionStart", undefined, "codex-status", 30],
    ["UserPromptSubmit", undefined, "codex-status", 30],
    ["PreToolUse", "*", "codex-status", 30],
    ["PostToolUse", "*", "codex-status", 30],
    ["PermissionRequest", undefined, "codex-permission", 3600],
    ["Stop", undefined, "codex-status", 30],
    ["SessionEnd", undefined, "codex-status", 3],
    ["PreCompact", undefined, "codex-status", 30],
    ["PostCompact", undefined, "codex-status", 30],
    ["Interrupt", undefined, "codex-status", 3],
  ]);
  for (const [event, blocks] of Object.entries(JSON.parse(readFileSync(claude, "utf8")).hooks as Record<string, { hooks: { type: string; command: string; args: string[]; timeout?: number }[] }[]>)) {
    expect(blocks).toHaveLength(1);
    expect(blocks[0]!.hooks).toHaveLength(1);
    const h = blocks[0]!.hooks[0]!;
    expect([event, h]).toEqual([event, { type: "command", command: CLAUDE_COMMAND, args: [h.args[0]!], ...(h.timeout ? { timeout: h.timeout } : {}) }]);
  }
  for (const [event, blocks] of Object.entries(JSON.parse(readFileSync(codex, "utf8")).hooks as Record<string, { hooks: { type: string; command: string }[] }[]>)) {
    expect(blocks).toHaveLength(1);
    expect(blocks[0]!.hooks).toHaveLength(1);
    const { type, command } = blocks[0]!.hooks[0]!;
    const entry = /dist\/([a-z-]+)\.mjs/.exec(command)![1]!;
    expect([event, type, command]).toEqual([event, "command", template("PLUGIN_ROOT", entry)]);
  }
});

spec("BS-AG-32", "the native Devin plugin's hooks: an approval's answer is stdout only and the host always sees exit 0; no root runs nothing", async (sb) => {
  const root = join(sb.root, "devin-plugin");
  standinRoot(sb, join(root, "plugin"), ["devin-status"], { shim: false });
  chmodSync(join(root, "plugin", "scripts", "run.sh"), 0o644); // tested with -f and run through /bin/sh: no exec bit needed
  sb.write(join(root, "plugin", "dist", "devin-approve.mjs"),
    `console.log(JSON.stringify({ decision: "allow", args: process.argv.slice(2) })); process.exit(3);\n`);
  const hooks = JSON.parse(readFileSync(join(REPO, "hooks.json"), "utf8")) as Record<string, { matcher?: string; hooks: { command: string; timeout: number }[] }[]>;
  expect(Object.entries(hooks).map(([e, [b]]) => [e, b!.matcher, /dist\/([a-z-]+)\.mjs/.exec(b!.hooks[0]!.command)![1], b!.hooks[0]!.timeout])).toEqual([
    ["UserPromptSubmit", undefined, "devin-status", 10],
    ["PreToolUse", "^ask_user_question$", "devin-approve", 86400],
    ["PostToolUse", undefined, "devin-status", 10],
    ["Stop", undefined, "devin-status", 10],
    ["SessionEnd", undefined, "devin-status", 10],
    ["PermissionRequest", undefined, "devin-approve", 86400],
  ]);
  const permission = hooks.PermissionRequest![0]!.hooks[0]!.command;

  for (const env of [{ DEVIN_PLUGIN_ROOT: root }, { PLUGIN_ROOT: root }]) {
    const r = await shell(sb, permission, { env, stdin: '{"tool_name":"exec"}' });
    expect([Object.keys(env)[0], r.exitCode, r.stdout]).toEqual([Object.keys(env)[0], 0, `${JSON.stringify({ decision: "allow", args: ["--via=devin-plugin"] })}\n`]);
  }
  const status = await shell(sb, hooks.Stop![0]!.hooks[0]!.command, { env: { DEVIN_PLUGIN_ROOT: root }, stdin: "{}" });
  expect(status.exitCode).toBe(0);
  expect(ran(sb).map((r) => r.args)).toEqual([["--via=devin-plugin"]]);

  for (const command of [permission, hooks.Stop![0]!.hooks[0]!.command]) {
    const none = await shell(sb, command, { stdin: "{}" });
    expect([none.exitCode, none.stdout, none.stderr]).toEqual([0, "", ""]);
  }
  expect(ran(sb)).toHaveLength(1);
});
