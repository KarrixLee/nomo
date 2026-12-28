import { describe, expect, test } from "bun:test";
import type { Bridge, HoldReply, HoldRequest } from "./bridge";
import {
  ocAnswers, ocDecisionRequest, ocGrantText, ocPost, ocReplyFor, ocResolvedRequestId, OPENCODE_QUESTION_TOOL, runOcApproval,
} from "./approvals";
import type { OcDecisionRequest, UrlPoster } from "./approvals";

// -------------------------------------------------------------------------------------------------
// THE FIXTURES ARE REAL. Every payload below is an unmodified capture from a live `opencode serve`
// 1.18.15 SSE stream / plugin `event` hook (the permission probe and the questions+todos probe).
// -------------------------------------------------------------------------------------------------

const SESSION = "ses_fe9c7c13fffeLuB2yMpkVjwaMo";

const permissionAsked = {
  id: "evt_01638472f002haIrGvstkxdhA8",
  type: "permission.asked",
  properties: {
    id: "per_01638472f0016YZI7giyZgEWE6",
    sessionID: SESSION,
    permission: "bash",
    patterns: ["echo hello"],
    metadata: { command: "echo hello" },
    always: ["echo *"],
    tool: { messageID: "msg_016383f33001Wbg3U2QpZebfF0", callID: "call-511c7357" },
  },
};

const questionAsked = {
  id: "evt_016b7c88e001xNAJMNxOuVAOmk",
  type: "question.asked",
  properties: {
    id: "que_016b7c88d001ZIN6ErBshl1OuW",
    sessionID: SESSION,
    questions: [{
      question: "Pick a color",
      header: "Color",
      options: [{ label: "Red", description: "" }, { label: "Blue", description: "" }],
      multiple: false,
    }],
    tool: { messageID: "msg_016b7a3950017CpMb9O7Ly5RzG", callID: "call-a41e68b2" },
  },
};

/** One decision line as the engine's hold emits it for the claude/opencode envelope (no `continue`
 *  wrapper — that is Codex's shape only). */
const line = (decision: object): string =>
  JSON.stringify({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision } });

const PERMISSION: OcDecisionRequest = ocDecisionRequest(permissionAsked)!;
const QUESTION: OcDecisionRequest = ocDecisionRequest(questionAsked)!;

