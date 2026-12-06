// Round 1, steady state (NOM-246): one helper under light Claude traffic, then quiet, for about 31 minutes.
// Two sessions alternate a hook every 5 s while "active". run.ts samples the helper (footprint, RSS, CPU,
// threads, open files) every minute and reads idle CPU over the quiet windows.
import { claude, finish, log, SCALE, spawnHook, startRound } from "./common";

const MIN = 60_000 * SCALE;
// minutes from the helper's start: active 0-8, quiet 8-15, active 15-22, quiet 22-31.
export const PLAN: [string, number][] = [["active", 8], ["quiet", 7], ["active", 7], ["quiet", 9]];

if (import.meta.main) {
  const { sb, env, stopping } = await startRound();
  const cycle = ["UserPromptSubmit", "PreToolUse", "PostToolUse", "PreToolUse", "PostToolUse", "Stop"];
  let n = 0, fails = 0;
  for (const [phase, mins] of PLAN) {
    log(`phase ${phase} ${mins}min`);
    const end = Date.now() + mins * MIN;
    while (phase === "active" && Date.now() < end && !stopping()) {
      const ev = cycle[Math.floor(n / 2) % cycle.length]!;
      const x = ev === "UserPromptSubmit" ? { prompt: "hi" } : ev.endsWith("ToolUse") ? { tool_name: "Bash", tool_input: { command: "ls" } } : {};
      const s = claude(n % 2 ? "steady-s2" : "steady-s1", ev, x);
      const r = await spawnHook(env, sb.home, s.entry, s.stdin).done;
      n++;
      if (r.code !== 0 || r.err.trim()) { fails++; log(`hook-issue ${ev} code=${r.code} ${r.err.slice(-200)}`); }
      await Bun.sleep(5_000);
    }
    if (phase === "quiet") await Bun.sleep(Math.max(0, end - Date.now()));
  }
  log(`summary ${JSON.stringify({ hooks: n, hookFails: fails, relayRequests: sb.relay.requests.length, violations: sb.relay.violations.length })}`);
  await finish();
}
