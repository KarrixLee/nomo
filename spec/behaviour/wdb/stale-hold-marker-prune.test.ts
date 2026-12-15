// WDB: Stale `.hold` marker prune — each sweep first removes approval-hold markers nobody can own any more
// (dead holder, unreadable, no pid) and retires a dead holder's card on the relay.
import { expect } from "bun:test";
import { appendFileSync } from "node:fs";
import { spec } from "../../harness";

spec("BS-WDB-24", "dead and corrupt hold markers are removed and the dead holder's card resolved; a live holder's marker stays", async (sb) => {
  sb.write("sessions/a.hold", { blob: "x", at: Date.now(), pid: await sb.deadPid(), requestId: "R" });
  sb.write("sessions/b.hold", { blob: "x", at: Date.now() - 2 * 60 * 60_000, pid: sb.livePid() }); // past its TTL, holder alive
  sb.write("sessions/c.hold", "garbage");
  // A running helper: the sweep awaits the dead holder's card resolve (an unknown record answers 404: done).
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" } });
  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  await sb.waitFor(() => sb.trace("hold-prune").length > 0, { what: "the prune's trace line" });

  expect(resolve.json).toEqual({ requestId: "R" });
  expect(sb.file("sessions/a.hold").exists).toBe(false);
  expect(sb.file("sessions/c.hold").exists).toBe(false);
  expect(sb.file("sessions/b.hold").exists).toBe(true);
  expect(sb.trace("hold-prune")).toEqual([expect.objectContaining({ removed: 2 })]);
});

spec("BS-WDB-425", "a hold killed mid-withdraw right after a terminal answer (Claude Code on Windows ends the hook on a No) leaves its marker; the helper resolves the card, retrying a failed resolve on the next sweep, then removes the marker", { timeoutMs: 40_000 }, async (sb) => {
  // The hook's own withdraw never comes back: the hook is killed while it waits, as on the 2.5.8 test PC.
  sb.relay.on("POST /v1/cc/decision/resolve", { hang: true });
  sb.record("s1", { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() });
  const input = { command: "Remove-Item test.txt" };
  const toolUse = { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_ps", name: "PowerShell", input }] } };
  const denied = { type: "user", message: { role: "user", content: [{ tool_use_id: "toolu_ps", type: "tool_result", content: "The user doesn't want to proceed with this tool use.", is_error: true }] } };
  const transcript = sb.claudeTranscript([toolUse], "ps-deny");
  const stdin = { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "PowerShell", tool_input: input, permission_mode: "default", transcript_path: transcript };
  const hold = sb.start("cc-permission", { stdin, env: { NOMO_HOLD_POLL_MS: "100" }, timeoutMs: 20_000 });
  const requestId = (await sb.relay.waitFor("POST /v1/cc/decision")).json.requestId;
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: 2 });
  appendFileSync(transcript, `${JSON.stringify(denied)}\n`);
  await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  hold.kill("SIGKILL");
  await hold.done;

  const mine = sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === hold.pid);
  expect(mine.find((t) => t.event === "exit")).toMatchObject({ reason: "local-answer" });
  expect(mine.some((t) => t.event === "withdraw")).toBe(false);
  expect(sb.file("sessions/s1.hold").exists).toBe(true);
  expect(sb.relay.decisions.get(requestId)?.status).toBe("pending");

  // The helper's first resolve fails; the marker stays, and the next sweep's resolve lands.
  sb.relay.on("POST /v1/cc/decision/resolve", { drop: true }, () => undefined);
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => sb.trace("hold-prune").length > 0, { what: "the prune's trace line" });

  expect(sb.relay.decisions.get(requestId)?.status).toBe("superseded");
  expect(sb.file("sessions/s1.hold").exists).toBe(false);
  expect(sb.trace("hold-resolve").map((t) => [t.requestId, t.status ?? t.error])).toEqual([[requestId, "network"], [requestId, 200]]);
  expect(sb.trace("hold-prune")).toEqual([expect.objectContaining({ removed: 1 })]);
});

spec("BS-WDB-426", "a newer hold stamped while the dead holder's resolve is in flight survives the prune (compare-and-clear, NOM-265)", async (sb) => {
  sb.write("sessions/s1.hold", { blob: "x", at: Date.now(), pid: await sb.deadPid(), requestId: "OLD" });
  const live = sb.livePid();
  // While the worker takes its time over the old card, a new prompt's hook stamps its own hold.
  sb.relay.on("POST /v1/cc/decision/resolve", () => {
    sb.write("sessions/s1.hold", { blob: "x", at: Date.now(), pid: live, requestId: "NEW" });
    return { delayMs: 300, json: { ok: true, status: "superseded" } };
  });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => sb.trace("hold-resolve").length > 0, { what: "the old card's resolve" });
  await Bun.sleep(500); // more sweeps: the live hold is never resolved nor removed

  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((r) => r.json)).toEqual([{ requestId: "OLD" }]);
  expect(sb.file("sessions/s1.hold").json()).toMatchObject({ pid: live, requestId: "NEW" });
  expect(sb.trace("hold-prune")).toEqual([]);
});
