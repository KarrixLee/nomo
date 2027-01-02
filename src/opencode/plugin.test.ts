// The resident plugin's WIRING — the send chain, the hold registry, the repaint edges and the bridge
// events — which the pure reducer/approval suites cannot see. Each case replays a scripted OpenCode event
// stream through the real plugin in a child process (see src/test/opencode-plugin-driver.ts) against a
// FAKE bridge (src/test/opencode-fake-bridge.ts), and asserts on the order the bridge saw things in. What
// the real bridge does with them (seal, record, relay) is the behaviour suite's business (spec/, BS-AG-7xx).

import { describe, expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createProcessHygiene, isolatedTestEnv } from "../test/process-hygiene";
import { installedIsCurrent, seamBridge } from "./bridge";

const { spawnTestProcess } = createProcessHygiene();
const driver = join(import.meta.dir, "../test/opencode-plugin-driver.ts");

async function replay(scenario: {
  hold: boolean; gateFirstEvent?: boolean; steps: unknown[]; v2?: boolean; answer?: string; answerMessage?: string;
  sessions?: Record<string, unknown>; waiting?: Record<string, unknown>;
  form?: "ok" | "settled"; answers?: Record<string, string>; typed?: Record<string, string>; holdDelayMs?: number;
}): Promise<string[]> {
  const home = await mkdtemp(join(tmpdir(), "oc-plugin-"));
  try {
    const proc = spawnTestProcess({
      cmd: ["bun", driver, JSON.stringify(scenario)], env: isolatedTestEnv(home), stdout: "pipe", stderr: "ignore",
    });
    const out = await new Response(proc.stdout).text();
    await proc.exited;
    return JSON.parse(out.trim().split("\n").pop() ?? "[]") as string[];
  } finally {
    await rm(home, { recursive: true, force: true });
  }
}

const sends = (log: string[]): string[] => log.filter((entry) => entry.startsWith("send "));
const timeouts = (log: string[]): string[] => log.filter((entry) => entry.startsWith("TIMEOUT"));

const S = "ses_root";
const created = { ev: { type: "session.created", properties: { info: { id: S, time: { created: 1_700_000_000_000 } } } } };
const busy = { ev: { type: "session.status", properties: { sessionID: S, status: { type: "busy" } } } };
const todos = { ev: { type: "todo.updated", properties: { sessionID: S, todos: [{ content: "step one", status: "in_progress" }] } } };
const asked = (id: string) => ({
  ev: { type: "permission.asked", properties: { id, sessionID: S, permission: "bash", patterns: ["ls -la"], metadata: {} } },
});
const replied = (id: string) => ({
  ev: { type: "permission.replied", properties: { sessionID: S, requestID: id, reply: "once" } },
});
const waitFor = (prefix: string, count = 1) => ({ waitFor: prefix, count });

describe("a queued working frame never lands on a newer prompt's card", () => {
  // The send chain is backed up behind one slow send. per_1 is answered at the Mac (→ "repaint working")
  // and per_2 is asked and HELD before the chain drains. A frame decided when it was ENQUEUED would be
  // that stale working, sent after per_2's card went up — and a prio:0 frame takes the card down.
  test("repaint decides its frame when it is SENT, not when it is queued", async () => {
    const log = await replay({
      hold: true, gateFirstEvent: true,
      steps: [
        created, busy, waitFor("send start"),
        asked("per_1"), waitFor("hold ", 1),
        replied("per_1"),
        asked("per_2"), waitFor("hold ", 2),
        { release: true },
      ],
    });
    expect(timeouts(log)).toEqual([]);
    expect(log[0]).toBe("send start working");
    expect(log[1]).toStartWith("hold shell");
    expect(log.filter((entry) => entry.startsWith("hold "))).toHaveLength(2);
    expect(log).toContain("resolve"); // per_1's card is retired when it is answered at the Mac
    expect(log).not.toContain("send update working");
  }, 30000);

  // The same hazard for a frame the REDUCER planned (a todo tick) while no prompt was up yet.
  test("a reducer-planned working update is dropped at send time when a prompt is held on its row", async () => {
    const log = await replay({
      hold: true, gateFirstEvent: true,
      steps: [created, busy, waitFor("send start"), todos, asked("per_1"), waitFor("hold "), { release: true }],
    });
    expect(timeouts(log)).toEqual([]);
    expect(log[0]).toBe("send start working");
    expect(log[1]).toStartWith("hold shell");
    expect(log).not.toContain("send update working");
  }, 30000);

  // CONTROL for both: with nothing held, the very same queued frames are sent.
  test("with no prompt held the queued working update goes out as before", async () => {
    const log = await replay({
      hold: true, gateFirstEvent: true,
      steps: [created, busy, waitFor("send start"), todos, { release: true }, waitFor("send update")],
    });
    expect(sends(log).slice(0, 2)).toEqual(["send start working", "send update working"]);
  }, 30000);
});

