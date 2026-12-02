// AD: Activity — upload, cycle and loop (reset's forced upload, the helper's gated uploads).
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { rmSync } from "node:fs";
import { PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const DAY = 86_400_000;
const SENT = "Sent your activity summary (heatmap and streak) to your phone.";
const LATER = "Could not send your activity summary right now — it will be sent again automatically later.";
const EMPTY = "No activity to send yet.";

/** One frozen-free day row as activity-days.json stores it, and the hash of the summary it makes. */
const row = { d: new Date(Date.now() - DAY).toISOString().slice(0, 10), a: "claude", s: 1, t: 1, b: Buffer.alloc(36).toString("base64"), u: { "claude-test-1": { i: 1, o: 2, cw: 0, cr: 0 } } };
const rowHash = createHash("sha1").update(JSON.stringify([{ ...row, u: [{ m: "claude-test-1", i: 1, o: 2, cw: 0, cr: 0 }] }])).digest("hex");
const state = (fields: Record<string, unknown>) => ({ v: 1, lastUpload: 0, lastHash: "", lastPairing: "", lastVersion: "", tz: "UTC", days: [row], ...fields });

spec("BS-AD-38", "the helper uploads only when due: not inside 6 h with the same rows, at once on a re-pair (no rescan), and every 7 days", { timeoutMs: 45_000 }, async (sb) => {
  // Activity only; its hourly kick becomes 36 s (never reached here) and the re-pair tick 0.6 s.
  const env = { NOMO_NO_SERVICES: "lan,bridge,presence", NOMO_TIME_SCALE: "0.01" };
  /** Start the helper and wait for its first activity cycle (it writes the cursor after deciding). */
  const startAndScan = async () => {
    rmSync(sb.path("activity-cursor.json"), { force: true });
    await sb.helper.start({ env });
    await sb.waitFor(() => sb.file("activity-cursor.json").exists, { what: "the first activity cycle" });
  };
  const uploads = () => sb.relay.find("POST /v1/cc/full");

  sb.write("activity-days.json", state({ lastUpload: Date.now() - 3_600_000, lastHash: rowHash, lastPairing: TEST_PAIRING.pairingId, lastVersion: PLUGIN_VERSION }));
  await startAndScan();
  expect(uploads()).toEqual([]);

  // Re-pair under the running helper. New history on disk must NOT go up: the rows on disk are re-sent.
  sb.write("~/.claude/projects/p/s.jsonl", JSON.stringify({ type: "user", userType: "external", sessionId: "s", uuid: "u1", timestamp: new Date().toISOString(), message: { role: "user", content: "hi" } }) + "\n");
  const pairingId = "fedcba9876543210fedcba9876543210";
  await sb.relay.addPairing(pairingId, TEST_PAIRING.pcSecret);
  sb.write("config.json", { ...sb.pairing, pairingId });
  const repair = await sb.relay.waitFor("POST /v1/cc/full", { timeoutMs: 10_000 });
  expect(repair.headers["x-cc-pairing"]).toBe(pairingId);
  expect((await sb.phone.open(repair.json.blob)).days.map((d: { d: string }) => d.d)).toEqual([row.d]);
  await sb.helper.stop();

  // Unchanged rows, last upload 2 days ago: past the 6 h gate but inside the 7-day refresh → nothing.
  rmSync(sb.path("~/.claude/projects/p/s.jsonl"));
  const fresh = (ago: number) => state({ lastUpload: Date.now() - ago, lastHash: rowHash, lastPairing: pairingId, lastVersion: PLUGIN_VERSION });
  sb.write("activity-days.json", fresh(2 * DAY));
  await startAndScan();
  expect(uploads()).toHaveLength(1);
  await sb.helper.stop();

  // 8 days ago: the same rows are re-sent so the relay's copy never expires.
  sb.write("activity-days.json", fresh(8 * DAY));
  await startAndScan();
  expect(uploads()).toHaveLength(2);
  expect(sb.file("activity-days.json").json().lastUpload).toBeGreaterThan(Date.now() - 60_000);
});

spec("BS-AD-46", "a refused upload is reported as 'sent again later' and leaves the upload stamps alone", async (sb) => {
  const before = { lastUpload: 1_700_000_000_000, lastHash: "abc", lastPairing: "0000000000000000000000000000beef", lastVersion: "2.5.1" };
  sb.write("activity-days.json", state(before));
  sb.relay.on("POST /v1/cc/full", { status: 500, json: { error: "boom" } });
  const r = await sb.run("reset");

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain(LATER);
  expect(sb.relay.find("POST /v1/cc/full")).toHaveLength(1);
  expect(sb.file("activity-days.json").json()).toMatchObject(before);
});

spec("BS-AD-47", "reset with no history says there is nothing to send; unpaired it sends and says nothing about activity", async (sb) => {
  const paired = await sb.run("reset");
  expect(paired.stdout).toContain(EMPTY);
  expect(sb.relay.find("POST /v1/cc/full")).toEqual([]);

  rmSync(sb.path("config.json"));
  const unpaired = await sb.run("reset");
  expect(unpaired.exitCode).toBe(0);
  for (const line of [SENT, LATER, EMPTY]) expect(unpaired.stdout).not.toContain(line);
  expect(sb.relay.find("POST /v1/cc/full")).toEqual([]);
});
