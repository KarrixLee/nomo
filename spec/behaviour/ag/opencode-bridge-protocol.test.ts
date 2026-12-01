// AG: `opencode-bridge`, driven directly over its JSON lines (plan 3.9; the protocol is written down in
// engine/src/opencode_bridge/proto.rs). The plugin's side of it is pinned by the other OpenCode cases; these
// pin the bridge's own answers: hello, send, hold/cancel, the phone's replies and interrupts, receipts, and
// what it does with lines it cannot serve. The bridge's stdout is read once it exits (stdin closed).
import { expect } from "bun:test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, type Proc, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
/** The cases start the bridge through `bridge()` below, where the entry scan cannot see it. */
const ENTRY = { entries: ["opencode-bridge"] };
const UUID_A = "0f8fad5b-d9cb-469f-a165-70867728950e";
const UUID_B = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

/** Start a bridge with a writable stdin; `say` writes one request line. */
function bridge(sb: Sandbox, env: Record<string, string> = {}): { proc: Proc; say: (m: Record<string, unknown>) => void; lines: () => Promise<Record<string, any>[]> } {
  const proc = sb.start("opencode-bridge", { keepStdinOpen: true, env, timeoutMs: 60_000 });
  return {
    proc,
    say: (m) => proc.stdin!.write(`${JSON.stringify(m)}\n`),
    lines: async () => {
      proc.stdin!.end();
      const r = await proc.done;
      expect([r.exitCode, r.stderr]).toEqual([0, ""]);
      return r.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l));
    },
  };
}
const hello = (controls?: string[]) => ({ type: "hello", id: 1, proto: 1, pid: 4242, ppid: 4241, version: PLUGIN_VERSION, ...(controls ? { controls } : {}) });
const frame = (sessionId: string, op: string, status: string) => ({ sessionId, op, prio: 0, status, title: "Work", startedAt: 1700000000000 });

spec("BS-AG-703", "hello answers unpaired and paired (with the machine name); a line it cannot serve is answered bad-request or dropped, and the bridge keeps serving until stdin ends", ENTRY, async (sb) => {
  const config = sb.file("config.json").text;
  sb.write("config.json", "{}");
  const unpaired = bridge(sb);
  unpaired.say(hello());
  unpaired.say({ type: "send", id: 2, frame: frame("ses_703", "start", "working") });
  expect(await unpaired.lines()).toEqual([
    { id: 1, proto: 1, paired: false, version: PLUGIN_VERSION },
    { id: 2, delivered: false, sealed: false },
  ]);

  sb.write("config.json", config);
  const paired = bridge(sb);
  paired.say(hello());
  paired.proc.stdin!.write("not json\n");
  paired.say({ type: "bogus", id: 7 });
  paired.say({ type: "send", id: 8, frame: { ...frame("../escape", "start", "working") } });
  paired.say({ type: "receipt", id: 9, sessionId: "ses_703", mid: "x", state: "d" });
  paired.say({ type: "hold", id: 10, requestId: "NOT-A-UUID", input: "{}" });
  paired.say({ type: "trace", event: { nested: { no: 1 } } });
  paired.say({ type: "resolve", id: 11, requestId: UUID_A });
  expect(await paired.lines()).toEqual([
    { id: 1, proto: 1, paired: true, machine: "Test Mac", version: PLUGIN_VERSION },
    { id: 7, error: "bad-request" },
    { id: 8, error: "bad-request" },
    { id: 9, error: "bad-request" },
    { id: 10, error: "bad-request" },
    { id: 11, ok: false }, // a card the relay never saw: 404, still asked
  ]);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json)).toEqual([{ requestId: UUID_A }]);
});

