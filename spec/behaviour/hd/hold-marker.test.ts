// HD: hold marker, record settle, stall breadcrumb — what a granted hold leaves beside the session record,
// and how it hands the record back on its way out.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});
/** The row a needsAttention left (op update, prio 1), carrying the markers a settle must clear. */
const attentionRecord = (sb: Sandbox) => sb.record("s1", {
  op: "update", prio: 1, lastEvent: "needsAttention", attentionKind: "permission", attentionStalledAt: Date.now() - 20 * 60_000, ts: Date.now() - 10 * 60_000,
});

spec("BS-HD-38", "a granted hold stamps a 0600 marker with the sealed card, and only its owner retires it", async (sb) => {
  const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  const post = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  const file = sb.file("sessions/s1.hold");
  expect(file.mode).toBe("0600");
  const marker = file.json();
  expect(Object.keys(marker)).toEqual(["blob", "at", "pid", "requestId", "call"]);
  expect(marker).toMatchObject({ pid: hold.pid, requestId: post.requestId, at: expect.any(Number) });
  const card = await sb.phone.open(post.blob);
  const sealed = await sb.phone.open(marker.blob);
  expect(Object.keys(sealed)).toEqual([...Object.keys(card), "dbg"]);
  expect({ ...sealed, dbg: undefined }).toEqual({ ...card, dbg: undefined });
  expect(sealed.dbg).toContain(`ev:hold req:${post.requestId.slice(0, 8)} pid:${hold.pid}`);

  sb.relay.answer(post.requestId, await sb.phone.answer({ requestId: post.requestId, decision: "allow" }));
  await hold.done;
  expect(sb.file("sessions/s1.hold").exists).toBe(false);

  // Another holder took the session over mid-hold: our exit must touch neither its marker nor the record.
  attentionRecord(sb);
  const recordBefore = sb.file("sessions/s1.json").text;
  const second = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  const post2 = (await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })).json;
  await sb.waitFor(() => sb.file("sessions/s1.hold").exists || null, { what: "the second marker" });
  const foreign = { ...sb.file("sessions/s1.hold").json(), pid: 1 };
  sb.write("sessions/s1.hold", foreign);
  sb.relay.answer(post2.requestId, await sb.phone.answer({ requestId: post2.requestId, decision: "allow" }));
  expect((await second.done).stdout).toContain('"allow"');
  expect(sb.file("sessions/s1.hold").json()).toEqual(foreign);
  expect(sb.file("sessions/s1.json").text).toBe(recordBefore);
});

spec("BS-HD-39", "an emitted answer settles the row to working; a released one re-stamps the plain attention frame", async (sb) => {
  attentionRecord(sb);
  const t0 = Date.now();
  const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  await sb.phone.answerNextDecision({ decision: "allow" });
  await hold.done;

  const working = sb.file("sessions/s1.json").json();
  expect(working).toMatchObject({ op: "update", prio: 0, lastEvent: "working", sentDone: false });
  expect(working).not.toHaveProperty("attentionKind");
  expect(working).not.toHaveProperty("attentionStalledAt");
  expect(working.ts).toBeGreaterThanOrEqual(t0);
  const blob = await sb.phone.open(working.blob);
  expect(blob.status).toBe("working");
  expect(blob.at).toBe(Math.floor(working.ts / 1000));

  // A bare allow on a question is released (nothing printed): the user is still blocked at the Mac.
  attentionRecord(sb);
  const t1 = Date.now();
  const question = { questions: [{ question: "Which?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "" }, { label: "B", description: "" }] }] };
  const ask = sb.start("cc-permission", { stdin: bashInput(sb, { tool_name: "AskUserQuestion", tool_input: question }), env: FAST });
  const post = await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
  expect((await ask.done).stdout).toBe("");

  const released = sb.file("sessions/s1.json").json();
  expect(released.ts).toBeGreaterThanOrEqual(t1);
  expect(released.blob).toBe(post.fallbackBlob);
  expect(released).toMatchObject({ op: "update", prio: 1, lastEvent: "needsAttention", attentionKind: "permission" });
  expect(released).not.toHaveProperty("attentionStalledAt");
});

spec("BS-HD-66", "a cut question card is one frame: the worker blob and the .hold blob open to the same keys and values (bar dbg), both marked permissionQuestionsTruncated, and the LAN serves the marked card", async (sb) => {
  const long = (n: number) => `Which rollout should I use? ${"Context. ".repeat(n)}`;
  const ask = (question: string) => ({
    session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "AskUserQuestion", permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
    tool_input: { questions: [{ question, header: "Rollout", multiSelect: false, options: [{ label: "Canary", description: "slow" }, { label: "Big bang", description: "fast" }] }] },
  });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" } });
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping")).status === 200, { what: "the LAN listener" });

  for (const [question, cut] of [[long(40), true], ["Ship it?", false]] as const) {
    // The row the question's needsAttention left (the card outranks a prio-1 record on the LAN).
    sb.record("s1", { op: "update", prio: 1, lastEvent: "needsAttention", blob: await sb.phone.seal({ status: "needsAttention" }) });
    const posts = sb.relay.find("POST /v1/cc/decision").length;
    const hold = sb.start("cc-permission", { stdin: ask(question), env: FAST });
    const post = (await sb.relay.waitFor("POST /v1/cc/decision", { count: posts + 1 })).json;
    await sb.waitFor(() => (sb.file("sessions/s1.hold").exists && sb.file("sessions/s1.hold").json().requestId === post.requestId) || null, { what: "this hold's marker" });
    const card = await sb.phone.open(post.blob);
    const sealed = await sb.phone.open(sb.file("sessions/s1.hold").json().blob);
    expect(Object.keys(sealed)).toEqual([...Object.keys(card), "dbg"]);
    expect({ ...sealed, dbg: undefined }).toEqual({ ...card, dbg: undefined });
    expect({ cut, worker: card.permissionQuestionsTruncated, hold: sealed.permissionQuestionsTruncated })
      .toEqual({ cut, worker: cut ? true : undefined, hold: cut ? true : undefined });
    if (cut) expect(Object.keys(card).at(-1)).toBe("permissionQuestionsTruncated");

    // A phone on this network reads the live hold's card from the state map: the same marked frame.
    const served = await sb.waitFor(async () => {
      const s = (await sb.phone.lan("state", { sinceSeq: 0, waitMs: 0 })).reply?.payload;
      const row = s?.sessions?.find((x: { sessionId: string }) => x.sessionId === "s1");
      return row && (await sb.phone.open(row.blob)).permissionRequestId === post.requestId ? sb.phone.open(row.blob) : null;
    }, { what: "the LAN state row to carry this card" });
    expect(served.permissionQuestionsTruncated).toBe(cut ? true : undefined);

    sb.relay.answer(post.requestId, await sb.phone.answer({ requestId: post.requestId, decision: "answer", answers: ["Canary"] }));
    await hold.done;
  }
});
