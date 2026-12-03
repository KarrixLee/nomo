// NEW (NOM-289): Cursor phone approvals, the opt-in "phone is the gate" mode. `cursor-install.mjs --approvals on`
// appends ONE `beforeShellExecution` entry (`cursor-approve`, timeout 86400, failClosed). A phone Allow prints
// `{"permission":"allow"}` (Cursor ignores it: the command runs only in Run Everything), a Deny blocks with a
// message, and EVERY path without a phone answer prints `{"permission":"ask"}`, Cursor's own prompt.
import { expect } from "bun:test";
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, type Sandbox, spec } from "../../harness";
import { INSTALLER, installer, NODE, plain } from "../ag/cli-kit";
import { shell } from "../ag/launch-kit";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000289";
const S0 = { env: { NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" } };
const ASK = '{"permission":"ask"}\n';
const ALLOW = '{"permission":"allow"}\n';
const shellEvent = (command: string, extra: Record<string, unknown> = {}) => ({
  conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", hook_event_name: "beforeShellExecution",
  cursor_version: "3.33.7", workspace_roots: ["/tmp/x/api"], transcript_path: null, command, cwd: "/tmp/x/api",
  sandbox: false, tool_use_id: "tu1", user_email: "someone@example.com", ...extra,
});
const cursorRow = (sb: Sandbox) => sb.record(C, { agent: "cursor", pid: 1, op: "update", prio: 0, lastEvent: "working", ts: Date.now() - 60_000, title: "Fix the flaky retry test" });

/** A temp plugin root with the installer, the skills, stub bundles and run.sh (the installer needs no engine). */
function installerRoot(sb: Sandbox, name = "plugin"): string {
  const root = join(sb.root, name);
  mkdirSync(join(root, "scripts"), { recursive: true });
  mkdirSync(join(root, "dist"), { recursive: true });
  copyFileSync(join(PLUGIN, "scripts", "cursor-install.mjs"), join(root, "scripts", "cursor-install.mjs"));
  cpSync(join(PLUGIN, "cursor-skills"), join(root, "cursor-skills"), { recursive: true });
  writeFileSync(join(root, "dist", "cursor-status.mjs"), "// stub bundle\n");
  writeFileSync(join(root, "scripts", "run.sh"), '#!/bin/sh\necho "$@"\n', { mode: 0o755 });
  return realpathSync(root);
}
const node = (sb: Sandbox) => (existsSync(join(sb.binDir, "node")) ? join(sb.binDir, "node") : join(sb.binDir, "bun"));
const install = (sb: Sandbox, root: string, args: string[] = []) =>
  sb.exec([node(sb), join(root, "scripts", "cursor-install.mjs"), ...args], { env: { CURSOR_CONFIG_DIR: sb.path("~/.cursor") } });
const line = (root: string, entry: string) =>
  `if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; [ -x '${root}/bin/'"$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok"'${root}/bin/'"$NOMOB" -nt '${root}/bin/'"$NOMOB" ] && exec '${root}/bin/'"$NOMOB" ${entry}; '${root}/scripts/run.sh' '${root}/dist/${entry}.mjs'`;
type Hooks = { version?: number; hooks: Record<string, Record<string, unknown>[]>; [k: string]: unknown };
const hooksJson = (sb: Sandbox) => sb.file("~/.cursor/hooks.json").json<Hooks>();

spec("BS-NEW-2891", "off by default: a plain install writes no beforeShellExecution entry, and Cursor's shell event reaches no hold", S0, async (sb) => {
  const root = installerRoot(sb);
  mkdirSync(sb.path("~/.cursor"));
  expect((await install(sb, root)).exitCode).toBe(0);
  const doc = hooksJson(sb);
  expect(doc.hooks.beforeShellExecution).toBeUndefined();
  expect(JSON.stringify(doc)).not.toContain("cursor-approve");

  // The status hook (the only Nomo entry Cursor runs while off) ignores the shell event: no card, no row.
  cursorRow(sb);
  const r = await sb.run("cursor-status", { stdin: shellEvent("rm -rf build") });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-NEW-2892", "on, a phone Allow prints {\"permission\":\"allow\"} after a Cursor card for the shell command; the row settles back to working", S0, async (sb) => {
  cursorRow(sb);
  const hold = sb.start("cursor-approve", { stdin: shellEvent("rm -rf build\necho done") });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor("GET /v1/cc/decision/:id"); // it is holding
  sb.relay.answer(post.json.requestId, await sb.phone.answer({ requestId: post.json.requestId, decision: "allow" }));
  const r = await hold.done;

  expect([r.exitCode, r.stdout]).toEqual([0, ALLOW]);
  expect(post.json).toMatchObject({ sessionId: C, op: "update", prio: 1 });
  const card = await sb.phone.open(post.json.blob);
  expect(card).toMatchObject({
    agent: "cursor", status: "decisionPending", title: "Fix the flaky retry test",
    permissionToolName: "shell", permissionSummary: "rm -rf build", permissionDetail: "rm -rf build\necho done",
  });
  expect(card.permissionGrant).toBeUndefined(); // no Always allow: a hook answers one command
  expect(JSON.stringify(card)).not.toContain("someone@example.com");
  // No Cursor hook flips the row after an answer: the hold's settle claims it (updatePending owed to the relay).
  expect(sb.file(`sessions/${C}.json`).json()).toMatchObject({ agent: "cursor", lastEvent: "working", prio: 0, updatePending: true });
});

spec("BS-NEW-2893", "on, a phone Deny blocks with a message for the user and the phone's note (or a default) for the agent", S0, async (sb) => {
  cursorRow(sb);
  const cases: [Record<string, unknown>, string][] = [
    [{ decision: "deny", message: "use bun, not npm" }, '{"permission":"deny","user_message":"Denied from your phone (Nomo).","agent_message":"use bun, not npm"}\n'],
    [{ decision: "deny" }, '{"permission":"deny","user_message":"Denied from your phone (Nomo).","agent_message":"The user denied this command from their phone. Do not run it again; ask in chat if you need it."}\n'],
  ];
  let n = 0;
  for (const [answer, out] of cases) {
    const hold = sb.start("cursor-approve", { stdin: shellEvent("npm install") });
    await sb.phone.answerNextDecision(answer as { decision: string }, { count: ++n });
    const r = await hold.done;
    expect([answer, r.exitCode, r.stdout]).toEqual([answer, 0, out]);
  }
});

spec("BS-NEW-2894", "on, no phone answer is Cursor's own prompt: no hold, an expired card, the relay down, the hold's deadline and the entry's cap all print ask", S0, async (sb) => {
  cursorRow(sb);
  const once = async (what: string, env: Record<string, string> = {}) => {
    const r = await sb.run("cursor-approve", { stdin: shellEvent("rm -rf build"), env });
    expect([what, r.exitCode, r.stdout]).toEqual([what, 0, ASK]);
    return r;
  };
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false } });
  await once("hold:false");
  sb.relay.on("POST /v1/cc/decision", () => undefined); // held
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  await once("expired");
  sb.relay.on("GET /v1/cc/decision/:id", () => undefined); // pending, never answered
  const envs: Record<string, string>[] = [{ NOMO_APPROVE_HOLD_DEADLINE_MS: "1500" }, { NOMO_APPROVE_ENTRY_CAP_MS: "1500" }];
  for (const env of envs) {
    const polls = sb.relay.find("GET /v1/cc/decision/:id").length;
    const r = await once(Object.keys(env)[0]!, env);
    expect(r.ms).toBeGreaterThanOrEqual(1500);
    expect(r.ms).toBeLessThan(8000);
    expect(sb.relay.find("GET /v1/cc/decision/:id").length).toBeGreaterThan(polls); // it was holding
  }
  await sb.relay.stop();
  await once("relay down");
});

spec("BS-NEW-2895", "paused approvals, no pairing, a state folder that fails its guard, or a payload it cannot read: ask at once, nothing sent", S0, async (sb) => {
  cursorRow(sb);
  const ask = async (what: string, opts: { stdin?: unknown; env?: Record<string, string> } = {}) => {
    const r = await sb.run("cursor-approve", { stdin: opts.stdin ?? shellEvent("rm -rf build"), env: opts.env });
    expect([what, r.exitCode, r.stdout]).toEqual([what, 0, ASK]);
    expect([what, sb.relay.requests]).toEqual([what, []]);
  };
  sb.write("no-hold", "");
  await ask("paused (/nomo-approvals off)");
  rmSync(sb.path("no-hold"));
  await ask("not JSON", { stdin: "not json" });
  await ask("no command", { stdin: shellEvent("") });
  await ask("no safe session id", { stdin: shellEvent("ls", { conversation_id: "../../x" }) });
  await ask("state folder owned by another user", { env: { NOMO_TEST_UID: String(process.getuid!() + 1) } });
  rmSync(sb.path("config.json"));
  await ask("unpaired");
});

spec("BS-NEW-2896", "Grok Build fires the same entry on every PreToolUse with its own payload: not ours to gate, {\"decision\":\"allow\"} at once", S0, async (sb) => {
  // Grok reads ~/.cursor/hooks.json and maps beforeShellExecution to its generic PreToolUse (docs 10-hooks.md).
  for (const stdin of [
    { hookEventName: "pre_tool_use", sessionId: "grok-1", cwd: "/tmp/x", workspaceRoot: "/tmp/x", permissionMode: "default", toolName: "run_terminal_command", toolInput: { command: "rm -rf build" } },
    { hookEventName: "pre_tool_use", sessionId: "grok-1", toolName: "read_file", toolInput: { path: "a.txt" } },
  ]) {
    const r = await sb.run("cursor-approve", { stdin });
    expect([r.exitCode, r.stdout]).toEqual([0, '{"decision":"allow"}\n']);
    expect(r.ms).toBeLessThan(3000);
  }
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-NEW-2897", "--approvals on appends one failClosed entry beside foreign hooks; an update keeps it; --approvals off removes only ours; uninstall removes it too", S0, async (sb) => {
  const root = installerRoot(sb);
  const dir = sb.path("~/.cursor");
  mkdirSync(dir);
  const seed = {
    version: 1,
    hooks: { sessionStart: [{ command: "herdr-agent-state.sh", timeout: 5 }], beforeShellExecution: [{ command: "./guard.sh", matcher: "rm" }] },
    other: { keep: true },
  };
  sb.write("~/.cursor/hooks.json", `${JSON.stringify(seed, null, 2)}\n`);
  const ours = { command: line(root, "cursor-approve"), timeout: 86400, failClosed: true };

  const on = await install(sb, root, ["--approvals", "on"]);
  expect([on.exitCode, on.stderr]).toEqual([0, ""]);
  expect(on.stdout).toContain([
    "cursor-install: approvals -> on: each shell command waits for Allow or Deny on your phone.",
    "cursor-install:             Set Cursor to Run Everything, or Cursor asks again after your phone's Allow.",
    "cursor-install:             No answer from your phone: Cursor asks on this computer instead.",
  ].join("\n"));
  let doc = hooksJson(sb);
  expect(doc.hooks.beforeShellExecution).toEqual([seed.hooks.beforeShellExecution[0], ours]);
  expect(doc.hooks.sessionStart![0]).toEqual(seed.hooks.sessionStart[0]);
  expect(doc.other).toEqual({ keep: true });
  // status reads the switch, and states the requirement.
  const status = async () => (await sb.run("status-cmd", { args: ["cursor"], env: { CURSOR_CONFIG_DIR: dir } })).stdout;
  expect(await status()).toContain("phone approvals on — shell commands wait for your phone; needs Cursor's Run Everything mode");

  // An update (a plain re-install), and `on` again: still exactly one, nothing doubled.
  expect((await install(sb, root)).exitCode).toBe(0);
  expect((await install(sb, root, ["--approvals", "on"])).stdout).toContain("(already up to date)");
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([seed.hooks.beforeShellExecution[0], ours]);
  // A moved checkout's update replaces the old root's entry instead of adding a second.
  const moved = installerRoot(sb, "moved");
  expect((await install(sb, moved)).exitCode).toBe(0);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([seed.hooks.beforeShellExecution[0], { ...ours, command: line(moved, "cursor-approve") }]);

  // Off removes only ours; the user's guard (and its event) stay.
  const off = await install(sb, moved, ["--approvals", "off"]);
  expect([off.exitCode, off.stderr]).toEqual([0, ""]);
  expect(off.stdout.split("\n")[0]).toBe(`cursor-install: approvals -> off (removed from ${dir}/hooks.json)`);
  doc = hooksJson(sb);
  expect(doc.hooks.beforeShellExecution).toEqual([seed.hooks.beforeShellExecution[0]]);
  expect(await status()).toContain("read-only — sessions show on your phone; approvals stay in Cursor");
  expect((await install(sb, moved, ["--approvals", "off"])).stdout.split("\n")[0]).toBe("cursor-install: approvals -> off (already off)");
  // An update while off never turns it on.
  expect((await install(sb, moved)).exitCode).toBe(0);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([seed.hooks.beforeShellExecution[0]]);

  // With ours alone on the event, off drops the event key; uninstall removes an "on" entry with the rest.
  sb.write("~/.cursor/hooks.json", `${JSON.stringify({ version: 1, hooks: {} })}\n`);
  expect((await install(sb, moved, ["--approvals", "on"])).exitCode).toBe(0);
  expect((await install(sb, moved, ["--approvals", "off"])).exitCode).toBe(0);
  expect(hooksJson(sb).hooks.beforeShellExecution).toBeUndefined();
  sb.write("~/.cursor/hooks.json", `${JSON.stringify(seed, null, 2)}\n`);
  expect((await install(sb, moved, ["--approvals", "on"])).exitCode).toBe(0);
  expect((await install(sb, moved, ["--uninstall"])).exitCode).toBe(0);
  expect(hooksJson(sb)).toEqual(seed);

  // A user's copy (a key we never write) is theirs: never removed, never counted as ours.
  const theirs = { ...ours, command: line(moved, "cursor-approve"), matcher: "git" };
  sb.write("~/.cursor/hooks.json", `${JSON.stringify({ version: 1, hooks: { beforeShellExecution: [theirs] } })}\n`);
  expect((await install(sb, moved)).exitCode).toBe(0); // wired, so `off` below is the hooks-only edit
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([theirs]);
  expect((await install(sb, moved, ["--approvals", "off"])).stdout.split("\n")[0]).toBe("cursor-install: approvals -> off (already off)");
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([theirs]);

  for (const bad of [["--approvals"], ["--approvals", "maybe"], ["--approvals", "on", "--uninstall"]]) {
    const r = await install(sb, moved, bad);
    expect([bad, r.exitCode, r.stderr]).toEqual([bad, 1, expect.stringMatching(/^cursor-install: --approvals/)]);
  }
});

spec("BS-NEW-2898", "the installed approval line reaches cursor-approve through the engine (and through run.sh before the engine is proven)", { ...S0, entries: ["cursor-approve"] }, async (sb) => {
  const to = sb.path("~/.nomo/plugin");
  mkdirSync(dirname(to), { recursive: true });
  renameSync(sb.pluginCopy(PLUGIN_VERSION, "tmp-nomo"), to);
  mkdirSync(sb.path("~/.cursor"), { recursive: true });
  expect((await sb.exec(["node", join(to, "scripts", "cursor-install.mjs"), "--approvals", "on"])).exitCode).toBe(0);
  const entry = (JSON.parse(readFileSync(sb.path("~/.cursor/hooks.json"), "utf8")) as Hooks).hooks.beforeShellExecution![0]!;
  const real = realpathSync(to);
  expect(entry).toEqual({ command: line(real, "cursor-approve"), timeout: 86400, failClosed: true });

  sb.write("no-hold", ""); // answers at once, without a phone
  const viaRunSh = await shell(sb, entry.command as string, { stdin: shellEvent("ls") });
  expect([viaRunSh.exitCode, viaRunSh.stdout]).toEqual([0, ASK]);
  sb.proveEngine(real);
  rmSync(join(to, "scripts", "run.sh")); // only the engine clause can answer now
  const direct = await shell(sb, entry.command as string, { stdin: shellEvent("ls") });
  expect([direct.exitCode, direct.stdout]).toEqual([0, ASK]);
});

spec("BS-NEW-2899", "Cursor's /nomo-approvals skill pauses and resumes the shared switch the approval hook reads", { ...S0, entries: ["cc-permission", "cursor-approve"] }, async (sb) => {
  const root = sb.pluginCopy();
  mkdirSync(sb.path("~/.cursor"), { recursive: true });
  expect((await sb.exec(["node", join(root, "scripts", "cursor-install.mjs")])).exitCode).toBe(0);
  const skill = sb.file("~/.cursor/skills/nomo-approvals/SKILL.md").text;
  const [on, off, status] = skill.split("\n").filter((l) => l.startsWith("NOMOR="));
  expect([on, off, status].map((l) => l!.match(/cc-permission\.mjs" (\w+);/)![1])).toEqual(["on", "off", "status"]);
  const run = (l: string) => sb.exec(["/bin/sh", "-c", l]);
  cursorRow(sb);

  expect((await run(off!)).exitCode).toBe(0);
  expect(sb.file("no-hold").exists).toBe(true);
  expect((await run(status!)).stdout).toContain("OFF");
  const paused = await sb.run("cursor-approve", { stdin: shellEvent("rm -rf build") });
  expect([paused.stdout, sb.relay.find("POST /v1/cc/decision")]).toEqual([ASK, []]);

  expect((await run(on!)).exitCode).toBe(0);
  expect(sb.file("no-hold").exists).toBe(false);
  const hold = sb.start("cursor-approve", { stdin: shellEvent("rm -rf build") });
  await sb.phone.answerNextDecision({ decision: "allow" });
  expect((await hold.done).stdout).toBe(ALLOW);
});

// ── the documented switch: `bunx nomo-ai --cursor --approvals on|off` (bin/nomo-ai.mjs forwards it) ──

/** The real cursor-install.mjs in a ~/.nomo checkout the installer will pull (git is faked as ours), a
 *  hooks.json holding a user's own shell guard, and the installer kit. */
function nomoAiCursor(sb: Sandbox) {
  const cli = installer(sb);
  mkdirSync(sb.path("~/.nomo"), { recursive: true });
  renameSync(installerRoot(sb, "nomo-src"), sb.path("~/.nomo/plugin"));
  sb.write("~/.nomo/.git/HEAD", "ref: refs/heads/main\n");
  sb.fakeBin("git", `case "$3" in remote) echo https://github.com/KarrixLee/nomo.git ;; symbolic-ref) echo main ;; esac`);
  const guard = { command: "./guard.sh", matcher: "rm" };
  sb.write("~/.cursor/hooks.json", `${JSON.stringify({ version: 1, hooks: { beforeShellExecution: [guard] } }, null, 2)}\n`);
  const ours = { command: line(realpathSync(sb.path("~/.nomo/plugin")), "cursor-approve"), timeout: 86400, failClosed: true };
  return { cli, guard, ours, run: (args: readonly string[]) => cli.run([...args, "-y", "--no-global"]) };
}

spec("BS-NEW-2900", "nomo-ai --cursor --approvals on forwards the switch: the failClosed entry is written beside the user's guard, and What's left names the restart and Run Everything", INSTALLER, async (sb) => {
  const { guard, ours, run } = nomoAiCursor(sb);
  const r = await run(["--cursor", "--approvals", "on"]);
  expect([r.exitCode, r.stderr]).toEqual([0, ""]);
  expect(r.stdout).toContain(`$ ${realpathSync(NODE)} ${sb.home}/.nomo/plugin/scripts/cursor-install.mjs --approvals on\n`);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard, ours]);
  expect(r.stdout).toContain("Restart Cursor (and any open cursor-agent) so it re-reads hooks.json.");
  expect(r.stdout).toContain("Phone approvals are on. They need Cursor's Run Everything mode: turn it on in Cursor's settings, or Cursor asks again on this computer after you tap Allow.");
  // The `=` spelling is the same switch.
  expect((await run(["--cursor", "--approvals=on"])).exitCode).toBe(0);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard, ours]);
});

