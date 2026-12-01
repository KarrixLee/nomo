// The pressure rounds' analysis (tools/pressure/README.md): tables and pass/fail checks from a round's output
// directory. run.ts calls these after each round; `bun tools/pressure/analyze.ts <outdir> [round…]` re-reads
// a kept run.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export interface Report { title: string; table: string[]; failures: string[]; notes: string[] }
const ENGINES = ["ts", "rust"] as const;
type Engine = (typeof ENGINES)[number];
const json = (dir: string, e: Engine, name: string) => JSON.parse(readFileSync(join(dir, `${e}.${name}`), "utf8"));
const row = (cells: (string | number | null | undefined)[], widths: number[]) => cells.map((c, i) => String(c ?? "-").padEnd(widths[i] ?? 10)).join(" ").trimEnd();
const q = (xs: number[]) => { const s = [...xs].sort((a, b) => a - b); return s.length ? { n: s.length, p50: +s[Math.floor(s.length / 2)]!.toFixed(2), max: +s.at(-1)!.toFixed(2) } : { n: 0 }; };

// ── steady and mixed: helper samples ─────────────────────────────────────────────────────────────
interface Sample { t: number; label: string; fpKB?: number; peakKB?: number; rssKB: number; cpu: number; threads: number; fds: number }
const kb = (s: string | undefined) => { const m = /^([\d.]+)\s*(KB|MB|GB|B)$/.exec(s ?? ""); return m ? Number(m[1]) * { B: 1 / 1024, KB: 1, MB: 1024, GB: 1048576 }[m[2] as "KB"] : undefined; };
export function readSamples(dir: string): Record<Engine, Sample[]> {
  const out: Record<Engine, Sample[]> = { ts: [], rust: [] };
  for (const line of readFileSync(join(dir, "samples.log"), "utf8").split("\n").filter(Boolean)) {
    const s = JSON.parse(line) as Sample & { engine: Engine; fp?: string; peak?: string };
    out[s.engine].push({ ...s, fpKB: kb(s.fp), peakKB: kb(s.peak) });
  }
  return out;
}
/** Quiet windows (seconds from the helper's start) from a round's PLAN. */
export function quietWindows(plan: [string, number][], scale: number): [number, number][] {
  const out: [number, number][] = [];
  let t = 0;
  for (const [phase, mins] of plan) { const d = mins * 60 * scale; if (phase === "quiet") out.push([t + 60 * scale, t + d]); t += d; } // skip the first minute: the last hook's courier and sweep settle
  return out;
}
const MB = (k?: number) => (k === undefined ? "-" : `${(k / 1024).toFixed(1)} MB`);
export function analyzeSamples(dir: string, title: string, plan: [string, number][], scale: number): Report {
  const S = readSamples(dir), table: string[] = [], failures: string[] = [], notes: string[] = [];
  const W = [7, 12, 12, 12, 12, 9, 6, 6, 12, 22];
  table.push(row(["engine", "fp start", "fp end", "fp peak", "RSS end", "threads", "fds", "CPU s", "over s", "idle CPU (quiet windows)"], W));
  const idleOf: Partial<Record<Engine, number[]>> = {};
  for (const e of ENGINES) {
    const s = S[e];
    if (!s.length) { failures.push(`${e}: no samples`); continue; }
    const a = s[0]!, z = s.at(-1)!;
    const idle = quietWindows(plan, scale).map(([from, to]) => {
      const x = s.reduce((b, c) => (Math.abs(c.t - from) < Math.abs(b.t - from) ? c : b)), y = s.reduce((b, c) => (Math.abs(c.t - to) < Math.abs(b.t - to) ? c : b));
      return y.t > x.t ? ((y.cpu - x.cpu) / (y.t - x.t)) * 100 : NaN;
    });
    idleOf[e] = idle;
    table.push(row([e, MB(a.fpKB), MB(z.fpKB), MB(z.peakKB), MB(z.rssKB), z.threads, z.fds, (z.cpu - a.cpu).toFixed(2), z.t - a.t, idle.map((p) => `${p.toFixed(3)}%`).join(" ")], W));
    if (e === "rust") {
      // plan §1 targets (a 4 h number in the plan; this round is ~30 min, so it is the early reading)
      if ((z.fpKB ?? 0) > 12 * 1024) failures.push(`rust footprint ${MB(z.fpKB)} > 12 MB`);
      if (z.rssKB > 25 * 1024) failures.push(`rust RSS ${MB(z.rssKB)} > 25 MB`);
    }
  }
  // Idle CPU (plan §7: CPU time no higher than today's): per quiet window, Rust at or under TypeScript's in the
  // same window on the same machine, and never above 0.5% (a spinning loop shows as several %).
  const [ti, ri] = [idleOf.ts ?? [], idleOf.rust ?? []];
  ri.forEach((p, i) => {
    if (p > 0.5) failures.push(`rust idle CPU ${p.toFixed(3)}% in quiet window ${i + 1} (> 0.5%: a loop that never sleeps?)`);
    else if (ti[i] !== undefined && p > ti[i]!) failures.push(`rust idle CPU ${p.toFixed(3)}% > TypeScript's ${ti[i]!.toFixed(3)}% in quiet window ${i + 1}`);
  });
  for (const e of ENGINES) {
    const log = existsSync(join(dir, `${e}.log`)) ? readFileSync(join(dir, `${e}.log`), "utf8") : "";
    const summary = /summary (\{.*\})/.exec(log)?.[1];
    if (summary) notes.push(`${e}: ${summary}`);
    const beforeDone = log.split(/ done\n/)[0]!; // the close after the round stops the helper on purpose
    if (/helper-exit/.test(beforeDone)) failures.push(`${e}: the helper exited during the round`);
    const issues = log.split("\n").filter((l) => /hook-issue/.test(l));
    if (issues.length) failures.push(`${e}: ${issues.length} hook issue(s), first: ${issues[0]!.slice(0, 200)}`);
    const v = summary ? (JSON.parse(summary) as { violations?: number }).violations : undefined;
    if (v) failures.push(`${e}: ${v} relay contract violation(s)`);
  }
  return { title, table, failures, notes };
}

