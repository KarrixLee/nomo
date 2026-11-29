// WDA: Reap verdict — what one sweep does with each record: end a dead session, retire a stale one,
// delete a malformed one, keep a live one (and the Codex / Antigravity exceptions).
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

// One sweep, no side services: only the sweep's own requests reach the relay.
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const DAY = 86_400_000;
// Discovery scans the whole machine, so a Codex TUI running elsewhere on this Mac can add its own
// `codex-pid-<n>` row to any sweep. Assertions look only at this case's sessions.
const posts = (sb: Sandbox, id?: string) => sb.relay.find("POST /v1/cc/event")
  .filter((p) => (id === undefined ? !/^codex-pid-/.test(p.json?.sessionId) : p.json?.sessionId === id));

spec("BS-WDA-01", "a dead session is ended with a blob-less end and its record deleted", async (sb) => {
  sb.record("s1", { pid: await sb.deadPid(), sessionStartedAt: 1700000000000 });
  const t0 = Date.now();
  const r = await sb.helper.sweepOnce({ env: quiet });

  expect(r.exitCode).toBe(0);
  const [post, ...more] = posts(sb);
  expect(more).toEqual([]);
  expect(post!.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret,
    "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on", "x-cc-role": "watchdog",
  });
  expectJson(post!.json, { v: 2, sessionId: "s1", op: "end", prio: 0, ts: expect.any(Number), startedAt: 1700000000000 });
  expect(post!.json.ts).toBeGreaterThanOrEqual(t0);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
});

spec("BS-WDA-03", "a record older than 24 h is ended once and deleted even when the end fails", async (sb) => {
  sb.record("s1", { pid: sb.livePid(), ts: Date.now() - DAY - 60_000 });
  sb.relay.on("POST /v1/cc/event", { status: 500, json: { error: "boom" } });
  await sb.helper.sweepOnce({ env: quiet });

  const ends = posts(sb, "s1");
  expect(ends.map((p) => p.json)).toEqual([{ v: 2, sessionId: "s1", op: "end", prio: 0, ts: expect.any(Number) }]);
  expect(ends[0]!.status).toBe(500);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
});

spec("BS-WDA-04", "malformed records are deleted without a request", async (sb) => {
  sb.write("sessions/bad.json", "{not json");
  sb.write("sessions/nots.json", { pid: sb.livePid() });
  await sb.helper.sweepOnce({ env: quiet });

  expect(posts(sb)).toEqual([]);
  expect(sb.file("sessions/bad.json").exists).toBe(false);
  expect(sb.file("sessions/nots.json").exists).toBe(false);
});

spec("BS-WDA-05", "a retired Codex owner marker stays silently while its TUI lives, then goes without an end", async (sb) => {
  const tui = sb.liveProcess();
  const now = Date.now();
  sb.write("sessions/m1.json", { agent: "codex", pid: sb.livePid(), ts: now, retiredAt: now, tuiPid: tui.pid });
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.file("sessions/m1.json").exists).toBe(true);
  expect(posts(sb)).toEqual([]);

  await tui.kill();
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("sessions/m1.json").exists).toBe(false);
  expect(posts(sb)).toEqual([]);
});

spec("BS-WDA-06", "a Codex row is owned by its TUI pid: a dead TUI ends it although the hook pid lives", async (sb) => {
  sb.record("s1", { agent: "codex", pid: sb.livePid(), tuiPid: await sb.deadPid() });
  await sb.helper.sweepOnce({ env: quiet });

  expect(posts(sb).map((p) => p.json)).toEqual([{ v: 2, sessionId: "s1", op: "end", prio: 0, ts: expect.any(Number) }]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
});

spec("BS-WDA-07", "an Antigravity CLI conversation is kept although its process died (no end)", async (sb) => {
  const transcript = sb.path("~/.gemini/antigravity-cli/brain/conv-1/transcript.jsonl");
  sb.record("s1", { agent: "antigravity", pid: await sb.deadPid(), transcript });
  await sb.helper.sweepOnce({ env: quiet });

  expect(posts(sb, "s1").filter((p) => p.json.op === "end")).toEqual([]);
  expect(sb.file("sessions/s1.json").exists).toBe(true);
});
