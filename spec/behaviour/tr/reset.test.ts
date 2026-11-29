// TR: `reset` (checklist TR-141…TR-144), and the outbox's per-session drop it relies on (TR-30).
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { expectJson, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

/** A valid outbox frame of `sessionId`, as a hook writes it (name dated `writtenAt`). */
function frame(sb: Sandbox, sessionId: string, writtenAt: number, n: number, held = false): string {
  const body = { v: 2, sessionId, op: held ? "end" : "update", prio: 0, ts: writtenAt, ...(held ? {} : { blob: "AAAA" }) };
  const name = `${writtenAt}-4242-${n}${held ? ".held" : ""}.json`;
  sb.write(`outbox/${name}`, {
    v: 1, sessionId, op: body.op, prio: 0, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse",
    version: PLUGIN_VERSION, writtenAt, body,
  });
  return name;
}

const LAST = (cmd: string) => `Pairing and keys were not touched — to disconnect this computer, run ${cmd}, or your agent's unpair command.`;

spec("BS-TR-56", "reset stops only a verified watchdog, ends and clears stale rows (outbox frames first), keeps live ones; exact lines", async (sb) => {
  const t0 = Date.now();
  const watchdog = sb.liveProcess("bun /x/plugin/dist/cc-watchdog.mjs");
  sb.write("watchdog.pid", `${watchdog.pid} ${PLUGIN_VERSION}`);
  sb.record("live");
  sb.record("dead", { pid: await sb.deadPid() });
  sb.record("ghost", { provisional: true });
  sb.write("sessions/corrupt.json", "{not json");
  sb.write("sessions/live.devin-allow", "{}");
  const deadFrames = [frame(sb, "dead", t0 - 2000, 0), frame(sb, "dead", t0 - 1000, 1, true)];
  const liveFrame = frame(sb, "live", t0 - 1000, 2);

  let r = await sb.run("reset");

  expect(r.exitCode).toBe(0);
  expect(r.stdout.split("\n")).toEqual([
    "Stopped the watchdog (it restarts automatically on your next session).",
    "Cleared 3 stale session records (3 end signals delivered to your phone).",
    "Left 1 live session untouched.",
    "No activity to send yet.",
    LAST("nomo unpair (or bunx nomo-ai unpair)"),
    "",
  ]);
  expect(sb.file("watchdog.pid").exists).toBe(false);
  await sb.waitFor(() => { try { process.kill(watchdog.pid, 0); return false; } catch { return true; } }, { what: "the watchdog to exit on SIGTERM", timeoutMs: 2000 });

  const ends = sb.relay.find("POST /v1/cc/event");
  expect(ends.map((e) => e.json.sessionId).sort()).toEqual(["corrupt", "dead", "ghost"]);
  for (const e of ends) {
    expectJson(e.json, { v: 2, sessionId: e.json.sessionId, op: "end", prio: 0, ts: expect.any(Number) });
    expect(e.headers).toMatchObject({
      "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret,
      "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on",
    });
    expect(e.headers["x-cc-role"]).toBeUndefined();
  }
  expect(sb.ls("sessions")).toEqual(["live.json"]);
  expect(sb.ls("outbox")).toEqual([liveFrame]);
  for (const f of deadFrames) expect(sb.file(`outbox/${f}`).exists).toBe(false);

  // A pidfile pid that is not a watchdog is never killed; unpaired, rows are cleared locally only.
  rmSync(sb.path("config.json"));
  const stranger = sb.liveProcess();
  sb.write("watchdog.pid", `${stranger.pid} ${PLUGIN_VERSION}`);
  sb.record("dead", { pid: await sb.deadPid() });

  r = await sb.run("reset");
  expect(r.stdout.split("\n")).toEqual([
    "Removed a stale watchdog pidfile (no watchdog was running).",
    "Cleared 1 stale session record (not paired — cleared locally only).",
    "Left 1 live session untouched.",
    LAST("nomo unpair (or bunx nomo-ai unpair)"),
    "",
  ]);
  expect(sb.file("watchdog.pid").exists).toBe(false);
  expect(() => process.kill(stranger.pid, 0)).not.toThrow();
  expect(sb.relay.find("POST /v1/cc/event")).toHaveLength(3);

  // The installer's short-command record picks the last line's command.
  for (const [rec, cmd] of [["1", "nomo unpair"], ["0", "bunx nomo-ai unpair"]]) {
    sb.write("short-command", rec);
    r = await sb.run("reset");
    expect(r.stdout.split("\n")).toEqual(["No watchdog running.", "No stale sessions to clear.", "Left 1 live session untouched.", LAST(cmd), ""]);
  }
});
