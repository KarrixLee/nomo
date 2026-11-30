// HD: decision lines on stdout — what each phone answer becomes, byte for byte, and when the hook must
// print nothing at all.
import { expect } from "bun:test";
import { crypto, spec, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };

const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});

/** A Codex turn whose rollout names a person as reviewer, so codex-permission holds. */
function codexInput(sb: Sandbox): Record<string, unknown> {
  const transcript_path = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1" } },
    { type: "turn_context", payload: { turn_id: "t1", approval_policy: "untrusted" } },
  ]);
  return bashInput(sb, { session_id: "c1", turn_id: "t1", transcript_path });
}

/** Hold, answer from the phone, and return what the hook printed. */
async function answered(sb: Sandbox, stdin: unknown, answer: { decision: string; [k: string]: unknown }, entry = "cc-permission") {
  const count = sb.relay.find("POST /v1/cc/decision").length + 1;
  const hold = sb.start(entry, { stdin, env: FAST });
  const post = await sb.phone.answerNextDecision(answer, { count });
  const r = await hold.done;
  expect(r.exitCode).toBe(0);
  return { stdout: r.stdout, post };
}

const claudeLine = (decision: unknown) => `${JSON.stringify({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision } })}\n`;
const codexLine = (decision: unknown) => `${JSON.stringify({ continue: true, hookSpecificOutput: { hookEventName: "PermissionRequest", decision } })}\n`;
const ALLOW = { behavior: "allow" };

const question = (q: string, labels: string[], extra: Record<string, unknown> = {}) =>
  ({ question: q, header: q.slice(0, 8), multiSelect: false, options: labels.map((label) => ({ label, description: "" })), ...extra });
const ask = (sb: Sandbox, questions: unknown[]) => bashInput(sb, { tool_name: "AskUserQuestion", tool_input: { questions } });

spec("BS-HD-22", "Deny: the frozen message when the phone sends none, else the trimmed message capped at 500", { entries: ["cc-permission", "codex-permission"] }, async (sb) => {
  const rows: [unknown, string][] = [
    [undefined, "Denied from phone"],
    ["   ", "Denied from phone"],
    ["  use bun  ", "use bun"],
    ["m".repeat(600), "m".repeat(500)],
  ];
  for (const [message, expected] of rows) {
    const { stdout } = await answered(sb, bashInput(sb), { decision: "deny", ...(message === undefined ? {} : { message }) });
    expect(stdout).toBe(claudeLine({ behavior: "deny", message: expected }));
  }
  expect((await answered(sb, codexInput(sb), { decision: "deny" }, "codex-permission")).stdout)
    .toBe(codexLine({ behavior: "deny", message: "Denied from phone" }));
});

spec("BS-HD-23", "Always allow: Claude's own suggestions, narrowed and made session-only; Codex gets a plain allow", { entries: ["cc-permission", "codex-permission"] }, async (sb) => {
  const suggestions = [
    { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "bun test:*" }], behavior: "allow", destination: "localSettings" },
    { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "rm:*" }], behavior: "deny", destination: "localSettings" },
    { type: "setMode", mode: "bypassPermissions", destination: "session" },
    { type: "addDirectories", directories: ["/tmp/x"], destination: "localSettings" },
  ];
  const narrowed = await answered(sb, bashInput(sb, { permission_suggestions: suggestions }), { decision: "allow_always" });
  expect(narrowed.stdout).toBe(claudeLine({ behavior: "allow", updatedPermissions: [
    { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "bun test:*" }], behavior: "allow", destination: "session" },
    { type: "addDirectories", directories: ["/tmp/x"], destination: "session" },
  ] }));

  const none = await answered(sb, bashInput(sb), { decision: "allow_always" });
  expect(none.stdout).toBe(claudeLine({ behavior: "allow", updatedPermissions: [
    { type: "addRules", rules: [{ toolName: "Bash" }], behavior: "allow", destination: "session" },
  ] }));

  const allDropped = await answered(sb, bashInput(sb, { permission_suggestions: suggestions.slice(1, 3) }), { decision: "allow_always" });
  expect(allDropped.stdout).toBe(claudeLine(ALLOW));

  const codex = await answered(sb, { ...codexInput(sb), permission_suggestions: suggestions }, { decision: "allow_always" }, "codex-permission");
  expect(codex.stdout).toBe(codexLine(ALLOW));
});

