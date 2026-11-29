// AD: "Open on Mac" — TUI locate: which live process a focus-terminal command raises for a Codex or
// OpenCode session. Candidates come from the real process table (the engine scans the whole machine), so
// every process here is real; a case that depends on what ELSE runs on the Mac reads the table itself.
import { expect } from "bun:test";
import { mkdirSync, realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

/** A live process whose `ps -o args=` is `argv`, under `parents` (outermost first), in a chain detached
 *  from the test runner (re-parented to launchd), so the runner's own terminal or herdr is never an
 *  ancestor. `tty`: a real controlling terminal (script(1)'s pty). Exits once its pid file (inside the sandbox) is gone: `stop()`.
 *  (Same helper as terminal-focus.test.ts; cases import only the harness.) */
async function under(sb: Sandbox, parents: string[], argv: string, opts: { tty?: boolean; cwd?: string } = {}): Promise<{ pid: number; stop(): Promise<void> }> {
  const pidFile = join(sb.root, "tmp", `pid-${Math.random().toString(36).slice(2)}`);
  if (opts.cwd) mkdirSync(opts.cwd, { recursive: true });
  await sb.exec(["/usr/bin/env", "-i", "/usr/bin/perl", "-MPOSIX", "-e", CHAIN_PL, sb.root, pidFile, opts.tty ? "1" : "", argv, ...parents], { cwd: opts.cwd });
  const pid = Number(await sb.waitFor(() => sb.file(pidFile).text.trim(), { what: `a pid for "${argv}"` }));
  const stop = async () => {
    rmSync(pidFile);
    await sb.waitFor(() => !ps("-o", "pid=", "-p", String(pid)).trim(), { what: `pid ${pid} to exit` });
  };
  return { pid, stop };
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
/** Deliver one focus-terminal command on a sweep POST; the helper's trace line for it. */
async function focus(sb: Sandbox, sessionId: string): Promise<Record<string, any>> {
  const id = `f${++n}`;
  sb.relay.queueCommand(await sb.phone.command({ kind: "focus-terminal", sessionId }), id);
  sb.record(`trigger-${id}`, { pid: await sb.deadPid() });
  await sb.helper.sweepOnce({ env: quiet });
  const line = sb.trace("focus-terminal").find((t) => t.id === id);
  expect(line).toBeDefined();
  return line!;
}

const ps = (...args: string[]) => Bun.spawnSync(["/bin/ps", ...args]).stdout.toString();
/** A process's start (epoch ms) from `ps -o lstart=`, printed in THIS process's zone (bun test runs in UTC). */
const startedAt = (pid: number) => Date.parse(Bun.spawnSync(["/bin/ps", "-o", "lstart=", "-p", String(pid)], { env: { TZ: Intl.DateTimeFormat().resolvedOptions().timeZone } }).stdout.toString().trim());
/** Every interactive codex TUI on this Mac, by the locate rule: argv[0] basename `codex`, a real tty, no `exec`. */
const codexTuis = () => ps("-axo", "pid=,tty=,args=").split("\n").map((l) => /^\s*(\d+)\s+(\S+)\s+(.*)$/.exec(l)).filter((m) => m !== null)
  .filter(([, , tty, args]) => !["??", "?", "-", ""].includes(tty!) && args!.trim().split(/\s+/)[0]!.split("/").pop() === "codex" && !args!.trim().split(/\s+/).slice(1).includes("exec"))
  .map(([, pid]) => Number(pid));
const chatGptMains = () => ps("-axo", "pid=,args=").split("\n").filter((l) => /\/ChatGPT\.app\/Contents\/MacOS\//.test(l)).map((l) => Number(l.trim().split(/\s+/)[0]));
const GHOSTTY = "/Applications/Ghostty.app/Contents/MacOS/ghostty";
const activate = (bundleId: string) => ["-e", `tell application id "${bundleId}" to activate`];

spec("BS-AD-27", "a Codex session's TUI is located by exact cwd, then the strictly closest start; a tie focuses nothing", async (sb) => {
  mkdirSync(sb.path("~/w"));
  const cwd = realpathSync(sb.path("~/w")); // as the kernel reports it (/private/var/…)
  const a = await under(sb, [GHOSTTY], "/opt/bin/codex", { tty: true, cwd });
  await Bun.sleep(1100); // lstart has 1 s resolution
  const b = await under(sb, [GHOSTTY], "/opt/bin/codex", { tty: true, cwd });
  const [ta, tb] = [startedAt(a.pid), startedAt(b.pid)];
  expect(tb).toBeGreaterThan(ta);
  const codex = (fields: object) => ({ agent: "codex", pid: sb.livePid(), ...fields });

  sb.record("closest", codex({ origin: { cwd }, sessionStartedAt: tb - 400 }));
  expect(await focus(sb, "closest")).toMatchObject({ result: "focused", pid: b.pid, reason: "start-time" });
  expect(sb.fakeCalls("osascript")).toEqual([activate("com.mitchellh.ghostty")]);

  sb.record("tie", codex({ origin: { cwd }, sessionStartedAt: (ta + tb) / 2 }));
  expect(await focus(sb, "tie")).toMatchObject({ result: "ambiguous" });
  expect(sb.fakeCalls("osascript")).toHaveLength(1);

  // No origin cwd: only a machine with exactly ONE codex TUI is unambiguous. The engine scans the whole
  // Mac, so the expectation follows what is running there around the sweep.
  await a.stop();
  await b.stop();
  const c = await under(sb, [GHOSTTY], "/opt/bin/codex", { tty: true, cwd });
  sb.record("nocwd", codex({}));
  const before = codexTuis();
  const line = await focus(sb, "nocwd");
  const alone = [before, codexTuis()].every((t) => t.length === 1 && t[0] === c.pid);
  expect(line).toMatchObject(alone ? { result: "focused", pid: c.pid, reason: "only-candidate" } : { result: "ambiguous" });
});

spec("BS-AD-28", "a Codex DESKTOP session raises the ChatGPT app; without exactly one app process, nothing — even with a lone TUI", async (sb) => {
  const rollout = sb.codexRollout("d1", [{ type: "session_meta", payload: { id: "d1", cwd: "/w", originator: "Codex Desktop" } }]);
  sb.record("d1", { agent: "codex", pid: sb.livePid(), transcript: rollout });
  const APP = "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT";

  // Exactly one app process (the real one if this Mac runs it, else a stand-in).
  const app = chatGptMains().length === 1 ? chatGptMains()[0]! : (await under(sb, [], APP)).pid;
  expect(chatGptMains()).toEqual([app]);
  expect(await focus(sb, "d1")).toMatchObject({ result: "focused", via: "app-activate", pid: app, reason: "desktop-app" });
  expect(sb.fakeCalls("osascript")).toEqual([activate("com.openai.codex")]);

  // Two app processes are as unusable as none: decisive, the lone codex TUI is not a fallback.
  await under(sb, [], APP);
  await under(sb, [GHOSTTY], "/opt/bin/codex", { tty: true, cwd: sb.path("~/w") });
  expect(chatGptMains().length).toBeGreaterThan(1);
  expect(await focus(sb, "d1")).toMatchObject({ result: "no-candidate" });
  expect(sb.fakeCalls("osascript")).toHaveLength(1);
});

spec("BS-AD-29", "an OpenCode desktop session raises the OpenCode app's main process; a CLI session focuses nothing", async (sb) => {
  const main = "/Applications/OpenCode.app/Contents/MacOS/OpenCode";
  const helper = "/Applications/OpenCode.app/Contents/Frameworks/OpenCode Helper.app/Contents/MacOS/OpenCode Helper --type=utility";
  const { pid } = await under(sb, [main, helper], "opencode");
  const appPid = Number(ps("-o", "ppid=", "-p", ps("-o", "ppid=", "-p", String(pid)).trim()).trim());
  expect(ps("-o", "args=", "-p", String(appPid)).trim()).toBe(main);
  sb.record("oc", { agent: "opencode", pid });
  expect(await focus(sb, "oc")).toMatchObject({ result: "focused", pid: appPid, reason: "desktop-app" });
  expect(sb.fakeCalls("osascript")).toEqual([activate("ai.opencode.desktop")]);

  sb.record("cli", { agent: "opencode", pid: (await under(sb, ["/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal"], "opencode", { tty: true })).pid });
  expect(await focus(sb, "cli")).toMatchObject({ result: "no-candidate" });
  expect(sb.fakeCalls("osascript")).toHaveLength(1);
});