spec("BS-AG-704", "send writes the record BEFORE the relay sees the frame, with the hook's five headers; delivered follows the relay; a done's debt clears only on a 2xx", ENTRY, async (sb) => {
  const S = "ses_704";
  const seen: boolean[] = [];
  let refuseDone = true;
  sb.relay.on("POST /v1/cc/event", (q) => {
    seen.push(sb.file(`sessions/${S}.json`).exists);
    if (q.json.op === "done" && refuseDone) { refuseDone = false; return { status: 500, json: { error: "boom" } }; }
    return undefined;
  });
  const b = bridge(sb);
  b.say(hello());
  b.say({ type: "send", id: 2, dir: join(sb.root, "work", "api"), frame: frame(S, "start", "working") });
  await sb.relay.waitFor("POST /v1/cc/event");
  b.say({ type: "send", id: 3, frame: frame(S, "done", "done") });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 2 });
  await sb.waitFor(() => sb.file(`sessions/${S}.json`).json().op === "done", { what: "the done record" });
  const owed = sb.file(`sessions/${S}.json`).json().donePending;
  b.say({ type: "send", id: 4, frame: frame(S, "done", "done") });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 3 });
  const lines = await b.lines();

  expect(lines.slice(1)).toEqual([
    { id: 2, delivered: true, sealed: true },
    { id: 3, delivered: false, sealed: true },
    { id: 4, delivered: true, sealed: true },
  ]);
  expect(seen).toEqual([true, true, true]);
  expect(owed).toBe(true);
  const rec = sb.file(`sessions/${S}.json`).json();
  expect(rec.donePending).toBeUndefined();
  expect(rec).toMatchObject({ pid: 4242, agent: "opencode", transcript: "", origin: { hook_event_name: "opencode", ppid: 4241 } });
  expect(sb.file("last-hook-opencode").text).toMatch(/^\d+$/);
  const [first] = sb.relay.find("POST /v1/cc/event");
  expect(first!.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret,
    "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on",
  });
  expect(first!.headers["x-cc-role"]).toBeUndefined();
  expect(await sb.phone.open(first!.json.blob)).toMatchObject({ status: "working", title: "Work", label: "api", agent: "opencode" });
});

spec("BS-AG-705", "hold puts the card up under the plugin's request id; cancel withdraws it (a resolve, no line); a phone answer comes back as the decision line", { ...ENTRY, env: FAST, timeoutMs: 60_000 }, async (sb) => {
  const S = "ses_705";
  const input = JSON.stringify({ session_id: S, hook_event_name: "PermissionRequest", tool_name: "shell", tool_input: { command: "ls -la" } });
  const b = bridge(sb);
  b.say(hello());
  b.say({ type: "hold", id: 2, requestId: UUID_A, input, grant: "cmd:ls" });
  const card = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
  expect(card.requestId).toBe(UUID_A);
  await sb.waitFor(() => sb.file(`sessions/${S}.hold`).exists, { what: "the hold marker" });
  b.say({ type: "cancel", requestId: UUID_A });
  await sb.relay.waitFor("POST /v1/cc/decision/resolve");

  b.say({ type: "hold", id: 3, requestId: UUID_B, input });
  const second = await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
  expect(second.requestId).toBe(UUID_B);
  await sb.waitFor(() => !sb.file(`sessions/${S}.hold`).exists || null, { what: "the second hold to end" });
  await Bun.sleep(300);
  const lines = await b.lines();

  expect((await sb.phone.open(card.blob))).toMatchObject({ permissionToolName: "shell", permissionGrant: "cmd:ls", permissionRequestId: UUID_A });
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json.requestId)).toEqual([UUID_A]);
  const answers = lines.filter((l) => l.id === 2 || l.id === 3);
  expect(answers[0]).toEqual({ id: 2, line: null, granted: true, delegated: false });
  expect(answers[1]).toMatchObject({ id: 3, granted: true, delegated: false });
  expect(JSON.parse(answers[1].line)).toEqual({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision: { behavior: "allow" } } });
  for (const t of sb.trace(undefined, "permission-trace.log")) expect(t.agent).toBe("opencode");
});

