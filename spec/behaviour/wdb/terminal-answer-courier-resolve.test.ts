// WDB: a terminal answer's card resolve through the helper's courier. The hook leaves a resolve frame in
// `outbox/` first thing after it sees the answer at the terminal; a live courier claims it (by deleting it)
// and sends the hook's own `POST /v1/cc/decision/resolve`, so the card clears in about a round trip even when
// Claude Code on Windows kills the hook right after a terminal No. Exactly one resolve goes out.
import { expect } from "bun:test";
import { appendFileSync, mkdirSync, rmSync } from "node:fs";
import { spec } from "../../harness";
import type { Sandbox } from "../../harness";

const HELPER_ENV = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "60000" }; // no sweep (so no hold prune) during the case

/** A PermissionRequest hold on a PowerShell call, answered No at the terminal once `localAnswer()` runs. The
 *  hook's wait for the courier is stretched to 3 s (test seam) so a slow runner never loses that race; the
 *  wait ends as soon as the courier claims the frame. */
async function terminalNo(sb: Sandbox, session: string) {
  sb.record(session, { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() });
  const input = { command: "Remove-Item test.txt" };
  const toolUse = { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: `toolu_${session}`, name: "PowerShell", input }] } };
  const denied = { type: "user", message: { role: "user", content: [{ tool_use_id: `toolu_${session}`, type: "tool_result", content: "The user doesn't want to proceed with this tool use.", is_error: true }] } };
  const transcript = sb.claudeTranscript([toolUse], `deny-${session}`);
  const stdin = { session_id: session, hook_event_name: "PermissionRequest", tool_name: "PowerShell", tool_input: input, permission_mode: "default", transcript_path: transcript };
  const decisions = sb.relay.find("POST /v1/cc/decision").length;
  const hold = sb.start("cc-permission", { stdin, env: { NOMO_HOLD_POLL_MS: "100", NOMO_TEST_RESOLVE_GRACE_MS: "3000" }, timeoutMs: 20_000 });
  const posted = await sb.relay.waitFor("POST /v1/cc/decision", { count: decisions + 1 });
  await sb.waitFor(() => sb.relay.find("GET /v1/cc/decision/:id").filter((r) => r.path.endsWith(posted.json.requestId)).length >= 2, { what: "the hold polling" });
  const localAnswer = async (): Promise<Record<string, any>> => {
    appendFileSync(transcript, `${JSON.stringify(denied)}\n`);
    return sb.waitFor(() => sb.trace("exit", "permission-trace.log").find((t) => t.pid === hold.pid && t.reason === "local-answer"), { what: "the hook's local-answer exit line", intervalMs: 2 });
  };
  return { hold, posted, requestId: posted.json.requestId as string, localAnswer };
}

spec("BS-WDB-427", "a hook killed after a terminal No but before the courier claimed its resolve frame: the courier sends the one resolve later, and the hold prune clears the dead hook's marker without a second POST", { timeoutMs: 40_000 }, async (sb) => {
  // NOMO_TEST_COURIER_GATES: `sweep` pauses the helper loop right before its sweep (its own courier scan is
  // already done), `plan` pauses a doorbell scan before its listing; each writes `<point>.waiting` meanwhile.
  const gates = sb.path("~/gates");
  mkdirSync(gates);
  const gate = (p: string) => `${gates}/${p}`;
  const waiting = (p: string) => sb.file(gate(`${p}.waiting`)).exists;
  sb.write(gate("sweep"), "");
  await sb.helper.start({ env: { ...HELPER_ENV, NOMO_TEST_COURIER_GATES: gates } });
  await sb.waitFor(() => waiting("sweep"), { what: "the first sweep, paused" });
  const { hold, requestId, localAnswer } = await terminalNo(sb, "s1");
  sb.write(gate("plan"), "");
  await localAnswer();
  hold.kill("SIGKILL"); // dies inside its wait: the courier has not looked yet
  await hold.done;
  await sb.waitFor(() => waiting("plan"), { what: "the courier's scan of the resolve frame, paused" });
  expect(sb.ls("outbox").filter((n) => n.endsWith(".json"))).toHaveLength(1);
  expect(sb.file("sessions/s1.hold").exists).toBe(true);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toEqual([]);

  // The courier looks: it claims the frame and sends the resolve.
  rmSync(gate("plan"));
  await sb.waitFor(() => sb.trace("outbox-resolve").length > 0, { what: "the courier's resolve" });
  expect(sb.trace("outbox-resolve")).toEqual([expect.objectContaining({ requestId, status: 200 })]);
  // The sweep: the dead hook's marker goes without a POST of its own (the worker answered the courier).
  rmSync(gate("sweep"));
  await sb.waitFor(() => sb.trace("hold-prune").length > 0, { what: "the prune's trace line" });
  expect(sb.trace("hold-prune")).toEqual([expect.objectContaining({ removed: 1 })]);
  expect(sb.trace("hold-resolve")).toEqual([]);
  expect(sb.file("sessions/s1.hold").exists).toBe(false);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((r) => r.json)).toEqual([{ requestId }]);
  expect(sb.relay.decisions.get(requestId)?.status).toBe("superseded");
  expect(sb.ls("outbox").filter((n) => n.endsWith(".json"))).toEqual([]);
});