describe("a hold the worker never granted", () => {
  // No card, no marker, so no settle ever writes the row — and the registry mutes every busy while the
  // prompt is pending. Unless the plugin paints it, the row reads working while OpenCode waits on a human.
  test("falls back to the plain needsAttention row", async () => {
    const log = await replay({
      hold: false,
      steps: [created, busy, waitFor("send start"), asked("per_1"), waitFor("send update needsAttention")],
    });
    expect(timeouts(log)).toEqual([]);
    expect(log.indexOf("send update needsAttention")).toBeGreaterThan(log.findIndex((entry) => entry.startsWith("hold ")));
  }, 30000);
});

describe("an answered 1.x hold", () => {
  test("the phone's Allow becomes the client reply `once`, traced through the bridge", async () => {
    const log = await replay({ hold: true, answer: "allow", steps: [created, busy, waitFor("send start"), asked("per_1"), waitFor("trace")] });
    expect(timeouts(log)).toEqual([]);
    expect(log).toContain("post /permission/per_1/reply");
    expect(log.find((entry) => entry.startsWith("trace"))).toContain('"event":"oc-replied"');
  }, 30000);
});

// OpenCode 2.x: the same plugin through its `setup` entry — a scripted `ctx.event.subscribe` stream in
// the live-captured 2.4.1 shapes (execution.* and permission.replied carry no location), replies through
// `ctx.permission.reply`.
describe("OpenCode 2.x through setup()", () => {
  const D = "/tmp/oc-driver";
  const v2 = (type: string, data: Record<string, unknown>, located = true) =>
    ({ ev: { id: "evt_x", created: 1_795_478_135_943, type, ...(located ? { location: { directory: D } } : {}), data } });
  const created2 = v2("session.created", { sessionID: S, agent: "build", model: { id: "m", providerID: "p" } });
  const started2 = v2("session.execution.started", { sessionID: S }, false);
  const succeeded2 = v2("session.execution.succeeded", { sessionID: S }, false);
  const asked2 = v2("permission.asked", {
    id: "per_2", sessionID: S, action: "shell", resources: ["ls -la"], save: ["ls *"],
    source: { type: "tool", messageID: "msg_1", id: "call_1" },
  });

  test("a turn opens and closes the row; a foreign directory's events are dropped", async () => {
    const log = await replay({
      v2: true, hold: true,
      steps: [
        { ev: { id: "evt_y", created: 1, type: "session.created", location: { directory: "/elsewhere" }, data: { sessionID: "ses_far" } } },
        { ev: { id: "evt_z", created: 1, type: "session.execution.started", data: { sessionID: "ses_far" } } },
        created2, started2, waitFor("send start"), succeeded2, waitFor("send done"),
      ],
    });
    expect(timeouts(log)).toEqual([]);
    expect(sends(log).slice(0, 2)).toEqual(["send start working", "send done done"]);
  }, 30000);

  test("frames carry `controls`; the hold asks for controls + the PROJECT grant while the grant stays \"\"", async () => {
    const log = await replay({
      v2: true, hold: true, answer: "allow_always",
      steps: [created2, started2, waitFor("send start"), asked2, waitFor("reply")],
    });
    expect(timeouts(log)).toEqual([]);
    expect(log).toContain('keys start {"controls":["reply","interrupt","denyNote"]}');
    expect(log).toContain('hold shell grant=""');
    expect(log).toContain('holdextra {"permissionProjectGrant":"cmd:ls","controls":["reply","interrupt","denyNote"]}');
    // Always allow from a 2.5.3 app is a real `always` now: OpenCode saves `ls *` for the project.
    expect(log).toContain(`reply ${S} per_2 always`);
  }, 30000);

  test("Deny with note reaches ctx.permission.reply as `message`", async () => {
    const log = await replay({
      v2: true, hold: true, answer: "deny", answerMessage: "use bun test instead",
      steps: [created2, started2, waitFor("send start"), asked2, waitFor("reply")],
    });
    expect(log).toContain(`reply ${S} per_2 reject use bun test instead`);
  }, 30000);

  test("a failed turn ends with outcome:failed on its done frame", async () => {
    const failedAt = Date.now();
    const failed2 = v2("session.execution.failed", { sessionID: S, error: { type: "provider.quota", message: "bad key", retryAfterMs: 3_600_000 } }, false);
    const log = await replay({
      v2: true, hold: true,
      steps: [
        created2, started2, waitFor("send start"),
        { ev: { ...failed2.ev, created: failedAt } },
        waitFor("send done"),
      ],
    });
    expect(log).toContain('keys done {"controls":["reply","interrupt","denyNote"],"outcome":"failed","outcomeReason":"bad key","stopCode":"limit","resetAt":' + `${Math.ceil((failedAt + 3_600_000) / 1000)}}`);
  }, 30000);

  test("a phone reply the bridge hands over is prompted into the session (steer, idempotent id), receipted, and repainted", async () => {
    const log = await replay({
      v2: true, hold: true,
      waiting: { [S]: { interrupt: false, replies: [{ mid: "abcd1234", text: "also run lint" }] } },
      steps: [
        created2, started2, waitFor("send start"),
        { emit: { type: "pending", sessionId: S } },
        waitFor("prompt"), waitFor("receipt"), waitFor("send update"),
      ],
    });
    expect(timeouts(log)).toEqual([]);
    expect(log.indexOf(`take ${S}`)).toBeLessThan(log.indexOf(`prompt ${S} also run lint steer msg_nomo_abcd1234`));
    expect(log).toContain(`prompt ${S} also run lint steer msg_nomo_abcd1234`);
    expect(log).toContain(`receipt ${S} abcd1234 d`);
    expect(log.indexOf("send update working")).toBeGreaterThan(log.indexOf(`receipt ${S} abcd1234 d`));
  }, 30000);

  test("an interrupt the bridge hands over calls ctx.session.interrupt, once", async () => {
    const log = await replay({
      v2: true, hold: true,
      waiting: { [S]: { interrupt: true, replies: [] } },
      steps: [
        created2, started2, waitFor("send start"),
        { emit: { type: "pending", sessionId: S } }, { emit: { type: "pending", sessionId: S } }, waitFor("interrupt"), { sleep: 300 },
      ],
    });
    expect(log.filter((entry) => entry.startsWith("interrupt"))).toEqual([`interrupt ${S}`]);
    expect(log.find((entry) => entry.startsWith("trace"))).toContain('"result":"interrupted"');
  }, 30000);

  test("another folder's session is never prompted or interrupted from here", async () => {
    const log = await replay({
      v2: true, hold: true,
      sessions: { ses_far: { id: "ses_far", location: { directory: "/elsewhere" }, time: { created: 1 } } },
      steps: [
        created2, started2, waitFor("send start"),
        { emit: { type: "pending", sessionId: "ses_far" } },
        { sleep: 500 },
      ],
    });
    // Never even claimed: the bridge keeps its files on disk for the instance that owns it.
    expect(log.some((entry) => /^(take|interrupt|prompt|receipt)/.test(entry))).toBe(false);
  }, 30000);

  test("a phone Allow answers through ctx.permission.reply on a shell card with no Always allow", async () => {
    const log = await replay({
      v2: true, hold: true, answer: "allow",
      steps: [created2, started2, waitFor("send start"), asked2, waitFor("reply")],
    });
    expect(timeouts(log)).toEqual([]);
    expect(log).toContain('hold shell grant=""');
    expect(log).toContain(`reply ${S} per_2 once`);
  }, 30000);

  test("a phone Deny is a reject", async () => {
    const log = await replay({
      v2: true, hold: true, answer: "deny",
      steps: [created2, started2, waitFor("send start"), asked2, waitFor("reply")],
    });
    expect(log).toContain(`reply ${S} per_2 reject`);
  }, 30000);

  // Questions, answered through `ctx.session.form`. The phone's answer here is the engine's decision line.
  const field = (key: string, description: string, labels: string[], more: Record<string, unknown> = {}) => ({
    key, title: "Head", description, type: "string", custom: true,
    options: labels.map((label) => ({ value: label, label, description: `about ${label}` })), ...more,
  });
  const form2 = (over: Record<string, unknown> = {}) => v2("form.created", { form: {
    id: "frm_1", sessionID: S, title: "Questions", metadata: { kind: "question", tool: { messageID: "m", id: "c" } },
    fields: [field("q0", "Which one?", ["A", "B"]), field("q1", "Which parts?", ["X", "Y", "Z"], { type: "multiselect" })],
    ...over,
  } });
  const picks = { "Which one?": "A", "Which parts?": "X, Z" };
  const closed2 = () => form2({
    fields: [field("q0", "Which one?", ["A", "B"], { custom: false }), field("q1", "Which parts?", ["X", "Y", "Z"], { type: "multiselect", custom: false })],
  });
  const open2 = [created2, started2, waitFor("send start")];
  const formCalls = (log: string[]) => log.filter((entry) => entry.startsWith("form."));

  test("a question goes to the phone in the 1.x card's shape, and its answer to ctx.session.form.reply, once", async () => {
    const log = await replay({
      v2: true, hold: true, form: "ok", answer: "answer", answers: picks,
      steps: [...open2, form2(), form2(), waitFor("trace"), { sleep: 200 }], // delivered twice: still one card
    });
    expect(timeouts(log)).toEqual([]);
    expect(log).toContain("hold question grant=null");
    const card = JSON.parse(log.find((entry) => entry.startsWith("holdquestions "))!.slice("holdquestions ".length));
    const option = (label: string) => ({ label, description: `about ${label}` });
    expect(card).toEqual([
      { question: "Which one?", header: "Head", options: ["A", "B"].map(option), custom: true, isOther: true },
      { question: "Which parts?", header: "Head", options: ["X", "Y", "Z"].map(option), multiple: true, multiSelect: true, custom: true, isOther: true },
    ]);
    expect(log.filter((entry) => entry.startsWith("hold "))).toHaveLength(1);
    expect(formCalls(log)).toEqual([`form.reply ${S} frm_1 {"q0":"A","q1":["X","Z"]}`]);
  }, 30000);

  test("a deny cancels the form with no message", async () => {
    const log = await replay({ v2: true, hold: true, form: "ok", answer: "deny", steps: [...open2, form2(), waitFor("trace")] });
    expect(formCalls(log)).toEqual([`form.cancel ${S} frm_1`]);
  }, 30000);

  test("a typed answer reaches the session where the field takes the user's own words", async () => {
    const log = await replay({
      v2: true, hold: true, form: "ok", answer: "answer", answers: { ...picks, "Which one?": "" }, typed: { "Which one?": "my own words" },
      steps: [...open2, form2(), waitFor("trace")],
    });
    expect(formCalls(log)).toEqual([`form.reply ${S} frm_1 {"q0":"my own words","q1":["X","Z"]}`]);
  }, 30000);

  test("an answer that is not the question's own options never reaches the session, and the row waits again", async () => {
    for (const answers of <Record<string, string>[]>[
      { ...picks, "Which one?": "rm -rf /" }, { ...picks, "Which one?": "A, B" }, { ...picks, "Which parts?": "X, W" },
      { "Which one?": "A" }, { "Another question?": "A" }, {},
    ]) {
      const log = await replay({
        v2: true, hold: true, form: "ok", answer: "answer", answers,
        steps: [...open2, closed2(), waitFor("trace"), waitFor("send update needsAttention")],
      });
      expect([answers, timeouts(log), formCalls(log)]).toEqual([answers, [], []]);
    }
  }, 60000);

  test("answered on the computer first: the card is taken down and a late phone answer goes nowhere", async () => {
    for (const over of [
      v2("form.replied", { id: "frm_1", sessionID: S, answer: { q0: "B", q1: ["Y"] } }, false),
      v2("form.cancelled", { id: "frm_1", sessionID: S }, false),
      v2("session.deleted", { sessionID: S }),
    ]) {
      const log = await replay({
        v2: true, hold: true, form: "ok", answer: "answer", answers: picks, holdDelayMs: 600,
        steps: [...open2, form2(), waitFor("hold question"), over, waitFor("trace")],
      });
      expect(timeouts(log)).toEqual([]);
      expect(formCalls(log)).toEqual([]);
      expect(log.find((entry) => entry.startsWith("trace"))).toContain('"status":404');
    }
  }, 60000);

  test("OpenCode saying it is already over is only a trace line, without the error's words", async () => {
    const log = await replay({
      v2: true, hold: true, form: "settled", answer: "answer", answers: picks, steps: [...open2, form2(), waitFor("trace")],
    });
    expect(formCalls(log)).toHaveLength(1);
    const trace = log.find((entry) => entry.startsWith("trace"))!;
    expect(trace).toContain("Form.AlreadySettledError");
    expect(trace).not.toContain("secret words");
  }, 30000);

  test("no card for a hold that ended without an answer, another form, or an OpenCode without the form route", async () => {
    const onlyWaiting = async (scenario: Partial<Parameters<typeof replay>[0]>, form: { ev: unknown }) => {
      const log = await replay({
        v2: true, hold: true, form: "ok", answer: "answer", answers: picks,
        steps: [...open2, form, waitFor("send update needsAttention"), { sleep: 100 }], ...scenario,
      });
      expect(timeouts(log)).toEqual([]);
      return [log.some((entry) => entry.startsWith("hold ")), formCalls(log).length];
    };
    expect(await onlyWaiting({}, form2({ metadata: { kind: "mcp" } }))).toEqual([false, 0]);
    expect(await onlyWaiting({ form: undefined }, form2())).toEqual([false, 0]);
    expect(await onlyWaiting({ hold: false }, form2())).toEqual([true, 0]);
  }, 60000);

  test("a form that is no plain question is never held: the row asks to answer at the Mac, then goes back to working", async () => {
    const log = await replay({
      v2: true, hold: true,
      steps: [
        created2, started2, waitFor("send start"),
        v2("form.created", { form: { id: "frm_1", sessionID: S, title: "Questions", fields: [{ key: "q0", type: "string" }] } }),
        waitFor("send update needsAttention"),
        v2("form.replied", { id: "frm_1", sessionID: S, answer: { q0: "Red" } }),
        waitFor("send update working"),
      ],
    });
    expect(timeouts(log)).toEqual([]);
    expect(log.some((entry) => entry.startsWith("hold "))).toBe(false);
    expect(log.indexOf("send update working")).toBeGreaterThan(log.indexOf("send update needsAttention"));
  }, 30000);

  test("a session first met mid-flight is looked up: ours opens a row, a subagent or another folder does not", async () => {
    const log = await replay({
      v2: true, hold: true,
      sessions: {
        [S]: { id: S, title: "Old work", location: { directory: D }, time: { created: 1_700_000_000_000 } },
        ses_sub: { id: "ses_sub", parentID: S, location: { directory: D }, time: { created: 1 } },
        ses_far: { id: "ses_far", location: { directory: "/elsewhere" }, time: { created: 1 } },
      },
      steps: [
        v2("session.execution.started", { sessionID: "ses_far" }, false),
        v2("session.execution.started", { sessionID: "ses_sub" }, false),
        v2("session.execution.started", { sessionID: "ses_gone" }, false), // lookup throws: dropped
        started2, waitFor("send start"), succeeded2, waitFor("send done"),
      ],
    });
    expect(timeouts(log)).toEqual([]);
    expect(sends(log).slice(0, 2)).toEqual(["send start working", "send done done"]);
  }, 30000);
});