// ── pressure: queue correctness ──────────────────────────────────────────────────────────────────
type Req = { n: number; route: string; at: number; abortedAt?: number; status?: number; dropped?: string; role?: string; sessionId?: string; op?: string; prio?: number; ts?: number; stStatus?: string; st?: Record<string, unknown>; blobHash?: string };
type Written = { sid: string; agent: string; event: string; exitAt: number; lastEnvTs?: number; op?: string; prio?: number; recordGone: boolean };
type Frame = { ts: number; op?: string; prio?: number; event: string; exitAt: number };
const VOLATILE = new Set(["at", "turnStartedAt", "pluginVersion", "dbg", "sessionStartedAt", "updatedAt", "lastActivityAt"]);
const important = (f: { op?: string; prio?: number } | undefined) => !!f && (f.op === "start" || f.op === "done" || f.op === "end" || f.prio === 1);
const accepted = (r: Req) => r.status === 200 && !r.dropped;
const bump = (c: Record<string, number>, k: string) => (c[k] = (c[k] ?? 0) + 1);

function queueChecks(dir: string, e: Engine) {
  const relay: Req[] = json(dir, e, "relay.json"), written: Written[] = json(dir, e, "written.json"), recs: Record<string, any> = json(dir, e, "records-final.json"), rsess: Record<string, unknown> = json(dir, e, "relay-sessions.json"), res = json(dir, e, "result.json");
  const { slowAt, recoveredAt } = res.window;
  const by = new Map<string, Req[]>();
  for (const r of relay.filter((r) => r.route === "POST /v1/cc/event")) (by.get(r.sessionId!) ?? by.set(r.sessionId!, []).get(r.sessionId!)!).push(r);
  // the frames each hook wrote: its record's lastEnvTs moved
  const wf = new Map<string, Frame[]>(), last = new Map<string, number>(), ended = new Set<string>();
  for (const w of written) {
    if (w.recordGone) { if (/^(SessionEnd|sessionEnd)$/.test(w.event) || (["devin", "antigravity"].includes(w.agent) && /^(Stop|SessionEnd)$/.test(w.event))) ended.add(w.sid); continue; }
    if (w.lastEnvTs && w.lastEnvTs !== last.get(w.sid)) { (wf.get(w.sid) ?? wf.set(w.sid, []).get(w.sid)!).push({ ts: w.lastEnvTs, op: w.op, prio: w.prio, event: w.event, exitAt: w.exitAt }); last.set(w.sid, w.lastEnvTs); }
  }
  const V: Record<string, unknown[]> = {}, info: Record<string, number> = {}, fate: Record<string, number> = {};
  const viol = (k: string, x: unknown) => (V[k] ??= []).push(x);
  const brief = (r: Req) => [r.n, r.op, r.prio, r.ts, r.status, r.role ?? "hook", r.dropped].filter((x) => x !== undefined);
  for (const [s, frames] of by) {
    const hook = frames.filter((r) => r.role !== "watchdog");
    if (frames[0]?.op !== "start") viol("start first", [s, frames.slice(0, 3).map(brief)]);
    const a = frames.filter(accepted);
    const ends = a.flatMap((r, i) => (r.op === "end" ? [i] : []));
    if (ends.length) {
      if (ends[0] !== a.length - 1) viol("end last", [s, a.slice(ends[0]).map(brief)]);
      const dones = a.flatMap((r, i) => (r.op === "done" ? [i] : []));
      if (dones.length && dones.at(-1)! > ends[0]!) viol("done before end", [s, a.map(brief)]);
    }
    // ts rising per session, except a retry of a failed ts or a prio-0 update overtaken by an important frame (planner rule 4)
    let mx: number | undefined, mxr: Req | undefined;
    const failedTs = new Set<number>();
    for (const r of hook) {
      const ts = r.ts!;
      if (mx !== undefined && ts < mx) {
        const kind = failedTs.has(ts) ? "retry" : r.op === "update" && r.prio === 0 && important(mxr) ? "overtaken by an important frame (rule 4)" : "VIOLATION";
        bump(info, `ts went back: ${kind}`);
        if (kind === "VIOLATION") viol("ts rising", [s, brief(r), "after", brief(mxr!)]);
      }
      if (r.status !== 200) failedTs.add(ts);
      if (mx === undefined || ts > mx) { mx = ts; mxr = r; }
    }
    for (const r of frames.filter((r) => r.dropped === "stale")) {
      const earlier = frames.filter((x) => x.n < r.n && accepted(x) && (x.ts ?? 0) >= (r.ts ?? 0));
      const why = r.op === "update" && r.prio === 0 && earlier.length && important(earlier.at(-1)) && earlier.at(-1)!.role !== "watchdog" ? "overtaken prio-0 (rule 4)" : earlier.some((x) => x.ts === r.ts) ? "retry of an accepted ts" : "OTHER";
      bump(info, `stale drop: ${why} (${r.role ?? "hook"})`);
      if (why === "OTHER") viol("no stale drops", [s, brief(r), earlier.slice(-2).map(brief)]);
    }
    // nothing duplicated: a second accepted copy of one ts only after a failed or aborted attempt
    const seen = new Map<number, Req[]>();
    for (const r of frames) (seen.get(r.ts!) ?? seen.set(r.ts!, []).get(r.ts!)!).push(r);
    for (const rs of seen.values()) {
      if (rs.filter(accepted).length < 2) continue;
      const priorFail = rs.slice(0, -1).some((r) => r.status !== 200 || r.abortedAt);
      bump(info, `duplicate 200${priorFail ? " after a failed attempt" : ""}`);
      if (!priorFail) viol("nothing duplicated", [s, rs.map(brief)]);
    }
  }
  // nothing lost: every frame a hook wrote reached the relay, or was replaced under the planner's rules
  for (const [s, frames] of wf) {
    const got = new Map((by.get(s) ?? []).filter((r) => r.status === 200).map((r) => [r.ts!, r]));
    const tried = new Set((by.get(s) ?? []).map((r) => r.ts));
    const acc = (by.get(s) ?? []).filter(accepted);
    for (const f of frames) {
      const r = got.get(f.ts);
      if (r) { bump(fate, `delivered${r.dropped ? " (then stale-dropped)" : ""}${r.role === "watchdog" ? " by the helper" : ""}`); continue; }
      const newerHook = acc.filter((x) => (x.ts ?? 0) > f.ts && x.role !== "watchdog");
      const net = acc.filter((x) => (x.ts ?? 0) > f.ts && x.role === "watchdog" && (x.op === f.op || f.op === "update"));
      if (!tried.has(f.ts)) {
        if (f.op === "update" && f.prio === 0 && newerHook.length) bump(fate, "coalesced (prio-0 update, a newer frame waiting)");
        else { bump(fate, "LOST: never sent"); viol("nothing lost", [s, f, `newer hook frames: ${newerHook.length}`]); }
      } else if (net.length) bump(fate, `failed attempt, re-sent by the helper's net (${f.op})`);
      else if (newerHook.length) bump(fate, `failed attempt, superseded by a newer hook frame (${f.op})`);
      else { bump(fate, "LOST: failed and never re-sent"); viol("nothing lost", [s, f]); }
    }
  }
  for (const s of ended) {
    const a = (by.get(s) ?? []).filter(accepted);
    if (!a.some((r) => r.op === "end")) viol("ended sessions end on the relay", s);
    else if (a.at(-1)!.op !== "end") viol("latest state wins (end last)", [s, a.slice(-3).map(brief)]);
  }
  // the relay matches the disk for every live record
  let liveOk = 0;
  for (const [s, rr] of Object.entries(recs)) {
    if (!rsess[s]) { viol("relay matches disk", [s, "record not on the relay"]); continue; }
    const a = (by.get(s) ?? []).filter(accepted);
    if (!a.length || a.at(-1)!.stStatus !== rr.status) viol("relay matches disk", [s, { relay: a.at(-1) && brief(a.at(-1)!), record: [rr.op, rr.status, rr.lastEnvTs] }]);
    else liveOk++;
  }
  // priority: important frames are not stuck behind the backlog
  const during: Record<string, number[]> = {}, after: Record<string, number[]> = {};
  for (const [s, frames] of wf) for (const f of frames) {
    const r = (by.get(s) ?? []).find((x) => x.ts === f.ts && accepted(x));
    if (!r) continue;
    const k = important(f) ? "important" : "update";
    if (f.exitAt >= slowAt && f.exitAt <= recoveredAt) (during[k] ??= []).push((r.at - f.exitAt) / 1000);
    if (f.exitAt <= recoveredAt && r.at > recoveredAt) (after[k] ??= []).push((r.at - recoveredAt) / 1000);
  }
  const finals: Record<string, Record<string, unknown>> = {};
  for (const s of ended) {
    const a = (by.get(s) ?? []).filter(accepted).at(-1);
    if (a) finals[s] = { ...Object.fromEntries(Object.entries(a.st ?? {}).filter(([k]) => !VOLATILE.has(k))), op: a.op };
  }
  if (res.outbox.finalDepth !== 0) viol("the outbox drains to empty", `final depth ${res.outbox.finalDepth}`);
  if (res.hookErrors) viol("hooks exit 0 in silence", `${res.hookErrors} hook issue(s): ${res.errSamples[0]}`);
  if (res.relayViolationCount) viol("relay contract", res.relayViolations);
  return { V, info, fate, res, liveOk, live: Object.keys(recs).length, sessions: by.size, ended: ended.size, during, after, finals, frames: [...wf.values()].reduce((a, f) => a + f.length, 0) };
}

