// AG: OpenCode event POST (src/opencode/state.ts `postOcEvent`) — the built plugin driven by `sb.opencode` (harness/opencode-driver.mjs).
import { expect } from "bun:test";
import { join } from "node:path";
import { spec } from "../../harness";

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });

spec("BS-AG-298", "in free mode no frame is sent, the record is still written, and a done counts as delivered", async (sb) => {
  const S = "ses_298";
  sb.write("free-mode", String(Date.now()));
  const go = join(sb.root, "tmp", "go");
  const run = sb.opencode({ mode: "v1", steps: [ev("session.created", { info: { id: S, title: "T" } }), busy(S), { sleep: 150 }, { waitFile: `${go}1` }, ev("session.idle", { sessionID: S }), { sleep: 150 }, { waitFile: go }] });
  await sb.waitFor(() => sb.file(`sessions/${S}.json`).exists, { what: "the working record" });
  expect(sb.file(`sessions/${S}.json`).json()).toMatchObject({ agent: "opencode", op: "start" });
  sb.write(`${go}1`, "");
  await sb.waitFor(() => sb.file(`sessions/${S}.json`).json().op === "done", { what: "the done record" });
  await Bun.sleep(200);
  const done = sb.file(`sessions/${S}.json`).json();
  sb.write(go, "");
  await run;
  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]);
  expect(done.donePending).toBeUndefined(); // settled: nothing is owed to a relay we were told not to use
});
