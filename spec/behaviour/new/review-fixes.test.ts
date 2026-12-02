// NEW (NOM-282): the 2.5.5 code review's findings on the Rust engine. Each case pins one: the OpenCode bridge's
// `send` and a Claude hook facing a retired Codex row both refuse another agent's session, a provisional's end
// clears the relay's last ts from either of the record's stamps, and a hook input nested past serde's limit
// that repeats a key is still read. (The unopenable lock is BS-NEW-2824 in tr/session-locks.test.ts, beside its
// helpers.)
import { expect } from "bun:test";
import { PLUGIN_VERSION, type Sandbox, spec } from "../../harness";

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
