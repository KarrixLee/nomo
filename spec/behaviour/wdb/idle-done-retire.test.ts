// WDB: Idle-done retire — a done row whose last real event is older than 1 h 15 min gets a blob-less end
// and its record goes (a Codex row with a live TUI leaves an invisible owner marker instead).
import { expect } from "bun:test";
import { expectJson, expectRecentMs, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
const done = (ts: number, more: Record<string, unknown> = {}) => ({ lastEvent: "done", op: "done", sentDone: true, title: "T", ts, ...more });
const postsFor = (sb: Sandbox, id: string) => sb.relay.find("POST /v1/cc/event").filter((r) => r.json.sessionId === id);
const retires = (sb: Sandbox, id: string) => sb.trace("retire").filter((l) => l.sessionId === id).map((l) => l.outcome);

spec("BS-WDB-14", "a done row past 1 h 15 min is ended and deleted, delivered or not; a 404 keeps it; a younger row stays", async (sb) => {
  const tsA = Date.now() - 76 * MIN;
  sb.record("a", done(tsA, { sessionStartedAt: 1700000000000 }));
  sb.record("young", done(Date.now() - 74 * MIN));
  await sb.helper.sweepOnce({ env: quiet });
  const [end, ...more] = postsFor(sb, "a");
  expect(more).toEqual([]);
  expectJson(end!.json, { v: 2, sessionId: "a", op: "end", prio: 0, ts: expect.any(Number), startedAt: 1700000000000, at: Math.floor(tsA / 1000) });
  expect(sb.file("sessions/a.json").exists).toBe(false);
  expect(sb.trace("retire")).toContainEqual(expect.objectContaining({ sessionId: "a", reason: "idle-done", recordTs: tsA, outcome: "retired" }));

  // The relay fails: the row retires anyway, offline.
  sb.record("b", done(Date.now() - 76 * MIN));
  sb.relay.on("POST /v1/cc/event", { status: 500 });
  await sb.helper.sweepOnce({ env: quiet });
  expect(postsFor(sb, "b")).toHaveLength(1);
  expect(sb.file("sessions/b.json").exists).toBe(false);
  expect(retires(sb, "b")).toEqual(["retired-offline"]);

  // The session wakes while its end is in flight: the record survives.
  const woke = sb.record("w", done(Date.now() - 76 * MIN));
  sb.relay.on("POST /v1/cc/event", (req) => {
    if (req.json.sessionId === "w") sb.record("w", { lastEvent: "working", ts: Date.now() });
    return undefined;
  });
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file(woke).json()).toMatchObject({ lastEvent: "working" });
  expect(retires(sb, "w")).toEqual(["skip-woken-post"]);

  // The pairing answers 404 (gone): the record is left for the teardown.
  sb.record("c", done(Date.now() - 76 * MIN));
  sb.relay.on("POST /v1/cc/event", { status: 404 });
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("sessions/c.json").exists).toBe(true);
  expect(retires(sb, "c")).toEqual(["revoked"]);

  expect(postsFor(sb, "young")).toEqual([]);
  expect(sb.file("sessions/young.json").exists).toBe(true);
});

spec("BS-WDB-15", "a retired Codex row whose TUI still runs becomes a bare owner marker, kept silently until the TUI exits", async (sb) => {
  const tui = sb.liveProcess();
  const ts = Date.now() - 76 * MIN;
  sb.record("cx1", done(ts, { agent: "codex", tuiPid: tui.pid }));
  const t0 = Date.now();
  await sb.helper.sweepOnce({ env: quiet });

  expect(postsFor(sb, "cx1").map((r) => r.json.op)).toEqual(["end"]);
  const marker = sb.file("sessions/cx1.json");
  expect(marker.mode).toBe("0600");
  expectJson(marker.json(), { pid: tui.pid, machine: TEST_PAIRING.machineName, label: "proj", ts, agent: "codex", tuiPid: tui.pid, retiredAt: expect.any(Number) });
  expectRecentMs(marker.json().retiredAt, t0);

  await sb.helper.sweepOnce({ env: quiet });
  expect(postsFor(sb, "cx1")).toHaveLength(1);
  expect(sb.file("sessions/cx1.json").exists).toBe(true);

  await tui.kill();
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("sessions/cx1.json").exists).toBe(false);
  expect(postsFor(sb, "cx1")).toHaveLength(1); // deleted without a request
});

spec("BS-WDB-42", "a session waiting on the user for 2 h is never retired or reaped, only heartbeated", async (sb) => {
  const blob = await sb.phone.seal({ status: "needsAttention", title: "T", machine: "Test Mac", label: "proj", sid: "s1", pluginVersion: PLUGIN_VERSION });
  const path = sb.record("s1", { lastEvent: "needsAttention", op: "update", prio: 1, ts: Date.now() - 120 * MIN, blob });
  const before = sb.file(path).text;
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });

  const posts = postsFor(sb, "s1").map((r) => r.json);
  expect(posts.length).toBeGreaterThan(0);
  for (const p of posts) expectJson(p, { v: 2, sessionId: "s1", op: "update", prio: 1, ts: expect.any(Number), blob });
  expect(sb.file(path).text).toBe(before);
  expect(sb.trace("retire")).toEqual([]);
});
