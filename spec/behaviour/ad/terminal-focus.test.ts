// AD: Terminal focus ("Open on Mac") — the phone's focus-terminal command raising the window that owns a
// session's process. The process tree is real: each record pid runs under ancestors whose `ps` command
// lines name a terminal app (perl $0 rewrites); only `osascript` and `herdr`, which the engine runs by
// name, are fakes.
import { expect } from "bun:test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

/** A live process whose `ps -o args=` is `argv`, under `parents` (outermost first), in a chain detached
 *  from the test runner (re-parented to launchd), so the runner's own terminal — or a herdr it runs in —
 *  is never an ancestor. With `tty` the process holds a real controlling terminal (a pty from script(1)),
 *  without it none. The chain exits once its pid file (inside the sandbox) is gone. */
async function under(sb: Sandbox, parents: string[], argv: string, opts: { tty?: boolean; cwd?: string } = {}): Promise<{ pid: number; tty: string }> {
  const pidFile = join(sb.root, "tmp", `pid-${Math.random().toString(36).slice(2)}`);
  if (opts.cwd) mkdirSync(opts.cwd, { recursive: true });
  await sb.exec(["/usr/bin/env", "-i", "/usr/bin/perl", "-MPOSIX", "-e", CHAIN_PL, sb.root, pidFile, opts.tty ? "1" : "", argv, ...parents], { cwd: opts.cwd });
  const pid = Number(await sb.waitFor(() => sb.file(pidFile).text.trim(), { what: `a pid for "${argv}"` }));
  const tty = Bun.spawnSync(["/bin/ps", "-o", "tty=", "-p", String(pid)]).stdout.toString().trim();
  return { pid, tty };
}
const LEAF_PL = `my ($dir, $pf, $argv) = @ARGV; open(F, ">", $pf) or die; print F $$; close F; $0 = $argv;
for (1 .. 480) { last unless -e $pf; select(undef, undef, undef, 0.25) }`;
const CHAIN_PL = `my ($dir, $pf, $tty, $argv, @parents) = @ARGV;
open(STDIN, "<", "/dev/null"); open(STDOUT, ">", "/dev/null"); open(STDERR, ">", "/dev/null");
exit 0 if fork; POSIX::setsid();
for my $p (@parents) { $0 = $p; my $c = fork; if ($c) { waitpid($c, 0); exit 0 } }
exec "/usr/bin/script", "-q", "/dev/null", "/usr/bin/env", "-i", "/usr/bin/perl", "-e", q{${LEAF_PL}}, $dir, $pf, $argv if $tty;
@ARGV = ($dir, $pf, $argv); ${LEAF_PL}`;

let n = 0;
/** Deliver one sealed focus-terminal command for `sessionId` on a sweep POST (a dead trigger record's end
 *  carries it back) and return the helper's trace line for it. */
async function focus(sb: Sandbox, sessionId: string): Promise<Record<string, any>> {
  const id = `f${++n}`;
  sb.relay.queueCommand(await sb.phone.command({ kind: "focus-terminal", sessionId }), id);
  sb.record(`trigger-${id}`, { pid: await sb.deadPid() });
  await sb.helper.sweepOnce({ env: quiet });
  const line = sb.trace("focus-terminal").find((t) => t.id === id);
  expect(line).toBeDefined();
  return line!;
}

/** A fake osascript that answers with `body` (sh) and records each script it was given. (The harness's
 *  fakeCalls log is line-based, and the tab scripts span lines.) Returns a reader for those scripts. */
function osascript(sb: Sandbox, body: string): () => string[] {
  const log = join(sb.root, "osascript.log");
  sb.fakeBin("osascript", `printf '%s\\0' "$2" >> ${JSON.stringify(log)}\n${body}`);
  return () => sb.file(log).text.split("\0").slice(0, -1);
}

const TERMINAL = "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal";
const activate = (bundleId: string) => `tell application id "${bundleId}" to activate`;

