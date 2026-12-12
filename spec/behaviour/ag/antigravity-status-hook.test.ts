// AG: Antigravity status hook run (runAntigravityHook) — gates, the phone Stop flag, phone replies
// (inject / continue / receipts) and the frame it builds. "Sync" = NOMO_AGY_SYNC=1, the wrapper's
// foreground run whose stdout Antigravity reads; its one line is asserted byte for byte.
import { expect } from "bun:test";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const AGY = { entries: ["antigravity-status"], env: { NOMO_OUTBOX: "0" } };
const SYNC = { NOMO_AGY_SYNC: "1" };
const TERMINATE = '{"terminationBehavior":"terminate"}\n';
const CONTINUE = '{"decision":"continue","reason":"The user just sent a new message from their phone. It follows as the next user message."}\n';
const payload = (extra: Record<string, unknown> = {}) => ({ conversationId: CONV, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro", ...extra });

/** A phone message queued for CONV, as the helper leaves it: inbox file + `q` receipt. */
function queue(sb: { write(p: string, c: unknown): string }, mid: string, text: string, ts: number) {
  sb.write(`sessions/${CONV}.${mid}.agy-reply`, "q");
  sb.write(`sessions/${CONV}.${mid}.agy-inbox`, { mid, text, ts });
}

spec("BS-AG-160", "unpaired: the stamp is still written, nothing else", { ...AGY, paired: false }, async (sb) => {
  const t0 = Date.now();
  const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload() });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(Number(sb.file("last-hook-antigravity").text)).toBeGreaterThanOrEqual(t0);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-165", "another agent's row under the same id is never rewritten", AGY, async (sb) => {
  const path = sb.record(CONV, { agent: "claude" });
  const before = sb.file(path).text;
  await sb.run("antigravity-status", { args: ["Stop"], stdin: payload() });

  expect(sb.file(path).text).toBe(before);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-166", "a phone Stop: the next sync PostInvocation prints terminate once, eats the flag and reports done", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity", turnStartedAt: 1_700_000_000 });
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  const r = await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload(), env: SYNC });

  expect(r.stdout).toBe(TERMINATE);
  expect(sb.file(`sessions/${CONV}.agy-interrupt`).exists).toBe(false);
  expect(sb.relay.events().map((e) => e.op)).toEqual(["done"]);
  expect(sb.trace("interrupt")).toEqual([expect.objectContaining({ sessionId: CONV, agent: "antigravity", result: "terminated" })]);

  const again = await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload(), env: SYNC });
  expect(again.stdout).toBe("\n");
});

spec("BS-AG-167", "a detached run (no NOMO_AGY_SYNC) never consumes the stop flag", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity" });
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  const r = await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload() });

  expect(r.stdout).toBe("");
  expect(sb.file(`sessions/${CONV}.agy-interrupt`).exists).toBe(true);
});

spec("BS-AG-168", "a stale flag never terminates; the sync PostInvocation prunes stale .agy-interrupt files only", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity" });
  const stale = Date.now() - 3_600_001;
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: stale });
  sb.write("sessions/other-a.agy-interrupt", { at: stale });
  sb.write("sessions/other-b.agy-interrupt", { at: stale - 99_999 });
  sb.write("sessions/fresh-one.agy-interrupt", { at: Date.now() });
  sb.write(`sessions/${CONV}.interrupt`, { at: stale }); // Claude Code's flag: not Antigravity's to prune
  const r = await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload(), env: SYNC });

  expect(r.stdout).toBe("\n");
  expect(sb.ls("sessions").filter((n) => n.includes("interrupt"))).toEqual([`${CONV}.interrupt`, "fresh-one.agy-interrupt"]);
});

spec("BS-AG-169", "a turn that ended on its own, or a new turn, clears the stop flag", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity" });
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  await sb.run("antigravity-status", { args: ["Stop"], stdin: payload() });
  expect(sb.file(`sessions/${CONV}.agy-interrupt`).exists).toBe(false);

  sb.record(CONV, { agent: "antigravity", op: "done", lastEvent: "done" });
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload() });
  expect(sb.file(`sessions/${CONV}.agy-interrupt`).exists).toBe(false);
  const r = await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload(), env: SYNC });
  expect(r.stdout).toBe("\n");
});

