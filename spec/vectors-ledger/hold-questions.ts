// The AskUserQuestion picker as it rides the blob (buildPermissionQuestions, capped and uncut) and the
// NOM-239 `permission-questions` full text's 262 144 code-point cap (questionsFullText). Mirrors
// permission.test.ts › buildPermissionQuestions, NOM-60 kind, NOM-59 option previews, and
// long-text-e2e.test.ts › the cap check's fast path.
import { buildPermissionQuestions, questionsFullText } from "../../src/core/permission";
import type { PermissionQuestion } from "../../src/core/permission";
import { RECORD_FULL_TEXT_MAX_CHARS } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { check, expand, rep, sha256 } from "./hold-card";

const family: LedgerFamily = {
  source: "src/core/permission.ts buildPermissionQuestions, questionsFullText",
  note: "questions rows: expected.cappedText = JSON.stringify(buildPermissionQuestions(toolInput)) and expected.uncutText = JSON.stringify(buildPermissionQuestions(toolInput, false)) — exact text, key order is the wire contract. questionsFullText rows: input.full is the PermissionQuestion[] (text specs expanded), expected is null (undefined) or {utf16Length, codePoints, sha256} of the returned JSON. Text specs as in ledger-hold-card.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const q = (name: string, toolInput: Record<string, unknown>) => {
      const ti = expand(toolInput) as Record<string, unknown>;
      rows.push({ name: `questions ${name}`, input: { toolInput }, expected: { cappedText: JSON.stringify(buildPermissionQuestions(ti)), uncutText: JSON.stringify(buildPermissionQuestions(ti, false)) } });
    };
    q("descriptions aligned and capped", { questions: [{ question: "Pick one", options: [
      { label: "A" }, { label: "discard me", description: "wrong row" }, { label: "", description: "must not shift" }, { label: "B", description: rep("😀", 700) },
    ] }] });
    q("realistic description rides whole", { questions: [{ question: "Pick one", options: [{ label: "Rewrite", description: "Rewrites the parser to a recursive-descent design. Slower to land than patching the existing regex path, but it fixes the whole class of nesting bugs instead of the one reported, and it gives the error messages a place to point at." }] }] });
    q("all descriptions empty", { questions: [{ question: "No descriptions", options: [{ label: "A" }, { label: "B", description: "" }] }] });
    q("text and label caps", { questions: [{ question: rep("z", 600), options: [{ label: rep("L", 300) }, { label: "ok" }] }] });
    q("malformed entries skipped", { questions: [null, { options: [{ label: "A" }] }, { question: "Real?", options: [{ label: "A" }, "junk"] }] });
    q("zero-option questions dropped", { questions: [
      { question: "No options at all?" }, { question: "Empty options?", options: [] },
      { question: "Only junk options?", options: [{ label: "" }, { nope: 1 }, "x"] }, { question: "Real?", options: [{ label: "A" }] },
    ] });
    q("non-choice kind drops all", { questions: [{ question: "Pick?", options: [{ label: "A" }] }, { question: "Name?", kind: "text", options: [{ label: "x" }] }] });
    q("multiSelect true sets m", { questions: [{ question: "Pick some", multiSelect: true, options: [{ label: "A" }, { label: "B" }] }] });
    q("multiSelect false omits m", { questions: [{ question: "Pick one", multiSelect: false, options: [{ label: "A" }, { label: "B" }] }] });
    q("kind choice kept", { questions: [{ question: "Pick?", options: [{ label: "A" }], kind: "choice" }] });
    const PQ = { question: "Layout?", options: [{ label: "Grid", preview: { $cat: ["```\n", rep("x", 900), "\n```"] } }, { label: "List" }, { label: "Cards", preview: "## cards" }] };
    q("previews aligned and capped", { questions: [PQ] });
    q("empty preview omits p", { questions: [{ question: "Q", options: [{ label: "A", preview: "" }] }] });
    q("multiSelect omits p", { questions: [{ ...PQ, multiSelect: true }] });

    // questionsFullText: the cap on the uncut JSON, in code points (UTF-16 length is only the fast path).
    const set = (n: number, ch = "a") => [{ q: "", o: [rep(ch, n)] }];
    const overhead = JSON.stringify([{ q: "", o: [""] }]).length;
    const at = RECORD_FULL_TEXT_MAX_CHARS - overhead;
    const full = (name: string, input: unknown, truncated: boolean) => {
      const out = questionsFullText(expand(input) as PermissionQuestion[], truncated);
      rows.push({ name: `questionsFullText ${name}`, input: { full: input, truncated }, expected: out === undefined ? null : { utf16Length: out.length, codePoints: Array.from(out).length, sha256: sha256(out) } });
      return out;
    };
    check(full("exactly at the cap", set(at), true)?.length === RECORD_FULL_TEXT_MAX_CHARS, "at-cap set must be kept");
    check(full("one code point over the cap", set(at + 1), true) === undefined, "over-cap set must be dropped");
    check((full("astral at the cap counts once", set(at, "😀"), true)?.length ?? 0) > RECORD_FULL_TEXT_MAX_CHARS, "astral set must take the slow path");
    full("not truncated", [{ q: "Q", o: ["A"] }], false);
    full("empty set", [], true);
    return rows;
  },
};
export default family;
