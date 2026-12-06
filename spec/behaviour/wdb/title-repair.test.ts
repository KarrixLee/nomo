// WDB: Title repair — a Codex row that shipped a blank title (its later hooks were dropped) is re-posted
// with the title found on disk, at its current op/status, stamped now.
import { expect } from "bun:test";
import { spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-WDB-31", "a blank Codex title is repaired from the rollout's first user message; a failed post changes nothing and retries", async (sb) => {
  const rollout = sb.codexRollout("cx1", [
    { timestamp: new Date().toISOString(), type: "session_meta", payload: { id: "cx1" } },
    { timestamp: new Date().toISOString(), type: "event_msg", payload: { type: "user_message", message: "Fix the login bug" } },
  ]);
  const path = sb.record("cx1", { agent: "codex", title: "", lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 60_000, transcript: rollout });
  const before = sb.file(path).text;
  const mine = () => sb.relay.find("POST /v1/cc/event").filter((r) => r.json.sessionId === "cx1");

  sb.relay.on("POST /v1/cc/event", { status: 500 });
  await sb.helper.sweepOnce({ env: quiet });
  expect(mine()).toHaveLength(1);
  expect(sb.file(path).text).toBe(before);

  sb.relay.on("POST /v1/cc/event", () => undefined);
  const t0 = Date.now();
  await sb.helper.sweepOnce({ env: quiet });
  const posts = mine();
  expect(posts).toHaveLength(2);
  const post = posts[1]!.json;
  expect(post).toMatchObject({ v: 2, op: "update", prio: 0 });
  expect(post.ts).toBeGreaterThanOrEqual(t0);
  const blob = await sb.phone.open(post.blob);
  expect(blob).toMatchObject({ status: "working", title: "Fix the login bug", agent: "codex" });
  expect(blob.at).toBeGreaterThanOrEqual(Math.floor(t0 / 1000)); // now, not the record's last event
  expect(sb.file(path).json()).toMatchObject({ title: "Fix the login bug", blob: post.blob, pairingId: TEST_PAIRING.pairingId });
});
