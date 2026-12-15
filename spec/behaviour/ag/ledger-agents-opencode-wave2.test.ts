// AG (ledger wave 2, NOM-226): OpenCode branches the unit tests pinned alone — the 2.x idle guard's cheap test
// and the plugin's phone holds, the core work that moved behind `nomo opencode-bridge` in M10 (plan 3.9). The built
// plugin is driven by `sb.opencode` (harness/opencode-driver.mjs); NOMO_TIME_SCALE shortens the 15 s guard interval
// and NOMO_TEST_WATCHDOG_CHECK_LOG counts full helper checks (test seams, src/core/test-seams.ts and
// engine/src/base/seams.rs). A helper the bridge starts is observed for real (it claims watchdog.pid).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, spec, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const opened = (sessionID: string) => [ev("session.created", { info: { id: sessionID, title: "Work" } }), ev("session.status", { sessionID, status: { type: "busy" } })];
const asked = (id: string, sessionID: string, extra: Record<string, unknown> = {}) =>
  ev("permission.asked", { id, sessionID, permission: "bash", patterns: ["ls -la"], metadata: { command: "ls -la" }, always: [], ...extra });
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const read = (p: string) => (existsSync(p) ? readFileSync(p, "utf8") : "");
/** Every event the relay got for `sid` after request #n, as "op prio status". */
const eventsAfter = async (sb: Sandbox, sid: string, n: number) => Promise.all(sb.relay.find("POST /v1/cc/event")
  .filter((q) => q.n > n && q.json.sessionId === sid)
  .map(async (q) => `${q.json.op} ${q.json.prio} ${q.json.blob ? (await sb.phone.open(q.json.blob)).status : "-"}`));

spec("BS-AG-368", "the 2.x idle guard pays for the full helper check on a live OLDER helper, a missing pidfile, a pid-only pidfile and a junk pidfile (and evicts only the older helper); a live same-version holder costs nothing", async (sb) => {
  const ccFor = (name: string, pidfile?: string) => {
    const dir = join(sb.root, name);
    sb.write(join(dir, "config.json"), sb.pairing);
    mkdirSync(join(dir, "sessions"), { recursive: true });
    if (pidfile !== undefined) sb.write(join(dir, "watchdog.pid"), pidfile);
    return dir;
  };
  const older = sb.liveProcess("bun /x/cc-watchdog.mjs"); // a real helper of an older plugin
  const stranger = sb.livePid(); // alive, not a helper
  const falls = {
    older: ccFor("cc-older", `${older.pid} 2.5.3`),
    missing: ccFor("cc-missing"),
    pidOnly: ccFor("cc-pid-only", `${stranger}`),
    junk: ccFor("cc-junk", "junk"),
  };
  const same = ccFor("cc-same", `${stranger} ${PLUGIN_VERSION}`);
  const scale = 0.1; // guard 15 s → 1.5 s
  const env = (dir: string) => ({
    NOMO_CC_DIR: dir, NOMO_SKIP_WATCHDOG: undefined, NOMO_TIME_SCALE: String(scale),
    NOMO_TEST_WATCHDOG_CHECK_LOG: join(dir, "checks.log"), NOMO_NO_SERVICES: "lan,bridge,activity,presence",
  });
  // No events: the only thing that can run a check is the idle guard's tick. A paid check's spawn is
  // detached and its tick can come late on a loaded machine, so each fall-back run stays up until the helper
  // it started has claimed that state dir (it writes this version into the pidfile); the same-version run
  // keeps its fixed window (nothing may happen there).
  await Promise.all([
    ...Object.values(falls).map((dir) =>
      sb.opencode({ mode: "v2", steps: [{ waitText: [join(dir, "watchdog.pid"), ` ${PLUGIN_VERSION}`] }] }, { env: env(dir) })),
    sb.opencode({ mode: "v2", steps: [{ sleep: 22_000 * scale }] }, { env: env(same) }),
  ]);

  for (const [name, dir] of Object.entries(falls)) {
    expect([name, read(join(dir, "checks.log"))]).toEqual([name, expect.stringMatching(/^(check\n)+$/)]);
    // A helper of THIS version, started by the bridge, now holds that state dir.
    const claimed = await sb.waitFor(() => {
      const [p, version] = read(join(dir, "watchdog.pid")).trim().split(/\s+/);
      const pid = Number.parseInt(p ?? "", 10);
      return sb.helperProcesses().some((h) => h.pid === pid) ? version : null;
    }, { what: `${name}: a helper to claim the pidfile` });
    expect([name, claimed]).toEqual([name, PLUGIN_VERSION]);
  }
  expect(read(join(same, "checks.log"))).toBe("");
  expect(read(join(same, "watchdog.pid"))).toBe(`${stranger} ${PLUGIN_VERSION}`);
  await sb.waitFor(() => !alive(older.pid), { what: "the older helper to be evicted" });
  expect(alive(stranger)).toBe(true); // a pid-only pidfile naming a non-helper is never signalled
});