spec("BS-NEW-2901", "nomo-ai --cursor --approvals off removes only Nomo's approval entry; the user's guard stays, and no Run Everything line is printed", INSTALLER, async (sb) => {
  const { guard, ours, run } = nomoAiCursor(sb);
  expect((await run(["--cursor", "--approvals", "on"])).exitCode).toBe(0);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard, ours]);
  const r = await run(["--cursor", "--approvals", "off"]);
  expect([r.exitCode, r.stderr]).toEqual([0, ""]);
  expect(r.stdout).toContain("cursor-install.mjs --approvals off\n");
  expect(r.stdout).toContain(`cursor-install: approvals -> off (removed from ${sb.home}/.cursor/hooks.json)`);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard]);
  expect(r.stdout).not.toContain("Run Everything");
});

spec("BS-NEW-2902", "nomo-ai --approvals with a bad value, without --cursor, beside another agent, or with uninstall: a clear error, exit 2, nothing pulled, run or written", INSTALLER, async (sb) => {
  const { run } = nomoAiCursor(sb);
  const before = sb.file("~/.cursor/hooks.json").text;
  const value = "nomo-ai: --approvals takes on or off, e.g. bunx nomo-ai --cursor --approvals on";
  const cursorOnly = "nomo-ai: --approvals is for Cursor only. Use it with --cursor and no other agent: bunx nomo-ai --cursor --approvals on";
  const notUninstall = "nomo-ai: --approvals cannot be combined with uninstall. `uninstall --cursor` already removes the approvals entry; to keep Nomo and only turn approvals off: bunx nomo-ai --cursor --approvals off";
  const cases: [string[], string][] = [
    [["--cursor", "--approvals", "maybe"], value],
    [["--cursor", "--approvals"], value],
    [["--cursor", "--approvals", "--claude"], value],
    [["--cursor", "--approvals="], value],
    [["--approvals", "on"], cursorOnly],
    [["--cursor", "--claude", "--approvals", "on"], cursorOnly],
    [["--all", "--approvals", "on"], cursorOnly],
    [["uninstall", "--cursor", "--approvals", "off"], notUninstall],
    [["--cursor", "--uninstall", "--approvals", "on"], notUninstall],
  ];
  for (const [args, msg] of cases) {
    const r = await run(args);
    expect([args, r.exitCode, r.stderr.split("\n")[0], r.stdout]).toEqual([args, 2, msg, ""]);
  }
  expect(sb.file("~/.cursor/hooks.json").text).toBe(before);
  expect(sb.fakeCalls("git")).toEqual([]);
  expect(existsSync(sb.path("~/.cursor/skills"))).toBe(false);
});

