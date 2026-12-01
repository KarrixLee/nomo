// Round 3, pressure (NOM-246): ~40 concurrent sessions across Claude, Codex, Cursor, Devin and Antigravity,
// hooks back to back for 5 minutes with sessions starting and ending throughout, and relay trouble in the
// middle: 60 s of 2 s answers, then 30 s of 503s, then recovery. Then a 5-minute idle tail.
// Measures hook latency per agent, helper CPU and memory, outbox depth and drain time, and dumps every relay
// request, every hook's effect on its record and the final records for analyze.ts's queue checks.
// The same worker i and session k give the same session id and event sequence in both engines.
import { appendFileSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { antigravity, claude, codex, codexNotify, cursor, devin, ENGINE, finish, log, P, pct, rolloutLines, SCALE, spawnHook, type Step, startRound } from "./common";

const BURST = 300_000 * SCALE, TAIL = 300_000 * SCALE, WORKERS = Number(process.env.PRESSURE_WORKERS ?? 40);
const SLOW_AT = 120_000 * SCALE, SLOW_FOR = 60_000 * SCALE, ERR_FOR = 30_000 * SCALE;
const AGENTS = ["claude", "codex", "cursor", "devin", "antigravity"] as const;

const { sb, helper, env, stopping } = await startRound({ DEVIN_PROJECT_DIR: "/tmp/proj/api" });
const HP = helper.pid;
let start = Date.now();
const T0 = () => (Date.now() - start) / 1000;

// relay trouble, switched by timers relative to the burst's start
let relayMode: "ok" | "slow" | "503" = "ok";
sb.relay.on("POST /v1/cc/*", async () => {
  if (relayMode === "slow") { await Bun.sleep(2000); return undefined; }
  if (relayMode === "503") return { status: 503, json: { error: "overloaded" } };
  return undefined;
});

const lat: Record<string, number[]> = {}, latPhase: Record<string, number[]> = {}, errs: string[] = [];
let fired = 0;
async function hook(agent: string, s: Step) {
  const r = await spawnHook(env, sb.home, s.entry, s.stdin, s.args ?? []).done;
  fired++;
  const key = s.entry === "codex-notify" ? "codex-notify" : agent;
  (lat[key] ??= []).push(r.ms);
  (latPhase[`${key}|${relayMode}`] ??= []).push(r.ms);
  if (r.code !== 0 || r.err.trim() || r.out.trim()) {
    errs.push(`${s.entry} code=${r.code} ${r.err.slice(-200)} ${r.out.slice(0, 100)}`);
    log(`hook-issue ${s.entry} ${JSON.stringify(s.args ?? [])} code=${r.code} ms=${r.ms.toFixed(0)} stderr=${JSON.stringify(r.err.slice(-300))} stdout=${JSON.stringify(r.out.slice(0, 200))}`);
  }
}

type Life = { start: Step[]; loop: Step[]; end: Step[] };
function life(agent: string, id: string): Life {
  switch (agent) {
    case "claude": return { start: [claude(id, "SessionStart", { source: "startup" }), claude(id, "UserPromptSubmit", { prompt: "hi" })], loop: [claude(id, "PreToolUse", { tool_name: "Bash", tool_input: { command: "ls" } }), claude(id, "PostToolUse", { tool_name: "Bash", tool_input: { command: "ls" } })], end: [claude(id, "Stop"), claude(id, "SessionEnd", { reason: "exit" })] };
    case "codex": { const tp = sb.codexRollout(id, rolloutLines(id));
      return { start: [codex(id, tp, "SessionStart", { source: "startup" }), codex(id, tp, "UserPromptSubmit", { prompt: "Fix the parser" })], loop: [codex(id, tp, "PreToolUse", { tool_name: "shell" }), codex(id, tp, "PostToolUse", { tool_name: "shell" })], end: [codex(id, tp, "Stop"), codexNotify(id), codex(id, tp, "SessionEnd")] }; }
    case "cursor": return { start: [cursor(id, "sessionStart", { session_id: id }), cursor(id, "beforeSubmitPrompt", { prompt: "Fix the flaky retry test" })], loop: [cursor(id, "postToolUse", { tool_name: "Shell", tool_input: { command: "ls" } }), cursor(id, "afterFileEdit", { file_path: "/tmp/x/api/a.ts" })], end: [cursor(id, "stop", { status: "completed" }), cursor(id, "sessionEnd", { session_id: id, reason: "user_close" })] };
    case "devin": return { start: [devin(id, "SessionStart"), devin(id, "UserPromptSubmit", { prompt: "fix the login bug" })], loop: [devin(id, "PreToolUse", { tool_name: "exec", tool_input: { command: "ls" } }), devin(id, "PostToolUse", { tool_name: "exec", tool_input: { command: "ls" } })], end: [devin(id, "Stop"), devin(id, "SessionEnd")] };
    default: return { start: [antigravity(id, "SessionStart"), antigravity(id, "PreInvocation")], loop: [antigravity(id, "PreToolUse"), antigravity(id, "PostInvocation"), antigravity(id, "PreInvocation")], end: [antigravity(id, "Stop")] };
  }
}
const rng = (seed: number) => () => { seed |= 0; seed = (seed + 0x6d2b79f5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
const hex = (n: number, len: number) => n.toString(16).padStart(len, "0").slice(-len);
const sid = (agent: string, i: number, k: number) => agent === "devin" ? `press-w${i}-s${k}` : agent === "codex" ? `019a0000-0000-7000-8000-${hex(i, 6)}${hex(k, 6)}` : `c0ffee00-${hex(i, 4)}-4000-8000-${hex(k, 12)}`;
type Written = { sid: string; agent: string; entry: string; event: string; exitAt: number; lastEnvTs?: number; op?: string; prio?: number; lastEvent?: string; recordGone: boolean };
const written: Written[] = [];
const sessDir = join(sb.ccDir, "sessions"), outboxDir = join(sb.ccDir, "outbox");
const readRec = (id: string) => { try { return JSON.parse(readFileSync(join(sessDir, `${id}.json`), "utf8")); } catch { return null; } };
const evName = (s: Step) => (s.stdin as { hook_event_name?: string } | undefined)?.hook_event_name ?? s.args?.[0] ?? s.entry;
let sessionsStarted = 0, sessionsEnded = 0;
async function worker(i: number, until: number) {
  const agent = AGENTS[i % AGENTS.length]!, r = rng(1000 + i), leaveOpen = i % 4 === 3;
  await Bun.sleep(r() * 3000); // stagger
  for (let k = 0; Date.now() < until && !stopping(); k++) {
    const id = sid(agent, i, k);
    sessionsStarted++;
    const l = life(agent, id), n = 10 + Math.floor(r() * 30);
    // a Claude session asks for permission now and then (prio 1 "needs you" through the status hook)
    const loop = Array.from({ length: n }, (_, j) => agent === "claude" && j % 9 === 4 ? claude(id, "PermissionRequest", { tool_name: "Bash", tool_input: { command: "rm -rf build" } }) : l.loop[j % l.loop.length]!);
    const steps = [...l.start, ...loop, ...l.end];
    let j = 0;
    for (const s of steps) {
      if (stopping()) return;
      if (leaveOpen && Date.now() >= until && j >= l.start.length && j < steps.length - l.end.length) break; // this one stays live
      await hook(agent, s);
      const rec = readRec(id);
      written.push({ sid: id, agent, entry: s.entry, event: evName(s), exitAt: Date.now(), lastEnvTs: rec?.lastEnvTs, op: rec?.op, prio: rec?.prio, lastEvent: rec?.lastEvent, recordGone: !rec });
      j++;
      await Bun.sleep(200 + r() * 500);
    }
    if (j === steps.length) sessionsEnded++;
  }
}

// ── sampling ──
const text = async (argv: string[]) => { const p = Bun.spawn(argv, { stdout: "pipe", stderr: "ignore" }); const t = await new Response(p.stdout).text(); await p.exited; return t; };
const cpuSec = async () => { const m = /^(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)$/.exec((await text(["ps", "-o", "time=", "-p", String(HP)])).trim()); return m ? Number(m[1] ?? 0) * 3600 + Number(m[2]) * 60 + Number(m[3]) : NaN; };
const count = (d: string, f: (n: string) => boolean) => { try { return readdirSync(d).filter(f).length; } catch { return -1; } };
const depth = () => count(outboxDir, (n) => n.endsWith(".json"));
const depthSeries: [number, number][] = [];
async function sample(label: string) {
  const fp = process.platform === "darwin" ? await text(["footprint", "-p", String(HP), "--noCategories"]) : "";
  const cur = /phys_footprint:\s+(\S+ \S+)/.exec(fp)?.[1], peak = /phys_footprint_peak:\s+(\S+ \S+)/.exec(fp)?.[1];
  const rss = (await text(["ps", "-o", "rss=", "-p", String(HP)])).trim();
  appendFileSync(P("samples"), `${Math.floor(Date.now() / 1000)} t=${T0().toFixed(0)} ${label} fp=${cur} peak=${peak} rssKB=${rss} cpu=${(await cpuSec()).toFixed(2)} outbox=${depth()} records=${count(sessDir, (n) => n.endsWith(".json"))} hooks=${fired} relayReq=${sb.relay.requests.length} load=${(await text(["sysctl", "-n", "vm.loadavg"])).trim()}\n`);
}

// ── run ──
await Bun.sleep(5000); // settle after the helper's start
start = Date.now();
const depthTimer = setInterval(() => depthSeries.push([Math.round(T0()), depth()]), 1000);
await sample("start");
const sampler = setInterval(() => void sample("s"), 15_000);
log(`burst ${WORKERS} workers ${BURST / 1000}s`);
const cpu0 = await cpuSec();
let recoveredAt = 0;
setTimeout(() => { relayMode = "slow"; log("relay slow (2 s)"); }, SLOW_AT);
setTimeout(() => { relayMode = "503"; log("relay 503"); }, SLOW_AT + SLOW_FOR);
setTimeout(() => { relayMode = "ok"; recoveredAt = Date.now(); log(`relay recovered, outbox=${depth()}`); }, SLOW_AT + SLOW_FOR + ERR_FOR);
const burstEnd = Date.now() + BURST;
await Promise.all(Array.from({ length: WORKERS }, (_, i) => worker(i, burstEnd)));
const burstWall = T0(), cpu1 = await cpuSec();
log(`burst done hooks=${fired} rate=${(fired / burstWall).toFixed(1)}/s sessions started=${sessionsStarted} ended=${sessionsEnded} outbox=${depth()}`);
await Bun.sleep(30_000 * SCALE);
const cpuTail0 = await cpuSec(), tailIdle0 = Date.now();
await Bun.sleep(TAIL - 30_000 * SCALE);
const cpuTail1 = await cpuSec(), tailIdle1 = Date.now();
clearInterval(sampler);
clearInterval(depthTimer);
await sample("tail-end");

// ── accounting ──
const stat = (v: number[]) => ({ n: v.length, p50: +pct(v, 0.5).toFixed(1), p95: +pct(v, 0.95).toFixed(1), p99: +pct(v, 0.99).toFixed(1), max: +Math.max(...v).toFixed(1) });
const ev = sb.relay.requests.filter((r) => r.route === "POST /v1/cc/event");
const kind = (r: { headers: Record<string, string> }) => (r.headers["x-cc-role"] === "watchdog" ? "watchdog" : "hook");
const tally: Record<string, number> = {};
for (const r of ev) { const dropped = (r.reply as { dropped?: string } | undefined)?.dropped; const k = `${kind(r)}:${r.status}${dropped ? `:${dropped}` : ""}`; tally[k] = (tally[k] ?? 0) + 1; }
const threads = (await text(["ps", "-M", "-p", String(HP)])).trim().split("\n").length - 1;
const fds = (await text(["lsof", "-p", String(HP)])).trim().split("\n").length - 1;
await sb.helper.stop(); // SIGTERM: the helper writes its final outbox-stats line
const stats = sb.trace("outbox-stats");
const sum = (k: string) => stats.reduce((a, s) => a + (Number(s[k]) || 0), 0);
const merge = (k: string) => stats.reduce((a: Record<string, number>, s) => { for (const [n, v] of Object.entries((s[k] as Record<string, number>) ?? {})) a[n] = (a[n] ?? 0) + v; return a; }, {});
const rec = (recoveredAt - start) / 1000;
const drainedAt = depthSeries.find(([t, d]) => t >= rec && d === 0)?.[0];
const result = {
  engine: ENGINE, hooks: fired, rate: +(fired / burstWall).toFixed(1), sessionsStarted, sessionsEnded, hookErrors: errs.length, errSamples: errs.slice(0, 5),
  latency: Object.fromEntries(Object.entries(lat).map(([k, v]) => [k, stat(v)])),
  latencyByRelayPhase: Object.fromEntries(Object.entries(latPhase).map(([k, v]) => [k, stat(v)])),
  cpu: { burstSec: +(cpu1 - cpu0).toFixed(2), burstPct: +(((cpu1 - cpu0) / burstWall) * 100).toFixed(2), tailSec: +(cpuTail1 - cpuTail0).toFixed(3), tailPct: +(((cpuTail1 - cpuTail0) / ((tailIdle1 - tailIdle0) / 1000)) * 100).toFixed(3) },
  outbox: { peakDepth: Math.max(...depthSeries.map(([, d]) => d)), depthAtRecovery: depthSeries.find(([t]) => t >= rec)?.[1], drainSecAfterRecovery: drainedAt === undefined ? null : drainedAt - Math.ceil(rec), finalDepth: depth() },
  delivery: { relayEventPosts: ev.length, tally, outboxStats: { written: sum("written"), sent: sum("sent"), merged: sum("merged"), failed: sum("failed"), dropped: merge("dropped"), fallbacks: merge("fallbacks") } },
  endResources: { threads, fds }, records: count(sessDir, (n) => n.endsWith(".json")), relayViolations: sb.relay.violations.slice(0, 5), relayViolationCount: sb.relay.violations.length,
  window: { start, slowAt: start + SLOW_AT, errAt: start + SLOW_AT + SLOW_FOR, recoveredAt, burstEnd },
};
writeFileSync(P("result.json"), JSON.stringify(result, null, 1));
const open = async (blob: unknown) => { try { return typeof blob === "string" ? await sb.phone.open(blob) : null; } catch { return null; } };
const dump = [];
for (const r of sb.relay.requests) {
  const j = (r.json ?? {}) as Record<string, unknown>;
  const st = r.route === "POST /v1/cc/event" ? await open(j.blob) : null;
  dump.push({ n: r.n, route: r.route, at: r.at, abortedAt: r.abortedAt, status: r.status, dropped: (r.reply as { dropped?: string } | undefined)?.dropped, role: r.headers["x-cc-role"], sessionId: j.sessionId, op: j.op, prio: j.prio, ts: j.ts, stStatus: st?.status, st: st ? Object.fromEntries(Object.entries(st).filter(([k]) => k !== "dbg")) : undefined, blobHash: typeof j.blob === "string" ? Bun.hash(j.blob).toString(16) : undefined });
}
writeFileSync(P("relay.json"), JSON.stringify(dump));
writeFileSync(P("written.json"), JSON.stringify(written));
const finalRecs: Record<string, unknown> = {};
for (const n of readdirSync(sessDir).filter((n) => n.endsWith(".json"))) {
  const r = readRec(n.slice(0, -5));
  if (r) finalRecs[n.slice(0, -5)] = { lastEnvTs: r.lastEnvTs, op: r.op, prio: r.prio, lastEvent: r.lastEvent, blobHash: typeof r.blob === "string" ? Bun.hash(r.blob).toString(16) : undefined, status: (await open(r.blob))?.status };
}
writeFileSync(P("records-final.json"), JSON.stringify(finalRecs));
writeFileSync(P("relay-sessions.json"), JSON.stringify(Object.fromEntries(sb.relay.sessions)));
writeFileSync(P("depth.json"), JSON.stringify(depthSeries));
await finish();
