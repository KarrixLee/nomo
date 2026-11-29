import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { decryptBlob, encryptBlob } from "../core/crypto";
import type { Config } from "../core/shared";
import {
  buildPermissionDetail, buildPermissionQuestions, buildPermissionSummary, isQuestionTool,
  OPENCODE_QUESTION_TOOL, TRACE_PATH,
} from "../core/permission";
import type { PermissionHookDeps } from "../core/permission";
import {
  ocAnswers, ocDecisionRequest, ocGrantText, ocPost, ocReplyFor, ocResolvedRequestId, ocResolveOnRelay,
  ocTrace, runOcApproval,
} from "./approvals";
import type { OcDecisionRequest } from "./approvals";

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

/** One decision line as `runPermissionHook` emits it for the claude/opencode envelope (no `continue`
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
    expect(QUESTION.toolInput).toEqual({ questions: questionAsked.properties.questions });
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
    { question: "Color?", options: [{ label: "Red" }, { label: "Blue" }] },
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

  test("a question the shared filter skipped cannot shift the positions", () => {
    // usableQuestions drops an entry with no usable option, so the map has no key for it — the inner
    // array is empty and every later question stays at its own index.
    const withGap = [{ question: "no options", options: [] }, ...questions];
    expect(ocAnswers(withGap, { "Color?": "Red" })).toEqual([[], ["Red"], []]);
  });
});

// -------------------------------------------------------------------------------------------------
// THE LANDMINE. permission.ts's defaultTrace installs process-wide SIGTERM/SIGINT/SIGHUP/
// uncaughtException/unhandledRejection handlers that call process.exit(0). We run inside OPENCODE'S
// SERVER PROCESS, so letting that install would hijack the user's Ctrl-C and kill their editor on any
// unhandled rejection anywhere in OpenCode. These two tests are the guarantee that it never does.
// -------------------------------------------------------------------------------------------------

const SIGNALS = ["SIGTERM", "SIGINT", "SIGHUP", "uncaughtException", "unhandledRejection", "exit"] as const;
const listenerCounts = (): number[] => SIGNALS.map((s) => process.listenerCount(s));

const config: Config = {
  url: "https://w.test",
  pairingId: "pair-1",
  pcSecret: "secret-1",
  e2eKey: new Uint8Array(32).fill(7),
  machineName: "oc-test",
};

describe("no process handlers are ever installed", () => {
  test("every process-global seam of runPermissionHook is injected", async () => {
    let seen: PermissionHookDeps | undefined;
    let agent: string | undefined;
    await runOcApproval(PERMISSION, {
      config,
      serverUrl: "http://127.0.0.1:4396/",
      requestId: "req-1",
      delegate: async () => {},
      runHold: async (deps, a) => { seen = deps; agent = a; },
    });
    expect(agent).toBe("opencode");
    // trace → the signal handlers; readInput → the server's stdin; emit → its stdout; delegate →
    // runHook, which reads stdin. Any one of these left to its default is a hang or a hijack.
    expect(seen?.trace).toBeDefined();
    expect(seen?.readInput).toBeDefined();
    expect(seen?.emit).toBeDefined();
    expect(seen?.delegate).toBeDefined();
    // The grant text rides to the hold, which seals it as the card's `permissionGrant`.
    expect(seen?.grant).toBe("cmd:echo");
  });

  test("a hold that ends WITHOUT the phone's decision says so (paused, superseded, threw)", async () => {
    const base = { config, serverUrl: "http://127.0.0.1:4396/", requestId: "req-1", delegate: async () => {}, trace: () => {} };
    const none = { answered: false, granted: false };
    expect(await runOcApproval(PERMISSION, { ...base, runHold: async () => {} })).toEqual(none);
    expect(await runOcApproval(PERMISSION, { ...base, runHold: async () => { throw new Error("boom"); } })).toEqual(none);
  });

  // `granted` is what tells the caller whether the hold's own settle will write the row: no grant means
  // no marker, no settle, and a row nobody has painted.
  test("it reports whether the worker GRANTED the hold, separately from whether it was answered", async () => {
    // Granted, then retired unanswered (the user answered at the Mac → superseded).
    expect(await runOcApproval(PERMISSION, {
      config, serverUrl: "http://127.0.0.1:4396/", requestId: "req-g", delegate: async () => {}, trace: () => {},
      noHoldPath: join(tmpdir(), `nomo-oc-no-such-flag-${process.pid}`),
      fetchFn: (async (input: string | URL) => Response.json(
        String(input).endsWith("/v1/cc/decision") ? { hold: true } : { status: "superseded" },
      )) as unknown as typeof fetch,
    })).toEqual({ answered: false, granted: true });
  });

  test("a REAL end-to-end hold answers OpenCode and adds no listener to `process`", async () => {
    const before = listenerCounts();
    const calls: string[] = [];
    const answerBlob = await encryptBlob(config.e2eKey, { requestId: "req-2", decision: "allow_always" });
    const fetchFn = (async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push(`${init?.method ?? "GET"} ${url} ${init?.body ?? ""}`.trim());
      if (url.endsWith("/v1/cc/decision")) return Response.json({ hold: true });
      if (url.includes("/v1/cc/decision/")) return Response.json({ status: "answered", answerBlob });
      return new Response("true", { status: 200 });
    }) as unknown as typeof fetch;

    const answered = await runOcApproval(PERMISSION, {
      config,
      serverUrl: "http://127.0.0.1:4396/",
      cwd: "/tmp/oc-probe",
      requestId: "req-2",
      delegate: async () => { throw new Error("the no-hold path must not be taken here"); },
      noHoldPath: join(tmpdir(), `nomo-oc-no-such-flag-${process.pid}`),
      fetchFn,
      trace: () => {},
    });

    expect(listenerCounts()).toEqual(before);
    // the hold settled the record as working — the caller must not re-settle it
    expect(answered).toEqual({ answered: true, granted: true });
    // "Always allow" on the phone is `always` on the wire, on the verified reply route.
    expect(calls).toContain('POST http://127.0.0.1:4396/permission/per_01638472f0016YZI7giyZgEWE6/reply {"reply":"always"}');
  });
});

describe("ocTrace", () => {
  // TRACE_PATH lives under the preload's temp NOMO_CC_DIR, never the real ~/.config/cc-status.
  test("every line is tagged agent:\"opencode\" — an event's own `agent` key can never overwrite it", () => {
    ocTrace({ event: "probe-agent-tag", agent: false });
    const line = readFileSync(TRACE_PATH, "utf8").trim().split("\n").map((l) => JSON.parse(l) as { event?: string })
      .filter((l) => l.event === "probe-agent-tag").at(-1);
    expect(line).toMatchObject({ event: "probe-agent-tag", agent: "opencode" });
  });
});

describe("ocResolveOnRelay", () => {
  test("is the blob-free, PC-authenticated resolve that retires a cascaded sibling's card", async () => {
    const calls: { url: string; init?: RequestInit }[] = [];
    const fetchFn = (async (url: string, init?: RequestInit) => {
      calls.push({ url: String(url), init });
      return Response.json({ ok: true });
    }) as unknown as typeof fetch;
    await ocResolveOnRelay(config, "req-3", fetchFn);
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toBe("https://w.test/v1/cc/decision/resolve");
    expect(calls[0].init?.body).toBe(JSON.stringify({ requestId: "req-3" }));
    expect((calls[0].init?.headers as Record<string, string>)["x-cc-pairing"]).toBe("pair-1");
  });

  test("never throws — a dead worker just leaves the card to the liveness sweep", async () => {
    const fetchFn = (async () => { throw new Error("offline"); }) as unknown as typeof fetch;
    await expect(ocResolveOnRelay(config, "req-4", fetchFn)).resolves.toBeUndefined();
  });
});

describe("the question channel end to end", () => {
  /** Run a REAL hold whose phone answer is `answer`, and return every request it made. */
  const holdWith = async (request: OcDecisionRequest, phone: object): Promise<string[]> => {
    const calls: string[] = [];
    const answerBlob = await encryptBlob(config.e2eKey, { requestId: "req-q", ...phone });
    const fetchFn = (async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push(`${init?.method ?? "GET"} ${url} ${init?.body ?? ""}`.trim());
      if (url.endsWith("/v1/cc/decision")) return Response.json({ hold: true });
      if (url.includes("/v1/cc/decision/")) return Response.json({ status: "answered", answerBlob });
      return new Response("true", { status: 200 });
    }) as unknown as typeof fetch;
    await runOcApproval(request, {
      config,
      serverUrl: "http://127.0.0.1:4396/",
      requestId: "req-q",
      delegate: async () => { throw new Error("the no-hold path must not be taken here"); },
      noHoldPath: join(tmpdir(), `nomo-oc-no-such-flag-${process.pid}`),
      fetchFn,
      trace: () => {},
    });
    return calls;
  };

  test("the phone's pick round-trips to /question/{id}/reply as the option LABEL", async () => {
    const calls = await holdWith(QUESTION, { decision: "answer", answers: ["Red"] });
    expect(calls).toContain('POST http://127.0.0.1:4396/question/que_016b7c88d001ZIN6ErBshl1OuW/reply {"answers":[["Red"]]}');
  });

  test("a deny dismisses the question — and it is turn-ending, so it is the only thing we send", async () => {
    const calls = await holdWith(QUESTION, { decision: "deny" });
    const toOpenCode = calls.filter((c) => c.includes("127.0.0.1:4396"));
    expect(toOpenCode).toEqual(["POST http://127.0.0.1:4396/question/que_016b7c88d001ZIN6ErBshl1OuW/reject"]);
    // NEVER an abort: /reject returns 200 immediately and OpenCode goes idle on its own.
    expect(calls.some((c) => c.includes("/abort"))).toBe(false);
  });

  test("a bare allow on a question is released — the user answers at the Mac, we send nothing", async () => {
    const calls = await holdWith(QUESTION, { decision: "allow" });
    expect(calls.some((c) => c.includes("127.0.0.1:4396"))).toBe(false);
  });
});

