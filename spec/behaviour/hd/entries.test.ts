// HD: entries — cc-permission / codex-permission as processes: usage, the answered hold's exact line, and a
// line too big for one pipe buffer still arriving whole.
import { expect } from "bun:test";
import { spec, TEST_PAIRING } from "../../harness";

const bashInput = (sb: { path(p: string): string }) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
});

spec("BS-HD-01", "--check prints the usage line and writes nothing", async (sb) => {
  const before = sb.ls();
  const claude = await sb.run("cc-permission", { args: ["--check"] });
  const codex = await sb.run("codex-permission", { args: ["--check"] });

  expect(claude.exitCode).toBe(0);
  expect(claude.stdout).toBe("usage: cc-permission [off|on|status]  — PermissionRequest hook; off/on/status toggle the local no-hold escape hatch (pause/resume remote approvals on this computer)\n");
  expect(codex.exitCode).toBe(0);
  expect(codex.stdout).toBe("usage: codex-permission [off|on|status]  — Codex PermissionRequest hook; off/on/status toggle the local no-hold escape hatch (pause/resume remote approvals on this computer — shared with Claude Code)\n");
  expect(sb.ls()).toEqual(before);
});

spec("BS-HD-21", "an Allow from the phone prints the exact decision line (Claude and Codex)", async (sb) => {
  const lines: Record<string, string> = {
    "cc-permission": '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n',
    "codex-permission": '{"continue":true,"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n',
  };
  // Codex holds only when the turn's rollout positively says a person reviews (approval_policy untrusted).
  const rollout = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1" } },
    { type: "turn_context", payload: { turn_id: "t1", approval_policy: "untrusted" } },
  ]);
  const inputs: Record<string, object> = {
    "cc-permission": bashInput(sb),
    "codex-permission": { ...bashInput(sb), session_id: "c1", turn_id: "t1", transcript_path: rollout },
  };
  for (const [entry, line] of Object.entries(lines)) {
    const polled = sb.relay.find("GET /v1/cc/decision/:id").length;
    const hold = sb.start(entry, { stdin: inputs[entry], env: { NOMO_HOLD_POLL_MS: "100" } });
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: polled + 1 }); // at least one pending poll first
    const [post] = sb.relay.find("POST /v1/cc/decision").slice(-1);
    sb.relay.answer(post!.json.requestId, await sb.phone.answer({ requestId: post!.json.requestId, decision: "allow" }));
    const r = await hold.done;

    expect(r.exitCode).toBe(0);
    expect(r.stdout).toBe(line);
  }
  const polls = sb.relay.find("GET /v1/cc/decision/:id");
  expect(polls.length).toBeGreaterThanOrEqual(4);
  for (const p of polls) {
    expect(p.headers).toMatchObject({ "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret, "x-cc-version": expect.any(String) });
    expect(p.headers["content-type"]).toBeUndefined();
  }
  // Every poll is bracketed in the trace: poll-begin {seq, budgetMs} … poll-end {seq, outcome, ms}.
  const trace = sb.trace(undefined, "permission-trace.log").filter((t) => t.event === "poll-begin" || t.event === "poll-end");
  expect(trace.length).toBe(polls.length * 2);
  for (let i = 0; i < trace.length; i += 2) {
    expect(trace[i]).toMatchObject({ event: "poll-begin", seq: expect.any(Number), budgetMs: expect.any(Number) });
    expect(trace[i + 1]).toMatchObject({ event: "poll-end", seq: trace[i]!.seq, outcome: "ok", ms: expect.any(Number) });
  }
});

spec("BS-HD-47", "a decision line far bigger than a pipe buffer reaches a slow reader whole", { timeoutMs: 40_000 }, async (sb) => {
  const plan = `# Plan\n${"- step that does one careful thing\n".repeat(6200)}`.slice(0, 200_000);
  const input = { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "ExitPlanMode", tool_input: { plan }, permission_mode: "plan" };
  // The entry's own command line, exactly as the harness starts it, so this works for any engine.
  const argv = (await sb.run("cc-permission", { args: ["--check"] })).argv.slice(0, -1);
  const gate = sb.path("~/reader-may-read");
  const code = sb.path("~/hook-exit-code");
  // The reader does not touch the pipe until the hook has had every chance to exit early.
  const pipeline = sb.exec(["/bin/sh", "-c", `{ "$@"; echo $? > '${code}'; } | { while [ ! -e '${gate}' ]; do sleep 0.05; done; cat; }`, "sh", ...argv], {
    stdin: input, env: { NOMO_HOLD_POLL_MS: "100" }, timeoutMs: 30_000,
  });
  const post = await sb.phone.answerNextDecision({ decision: "allow" });
  await sb.waitFor(() => sb.relay.find(`GET /v1/cc/decision/${post.requestId}`).some((r) => (r.reply as any)?.status === "answered"), { what: "the answered poll" });
  // A hook that does not wait for its write is gone well inside this pause (the TS entry's flush bound
  // is 1 s, so the reader stays comfortably under it).
  await Bun.sleep(400);
  sb.write(gate, "");
  const r = await pipeline;

  expect(sb.file(code).text.trim()).toBe("0");
  expect(r.stdout.endsWith("}\n")).toBe(true);
  expect(r.stdout.indexOf("\n")).toBe(r.stdout.length - 1);
  expect(Buffer.byteLength(r.stdout)).toBeGreaterThan(65_536);
  const decision = JSON.parse(r.stdout).hookSpecificOutput.decision;
  expect(decision.behavior).toBe("allow");
  expect(decision.updatedInput.plan).toBe(plan);
});
