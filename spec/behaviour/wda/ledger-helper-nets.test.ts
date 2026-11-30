// WDA (ledger GAP fill, NOM-226): helper nets and discovery — the live branch in every rebuilt blob, the
// provisional row's pins, Claude never discovered, the plan-picker nets' still-pending / unmarked / dead-
// owner / daemon-idle / trace paths, the interrupt cap under a live hold, and the Antigravity desktop row.
import { expect } from "bun:test";
import { expectJson, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
const at = new Date().toISOString();
const ev = (type: string, extra: object = {}) => ({ timestamp: at, type: "event_msg", payload: { type, ...extra } });
const finalPlan = {
  timestamp: at, type: "response_item",
  payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: "<proposed_plan>\n1. Do it\n</proposed_plan>" }] },
};
const rollouts = {
  pending: [ev("task_started"), finalPlan, ev("task_complete")],
  resolved: [ev("task_started"), finalPlan, ev("task_complete"), ev("user_message", { message: "go" })],
  none: [ev("task_started"), ev("task_complete")],
  approval: [
    ev("task_started"),
    { timestamp: at, type: "response_item", payload: { type: "function_call", name: "shell", arguments: "{\"command\":[\"rm\",\"x\"]}", call_id: "c1" } },
    ev("exec_approval_request", { call_id: "c1", command: ["rm", "x"] }),
  ],
  titled: [{ timestamp: at, type: "session_meta", payload: { id: "x" } }, ev("user_message", { message: "Fix the login bug" })],
};
const codex = (fields: object) => ({ agent: "codex", title: "T", ...fields });
const eventsFor = (sb: Sandbox, id: string) => sb.relay.events().filter((e) => e.sessionId === id);
const keysAround = (blob: Record<string, unknown>, key: string) => { const k = Object.keys(blob); const i = k.indexOf(key); return i < 0 ? [] : k.slice(i, i + 3); };

async function gitRepo(sb: Sandbox, branch: string, name = "repo"): Promise<string> {
  const dir = sb.path(`~/w/${name}`);
  expect((await sb.exec(["/bin/mkdir", "-p", dir])).exitCode).toBe(0);
  expect((await sb.exec(["git", "init", "-q", "-b", branch, dir])).exitCode).toBe(0);
  return dir;
}

spec("BS-WDA-46", "the needsAttention, working and title-repair rebuilds put the live branch right after folderKey, never the path", async (sb) => {
  const repo = await gitRepo(sb, "feat/hybrid-lan");
  const pins = { cwd: repo, gitDir: `${repo}/.git`, folderKey: "0123456789ab" };
  sb.record("att", codex({ ...pins, lastEvent: "working", op: "update", prio: 0, transcript: sb.codexRollout("att", rollouts.approval) }));
  sb.record("wrk", codex({
    ...pins, lastEvent: "needsAttention", op: "update", prio: 1, pendingPlanPicker: true, planPickerPendingSince: Date.now(),
    transcript: sb.codexRollout("wrk", rollouts.resolved),
  }));
  sb.record("ttl", codex({ ...pins, title: "", lastEvent: "working", op: "update", prio: 0, ts: Date.now() - MIN, transcript: sb.codexRollout("ttl", rollouts.titled) }));
  await sb.helper.sweepOnce({ env: quiet });

  const expected = { att: "needsAttention", wrk: "working", ttl: "working" } as const;
  for (const [id, status] of Object.entries(expected)) {
    const [post, ...more] = eventsFor(sb, id);
    expect(more).toEqual([]);
    const blob = await sb.phone.open(post.blob);
    expect(blob.status).toBe(status);
    expect(blob.branch).toBe("feat/hybrid-lan");
    expect(keysAround(blob, "folderKey")).toEqual(["folderKey", "branch", "sid"]);
    expect(JSON.stringify(blob)).not.toContain(repo);
  }
  expect((await sb.phone.open(eventsFor(sb, "ttl")[0].blob)).title).toBe("Fix the login bug");
});

spec("BS-WDA-47", "a TUI discovered in a git repo: the provisional blob carries the branch, the record pins cwd, gitDir and the sealing pairingId", async (sb) => {
  const repo = await gitRepo(sb, "dev");
  const tui = await sb.tty("/opt/bin/codex", { cwd: repo });
  await sb.helper.sweepOnce({ env: quiet });

  const id = `codex-pid-${tui.pid}`;
  const [post, ...more] = eventsFor(sb, id);
  expect(more).toEqual([]);
  const blob = await sb.phone.open(post.blob);
  expect(blob.branch).toBe("dev");
  expect(keysAround(blob, "branch").slice(0, 2)).toEqual(["branch", "sid"]);
  const rec = sb.file(`sessions/${id}.json`).json<Record<string, any>>();
  expect(rec.cwd).toMatch(/\/w\/repo$/);
  expect(rec).toMatchObject({ provisional: true, gitDir: `${rec.cwd}/.git`, pairingId: TEST_PAIRING.pairingId });

  // A checkout since discovery reaches the next corrective rebuilt from those pins (here the idle-
  // provisional done, for the row put back to a working start).
  expect((await sb.exec(["git", "-C", repo, "checkout", "-q", "-b", "feat"])).exitCode).toBe(0);
  const { sentDone: _, ...rest } = rec;
  sb.write(`sessions/${id}.json`, { ...rest, op: "start", lastEvent: "sessionStart" });
  sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // a row the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });
  const redo = eventsFor(sb, id).slice(1);
  expect(redo.map((e) => e.op)).toEqual(["done"]);
  expect((await sb.phone.open(redo[0].blob)).branch).toBe("feat");
});

