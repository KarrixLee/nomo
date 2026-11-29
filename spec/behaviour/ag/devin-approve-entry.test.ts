// AG: Devin approve entry (src/entries/devin-approve.ts) — at most one decision line, exit 0; signals end the hold.
import { expect } from "bun:test";
import { spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" } };
const ID = "brawny-shirt";
const exec = (command: string) => ({ hook_event_name: "PermissionRequest", session_id: ID, prompt_id: "p1", tool_name: "exec", tool_input: { command } });

spec("BS-AG-251", "a phone Allow prints exactly {\"decision\":\"approve\"} after a decisionPending card for the shell command", S0, async (sb) => {
  const hold = sb.start("devin-approve", { stdin: exec("rm -rf build") });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor("GET /v1/cc/decision/:id"); // still pending at least once
  sb.relay.answer(post.json.requestId, await sb.phone.answer({ requestId: post.json.requestId, decision: "allow" }));
  const r = await hold.done;

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe('{"decision":"approve"}\n');
  expect(post.json).toMatchObject({ sessionId: ID, op: "update", prio: 1 });
  expect(await sb.phone.open(post.json.blob)).toMatchObject({
    agent: "devin", status: "decisionPending", permissionToolName: "shell", permissionDetail: "rm -rf build", permissionGrant: "exact",
  });
});

spec("BS-AG-262", "unpaired, the approve hook prints nothing and sends nothing", { ...S0, paired: false }, async (sb) => {
  const r = await sb.run("devin-approve", { stdin: exec("rm -rf build") });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-263", "no hold, an expired card, or an unreachable relay all end with no opinion: empty stdout, exit 0", S0, async (sb) => {
  const once = async (what: string) => {
    const r = await sb.run("devin-approve", { stdin: exec("rm -rf build") });
    expect([what, r.exitCode, r.stdout]).toEqual([what, 0, ""]);
  };
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false } });
  await once("hold:false");
  sb.relay.on("POST /v1/cc/decision", () => undefined);
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  await once("expired");
  await sb.relay.stop();
  await once("relay closed");
});

// BS-AG-265 is held back: SIGTERM mid-hold exits at once with no withdraw. permission.ts's trace sink
// (defaultTrace, src/core/permission.ts:777-778) installs its own SIGTERM/SIGHUP handler that traces
// {"event":"signal"} and calls process.exit(0) before the entry's markDevinApprovalTerminated path can end
// the hold and POST /v1/cc/decision/resolve (AG-321). Engine fix: NOM-234 (release/2.5.4); land the case once
// that branch is merged here.

spec("BS-AG-268", "the entry's own cap (shortened by a test seam) ends a hold the phone never answers with no opinion", S0, async (sb) => {
  sb.relay.on("POST /v1/cc/decision", () => undefined); // held, never answered
  for (const env of [{ NOMO_APPROVE_ENTRY_CAP_MS: "1500" }, { NOMO_APPROVE_HOLD_DEADLINE_MS: "1500" }]) {
    const polls = sb.relay.find("GET /v1/cc/decision/:id").length;
    const r = await sb.run("devin-approve", { stdin: exec("rm -rf build"), env });
    expect([Object.keys(env)[0], r.exitCode, r.stdout]).toEqual([Object.keys(env)[0], 0, ""]);
    expect(r.ms).toBeGreaterThanOrEqual(1500);
    expect(r.ms).toBeLessThan(8000);
    expect(sb.relay.find("GET /v1/cc/decision/:id").length).toBeGreaterThan(polls); // it was holding
  }
});
