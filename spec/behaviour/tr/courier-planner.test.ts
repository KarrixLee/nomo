// TR: Courier — planner, the per-session sending rules (checklist TR-31…TR-36).
//
// Watched from the relay: the first upload of the session is held open (a gate the case releases), and
// the frames written meanwhile show which the courier merges, which may pass, and which must wait.
import { expect } from "bun:test";
import { renameSync } from "node:fs";
import { PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const helperEnv = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" };
/** Long enough for several scans (fs.watch ~25 ms, a sweep every 100 ms) to have looked at a frame. */
const SCANS_MS = 600;

let seq = 0;
/** Write one frame of session "s" (temp + rename, like a hook); ts strictly increases with each call. */
async function writeFrame(sb: Sandbox, label: string, op = "update", prio = 0, withBlob = true) {
  const at = Date.now() + seq++;
  const blob = withBlob ? await sb.phone.seal({ label }) : undefined;
  const body = { v: 2, sessionId: "s", op, prio, ts: at, ...(blob ? { blob } : {}) };
  const name = `${at}-1-${seq}.json`;
  const tmp = sb.write(`outbox/${name}.tmp-x`, {
    v: 1, sessionId: "s", op, prio, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: label, version: PLUGIN_VERSION, writtenAt: at, body,
  });
  renameSync(tmp, sb.path(`outbox/${name}`));
}

/** Relay uploads of session "s", in arrival order, by the label sealed in their blob ("end" when blob-less). */
async function arrivals(sb: Sandbox): Promise<string[]> {
  const posts = sb.relay.find("POST /v1/cc/event").filter((r) => r.headers["x-cc-role"] === undefined && r.json?.sessionId === "s");
  return Promise.all(posts.map(async (r) => (r.json.blob ? (await sb.phone.open(r.json.blob)).label : "end")));
}

/** Hold the session's uploads open until released, one gate per label. */
function gates(sb: Sandbox, held: string[]) {
  const open = new Map(held.map((l) => { let release!: () => void; const p = new Promise<void>((r) => { release = r; }); return [l, { p, release }] as const; }));
  sb.relay.on("POST /v1/cc/event", async (r) => {
    if (r.headers["x-cc-role"] || r.json?.sessionId !== "s" || !r.json.blob) return undefined;
    await open.get((await sb.phone.open(r.json.blob)).label)?.p;
    return undefined;
  });
  return (label: string) => open.get(label)!.release();
}

spec("BS-TR-19", "waiting prio-0 updates are merged into the newest frame; important frames are never merged", async (sb) => {
  const release = gates(sb, ["P1"]);
  await sb.helper.start({ env: helperEnv });
  await writeFrame(sb, "P1");
  await sb.waitFor(async () => (await arrivals(sb)).length === 1, { what: "P1 on its way" });

  await writeFrame(sb, "P2");
  await writeFrame(sb, "I", "update", 1);
  await writeFrame(sb, "P3");
  await writeFrame(sb, "D", "done");
  await sb.waitFor(async () => (await arrivals(sb)).includes("D"), { what: "the done delivered while P1 is still on its way" });
  release("P1");
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "an empty outbox" });

  // P2 and P3 were never sent: each had a newer frame waiting. The newest state (D) arrived last.
  expect(await arrivals(sb)).toEqual(["P1", "I", "D"]);
});

spec("BS-TR-20", "an important frame passes a prio-0 update on its way, but never another important frame; a blob-less end waits for everything", async (sb) => {
  const release = gates(sb, ["P1", "I1", "P2"]);
  await sb.helper.start({ env: helperEnv });
  await writeFrame(sb, "P1");
  await sb.waitFor(async () => (await arrivals(sb)).length === 1, { what: "P1 on its way" });

  // Rule 4: the prio-1 frame goes at once, while P1 is still unanswered.
  await writeFrame(sb, "I1", "update", 1);
  await sb.waitFor(async () => (await arrivals(sb)).length === 2, { what: "I1 sent past the plain P1" });
  const p1 = sb.relay.find("POST /v1/cc/event").find((r) => r.headers["x-cc-role"] === undefined && r.json?.sessionId === "s")!;
  expect(p1.status).toBeUndefined(); // still unanswered

  // Rule 5: a second important frame waits for the first.
  await writeFrame(sb, "I2", "update", 1);
  await Bun.sleep(SCANS_MS);
  expect(await arrivals(sb)).toEqual(["P1", "I1"]);
  release("I1");
  await sb.waitFor(async () => (await arrivals(sb)).length === 3, { what: "I2 once I1 is answered" });
  release("P1");
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "an empty outbox" });

  // A blob-less end (the relay's hard delete) never overtakes anything on its way.
  await writeFrame(sb, "P2");
  await sb.waitFor(async () => (await arrivals(sb)).length === 4, { what: "P2 on its way" });
  await writeFrame(sb, "E", "end", 0, false);
  await Bun.sleep(SCANS_MS);
  expect(await arrivals(sb)).toEqual(["P1", "I1", "I2", "P2"]);
  release("P2");
  await sb.waitFor(async () => (await arrivals(sb)).length === 5, { what: "the end once P2 is answered" });
  expect(await arrivals(sb)).toEqual(["P1", "I1", "I2", "P2", "end"]);
});