spec("BS-WDA-48", "a running Claude TUI is never surfaced as a provisional row (only agents with discovery are scanned)", async (sb) => {
  const claude = await sb.tty("/opt/bin/claude", { cwd: sb.path("~/w/c") });
  const codexTui = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/x") }); // proves discovery ran this sweep
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.ls("sessions")).toEqual([`codex-pid-${codexTui.pid}.json`]);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual([`codex-pid-${codexTui.pid}`]);
  expect(sb.relay.events().some((e) => String(e.sessionId).includes(String(claude.pid)))).toBe(false);
});

spec("BS-WDA-49", "a marked picker whose rollout is still pending or unreadable stays attention; an unmarked attention row over a resolved rollout is not flipped", async (sb) => {
  const marked = { lastEvent: "needsAttention", op: "update", prio: 1, pendingPlanPicker: true, planPickerPendingSince: Date.now() };
  const paths = [
    sb.record("pend", codex({ ...marked, transcript: sb.codexRollout("pend", rollouts.pending) })),
    sb.record("unk", codex({ ...marked, transcript: sb.path("~/.codex/sessions/missing.jsonl") })),
    sb.record("plain", codex({ lastEvent: "needsAttention", op: "update", prio: 1, transcript: sb.codexRollout("plain", rollouts.resolved) })),
  ];
  const before = paths.map((p) => sb.file(p).text);
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events()).toEqual([]);
  expect(paths.map((p) => sb.file(p).text)).toEqual(before);
  const kept = sb.trace("plan-picker").filter((l) => l.sessionId === "pend");
  expect(kept.length).toBeGreaterThan(0);
  for (const l of kept) expect(l).toMatchObject({ classifier: "pending", marker: "kept", daemonQuery: "unavailable", daemonIgnored: true, settle: "none" });
});

spec("BS-WDA-50", "a daemon-fronted Codex row with exactly one matching live provisional TUI gets tuiPid stamped; its live TUI keeps the picker pending", async (sb) => {
  const now = Date.now();
  const cwd = sb.path("~/w/proj");
  const tui = sb.liveProcess();
  sb.record(`codex-pid-${tui.pid}`, codex({
    pid: tui.pid, provisional: true, tuiCwd: cwd, tuiStartedAt: now - 65_000, op: "done", lastEvent: "done", sentDone: true, title: "proj",
  }));
  const path = sb.record("d1", codex({
    lastEvent: "needsAttention", op: "update", prio: 1, pendingPlanPicker: true, planPickerPendingSince: now, sessionStartedAt: now - 60_000,
    origin: { hook_event_name: "UserPromptSubmit", cwd, ppid: 937, ppid_command: "/Users/me/.codex/packages/standalone/current/codex app-server --listen unix://" },
    transcript: sb.codexRollout("d1", rollouts.pending),
  }));
  const before = sb.file(path).json<Record<string, unknown>>();
  await sb.helper.sweepOnce({ env: quiet });

  const rec = sb.file(path).json<Record<string, unknown>>();
  expectJson(rec, { ...before, tuiPid: tui.pid });
  await sb.helper.sweepOnce({ env: quiet });
  expect(eventsFor(sb, "d1")).toEqual([]);
  expect(sb.file(path).json()).toMatchObject({ tuiPid: tui.pid, pendingPlanPicker: true, lastEvent: "needsAttention", prio: 1 });
});

