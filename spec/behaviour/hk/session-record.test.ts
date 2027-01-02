// HK: Session record (trackSessionAt) — the 0600 record rebuilt whole on every event, in the facts §1
// key order, and the pessimistic done-delivery marker.
import { expect } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { entryArgv, expectJson, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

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
    // Asked once a turn and kept here: this rollout has no turn context, and "unknown" is never sent.
    approvals: "unknown",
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

/** Every file under `dir` (recursively) whose text contains `needle`. */
function filesContaining(dir: string, needle: string): string[] {
  return readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((e) => e.isFile())
    .map((e) => join(e.parentPath, e.name))
    .filter((p) => readFileSync(p, "utf8").includes(needle));
}

spec("BS-HK-70", "no raw command line reaches disk: the parent's argv and a secret ps shows in it land redacted in the record and the trace", opts, async (sb) => {
  const SECRET = "hunter2-nom242-probe";
  const ups = (sid: string) => ({ session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });
  const created = (sid: string) => sb.trace("create").find((t) => t.sessionId === sid);

  // A parent whose argv carries values: only the executable and the classifier words survive.
  await sb.run("cc-status", { stdin: ups("s1"), parentArgv: `/opt/homebrew/bin/claude --api-key sk-live-${SECRET} --model opus fix-the-bug` });
  expect(sb.file("sessions/s1.json").json().origin.ppid_command).toBe("/opt/homebrew/bin/claude ‹…›");
  expect(created("s1")?.origin.ppid_command).toBe("/opt/homebrew/bin/claude ‹…›");

  // The real leak: a parent `sh` with an EMPTY argv[0] whose first environment variable is the secret
  // (macOS ps then prints that variable as an argument). `; :` keeps sh from exec-ing the hook in its
  // place, so the hook's parent really is that sh.
  const env = { HOME: sb.home, PATH: `${sb.binDir}:/usr/bin:/bin:/usr/sbin:/sbin`, TMPDIR: `${sb.root}/tmp`, LANG: "en_US.UTF-8", TZ: "UTC",
    NOMO_CC_DIR: sb.ccDir, NOMO_WORKER_URL: sb.relay.url, NOMO_SKIP_WATCHDOG: "1", NOMO_OUTBOX: "0", NOMO_NO_OPEN: "1", CLAUDE_CODE_ENTRYPOINT: "cli" };
  const hook = entryArgv("cc-status").map((a) => `'${a}'`).join(" ");
  const script = `/usr/bin/env ${Object.entries(env).map(([k, v]) => `${k}='${v}'`).join(" ")} ${hook}; :`;
  const r = await sb.exec(["/usr/bin/env", "-i", `NOMO_SECRET_PROBE=${SECRET}`, "/usr/bin/perl", "-e", "exec {'/bin/sh'} '', '-c', $ARGV[0]", script], { stdin: ups("s2") });
  expect(r.exitCode).toBe(0);
  const ppid = sb.file("sessions/s2.json").json().origin.ppid_command;
  expect(ppid).toBe("‹…›"); // ps shows that sh as `-c <script> NOMO_SECRET_PROBE=…`: nothing of it is kept
  expect(created("s2")?.origin.ppid_command).toBe(ppid);
  expect(filesContaining(sb.ccDir, SECRET)).toEqual([]);
});

spec("BS-HK-71", "a raw command line an older plugin left behind is scrubbed: the record on its next hook write, the trace once per helper start", opts, async (sb) => {
  const SECRET = "hunter2-nom242-legacy";
  const raw = `9 NOMO_SECRET_PROBE=${SECRET}`;
  sb.record("s1", { lastEvent: "working", origin: { hook_event_name: "SessionStart", ppid: 9, ppid_command: raw } });
  const unrelated = JSON.stringify({ ts: 1, pid: 1, event: "suppress", sessionId: "a" });
  sb.write("session-trace.log", [
    unrelated,
    JSON.stringify({ ts: 2, pid: 1, event: "create", sessionId: "s1", origin: { hook_event_name: "SessionStart", ppid: 9, ppid_command: raw } }),
    `{"ts":3,"event":"create","origin":{"ppid_command":"${SECRET}`, // a torn line
    "",
  ].join("\n"));

  await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: {}, cwd: "/tmp/p", transcript_path: "" } });
  expect(sb.file("sessions/s1.json").json().origin).toEqual({ hook_event_name: "SessionStart", ppid: 9, ppid_command: "‹…›" });

  await sb.helper.sweepOnce({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } });
  const lines = sb.file("session-trace.log").text.split("\n").filter(Boolean);
  expect(lines[0]).toBe(unrelated);
  expect(lines.map((l) => JSON.parse(l)).find((t) => t.ts === 2)?.origin).toEqual({ hook_event_name: "SessionStart", ppid: 9, ppid_command: "‹…›" });
  expect(filesContaining(sb.ccDir, SECRET)).toEqual([]);
  expect(sb.file("session-trace.log").mode).toBe("0600");
});