spec("BS-AG-706", "on 2.x the bridge announces a phone reply and a fresh interrupt for this server's session WITHOUT consuming them, hands both over once on `take`, writes the receipt it is told, and leaves other sessions' files alone", ENTRY, async (sb) => {
  const S = "ses_706";
  const b = bridge(sb);
  b.say(hello(["reply", "interrupt", "denyNote"]));
  b.say({ type: "send", id: 2, frame: frame(S, "start", "working"), extra: { controls: ["reply", "interrupt", "denyNote"] } });
  await sb.relay.waitFor("POST /v1/cc/event");
  sb.write(`sessions/${S}.abcd1234.agy-inbox`, { mid: "abcd1234", text: "also run lint", ts: 1 });
  sb.write(`sessions/${S}.oc-interrupt`, { at: Date.now() });
  sb.write("sessions/ses_other.abcd1234.agy-inbox", { mid: "abcd1234", text: "not ours", ts: 1 });
  sb.write("sessions/ses_other.oc-interrupt", { at: Date.now() });
  // Another server's session (its record names another pid): never announced from here.
  sb.write("sessions/ses_706far.json", { pid: 4343, agent: "opencode", op: "start" });
  sb.write("sessions/ses_706far.oc-interrupt", { at: Date.now() });
  await Bun.sleep(2300); // two watch ticks with nobody claiming: everything stays where the helper put it
  const untouched = [`${S}.abcd1234.agy-inbox`, `${S}.oc-interrupt`, "ses_706far.oc-interrupt", "ses_other.abcd1234.agy-inbox", "ses_other.oc-interrupt"];
  expect(sb.ls("sessions").filter((n) => /inbox|interrupt|take/.test(n)).sort()).toEqual(untouched.sort());
  b.say({ type: "take", id: 3, sessionId: S });
  await sb.waitFor(() => !sb.file(`sessions/${S}.oc-interrupt`).exists && !sb.file(`sessions/${S}.abcd1234.agy-inbox`).exists || null, { what: "the take to consume both" });
  b.say({ type: "take", id: 4, sessionId: S });
  b.say({ type: "receipt", id: 5, sessionId: S, mid: "abcd1234", state: "d" });
  b.say({ type: "send", id: 6, frame: frame(S, "update", "working"), extra: { controls: ["reply", "interrupt", "denyNote"] } });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 2 });
  await Bun.sleep(1200); // one more watch tick: nothing left to announce for S
  const lines = await b.lines();

  const events = lines.filter((l) => l.type !== undefined);
  const before = lines.findIndex((l) => l.id === 3);
  expect(events.length).toBeGreaterThanOrEqual(2);
  expect(new Set(events.map((e) => JSON.stringify(e)))).toEqual(new Set([JSON.stringify({ type: "pending", sessionId: S })]));
  expect(lines.slice(before + 1).filter((l) => l.type !== undefined)).toEqual([]); // none after the take
  expect(lines).toContainEqual({ id: 3, interrupt: true, replies: [{ mid: "abcd1234", text: "also run lint" }] });
  expect(lines).toContainEqual({ id: 4, interrupt: false, replies: [] });
  expect(lines).toContainEqual({ id: 5, ok: true });
  expect(sb.file(`sessions/${S}.abcd1234.agy-reply`).text).toBe("d");
  const update = sb.relay.find("POST /v1/cc/event")[1]!;
  expect((await sb.phone.open(update.json.blob))).toMatchObject({ controls: ["reply", "interrupt", "denyNote"], replies: { abcd1234: "d" } });
  expect(sb.file("sessions/ses_other.abcd1234.agy-inbox").exists).toBe(true);
  expect(sb.file("sessions/ses_other.oc-interrupt").exists).toBe(true);
  expect(sb.file("sessions/ses_706far.oc-interrupt").exists).toBe(true);
});

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });

spec("BS-AG-707", "a bridge that dies mid-session is started again by the next event, which is delivered; the hold that was running posts no reply to OpenCode", { env: FAST, timeoutMs: 60_000 }, async (sb) => {
  const S = "ses_707";
  const ask = ev("permission.asked", { id: "per_1", sessionID: S, permission: "bash", patterns: ["ls"], metadata: { command: "ls" }, always: [] });
  const killed = join(sb.root, "tmp", "killed");
  const run = sb.opencode({
    mode: "v1", client: {},
    steps: [
      ev("session.created", { info: { id: S, title: "Work" } }), ev("session.status", { sessionID: S, status: { type: "busy" } }),
      ask, { waitFile: sb.path(`sessions/${S}.hold`) }, { killBridge: true }, { touch: killed }, { sleep: 300 },
      ev("session.idle", { sessionID: S }), { sleep: 500 },
    ],
  });
  await sb.waitFor(() => sb.file(killed).exists, { what: "the bridge to be killed" });
  const { r, calls } = await run;

  expect(r.exitCode).toBe(0);
  expect(calls.filter((c) => c.call === "post")).toEqual([]); // OpenCode's own prompt stays the only way
  const kill = calls.find((c) => c.call === "killBridge");
  expect(kill?.pids.length).toBe(1);
  const ops = sb.relay.events().filter((e) => e.sessionId === S).map((e) => e.op);
  expect(ops[0]).toBe("start");
  expect(ops).toContain("done"); // the event after the death reached the relay through a new bridge
  expect(ops.at(-1)).toBe("end");
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1);
});