describe("ocDecisionRequest", () => {
  test("permission.asked maps onto the card the phone already knows how to draw", () => {
    expect(PERMISSION).toEqual({
      kind: "permission",
      id: "per_01638472f0016YZI7giyZgEWE6",
      sessionID: SESSION,
      // `shell` is the tool name buildPermissionSummary/buildPermissionDetail read `command` from.
      toolName: "shell",
      toolInput: { command: "echo hello" },
      // The captured `always: ["echo *"]` — what an `always` reply really approves.
      grant: "cmd:echo",
    });
  });

  test("the mapped permissions carry their own useful field, and the rest keep their own name", () => {
    const ask = (permission: string, patterns: string[], metadata: object) => ocDecisionRequest({
      type: "permission.asked",
      properties: { id: "per_x", sessionID: SESSION, permission, patterns, metadata },
    });
    expect(ask("edit", ["src/a.ts"], { filepath: "src/a.ts" }))
      .toMatchObject({ toolName: "Edit", toolInput: { file_path: "src/a.ts" } });
    expect(ask("webfetch", ["https://x.test/a"], { url: "https://x.test/a" }))
      .toMatchObject({ toolName: "WebFetch", toolInput: { url: "https://x.test/a" } });
    expect(ask("websearch", ["bun test"], { query: "bun test" }))
      .toMatchObject({ toolName: "WebSearch", toolInput: { query: "bun test" } });
    // Metadata missing → `patterns` is the fallback, because it is the one field every ask carries.
    expect(ask("bash", ["rm -rf /tmp/x"], {}))
      .toMatchObject({ toolName: "shell", toolInput: { command: "rm -rf /tmp/x" } });
    // An UNMAPPED permission keeps its own name (the shared summary switch has no arm for it) but its
    // `patterns` still reach the card, as the detail line.
    expect(ask("grep", ["TODO"], { pattern: "TODO" }))
      .toEqual({ kind: "permission", id: "per_x", sessionID: SESSION, toolName: "grep", toolInput: {}, detail: "TODO", grant: "" });
    // The one that matters: an `external_directory` Allow grants THIS path, so the path must be on the
    // card. Multiple patterns join like the bash arm's own join.
    expect(ask("external_directory", ["/Users/x/secrets", "/etc"], {}))
      .toMatchObject({ toolName: "external_directory", detail: "/Users/x/secrets /etc" });
    // No patterns → no key at all, so the card degrades to the bare name exactly as it used to.
    expect(ask("doom_loop", [], {})).not.toHaveProperty("detail");
    expect(ask("skill", ["", "  "], {})).not.toHaveProperty("detail");
    expect(ocDecisionRequest({ type: "permission.asked", properties: { id: "per_x", sessionID: SESSION, permission: "task" } }))
      .not.toHaveProperty("detail");
    // A MAPPED permission is untouched — its detail is still derived from tool_input downstream.
    expect(ask("bash", ["echo hi"], {})).not.toHaveProperty("detail");
  });

  test("question.asked becomes an AskUserQuestion-shaped card, questions verbatim", () => {
    expect(QUESTION.kind).toBe("question");
    expect(QUESTION.id).toBe("que_016b7c88d001ZIN6ErBshl1OuW");
    // PINNED CROSS-REPO CONTRACT: the literal string `question`, matched verbatim by iOS's
    // CCEnvelopeCrypto.opencodeToolName. One character off and the phone shows Allow/Deny with no
    // options and no Dismiss warning.
    expect(QUESTION.toolName).toBe("question");
    // The shape is field-for-field what usableQuestions/answerLine parse — no translation at all.
    expect(QUESTION.toolInput).toEqual({ questions: questionAsked.properties.questions.map((q) => ({ ...q, isOther: true })) });
  });

  test("a multi-pick question is one on the card too, unless a label's comma would make the answer unclear", () => {
    const multi = (labels: string[]) => (ocDecisionRequest({ type: "question.asked", properties: {
      id: "que_x", sessionID: SESSION, questions: [{ question: "Which?", multiple: true, options: labels.map((label) => ({ label })) }],
    } })!.toolInput.questions as Record<string, unknown>[])[0]!.multiSelect;
    expect(multi(["A", "B"])).toBe(true);
    expect(multi(["A, really", "B"])).toBeUndefined();
  });

  test("nothing else is a decision", () => {
    // v2 is DISPROVED for 1.18.15's SSE surface — the live server emits v1. Consuming both would
    // double-hold every prompt the day a build starts emitting the durable form.
    expect(ocDecisionRequest({ type: "question.v2.asked", properties: { id: "que_x", sessionID: SESSION, questions: [{}] } })).toBeNull();
    expect(ocDecisionRequest({ type: "permission.replied", properties: { requestID: "per_x", sessionID: SESSION } })).toBeNull();
    expect(ocDecisionRequest({ type: "session.idle", properties: { sessionID: SESSION } })).toBeNull();
    expect(ocDecisionRequest({ type: "question.asked", properties: { id: "que_x", sessionID: SESSION, questions: [] } })).toBeNull();
    expect(ocDecisionRequest(null)).toBeNull();
  });
});

describe("ocGrantText — what an `always` reply approves (until OpenCode restarts)", () => {
  const HOME = "/Users/me";
  test("bash: one or more arity prefixes", () => {
    expect(ocGrantText("bash", ["git status *"], HOME)).toBe("cmd:git status");
    expect(ocGrantText("bash", ["git status *", "bun test *"], HOME)).toBe("cmd:git status\ncmd:bun test");
  });
  test("\"*\" approves every request of that permission", () => {
    expect(ocGrantText("edit", ["*"], HOME)).toBe("edits");
    expect(ocGrantText("read", ["*"], HOME)).toBe("reads");
    expect(ocGrantText("webfetch", ["*"], HOME)).toBe("fetches");
    expect(ocGrantText("websearch", ["*"], HOME)).toBe("searches");
    expect(ocGrantText("bash", ["*"], HOME)).toBe("commands");
    expect(ocGrantText("mcp__srv__do_it", ["*"], HOME)).toBe("tool:mcp__srv__do_it");
  });
  test("external_directory: the folder glob", () => {
    expect(ocGrantText("external_directory", ["/Users/me/other/*"], HOME)).toBe("dir:~/other");
    expect(ocGrantText("external_directory", ["/a/*", "/b/*"], HOME)).toBe("dirs:2");
  });
  test("no always patterns → \"\" (the reply approves this request only)", () => {
    expect(ocGrantText("bash", [], HOME)).toBe("");
  });
  test("any other pattern list is an honest, unnamed \"similar\"", () => {
    expect(ocGrantText("skill", ["deploy"], HOME)).toBe("similar");
  });
});