spec("BS-HD-24", "allow_mode switches the session's mode for Claude, is a plain allow for Codex, and an unknown mode is bounded", { entries: ["cc-permission", "codex-permission"] }, async (sb) => {
  const claude = await answered(sb, bashInput(sb), { decision: "allow_mode", mode: "acceptEdits" });
  expect(claude.stdout).toBe(claudeLine({ behavior: "allow", updatedPermissions: [{ type: "setMode", mode: "acceptEdits", destination: "session" }] }));
  const codex = await answered(sb, codexInput(sb), { decision: "allow_mode", mode: "auto" }, "codex-permission");
  expect(codex.stdout).toBe(codexLine(ALLOW));

  // A mode this hook does not know is an unknown verb: the same answered record read three times → let go.
  const yolo = await answered(sb, bashInput(sb), { decision: "allow_mode", mode: "yolo" });
  expect(yolo.stdout).toBe("");
  const reads = sb.relay.find(`GET /v1/cc/decision/${yolo.post.requestId}`).filter((g) => (g.reply as any)?.status === "answered");
  expect(reads).toHaveLength(3);
  expect(sb.relay.find(`GET /v1/cc/decision/${yolo.post.requestId}`).at(-1)).toBe(reads[2]);
});

spec("BS-HD-25", "ExitPlanMode allow echoes the plan back as updatedInput (and before updatedPermissions)", { entries: ["cc-permission"] }, async (sb) => {
  const toolInput = { plan: "# Plan\n\n1. Do the thing\n2. Ship it", planFilePath: "/tmp/plan.md" };
  const input = bashInput(sb, { tool_name: "ExitPlanMode", tool_input: toolInput, permission_mode: "plan" });

  expect((await answered(sb, input, { decision: "allow" })).stdout).toBe(claudeLine({ behavior: "allow", updatedInput: toolInput }));
  expect((await answered(sb, input, { decision: "allow_always" })).stdout).toBe(claudeLine({
    behavior: "allow", updatedInput: toolInput,
    updatedPermissions: [{ type: "addRules", rules: [{ toolName: "ExitPlanMode" }], behavior: "allow", destination: "session" }],
  }));
});

spec("BS-HD-26", "a question's card caps labels for the wire, and the answer is echoed with the ORIGINAL labels", { entries: ["cc-permission"] }, async (sb) => {
  const long = "L".repeat(70);
  const questions = [
    question("Which plan?", [long, "Short"], { options: [{ label: long, description: "the long one", preview: "PREVIEW-TEXT" }, { label: "Short", description: "" }] }),
    question("Which parts?", ["A", "B", "C"], { multiSelect: true }),
  ];
  const input = ask(sb, questions);

  // Picks: the capped label as the phone shows it, and a multi-select "A, B".
  const picks = await answered(sb, input, { decision: "answer", answers: [`${long.slice(0, 59)}…`, "A, B"] });
  const card = await sb.phone.open(picks.post.blob);
  expect(card.permissionQuestions[0].o).toEqual([`${long.slice(0, 59)}…`, "Short"]);
  expect(card.permissionQuestions[1].m).toBe(true);
  expect(card.permissionQuestions[0].p).toEqual(["PREVIEW-TEXT", null]);
  expect(picks.stdout).toBe(claudeLine({ behavior: "allow", updatedInput: {
    questions, answers: { "Which plan?": long, "Which parts?": "A, B" },
    annotations: { "Which plan?": { preview: "PREVIEW-TEXT" } },
  } }));

  // Typed "Other" text with no pick is the answer; a note rides in annotations.
  const typed = await answered(sb, input, { decision: "answer", answers: ["", "C"], other: ["typed", null], notes: [null, "n"] });
  expect(typed.stdout).toBe(claudeLine({ behavior: "allow", updatedInput: {
    questions, answers: { "Which plan?": "typed", "Which parts?": "C" }, annotations: { "Which parts?": { notes: "n" } },
  } }));

  // A pick plus Other text: both, comma-joined (and no preview annotation for the typed part).
  const both = await answered(sb, input, { decision: "answer", answers: ["Short", "C"], other: ["typed", null] });
  expect(both.stdout).toBe(claudeLine({ behavior: "allow", updatedInput: { questions, answers: { "Which plan?": "Short, typed", "Which parts?": "C" } } }));
});

spec("BS-HD-27", "a question the phone cannot answer cleanly is released: nothing printed, no more polls", { entries: ["cc-permission"] }, async (sb) => {
  const two = [question("First?", ["A", "B"]), question("Second?", ["C", "D"])];
  const rows: [string, unknown[], Record<string, unknown>][] = [
    ["bare allow", two, { decision: "allow" }],
    ["unmatched label", two, { decision: "answer", answers: ["Z", "C"] }],
    ["fewer answers than questions", two, { decision: "answer", answers: ["A"] }],
    ["two identical question texts", [question("Same?", ["A", "B"]), question("Same?", ["C", "D"])], { decision: "answer", answers: ["A", "C"] }],
    ["501-character answer", [question("Free?", ["A", "B"], { options: [{ label: "x".repeat(501), description: "" }, { label: "B", description: "" }] })], { decision: "answer", answers: ["x".repeat(501)] }],
  ];
  for (const [what, questions, answer] of rows) {
    const { stdout, post } = await answered(sb, ask(sb, questions), answer as { decision: string });
    const polls = sb.relay.find(`GET /v1/cc/decision/${post.requestId}`);
    expect({ what, stdout, lastPollAnswered: (polls.at(-1)!.reply as any)?.status }).toEqual({ what, stdout: "", lastPollAnswered: "answered" });
    expect(polls.filter((g) => (g.reply as any)?.status === "answered")).toHaveLength(1);
  }
  expect(sb.trace("release", "permission-trace.log").map((t) => t.reason)).toEqual([
    "bare-allow-on-question", "answer-unmappable", "answer-unmappable", "answer-unmappable", "answer-unmappable",
  ]);
});

