// NOM-239: long questions, commands and diffs reach the phone IN FULL, end-to-end encrypted.
//
// Every test here drives the real producers (runPermissionHook, the Codex relay, the LAN store) against
// a FAKE relay that records every request, and checks the four E2E invariants the change rests on:
//   1. the relay never sees the long text in plaintext (a marker past every cap appears in NO request
//      body, header or URL), while the sealed copy opens to the original EXACTLY;
//   2. the sealed copy binds session + hold + field, and openFullText (the helper the app mirrors,
//      vectors in full-text-vectors.json) rejects a swapped one;
//   3. the LAN `read` serves the same text and names the same hold;
//   4. caps stay on, and a free pairing sends nothing.
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { decryptBlob, encryptBlob } from "./crypto";
import type { Bytes } from "./crypto";
import { startCodexRemoteInput } from "./codex-remote-input";
import type { CodexUserInputRequest } from "./codex-app-server-client";
import { createLanFrameStore } from "./lan-frames";
import type { LanFrameStore } from "./lan-frames";
import {
  BLOB_FIT_CHARS, buildPermissionQuestions, fitPermissionDetail, questionsFullText, runPermissionHook,
} from "./permission";
import {
  FullTextKind, openFullText, RECORD_FULL_TEXT_MAX_CHARS, stampPermissionDetailFullAt,
} from "./shared";
import type { Config, SessionRecord } from "./shared";
import type { PermissionQuestion } from "./permission";
import vectors from "./full-text-vectors.json";

const KEY = new Uint8Array(32).fill(7) as Bytes;
const CONFIG: Config = { url: "https://relay.example", pairingId: "p1", pcSecret: "s1", e2eKey: KEY };
/** Appears ONLY past every wire cap, so any plaintext leak of the long text carries it. */
const MARKER = "SUNFLOWER-7f3a9c";

type Call = { url: string; method: string; body: string; headers: Record<string, string> };

/** The fake relay: records everything, holds the card, answers with `answerBlob` when given one. */
function fakeRelay(answerBlob?: string) {
  const calls: Call[] = [];
  const fn = (async (url: string, init?: { method?: string; body?: string; headers?: Record<string, string> }) => {
    calls.push({ url: String(url), method: init?.method ?? "GET", body: init?.body ?? "", headers: init?.headers ?? {} });
    if (String(url).endsWith("/v1/cc/full")) return Response.json({ ok: true });
    if (String(url).endsWith("/v1/cc/decision")) return Response.json({ hold: answerBlob !== undefined });
    if (String(url).endsWith("/v1/cc/decision/resolve")) return Response.json({ ok: true });
    return Response.json(answerBlob ? { status: "answered", answerBlob } : { status: "pending" });
  }) as unknown as typeof fetch;
  return { fn, calls };
}

/** Invariant 1, the leak half: the marker is in no URL, header or body the relay received. */
function expectNoPlaintext(calls: Call[]): void {
  expect(calls.length).toBeGreaterThan(0);
  for (const c of calls) {
    expect(c.url).not.toContain(MARKER);
    expect(JSON.stringify(c.headers)).not.toContain(MARKER);
    expect(c.body).not.toContain(MARKER);
  }
}

const parked = (calls: Call[]) => calls.filter((c) => c.url.endsWith("/v1/cc/full")).map((c) => JSON.parse(c.body) as
  { v: number; sessionId: string; what: string; blob: string });
const decisionBlob = async (calls: Call[]) => {
  const post = calls.find((c) => c.method === "POST" && c.url.endsWith("/v1/cc/decision"))!;
  const body = JSON.parse(post.body) as { blob: string };
  return { sealedChars: body.blob.length, blob: await decryptBlob(KEY, body.blob) as Record<string, unknown> };
};

const hookInput = (toolName: string, toolInput: Record<string, unknown>) => JSON.stringify({
  session_id: "sess-1", hook_event_name: "PermissionRequest", tool_name: toolName, tool_input: toolInput,
  cwd: "/Users/x/proj", transcript_path: "/does/not/exist/t.jsonl",
});

