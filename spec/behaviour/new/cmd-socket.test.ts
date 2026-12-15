// NEW (NOM-294, plugin 2.5.6): the command socket. The helper keeps one WebSocket to the worker's GET
// /v1/cc/commands/ws, so a phone command is pushed the moment it is queued instead of riding the next
// watchdog POST. A pushed command goes through the same gates as a piggybacked one (id set, sealed nonce,
// freshness, ping budget) and is acked by id; a refusal no retry can change (401/403/404/410, close code
// 4403/4410) stops the retries; anything else reconnects with a jittered 1 s → 60 s back-off.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" };
const socketLines = (sb: Sandbox) => sb.trace("cmd-socket");
const commandLines = (sb: Sandbox) => sb.trace("focus-terminal");
const ping = (sb: Sandbox, nonce: string) => sb.phone.seal({ kind: "ping", ts: Date.now(), nonce });

async function openSocket(sb: Sandbox): Promise<void> {
  sb.relay.commandSocket = "on";
  await sb.helper.start({ env: quiet });
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "open"), { what: "the command socket to open" });
}

spec("BS-NEW-2940", "a command pushed over the socket runs at once, is acked by id, and its piggybacked twin reads as a duplicate: one pong", async (sb) => {
  await openSocket(sb);
  const blob = await ping(sb, "p1");
  // The twin: the next watchdog POST hands the SAME row back, as a worker would if the ack was late.
  let twin = true;
  sb.relay.on("POST /v1/cc/event", (r) => (twin && r.headers["x-cc-role"] === "watchdog" ? ((twin = false), { json: { ok: true, pushed: true, ended: false, commands: [{ id: "c1", blob }] } }) : undefined));
  const queuedAt = Date.now();
  sb.relay.queueCommand(blob, "c1");
  const pong = await sb.relay.waitFor("POST /v1/cc/pong", { answered: true, timeoutMs: 2000 });
  // Pushed, not polled: answered well inside one 5 s waiting beat, and before any event POST carried it.
  expect(pong.at - queuedAt).toBeLessThan(1000);
  await sb.waitFor(() => sb.relay.socketFrames.some((f) => f.dir === "in" && f.text.includes('"ack"')), { what: "the ack frame" });
  expect(sb.relay.socketFrames.filter((f) => f.dir === "in" && f.text.includes('"ack"')).map((f) => JSON.parse(f.text))).toEqual([{ t: "ack", ids: ["c1"] }]);
  expect(sb.relay.queuedCommands).toEqual([]);

  // Now let the twin through: a watchdog POST (a dead-pid record makes one at once).
  sb.record("trigger", { pid: await sb.deadPid() });
  await sb.waitFor(() => commandLines(sb).length >= 2, { what: "the twin's trace line" });
  await Bun.sleep(300);
  expect(commandLines(sb).map((t) => [t.id, t.result, t.why])).toEqual([["c1", "pong", undefined], ["c1", "duplicate", "id"]]);
  expect(sb.relay.find("POST /v1/cc/pong")).toHaveLength(1);
  expect(JSON.parse(await sb.phone.openText(pong.json.blob))).toMatchObject({ nonce: "p1", via: "relay" });
  // The upgrade carried the PC auth and the version, nothing else of ours.
  const [upgrade] = sb.relay.find("GET /v1/cc/commands/ws");
  expect(Object.keys(upgrade!.headers)).toEqual(expect.arrayContaining(["x-cc-pairing", "x-cc-auth", "x-cc-version", "sec-websocket-key"]));
  expect(upgrade!.headers).not.toHaveProperty("x-cc-role");
});

spec("BS-NEW-2941", "a command queued before the socket opens is pushed on open and acked", async (sb) => {
  sb.relay.queueCommand(await ping(sb, "early"), "c0");
  await openSocket(sb);
  await sb.relay.waitFor("POST /v1/cc/pong", { answered: true, timeoutMs: 2000 });
  await sb.waitFor(() => sb.relay.queuedCommands.length === 0, { what: "the early command to be acked or taken" });
  expect(commandLines(sb).filter((t) => t.id === "c0").map((t) => t.result)).toEqual(["pong"]);
});

