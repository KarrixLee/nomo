// AD (ledger wave 2): branches of adapter.test.ts that only show from outside a process — the status
// screen's transcript matchers, a discovered Codex row's folder identity, and the Codex "Open on Mac"
// locate around the desktop app. Every process is real (perl $0 rewrites, script(1) ptys), scoped to
// this sandbox by NOMO_TEST_PROC_TAG; only `osascript`, which the engine runs by name, is a fake.
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, realpathSync } from "node:fs";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const sha12 = (s: string) => createHash("sha256").update(s, "utf8").digest("hex").slice(0, 12);
const GHOSTTY = "/Applications/Ghostty.app/Contents/MacOS/ghostty";
const CHATGPT = "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT";

let n = 0;
/** Deliver one focus-terminal command on a sweep POST; the helper's trace line for it. */
async function focus(sb: Sandbox, sessionId: string): Promise<Record<string, any>> {
  const id = `g${++n}`;
  sb.relay.queueCommand(await sb.phone.command({ kind: "focus-terminal", sessionId }), id);
  sb.record(`trigger-${id}`, { pid: await sb.deadPid() });
  await sb.helper.sweepOnce({ env: quiet });
  const line = sb.trace("focus-terminal").find((t) => t.id === id);
  expect(line).toBeDefined();
  return line!;
}

/** The `Hooks` row of `status <agent>`, with "now" pinned to T. */
async function hooksRow(sb: Sandbox, agent: string, T: number): Promise<string> {
  const r = await sb.run("status-cmd", { args: [agent], env: { NOMO_TEST_NOW_MS: String(T) } });
  expect(r.exitCode).toBe(0);
  const row = r.stdout.split("\n").find((l) => l.startsWith("  Hooks "));
  expect(row).toBeDefined();
  return row!.trim();
}

spec("BS-AD-83", "status counts only each agent's own transcript files as activity: a Claude *.json and a Codex non-rollout *.jsonl are not", { entries: ["status-cmd"] }, async (sb) => {
  const T = Date.now();
  // Claude: a fresh *.json under ~/.claude/projects is no transcript; a *.jsonl is.
  sb.write("~/.claude/projects/proj/t.json", "{}\n", { mtimeMs: T - 60_000 });
  expect(await hooksRow(sb, "claude", T)).toBe("Hooks       no activity yet — it stamps on your next turn");
  sb.write("~/.claude/projects/proj/t.jsonl", "{}\n", { mtimeMs: T - 60_000 });
  expect(await hooksRow(sb, "claude", T)).toBe("Hooks       NOT FIRING");

  // Codex: a fresh *.jsonl in the sessions tree without the rollout- prefix is no rollout; a rollout is.
  sb.write(`${sb.codexHome}/sessions/2026/07/10/abc.jsonl`, "{}\n", { mtimeMs: T - 60_000 });
  expect(await hooksRow(sb, "codex", T)).toBe("Hooks       no activity yet — it stamps on your next turn");
  sb.write(`${sb.codexHome}/sessions/2026/07/10/rollout-2026-07-10T01-00-00-x.jsonl`, "{}\n", { mtimeMs: T - 60_000 });
  expect(await hooksRow(sb, "codex", T)).toBe("Hooks       NOT FIRING");
});

spec("BS-AD-84", "a discovered Codex TUI's row carries the folderKey of its cwd, in the sealed blob and the record", async (sb) => {
  mkdirSync(sb.path("~/w/proj"), { recursive: true });
  const cwd = realpathSync(sb.path("~/w/proj")); // as the kernel reports it
  const tui = await sb.tty("/opt/bin/codex", { cwd });
  await sb.helper.sweepOnce({ env: quiet });

  const id = `codex-pid-${tui.pid}`;
  const [post] = sb.relay.find("POST /v1/cc/event").filter((p) => p.json.sessionId === id);
  expect(post).toBeDefined();
  expect(await sb.phone.open(post!.json.blob)).toMatchObject({ label: "proj", folderKey: sha12(cwd), agent: "codex" });
  expect(sb.file(`sessions/${id}.json`).json()).toMatchObject({ provisional: true, label: "proj", folderKey: sha12(cwd) });
});

spec("BS-AD-85", "a Codex DESKTOP session raises only the app's own executable: never a helper, never a lone TUI when no app runs, never a guess between two copies", { platforms: ["darwin"], entries: ["cc-watchdog"] }, async (sb) => {
  sb.fakeBin("osascript", "exit 0");
  const rollout = sb.codexRollout("d1", [{ type: "session_meta", payload: { id: "d1", cwd: "/w", originator: "Codex Desktop" } }]);
  sb.record("d1", { agent: "codex", pid: sb.livePid(), transcript: rollout });
  await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd: sb.path("~") });

  // No app process at all, one terminal TUI: decisive, the TUI is not a fallback.
  expect(await focus(sb, "d1")).toMatchObject({ result: "no-candidate", reason: "no-candidate" });

  // The app with its app-server and renderer helpers (both under ChatGPT.app): the app itself.
  sb.liveProcess("/Applications/ChatGPT.app/Contents/Resources/codex -c features.code_mode_host=true app-server");
  sb.liveProcess("/Applications/ChatGPT.app/Contents/Frameworks/Codex Framework.framework/Versions/151.0/Helpers/Codex (Renderer).app/Contents/MacOS/Codex (Renderer) --type=renderer");
  const app = sb.liveProcess(CHATGPT).pid;
  expect(await focus(sb, "d1")).toMatchObject({ result: "focused", via: "app-activate", pid: app, reason: "desktop-app" });

  // A second copy of the app under ~/Applications: two app processes, no guess.
  sb.liveProcess("/Users/x/Applications/ChatGPT.app/Contents/MacOS/ChatGPT");
  expect(await focus(sb, "d1")).toMatchObject({ result: "no-candidate" });
  expect(sb.fakeCalls("osascript")).toHaveLength(1);
});

spec("BS-AD-86", "a Codex session with no desktop evidence keeps the ordered heuristic: a terminal originator, a missing rollout file, a tty-less pid under Claude.app", { platforms: ["darwin"], entries: ["cc-watchdog"] }, async (sb) => {
  sb.fakeBin("osascript", "exit 0");
  sb.liveProcess(CHATGPT); // the desktop app is running, but none of these sessions is its
  const tui = await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd: sb.path("~") });
  const terminal = sb.codexRollout("t1", [{ type: "session_meta", payload: { id: "t1", cwd: "/w", originator: "codex-tui" } }]);
  const desktopClaude = "/Users/karrix/Library/Application Support/Claude/claude-code/2.1.229/claude.app/Contents/MacOS/claude --output-format stream-json";
  const underClaudeApp = sb.liveProcess(desktopClaude, {
    parents: ["/Applications/Claude.app/Contents/MacOS/Claude", `/Applications/Claude.app/Contents/Helpers/disclaimer ${desktopClaude}`],
  }).pid;

  sb.record("term", { agent: "codex", pid: sb.livePid(), transcript: terminal });
  sb.record("gone", { agent: "codex", pid: sb.livePid(), transcript: sb.path("~/gone/rollout-gone.jsonl") });
  sb.record("claudeapp", { agent: "codex", pid: underClaudeApp });
  for (const id of ["term", "gone", "claudeapp"]) {
    expect(await focus(sb, id)).toMatchObject({ result: "focused", pid: tui.pid, reason: "only-candidate" });
  }
  expect(sb.fakeCalls("osascript")).toHaveLength(3);
});