spec("BS-WDB-429", "a terminal No's resolve reaches the worker through the helper's courier well under a second after local-answer, with the hook killed right after it, and only once", { timeoutMs: 30_000 }, async (sb) => {
  await sb.helper.start({ env: HELPER_ENV });
  const { hold, posted, requestId, localAnswer } = await terminalNo(sb, "s1");
  const exit = await localAnswer();
  hold.kill("SIGKILL"); // Claude Code on Windows ends the hook right after a terminal No
  await hold.done;
  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  const latencyMs = resolve.at - exit.ts;
  console.log(`BS-WDB-429: local-answer -> worker resolve in ${latencyMs} ms`);
  expect(latencyMs).toBeLessThan(500);

  // The hook's own request: endpoint, auth, version and request id.
  expect(resolve.json).toEqual({ requestId });
  for (const h of ["x-cc-pairing", "x-cc-auth", "x-cc-version"]) expect(resolve.headers[h]).toBe(posted.headers[h]);
  await sb.waitFor(() => sb.trace("outbox-resolve").length > 0, { what: "the courier's trace line" });
  expect(sb.trace("outbox-resolve")).toEqual([expect.objectContaining({ requestId, status: 200 })]);
  expect(sb.relay.decisions.get(requestId)?.status).toBe("superseded");
  const mine = sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === hold.pid);
  // The hook sent nothing itself: killed before its withdraw line, or (a claim within milliseconds ends its
  // wait at once) it saw the courier's claim first.
  expect(mine.filter((t) => t.event === "withdraw").every((t) => t.skipped === "courier" && !t.resolveSent)).toBe(true);

  await Bun.sleep(500); // nothing else resolves it (the hold prune's sweep is a minute away)
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
  expect(sb.ls("outbox").filter((n) => n.endsWith(".json"))).toEqual([]);
});

spec("BS-WDB-428", "a hook that lives after a terminal answer leaves the resolve to the courier that claimed it (one resolve, withdraw skipped); with no helper it takes its frame back and resolves directly", { timeoutMs: 40_000 }, async (sb) => {
  await sb.helper.start({ env: HELPER_ENV });
  const first = await terminalNo(sb, "s1");
  await first.localAnswer();
  await first.hold.done;
  const withdraw = sb.trace("withdraw", "permission-trace.log").filter((t) => t.pid === first.hold.pid);
  expect(withdraw).toEqual([expect.objectContaining({ reason: "local-answer", resolveSent: false, skipped: "courier" })]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((r) => r.json)).toEqual([{ requestId: first.requestId }]);
  expect(sb.trace("outbox-resolve")).toEqual([expect.objectContaining({ requestId: first.requestId, status: 200 })]);

  // No helper: no wait, the hook resolves itself and leaves nothing in the outbox.
  await sb.helper.stop();
  const second = await terminalNo(sb, "s2");
  await second.localAnswer();
  await second.hold.done;
  expect(sb.trace("withdraw", "permission-trace.log").filter((t) => t.pid === second.hold.pid)).toEqual([expect.objectContaining({ reason: "local-answer", resolveSent: true, status: 200 })]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((r) => r.json)).toEqual([{ requestId: first.requestId }, { requestId: second.requestId }]);
  expect(sb.ls("outbox").filter((n) => n.endsWith(".json"))).toEqual([]);
  expect(sb.file("outbox-fallbacks").text).toContain("no-helper");
});