describe("ocResolvedRequestId", () => {
  test("reads requestID — NOT id — on all three resolution events", () => {
    expect(ocResolvedRequestId({ type: "permission.replied", properties: { sessionID: SESSION, requestID: "per_a", reply: "reject" } })).toBe("per_a");
    expect(ocResolvedRequestId({ type: "question.replied", properties: { sessionID: SESSION, requestID: "que_a", answers: [["Red"]] } })).toBe("que_a");
    expect(ocResolvedRequestId({ type: "question.rejected", properties: { sessionID: SESSION, requestID: "que_b" } })).toBe("que_b");
  });

  test("an asked event's `id` is never mistaken for a resolution", () => {
    expect(ocResolvedRequestId(permissionAsked)).toBeNull();
    expect(ocResolvedRequestId(questionAsked)).toBeNull();
  });
});

describe("ocReplyFor — permissions", () => {
  test("deny → reject", () => {
    expect(ocReplyFor(PERMISSION, line({ behavior: "deny", message: "Denied from phone" })))
      .toEqual({ path: "permission/per_01638472f0016YZI7giyZgEWE6/reply", body: { reply: "reject" } });
  });

  test("bare allow → once", () => {
    expect(ocReplyFor(PERMISSION, line({ behavior: "allow" })))
      .toEqual({ path: "permission/per_01638472f0016YZI7giyZgEWE6/reply", body: { reply: "once" } });
  });

  test("allow + updatedPermissions → always", () => {
    const decision = {
      behavior: "allow",
      updatedPermissions: [{ type: "addRules", rules: [{ toolName: "shell" }], behavior: "allow", destination: "session" }],
    };
    expect(ocReplyFor(PERMISSION, line(decision)))
      .toEqual({ path: "permission/per_01638472f0016YZI7giyZgEWE6/reply", body: { reply: "always" } });
  });

  test("no line — released, expired, gave up, fail-open — sends NOTHING", () => {
    expect(ocReplyFor(PERMISSION, undefined)).toBeNull();
    expect(ocReplyFor(PERMISSION, "not json")).toBeNull();
    expect(ocReplyFor(PERMISSION, JSON.stringify({ hookSpecificOutput: {} }))).toBeNull();
  });
});

describe("ocReplyFor — questions", () => {
  test("deny → the dedicated /reject route, NEVER /session/{id}/abort", () => {
    const reply = ocReplyFor(QUESTION, line({ behavior: "deny", message: "Denied from phone" }));
    expect(reply).toEqual({ path: "question/que_016b7c88d001ZIN6ErBshl1OuW/reject" });
    expect(reply?.body).toBeUndefined(); // the reject route takes no body
  });

  test("an answer → {answers:[[label]]}, the LABEL verbatim, not an index", () => {
    const decision = { behavior: "allow", updatedInput: { questions: questionAsked.properties.questions, answers: { "Pick a color": "Red" } } };
    expect(ocReplyFor(QUESTION, line(decision)))
      .toEqual({ path: "question/que_016b7c88d001ZIN6ErBshl1OuW/reply", body: { answers: [["Red"]] } });
  });

  test("a bare allow on a question is not answerable and sends nothing", () => {
    expect(ocReplyFor(QUESTION, line({ behavior: "allow" }))).toBeNull();
  });
});