spec("BS-AG-708", "protocol mismatch, both ways: a bridge refuses a hello it does not speak (error, trace, exit); a plugin facing a bridge of another protocol stays inert until restart, and OpenCode is untouched", { ...ENTRY, timeoutMs: 60_000 }, async (sb) => {
  // The bridge's side: a newer plugin (proto 99), and one that names none.
  for (const proto of [99, undefined]) {
    const proc = sb.start("opencode-bridge", { keepStdinOpen: true, timeoutMs: 15_000 });
    proc.stdin!.write(`${JSON.stringify({ ...hello(), proto })}\n`);
    proc.stdin!.write(`${JSON.stringify({ type: "send", id: 2, frame: frame("ses_708", "start", "working") })}\n`);
    const r = await proc.done; // it leaves on its own: stdin was never closed
    expect([proto, r.exitCode, r.timedOut]).toEqual([proto, 0, false]);
    expect(r.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l))).toEqual([{ id: 1, error: "proto", supported: [1] }]);
  }
  expect(sb.trace("oc-proto", "permission-trace.log").map((t) => [t.plugin, t.supported, t.agent])).toEqual([[99, [1], "opencode"], [0, [1], "opencode"]]);
  expect(sb.relay.requests).toEqual([]);

  // The plugin's side: a stand-in bridge that answers in protocol 2, or refuses with `proto`. The plugin
  // gives up for good: no frames, no hooks, one trace line sent where the bridge did not trace itself.
  const log = join(sb.root, "tmp", "standin.log");
  const script = sb.write(join(sb.root, "tmp", "standin.mjs"), `
    import { appendFileSync } from "node:fs";
    let buf = "";
    process.stdin.on("data", (d) => {
      buf += d;
      for (let nl = buf.indexOf("\\n"); nl >= 0; nl = buf.indexOf("\\n")) {
        const m = JSON.parse(buf.slice(0, nl)); buf = buf.slice(nl + 1);
        appendFileSync(${JSON.stringify(log)}, JSON.stringify(m) + "\\n");
        if (m.type === "hello") process.stdout.write(JSON.stringify(process.env.STANDIN === "refuse"
          ? { id: m.id, error: "proto", supported: [2] } : { id: m.id, proto: 2, paired: true, version: "9.9.9" }) + "\\n");
      }
    });
    process.stdin.on("end", () => { appendFileSync(${JSON.stringify(log)}, "closed\\n"); process.exit(0); });
  `);
  const standin = sb.write(join(sb.root, "tmp", "standin"), `#!/bin/sh\nexec "${join(sb.binDir, "bun")}" "${script}"\n`, { mode: 0o755 });
  const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
  for (const mode of ["answer", "refuse"]) {
    sb.write(log, "");
    const { calls } = await sb.opencode({
      mode: "v1", client: {},
      steps: [ev("session.created", { info: { id: "ses_708b", title: "W" } }), ev("session.status", { sessionID: "ses_708b", status: { type: "busy" } }), { sleep: 300 }],
    }, { env: { NOMO_TEST_OPENCODE_BRIDGE: standin, STANDIN: mode } });
    expect([mode, calls.find((c) => c.call === "init")]).toEqual([mode, { call: "init", hookKeys: [] }]);
    const seen = sb.file(log).text.split("\n").filter(Boolean).map((l) => (l === "closed" ? l : JSON.parse(l).type ?? l));
    expect([mode, seen]).toEqual([mode, mode === "answer" ? ["hello", "trace", "closed"] : ["hello", "closed"]]);
  }
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-709", "a signal ends the bridge promptly whatever ran before: a running hold's card is withdrawn within the 3 s cap and no decision line is written", { ...ENTRY, env: FAST, timeoutMs: 60_000 }, async (sb) => {
  const S = "ses_709";
  const input = JSON.stringify({ session_id: S, hook_event_name: "PermissionRequest", tool_name: "shell", tool_input: { command: "ls" } });
  const signalled = async (proc: Proc) => {
    const t0 = Date.now();
    proc.kill("SIGTERM");
    const r = await proc.done;
    return { r, ms: Date.now() - t0, lines: r.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l)) };
  };

  // A hold open: withdrawn, no line for it, exit 0 at once.
  const open = sb.start("opencode-bridge", { keepStdinOpen: true, timeoutMs: 20_000 });
  open.stdin!.write(`${JSON.stringify(hello())}\n${JSON.stringify({ type: "hold", id: 2, requestId: UUID_A, input })}\n`);
  await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.waitFor(() => sb.file(`sessions/${S}.hold`).exists, { what: "the hold marker" });
  const a = await signalled(open);
  expect([a.r.exitCode, a.r.timedOut, a.r.stderr]).toEqual([0, false, ""]);
  expect(a.ms).toBeLessThan(3_500);
  expect(a.lines.map((l) => l.id)).toEqual([1]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json.requestId)).toContain(UUID_A);
  expect(sb.trace("signal", "permission-trace.log").length).toBeGreaterThan(0);

  // A hold that already ran (and was answered): the bridge still ends on SIGTERM, promptly.
  const after = sb.start("opencode-bridge", { keepStdinOpen: true, timeoutMs: 20_000 });
  after.stdin!.write(`${JSON.stringify(hello())}\n${JSON.stringify({ type: "hold", id: 2, requestId: UUID_B, input })}\n`);
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
  await sb.waitFor(() => !sb.file(`sessions/${S}.hold`).exists || null, { what: "the answered hold to end" });
  await Bun.sleep(300);
  const b = await signalled(after);
  expect([b.r.exitCode, b.r.timedOut]).toEqual([0, false]);
  expect(b.ms).toBeLessThan(2_000);

  // A worker that never answers the withdrawal: the cap still holds.
  sb.relay.on("POST /v1/cc/decision/resolve", { hang: true });
  const hung = sb.start("opencode-bridge", { keepStdinOpen: true, timeoutMs: 20_000 });
  hung.stdin!.write(`${JSON.stringify(hello())}\n${JSON.stringify({ type: "hold", id: 2, requestId: "16fd2706-8baf-433b-82eb-8c7fada847da", input })}\n`);
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 3 });
  await sb.waitFor(() => sb.file(`sessions/${S}.hold`).exists, { what: "the third hold marker" });
  const c = await signalled(hung);
  expect([c.r.exitCode, c.r.timedOut]).toEqual([0, false]);
  expect(c.ms).toBeLessThan(4_500);
  expect(c.lines.map((l) => l.id)).toEqual([1]);
});