spec("BS-AD-23", "Terminal.app gets the exact tty AppleScript; \"none\" degrades to activate; an osascript failure is reported", async (sb) => {
  const tui = await under(sb, [TERMINAL], "claude", { tty: true });
  sb.record("s1", { pid: tui.pid });
  const dev = `/dev/${tui.tty}`;
  const script = [
    `tell application "Terminal"`,
    `\trepeat with w in windows`,
    `\t\trepeat with t in tabs of w`,
    `\t\t\tif tty of t is "${dev}" then`,
    `\t\t\t\tset selected of t to true`,
    `\t\t\t\tset index of w to 1`,
    `\t\t\t\tactivate`,
    `\t\t\t\treturn "ok"`,
    `\t\t\tend if`,
    `\t\tend repeat`,
    `\tend repeat`,
    `end tell`,
    `return "none"`,
  ].join("\n");

  const scripts = osascript(sb, "echo ok");
  expect(await focus(sb, "s1")).toMatchObject({ result: "focused", via: "terminal-app", pid: tui.pid });
  expect(scripts()).toEqual([script]);

  osascript(sb, "echo none");
  expect(await focus(sb, "s1")).toMatchObject({ result: "focused", via: "app-activate", pid: tui.pid });
  expect(scripts().slice(1)).toEqual([script, activate("com.apple.Terminal")]);

  osascript(sb, "exit 1");
  expect(await focus(sb, "s1")).toMatchObject({ result: "osascript-failed", pid: tui.pid });
});

// BS-AD-24 (non-darwin → unsupported, nothing spawned) needs a platform override the engine does not have;
// see the builder's report.

spec("BS-AD-25", "tty-less pids: refused under an emulator, raised by bundle id under a desktop app; app matching is anchored", async (sb) => {
  const scripts = osascript(sb, "echo ok");

  // A tty-less pid under Ghostty owns no window: nothing is run.
  sb.record("ghost", { pid: (await under(sb, ["/Applications/Ghostty.app/Contents/MacOS/ghostty"], "claude")).pid });
  expect((await focus(sb, "ghost")).result).not.toBe("focused");
  expect(scripts()).toEqual([]);

  // The Claude desktop app's conversation runs tty-less under its disclaimer launcher.
  sb.record("desk", { pid: (await under(sb, ["/Applications/Claude.app/Contents/MacOS/Claude", "/Applications/Claude.app/Contents/Helpers/disclaimer"], "claude")).pid });
  expect(await focus(sb, "desk")).toMatchObject({ result: "focused", via: "app-activate" });
  expect(scripts()).toEqual([activate("com.anthropic.claudefordesktop")]);

  // OpenCode's Electron helper is not VS Code's "Code Helper".
  const helper = "/Applications/OpenCode.app/Contents/Frameworks/OpenCode Helper.app/Contents/MacOS/OpenCode Helper";
  sb.record("oc", { pid: (await under(sb, [helper], "claude")).pid });
  await focus(sb, "oc");
  expect(scripts().slice(1)).toEqual([activate("ai.opencode.desktop")]);

  // The lowercase bundled claude.app is the session's own binary, not the desktop app: the emulator wins.
  const bundled = "/Users/u/Library/Application Support/Claude/claude-code/2.1.0/claude.app/Contents/MacOS/claude";
  sb.record("cli", { pid: (await under(sb, ["/Applications/Ghostty.app/Contents/MacOS/ghostty"], bundled, { tty: true })).pid });
  await focus(sb, "cli");
  expect(scripts().slice(2)).toEqual([activate("com.mitchellh.ghostty")]);
});

spec("BS-AD-26", "under herdr the pane with the session's id is focused; an unsafe tab id or a duplicated id focuses nothing", async (sb) => {
  const panes = sb.path("~/panes.json");
  sb.fakeBin("herdr", `[ "$1" = pane ] && cat ${JSON.stringify(panes)}; exit 0`);
  // No controlling tty: under herdr the pane, not the tty, is the correlation key.
  sb.record("s1", { pid: (await under(sb, ["/opt/homebrew/bin/herdr"], "claude")).pid });
  const pane = (tab_id: string) => ({ agent: "claude", tab_id, agent_session: { value: "s1" }, terminal_title_stripped: "Claude Code" });
  const tabFocus = () => sb.fakeCalls("herdr").filter((a) => a[0] === "tab");

  sb.write(panes, { result: { panes: [pane("t:1")] } });
  expect(await focus(sb, "s1")).toMatchObject({ result: "focused", via: "herdr" });
  expect(sb.fakeCalls("herdr")).toEqual([["pane", "list"], ["tab", "focus", "t:1"]]);

  sb.write(panes, { result: { panes: [pane("t;rm")] } });
  expect(await focus(sb, "s1")).toMatchObject({ why: "herdr-cli-failed" });
  expect(tabFocus()).toHaveLength(1);

  sb.write(panes, { result: { panes: [pane("t:1"), pane("t:2")] } });
  expect(await focus(sb, "s1")).toMatchObject({ result: "ambiguous" });
  expect(tabFocus()).toHaveLength(1);
});