spec("BS-AG-369", "a hold the relay GRANTED that then ends superseded sends OpenCode nothing and paints no plain needsAttention row (unlike a never-granted hold, BS-AG-304); once the prompt is answered at the computer it repaints working", { env: FAST }, async (sb) => {
  const S = "ses_369";
  const go = join(sb.root, "tmp", "go");
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "superseded" } });
  const run = sb.opencode({
    mode: "v1", client: {},
    steps: [...opened(S), asked("per_1", S), { waitFile: go }, ev("permission.replied", { sessionID: S, requestID: "per_1", reply: "once" }), { sleep: 400 }],
  });
  const decision = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.waitFor(() => sb.trace("exit", "permission-trace.log").some((t) => t.reason === "superseded"), { what: "the hold to exit superseded" });
  await sb.waitFor(() => !sb.file(`sessions/${S}.hold`).exists, { what: "the hold marker to be retired" });
  await Bun.sleep(400); // the plugin's exit repaint runs on its send chain; a margin before looking
  // The session's start frame and the hold race. The plugin sends the start on its send chain and posts the
  // hold beside it (a hold never waits on that chain, by design), so on a slow runner the start reaches the
  // relay AFTER the decision. The order doesn't matter to the worker: start and update take one path, and an
  // older start that arrives late drops as stale. So the start is waited for and set aside here.
  const starts = () => sb.relay.events().filter((e) => e.sessionId === S && e.op === "start");
  await sb.waitFor(() => starts().length > 0, { what: "the session's start frame" });
  expect(starts()).toHaveLength(1);
  // granted → the exit repaint is working-only: with the prompt still pending it paints nothing at all
  expect((await eventsAfter(sb, S, decision.n)).filter((e) => !e.startsWith("start "))).toEqual([]);
  const mark = sb.relay.find("POST /v1/cc/event").at(-1)?.n ?? decision.n;
  sb.write(go, "");
  const { r, calls } = await run;

  expect(r.exitCode).toBe(0);
  expect(calls.filter((c) => c.call === "post")).toEqual([]);
  expect(sb.trace("superseded", "permission-trace.log")).toHaveLength(1);
  expect(await eventsAfter(sb, S, mark)).toEqual(["update 0 working", "end 0 done"]);
});

spec("BS-AG-370", "a card retire whose resolve hits an offline worker never breaks the plugin: the row still goes back to working and the next prompt is held and answered", { env: FAST }, async (sb) => {
  const S = "ses_370";
  sb.relay.on("POST /v1/cc/decision/resolve", { drop: true }); // the worker is unreachable for the resolve
  const go = join(sb.root, "tmp", "go");
  const replied = { waitText: [sb.path("permission-trace.log"), '"event":"oc-replied"'] };
  const run = sb.opencode({
    mode: "v1", client: {},
    steps: [
      ...opened(S), asked("per_1", S), { waitFile: go },
      ev("permission.replied", { sessionID: S, requestID: "per_1", reply: "once" }), { sleep: 300 },
      asked("per_2", S), { waitCall: "post" }, replied,
    ],
  });
  const first = (await sb.relay.waitFor("POST /v1/cc/decision")).json.requestId;
  sb.write(go, "");
  await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
  const { r, calls } = await run;

  expect(r.exitCode).toBe(0);
  const resolves = sb.relay.find("POST /v1/cc/decision/resolve");
  expect(resolves.map((q) => [q.json.requestId, q.dropped])).toEqual([[first, true]]);
  const working = sb.relay.find("POST /v1/cc/event").filter((q) => q.n > resolves[0]!.n && q.json.sessionId === S && q.json.op === "update");
  expect(working.length).toBeGreaterThan(0);
  expect((await sb.phone.open(working[0]!.json.blob)).status).toBe("working");
  expect(calls.filter((c) => c.call === "post")).toEqual([{ call: "post", url: "/permission/per_2/reply", body: { reply: "once" } }]);
});

spec("BS-AG-371", "a mapped permission's card detail comes from its tool input: bash seals permissionDetail = metadata.command (\"echo hello\"), never the patterns", { env: FAST }, async (sb) => {
  const S = "ses_371";
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "toggle-off" } });
  await sb.opencode({
    mode: "v1", client: {},
    steps: [
      ...opened(S),
      ev("permission.asked", { id: "per_1", sessionID: S, permission: "bash", patterns: ["echo hello"], metadata: { command: "echo hello" }, always: ["echo *"] }),
      ev("permission.asked", { id: "per_2", sessionID: S, permission: "bash", patterns: ["git *"], metadata: { command: "git status --short" }, always: [] }),
      ev("permission.asked", { id: "per_3", sessionID: S, permission: "bash", patterns: ["make", "test"], metadata: {}, always: [] }),
      { sleep: 600 },
    ],
  });
  const first = [...new Map(sb.relay.find("POST /v1/cc/decision").map((q) => [q.json.requestId, q.json.blob])).values()]; // one card per hold (re-asks repeat it)
  const cards = await Promise.all(first.map((blob) => sb.phone.open(blob)));
  expect(cards.map((c) => [c.permissionToolName, c.permissionDetail]).sort()).toEqual([
    ["shell", "echo hello"], ["shell", "git status --short"], ["shell", "make test"],
  ].sort());
});

spec("BS-AG-372", "an OpenCode `question` card summarises the FIRST question, carries every question's options in permissionQuestions, and has no permissionDetail", { env: FAST }, async (sb) => {
  const S = "ses_372";
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "toggle-off" } });
  await sb.opencode({
    mode: "v1", client: {},
    steps: [
      ...opened(S),
      ev("question.asked", {
        id: "que_1", sessionID: S,
        questions: [
          { question: "Pick a color", header: "Color", options: [{ label: "Red", description: "" }, { label: "Blue", description: "" }], multiple: false },
          { question: "Pick a size", header: "Size", options: [{ label: "S" }, { label: "L" }] },
        ],
      }),
      { sleep: 600 },
    ],
  });
  const card = await sb.phone.open(sb.relay.find("POST /v1/cc/decision")[0]!.json.blob);
  expect(card.permissionToolName).toBe("question");
  expect(card.permissionSummary).toBe("Pick a color");
  expect(card.permissionQuestions).toEqual([
    expect.objectContaining({ q: "Pick a color", o: ["Red", "Blue"] }),
    expect.objectContaining({ q: "Pick a size", o: ["S", "L"] }),
  ]);
  expect(card).not.toHaveProperty("permissionDetail");
});
