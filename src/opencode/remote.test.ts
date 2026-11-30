import { describe, expect, test } from "bun:test";
import type { BridgeEvent } from "./bridge";
import { ocMessageId, ocRemoteEvent, type OcRemoteDeps } from "./remote";

/** Run one event through ocRemoteEvent with recording deps; resolves once its task finished. */
async function handle(event: BridgeEvent, over: Partial<OcRemoteDeps> = {}): Promise<{ consumed: boolean; log: string[] }> {
  const log: string[] = [];
  const tasks: Promise<void>[] = [];
  const consumed = ocRemoteEvent(event, {
    owns: (sid) => sid.startsWith("ses_mine"),
    prompt: async (i) => { log.push(`prompt ${i.sessionID} ${i.text} ${i.delivery} ${i.id}`); },
    interrupt: async (i) => { log.push(`interrupt ${i.sessionID}`); return { interrupted: true }; },
    published: (sid) => log.push(`published ${sid}`),
    bridge: {
      receipt: async (sid, mid, state) => { log.push(`receipt ${sid} ${mid} ${state}`); return true; },
      trace: (e) => log.push(`trace ${JSON.stringify(e)}`),
    },
    ...over,
  }, (task) => { tasks.push(task()); });
  await Promise.all(tasks);
  return { consumed, log };
}

describe("ocRemoteEvent", () => {
  test("a reply is prompted (steer, idempotent id), receipted d, traced, then the row is republished", async () => {
    const { consumed, log } = await handle({ type: "reply", sessionId: "ses_mine", mid: "m1", text: "hi" });
    expect(consumed).toBe(true);
    expect(log).toEqual([
      `prompt ses_mine hi steer ${ocMessageId("m1")}`,
      "receipt ses_mine m1 d",
      'trace {"event":"reply","sessionId":"ses_mine","agent":"opencode","result":"delivered","mid":"m1"}',
      "published ses_mine",
    ]);
  });

  test("no prompt on this OpenCode → refused (x), never left queued, still republished", async () => {
    const { log } = await handle({ type: "reply", sessionId: "ses_mine", mid: "m1", text: "hi" }, { prompt: undefined });
    expect(log).toEqual(["receipt ses_mine m1 x", "published ses_mine"]);
  });

  test("a conflict on our own id means it was admitted already (d); any other failure is x", async () => {
    const conflict = await handle({ type: "reply", sessionId: "ses_mine", mid: "m1", text: "hi" }, {
      prompt: async () => { throw Object.assign(new Error("dup"), { _tag: "Session.PromptConflictError" }); },
    });
    expect(conflict.log).toContain("receipt ses_mine m1 d");
    const failed = await handle({ type: "reply", sessionId: "ses_mine", mid: "m2", text: "hi" }, {
      prompt: async () => { throw new Error("boom"); },
    });
    expect(failed.log).toContain("receipt ses_mine m2 x");
    expect(failed.log[0]).toContain('"result":"failed"');
  });

  test("an event for a session this instance does not own is left for another (not consumed, no effect)", async () => {
    for (const event of [{ type: "reply", sessionId: "ses_far", mid: "m1", text: "hi" }, { type: "interrupt", sessionId: "ses_far" }] as BridgeEvent[]) {
      const { consumed, log } = await handle(event);
      expect([consumed, log]).toEqual([false, []]);
    }
    expect((await handle({ type: "helper", ok: true })).consumed).toBe(false);
  });

  test("an interrupt calls ctx.session.interrupt and traces what it found", async () => {
    expect((await handle({ type: "interrupt", sessionId: "ses_mine" })).log).toEqual([
      "interrupt ses_mine", 'trace {"event":"oc-interrupt","sessionId":"ses_mine","result":"interrupted"}',
    ]);
    const idle = await handle({ type: "interrupt", sessionId: "ses_mine" }, { interrupt: async () => ({ interrupted: false }) });
    expect(idle.log).toEqual(['trace {"event":"oc-interrupt","sessionId":"ses_mine","result":"not-running"}']);
    const none = await handle({ type: "interrupt", sessionId: "ses_mine" }, { interrupt: undefined });
    expect(none.log).toEqual(['trace {"event":"oc-interrupt","sessionId":"ses_mine","result":"unsupported"}']);
  });
});