// ── the first-install question: one [y/N] on a terminal, only when Cursor has no Nomo entries yet ──

const QUESTION = [
  "Send Cursor's shell commands to your phone for Allow / Deny?",
  `It needs Cursor's "Run Everything" mode. Details: https://docs.nomo.gg/sessions/cursor#phone-approvals`,
  "Turn on? [y/N] ",
].join("\n");
const TURN_ON = "Turn on? [y/N]"; // what a pty step waits for
const LATER = "Phone approvals stay off. To turn them on later: bunx nomo-ai --cursor --approvals on";
const RUN_EVERYTHING = "Phone approvals are on. They need Cursor's Run Everything mode";
/** Back to a first install: the user's guard alone, no Nomo entry. */
const firstInstall = (sb: Sandbox, guard: Record<string, unknown>) =>
  sb.write("~/.cursor/hooks.json", `${JSON.stringify({ version: 1, hooks: { beforeShellExecution: [guard] } }, null, 2)}\n`);

/** The Cursor leg's own output, which must appear once: the installer runs cursor-install.mjs once. */
const WIRED = "cursor-install: hooks    -> ";
const count = (s: string, part: string) => s.split(part).length - 1;

spec("BS-NEW-2903", "nomo-ai --cursor on a terminal, first Cursor install: the question comes once, right before the Cursor leg; Enter (or anything but y/yes) keeps approvals off, says how to turn them on later, and the leg runs once without the switch", INSTALLER, async (sb) => {
  const { cli, guard } = nomoAiCursor(sb);
  const r = await cli.pty(["--cursor", "--no-global"], [[TURN_ON, "\r"]]);
  const out = plain(r.out);
  expect(r.exitCode).toBe(0);
  expect(count(out, QUESTION)).toBe(1);
  expect(out).toContain(`${LATER}\n\nCursor\n`); // the answer, then the Cursor leg
  expect(count(out, WIRED)).toBe(1);
  expect(out.indexOf(QUESTION)).toBeLessThan(out.indexOf(WIRED));
  expect(out).toContain(`$ ${realpathSync(NODE)} ${sb.home}/.nomo/plugin/scripts/cursor-install.mjs\n`);
  expect(out).not.toContain("cursor-install.mjs --approvals");
  expect(out).not.toContain(RUN_EVERYTHING);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard]);
  expect(JSON.stringify(hooksJson(sb).hooks.sessionStart)).toContain("cursor-status");

  firstInstall(sb, guard);
  const no = plain((await cli.pty(["--cursor", "--no-global"], [[TURN_ON, "sure\r"]])).out);
  expect(no).toContain(LATER);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard]);
});