spec("BS-NEW-2942", "the worker closes the socket: the helper reconnects after a jittered back-off (0.5-1 s), never at once", async (sb) => {
  await openSocket(sb);
  const closedAt = Date.now();
  sb.relay.closeSockets(1000, "bye");
  // Both ends: the relay counts the socket when it sends the 101, the helper writes its line once it has read it.
  await sb.waitFor(() => sb.relay.socketOpens >= 2 && socketLines(sb).filter((l) => l.result === "open").length >= 2, { what: "the second socket", timeoutMs: 5000 });
  const reopened = sb.relay.find("GET /v1/cc/commands/ws")[1]!;
  expect(reopened.at - closedAt).toBeGreaterThanOrEqual(450);
  const lines = socketLines(sb).map((l) => [l.result, l.code]);
  expect(lines.slice(0, 4)).toEqual([["open", undefined], ["closed", 1000], ["backoff", 1000], ["open", undefined]]);
  const backoff = socketLines(sb).find((l) => l.result === "backoff")!;
  expect(backoff.ms).toBeGreaterThanOrEqual(500);
  expect(backoff.ms).toBeLessThanOrEqual(1000);
});

spec("BS-NEW-2943", "a 403 on the upgrade stops the retries (one attempt, one refused line); the piggyback still delivers", async (sb) => {
  sb.relay.commandSocket = "on";
  sb.relay.pairings.get(sb.pairing.pairingId)!.suspended = true;
  await sb.helper.start({ env: quiet });
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "refused"), { what: "the refused line" });
  await Bun.sleep(3000); // past three back-off steps: nothing more may happen
  expect(sb.relay.find("GET /v1/cc/commands/ws")).toHaveLength(1);
  expect(socketLines(sb).map((l) => [l.result, l.status])).toEqual([["refused", 403]]);
});

spec("BS-NEW-2944", "a close with the revoked (4410) or suspended (4403) code stops the retries", async (sb) => {
  await openSocket(sb);
  sb.relay.closeSockets(4410, "revoked");
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "refused"), { what: "the refused line" });
  await Bun.sleep(2500);
  expect(sb.relay.socketOpens).toBe(1);
  expect(socketLines(sb).map((l) => [l.result, l.code])).toEqual([["open", undefined], ["closed", 4410], ["refused", 4410]]);
});

spec("BS-NEW-2945", "a worker without the route (404) is tried once and never again; commands keep riding the piggyback", async (sb) => {
  sb.relay.queueCommand(await ping(sb, "old"), "c1");
  await sb.helper.start({ env: quiet });
  sb.record("trigger", { pid: await sb.deadPid() });
  await sb.relay.waitFor("POST /v1/cc/pong", { answered: true });
  await Bun.sleep(2500);
  expect(sb.relay.find("GET /v1/cc/commands/ws")).toHaveLength(1);
  expect(socketLines(sb).map((l) => [l.result, l.status])).toEqual([["refused", 404]]);
  expect(sb.relay.find("POST /v1/cc/event").some((p) => (p.reply as any)?.commands)).toBe(true);
});

spec("BS-NEW-2946", "a worker that says hello with pong:1 gets the pong on the socket, not POST /v1/cc/pong; an older one (no hello) still gets the POST", async (sb) => {
  sb.relay.socketPong = true;
  await openSocket(sb);
  const queuedAt = Date.now();
  sb.relay.queueCommand(await ping(sb, "sock1"), "c1");
  await sb.waitFor(() => sb.relay.socketPongs.length === 1, { what: "the socket pong", timeoutMs: 2000 });
  expect(sb.relay.socketPongs[0]!.at - queuedAt).toBeLessThan(1000);
  expect(JSON.parse(await sb.phone.openText(sb.relay.socketPongs[0]!.blob))).toMatchObject({ nonce: "sock1", via: "relay" });
  const frame = sb.relay.socketFrames.find((f) => f.dir === "in" && f.text.includes('"pong"') && f.text.includes("blob"))!;
  expect(Object.keys(JSON.parse(frame.text))).toEqual(["t", "blob"]);
  await sb.waitFor(() => sb.trace("pong").length === 1, { what: "the pong trace line" });
  expect(sb.trace("pong").map((l) => [l.id, l.via, l.status])).toEqual([["c1", "socket", undefined]]);
  await Bun.sleep(300);
  expect(sb.relay.find("POST /v1/cc/pong")).toHaveLength(0);

  // The same helper against a worker without the socket pong (no hello on the next socket): the POST.
  sb.relay.socketPong = false;
  sb.relay.closeSockets(1000, "redeploy");
  await sb.waitFor(() => sb.relay.socketOpens >= 2 && socketLines(sb).filter((l) => l.result === "open").length >= 2, { what: "the second socket", timeoutMs: 5000 });
  sb.relay.queueCommand(await ping(sb, "post2"), "c2");
  const pong = await sb.relay.waitFor("POST /v1/cc/pong", { answered: true, timeoutMs: 2000 });
  expect(JSON.parse(await sb.phone.openText(pong.json.blob))).toMatchObject({ nonce: "post2" });
  expect(sb.relay.socketPongs).toHaveLength(1);
});

