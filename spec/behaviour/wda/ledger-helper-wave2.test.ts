// WDA (ledger wave 2, NOM-226): the branches the first ledger pass left partial — an unreadable rollout
// never raises attention, ambiguous TUI correlation, the picker's hard TTL before any daemon query, a failed
// raise that stays owned, focus over dead/stale holds, the codex-pid sentinel, free mode's 403 /
// 409 / LAN keying / Free→Pro greet, the provisional-create trace, and which POSTers never claim the
// watchdog role.
import { expect } from "bun:test";
import { chmodSync, rmSync } from "node:fs";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const withLan = { NOMO_NO_SERVICES: "bridge,activity,presence" };
const MIN = 60_000;
// Windows opens the LAN socket only once the pairing is keyed (NOM-347).
const WINDOWS = process.platform === "win32";
const HOUR = 60 * MIN;
const at = new Date().toISOString();
const ev = (type: string, extra: object = {}) => ({ timestamp: at, type: "event_msg", payload: { type, ...extra } });
const finalPlan = {
  timestamp: at, type: "response_item",
  payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: "<proposed_plan>\n1. Do it\n</proposed_plan>" }] },
};
const pendingPlan = [ev("task_started"), finalPlan, ev("task_complete")];
const codex = (fields: object) => ({ agent: "codex", title: "T", ...fields });
const eventsFor = (sb: Sandbox, id: string) => sb.relay.events().filter((e) => e.sessionId === id);
const traces = (sb: Sandbox) => sb.trace("focus-terminal");

let triggers = 0;
/** The worker hands queued commands to the next watchdog POST; a dead row makes that POST. */
async function trigger(sb: Sandbox): Promise<void> {
  sb.record(`trigger-${++triggers}`, { pid: await sb.deadPid() });
}

spec("BS-WDA-61", "a Codex row whose rollout is missing or unreadable is never raised to needsAttention", async (sb) => {
  const unreadable = sb.codexRollout("u1", [ev("task_started"), ev("exec_approval_request", { call_id: "c1", command: ["rm", "x"] })]);
  chmodSync(unreadable, 0o000);
  const paths = [
    sb.record("m1", codex({ lastEvent: "working", op: "update", prio: 0, transcript: sb.path("~/.codex/sessions/missing.jsonl") })),
    sb.record("u1", codex({ lastEvent: "working", op: "update", prio: 0, transcript: unreadable })),
  ];
  const before = paths.map((p) => sb.file(p).text);
  try {
    await sb.helper.sweepOnce({ env: quiet });
  } finally {
    chmodSync(unreadable, 0o600);
  }
  expect(sb.relay.events()).toEqual([]);
  expect(paths.map((p) => sb.file(p).text)).toEqual(before);
});

spec("BS-WDA-62", "two live TUIs matching a daemon-fronted picker row: no tuiPid is stamped, nothing posted, and the 1 h TTL still settles it", async (sb) => {
  const now = Date.now();
  const cwd = sb.path("~/w/proj");
  for (const [tui, startedAt] of [[sb.liveProcess(), now - 65_000], [sb.liveProcess(), now - 64_000]] as const) {
    sb.record(`codex-pid-${tui.pid}`, codex({
      pid: tui.pid, provisional: true, tuiCwd: cwd, tuiStartedAt: startedAt, op: "done", lastEvent: "done", sentDone: true, title: "proj",
    }));
  }
  const row = {
    lastEvent: "needsAttention", op: "update", prio: 1, pendingPlanPicker: true, planPickerPendingSince: now, sessionStartedAt: now - 60_000,
    origin: { hook_event_name: "UserPromptSubmit", cwd, ppid: 937, ppid_command: "/Users/me/.codex/packages/standalone/current/codex app-server --listen unix://" },
    transcript: sb.codexRollout("d1", pendingPlan),
  };
  const path = sb.record("d1", codex(row));
  const before = sb.file(path).text;
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.file(path).text).toBe(before); // ambiguous: no tuiPid
  expect(eventsFor(sb, "d1")).toEqual([]);

  // The same ambiguous row past the hard TTL settles done anyway.
  sb.record("d1", codex({ ...row, ts: now - 2 * HOUR, planPickerPendingSince: now - HOUR }));
  for (const id of ["d1"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet });
  const [done, ...more] = eventsFor(sb, "d1");
  expect(more).toEqual([]);
  expect(done).toMatchObject({ op: "done", prio: 0 });
  expect(sb.file(path).json()).not.toHaveProperty("tuiPid");
});