spec("BS-NEW-2904", "y on a first Cursor install (picked in the menu, or named with --cursor) is --approvals on: asked before the leg, which runs once with the switch; the entry is written, What's left names Run Everything", INSTALLER, async (sb) => {
  const { cli, guard, ours } = nomoAiCursor(sb);
  const leg = `$ ${realpathSync(NODE)} ${sb.home}/.nomo/plugin/scripts/cursor-install.mjs --approvals on\n`;
  // The all-agents menu: Cursor is the one detected agent, Enter installs it.
  const menu = await cli.pty(["--no-global"], [["space tick/untick", "\r"], [TURN_ON, "y\r"]]);
  const out = plain(menu.out);
  expect(menu.exitCode).toBe(0);
  expect(count(out, QUESTION)).toBe(1);
  expect(out).toContain(`${QUESTION}y\n\nCursor\n`); // the answer, then the Cursor leg
  expect(count(out, WIRED)).toBe(1);
  expect(out).toContain(leg);
  expect(out).toContain("cursor-install: approvals -> on: each shell command waits for Allow or Deny on your phone.");
  expect(out.split("What's left:\n")[1]).toContain(RUN_EVERYTHING);
  expect(out).not.toContain(LATER);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard, ours]);

  firstInstall(sb, guard);
  const named = plain((await cli.pty(["--cursor", "--no-global"], [[TURN_ON, "YES\r"]])).out);
  expect(named).toContain(leg);
  expect(count(named, WIRED)).toBe(1);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard, ours]);
});