const dirs: string[] = [];
afterEach(async () => { for (const d of dirs.splice(0)) await rm(d, { recursive: true, force: true }); });

/** Runs one permission hold. The record tee writes to a temp sessions dir, so the LAN store can read it. */
async function hold(toolName: string, toolInput: Record<string, unknown>, over: Record<string, unknown> = {}, answerBlob?: string) {
  const dir = await mkdtemp(join(tmpdir(), "nomo-longtext-"));
  dirs.push(dir);
  const rec: SessionRecord = { pid: 1, machine: "m", label: "l", ts: Date.now(), pairingId: "p1" };
  await writeFile(join(dir, "sess-1.json"), JSON.stringify(rec));
  const { fn, calls } = fakeRelay(answerBlob);
  const emitted: string[] = [];
  await runPermissionHook({
    readInput: async () => hookInput(toolName, toolInput),
    loadConfigFn: async () => CONFIG,
    readRecordFn: async () => JSON.parse(await readFile(join(dir, "sess-1.json"), "utf8")) as SessionRecord,
    stampDetailFullFn: (s: string, d: string | undefined, q?: string, r?: string) => stampPermissionDetailFullAt(dir, s, d, q, r),
    loadCodexTurnPolicyFn: async () => ({ approvalPolicy: "on-request", approvalsReviewer: "user" }),
    sleep: async () => {}, now: () => 1000, randomUUID: () => "req-1", jitter: () => 0,
    noHoldPath: "/does/not/exist/no-hold", freeModePath: "/does/not/exist/free-mode",
    codexRequirementsPath: "/does/not/exist/requirements.toml",
    delegate: async () => { throw new Error("delegate must not run"); },
    trace: () => {}, fetchFn: fn, emit: (l: string) => emitted.push(l),
    ...over,
  } as never);
  const store = createLanFrameStore({ sessionsDir: dir, isAlive: () => true });
  store.setPairing("p1");
  stores.push(store);
  return { calls, emitted, store, dir };
}
const stores: LanFrameStore[] = [];
afterEach(() => { for (const s of stores.splice(0)) s.stop?.(); });

/** A multi-question AskUserQuestion where EVERY capped field hides the marker past its cap. */
type RawQ = { question: string; header: string; multiSelect?: boolean; options: Array<{ label: string; description?: string; preview?: string }> };
const LONG_QUESTIONS: RawQ[] = [
  {
    question: `Which rollout should I use? ${"Context. ".repeat(40)}It ends with ${MARKER}.`, // > 240
    header: "Rollout",
    options: [
      { label: `Canary ${"qualifier ".repeat(8)}${MARKER}`, description: `Ship slowly ${"widen ".repeat(150)}${MARKER}` }, // > 60, > 600
      { label: "Big bang", description: "All at once.", preview: `\`\`\`ts\n${"x".repeat(700)}${MARKER}\n\`\`\`` }, // > 600
    ],
  },
  {
    question: "Which targets? 東京 🚀", header: "Targets", multiSelect: true,
    options: [{ label: "iOS" }, { label: "macOS", description: "desktop" }],
  },
];

