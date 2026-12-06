// WDA: Live-decision-hold gate — while a phone approval is open (a live `.hold`), no corrective done
// may overwrite its card; a leaked or expired marker suppresses nothing.
import { expect } from "bun:test";
import { spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-WDA-25", "a live hold suppresses the interrupt corrective; a dead holder or a hold past 10 min does not", async (sb) => {
  const transcript = sb.claudeTranscript([
    { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] } },
  ]);
  const now = Date.now();
  const row = { ts: now - 30_000, lastEvent: "needsAttention", op: "update", prio: 1, title: "T", transcript };
  const held = sb.record("held", row);
  sb.write("sessions/held.hold", { blob: "x", at: now, pid: sb.livePid() });
  sb.record("leaked", row);
  sb.write("sessions/leaked.hold", { blob: "x", at: now, pid: await sb.deadPid() });
  sb.record("expired", row);
  for (const id of ["held", "leaked", "expired"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  sb.write("sessions/expired.hold", { blob: "x", at: now - 601_000, pid: sb.livePid() });
  const before = sb.file(held).text;
  await sb.helper.sweepOnce({ env: quiet });

  const ops = (id: string) => sb.relay.events().filter((e) => e.sessionId === id).map((e) => e.op);
  expect(ops("held")).toEqual([]);
  expect(sb.file(held).text).toBe(before);
  expect(sb.trace("interrupt")).toContainEqual(expect.objectContaining({ sessionId: "held", outcome: "held", held: true, delivered: false }));
  expect(ops("leaked")).toEqual(["done"]);
  expect(ops("expired")).toEqual(["done"]);
});
