// AD: "Open on Mac" — TUI locate: which live process a focus-terminal command raises for a Codex or
// OpenCode session. Candidates come from the real process table, scoped to this sandbox's tagged stand-ins
// (NOMO_TEST_PROC_TAG), so every process here is real and nothing else on the Mac counts.
import { expect } from "bun:test";
import { mkdirSync, realpathSync } from "node:fs";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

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
const GHOSTTY = "/Applications/Ghostty.app/Contents/MacOS/ghostty";
const activate = (bundleId: string) => ["-e", `tell application id "${bundleId}" to activate`];

spec("BS-AD-27", "a Codex session's TUI is located by exact cwd, then the strictly closest start; a tie focuses nothing", { platforms: ["darwin"], entries: ["cc-watchdog"] }, async (sb) => {
  mkdirSync(sb.path("~/w"));
  const cwd = realpathSync(sb.path("~/w")); // as the kernel reports it (/private/var/…)
  const a = await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd });
  await Bun.sleep(1100); // lstart has 1 s resolution
  const b = await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd });
  const [ta, tb] = [startedAt(a.pid), startedAt(b.pid)];
  expect(tb).toBeGreaterThan(ta);
  const codex = (fields: object) => ({ agent: "codex", pid: sb.livePid(), ...fields });

  sb.record("closest", codex({ origin: { cwd }, sessionStartedAt: tb - 400 }));
  expect(await focus(sb, "closest")).toMatchObject({ result: "focused", pid: b.pid, reason: "start-time" });
  expect(sb.fakeCalls("osascript")).toEqual([activate("com.mitchellh.ghostty")]);

  sb.record("tie", codex({ origin: { cwd }, sessionStartedAt: (ta + tb) / 2 }));
  expect(await focus(sb, "tie")).toMatchObject({ result: "ambiguous" });
  expect(sb.fakeCalls("osascript")).toHaveLength(1);

  // No origin cwd: only a machine with exactly ONE codex TUI is unambiguous.
  await a.kill();
  await b.kill();
  const c = await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd });
  sb.record("nocwd", codex({}));
  expect(await focus(sb, "nocwd")).toMatchObject({ result: "focused", pid: c.pid, reason: "only-candidate" });
});

spec("BS-AD-28", "a Codex DESKTOP session raises the ChatGPT app; without exactly one app process, nothing — even with a lone TUI", { platforms: ["darwin"], entries: ["cc-watchdog"] }, async (sb) => {
  const rollout = sb.codexRollout("d1", [{ type: "session_meta", payload: { id: "d1", cwd: "/w", originator: "Codex Desktop" } }]);
  sb.record("d1", { agent: "codex", pid: sb.livePid(), transcript: rollout });
  const APP = "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT";

  // Exactly one app process.
  const app = sb.liveProcess(APP).pid;
  expect(await focus(sb, "d1")).toMatchObject({ result: "focused", via: "app-activate", pid: app, reason: "desktop-app" });
  expect(sb.fakeCalls("osascript")).toEqual([activate("com.openai.codex")]);

  // Two app processes are as unusable as none: decisive, the lone codex TUI is not a fallback.
  sb.liveProcess(APP);
  await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd: sb.path("~/w") });
  expect(await focus(sb, "d1")).toMatchObject({ result: "no-candidate" });
  expect(sb.fakeCalls("osascript")).toHaveLength(1);
});

spec("BS-AD-29", "an OpenCode desktop session raises the OpenCode app's main process; a CLI session focuses nothing", { platforms: ["darwin"], entries: ["cc-watchdog"] }, async (sb) => {
  const main = "/Applications/OpenCode.app/Contents/MacOS/OpenCode";
  const helper = "/Applications/OpenCode.app/Contents/Frameworks/OpenCode Helper.app/Contents/MacOS/OpenCode Helper --type=utility";
  const { pid } = sb.liveProcess("opencode", { parents: [main, helper] });
  const appPid = Number(ps("-o", "ppid=", "-p", ps("-o", "ppid=", "-p", String(pid)).trim()).trim());
  expect(ps("-o", "args=", "-p", String(appPid)).trim()).toBe(main);
  sb.record("oc", { agent: "opencode", pid });
  expect(await focus(sb, "oc")).toMatchObject({ result: "focused", pid: appPid, reason: "desktop-app" });
  expect(sb.fakeCalls("osascript")).toEqual([activate("ai.opencode.desktop")]);

  sb.record("cli", { agent: "opencode", pid: (await sb.tty("opencode", { parents: ["/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal"] })).pid });
  expect(await focus(sb, "cli")).toMatchObject({ result: "no-candidate" });
  expect(sb.fakeCalls("osascript")).toHaveLength(1);
});