describe("questions: marker, sealed upload, binding (NOM-239)", () => {
  test("a long multi-question card never leaks; the sealed copy opens to the ORIGINAL set exactly", async () => {
    const { calls } = await hold("AskUserQuestion", { questions: LONG_QUESTIONS });
    expectNoPlaintext(calls);

    // (a) the explicit marker, sealed last, and the card still fits the worker's ceiling
    const { blob, sealedChars } = await decisionBlob(calls);
    expect(blob.permissionQuestionsTruncated).toBe(true);
    expect(Object.keys(blob).at(-1)).toBe("permissionQuestionsTruncated");
    expect(sealedChars).toBeLessThanOrEqual(BLOB_FIT_CHARS);
    expect(JSON.stringify(blob.permissionQuestions)).not.toContain(MARKER); // the preview is the cut copy

    // (b) the whole set, parked once, clear body frozen to {v, sessionId, what, blob}
    const posts = parked(calls);
    expect(posts).toHaveLength(1);
    expect(Object.keys(posts[0]).sort()).toEqual(["blob", "sessionId", "v", "what"]);
    expect(posts[0]).toMatchObject({ v: 2, sessionId: "sess-1", what: "permission-questions" });

    // (c) opened with the pairing key and the right labels: the ORIGINAL text, every field
    const opened = await openFullText(KEY, posts[0].blob, { sessionId: "sess-1", what: "permission-questions", requestId: "req-1" });
    expect(opened?.complete).toBe(true);
    const full = JSON.parse(opened!.content) as PermissionQuestion[];
    expect(full).toEqual(buildPermissionQuestions({ questions: LONG_QUESTIONS }, false));
    expect(full[0].q).toBe(LONG_QUESTIONS[0].question);
    expect(full[0].o).toEqual(LONG_QUESTIONS[0].options.map((o) => o.label));
    expect(full[0].d).toEqual(LONG_QUESTIONS[0].options.map((o) => o.description ?? ""));
    expect(full[0].p).toEqual([null, LONG_QUESTIONS[0].options[1].preview!]);
    expect(full[1]).toEqual({ q: "Which targets? 東京 🚀", h: "Targets", m: true, o: ["iOS", "macOS"], d: ["", "desktop"] });
    // same keys, same order as the blob's own array, same length
    expect(Object.keys(full[0])).toEqual(Object.keys((blob.permissionQuestions as object[])[0]));
    expect(full).toHaveLength((blob.permissionQuestions as unknown[]).length);
  });

  test("a short card is byte-for-byte what it was: no marker, no upload, nothing teed", async () => {
    const { calls, store } = await hold("AskUserQuestion", { questions: [{ question: "Ship it?", options: [{ label: "Yes" }, { label: "No" }] }] });
    const { blob } = await decisionBlob(calls);
    expect("permissionQuestionsTruncated" in blob).toBe(false);
    expect(parked(calls)).toHaveLength(0);
    expect(await store.readFull("sess-1", "permission-questions")).toBeNull();
  });

  test("a set so big the whole picker is dropped still says so, and still pulls whole", async () => {
    const qs = Array.from({ length: 4 }, (_, i) => ({
      question: `${i} ${"Q".repeat(400)} ${MARKER}`, header: `H${i}`, multiSelect: true,
      options: Array.from({ length: 4 }, (_, j) => ({ label: `${i}${j}${"L".repeat(200)}`, description: "d".repeat(300) })),
    }));
    const { calls } = await hold("AskUserQuestion", { questions: qs });
    expectNoPlaintext(calls);
    const { blob, sealedChars } = await decisionBlob(calls);
    expect("permissionQuestions" in blob).toBe(false);
    expect(blob.permissionQuestionsTruncated).toBe(true);
    expect(sealedChars).toBeLessThanOrEqual(BLOB_FIT_CHARS);
    const opened = await openFullText(KEY, parked(calls)[0].blob, { sessionId: "sess-1", what: "permission-questions", requestId: "req-1" });
    expect((JSON.parse(opened!.content) as unknown[]).length).toBe(4);
  });

  test("shedding descriptions alone (no field over its cap) is a cut too", () => {
    const toolInput = { questions: [{ question: "Pick", options: Array.from({ length: 4 }, (_, i) => ({ label: `L${i}`, description: "d".repeat(590) })) }] };
    const base = { status: "decisionPending", title: "t".repeat(400) };
    const fitted = fitPermissionDetail(base, "", BLOB_FIT_CHARS, buildPermissionQuestions(toolInput), {}, buildPermissionQuestions(toolInput, false));
    expect(buildPermissionQuestions(toolInput)).toEqual(buildPermissionQuestions(toolInput, false)); // nothing capped…
    expect(fitted.questions?.[0].d?.[0].length).toBeLessThan(590);                                  // …but the ladder cut
    expect(fitted.questionsTruncated).toBe(true);
  });

  test("the 256 K plaintext cap: an absurd set uploads NOTHING (cut JSON is unreadable), the marker stays", async () => {
    const huge = [{ question: "Pick", options: [{ label: "A", description: "d".repeat(RECORD_FULL_TEXT_MAX_CHARS) }] }];
    expect(questionsFullText(buildPermissionQuestions({ questions: huge }, false), true)).toBeUndefined();
    const { calls, store } = await hold("AskUserQuestion", { questions: huge });
    expect((await decisionBlob(calls)).blob.permissionQuestionsTruncated).toBe(true);
    expect(parked(calls)).toHaveLength(0);
    expect(await store.readFull("sess-1", "permission-questions")).toBeNull();
  });

  test("the cap check's fast path: exactly at the cap is in, one code point over is out, astral counts once", () => {
    const set = (n: number, ch = "a") => [{ q: "", o: [ch.repeat(n)] }];
    const overhead = JSON.stringify(set(0)).length;
    expect(questionsFullText(set(RECORD_FULL_TEXT_MAX_CHARS - overhead), true)?.length).toBe(RECORD_FULL_TEXT_MAX_CHARS);
    expect(questionsFullText(set(RECORD_FULL_TEXT_MAX_CHARS - overhead + 1), true)).toBeUndefined();
    // UTF-16 length over the cap, code points under it: the slow path still accepts it
    const astral = questionsFullText(set(RECORD_FULL_TEXT_MAX_CHARS - overhead, "😀"), true);
    expect(astral!.length).toBeGreaterThan(RECORD_FULL_TEXT_MAX_CHARS);
    expect(Array.from(astral!).length).toBe(RECORD_FULL_TEXT_MAX_CHARS);
  });

  test("a free pairing posts nothing at all for a long question card", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-longtext-free-"));
    dirs.push(dir);
    const freeModePath = join(dir, "free-mode");
    await writeFile(freeModePath, String(Date.now()));
    const { calls } = await hold("AskUserQuestion", { questions: LONG_QUESTIONS }, { freeModePath, delegate: async () => {} });
    expect(calls).toEqual([]);
  });
});

