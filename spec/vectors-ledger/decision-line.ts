// The phone's decrypted answer → what the PermissionRequest hook prints (src/core/permission.ts
// emitDecision → answerLine/allowLine/denyLine, checklist HD-23/51/52/53/54), plus the NOM-63
// answerExtrasAccepted capability table. `lines` are the exact stdout lines (byte-for-byte strings);
// outcome "released" = nothing printed and the hold let go, "keep-polling" = unknown verb.
import { answerExtrasAccepted, buildPermissionQuestions, emitDecision } from "../../src/core/permission";
import type { AgentKind } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

/** The TS test's CC_QUESTIONS. */
const CC_QUESTIONS = [{
  question: "Which testing approach should I use for the new parser?",
  header: "Testing",
  multiSelect: false,
  options: [
    { label: "Unit tests only", description: "Fast and isolated; misses wiring bugs." },
    { label: "Integration tests", description: "Slower but exercises the real pipeline." },
  ],
}];
const TWO = [
  { question: "First?", options: [{ label: "A" }, { label: "B" }] },
  { question: "Second?", options: [{ label: "C" }, { label: "D" }] },
];
const MULTI = [{ question: "Pick?", multiSelect: true, options: [{ label: "A" }, { label: "B" }, { label: "C" }] }];
const LONG_PREVIEW = "```\n" + "x".repeat(900) + "\n```";
const PQ = [{
  question: "Layout?",
  options: [{ label: "Grid", preview: LONG_PREVIEW }, { label: "List" }, { label: "Cards", preview: "## cards" }],
}];
const BASH = { command: "rm -rf build" };

function line(
  name: string, answer: Record<string, unknown>, toolInput: Record<string, unknown>,
  toolName = "AskUserQuestion", agent: AgentKind = "claude",
): LedgerRow {
  const lines: string[] = [];
  const outcome = emitDecision(agent, answer, toolName, toolInput, undefined, (l) => lines.push(l), () => {});
  return { name, input: { agent, toolName, toolInput, answer }, expected: { outcome, lines } };
}
const ask = (questions: unknown) => ({ questions });

const longA = `Alpha ${"a".repeat(80)}`;
const longB = `Bravo ${"b".repeat(80)}`;
const [cappedA, cappedB] = buildPermissionQuestions({ questions: [{ question: "Which?", multiSelect: true, options: [{ label: longA }, { label: longB }] }] })[0].o;
const L495 = "L".repeat(495);
const MIDDLE = [
  { question: "First?", options: [{ label: "A" }, { label: "B" }] },
  { question: "Middle, unanswerable?", options: [] },
  { question: "Third?", options: [{ label: "C" }, { label: "D" }] },
];

