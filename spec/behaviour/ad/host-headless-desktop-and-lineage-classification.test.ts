// AD: Host, headless, desktop and lineage classification — which Claude hooks may create a phone row.
// Who launched the hook is a real process chain (`parentArgv`); the engine reads it from the system.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { spec, type Sandbox } from "../../harness";

const direct = { env: { NOMO_OUTBOX: "0" } };
const hook = (session_id: string, extra: Record<string, unknown> = {}) =>
  ({ session_id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "", ...extra });
const start = (session_id: string, source = "startup") =>
  ({ session_id, hook_event_name: "SessionStart", source, cwd: "/tmp/p", transcript_path: "" });

/** Nothing reached the phone or the disk for `id`. */
function expectSilent(sb: Sandbox, id: string): void {
  expect(sb.file(`sessions/${id}.json`).exists).toBe(false);
  expect(sb.relay.events().filter((e) => e.sessionId === id)).toEqual([]);
}
/** `id` became a row: a record and at least one event. */
function expectMirrored(sb: Sandbox, id: string): void {
  expect(sb.file(`sessions/${id}.json`).exists).toBe(true);
  expect(sb.relay.events().filter((e) => e.sessionId === id).length).toBeGreaterThan(0);
}
const guards = (sb: Sandbox, id: string) => sb.trace("suppress").filter((t) => t.sessionId === id).map((t) => t.guard);

const UUID = "0b5e8d1c-3f2a-4c6b-9d7e-1a2b3c4d5e6f";
const BUNDLED = "/Users/u/Library/Application Support/Claude/claude-code/2.1.300/claude.app/Contents/MacOS/claude";
const DESKTOP_ARGS = "--output-format stream-json --plugin-dir /x/claude-mem/13.1";

spec("BS-AD-13", "a hook launched headless (-p, claude-mem worker, a ring off headless claude) creates no row; a ring off interactive claude does", direct, async (sb) => {
  const headless: [string, string | string[]][] = [
    ["print", "claude -p hi"],
    ["claude-mem", ["node /u/.claude/plugins/marketplaces/thedotmack/claude-mem/scripts/worker-service.cjs", "claude"]],
    ["ring-headless", ["claude -p x", "/u/.local/bin/claude --bg-spare"]],
  ];
  for (const [id, parentArgv] of headless) {
    const r = await sb.run("cc-status", { stdin: hook(id), parentArgv });
    expect(r.exitCode).toBe(0);
    expectSilent(sb, id);
    expect(guards(sb, id)).toEqual(["claude-headless-invocation"]);
  }

  // Since 2.1.296 an interactive session's own daemon runs its hooks in this ring: that is the session.
  await sb.run("cc-status", { stdin: hook("ring-interactive"), parentArgv: ["claude", "/u/.local/bin/claude --bg-spare"] });
  expectMirrored(sb, "ring-interactive");
  expect(guards(sb, "ring-interactive")).toEqual([]);
});

spec("BS-AD-14", "a Claude desktop window mirrors once a prompt arrives; its headless-shaped argv alone is suppressed", direct, async (sb) => {
  // CLAUDE_CODE_ENTRYPOINT=claude-desktop: SessionStart waits, the first prompt creates the row.
  const desktop = { CLAUDE_CODE_ENTRYPOINT: "claude-desktop" };
  await sb.run("cc-status", { stdin: start("env"), parentArgv: `claude ${DESKTOP_ARGS}`, env: desktop });
  expectSilent(sb, "env");
  expect(guards(sb, "env")).toEqual(["claude-desktop-no-prompt"]);
  await sb.run("cc-status", { stdin: hook("env"), parentArgv: `claude ${DESKTOP_ARGS}`, env: desktop });
  expectMirrored(sb, "env");

  // The same argv without the entrypoint and without the path anchors is a headless observer run.
  await sb.run("cc-status", { stdin: hook("bare"), parentArgv: `claude ${DESKTOP_ARGS}` });
  expectSilent(sb, "bare");
  expect(guards(sb, "bare")).toEqual(["claude-headless-invocation"]);

  // Both anchors (bundled binary as the invoker, the disclaimer launcher above it) are enough on their own.
  await sb.run("cc-status", {
    stdin: hook("anchors"),
    parentArgv: ["/Applications/Claude.app/Contents/Helpers/disclaimer claude", `${BUNDLED} ${DESKTOP_ARGS}`],
  });
  expectMirrored(sb, "anchors");
});