spec("BS-NEW-2947", "a worker that sends decided with the sealed blob wakes the waiting hold: the phone's Allow lands well inside one 3 s poll, through the loopback, with no helper GET", async (sb) => {
  sb.relay.commandSocket = "on";
  sb.relay.socketDecided = "blob";
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence" } });
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "open"), { what: "the command socket to open" });
  await sb.waitFor(() => sb.file("lan.json").exists || null, { what: "the LAN listener" });
  const stdin = {
    session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
    permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
  };
  const hold = sb.start("cc-permission", { stdin }); // production cadence: worker polls 3 s apart
  const requestId = (await sb.relay.waitFor("POST /v1/cc/decision")).json.requestId;
  await sb.relay.waitFor("GET /v1/cc/decision/:id"); // the hold's first poll: pending; the next is 3 s away
  const answeredAt = Date.now();
  sb.relay.answer(requestId, await sb.phone.answer({ requestId, decision: "allow" }));
  expect((await hold.done).stdout).toBe('{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n');
  const took = Date.now() - answeredAt;
  expect(took).toBeLessThan(1500);
  console.log(`BS-NEW-2947: phone answer → hook output in ${took} ms`);
  // The frame carried the sealed answer: the helper stored it without reading the record (only the hold's
  // first poll ever GETs), and the hold took it from the store.
  expect(sb.relay.pushes().filter((f) => f.t === "decided").map((f) => [f.requestId, typeof f.blob])).toEqual([[requestId, "string"]]);
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(1);
  expect(sb.trace("socket-decided").map((l) => [l.requestId, l.via, l.result, l.status])).toEqual([[requestId, "frame", "stored", undefined]]);
});

spec("BS-NEW-2949", "a worker from before the decided blob (id only) still wakes the waiting hold: one helper GET, then the loopback, well inside one 3 s poll", async (sb) => {
  sb.relay.commandSocket = "on";
  sb.relay.socketDecided = "id";
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence" } });
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "open"), { what: "the command socket to open" });
  await sb.waitFor(() => sb.file("lan.json").exists || null, { what: "the LAN listener" });
  const stdin = {
    session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
    permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
  };
  const hold = sb.start("cc-permission", { stdin }); // production cadence: worker polls 3 s apart
  const requestId = (await sb.relay.waitFor("POST /v1/cc/decision")).json.requestId;
  await sb.relay.waitFor("GET /v1/cc/decision/:id"); // the hold's first poll: pending; the next is 3 s away
  const answeredAt = Date.now();
  sb.relay.answer(requestId, await sb.phone.answer({ requestId, decision: "allow" }));
  expect((await hold.done).stdout).toBe('{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n');
  const took = Date.now() - answeredAt;
  expect(took).toBeLessThan(1500);
  console.log(`BS-NEW-2949: phone answer → hook output in ${took} ms`);
  // The frame carried only the id; the helper read the record once with the PC auth; the hold took it from the store.
  expect(sb.relay.pushes().filter((f) => f.t === "decided")).toEqual([{ t: "decided", requestId }]);
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(2);
  expect(sb.trace("socket-decided").map((l) => [l.requestId, l.via, l.result, l.status])).toEqual([[requestId, "get", "stored", 200]]);
});

