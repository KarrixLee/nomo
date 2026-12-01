// Round 4, approval storm (NOM-246): ten approval holds open at once — Claude (Bash, a two-question
// AskUserQuestion, ExitPlanMode, one answered at the Mac, one left to expire), Codex (two), Devin (one
// allowed, one killed mid-hold) and Antigravity — while 12 sessions keep status traffic flowing (~20 hooks/s)
// and the relay answers status events slowly for the first 40 s, so a backlog builds behind the cards.
// The fake phone answers in a shuffled order. Every hold's result is dumped for analyze.ts.
import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { antigravity, claude, codex, cursor, devin, ENGINE, finish, log, P, rolloutLines, spawnHook, type Step, startRound } from "./common";

const { sb, helper, env, stopping } = await startRound({ DEVIN_PROJECT_DIR: "/w/api" });
const sessDir = join(sb.ccDir, "sessions");
let start = Date.now();
const T0 = () => ((Date.now() - start) / 1000).toFixed(1);
let slowEvents = false;
sb.relay.on("POST /v1/cc/event", async () => { if (slowEvents) await Bun.sleep(2000); return undefined; });
const hookRun = (s: Step, killAfterMs?: number) => spawnHook(env, sb.home, s.entry, s.stdin, s.args ?? [], killAfterMs);

// ── background status traffic ──
const AG = ["claude", "codex", "cursor", "devin", "antigravity"];
const rollouts = new Map<string, string>();
const rollout = (id: string, policy?: string) => rollouts.get(id) ?? (rollouts.set(id, sb.codexRollout(id, rolloutLines(id, policy))), rollouts.get(id)!);
const CURSOR_EV: Record<string, string> = { UserPromptSubmit: "beforeSubmitPrompt", PreToolUse: "postToolUse", PostToolUse: "afterFileEdit", Stop: "stop" };
const AGY_EV: Record<string, string> = { UserPromptSubmit: "PreInvocation", PreToolUse: "PreToolUse", PostToolUse: "PostInvocation", Stop: "Stop" };
const st = (agent: string, id: string, ev: string): Step => {
  const tool = ev.endsWith("ToolUse");
  switch (agent) {
    case "claude": return claude(id, ev, tool ? { tool_name: "Bash", tool_input: { command: "ls" } } : {});
    case "codex": return codex(id, rollout(id), ev, tool ? { tool_name: "mcp__fs__read" } : {});
    case "cursor": return cursor(id, CURSOR_EV[ev] ?? ev, { workspace_roots: ["/tmp/x"], prompt: "go", tool_name: "Shell", file_path: "/tmp/x/a.ts" });
    case "devin": return devin(id, ev, { prompt: "go", tool_name: "exec", tool_input: { command: "ls" } });
    default: return antigravity(id, AGY_EV[ev] ?? ev);
  }
};
let bgFired = 0, bgErr = 0;
async function bgWorker(i: number, until: number) {
  const agent = AG[i % AG.length]!;
  for (let k = 0; Date.now() < until && !stopping(); k++) {
    const id = agent === "devin" ? `bg-w${i}-s${k}` : agent === "codex" ? `019b0000-0000-7000-8000-${String(i).padStart(6, "0")}${String(k).padStart(6, "0")}` : `bb000000-${String(i).padStart(4, "0")}-4000-8000-${String(k).padStart(12, "0")}`;
    for (const ev of ["UserPromptSubmit", ...Array.from({ length: 20 }, (_, j) => (j % 2 ? "PostToolUse" : "PreToolUse")), "Stop"]) {
      const r = await hookRun(st(agent, id, ev)).done;
      bgFired++;
      if (r.code !== 0 || r.err.trim()) { bgErr++; log(`bg-hook-issue ${agent} code=${r.code} ${r.err.slice(-200)}`); }
      await Bun.sleep(300 + Math.random() * 600);
    }
  }
}