describe("LAN read serves the same text, bound to the same hold", () => {
  test("permission-questions over LAN == the sealed worker copy, and names the hold", async () => {
    const { calls, store } = await hold("AskUserQuestion", { questions: LONG_QUESTIONS });
    const sealed = await openFullText(KEY, parked(calls)[0].blob, { sessionId: "sess-1", what: "permission-questions", requestId: "req-1" });
    expect(await store.readFull("sess-1", "permission-questions")).toEqual({ content: sealed!.content, complete: true, requestId: "req-1" });
    expect(await store.readFull("sess-1", "permission-detail")).toBeNull(); // the other field stays empty
  });

  test("permission-detail over LAN names the hold too; a later uncut hold clears both", async () => {
    const command = `echo ${"a".repeat(5000)} ${MARKER}`;
    const first = await hold("Bash", { command });
    expect(await first.store.readFull("sess-1", "permission-detail")).toEqual({ content: command, complete: true, requestId: "req-1" });
    // a copy with no hold on record (an older tee) is never served
    const rec = JSON.parse(await readFile(join(first.dir, "sess-1.json"), "utf8")) as SessionRecord;
    await writeFile(join(first.dir, "sess-1.json"), JSON.stringify({ ...rec, permissionFullRequestId: undefined }));
    expect(await first.store.readFull("sess-1", "permission-detail")).toBeNull();
    // the stamp drops all three keys when the next hold rode whole
    await stampPermissionDetailFullAt(first.dir, "sess-1", undefined, undefined, "req-2");
    const cleared = JSON.parse(await readFile(join(first.dir, "sess-1.json"), "utf8")) as Record<string, unknown>;
    expect(["permissionDetailFull", "permissionQuestionsFull", "permissionFullRequestId"].filter((k) => k in cleared)).toEqual([]);
  });
});