spec("BS-WDA-51", "an idle daemon never vetoes a verified picker: raised prio-1 with dq:idle(ign), then kept; every decision lands in session-trace.log", async (sb) => {
  const app = await sb.codexAppServer();
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_POLL_MS: "100" } });
  await app.waitFor("the bridge's handshake", (m) => m.method === "thread/loaded/list");
  sb.record("v", codex({ lastEvent: "working", op: "update", prio: 0, planPickerVerificationPending: true, transcript: sb.codexRollout("v", rollouts.pending) }));
  const t0 = Date.now();
  sb.record("t", codex({ lastEvent: "needsAttention", op: "update", prio: 1, ts: t0 - 2 * 60 * MIN, pendingPlanPicker: true, planPickerPendingSince: t0 - 60 * MIN }));
  const kept = () => sb.trace("plan-picker").find((l) => l.sessionId === "v" && l.marker === "kept");
  await sb.waitFor(kept, { what: "the next sweep to keep v's picker" });
  await sb.waitFor(() => eventsFor(sb, "t")[0], { what: "t's TTL done" });
  await sb.helper.stop();

  const raised = eventsFor(sb, "v")[0];
  expect(raised).toMatchObject({ op: "update", prio: 1, attentionKind: "userInput" });
  expect((await sb.phone.open(raised.blob)).dbg).toContain("dq:idle(ign)");
  expect(eventsFor(sb, "v").filter((e) => e.blob !== raised.blob)).toEqual([]); // only beats of the same blob after
  expect(sb.file("sessions/v.json").json()).toMatchObject({ pendingPlanPicker: true, lastEvent: "needsAttention", prio: 1 });

  const lines = sb.trace("plan-picker");
  expect(lines).toContainEqual(expect.objectContaining({
    sessionId: "v", source: "watchdog", classifier: "pending", marker: "set-pending", daemonQuery: "notWaitingOnUserInput",
    daemonIgnored: true, settle: "blocked", correctionPosted: true,
  }));
  expect(kept()).toMatchObject({ classifier: "pending", daemonQuery: "notWaitingOnUserInput", daemonIgnored: true, settle: "blocked" });
  expect(lines).toContainEqual(expect.objectContaining({
    sessionId: "t", classifier: "done", marker: "settled", ttlFired: true, settle: "done", correctionPosted: true, doneBy: "watchdog",
  }));
  expect(eventsFor(sb, "t")[0]).toMatchObject({ op: "done", prio: 0 });
});

spec("BS-WDA-52", "a genuine done is never resurrected: a resolved or picker-less rollout, or a done older than 30 min, posts nothing", async (sb) => {
  const done = { lastEvent: "done", op: "done", prio: 0, sentDone: true };
  const paths = [
    sb.record("resolved", codex({ ...done, ts: Date.now() - MIN, transcript: sb.codexRollout("resolved", rollouts.resolved) })),
    sb.record("none", codex({ ...done, ts: Date.now() - MIN, transcript: sb.codexRollout("none", rollouts.none) })),
    sb.record("old", codex({ ...done, ts: Date.now() - 31 * MIN, transcript: sb.codexRollout("old", rollouts.pending) })),
  ];
  const before = paths.map((p) => sb.file(p).text);
  await sb.helper.sweepOnce({ env: quiet });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events()).toEqual([]);
  expect(paths.map((p) => sb.file(p).text)).toEqual(before);
  expect(sb.trace("plan-picker").filter((l) => l.sessionId === "old")).toEqual([]); // outside the window: never classified
});

spec("BS-WDA-53", "an interrupt row already at the retry cap under a live hold gets no local done-pin and no POST", async (sb) => {
  const transcript = sb.claudeTranscript([
    { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] } },
  ]);
  const path = sb.record("s1", { ts: Date.now() - 30_000, lastEvent: "needsAttention", op: "update", prio: 1, title: "T", transcript, doneAttempts: 5 });
  sb.write("sessions/s1.hold", { blob: "x", at: Date.now(), pid: sb.livePid() });
  const before = sb.file(path).text;
  await sb.helper.sweepOnce({ env: quiet });

  expect(eventsFor(sb, "s1")).toEqual([]);
  expect(sb.file(path).text).toBe(before);
  expect(sb.trace("interrupt")).toContainEqual(expect.objectContaining({ sessionId: "s1", outcome: "held", held: true, delivered: false }));
  expect(sb.trace("interrupt").filter((l) => l.outcome === "capped")).toEqual([]);
});

spec("BS-WDA-59", "an Antigravity desktop-app row whose process died is ended and deleted; a CLI row is kept", async (sb) => {
  const dead = await sb.deadPid();
  const done = { agent: "antigravity", pid: dead, lastEvent: "done", op: "done", sentDone: true, title: "T" };
  sb.record("app1", { ...done, transcript: sb.path("~/.gemini/antigravity/brain/app1/.system_generated/logs/transcript_full.jsonl") });
  const cli = sb.record("cli1", { ...done, transcript: sb.path("~/.gemini/antigravity-cli/brain/cli1/transcript.jsonl") });
  await sb.helper.sweepOnce({ env: quiet });

  expect(eventsFor(sb, "app1").map((e) => e.op)).toEqual(["end"]);
  expect(sb.file("sessions/app1.json").exists).toBe(false);
  expect(eventsFor(sb, "cli1").filter((e) => e.op === "end")).toEqual([]);
  expect(sb.file(cli).exists).toBe(true);
});
