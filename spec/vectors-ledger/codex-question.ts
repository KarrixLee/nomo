// Codex request_user_input question shapes (checklist HD-82, HD-85): codexAnswersFromPhone (positional
// phone answers + NOM-63 extras → Codex answers map) and renderableCodexUserInput (+ the compact
// question buildPermissionQuestions makes of it). `null` = the TS function returned undefined.
import { codexAnswersFromPhone } from "../../src/core/codex-remote-input";
import type { CodexUserInputRequest } from "../../src/core/codex-app-server-client";
import { renderableCodexUserInput } from "../../src/core/codex-user-input-shape";
import { buildPermissionQuestions, capPermissionWireText, PERMISSION_QUESTION_LABEL_MAX } from "../../src/core/permission";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

type Q = CodexUserInputRequest["questions"][number];
const orNull = <T>(v: T | undefined): T | null => (v === undefined ? null : v);

/** The TS test's request().questions[0]. */
const scope: Q = {
  id: "scope", header: "Scope", question: "How much should I change?", isOther: false, isSecret: false,
  options: [{ label: "Fast", description: "Smallest safe change" }, { label: "Thorough", description: "Include hardening" }],
};
const withOptions = (labels: string[]): Q => ({ ...scope, options: labels.map((label) => ({ label, description: "" })) });
const yesNo = (id: string, header: string, question: string): Q => ({
  id, header, question, isOther: false, isSecret: false,
  options: [{ label: "Yes", description: "" }, { label: "No", description: "" }],
});
const otherQ = (isOther = true): Q => ({ ...scope, isOther });

function answers(name: string, questions: Q[], positional: unknown, other?: unknown, notes?: unknown): LedgerRow {
  const request = { identity: { connectionEpoch: 1, requestId: "rpc-7", threadId: "thread-1", turnId: "turn-1", itemId: "item-1" },
    questions, autoResolutionMs: null, receivedAtMs: 1_000 } as CodexUserInputRequest;
  return {
    name: `codexAnswersFromPhone ${name}`,
    input: { questions, positional, ...(other !== undefined ? { other } : {}), ...(notes !== undefined ? { notes } : {}) },
    expected: orNull(codexAnswersFromPhone(request, positional, other, notes)),
  };
}

function renderable(name: string, toolInput: Record<string, unknown>): LedgerRow {
  const shaped = renderableCodexUserInput(toolInput);
  return {
    name: `renderableCodexUserInput ${name}`,
    input: { toolInput },
    expected: { renderable: orNull(shaped), compact: shaped ? buildPermissionQuestions(shaped) : null },
  };
}

const longA = "A".repeat(80);
const astral = "😀".repeat(80);
const astralX = `x${astral}`;
const astralXShown = capPermissionWireText(astralX, PERMISSION_QUESTION_LABEL_MAX);
const { id: _dropped, ...idless } = scope;

const rq = (over: Record<string, unknown> = {}) => ({
  id: "scope", question: "How much?", isSecret: false, isOther: false,
  options: [{ label: "Fast", description: "" }],
  ...over,
});
const rq2 = (over: Record<string, unknown> = {}) => ({
  id: "scope", question: "How much?", isSecret: false,
  options: [{ label: "Fast", description: "" }, { label: "Thorough", description: "" }],
  ...over,
});

const family: LedgerFamily = {
  source: "src/core/codex-remote-input.ts codexAnswersFromPhone; src/core/codex-user-input-shape.ts renderableCodexUserInput (+ src/core/permission.ts buildPermissionQuestions)",
  note: "codexAnswersFromPhone input: the request's questions, the phone's positional labels, and the optional other/notes extras (absent key = not passed). expected null = undefined (falls back to the Mac picker).",
  rows: () => [
    answers("maps a positional label to the question id", [scope], ["Thorough"]),
    answers("re-expands a unique capped label", [withOptions([longA])], [`${"A".repeat(59)}…`]),
    answers("an ambiguous capped label is refused", [withOptions([`${"A".repeat(70)}1`, `${"A".repeat(70)}2`])], [`${"A".repeat(59)}…`]),
    answers("round-trips an astral label through the phone-frame cap", [withOptions([astral])],
      [buildPermissionQuestions({ questions: [{ question: "Emoji?", options: [{ label: astral }] }] })[0].o[0]]),
    answers("a raw label equal to another option's displayed astral label is refused",
      [withOptions([astralX, astralXShown])], [astralXShown]),
    answers("an empty positional array is refused", [scope], []),
    answers("an unknown label is refused", [scope], ["Other"]),
    answers("a blank answer is refused", [scope], [""]),
    answers("two questions sharing an id are refused", [yesNo("dupe", "Deploy", "Deploy to prod?"), yesNo("dupe", "Notify", "Tell the channel?")], ["No", "Yes"]),
    answers("an empty question id is refused", [{ ...scope, id: "" }], ["Thorough"]),
    answers("a missing question id is refused", [idless as Q], ["Thorough"]),
    answers("distinct ids map every positional answer", [yesNo("deploy", "Deploy", "Deploy to prod?"), yesNo("notify", "Notify", "Tell the channel?")], ["No", "Yes"]),
    answers("Other typed with no pick is the None-of-the-above row + user_note", [otherQ()], [""], ["  ship it tomorrow  "]),
    answers("Other pick + typed text is label + user_note", [otherQ()], ["Fast"], ["but add a test"]),
    answers("Other null is a plain pick", [otherQ()], ["Fast"], [null]),
    answers("Other empty is a plain pick", [otherQ()], ["Fast"], [""]),
    answers("typed text without a pick on a non-isOther question is refused", [otherQ(false)], [""], ["free text"]),
    answers("typed text with a pick on a non-isOther question is refused", [otherQ(false)], ["Fast"], ["free text"]),
    answers("a non-empty note is refused", [otherQ()], ["Fast"], undefined, ["a note"]),
    answers("an empty note is ignored", [otherQ()], ["Fast"], undefined, [""]),
    answers("Other not an array is refused", [otherQ()], ["Fast"], "x"),
    answers("Other of the wrong length is refused", [otherQ()], ["Fast"], ["a", "b"]),
    answers("Other with a non-string entry is refused", [otherQ()], ["Fast"], [7]),
    answers("Other over 500 chars is refused", [otherQ()], [""], ["y".repeat(501)]),
    answers("a blank pick with blank Other is refused", [otherQ()], [""], [""]),

    renderable("isOther true rides as x:true", { questions: [rq({ isOther: true })] }),
    renderable("isOther false carries no x", { questions: [rq()] }),
    renderable("accepts distinct non-empty ids", { questions: [rq2(), rq2({ id: "other" })] }),
    renderable("refuses a duplicate id", { questions: [rq2(), rq2()] }),
    renderable("refuses an empty id", { questions: [rq2({ id: "" })] }),
    renderable("refuses a missing id", { questions: [rq2({ id: undefined })] }),
  ],
};
export default family;
