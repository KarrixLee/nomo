// AG: the 2.5.5 launch lines (plan 4.1, NOM-245): hook lines start the engine binary directly, with
// today's run.sh and shim clauses behind it. Run against a real plugin copy (bin/ and the forwarding dist
// files). Where a case removes run.sh, the line can only have reached the binary. Claude Code's hooks are
// exec form since NOM-333 (bin/nomo-hook + the entry), spawned here as Claude Code spawns them.
import { expect } from "bun:test";
import { mkdirSync, readFileSync, realpathSync, renameSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { claudeHookArgv, PLUGIN, PLUGIN_VERSION, rustBinary, type Sandbox, setupArgv, spec } from "../../harness";
import { shell, SHIM_REV } from "./launch-kit";

type Manifest = { hooks: Record<string, { hooks: { command: string }[] }[]> };
const line = (file: string, event: string) =>
  (JSON.parse(readFileSync(file, "utf8")) as Manifest).hooks[event]![0]!.hooks[0]!.command;
const CODEX = join(PLUGIN, "hooks", "codex-hooks.json");
const quiet = { NOMO_OUTBOX: "0" };
const claudePrompt = (id: string) => ({ session_id: id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });
const codexPrompt = (sb: Sandbox, id: string) => ({
  session_id: id, turn_id: "u1", hook_event_name: "UserPromptSubmit", prompt: "Fix the bug", cwd: "/tmp/p",
  transcript_path: sb.codexRollout(id, [{ type: "session_meta", payload: { id } }]),
});
/** A plugin copy moved to `dest` (absolute or `~/…`). */
function copyAt(sb: Sandbox, dest: string, version = PLUGIN_VERSION): string {
  const to = sb.path(dest);
  mkdirSync(dirname(to), { recursive: true });
  renameSync(sb.pluginCopy(version, `tmp-${Math.random().toString(36).slice(2)}`), to);
  return to;
}
/** Prove a line reached the binary: without run.sh only its engine clause can deliver. The binary is one
 *  run.sh has already seen answer --version (NOM-250), the state every root is in after its first hook. */
const onlyTheBinary = (sb: Sandbox, root: string) => {
  // The stamp is keyed on the root as the line spells it: as given, and as the installers write it (real).
  sb.proveEngine(root);
  sb.proveEngine(realpathSync(root));
  rmSync(join(root, "scripts", "run.sh"));
};

spec("BS-AG-800", "the new Claude and Codex lines deliver from a live root, and need no run.sh at all", { env: quiet, entries: ["cc-status", "codex-status"] }, async (sb) => {
  const claude = sb.pluginCopy(PLUGIN_VERSION, "claude");
  const codex = sb.pluginCopy(PLUGIN_VERSION, "codex");
  onlyTheBinary(sb, claude);
  onlyTheBinary(sb, codex);

  const a = await sb.exec(claudeHookArgv("UserPromptSubmit", claude), { env: { CLAUDE_PLUGIN_ROOT: claude }, stdin: claudePrompt("s1") });
  const b = await shell(sb, line(CODEX, "UserPromptSubmit"), { env: { PLUGIN_ROOT: codex }, stdin: codexPrompt(sb, "t1") });
  expect([a.exitCode, a.stdout, a.stderr, b.exitCode, b.stdout, b.stderr]).toEqual([0, "", "", 0, "", ""]);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["s1", "t1"]);
  expect(await sb.phone.open(sb.relay.events()[1]!.blob)).toMatchObject({ agent: "codex", status: "working" });
});

spec("BS-AG-801", "a Codex daemon holding the NEW line with a deleted root falls back to the installed shim, which starts the newest cached copy", { env: quiet, entries: ["codex-status"] }, async (sb) => {
  // The stamp names the copy that was deleted under the daemon; the new version sits in Codex's cache.
  sb.write("hook-shim.stamp", `${SHIM_REV} ${sb.root}/gone/nomo/2.5.4\n`);
  copyAt(sb, `~/.codex/plugins/cache/nomo/nomo/${PLUGIN_VERSION}`);
  const r = await shell(sb, line(CODEX, "UserPromptSubmit"), { env: { PLUGIN_ROOT: join(sb.root, "gone", "nomo", "2.5.4") }, stdin: codexPrompt(sb, "t1") });
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  const [start] = sb.relay.events();
  expect(start).toMatchObject({ sessionId: "t1" });
  expect(await sb.phone.open(start!.blob)).toMatchObject({ status: "working", agent: "codex" });
});

