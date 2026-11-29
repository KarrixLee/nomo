// HK: Session record (trackSessionAt) — the 0600 record rebuilt whole on every event, in the facts §1
// key order, and the pessimistic done-delivery marker.
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };

spec("BS-HK-45", "the record is 0600, in the frozen key order, stamped with the pairing and version, and rebuilt whole", opts, async (sb) => {
  const repo = sb.write("~/repo/.git/HEAD", "ref: refs/heads/main\n").replace(/\/\.git\/HEAD$/, "");
  const transcript = sb.claudeTranscript([
    { type: "user", timestamp: "2026-07-07T16:14:10.165Z", message: { role: "user", content: "hi" } },
    { type: "ai-title", aiTitle: "Fix the parser" },
    { type: "assistant", message: { role: "assistant", model: "claude-test-1", content: [] } },
  ]);
  const ups = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: repo, transcript_path: transcript };
  await sb.run("cc-status", { stdin: ups });

  const file = sb.file("sessions/s1.json");
  expect(file.mode).toBe("0600");
  const rec = file.json();
  expectJson(rec, {
    pid: sb.parentPid, machine: "Test Mac", label: "repo", folderKey: expect.stringMatching(/^[0-9a-f]{12}$/), cwd: repo, gitDir: `${repo}/.git`,
    ts: expect.any(Number), transcript, lastEvent: "working", sentDone: false, op: "update", prio: 0, blob: sb.relay.events()[0].blob,
    pluginVersion: PLUGIN_VERSION, sessionStartedAt: 1783440850165, turnStartedAt: expect.any(Number), title: "Fix the parser",
    model: "claude-test-1", pairingId: TEST_PAIRING.pairingId,
    origin: { hook_event_name: "UserPromptSubmit", cwd: repo, ppid: sb.parentPid, ppid_command: expect.any(String) },
    lastEnvTs: sb.relay.events()[0].ts,
  });

  // Markers other writers patched in (and keys this build does not know) are dropped by the next rewrite.
  sb.write("sessions/s1.json", { ...rec, updatePending: true, permissionDetailFull: "x", attentionStalledAt: 1, someFutureKey: 1 });
  await sb.run("cc-status", { stdin: { ...ups, hook_event_name: "PreToolUse", tool_name: "Bash", transcript_path: "" } });
  const next = sb.file("sessions/s1.json").json();
  for (const k of ["updatePending", "permissionDetailFull", "attentionStalledAt", "someFutureKey"]) expect(next).not.toHaveProperty(k);
  expect(next).toMatchObject({ title: "Fix the parser", model: "claude-test-1", sessionStartedAt: 1783440850165, turnStartedAt: rec.turnStartedAt, origin: rec.origin });

  // A Codex record fills the agent, turnId and dbg slots.
  const rollout = sb.codexRollout("c1", [
    { timestamp: "2026-07-07T16:14:10.165Z", type: "session_meta", payload: { id: "c1", cwd: "/tmp/p" } },
    { type: "event_msg", payload: { type: "user_message", message: "Fix the parser" } },
  ]);
  await sb.run("codex-status", { stdin: { session_id: "c1", turn_id: "t1", model: "gpt-5-codex", hook_event_name: "PreToolUse", tool_name: "shell", cwd: "/tmp/p", transcript_path: rollout } });
  expectJson(sb.file("sessions/c1.json").json(), {
    pid: sb.parentPid, machine: "Test Mac", label: "p", folderKey: expect.any(String), cwd: "/tmp/p", ts: expect.any(Number), transcript: rollout,
    lastEvent: "working", sentDone: false, op: "update", prio: 0, blob: expect.any(String), agent: "codex", pluginVersion: PLUGIN_VERSION,
    sessionStartedAt: 1783440850165, turnId: "t1", title: "Fix the parser", model: "gpt-5-codex", pairingId: TEST_PAIRING.pairingId,
    dbg: expect.stringMatching(/ ev:pretooluse cls:working mk:0 dq:na\(na\) ttl:- by:h$/), origin: expect.any(Object), lastEnvTs: expect.any(Number),
  });
});

spec("BS-HK-46", "a done is marked donePending until a 2xx confirms it; 500, 404 and a refused connection leave the debt", opts, async (sb) => {
  const stop = { session_id: "s1", hook_event_name: "Stop", cwd: "/tmp/p", transcript_path: "" };
  const runStop = async (sb: Sandbox) => {
    sb.record("s1");
    await sb.run("cc-status", { stdin: stop });
    return sb.file("sessions/s1.json").json();
  };

  const ok = await runStop(sb);
  expect(ok).toMatchObject({ op: "done", sentDone: true, lastEvent: "done" });
  expect(ok).not.toHaveProperty("donePending");

  for (const status of [500, 404]) {
    sb.relay.on("POST /v1/cc/event", { status, json: { error: "x" } });
    expect(await runStop(sb)).toMatchObject({ sentDone: true, donePending: true });
  }
  await sb.relay.stop();
  expect(await runStop(sb)).toMatchObject({ sentDone: true, donePending: true });
});
