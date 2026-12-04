// WDA: Live-session discovery and provisional reconcile — a Codex TUI fires no hook at open, so the
// helper finds it in the process table and surfaces a provisional row, then retires that row once the
// real session reports.
import { expect } from "bun:test";
import { hostname } from "node:os";
import { expectJson, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const eventsFor = (sb: { relay: { find(r: string): any[] } }, id: string) => sb.relay.find("POST /v1/cc/event").filter((p) => p.json.sessionId === id);

spec("BS-WDA-33", "an idle interactive Codex TUI is surfaced as a provisional row, written even when the POST times out", { timeoutMs: 40_000 }, async (sb) => {
  // A real process with a controlling tty and a cwd — discovery reads both from the system, no fake ps.
  const tui = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/proj") });
  await sb.helper.sweepOnce({ env: quiet });

  const id = `codex-pid-${tui.pid}`;
  const [post, ...more] = eventsFor(sb, id);
  expect(more).toEqual([]);
  expectJson(post!.json, { v: 2, sessionId: id, op: "done", prio: 0, ts: expect.any(Number), blob: expect.any(String) });
  const blob = await sb.phone.open(post!.json.blob);
  expect(blob).toMatchObject({ status: "done", title: "proj", label: "proj", machine: TEST_PAIRING.machineName, agent: "codex", sid: id });
  expect(blob).not.toHaveProperty("detail");
  const rec = sb.file(`sessions/${id}.json`);
  expect(rec.mode).toBe("0600");
  expect(rec.json()).toMatchObject({ provisional: true, pid: tui.pid, agent: "codex", op: "done", lastEvent: "done", tuiCwd: expect.stringMatching(/\/w\/proj$/), tuiStartedAt: expect.any(Number) });

  // No machineName in config.json: the hostname without `.local`.
  const { machineName: _, ...noName } = sb.file("config.json").json();
  sb.write("config.json", noName);
  const named = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/named") });
  await sb.helper.sweepOnce({ env: quiet });
  const [namedPost] = eventsFor(sb, `codex-pid-${named.pid}`);
  expect((await sb.phone.open(namedPost!.json.blob)).machine).toBe(hostname().replace(/\.local$/, ""));

  // A start that timed out may still have landed: the record is kept. A revoked one (404) is not.
  sb.relay.on("POST /v1/cc/event", { delayMs: 3000 });
  const slow = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/slow") });
  await sb.helper.sweepOnce({ env: quiet });
  expect(eventsFor(sb, `codex-pid-${slow.pid}`)).toHaveLength(1);
  expect(sb.file(`sessions/codex-pid-${slow.pid}.json`).exists).toBe(true);

  sb.relay.on("POST /v1/cc/event", { status: 404, json: { error: "not found" } });
  const gone = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/gone") });
  await sb.helper.sweepOnce({ env: quiet });
  expect(eventsFor(sb, `codex-pid-${gone.pid}`)).toHaveLength(1);
  expect(sb.file(`sessions/codex-pid-${gone.pid}.json`).exists).toBe(false);
});

spec("BS-WDA-34", "a provisional row whose pid a real Codex session now owns is ended before the sweep (kept on 500)", async (sb) => {
  const pid = sb.livePid();
  const sentinel = `codex-pid-${pid}`;
  sb.record(sentinel, { agent: "codex", pid, provisional: true, op: "done", lastEvent: "done", sentDone: true, title: "proj" });
  sb.record("real", { agent: "codex", pid, title: "T" });
  let failed = false;
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.sessionId === sentinel && !failed ? (failed = true, { status: 500, json: { error: "boom" } }) : undefined));
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(true);
  expect(sb.trace("provisional-end")).toContainEqual(expect.objectContaining({ sessionId: sentinel, by: "sweep", outcome: "failed", status: 500 }));
  await sb.helper.sweepOnce({ env: quiet });

  const posts = eventsFor(sb, sentinel);
  expect(posts.map((p) => p.status)).toEqual([500, 200]);
  expect(eventsFor(sb, "real")).toEqual([]);
  for (const p of posts) expectJson(p.json, { v: 2, sessionId: sentinel, op: "end", prio: 0, ts: expect.any(Number) });
  expect(sb.file(`sessions/${sentinel}.json`).exists).toBe(false);
  expect(sb.file("sessions/real.json").exists).toBe(true);
});
