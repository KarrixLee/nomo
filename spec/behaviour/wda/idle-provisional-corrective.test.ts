// WDA: Idle-provisional corrective — a discovery row advertised "working" whose TUI has no turn open
// gets one done (one-way: never back to working).
import { expect } from "bun:test";
import { expectJson, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-WDA-35", "a working provisional Codex row whose TUI is idle is closed with one done", async (sb) => {
  // The TUI's rollout is found by open file or by cwd; this one has neither, so no turn is provably open.
  const pid = sb.livePid();
  const id = `codex-pid-${pid}`;
  sb.record(id, { agent: "codex", pid, provisional: true, op: "start", lastEvent: "sessionStart", title: "proj", label: "proj" });
  sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // a row the relay holds (D78)
  const t0 = Date.now();
  await sb.helper.sweepOnce({ env: quiet });

  const [done, ...more] = sb.relay.events().filter((e) => e.sessionId === id);
  expect(more).toEqual([]);
  expectJson(done, { v: 2, sessionId: id, op: "done", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  const blob = await sb.phone.open(done.blob);
  expect(blob).toMatchObject({ status: "done", title: "proj", agent: "codex" });
  expect(blob.at).toBeGreaterThanOrEqual(Math.floor(t0 / 1000));
  expect(sb.file(`sessions/${id}.json`).json()).toMatchObject({ provisional: true, op: "done", lastEvent: "done", sentDone: true });

  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.relay.events().filter((e) => e.sessionId === id)).toHaveLength(1);
});