spec("BS-WDA-63", "a verification marker past the 1 h TTL settles done even while the Codex daemon is unavailable", async (sb) => {
  const now = Date.now();
  sb.record("v1", codex({
    lastEvent: "working", op: "update", prio: 0, ts: now - 5_000, planPickerVerificationPending: true, planPickerPendingSince: now - HOUR,
    transcript: sb.codexRollout("v1", pendingPlan),
  }));
  for (const id of ["v1"]) sb.relay.sessions.set(id, { lastTs: 1, ended: false }); // rows the relay holds (D78)
  await sb.helper.sweepOnce({ env: quiet }); // bridge off: any daemon query would answer "unavailable"

  const [done, ...more] = eventsFor(sb, "v1");
  expect(more).toEqual([]);
  expect(done).toMatchObject({ op: "done", prio: 0 });
  const blob = await sb.phone.open(done.blob);
  expect(blob.status).toBe("done");
  expect(blob.dbg).toContain("ttl:fire");
  expect(sb.trace("plan-picker").filter((l) => l.sessionId === "v1" && l.marker === "set-pending")).toEqual([]); // never raised first
  expect(sb.file("sessions/v1.json").json()).toMatchObject({ planPickerSettled: true, op: "done", lastEvent: "done" });
});

spec("BS-WDA-64", "a picker raise whose POST fails is already durable as prio-1 on disk and still owns the session for the sweep", async (sb) => {
  sb.record("s1", codex({ lastEvent: "working", planPickerVerificationPending: true, transcript: sb.codexRollout("s1", pendingPlan) }));
  sb.relay.on("POST /v1/cc/event", { drop: true });
  await sb.helper.sweepOnce({ env: quiet });

  const [raise, ...more] = sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === "s1");
  expect(more).toEqual([]); // no greet or heartbeat re-sends the stale snapshot this sweep
  expect(raise!.json).toMatchObject({ op: "update", prio: 1, attentionKind: "userInput" });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({
    pendingPlanPicker: true, lastEvent: "needsAttention", op: "update", prio: 1, blob: raise!.json.blob,
  });
  expect(sb.trace("plan-picker").filter((l) => l.sessionId === "s1")).toEqual([
    expect.objectContaining({ marker: "set-pending", correctionPosted: false }),
  ]);
});