spec("BS-AD-15", "a Claude hook running inside Cursor (CURSOR_VERSION present, or cursor_version in stdin) exits silently", direct, async (sb) => {
  const runs: [string, Record<string, unknown>, Record<string, string>][] = [
    ["cc-status", hook("env"), { CURSOR_VERSION: "" }],
    ["cc-status", hook("payload", { cursor_version: "1" }), {}],
    ["cc-permission", { ...hook("perm"), hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "ls" } }, { CURSOR_VERSION: "" }],
  ];
  for (const [entry, stdin, env] of runs) {
    const r = await sb.run(entry, { stdin, env });
    expect(r.exitCode).toBe(0);
    expect(r.stdout).toBe("");
  }
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.file("last-hook-claude").exists).toBe(false);
});

spec("BS-AD-16", "under DEVIN_PROJECT_DIR a payload without transcript_path is Devin's (silent); with it, a real Claude (mirrored)", { env: { NOMO_OUTBOX: "0", DEVIN_PROJECT_DIR: "/w" } }, async (sb) => {
  const { transcript_path: _, ...devinShaped } = hook("devin");
  const r = await sb.run("cc-status", { stdin: devinShaped });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.relay.requests).toEqual([]);
  expectSilent(sb, "devin");

  await sb.run("cc-status", { stdin: hook("claude") });
  expectMirrored(sb, "claude");
});

spec("BS-AD-19", "/clear on the same pid retires the newest Claude row on that pid, never another agent's", direct, async (sb) => {
  // The hook's parent (the `claude` TUI) is pid P: start it first, write the rows on P, then send stdin.
  const proc = sb.start("cc-status", { parentArgv: "claude", keepStdinOpen: true });
  const P = proc.ppid;
  sb.record("X", { pid: P, ts: Date.now() - 2000 });
  sb.record("W", { pid: P, ts: Date.now() - 1000 });
  sb.record("O", { pid: P, ts: Date.now(), agent: "opencode" });
  proc.stdin!.write(JSON.stringify(start("Y", "clear")));
  proc.stdin!.end();
  expect((await proc.done).exitCode).toBe(0);

  const ends = sb.relay.find("POST /v1/cc/event").filter((q) => q.json.op === "end");
  expect(ends.map((q) => q.json)).toEqual([{ v: 2, sessionId: "W", op: "end", prio: 0, ts: expect.any(Number) }]);
  expect(sb.file("sessions/W.json").exists).toBe(false);
  expect(sb.file("sessions/X.json").exists).toBe(true);
  expect(sb.file("sessions/O.json").exists).toBe(true);
  expect(sb.trace("retire")).toEqual([expect.objectContaining({ sessionId: "W", source: "clear" })]);
});

spec("BS-AD-20", "a daemon fork replay (--fork-session --resume <uuid>.jsonl --reply-on-resume) reuses the tracked predecessor; otherwise it is headless", direct, async (sb) => {
  sb.record(UUID, { title: "Old" });
  await sb.run("cc-status", { stdin: start("N"), parentArgv: `claude --fork-session --resume "/a b/${UUID}.jsonl" --reply-on-resume` });
  expect(sb.file("sessions/N.json").exists).toBe(false);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual([UUID]);
  expect(sb.trace("suppress")).toEqual([expect.objectContaining({ sessionId: "N", guard: "claude-fork-reemission", predecessorSessionId: UUID })]);

  // No lineage: a non-.jsonl path or a non-UUID name. The replay daemon is still headless.
  for (const [id, resume] of [["txt", `/a/${UUID}.txt`], ["name", "/a/notes.jsonl"]]) {
    await sb.run("cc-status", { stdin: start(id), parentArgv: `claude --fork-session --resume ${resume} --reply-on-resume` });
    expectSilent(sb, id);
    expect(guards(sb, id)).toEqual(["claude-headless-invocation"]);
  }
  // …and so is the replay daemon when the predecessor is not tracked.
  rmSync(sb.path(`sessions/${UUID}.json`));
  await sb.run("cc-status", { stdin: start("untracked"), parentArgv: `claude --fork-session --resume /a/${UUID}.jsonl --reply-on-resume` });
  expectSilent(sb, "untracked");
  expect(guards(sb, "untracked")).toEqual(["claude-headless-invocation"]);
  expect(sb.relay.events()).toHaveLength(1);
});
