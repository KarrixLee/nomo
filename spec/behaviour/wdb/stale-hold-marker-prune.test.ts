// WDB: Stale `.hold` marker prune — each sweep first removes approval-hold markers nobody can own any more
// (dead holder, unreadable, no pid) and retires a dead holder's card on the relay.
import { expect } from "bun:test";
import { spec } from "../../harness";

spec("BS-WDB-24", "dead and corrupt hold markers are removed and the dead holder's card resolved; a live holder's marker stays", async (sb) => {
  sb.write("sessions/a.hold", { blob: "x", at: Date.now(), pid: await sb.deadPid(), requestId: "R" });
  sb.write("sessions/b.hold", { blob: "x", at: Date.now() - 2 * 60 * 60_000, pid: sb.livePid() }); // past its TTL, holder alive
  sb.write("sessions/c.hold", "garbage");
  // A running helper: the card resolve is fire-and-forget, off the sweep path.
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" } });
  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  await sb.waitFor(() => sb.trace("hold-prune").length > 0, { what: "the prune's trace line" });

  expect(resolve.json).toEqual({ requestId: "R" });
  expect(sb.file("sessions/a.hold").exists).toBe(false);
  expect(sb.file("sessions/c.hold").exists).toBe(false);
  expect(sb.file("sessions/b.hold").exists).toBe(true);
  expect(sb.trace("hold-prune")).toEqual([expect.objectContaining({ removed: 2 })]);
});