spec("BS-NEW-2905", "a re-run on a terminal (Nomo already in hooks.json) never asks: approvals stay exactly as they were, off or on", INSTALLER, async (sb) => {
  const { cli, guard, ours, run } = nomoAiCursor(sb);
  expect((await run(["--cursor"])).exitCode).toBe(0); // installed, approvals off
  const off = await cli.pty(["--cursor", "--no-global"], [], { waitS: 8 });
  expect(off.exitCode).toBe(0);
  expect(plain(off.out)).not.toContain(TURN_ON);
  expect(plain(off.out)).toContain("What's left:");
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard]);

  expect((await run(["--cursor", "--approvals", "on"])).exitCode).toBe(0);
  const on = await cli.pty(["--no-global"], [["space tick/untick", "\r"]], { waitS: 8 });
  expect(on.exitCode).toBe(0);
  expect(plain(on.out)).not.toContain(TURN_ON);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard, ours]);
});

spec("BS-NEW-2906", "a first Cursor install never asks without a terminal, under -y or CI, or with --approvals on|off given; each one wires Cursor fully (off included)", INSTALLER, async (sb) => {
  const { cli, guard, ours } = nomoAiCursor(sb);
  const quiet = async (what: string, r: Promise<{ exitCode: number | null; out: string }>, want: Record<string, unknown>[]) => {
    const { exitCode, out } = await r;
    expect([what, exitCode, plain(out).includes(TURN_ON), plain(out).includes("What's left:"), count(plain(out), WIRED)]).toEqual([what, 0, false, true, 1]);
    expect([what, hooksJson(sb).hooks.beforeShellExecution]).toEqual([what, want]);
    expect([what, JSON.stringify(hooksJson(sb).hooks.sessionStart)]).toEqual([what, expect.stringContaining("cursor-status")]);
    expect([what, existsSync(sb.path("~/.cursor/skills/nomo-pair/SKILL.md"))]).toEqual([what, true]);
    rmSync(sb.path("~/.cursor/skills"), { recursive: true });
    firstInstall(sb, guard);
  };
  const piped = cli.run(["--cursor", "--no-global"]).then((x) => ({ exitCode: x.exitCode, out: x.stdout }));
  await quiet("not a terminal", piped, [guard]);
  await quiet("-y on a terminal", cli.pty(["--cursor", "-y", "--no-global"], [], { waitS: 8 }), [guard]);
  await quiet("CI=true on a terminal", cli.pty(["--cursor", "--no-global"], [], { env: { CI: "true" }, waitS: 8 }), [guard]);
  await quiet("--approvals on", cli.pty(["--cursor", "--approvals", "on", "--no-global"], [], { waitS: 8 }), [guard, ours]);
  await quiet("--approvals off", cli.pty(["--cursor", "--approvals", "off", "--no-global"], [], { waitS: 8 }), [guard]);
});