spec("BS-WDA-65", "Open on Mac never releases a request_user_input hold whose holder is dead or whose marker is past 10 min", { platforms: ["darwin"] }, async (sb) => {
  const card = { status: "decisionPending", title: "T", agent: "codex", permissionToolName: "request_user_input" };
  const holds = { dead: { pid: await sb.deadPid(), at: Date.now() }, stale: { pid: sb.livePid(), at: Date.now() - 600_001 } };
  for (const [id, h] of Object.entries(holds)) {
    const tui = await sb.tty("/Applications/kitty.app/Contents/MacOS/codex");
    sb.record(id, codex({ pid: tui.pid, lastEvent: "needsAttention", op: "update", prio: 1 }));
    sb.write(`sessions/${id}.hold`, { blob: await sb.phone.seal({ ...card, permissionRequestId: `req-${id}` }), ...h });
  }
  await sb.helper.start({ env: { ...withLan, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json (listener bound)" });
  for (const id of Object.keys(holds)) sb.relay.queueCommand(await sb.phone.command({ kind: "focus-terminal", sessionId: id }), `c-${id}`);
  await trigger(sb);
  await sb.waitFor(() => traces(sb).length >= 2, { what: "two focus trace lines" });

  for (const id of Object.keys(holds)) {
    const line = traces(sb).find((t) => t.id === `c-${id}`);
    expect(line).toMatchObject({ result: "focused", agent: "codex" });
    expect(line).not.toHaveProperty("releasedTuiInput");
    expect((await sb.phone.lan("answer-poll", { requestId: `req-${id}` })).reply?.payload).toEqual({ status: "pending" });
  }
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toEqual([]);
  await sb.helper.stop();
});

spec("BS-WDA-66", "a focus command naming a discovered row's codex-pid-<n> sentinel focuses that TUI", { platforms: ["darwin"] }, async (sb) => {
  const tui = await sb.tty("/Applications/kitty.app/Contents/MacOS/codex", { cwd: sb.path("~/w/proj") });
  await sb.helper.sweepOnce({ env: quiet });
  const id = `codex-pid-${tui.pid}`;
  expect(sb.file(`sessions/${id}.json`).json()).toMatchObject({ provisional: true, pid: tui.pid });

  sb.relay.queueCommand(await sb.phone.command({ kind: "focus-terminal", sessionId: id }), "c1");
  await trigger(sb);
  await sb.helper.sweepOnce({ env: quiet });
  expect(traces(sb)).toEqual([expect.objectContaining({ id: "c1", sessionId: id, result: "focused", pid: tui.pid, agent: "codex" })]);
  expect(sb.fakeCalls("osascript").at(-1)!.join(" ")).toContain("net.kovidgoyal.kitty");
});

spec("BS-WDA-67", "a 403 entitlement suspended marks free mode but is never a gone strike; a 409 pairing-not-claimed is neither", async (sb) => {
  const config = sb.file("config.json").text;
  sb.record("s1", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", { status: 403, json: { error: "entitlement suspended" } }, { status: 409, json: { error: "pairing not claimed" } });
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("free-mode").exists).toBe(true);
  expect(sb.file("gone-strikes").exists).toBe(false);

  sb.write("free-mode", String(Date.now() - 16 * MIN)); // expired: events go out again
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.relay.find("POST /v1/cc/event").map((r) => r.status)).toEqual([403, 409]);
  expect(Number(sb.file("free-mode").text)).toBeLessThan(Date.now() - 15 * MIN); // the 409 wrote no new mark
  expect(sb.file("gone-strikes").exists).toBe(false);
  expect(sb.file("sessions/s1.json").exists).toBe(true);
  expect(sb.file("config.json").text).toBe(config);
});

spec("BS-WDA-68", "under an expired free-mode mark a 409 answer leaves the LAN feed keyed off; only a 2xx re-keys it", async (sb) => {
  sb.write("free-mode", String(Date.now() - 20 * MIN));
  let pro = false;
  sb.relay.on("POST /v1/cc/event", () => (pro ? undefined : { status: 409, json: { error: "pairing not claimed" } }));
  await sb.helper.start({ env: { ...withLan, NOMO_POLL_MS: "100" } });
  // Windows opens the LAN socket only once the pairing is keyed (NOM-347), so under the mark nothing listens.
  if (!WINDOWS) await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json (listener bound)" });
  const answers = () => sb.phone.lan("ping").then((r) => r.status === 200, () => false);
  sb.record("s1", { pid: await sb.deadPid() });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 3 }); // three 409s
  // Barrier: a row written now is posted only by a LATER sweep, so the cycle that handled the third 409
  // (and its LAN re-key) has finished. Without it a 400 could come from a listener with no key yet.
  sb.record("probe", { pid: await sb.deadPid() });
  await sb.waitFor(() => sb.relay.find("POST /v1/cc/event").some((r) => r.json?.sessionId === "probe"), { what: "a later sweep (the probe row posted)" });
  expect(await answers()).toBe(false);
  expect(sb.file("lan.json").exists).toBe(!WINDOWS);
  expect(sb.file("free-mode").exists).toBe(true);
  for (const r of sb.relay.find("POST /v1/cc/event")) expect(r.json).not.toHaveProperty("lanHint");

  pro = true;
  await sb.waitFor(() => !sb.file("sessions/s1.json").exists, { what: "the 2xx end" });
  expect(sb.file("free-mode").exists).toBe(false);
  await sb.waitFor(answers, { what: "the LAN listener to answer" });
  await sb.helper.stop();
});

