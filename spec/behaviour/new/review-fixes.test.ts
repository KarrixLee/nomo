// NEW (NOM-282): the 2.5.5 code review's findings on the Rust engine. Each case pins one: the OpenCode bridge's
// `send` and a Claude hook facing a retired Codex row both refuse another agent's session, a provisional's end
// clears the relay's last ts from either of the record's stamps, and a hook input nested past serde's limit
// that repeats a key is still read. (The unopenable lock is BS-NEW-2824 in tr/session-locks.test.ts, beside its
// helpers.)
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, type Sandbox, spec } from "../../harness";

const events = (sb: Sandbox, sid: string) => sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === sid);

/** A bridge with a writable stdin (as in opencode-bridge-protocol.test.ts); its stdout is read once it exits. */
function bridge(sb: Sandbox) {
  const proc = sb.start("opencode-bridge", { keepStdinOpen: true, timeoutMs: 60_000 });
  return {
    say: (m: Record<string, unknown>) => proc.stdin!.write(`${JSON.stringify(m)}\n`),
    lines: async () => {
      proc.stdin!.end();
      const r = await proc.done;
      expect([r.exitCode, r.stderr]).toEqual([0, ""]);
      return r.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l) as Record<string, unknown>);
    },
  };
}

spec("BS-NEW-2821", "NOM-282: the OpenCode bridge's send and a Claude hook facing a retired Codex row never take over another agent's session: refused, nothing sent, the record untouched (its end deletes nothing)", { entries: ["opencode-bridge", "cc-status"], env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const row = { pid: sb.livePid(), machine: "Test Mac", label: "p", ts: Date.now() - 5000, op: "update", prio: 0, lastEvent: "working" };
  sb.write("sessions/ses_cc.json", { ...row, title: "Claude work" }); // Claude's (no agent key)
  sb.write("sessions/ses_cx.json", { ...row, agent: "codex", title: "Codex work" });
  // A Codex retired-owner marker: a Codex hook may rebuild it, a Claude hook may not.
  sb.write("sessions/sr.json", { ...row, agent: "codex", retiredAt: Date.now() - 1000 });
  const before = Object.fromEntries(["ses_cc", "ses_cx", "sr"].map((s) => [s, sb.file(`sessions/${s}.json`).text]));

  const b = bridge(sb);
  b.say({ type: "hello", id: 1, proto: 1, pid: 4242, ppid: 4241, version: PLUGIN_VERSION });
  let id = 2;
  for (const sid of ["ses_cc", "ses_cx"]) {
    for (const [op, status] of [["start", "working"], ["update", "working"], ["end", "done"]]) {
      b.say({ type: "send", id: id++, frame: { sessionId: sid, op, prio: 0, status, title: "Work", startedAt: 1700000000000 } });
    }
  }
  b.say({ type: "send", id: id, frame: { sessionId: "ses_oc", op: "start", prio: 0, status: "working", title: "Work", startedAt: 1700000000000 } });
  const lines = await b.lines();
  for (let n = 2; n < id; n++) expect(lines.find((l) => l.id === n)).toEqual({ id: n, delivered: false, sealed: false });
  // Control: the bridge's own session is still sent.
  expect(lines.find((l) => l.id === id)).toEqual({ id, delivered: true, sealed: true });

  for (const hook_event_name of ["UserPromptSubmit", "Stop", "SessionEnd"]) {
    const r = await sb.run("cc-status", { stdin: { session_id: "sr", hook_event_name, prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });
    expect([hook_event_name, r.exitCode, r.stdout]).toEqual([hook_event_name, 0, ""]);
  }
  for (const sid of ["ses_cc", "ses_cx", "sr"]) {
    expect([sid, sb.file(`sessions/${sid}.json`).text]).toEqual([sid, before[sid]]);
    expect([sid, events(sb, sid)]).toEqual([sid, []]);
  }
  expect(events(sb, "ses_oc")).toHaveLength(1);
});

spec("BS-NEW-2823", "NOM-282: a provisional's end clears the later of the record's ts and lastEnvTs, so a clock that stepped back still deletes its row", { entries: ["codex-status"], env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const sentinel = `codex-pid-${sb.parentPid}`;
  const start = Date.now() + 60_000;
  const sealed = start + 60_000; // a frame stamped after the start: the relay's last ts is this one
  sb.write(`sessions/${sentinel}.json`, { pid: sb.parentPid, machine: "Test Mac", label: "p", ts: start, transcript: "", lastEvent: "working", sentDone: false, op: "start", prio: 0, agent: "codex", provisional: true, lastEnvTs: sealed });
  sb.relay.sessions.set(sentinel, { lastTs: sealed, ended: false });
  sb.record("c1", { agent: "codex" });
  await sb.run("codex-status", { stdin: { session_id: "c1", turn_id: "t1", hook_event_name: "PreToolUse", tool_name: "shell", cwd: "/tmp/p", transcript_path: "" } });

  const [end] = sb.relay.events().filter((e) => e.sessionId === sentinel);
  expectJson(end, { v: 2, sessionId: sentinel, op: "end", prio: 0, ts: sealed + 1 });
  expect(sb.relay.sessions.has(sentinel)).toBe(false);
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(false);
});

spec("BS-NEW-2825", "NOM-282: a hook input nested past serde's 128 levels that repeats a key is still read (the last value wins), up to 512 levels", { entries: ["cc-permission"] }, async (sb) => {
  sb.relay.holds = false;
  sb.record("s1", { ts: Date.now() - 10 * 60_000 });
  const nested = (levels: number) => `${'{"a":'.repeat(levels)}"x"${"}".repeat(levels)}`;
  // Written by hand: JSON.stringify cannot repeat a key. The document nests 2 + 300 levels.
  const stdin = `{"session_id":"s1","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_name":"mcp__db__query","tool_input":{"q":${nested(300)}},"permission_mode":"default","transcript_path":${JSON.stringify(sb.path("~/t.jsonl"))}}`;
  const r = await sb.run("cc-permission", { stdin, env: { NOMO_HOLD_POLL_MS: "100" } });
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  const posts = sb.relay.find("POST /v1/cc/decision");
  expect(posts).toHaveLength(1);
  expect(JSON.parse(await sb.phone.openText(posts[0]!.json.blob))).toMatchObject({ status: "decisionPending", permissionToolName: "mcp__db__query" });
});