export function analyzePressure(dir: string): Report {
  const A = { ts: queueChecks(dir, "ts"), rust: queueChecks(dir, "rust") };
  const table: string[] = [], failures: string[] = [], notes: string[] = [];
  const agents = [...new Set(ENGINES.flatMap((e) => Object.keys(A[e].res.latency)))].sort();
  const W = [16, 22, 22];
  table.push("Hook latency through the real hook line, ms (p50 / p95 / p99 / max, n)");
  table.push(row(["agent", "ts", "rust"], [16, 34, 34]));
  for (const a of agents) table.push(row([a, ...ENGINES.map((e) => { const l = A[e].res.latency[a]; return l ? `${l.p50} / ${l.p95} / ${l.p99} / ${l.max}  (${l.n})` : "-"; })], [16, 34, 34]));
  table.push("");
  const line = (label: string, f: (x: (typeof A)["ts"]) => unknown) => table.push(row([label, ...ENGINES.map((e) => JSON.stringify(f(A[e])))], W));
  table.push(row(["", "ts", "rust"], W));
  line("hooks, rate/s", (x) => `${x.res.hooks} @ ${x.res.rate}`);
  line("sessions s/e", (x) => `${x.res.sessionsStarted}/${x.res.sessionsEnded}`);
  line("CPU burst", (x) => `${x.res.cpu.burstSec}s ${x.res.cpu.burstPct}%`);
  line("CPU idle tail", (x) => `${x.res.cpu.tailPct}%`);
  line("outbox peak", (x) => x.res.outbox.peakDepth);
  line("drain after rec.", (x) => x.res.outbox.drainSecAfterRecovery === null ? "never" : `${x.res.outbox.drainSecAfterRecovery}s`);
  line("final outbox", (x) => x.res.outbox.finalDepth);
  line("threads / fds", (x) => `${x.res.endResources.threads} / ${x.res.endResources.fds}`);
  line("frames written", (x) => x.frames);
  line("live rec. match", (x) => `${x.liveOk}/${x.live}`);
  table.push("");
  for (const e of ENGINES) {
    const x = A[e];
    table.push(`${e}: frame fates ${JSON.stringify(x.fate)}`);
    table.push(`${e}: notes ${JSON.stringify(x.info)}`);
    table.push(`${e}: delay in the trouble window ${JSON.stringify(Object.fromEntries(Object.entries(x.during).map(([k, v]) => [k, q(v)])))}; after recovery ${JSON.stringify(Object.fromEntries(Object.entries(x.after).map(([k, v]) => [k, q(v)])))}`);
    for (const [k, v] of Object.entries(x.V)) failures.push(`${e}: ${k}: ${v.length} — ${JSON.stringify(v.slice(0, 3))}`);
    if (x.res.outbox.drainSecAfterRecovery === null) failures.push(`${e}: the outbox never drained after the relay recovered`);
  }
  // Rust and TypeScript end in the same final state for the same script
  const common = Object.keys(A.ts.finals).filter((s) => s in A.rust.finals);
  const diffs = common.filter((s) => JSON.stringify(A.ts.finals[s]) !== JSON.stringify(A.rust.finals[s]));
  table.push(`cross-engine: ${common.length} sessions ended in both; ${diffs.length} final-state differences`);
  if (diffs.length) failures.push(`cross-engine final state differs for ${diffs.length} sessions, e.g. ${diffs.slice(0, 2).map((s) => `${s}: ts ${JSON.stringify(A.ts.finals[s])} rust ${JSON.stringify(A.rust.finals[s])}`).join("; ")}`);
  return { title: "Round 3, pressure", table, failures, notes };
}