describe("an unmapped permission still names its target on the card", () => {
  /** Run a real hold and open the sealed decisionPending frame it POSTed — the exact bytes the phone
   *  decrypts, so this asserts what the user actually sees, not an intermediate. */
  const sealedFrame = async (request: OcDecisionRequest): Promise<Record<string, unknown>> => {
    let blob = "";
    const answerBlob = await encryptBlob(config.e2eKey, { requestId: "req-d", decision: "allow" });
    const fetchFn = (async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/v1/cc/decision")) {
        blob = (JSON.parse(String(init?.body)) as { blob: string }).blob;
        return Response.json({ hold: true });
      }
      if (url.includes("/v1/cc/decision/")) return Response.json({ status: "answered", answerBlob });
      return new Response("true", { status: 200 });
    }) as unknown as typeof fetch;
    await runOcApproval(request, {
      config,
      serverUrl: "http://127.0.0.1:4396/",
      requestId: "req-d",
      delegate: async () => { throw new Error("the no-hold path must not be taken here"); },
      noHoldPath: join(tmpdir(), `nomo-oc-no-such-flag-${process.pid}`),
      fetchFn,
      trace: () => {},
    });
    return await decryptBlob(config.e2eKey, blob) as Record<string, unknown>;
  };

  test("external_directory ships the PATH the Allow would grant", async () => {
    const frame = await sealedFrame(ocDecisionRequest({
      type: "permission.asked",
      properties: {
        id: "per_ext", sessionID: SESSION, permission: "external_directory",
        patterns: ["/Users/x/secrets"], metadata: {},
      },
    })!);
    expect(frame.permissionToolName).toBe("external_directory");
    expect(frame.permissionDetail).toBe("/Users/x/secrets");
  });

  test("a mapped permission is byte-identical to before — detail still comes from tool_input", async () => {
    const frame = await sealedFrame(PERMISSION);
    expect(frame.permissionToolName).toBe("shell");
    expect(frame.permissionDetail).toBe("echo hello");
  });

  test("no patterns → the key is OMITTED, like every other empty optional blob field", async () => {
    const frame = await sealedFrame(ocDecisionRequest({
      type: "permission.asked",
      properties: { id: "per_dl", sessionID: SESSION, permission: "doom_loop", patterns: [], metadata: {} },
    })!);
    expect(frame.permissionToolName).toBe("doom_loop");
    expect(frame).not.toHaveProperty("permissionDetail");
  });
});