spec("BS-WDA-69", "the Free→Pro flip forces one greet beat carrying the LAN hint; no marker, fresh or expired, ever forces one", async (sb) => {
  sb.write("free-mode", String(Date.now())); // Free: nothing is sent, the first sweep's greet included
  const blob = await sb.phone.seal({ status: "working", title: "T" });
  sb.record("g", { lastEvent: "working", op: "update", prio: 0, blob });
  await sb.helper.start({ env: { ...withLan, NOMO_POLL_MS: "100" } });
  // Windows opens the LAN socket at the flip itself (NOM-347): no socket, no firewall dialog, while free.
  if (!WINDOWS) await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json (listener bound)" });
  await Bun.sleep(500);
  sb.write("free-mode", String(Date.now() - 20 * MIN)); // expired: events may flow, LAN may not
  await Bun.sleep(500);
  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]);
  expect(sb.file("lan.json").exists).toBe(!WINDOWS);

  rmSync(sb.path("free-mode")); // presence answered "pro"
  const greet = await sb.relay.waitFor("POST /v1/cc/event");
  expect(greet.json).toMatchObject({ sessionId: "g", op: "update", blob });
  expect(Object.keys(greet.json).at(-1)).toBe("lanHint");
  expect(await sb.phone.open(greet.json.lanHint)).toMatchObject({ port: sb.file("lan.json").json<{ port: number }>().port });
  await Bun.sleep(500);
  expect(sb.relay.find("POST /v1/cc/event")).toHaveLength(1);
  await sb.helper.stop();
});

spec("BS-WDA-70", "no POST but the helper's own claims the watchdog role: a hold's decision traffic, codex-notify and the pairing-stash flush send none", { paired: false }, async (sb) => {
  // The stash flush: a pairing completed by `pair wait` posts the session the QR was shown from.
  expect((await sb.run("pair")).exitCode).toBe(0);
  sb.write("pending-event.json", {
    sessionId: "st1", op: "update", prio: 0, blob: { status: "working", title: "T", machine: "Test Mac", label: "proj", sid: "st1" },
    stashedAt: Date.now(), pid: sb.livePid(),
  });
  await sb.phone.claim();
  expect((await sb.run("pair", { args: ["wait"], timeoutMs: 30_000 })).exitCode).toBe(0);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["st1"]);

  // codex-notify, posting directly.
  const notify = await sb.run("codex-notify", {
    args: [JSON.stringify({ type: "agent-turn-complete", "thread-id": "n1", "turn-id": "u1", cwd: "/tmp/p", "input-messages": ["Fix the bug"] })],
    env: { NOMO_NOTIFY_DEFER_MS: "0", NOMO_OUTBOX: "0" },
  });
  expect(notify.exitCode).toBe(0);
  expect(sb.relay.events().some((e) => e.sessionId === "n1")).toBe(true);

  // A Claude approval hold, answered from the phone.
  const hold = sb.start("cc-permission", {
    env: { NOMO_HOLD_POLL_MS: "100", NOMO_OUTBOX: "0" },
    stdin: { session_id: "h1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" }, permission_mode: "default", transcript_path: sb.path("~/t.jsonl") },
  });
  await sb.phone.answerNextDecision({ decision: "allow" });
  expect((await hold.done).stdout).toContain('"allow"');

  for (const route of ["POST /v1/cc/event", "POST /v1/cc/decision", "GET /v1/cc/decision/:id"]) expect(sb.relay.find(route).length).toBeGreaterThan(0);
  expect(sb.relay.requests.filter((r) => "x-cc-role" in r.headers).map((r) => r.route)).toEqual([]);
});

spec("BS-WDA-71", "a discovered TUI whose start POST times out is kept and traced provisional-create with outcome failed, error timeout and ms", { timeoutMs: 40_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { delayMs: 3000 });
  const tui = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/slow") });
  await sb.helper.sweepOnce({ env: quiet });

  const id = `codex-pid-${tui.pid}`;
  expect(sb.file(`sessions/${id}.json`).json()).toMatchObject({ provisional: true, pid: tui.pid });
  const [line, ...more] = sb.trace("provisional-create");
  expect(more).toEqual([]);
  expect(line).toMatchObject({ sessionId: id, op: eventsFor(sb, id)[0].op, outcome: "failed", error: "timeout" });
  expect(line!.ms).toBeGreaterThanOrEqual(1000);
  expect(line!.ms).toBeLessThan(3000);
  expect(line).not.toHaveProperty("status");
});