const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });
const opened = (sid: string, dir: string, i = 0) => [
  { ...v2ev("session.created", { sessionID: sid, title: "T" }, dir), i },
  { ...v2ev("session.execution.started", { sessionID: sid }), i },
];
const idled = (sid: string, dir: string, i = 0) => [...opened(sid, dir, i), { ...v2ev("session.execution.succeeded", { sessionID: sid }), i }];
const inbox = (sid: string) => `sessions/${sid}.abcd1234.agy-inbox`;
const MESSAGE = { mid: "abcd1234", text: "also run lint", ts: 1 };

spec("BS-AG-720", "after its bridge dies, a phone reply and interrupt for an IDLE session are still delivered: the plugin restarts the bridge on its own, and a new bridge knows the server's sessions from their records", { timeoutMs: 60_000 }, async (sb) => {
  const D = join(sb.root, "work", "api");
  // `quiet`: nothing happens in OpenCode after the death. `other`: only another session's events do.
  for (const variant of ["quiet", "other"]) {
    const S = `ses_720${variant}`;
    const gate = join(sb.root, "tmp", `${variant}.killed`);
    const run = sb.opencode({
      mode: "v2",
      steps: [
        ...idled(S, D), { sleep: 300 }, { killBridge: true },
        ...(variant === "other" ? [...opened(`ses_720b${variant}`, D), { sleep: 300 }] : []),
        { touch: gate }, { waitCall: "interrupt" }, { waitCall: "prompt" }, { sleep: 300 },
      ],
    });
    await sb.waitFor(() => sb.file(gate).exists, { what: "the bridge to be killed" });
    sb.write(inbox(S), MESSAGE);
    sb.write(`sessions/${S}.oc-interrupt`, { at: Date.now() });
    const { r, calls } = await run;
    expect([variant, r.exitCode]).toEqual([variant, 0]);
    expect([variant, calls.find((c) => c.call === "killBridge")?.pids.length]).toEqual([variant, 1]);
    expect([variant, calls.filter((c) => c.call === "interrupt").map((c) => c.input)]).toEqual([variant, [{ sessionID: S }]]);
    expect([variant, calls.filter((c) => c.call === "prompt").map((c) => c.input)])
      .toEqual([variant, [{ sessionID: S, text: "also run lint", delivery: "steer", id: "msg_nomo_abcd1234" }]]);
    expect([variant, sb.file(`sessions/${S}.abcd1234.agy-reply`).text]).toEqual([variant, "d"]);
    expect([variant, sb.ls("sessions").filter((n) => n.startsWith(`${S}.`) && /inbox|interrupt|take/.test(n))]).toEqual([variant, []]);
  }
});