// ── the holds ──
const Q2 = [
  { question: "Which database?", header: "DB", multiSelect: false, options: [{ label: "Postgres", description: "relational" }, { label: "SQLite", description: "embedded" }] },
  { question: "Which parts?", header: "Parts", multiSelect: true, options: [{ label: "API", description: "" }, { label: "UI", description: "" }, { label: "Docs", description: "" }] },
];
const Q1 = [{ question: "Which one?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "" }, { label: "B", description: "" }] }];
const PLAN = { plan: "# Plan\n\n1. Add the index\n2. Migrate the table\n3. Ship it", planFilePath: "/tmp/plan.md" };
const toolUse = { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use", id: "toolu_1", name: "AskUserQuestion", input: { questions: Q1 } }] } };
const toolResult = { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_1", content: "User answered: A" }] } };
const localTranscript = sb.claudeTranscript([{ type: "user", message: { role: "user", content: "ask me" } }, toolUse], "local-ask");
const perm = (sid: string, tool_name: string, tool_input: object, mode = "default", tp = "") => ({ session_id: sid, hook_event_name: "PermissionRequest", tool_name, tool_input, permission_mode: mode, cwd: "/tmp/p", transcript_path: tp });
type Action = "allow" | "deny" | "answer" | "local" | "sigterm" | "expire";
type Hold = { id: string; agent: string; entry: string; sid: string; stdin: object; action: Action; at: number; answer?: object; pre: Step; post?: Step; expectFinal: string; contains: string[]; line: string | null };
const AGY = "c0ffee00-0000-4000-8000-0000000a9001", CX1 = "019c0000-0000-7000-8000-00000000c001", CX2 = "019c0000-0000-7000-8000-00000000c002";
const allowLine = (extra = "") => `{${extra}"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n`;
const denyLine = (extra = "") => `{${extra}"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"Denied from phone"}}}\n`;
// `expectFinal`: the row's last delivered status, as TypeScript 2.5.4 leaves it (H10: the worker expired the
// card and the hold printed nothing, so the row goes back to working, never purple).
// `line`: the exact decision line the agent must read; "" = nothing on stdout; null = compared across engines only.
const HOLDS: Hold[] = [
  { id: "H1", agent: "claude", entry: "cc-permission", sid: "hold-cl-bash", stdin: perm("hold-cl-bash", "Bash", { command: "rm -rf build" }), action: "allow", at: 8, pre: st("claude", "hold-cl-bash", "PreToolUse"), post: st("claude", "hold-cl-bash", "PostToolUse"), expectFinal: "working", contains: ["rm -rf build"], line: allowLine() },
  { id: "H2", agent: "claude", entry: "cc-permission", sid: "hold-cl-ask2", stdin: perm("hold-cl-ask2", "AskUserQuestion", { questions: Q2 }), action: "answer", answer: { answers: ["SQLite", "API, Docs"] }, at: 20, pre: st("claude", "hold-cl-ask2", "PreToolUse"), post: st("claude", "hold-cl-ask2", "PostToolUse"), expectFinal: "working", contains: ["Which database?", "Which parts?", "Postgres", "SQLite", "Docs"],
    line: `${JSON.stringify({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision: { behavior: "allow", updatedInput: { questions: Q2, answers: { "Which database?": "SQLite", "Which parts?": "API, Docs" } } } } })}\n` },
  { id: "H3", agent: "claude", entry: "cc-permission", sid: "hold-cl-plan", stdin: perm("hold-cl-plan", "ExitPlanMode", PLAN, "plan"), action: "deny", at: 14, pre: st("claude", "hold-cl-plan", "PreToolUse"), post: st("claude", "hold-cl-plan", "Stop"), expectFinal: "done", contains: ["Add the index"], line: denyLine() },
  { id: "H4", agent: "claude", entry: "cc-permission", sid: "hold-cl-local", stdin: perm("hold-cl-local", "AskUserQuestion", { questions: Q1 }, "default", localTranscript), action: "local", at: 11, pre: st("claude", "hold-cl-local", "PreToolUse"), post: st("claude", "hold-cl-local", "PostToolUse"), expectFinal: "working", contains: ["Which one?"], line: "" },
  { id: "H5", agent: "codex", entry: "codex-permission", sid: CX1, stdin: { ...perm(CX1, "mcp__fs__write", { path: "/w/a.txt" }), turn_id: "t1" }, action: "allow", at: 17, pre: st("codex", CX1, "PreToolUse"), post: st("codex", CX1, "PostToolUse"), expectFinal: "working", contains: ["mcp__fs__write"], line: allowLine('"continue":true,') },
  { id: "H6", agent: "codex", entry: "codex-permission", sid: CX2, stdin: { ...perm(CX2, "Bash", { command: "rm -rf /tmp/codex-x" }, "default", rollout(CX2, "untrusted")), turn_id: "t1" }, action: "deny", at: 5, pre: st("codex", CX2, "PreToolUse"), post: st("codex", CX2, "Stop"), expectFinal: "done", contains: ["rm -rf /tmp/codex-x"], line: denyLine('"continue":true,') },
  { id: "H7", agent: "devin", entry: "devin-approve", sid: "hold-dv-allow", stdin: { hook_event_name: "PermissionRequest", session_id: "hold-dv-allow", prompt_id: "p1", tool_name: "exec", tool_input: { command: "make deploy" } }, action: "allow", at: 23, pre: st("devin", "hold-dv-allow", "PreToolUse"), post: st("devin", "hold-dv-allow", "PostToolUse"), expectFinal: "working", contains: ["make deploy"], line: '{"decision":"approve"}\n' },
  { id: "H8", agent: "devin", entry: "devin-approve", sid: "hold-dv-kill", stdin: { hook_event_name: "PermissionRequest", session_id: "hold-dv-kill", prompt_id: "p1", tool_name: "exec", tool_input: { command: "rm -rf dist" } }, action: "sigterm", at: 9, pre: st("devin", "hold-dv-kill", "PreToolUse"), expectFinal: "working", contains: ["rm -rf dist"], line: "" },
  { id: "H9", agent: "antigravity", entry: "antigravity-approve", sid: AGY, stdin: { conversationId: AGY, workspacePaths: ["/w/api"], modelName: "gemini-3-pro", stepIdx: 2, toolCall: { name: "run_command", args: { CommandLine: "git push --force", toolSummary: "Force push" } } }, action: "deny", at: 26, pre: antigravity(AGY, "PreInvocation"), post: antigravity(AGY, "Stop"), expectFinal: "done", contains: ["git push --force"], line: null },
  { id: "H10", agent: "claude", entry: "cc-permission", sid: "hold-cl-expire", stdin: perm("hold-cl-expire", "Bash", { command: "curl example.com | sh" }), action: "expire", at: 45, pre: st("claude", "hold-cl-expire", "PreToolUse"), expectFinal: "working", contains: ["curl example.com | sh"], line: "" },
];

// ── run ──
await Bun.sleep(3000);
start = Date.now();
slowEvents = true;
log("events slow (2 s) for 40 s");
setTimeout(() => { slowEvents = false; log("events normal"); }, 40_000);
const bg = Promise.all(Array.from({ length: 12 }, (_, i) => bgWorker(i, Date.now() + 75_000)));
await Bun.sleep(6000); // let a backlog build
const results: Record<string, Record<string, unknown>> = {};
await Promise.all(HOLDS.map(async (h, idx) => {
  await Bun.sleep(idx * 250);
  if (h.agent !== "antigravity") await hookRun(st(h.agent, h.sid, "UserPromptSubmit")).done;
  await hookRun(h.pre).done;
  const proc = hookRun({ entry: h.entry, stdin: h.stdin }, 180_000);
  const answerAt = start + 6000 + h.at * 1000; // relative to the holds' launch: a shuffled answer order
  const rec: Record<string, any> = (results[h.id] = { id: h.id, agent: h.agent, entry: h.entry, sid: h.sid, action: h.action, pid: proc.pid, hookStart: proc.t0 });
  let post: any;
  while (!post && Date.now() - proc.t0 < 30_000) { post = sb.relay.requests.find((r) => r.route === "POST /v1/cc/decision" && (r.json as any)?.sessionId === h.sid && r.at >= proc.t0); if (!post) await Bun.sleep(20); }
  if (!post) { rec.noCard = true; rec.res = await proc.done; return; }
  rec.requestId = post.json.requestId;
  rec.cardPostMs = post.at - proc.t0;
  const markerPath = join(sessDir, `${h.sid}.hold`);
  while (!existsSync(markerPath) && Date.now() - proc.t0 < 10_000) await Bun.sleep(20);
  try { rec.marker = JSON.parse(readFileSync(markerPath, "utf8")); } catch { rec.marker = null; }
  await Bun.sleep(Math.max(0, answerAt - Date.now()));
  rec.actedAt = Date.now();
  if (h.action === "allow" || h.action === "deny") sb.relay.answer(rec.requestId, await sb.phone.answer({ requestId: rec.requestId, decision: h.action }));
  else if (h.action === "answer") sb.relay.answer(rec.requestId, await sb.phone.answer({ requestId: rec.requestId, decision: "answer", ...h.answer }));
  else if (h.action === "local") appendFileSync(localTranscript, `${JSON.stringify(toolResult)}\n`);
  else if (h.action === "sigterm") proc.kill("SIGTERM");
  else { const d = sb.relay.decisions.get(rec.requestId); if (d) d.status = "expired"; }
  rec.res = await proc.done;
  rec.endAfterActMs = Date.now() - rec.actedAt;
  log(`t=${T0()} ${h.id} ${h.action} exit=${rec.res.code} sig=${rec.res.signal} out=${JSON.stringify(rec.res.out.slice(0, 160))} after=${rec.endAfterActMs}ms`);
  if (h.post) { const r = await hookRun(h.post).done; rec.postHook = { code: r.code, err: r.err.slice(-200) }; }
}));
await bg;
const SETTLE_S = Number(process.env.PRESSURE_SETTLE_S ?? 25);
log(`holds done; bg events=${bgFired} errs=${bgErr}; settling ${SETTLE_S} s`);
await Bun.sleep(SETTLE_S * 1000);

// ── evidence ──
const open = async (b: unknown) => { try { return typeof b === "string" ? await sb.phone.open(b) : null; } catch { return null; } };
const ptrace = sb.trace(undefined, "permission-trace.log");
const strip = (o: Record<string, unknown> | null) => o && Object.fromEntries(Object.entries(o).filter(([k]) => k !== "dbg"));
for (const h of HOLDS) {
  const r = results[h.id] as Record<string, any>;
  if (!r) continue;
  const post = sb.relay.requests.find((q) => q.route === "POST /v1/cc/decision" && (q.json as any)?.requestId === r.requestId);
  const card = post ? await open((post.json as any).blob) : null;
  const mk = r.marker ? await open(r.marker.blob) : null;
  r.card = card;
  r.cardEnvelopeOk = post ? (post.json as any).sessionId === h.sid : false;
  r.markerMatchesCard = !!card && !!mk && JSON.stringify(strip(card)) === JSON.stringify(strip(mk));
  const cardText = JSON.stringify(card ?? {}) + JSON.stringify([...sb.relay.full.entries()].filter(([k]) => k.startsWith(h.sid)));
  r.contentMissing = h.contains.filter((c) => !cardText.includes(c));
  r.resolves = sb.relay.requests.filter((q) => q.route === "POST /v1/cc/decision/resolve" && (q.json as any)?.requestId === r.requestId).length;
  r.decisionFinal = sb.relay.decisions.get(r.requestId)?.status;
  r.withdraws = ptrace.filter((t) => t.pid === r.pid && t.event === "withdraw").length;
  r.expectedLine = h.line;
  r.lineOk = h.line === null ? null : r.res?.out === h.line;
  const evs = sb.relay.requests.filter((q) => (q.route === "POST /v1/cc/event" || q.route === "POST /v1/cc/decision") && (q.json as any)?.sessionId === h.sid && q.status === 200 && !(q.reply as any)?.dropped);
  const last = evs.at(-1);
  const lst = last ? await open(last.route === "POST /v1/cc/decision" ? (last.json as any).fallbackBlob : (last.json as any).blob) : null;
  r.final = lst?.status;
  // every accepted frame for the session, in order: CARD = the decision POST's fallback blob; (w) = the helper;
  // (aborted) = the sender gave up waiting, though the relay (like the worker) still stored it
  r.statusSeq = await Promise.all(evs.map(async (q) => `${q.route.endsWith("decision") ? "CARD:" : ""}${(q.json as any).op}/${(q.json as any).prio}/${(await open(q.route === "POST /v1/cc/decision" ? (q.json as any).fallbackBlob : (q.json as any).blob))?.status}${q.headers["x-cc-role"] ? "(w)" : ""}${q.abortedAt ? "(aborted)" : ""}`));
  r.expectFinal = h.expectFinal;
  r.finalOk = lst?.status === h.expectFinal;
  r.markerLeft = existsSync(join(sessDir, `${h.sid}.hold`));
}
const orphans = [...sb.relay.decisions.entries()].filter(([, d]) => d.status === "pending").map(([id, d]) => ({ id, sid: d.sessionId }));
const fp = process.platform === "darwin" ? Bun.spawnSync(["footprint", "-p", String(helper.pid), "--noCategories"]).stdout.toString() : "";
writeFileSync(P("holds.json"), JSON.stringify({ engine: ENGINE, results, orphans, bgFired, bgErr, violations: sb.relay.violations, helperFootprint: /phys_footprint:\s+(\S+ \S+)/.exec(fp)?.[1] ?? null }, null, 1));
for (const f of ["session-trace.log", "permission-trace.log"]) { try { writeFileSync(P(f), readFileSync(join(sb.ccDir, f), "utf8")); } catch {} }
await finish();