describe("the pinned cross-repo tool-name contract", () => {
  test("`question` reaches the shared question machinery, exactly as `AskUserQuestion` does", () => {
    // The phone's card summary is the FIRST question's text, not the bare tool name…
    expect(buildPermissionSummary(OPENCODE_QUESTION_TOOL, QUESTION.toolInput)).toBe("Pick a color");
    // …the option list rides in permissionQuestions with its labels intact…
    expect(buildPermissionQuestions(QUESTION.toolInput)[0]).toMatchObject({ q: "Pick a color", o: ["Red", "Blue"] });
    // …and permissionDetail stays deliberately empty so it cannot compete for the blob's budget.
    expect(buildPermissionDetail(OPENCODE_QUESTION_TOOL, QUESTION.toolInput)).toBe("");
    expect(isQuestionTool(OPENCODE_QUESTION_TOOL)).toBe(true);
  });

  test("a permission frame is unaffected — it still carries OpenCode's own permission name", () => {
    expect(PERMISSION.toolName).toBe("shell"); // `bash`, mapped onto the card that reads `command`
    expect(isQuestionTool(PERMISSION.toolName)).toBe(false);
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
    const post = ocPost(fake.client, "http://localhost:4096/", (async () => { fetched++; return new Response(""); }) as unknown as typeof fetch);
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
    const fetchFn = (async (u: string | URL, i?: RequestInit) => {
      calls.push(`${i?.method} ${String(u)}`); return new Response("true", { status: 200 });
    }) as unknown as typeof fetch;
    // `{}` and a client with no `_client` are both "no seam" — neither may silently no-op.
    for (const client of [undefined, {}, { session: {} }]) {
      expect(await ocPost(client, "http://127.0.0.1:4396/", fetchFn)!({ path: "permission/per_x/reply", body: { reply: "once" } }))
        .toEqual({ via: "url", status: 200 });
    }
    expect(calls).toEqual(Array(3).fill("POST http://127.0.0.1:4396/permission/per_x/reply"));
  });

  test("no client and no serverUrl is NO transport — never a fetch at a made-up origin", () => {
    expect(ocPost(undefined, undefined)).toBeUndefined();
    expect(ocPost({}, "")).toBeUndefined();
  });

  test("a REAL hold with a client replies through it, and traces `via:\"client\"`", async () => {
    const fake = fakeClient();
    const traced: Record<string, unknown>[] = [];
    const answerBlob = await encryptBlob(config.e2eKey, { requestId: "req-tui", decision: "deny" });
    const fetchFn = (async (input: string | URL) => {
      const url = String(input);
      if (url.endsWith("/v1/cc/decision")) return Response.json({ hold: true });
      if (url.includes("/v1/cc/decision/")) return Response.json({ status: "answered", answerBlob });
      throw new Error("connection refused"); // localhost:4096 — nothing is listening under the TUI
    }) as unknown as typeof fetch;

    await runOcApproval(PERMISSION, {
      config,
      client: fake.client,
      serverUrl: "http://localhost:4096/", // the lie OpenCode hands every TUI plugin
      requestId: "req-tui",
      delegate: async () => { throw new Error("the no-hold path must not be taken here"); },
      noHoldPath: join(tmpdir(), `nomo-oc-no-such-flag-${process.pid}`),
      fetchFn,
      trace: (e) => traced.push(e as Record<string, unknown>),
    });

    expect(fake.calls).toEqual([{ url: "/permission/per_01638472f0016YZI7giyZgEWE6/reply", body: { reply: "reject" } }]);
    const replied = traced.find((e) => e.event === "oc-replied");
    expect(replied).toMatchObject({ via: "client", status: 200 });
  });
});