spec("BS-AG-802", "the native Devin plugin's new lines: the binary first, the old /bin/sh run.sh clause behind it; no root runs nothing", { env: { ...quiet, DEVIN_PROJECT_DIR: "/tmp/proj/api" }, entries: ["devin-status"] }, async (sb) => {
  const repo = join(sb.root, "devin-repo");
  const root = copyAt(sb, join(repo, "plugin"));
  const hooks = JSON.parse(readFileSync(join(PLUGIN, "..", "hooks.json"), "utf8")) as Record<string, { hooks: { command: string }[] }[]>;
  const status = hooks.UserPromptSubmit![0]!.hooks[0]!.command;
  const stdin = { hook_event_name: "UserPromptSubmit", session_id: "brawny-shirt", prompt_id: "p1", prompt: "fix the login bug" };

  // Both spellings of the root variable, through the clause this engine reaches.
  const first = await shell(sb, status, { env: { DEVIN_PLUGIN_ROOT: repo }, stdin });
  onlyTheBinary(sb, root);
  const second = await shell(sb, status, { env: { PLUGIN_ROOT: repo }, stdin: { ...stdin, session_id: "second-one", prompt_id: "p2" } });
  expect([first.exitCode, first.stdout, second.exitCode, second.stdout]).toEqual([0, "", 0, ""]);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["brawny-shirt", "second-one"]);
  expect(sb.file("sessions/brawny-shirt.json").json()).toMatchObject({ agent: "devin" });

  const none = await shell(sb, status, { stdin });
  expect([none.exitCode, none.stdout, none.stderr]).toEqual([0, "", ""]);
  expect(sb.relay.events()).toHaveLength(2);
});

spec("BS-AG-803", "the Cursor line the installer writes now reaches cursor-status through the engine, and the 2.5.4 line still does", { env: quiet, entries: ["cursor-status", "setup"] }, async (sb) => {
  const root = copyAt(sb, "~/.nomo/plugin");
  const prompt = (id: string) => ({ cursor_version: "2026.08.11", hook_event_name: "beforeSubmitPrompt", conversation_id: id, generation_id: "G1", prompt: "Fix the flaky retry test", workspace_roots: ["/tmp/x/api"] });
  // The 2.5.4 line, as an install that was never re-run still holds it.
  const old = await shell(sb, `'${root}/scripts/run.sh' '${root}/dist/cursor-status.mjs'`, { stdin: prompt("c-old") });
  expect([old.exitCode, old.stdout]).toEqual([0, ""]);

  // The real installer writes today's line into ~/.cursor/hooks.json, replacing nothing else.
  mkdirSync(sb.path("~/.cursor"), { recursive: true }); // Cursor has run once
  const install = await sb.exec(setupArgv(root, "cursor-install"));
  expect(install.exitCode).toBe(0);
  const written = (JSON.parse(readFileSync(sb.path("~/.cursor/hooks.json"), "utf8")) as { hooks: Record<string, { command: string }[]> }).hooks.beforeSubmitPrompt!;
  expect(written).toHaveLength(1);
  expect(written[0]!.command).toStartWith("if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin;");
  const real = realpathSync(root); // the installer names its own real path (/tmp is a link on macOS)
  expect(written[0]!.command).toEndWith(`'${real}/scripts/run.sh' '${real}/dist/cursor-status.mjs'`);
  onlyTheBinary(sb, root);
  const now = await shell(sb, written[0]!.command, { stdin: prompt("c-new") });
  expect([now.exitCode, now.stdout]).toEqual([0, ""]);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["c-old", "c-new"]);
  expect(await sb.phone.open(sb.relay.events()[1]!.blob)).toMatchObject({ agent: "cursor", title: "Fix the flaky retry test" });
});