spec("BS-AG-177", "through the real wrapper, queued replies are injected oldest first before a slow POST, and their receipts ride the next frame", { ...AGY, timeoutMs: 30_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { hang: true }); // held open: the entry's own POST timeout is the only way it ends
  const transcript = `/x/.gemini/antigravity-cli/brain/${CONV}/transcript_full.jsonl`;
  sb.record(CONV, { agent: "antigravity", ts: Date.now() - 1_000, turnStartedAt: 1_700_000_000 });
  queue(sb, "mid-second", "then this", 2);
  queue(sb, "mid-first0", "first this", 1);
  const r = await sb.exec([join(PLUGIN, "scripts/antigravity-hook.sh"), "PreInvocation"], { stdin: payload({ transcriptPath: transcript }) });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe('{"injectSteps":[{"userMessage":"first this"},{"userMessage":"then this"}]}\n');
  // By order, not by a clock (NOM-399): an entry that printed only after its POST would have reached its
  // POST timeout first, and the relay would have seen the request aborted before the wrapper returned.
  expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.abortedAt !== undefined || q.answeredAt !== undefined)).toEqual([]);
  expect(sb.ls("sessions").filter((n) => n.endsWith(".agy-inbox"))).toEqual([]);
  // The `d` receipts are written only once the line is handed over, so AFTER the wrapper may return: wait
  // for the entry's `reply injected` trace line, which it writes after them.
  await sb.waitFor(() => sb.trace("reply").some((t) => t.result === "injected"), { what: "the reply-injected trace line" });
  expect([sb.file(`sessions/${CONV}.mid-first0.agy-reply`).text, sb.file(`sessions/${CONV}.mid-second.agy-reply`).text]).toEqual(["d", "d"]);

  const req = await sb.relay.waitFor("POST /v1/cc/event", { count: 1, timeoutMs: 10_000 });
  expect(req.json.op).toBe("update"); // inside the 15 s throttle, sent anyway
  const blob = await sb.phone.open(req.json.blob);
  expect(blob.status).toBe("working");
  expect(Object.keys(blob).slice(-2)).toEqual(["surface", "replies"]);
  expect(blob.surface).toBe("cli");
  expect(blob.replies).toEqual({ "mid-first0": "d", "mid-second": "d" });
});

spec("BS-AG-178", "a detached PreInvocation never takes a queued reply", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity" });
  queue(sb, "mid-00001", "hello", 1);
  const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload() });

  expect(r.stdout).toBe("");
  expect(sb.file(`sessions/${CONV}.mid-00001.agy-inbox`).exists).toBe(true);
  expect(sb.file(`sessions/${CONV}.mid-00001.agy-reply`).text).toBe("q");
});

spec("BS-AG-179", "Stop with a reply waiting asks Antigravity to continue, once per minute; the next PreInvocation injects it", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity", turnStartedAt: 1_700_000_000 });
  queue(sb, "mid-00001", "one more thing", 1);
  const first = await sb.run("antigravity-status", { args: ["Stop"], stdin: payload(), env: SYNC });
  expect(first.stdout).toBe(CONTINUE);
  expect(Number(sb.file(`sessions/${CONV}.agy-nudge`).text)).toBeGreaterThan(0);
  expect(sb.relay.events().filter((e) => e.op === "done")).toEqual([]);

  const second = await sb.run("antigravity-status", { args: ["Stop"], stdin: payload(), env: SYNC });
  expect(second.stdout).toBe("\n");
  expect(sb.relay.events().filter((e) => e.op === "done")).toHaveLength(1);

  const pre = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload(), env: SYNC });
  expect(pre.stdout).toBe('{"injectSteps":[{"userMessage":"one more thing"}]}\n');
  expect(sb.file(`sessions/${CONV}.agy-nudge`).exists).toBe(false);
});

