// Codex app-server JSON-RPC parsing (src/core/codex-app-server-client.ts, checklist HD-96/HD-99):
// parseThreadStatus, parseUserInputParams, validAnswers. `null` = the TS function returned undefined
// (the client drops the payload / answers "invalid" without writing to the transport).
import { parseThreadStatus, parseUserInputParams, validAnswers } from "../../src/core/codex-app-server-client";
import type { CodexUserInputRequest } from "../../src/core/codex-app-server-client";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const orNull = <T>(v: T | undefined): T | null => (v === undefined ? null : v);

/** The TS test's requestParams(). */
const params = () => ({
  threadId: "thread-1",
  turnId: "turn-1",
  itemId: "item-1",
  questions: [{
    id: "scope",
    header: "Scope",
    question: "How much should I change?",
    isOther: false,
    isSecret: false,
    options: [
      { label: "Fast", description: "Smallest change" },
      { label: "Thorough", description: "Include hardening" },
    ],
  }],
  autoResolutionMs: null as unknown,
});
const question = params().questions[0];

const status = (name: string, value: unknown): LedgerRow =>
  ({ name: `parseThreadStatus ${name}`, input: { status: value }, expected: orNull(parseThreadStatus(value)) });
const userInput = (name: string, value: unknown): LedgerRow =>
  ({ name: `parseUserInputParams ${name}`, input: { params: value }, expected: orNull(parseUserInputParams(value)) });
const answers = (name: string, questions: CodexUserInputRequest["questions"], given: unknown): LedgerRow => {
  const request = { questions } as CodexUserInputRequest;
  return { name: `validAnswers ${name}`, input: { questions, answers: given }, expected: validAnswers(request, given as never) };
};

const { autoResolutionMs: _dropped, ...noDeadline } = params();

const family: LedgerFamily = {
  source: "src/core/codex-app-server-client.ts parseThreadStatus, parseUserInputParams, validAnswers",
  note: "parseThreadStatus input is the thread's `status` value (0.167 Thread's other fields never reach it). expected null = undefined (payload dropped / answer invalid).",
  rows: () => [
    // 0.167 Thread: only `status` is read; extra thread fields are ignored by the caller before this.
    status("idle", { type: "idle" }),
    status("notLoaded ignores extra keys", { type: "notLoaded", extra: 1 }),
    status("active with flags", { type: "active", activeFlags: ["waitingOnUserInput", "waitingOnApproval"] }),
    status("active with an unknown flag", { type: "active", activeFlags: ["waitingOnUserInput", "somethingNew"] }),
    status("active without activeFlags", { type: "active" }),
    status("unknown type", { type: "sleeping" }),
    status("not an object", "idle"),

    userInput("the baseline request", params()),
    userInput("0.167 isBlocking with no autoResolutionMs reads as no deadline", { ...noDeadline, isBlocking: true }),
    userInput("a numeric deadline is kept", { ...params(), autoResolutionMs: 30_000 }),
    userInput("a negative deadline is invalid", { ...params(), autoResolutionMs: -1 }),
    userInput("a string deadline is invalid", { ...params(), autoResolutionMs: "30" }),
    userInput("questions [] is invalid", { ...params(), questions: [] }),
    userInput("a duplicate question id is invalid", { ...params(), questions: [question, question] }),
    userInput("an empty question id is invalid", { ...params(), questions: [{ ...question, id: "" }] }),
    userInput("options [] is invalid", { ...params(), questions: [{ ...question, options: [] }] }),
    userInput("options null is a free-text question", { ...params(), questions: [{ ...question, options: null, isOther: true }] }),
    userInput("a missing isSecret is invalid", { ...params(), questions: [{ ...question, isSecret: undefined }] }),
    userInput("an empty threadId is invalid", { ...params(), threadId: "" }),

    answers("a label among the options", params().questions, { scope: ["Thorough"] }),
    answers("an empty map is missing the question", params().questions, {}),
    answers("an unknown id", params().questions, { unknown: ["Fast"] }),
    answers("a forged label not among the options", params().questions, { scope: ["Faster"] }),
    answers("an extra key next to the real one", params().questions, { scope: ["Fast"], other: ["Fast"] }),
    answers("an empty answers list", params().questions, { scope: [] }),
    answers("a blank answer", params().questions, { scope: ["  "] }),
    answers("free text on an isOther question", [{ ...question, isOther: true }], { scope: ["None of the above", "user_note: x"] }),
    answers("any text on an option-less question", [{ ...question, options: null }], { scope: ["anything"] }),
  ],
};
export default family;
