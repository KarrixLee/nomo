// Round 2, mixed providers (NOM-246): one helper fed by every agent's hooks — Claude, Codex (status and
// notify), Cursor, Devin, Antigravity — and OpenCode's plugin through the engine's opencode-bridge. First
// each agent alone (so a memory step can be pinned on one agent), then quiet, then all interleaved, then
// quiet; about 31 minutes. A hook every 5 s; run.ts samples the helper every 30 s.
import { antigravity, claude, codex, codexNotify, cursor, devin, finish, log, rolloutLines, SCALE, spawnHook, type Step, startRound } from "./common";

const MIN = 60_000 * SCALE;
export const PLAN: [string, number][] = [["block", 7.5], ["quiet", 7.5], ["mixed", 7], ["quiet", 9]];

if (import.meta.main) {
  const { sb, env, stopping } = await startRound({ DEVIN_PROJECT_DIR: "/tmp/proj/api" });
  const rollouts = new Map<string, string>();
  const rollout = (id: string) => rollouts.get(id) ?? (rollouts.set(id, sb.codexRollout(id, rolloutLines(id))), rollouts.get(id)!);
  const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
  const CYCLES: Record<string, (id: string) => Step[]> = {
    claude: (id) => [claude(id, "UserPromptSubmit", { prompt: "hi" }), claude(id, "PreToolUse", { tool_name: "Bash", tool_input: { command: "ls" } }), claude(id, "PostToolUse", { tool_name: "Bash", tool_input: { command: "ls" } }), claude(id, "Stop")],
    codex: (id) => [codex(id, rollout(id), "UserPromptSubmit", { prompt: "Fix the parser" }), codex(id, rollout(id), "PreToolUse", { tool_name: "shell" }), codex(id, rollout(id), "PostToolUse", { tool_name: "shell" }), codex(id, rollout(id), "Stop"), codexNotify(id)],
    cursor: (id) => [cursor(id, "beforeSubmitPrompt", { prompt: "Fix the flaky retry test" }), cursor(id, "postToolUse", { tool_name: "Shell", tool_input: { command: "ls" } }), cursor(id, "afterFileEdit", { file_path: "/tmp/x/api/a.ts", edits: [] }), cursor(id, "stop", { status: "completed" })],
    devin: (id) => [devin(id, "UserPromptSubmit", { prompt: "fix the login bug" }), devin(id, "PostToolUse", { tool_name: "exec", tool_input: { command: "ls" } }), devin(id, "Stop")],
    antigravity: (id) => [antigravity(id, "PreInvocation"), antigravity(id, "PostInvocation"), antigravity(id, "Stop")],
  };
  const IDS: Record<string, [string, string]> = {
    claude: ["claude-s1", "claude-s2"], codex: ["019a0000-0000-7000-8000-0000000c0001", "019a0000-0000-7000-8000-0000000c0002"],
    cursor: ["c0ffee00-aaaa-4bbb-8ccc-000000000001", "c0ffee00-aaaa-4bbb-8ccc-000000000002"],
    devin: ["brawny-shirt", "lucky-otter"], antigravity: ["c0ffee00-0000-4000-8000-000000000001", "c0ffee00-0000-4000-8000-000000000002"],
  };
  const AGENTS = [...Object.keys(CYCLES), "opencode"];
  const counter: Record<string, number> = {};
  const stats: Record<string, { n: number; fail: number; ms: number[] }> = {};
  let oc = 0;
  async function step(agent: string) {
    if (agent === "opencode") { // one whole 1.x turn through the plugin and the engine's bridge
      const S = `ses_mixed_${oc++ % 2}`;
      const t = performance.now();
      const { r } = await sb.opencode({ mode: "v1", client: {}, steps: [
        ev("session.created", { info: { id: S, title: "Fix the bug", time: { created: Date.now() } } }),
        ev("message.updated", { info: { role: "assistant", sessionID: S, providerID: "anthropic", modelID: "claude-sonnet-4-5" } }),
        ev("session.status", { sessionID: S, status: { type: "busy" } }), { sleep: 300 },
        ev("session.idle", { sessionID: S }), { sleep: 300 },
      ] });
      const st = (stats["opencode:turn"] ??= { n: 0, fail: 0, ms: [] });
      st.n++; st.ms.push(performance.now() - t);
      if (r.exitCode !== 0 || r.stderr.trim()) { st.fail++; log(`hook-issue opencode code=${r.exitCode} ${r.stderr.slice(-300)}`); }
      return;
    }
    const k = (counter[agent] = (counter[agent] ?? 0) + 1) - 1;
    const len = CYCLES[agent]!("x").length;
    const s = CYCLES[agent]!(IDS[agent]![Math.floor(k / len) % 2]!)[k % len]!;
    const r = await spawnHook(env, sb.home, s.entry, s.stdin, s.args ?? []).done;
    const st = (stats[`${agent}:${s.entry}`] ??= { n: 0, fail: 0, ms: [] });
    st.n++; st.ms.push(r.ms);
    if (r.code !== 0 || r.err.trim() || r.out.trim()) { st.fail++; log(`hook-issue ${s.entry} ${JSON.stringify(s.args ?? [])} code=${r.code} stderr=${JSON.stringify(r.err.slice(-300))}`); }
  }
  for (const [phase, mins] of PLAN) {
    log(`phase ${phase} ${mins}min`);
    const end = Date.now() + mins * MIN;
    if (phase === "block") {
      const per = (mins * MIN) / AGENTS.length;
      for (const a of AGENTS) { log(`block ${a}`); const bend = Date.now() + per; while (Date.now() < bend && !stopping()) { await step(a); await Bun.sleep(5_000); } }
    } else if (phase === "mixed") { let i = 0; while (Date.now() < end && !stopping()) { await step(AGENTS[i++ % AGENTS.length]!); await Bun.sleep(5_000); } }
    else await Bun.sleep(Math.max(0, end - Date.now()));
  }
  const routes: Record<string, number> = {};
  for (const r of sb.relay.requests) routes[r.route] = (routes[r.route] ?? 0) + 1;
  const hooks = Object.fromEntries(Object.entries(stats).map(([k, v]) => [k, { n: v.n, fail: v.fail, p50ms: +[...v.ms].sort((a, b) => a - b)[Math.floor(v.ms.length / 2)]!.toFixed(1) }]));
  log(`summary ${JSON.stringify({ relayRequests: sb.relay.requests.length, violations: sb.relay.violations.length, routes, hooks, records: sb.ls("sessions").length })}`);
  await finish();
}