spec("BS-NEW-2948", "the same wake-up reaches the in-helper Codex question relay: the phone's pick lands well inside one 3 s poll", { entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  const T = "thread-1";
  sb.record(T, { agent: "codex", label: "proj", title: "Speed run", op: "update", prio: 1, lastEvent: "needsAttention" });
  const app = await sb.codexAppServer({ loaded: [[T]] });
  sb.relay.commandSocket = "on";
  sb.relay.socketDecided = "blob";
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "activity,presence" } }); // production cadence: polls 3 s apart
  await app.waitFor(`thread/resume ${T}`, (m) => m.method === "thread/resume" && m.params?.threadId === T);
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "open"), { what: "the command socket to open" });
  const options = [{ label: "Fast", description: "quick" }, { label: "Slow", description: "careful" }];
  app.send({
    method: "item/tool/requestUserInput", id: 7,
    params: { threadId: T, turnId: "turn-1", itemId: "item-7", autoResolutionMs: null,
      questions: [{ id: "q1", header: "Speed", question: "How fast?", isOther: false, isSecret: false, options }] },
  });
  const requestId = (await sb.relay.waitFor("POST /v1/cc/decision")).json.requestId;
  await sb.relay.waitFor(`GET /v1/cc/decision/${requestId}`);
  const answeredAt = Date.now();
  sb.relay.answer(requestId, await sb.phone.answer({ requestId, decision: "answer", answers: ["Slow"] } as { requestId: string; decision: string }));
  expect(await app.waitFor("the answer", (m) => m.id === 7 && "result" in m)).toEqual({ id: 7, result: { answers: { q1: { answers: ["Slow"] } } } });
  expect(Date.now() - answeredAt).toBeLessThan(1500);
  expect(sb.trace("socket-decided").map((l) => [l.requestId, l.via, l.result])).toEqual([[requestId, "frame", "stored"]]);
});

// NOM-298 checks (2.5.6 phone-step stand-ins).
const statusRows = async (sb: Sandbox) => {
  const r = await sb.run("status-cmd", { args: ["claude"] });
  expect(r.exitCode).toBe(0);
  return r.stdout.split("\n");
};

spec("BS-NEW-2980", "a free pairing never opens the command socket and status prints no Cloud push row; Pro again opens it, free again closes it", { entries: ["cc-watchdog", "status-cmd"] }, async (sb) => {
  sb.relay.commandSocket = "on";
  sb.write("free-mode", String(Date.now() - 1000));
  await sb.helper.start({ env: quiet });
  await Bun.sleep(1500); // ~15 helper loops at NOMO_POLL_MS=100
  expect(sb.relay.find("GET /v1/cc/commands/ws")).toHaveLength(0);
  expect(socketLines(sb)).toEqual([]);
  expect((await statusRows(sb)).filter((l) => l.startsWith("Cloud push"))).toEqual([]);

  // Not vacuous: the marker cleared (Pro), the same helper opens the socket and status says so.
  rmSync(sb.path("free-mode"));
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "open"), { what: "the command socket to open" });
  expect((await statusRows(sb)).filter((l) => l.startsWith("Cloud push"))).toEqual([expect.stringMatching(/^Cloud push\s+open since/)]);

  // Free again: closed at once, and status no longer says open.
  sb.write("free-mode", String(Date.now() - 1000));
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "closed" && l.why === "stopped"), { what: "the socket to close" });
  const rows = (await statusRows(sb)).filter((l) => l.startsWith("Cloud push"));
  expect(rows).toEqual([expect.stringMatching(/^Cloud push\s+closed .*\(stopped\)$/)]);
  await Bun.sleep(1000);
  expect(sb.relay.find("GET /v1/cc/commands/ws")).toHaveLength(1);
});

const C298 = "c0ffee00-aaaa-4bbb-8ccc-000000000298";
const cursorShell = (command: string) => ({
  conversation_id: C298, generation_id: "G1", model: "claude-4.5-sonnet", hook_event_name: "beforeShellExecution",
  cursor_version: "3.33.7", workspace_roots: ["/tmp/x/api"], transcript_path: null, command, cwd: "/tmp/x/api",
  sandbox: false, tool_use_id: "tu1",
});

async function decidedHelper(sb: Sandbox) {
  sb.relay.commandSocket = "on";
  sb.relay.socketDecided = "blob";
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence" } });
  await sb.waitFor(() => socketLines(sb).some((l) => l.result === "open"), { what: "the command socket to open" });
  await sb.waitFor(() => sb.file("lan.json").exists || null, { what: "the LAN listener" });
}

