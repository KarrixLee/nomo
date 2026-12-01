import { describe, expect, test } from "bun:test";
import type { BridgeEvent, TakeReply } from "./bridge";
import { ocMessageId, ocRemoteEvent, type OcRemoteDeps } from "./remote";

const pending = (sessionId: string): BridgeEvent => ({ type: "pending", sessionId });

/** Run one event through ocRemoteEvent with recording deps (the bridge's `take` answers `taken`);
 *  resolves once its task finished. */
async function handle(event: BridgeEvent, taken: TakeReply | null, over: Partial<OcRemoteDeps> = {}): Promise<{ consumed: boolean; log: string[] }> {
  const log: string[] = [];
  const tasks: Promise<void>[] = [];
  const consumed = ocRemoteEvent(event, {
    owns: (sid) => sid.startsWith("ses_mine"),
    prompt: async (i) => { log.push(`prompt ${i.sessionID} ${i.text} ${i.delivery} ${i.id}`); },
    interrupt: async (i) => { log.push(`interrupt ${i.sessionID}`); return { interrupted: true }; },
    published: (sid) => log.push(`published ${sid}`),
    bridge: {
      take: async (sid) => { log.push(`take ${sid}`); return taken; },
      receipt: async (sid, mid, state) => { log.push(`receipt ${sid} ${mid} ${state}`); return true; },
      trace: (e) => log.push(`trace ${JSON.stringify(e)}`),
    },
    ...over,
  }, (task) => { tasks.push(task()); });
  await Promise.all(tasks);
  return { consumed, log };
}
const reply = (mid: string, text = "hi"): TakeReply => ({ interrupt: false, replies: [{ mid, text }] });

describe("ocRemoteEvent", () => {
  test("an owned pending session is taken, and a reply is prompted (steer, idempotent id), receipted d, traced, then the row is republished", async () => {
    const { consumed, log } = await handle(pending("ses_mine"), reply("m1"));
    expect(consumed).toBe(true);
    expect(log).toEqual([
      "take ses_mine",
      `prompt ses_mine hi steer ${ocMessageId("m1")}`,
      "receipt ses_mine m1 d",
      'trace {"event":"reply","sessionId":"ses_mine","agent":"opencode","result":"delivered","mid":"m1"}',
      "published ses_mine",
    ]);
  });

  test("no prompt on this OpenCode → refused (x), never left queued, still republished", async () => {
    const { log } = await handle(pending("ses_mine"), reply("m1"), { prompt: undefined });
    expect(log).toEqual(["take ses_mine", "receipt ses_mine m1 x", "published ses_mine"]);
  });

  test("a conflict on our own id means it was admitted already (d); any other failure is x", async () => {
    const conflict = await handle(pending("ses_mine"), reply("m1"), {
      prompt: async () => { throw Object.assign(new Error("dup"), { _tag: "Session.PromptConflictError" }); },
    });
    expect(conflict.log).toContain("receipt ses_mine m1 d");
    const failed = await handle(pending("ses_mine"), reply("m2"), {
      prompt: async () => { throw new Error("boom"); },
    });
    expect(failed.log).toContain("receipt ses_mine m2 x");
    expect(failed.log[1]).toContain('"result":"failed"');
  });

  test("a session this instance does not own is left for another: never taken (not consumed, no effect)", async () => {
    const { consumed, log } = await handle(pending("ses_far"), reply("m1"));
    expect([consumed, log]).toEqual([false, []]);
    expect((await handle({ type: "helper", ok: true }, null)).consumed).toBe(false);
  });

  test("a take that hands nothing over (no bridge, or nothing left) does nothing more", async () => {
    expect((await handle(pending("ses_mine"), null)).log).toEqual(["take ses_mine"]);
    expect((await handle(pending("ses_mine"), { interrupt: false, replies: [] })).log).toEqual(["take ses_mine"]);
  });

  test("an interrupt is acted on before the replies taken with it, and traces what it found", async () => {
    const both = await handle(pending("ses_mine"), { interrupt: true, replies: [{ mid: "m1", text: "a" }, { mid: "m2", text: "b" }] });
    expect(both.log.filter((l) => !l.startsWith("trace") && !l.startsWith("published"))).toEqual([
      "take ses_mine", "interrupt ses_mine",
      `prompt ses_mine a steer ${ocMessageId("m1")}`, "receipt ses_mine m1 d",
      `prompt ses_mine b steer ${ocMessageId("m2")}`, "receipt ses_mine m2 d",
    ]);
    const only = { interrupt: true, replies: [] };
    expect((await handle(pending("ses_mine"), only)).log).toEqual([
      "take ses_mine", "interrupt ses_mine", 'trace {"event":"oc-interrupt","sessionId":"ses_mine","result":"interrupted"}',
    ]);
    const idle = await handle(pending("ses_mine"), only, { interrupt: async () => ({ interrupted: false }) });
    expect(idle.log).toEqual(["take ses_mine", 'trace {"event":"oc-interrupt","sessionId":"ses_mine","result":"not-running"}']);
    const none = await handle(pending("ses_mine"), only, { interrupt: undefined });
    expect(none.log).toEqual(["take ses_mine", 'trace {"event":"oc-interrupt","sessionId":"ses_mine","result":"unsupported"}']);
  });
});
