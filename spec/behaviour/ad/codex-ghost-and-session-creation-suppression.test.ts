// AD: Codex ghost and session-creation suppression — Codex hook ids that must not (yet) become rows.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const direct = { env: { NOMO_OUTBOX: "0" } };
const id = (n: number) => `019a0000-0000-7000-8000-${String(n).padStart(12, "0")}`;
const prompt = (session_id: string, transcript_path = "", text = "Real ask") =>
  ({ session_id, hook_event_name: "UserPromptSubmit", turn_id: "t1", prompt: text, cwd: "/tmp/p", transcript_path });
const meta = (sid: string, payload: Record<string, unknown> = {}) => ({ type: "session_meta", payload: { id: sid, cwd: "/tmp/p", ...payload } });
const userMessage = { type: "event_msg", payload: { type: "user_message", message: "Real ask" } };

const rowFor = (sb: Sandbox, sid: string) =>
  sb.file(`sessions/${sid}.json`).exists && sb.relay.events().some((e) => e.sessionId === sid);
const guards = (sb: Sandbox, sid: string) => sb.trace("suppress").filter((t) => t.sessionId === sid).map((t) => [t.guard, t.reason]);

spec("BS-AD-17", "an empty Codex child id on a pid that already owns a real Codex row is a ghost; a provisional owner does not count", direct, async (sb) => {
  /** Run the Codex hook for `child` (empty rollout) as a child of pid P, with `owner` tracked on P. */
  const run = async (child: string, owner: Record<string, unknown>) => {
    const proc = sb.start("codex-status", { parentArgv: "codex", keepStdinOpen: true });
    sb.record(`owner-${child}`, { agent: "codex", ...owner, pid: proc.ppid });
    proc.stdin!.write(JSON.stringify(prompt(child, sb.codexRollout(child, []))));
    proc.stdin!.end();
    expect((await proc.done).exitCode).toBe(0);
  };

  await run(id(1), {});
  expect(sb.file(`sessions/${id(1)}.json`).exists).toBe(false);
  expect(sb.relay.events().filter((e) => e.sessionId === id(1))).toEqual([]);
  expect(guards(sb, id(1))).toEqual([["codex-child-session", "never-tracked empty child id shares a pid with a tracked Codex session"]]);

  await run(id(2), { provisional: true });
  expect(rowFor(sb, id(2))).toBe(true);
  expect(guards(sb, id(2))).toEqual([]);
});

spec("BS-AD-18", "a never-tracked Codex id is held back for subagent, exec, promptless and rollout-less runs, and admitted once evidence appears", direct, async (sb) => {
  // Each hook gets its own `codex` parent, so a row created earlier never shares this hook's pid.
  const hook = (stdin: unknown) => sb.run("codex-status", { stdin, parentArgv: "codex" });
  const held: [string, unknown[], string, string][] = [
    [id(1), [meta(id(1), { source: { subagent: { thread_spawn: { parent_thread_id: "p" } } } }), userMessage], "codex-subagent-rollout", "session_meta.source is a subagent variant"],
    [id(2), [meta(id(2), { originator: "codex_exec" }), userMessage], "codex-headless-exec", "session_meta identifies a non-interactive codex exec run"],
  ];
  for (const [sid, lines, guard, reason] of held) {
    await hook(prompt(sid, sb.codexRollout(sid, lines)));
    expect(rowFor(sb, sid)).toBe(false);
    expect(guards(sb, sid)).toEqual([[guard, reason]]);
  }

  // No user_message in the rollout and no prompt yet: deferred, then the first prompt creates the row.
  const promptless = sb.codexRollout(id(3), [meta(id(3))]);
  await hook({ session_id: id(3), hook_event_name: "SessionStart", source: "startup", cwd: "/tmp/p", transcript_path: promptless });
  expect(rowFor(sb, id(3))).toBe(false);
  expect(guards(sb, id(3))).toEqual([["codex-promptless-rollout", "no rollout user_message or UserPromptSubmit prompt yet"]]);
  await hook(prompt(id(3), promptless));
  expect(rowFor(sb, id(3))).toBe(true);

  // A prompt but no transcript path, no file and no rollout-*<id>.jsonl anywhere: an app-server internal job.
  await hook(prompt(id(4)));
  expect(rowFor(sb, id(4))).toBe(false);
  expect(guards(sb, id(4))).toEqual([["codex-internal-no-rollout", "hook prompt exists but no transcript file or rollout can be found"]]);
  sb.codexRollout(id(4), []); // the filename alone is the evidence
  await hook(prompt(id(4)));
  expect(rowFor(sb, id(4))).toBe(true);
});