// Windows: the bridge runs Nomo Desktop's installed engine only when it is not older than this plugin (an
// OpenCode-only user has nothing that would update an older one), by the install folder's build stamp.
describe("the installed engine on Windows", () => {
  test("is chosen only when its build stamp is at least this plugin's version", () => {
    expect(installedIsCurrent("2.5.8 20261210.1", "2.5.8")).toBe(true);
    expect(installedIsCurrent("2.6.0 x\n", "2.5.8")).toBe(true);
    expect(installedIsCurrent("2.5.10 x", "2.5.9")).toBe(true); // numbers, not text
    expect(installedIsCurrent("2.5.7 x", "2.5.8")).toBe(false);
    expect(installedIsCurrent("2.5 x", "2.5.1")).toBe(false);
    expect(installedIsCurrent(undefined, "2.5.8")).toBe(false); // no stamp: not a finished install
    expect(installedIsCurrent("garbage", "2.5.8")).toBe(false);
    expect(installedIsCurrent("2.5.8+codex.1 x", "2.5.8")).toBe(true);
    expect(installedIsCurrent("2.5.8 x", "0.0.0-dev")).toBe(true);
    expect(installedIsCurrent("0.0.1 x", "not a version")).toBe(true); // an unreadable own version: as before
  });
});

// NOM-388: the NOMO_TEST_OPENCODE_BRIDGE seam takes a fully absolute path only, on either system.
describe("the bridge seam", () => {
  test("takes a fully absolute path only: no bare name, no relative path, no Windows drive-relative one", () => {
    for (const ok of ["C:\\x\\bridge.exe", "c:/x/bridge.exe", "\\\\srv\\share\\bridge.exe", "\\\\?\\C:\\x\\bridge.exe"]) {
      expect([ok, seamBridge(ok, true)]).toEqual([ok, true]);
    }
    for (const no of ["\\nomo.exe", "/nomo.exe", "C:nomo.exe", "nomo.exe", "x\\nomo.exe", "", undefined]) {
      expect([no, seamBridge(no, true)]).toEqual([no, false]);
    }
    expect(seamBridge("/tmp/x/bridge", false)).toBe(true);
    for (const no of ["bridge", "tmp/bridge", "./bridge", "C:\\x\\bridge.exe", ""]) {
      expect([no, seamBridge(no, false)]).toEqual([no, false]);
    }
  });
});