spec("BS-AG-804", "Antigravity's status wrapper starts the engine (run.sh only without one) and still answers {} at once", { env: quiet, entries: ["antigravity-status"] }, async (sb) => {
  const root = sb.pluginCopy();
  onlyTheBinary(sb, root);
  const r = await sb.exec([join(root, "scripts", "antigravity-hook.sh"), "PreInvocation"], { stdin: { conversationId: "c0ffee00-0000-4000-8000-000000000001", workspacePaths: ["/w/proj"] } });
  expect([r.exitCode, r.stdout]).toEqual([0, "{}\n"]);
  const post = await sb.relay.waitFor("POST /v1/cc/event", { count: 1, timeoutMs: 10_000 });
  expect(post.json).toMatchObject({ sessionId: "c0ffee00-0000-4000-8000-000000000001" });
});

spec("BS-AG-805", "run.sh takes an entry name or the old dist path, with args and stdin passed through", { env: quiet, entries: ["cc-status", "cc-permission"] }, async (sb) => {
  const root = sb.pluginCopy();
  const runSh = join(root, "scripts", "run.sh");
  const byName = await sb.exec([runSh, "cc-status"], { stdin: claudePrompt("a") });
  const byPath = await sb.exec([runSh, join(root, "dist", "cc-status.mjs")], { stdin: claudePrompt("b") });
  expect([byName.exitCode, byName.stdout, byPath.exitCode, byPath.stdout]).toEqual([0, "", 0, ""]);
  const shape = (id: string) => Object.keys(sb.file(`sessions/${id}.json`).json());
  expect(shape("a")).toEqual(shape("b"));
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["a", "b"]);
  // Arguments after the entry, in both spellings: the approvals switch answers the same line.
  const byNameArg = await sb.exec([runSh, "cc-permission", "status"]);
  const byPathArg = await sb.exec([runSh, join(root, "dist", "cc-permission.mjs"), "status"]);
  expect(byNameArg.stdout).not.toBe("");
  expect([byPathArg.exitCode, byPathArg.stdout]).toEqual([byNameArg.exitCode, byNameArg.stdout]);
  expect(sb.relay.events()).toHaveLength(2);
});

