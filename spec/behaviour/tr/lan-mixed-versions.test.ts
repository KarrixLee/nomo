// M7 (NOM-229): the LAN listener across versions. The reverse direction (a 2.5.3 helper's listener feeding
// the current hold) is BS-NEW-25 in new/mixed-versions.test.ts.
import { expect } from "bun:test";
import { spec } from "../../harness";

spec("BS-TR-500", "the current helper's LAN listener hands the phone's answer to a released 2.5.3 hold over the loopback", { entries: ["cc-watchdog", "cc-permission"], timeoutMs: 60_000 }, async (sb) => {
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence" } });
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping").catch(() => ({ status: 0 }))).status === 200, { what: "the current LAN listener", timeoutMs: 20_000 });
  // The worker never answers: whatever reaches stdout came over the LAN.
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "pending" } });
  const hold = sb.legacy("2.5.3").start("cc-permission", {
    stdin: { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" }, permission_mode: "default", transcript_path: sb.path("~/t.jsonl") },
    env: { NOMO_HOLD_POLL_MS: "1000" },
  });
  const post = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  const answerBlob = await sb.phone.answer({ requestId: post.requestId, decision: "allow" });
  expect((await sb.phone.lan("answer", { requestId: post.requestId, answerBlob })).reply?.payload).toEqual({ ok: true });
  const r = await hold.done;

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe('{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n');
  // 2.5.3's hold traces where its answer came from: the loopback poll, not the worker.
  expect(sb.trace("answered", "permission-trace.log")).toEqual([expect.objectContaining({ match: true, outcome: "emitted", src: "lan" })]);
});