describe("commands and diffs keep their markers and their sealed pull", () => {
  test("a long Bash command: permissionDetailOmitted, no leak, sealed copy == original", async () => {
    const command = `for f in *; do\n  echo "$f"\ndone # ${"x".repeat(20_000)} ${MARKER}`;
    const { calls } = await hold("Bash", { command });
    expectNoPlaintext(calls);
    const { blob, sealedChars } = await decisionBlob(calls);
    expect(blob.permissionDetailOmitted).toBeGreaterThan(0);
    expect("permissionQuestionsTruncated" in blob).toBe(false);
    expect(sealedChars).toBeLessThanOrEqual(BLOB_FIT_CHARS);
    const posts = parked(calls);
    expect(posts.map((p) => p.what)).toEqual(["permission-detail"]);
    expect(await openFullText(KEY, posts[0].blob, { sessionId: "sess-1", what: "permission-detail", requestId: "req-1" }))
      .toEqual({ content: command, complete: true });
  });

  test("a big Edit: diff.truncated + permissionDetailOmitted, sealed V4A carries every line", async () => {
    const old_string = Array.from({ length: 300 }, (_, i) => `const a${i} = ${i};`).join("\n");
    const new_string = Array.from({ length: 300 }, (_, i) => `const a${i} = ${i * 2}; // ${i === 299 ? MARKER : ""}`).join("\n");
    const { calls } = await hold("Edit", { file_path: "/Users/x/proj/a.ts", old_string, new_string });
    expectNoPlaintext(calls);
    const { blob } = await decisionBlob(calls);
    expect((blob.diff as { truncated?: true }).truncated).toBe(true);
    expect(blob.permissionDetailOmitted).toBeGreaterThan(0);
    const opened = await openFullText(KEY, parked(calls)[0].blob, { sessionId: "sess-1", what: "permission-detail", requestId: "req-1" });
    expect(opened!.content).toContain(`+const a299 = 598; // ${MARKER}`);
    expect(opened!.content.split("\n").filter((l) => l.startsWith("+"))).toHaveLength(300);
  });
});

describe("the answer path still matches the ORIGINAL question and option", () => {
  for (const [name, pick] of [
    ["the blob's capped label", (labels: string[]) => labels],
    ["the pulled full label", (_: string[], full: string[]) => full],
  ] as const) {
    test(`answering with ${name} emits the ORIGINAL question text and label`, async () => {
      const wire = buildPermissionQuestions({ questions: LONG_QUESTIONS });
      const answers = [pick(wire[0].o, LONG_QUESTIONS[0].options.map((o) => o.label))[0], "iOS, macOS"];
      const answerBlob = await encryptBlob(KEY, { requestId: "req-1", ts: 5, decision: "answer", answers });
      const { emitted } = await hold("AskUserQuestion", { questions: LONG_QUESTIONS }, {}, answerBlob);
      expect(emitted).toHaveLength(1);
      const updated = (JSON.parse(emitted[0]) as { hookSpecificOutput: { decision: { updatedInput: { answers: Record<string, string> } } } })
        .hookSpecificOutput.decision.updatedInput;
      expect(updated.answers).toEqual({
        [LONG_QUESTIONS[0].question]: LONG_QUESTIONS[0].options[0].label,
        [LONG_QUESTIONS[1].question]: "iOS, macOS",
      });
    });
  }
});

