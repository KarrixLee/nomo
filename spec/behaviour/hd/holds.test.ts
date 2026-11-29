// HD: approval holds — entries, the approvals switch, and a hold answered from the phone.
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

spec("BS-HD-02", "off / status / on / status toggle the no-hold flag with the exact sentences", { paired: false }, async (sb) => {
  for (const entry of ["cc-permission", "codex-permission"]) {
    const off = await sb.run(entry, { args: ["off"] });
    expect(off.stdout).toBe("Remote approvals are OFF for this computer — Claude Code permission prompts will appear in the terminal as usual (your phone is not asked).\n");
    expect(sb.file("no-hold")).toMatchObject({ mode: "0600", size: 0 });
    expect((await sb.run(entry, { args: ["status"] })).stdout).toBe("Remote approvals: OFF (paused locally) — permission prompts appear in the terminal. Run `on` to resume.\n");

    const on = await sb.run(entry, { args: ["on"] });
    expect(on.stdout).toBe("Remote approvals are ON for this computer — when a session is on your phone's Live Activity, its permission prompts are sent to the phone to Allow or Deny.\n");
    expect(sb.file("no-hold").exists).toBe(false);
    expect((await sb.run(entry, { args: ["status"] })).stdout).toBe("Remote approvals: ON — permission prompts for phone-attached sessions are sent to your phone. Run `off` to pause them here.\n");
  }
  expect(sb.runs.every((r) => r.exitCode === 0)).toBe(true);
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
  let n = 0;
  for (const [entry, line] of Object.entries(lines)) {
    const hold = sb.start(entry, { stdin: inputs[entry], env: { NOMO_HOLD_POLL_MS: "100" } });
    await sb.phone.answerNextDecision({ decision: "allow" }, { count: ++n });
    const r = await hold.done;

    expect(r.exitCode).toBe(0);
    expect(r.stdout).toBe(line);
  }
  const polls = sb.relay.find("GET /v1/cc/decision/:id");
  expect(polls.length).toBeGreaterThanOrEqual(2);
  for (const p of polls) {
    expect(p.headers).toMatchObject({ "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret });
  }
});