spec("BS-AG-721", "on a server hosting two folders, a phone reply and interrupt for a session no live instance owns stay on disk, untouched (its instance is gone; or its record is still the server's but nobody claims it), while the other folder's are delivered", { timeoutMs: 60_000 }, async (sb) => {
  const DA = join(sb.root, "work", "a");
  const DB = join(sb.root, "work", "b");
  mkdirSync(DA, { recursive: true });
  mkdirSync(DB, { recursive: true });
  const A = "ses_721a";
  const B = "ses_721b";
  // A session whose record is still this server's (its instance went away before its end frame), which no
  // live instance knows: announced every tick, claimed by nobody.
  const GONE = "ses_721gone";
  const gate = join(sb.root, "tmp", "a-disposed");
  const run = sb.opencode({
    mode: "v2", instances: [DA, DB],
    steps: [
      ...opened(A, DA, 0), ...opened(B, DB, 1), { sleep: 300 }, { dispose: 0 }, { touch: gate },
      { waitCall: "interrupt" }, { waitCall: "prompt" },
      { sleep: 2500 }, // the full negative window: two more watch ticks for A's files
    ],
  });
  await sb.waitFor(() => sb.file(gate).exists, { what: "instance A to be disposed" });
  const server = sb.file(`sessions/${B}.json`).json<{ pid: number }>().pid;
  sb.write(`sessions/${GONE}.json`, { pid: server, agent: "opencode", op: "update", lastEvent: "working" });
  const flag = JSON.stringify({ at: Date.now() });
  for (const sid of [A, B, GONE]) {
    sb.write(inbox(sid), MESSAGE);
    sb.write(`sessions/${sid}.oc-interrupt`, flag);
  }
  const { r, calls } = await run;
  expect(r.exitCode).toBe(0);
  expect(calls.filter((c) => c.call === "interrupt").map((c) => c.input)).toEqual([{ sessionID: B }]);
  expect(calls.filter((c) => c.call === "prompt").map((c) => c.input.sessionID)).toEqual([B]);
  expect(sb.file(`sessions/${B}.abcd1234.agy-reply`).text).toBe("d");
  // A's and GONE's commands were never taken: nothing consumed, nothing claimed, no receipt.
  for (const sid of [A, GONE]) {
    expect([sid, sb.file(`sessions/${sid}.oc-interrupt`).text]).toEqual([sid, flag]);
    expect([sid, sb.file(inbox(sid)).json<typeof MESSAGE>()]).toEqual([sid, MESSAGE]);
    expect(sb.ls("sessions").filter((n) => n.startsWith(`${sid}.`) && n !== `${sid}.json`).sort()).toEqual([`${sid}.abcd1234.agy-inbox`, `${sid}.oc-interrupt`]);
  }
});

