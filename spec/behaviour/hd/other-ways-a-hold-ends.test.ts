// HD: other ways a hold ends — answered at the Mac, or the hook killed by a signal.
import { expect } from "bun:test";
import { appendFileSync } from "node:fs";
import { spec, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const bashInput = (sb: Sandbox) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
});
const attentionRecord = (sb: Sandbox) => sb.record("s1", { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 10 * 60_000 });

spec("BS-HD-34", "a question answered in the terminal retires the phone card: no stdout, a resolve POST, the row back to working", async (sb) => {
  const questions = [{ question: "Which one?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "" }, { label: "B", description: "" }] }];
  const toolUse = { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_1", name: "AskUserQuestion", input: { questions } }] } };
  const toolResult = { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_1", content: "User answered: A" }] } };
  const input = (transcript: string) => ({
    session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "AskUserQuestion", tool_input: { questions },
    permission_mode: "default", transcript_path: transcript,
  });

  attentionRecord(sb);
  const transcript = sb.claudeTranscript([{ type: "user", message: { role: "user", content: "ask me" } }, toolUse], "pending");
  const hold = sb.start("cc-permission", { stdin: input(transcript), env: FAST });
  const post = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: 3 }); // several rounds saw it pending
  const pollsBefore = sb.relay.find("GET /v1/cc/decision/:id").length;
  appendFileSync(transcript, `${JSON.stringify(toolResult)}\n`);
  const r = await hold.done;

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.relay.find("GET /v1/cc/decision/:id").length - pollsBefore).toBeLessThanOrEqual(1); // within one round
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.text)).toEqual([JSON.stringify({ requestId: post.requestId })]);
  const record = sb.file("sessions/s1.json").json();
  expect(record).toMatchObject({ op: "update", prio: 0, lastEvent: "working" });
  expect((await sb.phone.open(record.blob)).status).toBe("working");

  // A transcript that was ALREADY past the question when the hold began never releases it locally.
  const answered = sb.claudeTranscript([toolUse, toolResult], "answered");
  const second = sb.start("cc-permission", { stdin: input(answered), env: FAST });
  const post2 = (await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })).json;
  await sb.waitFor(() => sb.relay.find(`GET /v1/cc/decision/${post2.requestId}`).length >= 5 || null, { what: "five pending rounds" });
  sb.relay.answer(post2.requestId, await sb.phone.answer({ requestId: post2.requestId, decision: "answer", answers: ["B"] }));
  expect(JSON.parse((await second.done).stdout).hookSpecificOutput.decision.updatedInput.answers).toEqual({ "Which one?": "B" });
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
});

spec("BS-HD-45", "SIGTERM mid-hold: exit 0 silently, trace the signal, leave the marker; SIGKILL leaves no exit-event", async (sb) => {
  for (const signal of ["SIGTERM", "SIGKILL"] as const) {
    sb.write("permission-trace.log", "");
    const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: sb.relay.find("GET /v1/cc/decision/:id").length + 2 });
    await sb.waitFor(() => sb.file("sessions/s1.hold").exists || null, { what: "the hold marker" });
    hold.kill(signal);
    const r = await hold.done;

    const mine = sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === hold.pid);
    expect(mine.length).toBeGreaterThan(0); // the hook is the process the harness started (run.sh execs it)
    expect(r.stdout).toBe("");
    expect(sb.file("sessions/s1.hold").exists).toBe(true); // `finally` never ran: the marker stays
    if (signal === "SIGTERM") {
      expect(r.exitCode).toBe(0);
      expect(mine.slice(-2)).toEqual([
        expect.objectContaining({ event: "signal", signal: "SIGTERM" }),
        expect.objectContaining({ event: "exit-event", code: 0 }),
      ]);
    } else {
      expect(r.signal).toBe("SIGKILL");
      expect(mine.some((t) => t.event === "exit-event" || t.event === "signal")).toBe(false);
    }
  }
});
