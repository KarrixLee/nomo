// HK: Delivery hand-off, provisional reconcile, full-text upload, traces — a Codex hook on the direct
// path ends the watchdog's provisional row for its TUI before its own event.
import { expect } from "bun:test";
import { expectJson, type Sandbox, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };

/** A Codex event for an already-tracked session (so no creation guard is involved). */
function codexEvent(sb: Sandbox, parentArgv?: string) {
  sb.record("c1", { agent: "codex" });
  return sb.run("codex-status", {
    stdin: { session_id: "c1", turn_id: "t1", hook_event_name: "PreToolUse", tool_name: "shell", cwd: "/tmp/p", transcript_path: "" },
    ...(parentArgv ? { parentArgv } : {}),
  });
}
const provisional = (sb: Sandbox, pid: number) =>
  sb.write(`sessions/codex-pid-${pid}.json`, { pid, machine: "Test Mac", label: "p", ts: Date.now(), transcript: "", lastEvent: "working", sentDone: false, op: "start", prio: 0, agent: "codex", provisional: true });

spec("BS-HK-51", "a Codex hook ends its TUI's provisional row first, deleting it only once the end is delivered", { ...opts, entries: ["codex-status"] }, async (sb) => {
  // No parentArgv: the hook's parent — the "TUI" — is the test runner.
  const P = sb.parentPid;
  const sentinel = `codex-pid-${P}`;
  const unrelated = await sb.deadPid();
  provisional(sb, unrelated);

  // A 500 leaves the file: it is the only retry handle. The next hook retries, and a 2xx deletes it.
  sb.relay.on("POST /v1/cc/event", (req) => (req.json?.sessionId === sentinel ? { status: 500, json: { error: "x" } } : undefined));
  provisional(sb, P);
  await codexEvent(sb);
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(true);

  sb.relay.on("POST /v1/cc/event", () => undefined);
  await codexEvent(sb);
  const events = sb.relay.events();
  expectJson(events.at(-2), { v: 2, sessionId: sentinel, op: "end", prio: 0, ts: expect.any(Number) });
  expect(events.at(-1)).toMatchObject({ sessionId: "c1", op: "update" });
  for (const h of ["content-type", "x-cc-pairing", "x-cc-auth", "x-cc-version", "x-cc-approvals"]) expect(sb.relay.find("POST /v1/cc/event").at(-2)!.headers).toHaveProperty(h);
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(false);
  expect(sb.trace("provisional-end").map((t) => t.delivered)).toEqual([false, true]);

  // The unrelated pid's provisional was never touched; a hook with no matching provisional says so.
  expect(sb.file(`sessions/codex-pid-${unrelated}.json`).exists).toBe(true);
  expect(sb.relay.events().filter((e) => e.sessionId === `codex-pid-${unrelated}`)).toEqual([]);
  await codexEvent(sb);
  expect(sb.trace("provisional-miss").at(-1)).toMatchObject({ hookPid: P, provisionals: [`codex-pid-${unrelated}@${unrelated}`] });

  // A wrapper between the TUI and the hook: the provisional's pid is matched up the ancestor chain.
  provisional(sb, P);
  await codexEvent(sb, "sh -c codex-hook");
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(false);

  // A refused connection leaves it too.
  await sb.relay.stop();
  provisional(sb, P);
  await codexEvent(sb);
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(true);
});

spec("BS-HK-2653", "a provisional's end is stamped past its start, so a clock that stepped back still deletes its row", { ...opts, entries: ["codex-status"] }, async (sb) => {
  // The helper posted the provisional's start a minute "ahead": the clock has since stepped back.
  const sentinel = `codex-pid-${sb.parentPid}`;
  const ahead = Date.now() + 60_000;
  sb.write(`sessions/${sentinel}.json`, { pid: sb.parentPid, machine: "Test Mac", label: "p", ts: ahead, transcript: "", lastEvent: "working", sentDone: false, op: "start", prio: 0, agent: "codex", provisional: true });
  sb.relay.sessions.set(sentinel, { lastTs: ahead, ended: false });
  await codexEvent(sb);

  const [end] = sb.relay.events().filter((e) => e.sessionId === sentinel);
  expectJson(end, { v: 2, sessionId: sentinel, op: "end", prio: 0, ts: ahead + 1 });
  expect(sb.relay.sessions.has(sentinel)).toBe(false);
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(false);
});