spec("BS-AG-722", "the plugin measures a request line in BYTES: a permission whose command is under the line cap in UTF-16 units but over it in UTF-8 is never written to the bridge, and fails open at once (the row asks for the Mac)", { timeoutMs: 60_000 }, async (sb) => {
  const S = "ses_722";
  const log = join(sb.root, "tmp", "standin.log");
  // A stand-in bridge: paired, every send delivered, a hold never answered (as a bridge that dropped the line).
  const script = sb.write(join(sb.root, "tmp", "standin.mjs"), `
    import { appendFileSync } from "node:fs";
    let buf = "";
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (d) => {
      buf += d;
      for (let nl = buf.indexOf("\\n"); nl >= 0; nl = buf.indexOf("\\n")) {
        const line = buf.slice(0, nl); buf = buf.slice(nl + 1);
        const m = JSON.parse(line);
        appendFileSync(${JSON.stringify(log)}, JSON.stringify({ type: m.type, bytes: Buffer.byteLength(line), status: m.frame?.status, command: m.input ? JSON.parse(m.input).tool_input.command.length : undefined }) + "\\n");
        if (m.type === "hello") process.stdout.write(JSON.stringify({ id: m.id, proto: 1, paired: true, version: "9.9.9" }) + "\\n");
        if (m.type === "send") process.stdout.write(JSON.stringify({ id: m.id, delivered: true, sealed: true }) + "\\n");
      }
    });
    process.stdin.on("end", () => process.exit(0));
  `);
  const standin = sb.write(join(sb.root, "tmp", "standin"), `#!/bin/sh\nexec "${join(sb.binDir, "bun")}" "${script}"\n`, { mode: 0o755 });
  const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
  const ask = (id: string, command: string) => ev("permission.asked", { id, sessionID: S, permission: "bash", patterns: ["x"], metadata: { command }, always: [] });
  const ASCII = "a".repeat(600_000); // fits in bytes: written (the control)
  const CJK = "漢".repeat(350_000); // 350,000 UTF-16 units, 1,050,000 bytes
  const { r } = await sb.opencode({
    mode: "v1", client: {},
    steps: [
      ev("session.created", { info: { id: S, title: "W" } }), ev("session.status", { sessionID: S, status: { type: "busy" } }), { sleep: 300 },
      ask("per_cjk", CJK), { sleep: 1500 }, ask("per_ascii", ASCII), { sleep: 500 },
    ],
  }, { env: { NOMO_TEST_OPENCODE_BRIDGE: standin } });
  expect(r.exitCode).toBe(0);
  const seen = sb.file(log).text.split("\n").filter(Boolean).map((l) => JSON.parse(l));
  expect(seen.filter((m) => m.type === "hold").map((m) => m.command)).toEqual([600_000]);
  for (const m of seen) expect(m.bytes).toBeLessThanOrEqual(1024 * 1024);
  // The CJK hold failed open at once: the row went needsAttention ("answer at your Mac"), before the next ask.
  const order = seen.map((m) => (m.type === "send" ? m.status : m.type)).filter((t) => t !== "trace");
  expect(order.indexOf("needsAttention")).toBeGreaterThan(0);
  expect(order.indexOf("needsAttention")).toBeLessThan(order.indexOf("hold"));
});

spec("BS-AG-723", "an over-long request line that carries an id is answered bad-request (it never hangs its caller); one without an id is dropped; the bridge keeps serving", ENTRY, async (sb) => {
  const S = "ses_723";
  const huge = "漢".repeat(350_000);
  const b = bridge(sb);
  b.say(hello());
  b.say({ type: "hold", id: 2, requestId: UUID_A, input: JSON.stringify({ session_id: S, hook_event_name: "PermissionRequest", tool_name: "shell", tool_input: { command: huge } }) });
  b.say({ type: "trace", event: { note: huge } });
  b.proc.stdin!.write(`${"x".repeat(1024 * 1024 + 10)}\n`);
  b.say({ type: "receipt", id: 3, sessionId: S, mid: "abcd1234", state: "d" });
  expect(await b.lines()).toEqual([
    { id: 1, proto: 1, paired: true, machine: "Test Mac", version: PLUGIN_VERSION },
    { id: 2, error: "bad-request" },
    { id: 3, ok: true },
  ]);
  expect(sb.relay.requests).toEqual([]);
});