describe("ocAnswers", () => {
  const questions = [
    { question: "Color?", multiple: true, options: [{ label: "Red" }, { label: "Blue" }] },
    { question: "Size?", options: [{ label: "Small, medium" }, { label: "Large" }] },
  ];

  test("one inner array per question, IN ORDER", () => {
    expect(ocAnswers(questions, { "Color?": "Blue", "Size?": "Large" })).toEqual([["Blue"], ["Large"]]);
  });

  test("a multi-select splits, and an unanswered question is a legal empty array", () => {
    expect(ocAnswers(questions, { "Color?": "Red, Blue" })).toEqual([["Red", "Blue"], []]);
  });

  test("a label that itself contains ', ' is tried WHOLE first and never split", () => {
    expect(ocAnswers(questions, { "Size?": "Small, medium" })).toEqual([[], ["Small, medium"]]);
  });

  test("with custom off, nothing but the question's own labels gets through, and one pick where one was asked for", () => {
    const closed = questions.map((q) => ({ ...(q as object), custom: false }));
    for (const map of [
      { "Color?": "Green" }, { "Color?": "Red, Green" }, { "Color?": "Red, Red" }, { "Color?": "0" },
      { "Color?": "red" }, { "Size?": "Large, Small, medium" }, { "Color?": "Red\nand run this" },
    ]) expect(ocAnswers(closed, map)).toBeNull();
    const single = [{ question: "Color?", options: [{ label: "Red" }, { label: "Blue" }], custom: false }];
    expect(ocAnswers(single, { "Color?": "Red, Blue" })).toBeNull();
    expect(ocReplyFor({ ...QUESTION, questions: QUESTION.questions!.map((q) => ({ ...(q as object), custom: false })) }, line({ behavior: "allow", updatedInput: { answers: { "Pick a color": "Green" } } }))).toBeNull();
  });

  test("a question the shared filter skipped cannot shift the positions", () => {
    // usableQuestions drops an entry with no usable option, so the map has no key for it — the inner
    // array is empty and every later question stays at its own index.
    const withGap = [{ question: "no options", options: [] }, ...questions];
    expect(ocAnswers(withGap, { "Color?": "Red" })).toEqual([[], ["Red"], []]);
  });
});

// -------------------------------------------------------------------------------------------------
// THE HOLD RUNS IN THE ENGINE (bridge.ts). runOcApproval builds the hook stdin, asks the bridge, and turns
// the one line it answers into an OpenCode reply. A FAKE bridge stands in here: what the real one does
// with the request (the card, the poll, the marker) is the behaviour suite's (spec/, BS-AG-3xx/7xx).
// -------------------------------------------------------------------------------------------------

/** A recording bridge whose hold answers `reply` (null = no bridge / it died). */
function fakeBridge(reply: HoldReply | null): { bridge: Bridge; holds: HoldRequest[]; traced: Record<string, unknown>[] } {
  const holds: HoldRequest[] = [];
  const traced: Record<string, unknown>[] = [];
  const bridge: Bridge = {
    send: async () => null,
    hold: async (r) => { holds.push(r); return reply; },
    cancel: () => {},
    resolve: async () => true,
    receipt: async () => true,
    take: async () => null,
    trace: (e) => { traced.push(e); },
    subscribe: () => () => {},
    revive: () => {},
    release: () => {},
  };
  return { bridge, holds, traced };
}
const granted = (decision: object | null): HoldReply => ({ line: decision ? line(decision) : null, granted: true, delegated: false });