spec("BS-AG-180", "a phone Stop beats a phone reply: no inject, terminate, no continue; the message waits", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity" });
  queue(sb, "mid-00001", "late message", 1);
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });

  expect((await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload(), env: SYNC })).stdout).toBe("\n");
  expect(sb.file(`sessions/${CONV}.mid-00001.agy-inbox`).exists).toBe(true);
  expect((await sb.run("antigravity-status", { args: ["PostInvocation"], stdin: payload(), env: SYNC })).stdout).toBe(TERMINATE);
  expect((await sb.run("antigravity-status", { args: ["Stop"], stdin: payload(), env: SYNC })).stdout).toBe("\n");
  expect(sb.file(`sessions/${CONV}.mid-00001.agy-inbox`).exists).toBe(true);
  expect(sb.file(`sessions/${CONV}.mid-00001.agy-reply`).text).toBe("q");
});

spec("BS-AG-181", "the resumed run's first PreInvocation confirms `w` receipts as `r` and sends them past the throttle", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity", ts: Date.now() - 1_000, turnStartedAt: 1_700_000_000 });
  sb.write(`sessions/${CONV}.mid-00001.agy-reply`, "w");
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload() });

  expect(sb.file(`sessions/${CONV}.mid-00001.agy-reply`).text).toBe("r");
  const events = sb.relay.events();
  expect(events.map((e) => e.op)).toEqual(["update"]);
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "working", replies: { "mid-00001": "r" } });
});

spec("BS-AG-184", "surface and replies are the blob's last two keys, absent when empty; tool arguments never leave the payload", AGY, async (sb) => {
  sb.record(CONV, { agent: "antigravity", turnStartedAt: 1_700_000_000 });
  queue(sb, "mid-00001", "hello", 1);
  await sb.run("antigravity-status", {
    args: ["PreInvocation"], env: SYNC,
    stdin: payload({ transcriptPath: `/x/.gemini/antigravity-cli/brain/${CONV}/transcript_full.jsonl` }),
  });
  const withExtras = await sb.phone.open(sb.relay.events()[0].blob);
  expect(Object.keys(withExtras).slice(-2)).toEqual(["surface", "replies"]);
  expect([withExtras.surface, withExtras.replies]).toEqual(["cli", { "mid-00001": "d" }]);

  const other = "d0d0d0d0-0000-4000-8000-000000000002";
  const secret = "rm -rf /top-secret-arg";
  await sb.run("antigravity-status", {
    args: ["PreInvocation"],
    stdin: { conversationId: other, transcriptPath: "/tmp/elsewhere/t.jsonl", toolCall: { name: "run_command", args: { command: secret } } },
  });
  const req = sb.relay.find("POST /v1/cc/event").find((q) => q.json.sessionId === other)!;
  const text = await sb.phone.openText(req.json.blob);
  const blob = JSON.parse(text);
  expect("surface" in blob || "replies" in blob).toBe(false);
  expect(text).not.toContain("top-secret");
  expect(sb.file(`sessions/${other}.json`).text).not.toContain("top-secret");
});

spec("BS-AG-186", "the model is modelName trimmed and cut to 80 characters", AGY, async (sb) => {
  await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: payload({ modelName: `  ${"m".repeat(100)} ` }) });
  expect((await sb.phone.open(sb.relay.events()[0].blob)).model).toBe("m".repeat(80));
});

spec("BS-AG-157", "an Antigravity PreInvocation creates a working row and posts it", { machineName: "M", env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const conv = "c0ffee00-0000-4000-8000-000000000001";
  const t0 = Date.now();
  const r = await sb.run("antigravity-status", {
    args: ["PreInvocation"], stdin: { conversationId: conv, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro" },
  });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  expect(sb.file(`sessions/${conv}.json`).json()).toMatchObject({ agent: "antigravity", op: "start", lastEvent: "sessionStart", pid: expect.any(Number) });
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "working", agent: "antigravity", model: "gemini-3-pro", machine: "M" });
  expect(Number(sb.file("last-hook-antigravity").text)).toBeGreaterThanOrEqual(t0);
});