spec("BS-NEW-2907", "cursor-install.mjs --approvals off|on on a Cursor without Nomo is a full install (eight events, skills) with approvals off|on; a wired Cursor's off stays the hooks-only edit", S0, async (sb) => {
  const root = installerRoot(sb);
  mkdirSync(sb.path("~/.cursor"));
  const guard = { command: "./guard.sh", matcher: "rm" };
  const ours = { command: line(root, "cursor-approve"), timeout: 86400, failClosed: true };
  const statusEvents = ["sessionStart", "beforeSubmitPrompt", "postToolUse", "postToolUseFailure", "afterShellExecution", "afterFileEdit", "stop", "sessionEnd"];
  const cases: [string, Record<string, unknown>[]][] = [["off", [guard]], ["on", [guard, ours]]];
  for (const [v, want] of cases) {
    firstInstall(sb, guard);
    rmSync(sb.path("~/.cursor/skills"), { recursive: true, force: true });
    const r = await install(sb, root, ["--approvals", v]);
    expect([v, r.exitCode, r.stderr]).toEqual([v, 0, ""]);
    expect([v, r.stdout.split("\n")[0]]).toEqual([v, `cursor-install: hooks    -> ${sb.path("~/.cursor")}/hooks.json`]);
    const doc = hooksJson(sb);
    expect([v, statusEvents.filter((e) => doc.hooks[e]?.some((x) => x.command === line(root, "cursor-status")))]).toEqual([v, statusEvents]);
    expect([v, doc.hooks.beforeShellExecution]).toEqual([v, want]);
    expect([v, existsSync(sb.path("~/.cursor/skills/nomo-pair/SKILL.md"))]).toEqual([v, true]);
  }
  // Wired now (approvals on): off is the hooks-only edit again.
  const off = await install(sb, root, ["--approvals", "off"]);
  expect(off.stdout.split("\n")[0]).toBe(`cursor-install: approvals -> off (removed from ${sb.path("~/.cursor")}/hooks.json)`);
  expect(hooksJson(sb).hooks.beforeShellExecution).toEqual([guard]);
});