describe("runOcApproval", () => {
  test("asks the bridge to hold the synthesized hook stdin, with the grant and the request id", async () => {
    const { bridge, holds } = fakeBridge(granted(null));
    await runOcApproval(PERMISSION, { bridge, serverUrl: "http://127.0.0.1:4396/", cwd: "/tmp/oc-probe", requestId: "req-1" });
    expect(holds).toEqual([{
      requestId: "req-1",
      input: JSON.stringify({
        session_id: SESSION, cwd: "/tmp/oc-probe", hook_event_name: "PermissionRequest", tool_name: "shell", tool_input: { command: "echo hello" },
      }),
      // The grant text rides to the hold, which seals it as the card's `permissionGrant`.
      grant: "cmd:echo",
    }]);
  });

  test("a hold that ends WITHOUT the phone's decision says so (released, superseded, no bridge)", async () => {
    expect(await runOcApproval(PERMISSION, { bridge: fakeBridge(granted(null)).bridge, requestId: "r" }))
      .toEqual({ answered: false, granted: true, delegated: false });
    expect(await runOcApproval(PERMISSION, { bridge: fakeBridge(null).bridge, requestId: "r" }))
      .toEqual({ answered: false, granted: false, delegated: false });
    expect(await runOcApproval(PERMISSION, { bridge: fakeBridge({ line: null, granted: false, delegated: true }).bridge, requestId: "r" }))
      .toEqual({ answered: false, granted: false, delegated: true });
  });

  test("an answered hold replies to OpenCode on the verified route and traces it through the bridge", async () => {
    const posted: string[] = [];
    const postFn: UrlPoster = async (url, body) => { posted.push(`${url} ${JSON.stringify(body)}`); return 200; };
    const { bridge, traced } = fakeBridge(granted({ behavior: "allow", updatedPermissions: [{ type: "addRules" }] }));
    const result = await runOcApproval(PERMISSION, { bridge, serverUrl: "http://127.0.0.1:4396/", requestId: "req-2", postFn });
    expect(result).toEqual({ answered: true, granted: true, delegated: false });
    // "Always allow" on the phone is `always` on the wire.
    expect(posted).toEqual(['http://127.0.0.1:4396/permission/per_01638472f0016YZI7giyZgEWE6/reply {"reply":"always"}']);
    expect(traced).toEqual([{ event: "oc-replied", kind: "permission", id: PERMISSION.id, path: `permission/${PERMISSION.id}/reply`, via: "url", status: 200 }]);
  });

  test("a 2.x request carries its project grant and the caller's controls as the card's extra keys", async () => {
    const v2 = ocDecisionRequest({ type: "permission.asked", properties: { id: "per_v2", sessionID: SESSION, permission: "bash", patterns: ["ls"], metadata: { command: "ls" }, always: [], save: ["ls *"] } })!;
    const { bridge, holds } = fakeBridge(granted(null));
    await runOcApproval(v2, { bridge, requestId: "r", cardExtra: { controls: ["reply"] } });
    expect(holds[0]!.cardExtra).toEqual({ permissionProjectGrant: "cmd:ls", controls: ["reply"] });
    expect(holds[0]!.grant).toBe("");
  });

  test("an unmapped permission sends its patterns as the card's detail; a mapped one sends none", async () => {
    const ext = ocDecisionRequest({ type: "permission.asked", properties: { id: "per_ext", sessionID: SESSION, permission: "external_directory", patterns: ["/Users/x/secrets"], metadata: {} } })!;
    const { bridge, holds } = fakeBridge(granted(null));
    await runOcApproval(ext, { bridge, requestId: "r" });
    await runOcApproval(PERMISSION, { bridge, requestId: "r2" });
    expect(holds.map((h) => h.detail)).toEqual(["/Users/x/secrets", undefined]);
  });
});

describe("the question channel end to end", () => {
  /** Run a hold the phone answered with `decision` (as the engine's line), and return what reached OpenCode. */
  const holdWith = async (request: OcDecisionRequest, decision: object): Promise<string[]> => {
    const posted: string[] = [];
    const postFn: UrlPoster = async (url, body) => { posted.push(`POST ${url}${body === undefined ? "" : ` ${JSON.stringify(body)}`}`); return 200; };
    await runOcApproval(request, { bridge: fakeBridge(granted(decision)).bridge, serverUrl: "http://127.0.0.1:4396/", requestId: "req-q", postFn });
    return posted;
  };

  test("the phone's pick round-trips to /question/{id}/reply as the option LABEL", async () => {
    const calls = await holdWith(QUESTION, { behavior: "allow", updatedInput: { answers: { "Pick a color": "Red" } } });
    expect(calls).toEqual(['POST http://127.0.0.1:4396/question/que_016b7c88d001ZIN6ErBshl1OuW/reply {"answers":[["Red"]]}']);
  });

  test("a deny dismisses the question — and it is turn-ending, so it is the only thing we send", async () => {
    // NEVER an abort: /reject returns 200 immediately and OpenCode goes idle on its own.
    expect(await holdWith(QUESTION, { behavior: "deny", message: "Denied from phone" }))
      .toEqual(["POST http://127.0.0.1:4396/question/que_016b7c88d001ZIN6ErBshl1OuW/reject"]);
  });

  test("a bare allow on a question is released — the user answers at the Mac, we send nothing", async () => {
    expect(await holdWith(QUESTION, { behavior: "allow" })).toEqual([]);
  });
});