// ── storm ────────────────────────────────────────────────────────────────────────────────────────
const WITHDRAWS: Record<string, number> = { local: 1, sigterm: 1 }; // the Mac answer and the kill withdraw once; a phone answer or a worker expiry has nothing left to withdraw
export function analyzeStorm(dir: string): Report {
  const H = { ts: json(dir, "ts", "holds.json"), rust: json(dir, "rust", "holds.json") };
  const table: string[] = [], failures: string[] = [];
  const W = [5, 12, 8, 7, 6, 8, 7, 6, 6, 9, 22, 7, 8];
  for (const e of ENGINES) {
    const h = H[e];
    table.push(`${e}: background hooks ${h.bgFired} (${h.bgErr} errors), pending decisions left ${h.orphans.length}, relay violations ${h.violations.length}, helper ${h.helperFootprint}`);
    table.push(row(["id", "agent", "action", "cardMs", "card", "content", "marker", "line", "resol.", "withdraw", "final (expected)", "left", "endMs"], W));
    for (const [id, r] of Object.entries(h.results as Record<string, any>)) {
      table.push(row([id, r.agent, r.action, r.cardPostMs, r.cardEnvelopeOk ? "ok" : "BAD", r.contentMissing?.length ? "MISSING" : "ok", r.markerMatchesCard ? "same" : "DIFF", r.lineOk === null ? "n/a" : r.lineOk ? "ok" : "BAD", r.resolves, r.withdraws, `${r.final} (${r.expectFinal})`, r.markerLeft ? "LEFT" : "-", r.endAfterActMs], W));
      const bad = (what: string) => failures.push(`${e} ${id} (${r.agent} ${r.action}): ${what}`);
      if (r.noCard) { bad("no card reached the phone"); continue; }
      if (!r.cardEnvelopeOk) bad("card envelope names another session");
      if (r.contentMissing?.length) bad(`card lacks ${JSON.stringify(r.contentMissing)}`);
      if (!r.markerMatchesCard) bad("the .hold copy differs from the card");
      if (r.lineOk === false) bad(`stdout ${JSON.stringify(r.res?.out)} != ${JSON.stringify(r.expectedLine)}`);
      if (r.withdraws !== (WITHDRAWS[r.action] ?? 0)) bad(`${r.withdraws} withdraw(s), expected ${WITHDRAWS[r.action] ?? 0}`);
      if (!r.finalOk) bad(`row ends ${r.final}, expected ${r.expectFinal}`);
      if (r.markerLeft) bad("the .hold marker was left behind");
      if (r.cardPostMs > 3000) bad(`card took ${r.cardPostMs} ms to reach the relay behind the backlog`);
      if (r.endAfterActMs > 10_000) bad(`hold ended ${r.endAfterActMs} ms after the answer/kill/expiry`);
    }
    if (h.orphans.length) failures.push(`${e}: ${h.orphans.length} decision(s) left pending (purple)`);
    if (h.bgErr) failures.push(`${e}: ${h.bgErr} background hook error(s)`);
    if (h.violations.length) failures.push(`${e}: relay violations ${JSON.stringify(h.violations.slice(0, 3))}`);
    table.push("");
  }
  for (const id of Object.keys(H.ts.results)) {
    const a = H.ts.results[id], b = H.rust.results[id];
    if (!b) { failures.push(`cross-engine ${id}: no rust result`); continue; }
    if (a.res?.out !== b.res?.out) failures.push(`cross-engine ${id}: stdout differs: ts ${JSON.stringify(a.res?.out)} rust ${JSON.stringify(b.res?.out)}`);
    if (a.final !== b.final) failures.push(`cross-engine ${id}: final status ts ${a.final} rust ${b.final} (frames: ts ${JSON.stringify(a.statusSeq)} rust ${JSON.stringify(b.statusSeq)})`);
    if (a.decisionFinal !== b.decisionFinal) failures.push(`cross-engine ${id}: decision ts ${a.decisionFinal} rust ${b.decisionFinal}`);
  }
  return { title: "Round 4, approval storm", table, failures, notes: [] };
}