spec("BS-AG-806", "the rollback recipe's step 1: `nomo-ai uninstall --cursor --devin` removes both line shapes (2.5.4's run.sh line and today's direct line) and nothing of the user's", async (sb) => {
  const root = copyAt(sb, "~/.nomo/plugin");
  const real = realpathSync(root);
  // The state a downgrade without the recipe leaves: today's line, then 2.5.4's line added beside it,
  // around the user's own hooks.
  mkdirSync(sb.path("~/.cursor"), { recursive: true });
  mkdirSync(sb.path("~/.config/devin"), { recursive: true });
  const cursorSeed = { version: 1, hooks: { beforeSubmitPrompt: [{ command: "./mine.sh" }], stop: [{ command: "herdr hook cursor stop" }] }, other: { keep: true } };
  const devinSeed = { theme_mode: "dark", hooks: { PreToolUse: [{ matcher: "^exec$", hooks: [{ type: "command", command: "./guard.sh" }] }], Stop: [{ hooks: [{ type: "command", command: "./x.sh" }] }] } };
  sb.write("~/.cursor/hooks.json", `${JSON.stringify(cursorSeed, null, 2)}\n`);
  sb.write("~/.config/devin/config.json", `${JSON.stringify(devinSeed, null, 2)}\n`);
  expect((await sb.exec(setupArgv(root, "cursor-install"))).exitCode).toBe(0);
  expect((await sb.exec(setupArgv(root, "devin-install"))).exitCode).toBe(0);
  const cursor = JSON.parse(readFileSync(sb.path("~/.cursor/hooks.json"), "utf8"));
  for (const ev of Object.keys(cursor.hooks)) {
    if (cursor.hooks[ev].some((h: { command: string }) => h.command.includes("cursor-status"))) cursor.hooks[ev].push({ command: `'${real}/scripts/run.sh' '${real}/dist/cursor-status.mjs'`, timeout: 10 });
  }
  sb.write("~/.cursor/hooks.json", `${JSON.stringify(cursor, null, 2)}\n`);
  const devin = JSON.parse(readFileSync(sb.path("~/.config/devin/config.json"), "utf8"));
  for (const entries of Object.values(devin.hooks) as { matcher?: string; hooks: { command: string }[] }[][]) {
    const ours = entries.find((e) => e.hooks.every((h) => /devin-(status|approve)/.test(h.command)));
    if (!ours) continue;
    const bundle = ours.hooks[0]!.command.includes("devin-approve") ? "devin-approve" : "devin-status";
    entries.push({ ...(ours.matcher ? { matcher: ours.matcher } : {}), hooks: [{ type: "command", command: `'${real}/scripts/run.sh' '${real}/dist/${bundle}.mjs'${bundle === "devin-approve" ? "; exit 0" : ""}`, timeout: bundle === "devin-approve" ? 86400 : 10 } as never] });
  }
  sb.write("~/.config/devin/config.json", `${JSON.stringify(devin, null, 2)}\n`);
  // Both shapes are there before the uninstall: a direct line and a 2.5.4 run.sh line in each file.
  const commands = (v: unknown): string[] => (typeof v !== "object" || v === null ? [] : Object.entries(v).flatMap(([k, x]) => (k === "command" && typeof x === "string" ? [x] : commands(x))));
  for (const f of ["~/.cursor/hooks.json", "~/.config/devin/config.json"]) {
    const cs = commands(JSON.parse(readFileSync(sb.path(f), "utf8")));
    expect([f, cs.some((c) => c.startsWith("if [ -d ")), cs.some((c) => c.startsWith(`'${real}/scripts/run.sh' `))]).toEqual([f, true, true]);
  }

  const r = await sb.exec([rustBinary(), "setup", "uninstall", "--cursor", "--devin"]); // `nomo-ai uninstall` since 2.5.8 (NOM-340)
  expect(r.exitCode).toBe(0);
  expect(JSON.parse(readFileSync(sb.path("~/.cursor/hooks.json"), "utf8"))).toEqual(cursorSeed);
  expect(JSON.parse(readFileSync(sb.path("~/.config/devin/config.json"), "utf8"))).toEqual(devinSeed);
});

spec("BS-AG-810", "NOM-333: one hooks.json on every platform: each Claude Code hook, spawned as Claude Code spawns it (exec form, no shell), reaches the engine; launched without its argument (Claude Code before 2.1.139) the sh launcher still reports status, and the Windows engine exits 0 in silence", { env: quiet, entries: ["cc-status"] }, async (sb) => {
  // macOS and Linux run the sh launcher bin/nomo-hook, which execs the engine run.sh has proven (run.sh is
  // removed, so only that clause can deliver). Windows completes the same command with .exe: the engine itself,
  // with the extension-less launcher lying beside it, never run.
  const root = sb.pluginCopy();
  onlyTheBinary(sb, root);
  const env = { CLAUDE_PLUGIN_ROOT: root };
  const start = await sb.exec(claudeHookArgv("UserPromptSubmit", root), { env, stdin: claudePrompt("s1") });
  const tool = await sb.exec(claudeHookArgv("PreToolUse", root), { env, stdin: { ...claudePrompt("s1"), hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" } } });
  expect([start.exitCode, start.stdout, start.stderr, tool.exitCode, tool.stdout, tool.stderr]).toEqual([0, "", "", 0, "", ""]);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["s1", "s1"]);
  expect(await sb.phone.open(sb.relay.events()[0]!.blob)).toMatchObject({ status: "working", title: "hi" });

  // A Claude Code before 2.1.139 drops `args` and runs the command alone. The sh launcher (macOS, Linux) falls
  // back to cc-status, which handles every event; on Windows the same name is the engine, which exits 0 with no entry.
  const bare = await sb.exec([claudeHookArgv("UserPromptSubmit", root)[0]!], { env, stdin: claudePrompt("s2") });
  expect([bare.exitCode, bare.stdout, bare.stderr]).toEqual([0, "", ""]);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(process.platform === "win32" ? ["s1", "s1"] : ["s1", "s1", "s2"]);
});