spec("BS-HD-28", "an answer for another request is ignored and an answer that will not open fails open", async (sb) => {
  sb.record("s1", { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 10 * 60_000 });
  const before = Date.now();
  const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  const post = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
  sb.relay.answer(post.requestId, await sb.phone.answer({ requestId: "other", decision: "allow" }));
  const r = await hold.done;

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  const record = sb.file("sessions/s1.json").json();
  expect(record.blob).toBe(post.fallbackBlob); // the plain attention frame, freshly stamped
  expect(record.ts).toBeGreaterThanOrEqual(before);
  expect(record).not.toHaveProperty("attentionStalledAt");

  const wrong = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  const post2 = (await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })).json;
  sb.relay.answer(post2.requestId, await sb.phone.seal({ requestId: post2.requestId, decision: "allow", ts: 1 }, crypto.randomBytes(32)));
  const w = await wrong.done;
  expect(w.exitCode).toBe(0);
  expect(w.stdout).toBe("");
  expect(sb.trace("exit", "permission-trace.log").at(-1)).toMatchObject({ reason: "exception", error: expect.any(String) });
});

spec("BS-HD-29", "an unknown verb keeps polling, but the same answered record three times lets go", async (sb) => {
  // Every poll serves one answered record with a verb from the future.
  const blobs = new Map<string, string>();
  const blobFor = async (id: string, decision: string) => blobs.get(`${id}:${decision}`)
    ?? blobs.set(`${id}:${decision}`, await sb.phone.answer({ requestId: id, decision })).get(`${id}:${decision}`)!;
  sb.relay.on("GET /v1/cc/decision/:id", async (r) => ({ json: { status: "answered", answerBlob: await blobFor(r.path.split("/").pop()!, "future-verb") } }));
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });
  expect(r.stdout).toBe("");
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(3);
  expect(sb.trace("release", "permission-trace.log")).toEqual([expect.objectContaining({ reason: "unknown-decision-terminal", reads: 3 })]);

  // Pending polls do not count, and a DIFFERENT answer after the unknown one is honoured.
  let n = 0;
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => {
    const id = g.path.split("/").pop()!;
    n += 1;
    if (n <= 5) return { json: { status: "pending" } };
    return { json: { status: "answered", answerBlob: await blobFor(id, n === 6 ? "future-verb" : "allow") } };
  });
  const later = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });
  expect(later.stdout).toBe(claudeLine(ALLOW));
  expect(n).toBe(7);
});

spec("BS-HD-63", "an answer to a cut question card is keyed by the ORIGINAL question text with the ORIGINAL label", { entries: ["cc-permission"] }, async (sb) => {
  const marker = "SUNFLOWER-7f3a9c";
  const questions = [
    {
      question: `Which rollout should I use? ${"Context. ".repeat(40)}It ends with ${marker}.`, header: "Rollout", multiSelect: false,
      options: [{ label: `Canary ${"qualifier ".repeat(8)}${marker}`, description: `Ship slowly ${"widen ".repeat(150)}${marker}` }, { label: "Big bang", description: "All at once." }],
    },
    { question: "Which targets? 東京 🚀", header: "Targets", multiSelect: true, options: [{ label: "iOS", description: "" }, { label: "macOS", description: "desktop" }] },
  ];
  const expected = claudeLine({ behavior: "allow", updatedInput: {
    questions, answers: { [questions[0]!.question]: questions[0]!.options[0]!.label, [questions[1]!.question]: "iOS, macOS" },
  } });

  // The full label, as pulled from the parked copy.
  const pulled = await answered(sb, ask(sb, questions), { decision: "answer", answers: [questions[0]!.options[0]!.label, "iOS, macOS"] });
  expect(pulled.stdout).toBe(expected);
  // The capped label, as the card shows it.
  const card = await sb.phone.open(pulled.post.blob);
  expect(card.permissionQuestionsTruncated).toBe(true);
  const capped = card.permissionQuestions[0].o[0];
  expect(capped).not.toBe(questions[0]!.options[0]!.label);
  const shown = await answered(sb, ask(sb, questions), { decision: "answer", answers: [capped, "iOS, macOS"] });
  expect(shown.stdout).toBe(expected);
});