describe("openFullText — the binding the app mirrors", () => {
  const seal = (p: Record<string, unknown>) => encryptBlob(KEY, p);
  const ask = (what: FullTextKind, requestId?: string, sessionId = "sess-1") => ({ sessionId, what, requestId });

  test("a swapped body is rejected: another session, another hold, another field, no hold", async () => {
    const q = await seal({ sessionId: "sess-1", what: "permission-questions", requestId: "req-1", content: "[]x", complete: true });
    expect(await openFullText(KEY, q, ask("permission-questions", "req-1"))).toEqual({ content: "[]x", complete: true });
    expect(await openFullText(KEY, q, ask("permission-questions", "req-1", "sess-2"))).toBeNull();
    expect(await openFullText(KEY, q, ask("permission-questions", "req-2"))).toBeNull();
    expect(await openFullText(KEY, q, ask("permission-detail", "req-1"))).toBeNull();
    expect(await openFullText(KEY, q, ask("permission-questions"))).toBeNull();
    const unbound = await seal({ sessionId: "sess-1", what: "permission-detail", content: "ls", complete: true });
    expect(await openFullText(KEY, unbound, ask("permission-detail", "req-1"))).toBeNull();
    expect(await openFullText(new Uint8Array(32).fill(8) as Bytes, q, ask("permission-questions", "req-1"))).toBeNull();
  });

  test("every golden vector opens (or is refused) exactly as recorded", async () => {
    const key = new Uint8Array(Buffer.from(vectors.e2eKeyB64, "base64")) as Bytes;
    expect(vectors.cases.length).toBe(18);
    for (const v of vectors.cases) {
      const got = await openFullText(key, v.blob, {
        sessionId: v.ask.sessionId, what: v.ask.what as FullTextKind, requestId: v.ask.requestId ?? undefined,
      });
      expect({ name: v.name, got }).toEqual({ name: v.name, got: v.expect });
    }
    // the questions vector's content decodes with the blob's own question shape
    const q = vectors.cases[0].expect as { content: string };
    expect(Object.keys((JSON.parse(q.content) as object[])[0])).toEqual(["q", "h", "o", "d", "p"]);
  });
});

describe("Codex request_user_input carries the same marker and sealed pull", () => {
  test("a long Codex question: marker, no leak, sealed to the thread + hold, LAN tee", async () => {
    const teed: unknown[] = [];
    const { fn, calls } = fakeRelay();
    const request: CodexUserInputRequest = {
      identity: { connectionEpoch: 1, requestId: "rpc-7", threadId: "thread-1", turnId: "turn-1", itemId: "item-1" },
      questions: [{
        id: "scope", header: "Scope", question: `How much? ${"Context. ".repeat(40)}${MARKER}`, isOther: false, isSecret: false,
        options: [{ label: "Fast", description: "small" }, { label: "Thorough", description: "big" }],
      }],
      autoResolutionMs: null, receivedAtMs: 1_000,
    };
    const handle = startCodexRemoteInput(request, {
      config: { ...CONFIG, machineName: "Studio" }, fetchFn: fn,
      readRecordFn: async () => ({ pid: 1, machine: "Studio", label: "l", ts: 1_000, agent: "codex" }),
      randomUUID: () => "relay-1", now: () => 1_000, localApprovalsStateFn: async () => "on", sleep: async () => {},
      answerAppServer: async () => "sent", interruptAppServer: async () => "sent",
      writeHoldFn: async () => {}, clearHoldFn: async () => true, settleHoldRecordFn: async () => {},
      stampFullFn: async (...args: unknown[]) => { teed.push(args); },
    });
    await handle.completion;
    await new Promise((r) => setTimeout(r, 10)); // the park is fire-and-forget in the long-lived relay
    expectNoPlaintext(calls);
    expect((await decisionBlob(calls)).blob.permissionQuestionsTruncated).toBe(true);
    const posts = parked(calls);
    expect(posts.map((p) => [p.sessionId, p.what])).toEqual([["thread-1", "permission-questions"]]);
    const opened = await openFullText(KEY, posts[0].blob, { sessionId: "thread-1", what: "permission-questions", requestId: "relay-1" });
    expect((JSON.parse(opened!.content) as Array<{ q: string }>)[0].q).toBe(request.questions[0].question);
    expect(teed).toEqual([["thread-1", undefined, opened!.content, "relay-1"]]);
  });
});