describe("the pinned cross-repo tool-name contract", () => {
  // The card the engine builds from it (summary = the first question, options in permissionQuestions, no
  // detail) is pinned by the behaviour suite (BS-AG-372); here: the plugin hands it the literal spelling.
  test("a question is the LITERAL tool `question`, its questions verbatim", () => {
    expect(OPENCODE_QUESTION_TOOL).toBe("question");
    expect(QUESTION.toolName).toBe("question");
    expect(QUESTION.toolInput).toEqual({ questions: questionAsked.properties.questions.map((q) => ({ ...q, isOther: true })) });
  });

  test("a permission frame is unaffected — it still carries OpenCode's own permission name", () => {
    expect(PERMISSION.toolName).toBe("shell"); // `bash`, mapped onto the card that reads `command`
  });
});

describe("the reject cascade", () => {
  /** OpenCode's `Permission.reply` publishes a `Replied` event for the primary AND, on `reject`, for
   *  EVERY other pending permission in that session (and on `always`, for every sibling the new rule now
   *  covers) — verified in the 1.18.15 bundle. So a cascaded sibling is retired by the ordinary
   *  replied-event path and needs no bespoke cascade bookkeeping. */
  test("each cascaded sibling arrives as its own permission.replied and is resolvable by id", () => {
    const cascade = ["per_primary", "per_sibling_a", "per_sibling_b"].map((requestID) => ({
      type: "permission.replied",
      properties: { sessionID: SESSION, requestID, reply: "reject" },
    }));
    expect(cascade.map(ocResolvedRequestId)).toEqual(["per_primary", "per_sibling_a", "per_sibling_b"]);
  });
});

// -------------------------------------------------------------------------------------------------
// THE TUI REGRESSION. `input.serverUrl` is a FABRICATED `http://localhost:4096` whenever OpenCode has
// no TCP listener — which is every TUI session, i.e. nearly every session. Replying over it threw, so
// no phone answer ever reached the primary configuration (trace: `oc-replied … status:0`). The reply
// MUST go through `input.client`, whose fetch is wired to the in-process app handler.
// -------------------------------------------------------------------------------------------------

/** The shape `createOpencodeClient` really returns: an `OpencodeClient` whose generated namespaces all
 *  dispatch through the hey-api client hanging off `_client` (verified against @opencode-ai/sdk). */
const fakeClient = (status = 200) => {
  const calls: { url: string; body?: unknown }[] = [];
  return {
    calls,
    client: {
      session: {}, // no reply method — and there is no `permission` namespace at all
      _client: {
        post: async (o: { url: string; body?: unknown }) => {
          calls.push(o);
          return { data: true, response: new Response("true", { status }) };
        },
      },
    },
  };
};