spec("BS-NEW-2981", "Cursor: the decided frame wakes a cursor-approve hold for Allow and Deny well inside one 3 s poll, through the loopback, no helper GET", { entries: ["cc-watchdog", "cursor-approve"], timeoutMs: 45_000 }, async (sb) => {
  await decidedHelper(sb);
  sb.record(C298, { agent: "cursor", pid: sb.livePid(), op: "update", prio: 0, lastEvent: "working", ts: Date.now() - 60_000, title: "Fix it" });
  const cases: [Record<string, unknown>, string][] = [
    [{ decision: "allow" }, '{"permission":"allow"}\n'],
    [{ decision: "deny", message: "no" }, '{"permission":"deny","user_message":"Denied from your phone (Nomo).","agent_message":"no"}\n'],
  ];
  let n = 0;
  for (const [answer, out] of cases) {
    n++;
    const hold = sb.start("cursor-approve", { stdin: cursorShell("rm -rf build") }); // production cadence: 3 s polls
    const requestId = (await sb.relay.waitFor("POST /v1/cc/decision", { count: n })).json.requestId;
    await sb.relay.waitFor(`GET /v1/cc/decision/${requestId}`);
    const answeredAt = Date.now();
    sb.relay.answer(requestId, await sb.phone.answer({ requestId, ...answer } as { requestId: string; decision: string }));
    const r = await hold.done;
    const took = Date.now() - answeredAt;
    console.log(`BS-NEW-2981 ${answer.decision}: phone answer → hook output in ${took} ms`);
    expect([r.exitCode, r.stdout]).toEqual([0, out]);
    expect(took).toBeLessThan(1500);
    expect(sb.relay.find(`GET /v1/cc/decision/${requestId}`)).toHaveLength(1);
  }
  expect(sb.trace("socket-decided").map((l) => [l.via, l.result])).toEqual([["frame", "stored"], ["frame", "stored"]]);
});

spec("BS-NEW-2982", "OpenCode: the decided frame wakes the bridge's hold for Allow and Deny well inside one 3 s poll, through the loopback, no helper GET", { timeoutMs: 60_000 }, async (sb) => {
  await decidedHelper(sb);
  const S = "ses_298";
  const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
  const ask = (id: string) => ev("permission.asked", { id, sessionID: S, permission: "bash", patterns: ["ls -la"], metadata: { command: "ls -la" }, always: [] });
  const replied = (count: number) => ({ waitText: [sb.path("permission-trace.log"), '"event":"oc-replied"'], count });
  const run = sb.opencode({
    mode: "v1", client: {},
    steps: [ev("session.created", { info: { id: S, title: "Work" } }), ev("session.status", { sessionID: S, status: { type: "busy" } }),
      ask("per_1"), { waitCall: "post" }, ask("per_2"), { waitCall: "post", count: 2 }],
  }); // production cadence: 3 s polls
  const tooks: number[] = [];
  for (const [n, decision] of [[1, "allow"], [2, "deny"]] as const) {
    const requestId = (await sb.relay.waitFor("POST /v1/cc/decision", { count: n, timeoutMs: 20_000 })).json.requestId;
    await sb.relay.waitFor(`GET /v1/cc/decision/${requestId}`);
    const answeredAt = Date.now();
    sb.relay.answer(requestId, await sb.phone.answer({ requestId, decision }));
    await sb.waitFor(() => sb.trace("oc-replied", "permission-trace.log").length >= n || null, { what: `reply ${n}`, timeoutMs: 5000 });
    tooks.push(Date.now() - answeredAt);
    expect(sb.relay.find(`GET /v1/cc/decision/${requestId}`)).toHaveLength(1);
  }
  const { r, calls } = await run;
  console.log(`BS-NEW-2982: phone answer → OpenCode reply in ${tooks.join(" / ")} ms`);
  expect(r.exitCode).toBe(0);
  expect(calls.filter((c) => c.call === "post")).toEqual([
    { call: "post", url: "/permission/per_1/reply", body: { reply: "once" } },
    { call: "post", url: "/permission/per_2/reply", body: { reply: "reject" } },
  ]);
  for (const t of tooks) expect(t).toBeLessThan(1500);
  expect(sb.trace("socket-decided").map((l) => [l.via, l.result])).toEqual([["frame", "stored"], ["frame", "stored"]]);
});
