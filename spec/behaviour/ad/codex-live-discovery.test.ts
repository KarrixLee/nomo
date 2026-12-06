// AD: Codex live discovery — a retired owner marker keeps its TUI hidden, but never a newer process on that pid.
import { expect } from "bun:test";
import { spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-AD-22", "a retired marker suppresses rediscovery of a TUI started before retiredAt, not of one started after", async (sb) => {
  const longAgo = Date.now() - 60_000;
  const retired = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/retired") });
  const reused = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/reused") });
  const marker = (pid: number, retiredAt: number) => ({ pid, machine: TEST_PAIRING.machineName, label: "proj", ts: longAgo, agent: "codex", tuiPid: pid, retiredAt });
  sb.write("sessions/gone-1.json", marker(retired.pid, Date.now())); // its TUI started before the retirement
  sb.write("sessions/gone-2.json", marker(reused.pid, longAgo)); // retired before this process existed: pid reuse
  await sb.helper.sweepOnce({ env: quiet });

  const posted = new Set(sb.relay.events().map((e) => e.sessionId));
  expect(posted.has(`codex-pid-${retired.pid}`)).toBe(false);
  expect(posted.has(`codex-pid-${reused.pid}`)).toBe(true);
  expect(posted.has("gone-1") || posted.has("gone-2")).toBe(false); // a live marker is bookkeeping, never sent
  expect(sb.file(`sessions/codex-pid-${reused.pid}.json`).json()).toMatchObject({ provisional: true, pid: reused.pid });
  expect(sb.file("sessions/gone-1.json").json()).toMatchObject({ retiredAt: expect.any(Number) });
});