describe("the reply transport (TUI regression)", () => {
  test("`client` wins: the serverUrl fetch is NOT taken when a client seam exists", async () => {
    const fake = fakeClient();
    let fetched = 0;
    const post = ocPost(fake.client, "http://localhost:4096/", async () => { fetched++; return 200; });
    expect(await post!({ path: "permission/per_x/reply", body: { reply: "once" } }))
      .toEqual({ via: "client", status: 200 });
    expect(fetched).toBe(0);
    expect(fake.calls).toEqual([{ url: "/permission/per_x/reply", body: { reply: "once" } }]);
  });

  test("a bodyless reject stays bodyless through the client (the /question/{id}/reject route)", async () => {
    const fake = fakeClient();
    await ocPost(fake.client, undefined)!({ path: "question/que_x/reject" });
    expect(fake.calls).toEqual([{ url: "/question/que_x/reject" }]);
    expect("body" in fake.calls[0]).toBe(false);
  });

  test("an HTTP failure is a real status, not the thrown-transport 0", async () => {
    const fake = fakeClient(404);
    expect(await ocPost(fake.client, undefined)!({ path: "permission/per_x/reply", body: {} }))
      .toEqual({ via: "client", status: 404 });
  });

  test("a client that returns no Response throws rather than reporting a silent success", async () => {
    const client = { _client: { post: async () => ({ data: undefined }) } };
    await expect(ocPost(client, undefined)!({ path: "permission/per_x/reply" })).rejects.toThrow();
  });

  test("no client seam falls back to serverUrl — `opencode serve` still works", async () => {
    const calls: string[] = [];
    const postFn: UrlPoster = async (u) => { calls.push(`POST ${String(u)}`); return 200; };
    // `{}` and a client with no `_client` are both "no seam" — neither may silently no-op.
    for (const client of [undefined, {}, { session: {} }]) {
      expect(await ocPost(client, "http://127.0.0.1:4396/", postFn)!({ path: "permission/per_x/reply", body: { reply: "once" } }))
        .toEqual({ via: "url", status: 200 });
    }
    expect(calls).toEqual(Array(3).fill("POST http://127.0.0.1:4396/permission/per_x/reply"));
  });

  test("no client and no serverUrl is NO transport — never a fetch at a made-up origin", () => {
    expect(ocPost(undefined, undefined)).toBeUndefined();
    expect(ocPost({}, "")).toBeUndefined();
  });

  test("a hold with a client replies through it, and traces `via:\"client\"`", async () => {
    const fake = fakeClient();
    const { bridge, traced } = fakeBridge(granted({ behavior: "deny", message: "Denied from phone" }));
    await runOcApproval(PERMISSION, {
      bridge,
      client: fake.client,
      serverUrl: "http://localhost:4096/", // the lie OpenCode hands every TUI plugin
      requestId: "req-tui",
      postFn: async () => { throw new Error("connection refused"); }, // localhost:4096 — nothing is listening under the TUI
    });

    expect(fake.calls).toEqual([{ url: "/permission/per_01638472f0016YZI7giyZgEWE6/reply", body: { reply: "reject" } }]);
    const replied = traced.find((e) => e.event === "oc-replied");
    expect(replied).toMatchObject({ via: "client", status: 200 });
  });

  test("the serverUrl fallback is a real HTTP POST: JSON body with its content type, bodyless reject without one", async () => {
    const got: { path: string; type: string | null; body: string }[] = [];
    const server = Bun.serve({ port: 0, hostname: "127.0.0.1", async fetch(req) {
      got.push({ path: `${req.method} ${new URL(req.url).pathname}`, type: req.headers.get("content-type"), body: await req.text() });
      return new Response("true", { status: 200 });
    } });
    try {
      const post = ocPost(undefined, `http://127.0.0.1:${server.port}/`)!;
      expect(await post({ path: "permission/per_x/reply", body: { reply: "once" } })).toEqual({ via: "url", status: 200 });
      expect(await post({ path: "question/que_x/reject" })).toEqual({ via: "url", status: 200 });
      expect(got).toEqual([
        { path: "POST /permission/per_x/reply", type: "application/json", body: '{"reply":"once"}' },
        { path: "POST /question/que_x/reject", type: null, body: "" },
      ]);
    } finally {
      server.stop(true);
    }
  });
});

describe("typed answers", () => {
  const options = [{ label: "Red" }, { label: "Blue" }];
  const one = [{ question: "Color?", options }];
  const many = [{ question: "Color?", options, multiple: true }];

  test("a typed answer passes where the question takes the user's own words", () => {
    expect(ocAnswers(one, { "Color?": "" }, { "Color?": "teal, like the sea" })).toEqual([["teal, like the sea"]]);
  });

  test("on a multi-pick, typed text is one answer of its own, never read as picks", () => {
    expect(ocAnswers(many, { "Color?": "" }, { "Color?": "Blue, but darker" })).toEqual([["Blue, but darker"]]);
    expect(ocAnswers(many, { "Color?": "Red" }, { "Color?": "Red, but darker" })).toEqual([["Red", "Red, but darker"]]);
    expect(ocAnswers(many, { "Color?": "Red" }, { "Color?": "Red" })).toEqual([["Red"]]);
  });

  test("custom: false keeps to the question's own options", () => {
    expect(ocAnswers([{ ...one[0], custom: false }], { "Color?": "" }, { "Color?": "teal" })).toBeNull();
    expect(ocAnswers([{ ...many[0], custom: false }], { "Color?": "Red" }, { "Color?": "teal" })).toBeNull();
    expect(ocAnswers(one, { "Color?": "teal" })).toBeNull();
  });
});