const family: LedgerFamily = {
  source: "src/core/permission.ts emitDecision (answerLine, allowLine, denyLine, extrasArray, resolveAnswer), answerExtrasAccepted, buildPermissionQuestions",
  note: "emitDecision rows: input {agent, toolName, toolInput, answer} (suggestions absent); expected {outcome, lines}. answerExtrasAccepted rows: input {cap, other, notes} (cap null = absent).",
  rows: () => [
    line("answer keeps metadata and replaces answers",
      { decision: "answer", answers: ["Integration tests"] },
      { questions: CC_QUESTIONS, answers: { stale: "value" }, metadata: { source: "cli", nested: { k: 1 } } }),
    line("release on an empty 2nd answer", { decision: "answer", answers: ["B", ""] }, ask(TWO)),
    line("release on a whitespace 2nd answer", { decision: "answer", answers: ["B", "   "] }, ask(TWO)),
    line("release on a short answers array", { decision: "answer", answers: ["B"] }, ask(TWO)),
    line("release on a non-string 2nd answer", { decision: "answer", answers: ["B", null] }, ask(TWO)),
    line("skipped malformed question does not shift answers",
      { decision: "answer", answers: ["A"] }, ask([{ options: [{ label: "X" }] }, { question: "Real?", options: [{ label: "A" }, { label: "B" }] }])),
    line("middle option-less question dropped on both ends (answer)", { decision: "answer", answers: ["A", "C"] }, ask(MIDDLE)),
    { name: "middle option-less question dropped on both ends (shown questions)", input: { toolInput: ask(MIDDLE) },
      expected: buildPermissionQuestions(ask(MIDDLE)) },
    line("multi-select of two long labels", { decision: "answer", answers: [`${cappedA}, ${cappedB}`] },
      ask([{ question: "Which?", multiSelect: true, options: [{ label: longA }, { label: longB }] }])),
    line("label containing a comma", { decision: "answer", answers: ["Yes, do it"] },
      ask([{ question: "Which?", options: [{ label: "Yes, do it" }, { label: "No" }] }])),
    line("release on blank answers", { decision: "answer", answers: ["", "   "] }, ask(CC_QUESTIONS)),
    line("release on a missing answers key", { decision: "answer" }, ask(CC_QUESTIONS)),
    line("release on a non-array answers", { decision: "answer", answers: "Unit tests only" }, ask(CC_QUESTIONS)),
    line("release on non-string answer elements", { decision: "answer", answers: [{ label: "Unit tests only" }] }, ask(CC_QUESTIONS)),
    line("release on a garbage multi-select piece", { decision: "answer", answers: ["Unit tests only, nonsense"] }, ask(CC_QUESTIONS)),
    line("over-length multi-select is refused not sliced", { decision: "answer", answers: [`${L495}, Yes and more`] },
      ask([{ question: "Which?", multiSelect: true, options: [{ label: L495 }, { label: "Yes" }, { label: "Yes and more" }] }])),
    line("answer on a non-question tool releases", { decision: "answer", answers: ["yes"] }, BASH, "Bash"),
    line("bare allow on a question releases", { decision: "allow" }, ask(CC_QUESTIONS)),
    line("bare allow_always on a question releases", { decision: "allow_always" }, ask(CC_QUESTIONS)),
    line("deny on a question is honoured", { decision: "deny" }, ask(CC_QUESTIONS)),
    line("claude tool named question is ordinary", { decision: "allow" }, ask(CC_QUESTIONS), "question", "claude"),
    line("opencode question releases a bare allow", { decision: "allow" }, ask(CC_QUESTIONS), "question", "opencode"),
    line("codex AskUserQuestion releases a bare allow", { decision: "allow" }, ask(CC_QUESTIONS), "AskUserQuestion", "codex"),
    line("allow_mode on a question releases", { decision: "allow_mode", mode: "acceptEdits" }, ask(MULTI)),
    line("label mismatch with Other still releases", { decision: "answer", answers: ["Z"], other: ["x"] }, ask(MULTI)),
    line("malformed extras release: other of the wrong length", { decision: "answer", answers: ["A"], other: ["a", "b"] }, ask(MULTI)),
    line("malformed extras release: notes of the wrong length", { decision: "answer", answers: ["A"], notes: [] }, ask(MULTI)),
    line("malformed extras release: other not an array", { decision: "answer", answers: ["A"], other: "a" }, ask(MULTI)),
    line("malformed extras release: a non-string note", { decision: "answer", answers: ["A"], notes: [5] }, ask(MULTI)),
    line("malformed extras release: other over 500 chars", { decision: "answer", answers: ["A"], other: ["x".repeat(501)] }, ask(MULTI)),
    line("answer echoes the full preview", { decision: "answer", answers: ["Grid"] }, ask(PQ)),
    line("preview merges with notes", { decision: "answer", answers: ["Cards"], notes: ["why not"] }, ask(PQ)),
    line("preview merges with notes: a preview-less option adds none", { decision: "answer", answers: ["List"] }, ask(PQ)),
    line("no preview with Other text after a pick", { decision: "answer", answers: ["Grid"], other: ["something else"] }, ask(PQ)),
    line("no preview with Other text and no pick", { decision: "answer", answers: [""], other: ["something else"] }, ask(PQ)),
    ...([
      [true, ["o"], ["n"]],
      ["other", ["o"], [""]],
      ["other", [""], ["n"]],
      [null, ["o"], [""]],
      [null, [""], [""]],
    ] as Array<[true | "other" | null, string[], string[]]>).map(([cap, other, notes]) => ({
      name: `answerExtrasAccepted cap=${String(cap)} other=${JSON.stringify(other)} notes=${JSON.stringify(notes)}`,
      input: { cap, other, notes },
      expected: answerExtrasAccepted(cap ?? undefined, other, notes),
    })),
  ],
};
export default family;
