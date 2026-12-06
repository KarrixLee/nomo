// AD: Codex turn state and rollout location — a discovered TUI is working only while its rollout shows an
// open turn; the rollout is found by the TUI's cwd. Real processes with real ttys and cwds (no fake ps/lsof).
import { expect } from "bun:test";
import { realpathSync, utimesSync } from "node:fs";
import { spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const event = (type: string, extra: object = {}) => ({ type: "event_msg", payload: { type, ...extra } });

spec("BS-AD-21", "discovery: only interactive codex TUIs, idle/working from the cwd's newest rollout, and a hook reconciles the provisional away", async (sb) => {
  const done = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/proj") });
  const busy = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/busy") });
  const bare = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/bare") });
  const exec = await sb.tty("codex exec x", { cwd: sb.path("~/w/proj") });
  const daemon = sb.liveProcess("codex app-server"); // no controlling tty
  const rollout = (id: string, dir: string, tail: object[], date?: Date) => sb.codexRollout(id, [
    { type: "session_meta", payload: { id, cwd: realpathSync(sb.path(dir)) } }, event("task_started", { turn_id: "t1" }), ...tail,
  ], date);
  const yesterday = new Date(Date.now() - 86_400_000);
  utimesSync(rollout("old", "~/w/proj", [], yesterday), yesterday, yesterday); // an older open turn, same cwd: loses
  rollout("r-done", "~/w/proj", [event("task_complete", { turn_id: "t1" })]);
  rollout("r-busy", "~/w/busy", [event("token_count", { info: null })]);
  await sb.helper.sweepOnce({ env: quiet });

  const post = (pid: number) => sb.relay.find("POST /v1/cc/event").filter((q) => q.json.sessionId === `codex-pid-${pid}`);
  for (const [tui, op, status, label] of [[done, "done", "done", "proj"], [busy, "start", "working", "busy"], [bare, "done", "done", "bare"]] as const) {
    const [p, ...restated] = post(tui.pid); // a working provisional may be restated (same op) right away
    expect([p, ...restated].map((q) => q!.json.op)).toEqual([op, ...restated.map(() => op)]);
    expect(await sb.phone.open(p!.json.blob)).toMatchObject({ status, title: label, label, agent: "codex" });
  }
  expect(post(exec.pid)).toEqual([]);
  expect(post(daemon.pid)).toEqual([]);

  // The real hook fires from the TUI: its own reconcile ends the provisional and deletes it. (The
  // provisional's pid is pointed at the hook's parent: a sandbox cannot run a hook under the pty process.)
  const id = `codex-pid-${done.pid}`;
  const hook = sb.start("codex-status", { parentArgv: "codex", keepStdinOpen: true, env: { NOMO_OUTBOX: "0" } });
  sb.write(`sessions/${id}.json`, { ...sb.file(`sessions/${id}.json`).json<object>(), pid: hook.ppid });
  const transcript = sb.codexRollout("real1", [{ type: "session_meta", payload: { id: "real1" } }, event("user_message", { message: "Hi" })]);
  hook.stdin!.write(JSON.stringify({ session_id: "real1", hook_event_name: "UserPromptSubmit", turn_id: "t1", prompt: "Hi", cwd: "/nonexistent/proj", transcript_path: transcript }));
  hook.stdin!.end();
  await hook.done;

  const [end, ...moreEnds] = post(done.pid).filter((q) => q.json.op === "end");
  expect(moreEnds).toEqual([]);
  expect(end!.json).toMatchObject({ op: "end" });
  expect(end!.json).not.toHaveProperty("blob");
  expect(sb.file(`sessions/${id}.json`).exists).toBe(false);
  expect(sb.relay.events().some((e) => e.sessionId === "real1")).toBe(true);
});