export function print(r: Report): void {
  console.log(`\n== ${r.title} ${"=".repeat(Math.max(0, 90 - r.title.length))}`);
  for (const l of r.table) console.log(l);
  for (const n of r.notes) console.log(`  ${n}`);
  console.log(r.failures.length ? `FAIL (${r.failures.length}):\n${r.failures.map((f) => `  ✗ ${f}`).join("\n")}` : "PASS");
}

if (import.meta.main) {
  const [dir, ...rounds] = process.argv.slice(2);
  if (!dir) throw new Error("usage: bun tools/pressure/analyze.ts <outdir> [steady mixed pressure storm]");
  const meta = existsSync(join(dir, "run.json")) ? JSON.parse(readFileSync(join(dir, "run.json"), "utf8")) : { scale: 1 };
  const { PLAN: steadyPlan } = await import("./steady");
  const { PLAN: mixedPlan } = await import("./mixed");
  let failed = 0;
  for (const r of rounds.length ? rounds : ["steady", "mixed", "pressure", "storm"]) {
    const d = join(dir, r);
    if (!existsSync(d)) continue;
    const rep = r === "steady" ? analyzeSamples(d, "Round 1, steady state", steadyPlan, meta.scale) : r === "mixed" ? analyzeSamples(d, "Round 2, mixed providers", mixedPlan, meta.scale) : r === "pressure" ? analyzePressure(d) : analyzeStorm(d);
    print(rep);
    failed += rep.failures.length;
  }
  process.exit(failed ? 1 : 0);
}
