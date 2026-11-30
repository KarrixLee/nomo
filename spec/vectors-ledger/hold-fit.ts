// The sealed-frame fit (src/core/permission.ts): fitPermissionDetail (detail prefix search + the question
// budget ladder + the NOM-239 cut marker), fitPermissionDiff (the diffSummary/diff tail), and the whole
// card frame as runPermissionHook seals it (summary → grant → diff → detail → fits → permissionFrame).
// Mirrors permission.test.ts › fitPermissionDetail, decision blob detail fields, AskUserQuestion holds,
// NOM-59/NOM-63 ladder rows, fitPermissionDiff, and long-text-e2e.test.ts › questions marker rows.
import {
  BLOB_FIT_CHARS, buildPermissionDetail, buildPermissionDiff, buildPermissionQuestions, buildPermissionSummary,
  claudeGrantText, fitPermissionDetail, fitPermissionDiff, parseV4APatch, permissionFrame, sealedBlobChars,
} from "../../src/core/permission";
import type { PermissionQuestion } from "../../src/core/permission";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { check, expand, rep } from "./hold-card";

const enc = new TextEncoder();
const sealed = (o: unknown) => sealedBlobChars(enc.encode(JSON.stringify(o)).length);
const SHELL = new Set(["Bash", "shell", "local_shell"]);
const HOME = "/Users/me";

/** The hook's base frame shape (buildBlob order), fixed values. */
const hookBase = (title: string, agent?: string) => ({
  status: "needsAttention", title, machine: "m", label: "api-status", ...(agent ? { agent } : {}),
  model: "claude-opus-5", at: 1795960992, folderKey: "0123456789abcdef", sid: "sess-1", pluginVersion: "0.0.0-dev",
});

/** runPermissionHook's seal-site glue, step for step (permission.ts, the `permissionBase` … `cardFrame` block). */
function cardFrame(base: Record<string, unknown>, toolName: string, toolInput: Record<string, unknown>, agent: string, suggestions?: unknown) {
  const summary = buildPermissionSummary(toolName, toolInput);
  const grant = toolName === "AskUserQuestion" ? undefined : agent === "claude" ? claudeGrantText(toolName, suggestions, HOME) : undefined;
  const permissionBase: Record<string, unknown> = {
    ...base, status: "decisionPending", permissionSummary: summary, permissionRequestId: "req-fixed", permissionToolName: toolName,
    ...(grant !== undefined ? { permissionGrant: grant } : {}),
  };
  const diffFiles = buildPermissionDiff(toolName, toolInput);
  const rawDetail = buildPermissionDetail(toolName, toolInput, diffFiles);
  const diffTail = fitPermissionDiff({ ...permissionBase, permissionDetailOmitted: Array.from(rawDetail).length }, diffFiles);
  let fitted = fitPermissionDetail(permissionBase, rawDetail, BLOB_FIT_CHARS, buildPermissionQuestions(toolInput), diffTail, buildPermissionQuestions(toolInput, false));
  if (fitted.detail === "" && rawDetail !== "" && summary !== toolName && SHELL.has(toolName)) {
    permissionBase.permissionSummary = toolName;
    fitted = fitPermissionDetail(permissionBase, rawDetail);
  }
  return permissionFrame(permissionBase, fitted.detail, fitted.omitted, fitted.questions, diffTail, fitted.questionsTruncated === true);
}

const family: LedgerFamily = {
  source: "src/core/permission.ts fitPermissionDetail, fitPermissionDiff, permissionFrame, sealedBlobChars; runPermissionHook's card-frame glue",
  note: "BLOB_FIT_CHARS = 3008; sealedChars = sealedBlobChars(UTF-8 bytes of JSON.stringify(frame)). fit rows: expected.fittedText = JSON.stringify(fitPermissionDetail(base, detail, maxChars, questions, diffTail, fullQuestions)) and expected.sealedChars of permissionFrame(base, fitted.detail, fitted.omitted, fitted.questions ?? [], diffTail, fitted.questionsTruncated === true). fitDiff rows: expected.tailText = JSON.stringify(fitPermissionDiff(frame, parseV4APatch(patch), maxChars)), sealedChars of {...frame, ...tail}. frame rows replay runPermissionHook's seal site: summary; grant = claudeGrantText(toolName, suggestions, \"/Users/me\") for agent claude and not AskUserQuestion, else absent; permissionBase = {...base, status:\"decisionPending\", permissionSummary, permissionRequestId:\"req-fixed\", permissionToolName, permissionGrant?}; diff = buildPermissionDiff; detail = buildPermissionDetail(…, diff); diffTail = fitPermissionDiff({...permissionBase, permissionDetailOmitted: codePoints(detail)}, diff); fitted = fitPermissionDetail(permissionBase, detail, 3008, buildPermissionQuestions(ti), diffTail, buildPermissionQuestions(ti, false)); a shell tool whose fitted detail came back \"\" with a non-tool-name summary refits with permissionSummary = toolName and no questions/tail; expected.frameText = JSON.stringify(permissionFrame(permissionBase, fitted.detail, fitted.omitted, fitted.questions, diffTail, fitted.questionsTruncated === true)). The sweep row lists [titleLength, sealedChars, detailCodePoints, omitted] per base title length. Text specs as in ledger-hold-card.",
  rows: () => {
    const rows: LedgerRow[] = [];

    // ---- fitPermissionDetail -------------------------------------------------------------------
    const planBase = {
      status: "decisionPending", title: "y".repeat(120), machine: "studio", label: "api-status",
      model: "claude-opus-5", permissionSummary: "Approve Claude's plan",
      permissionRequestId: "b3f1c2d4-5e6f-7a8b-9c0d-1e2f3a4b5c6d", permissionToolName: "ExitPlanMode",
    };
    type FitIn = { base: Record<string, unknown>; detail: unknown; maxChars?: number; questions?: PermissionQuestion[]; diffTail?: Record<string, unknown>; fullQuestions?: PermissionQuestion[] };
    const fit = (name: string, a: FitIn) => {
      const detail = expand(a.detail) as string;
      const out = fitPermissionDetail(a.base, detail, a.maxChars ?? BLOB_FIT_CHARS, a.questions ?? [], a.diffTail ?? {}, a.fullQuestions);
      const frame = permissionFrame(a.base, out.detail, out.omitted, out.questions ?? [], a.diffTail ?? {}, out.questionsTruncated === true);
      rows.push({ name: `fit ${name}`, input: { ...a, maxChars: a.maxChars ?? BLOB_FIT_CHARS }, expected: { fittedText: JSON.stringify(out), sealedChars: sealed(frame) } });
      return { out, chars: sealed(frame), detail };
    };
    const qFrame = (base: Record<string, unknown>, qs: PermissionQuestion[]) => sealed({ ...base, permissionQuestions: qs });
    const strip = <K extends "d" | "p">(qs: PermissionQuestion[], k: K) => qs.map((q) => { const c = { ...q }; delete c[k]; return c; });

    // question ladder: full budget keeps d, bare budget sheds d, 4 under bare drops the picker
    const ladder = buildPermissionQuestions({ questions: [{ question: "Choose", options: [{ label: "Fast", description: "Smallest safe change" }, { label: "Thorough", description: "Include hardening" }] }] });
    const bare = strip(ladder, "d");
    check(JSON.stringify(fit("ladder full budget keeps d", { base: planBase, detail: "", maxChars: qFrame(planBase, ladder), questions: ladder }).out.questions) === JSON.stringify(ladder), "full budget keeps d");
    check(JSON.stringify(fit("ladder bare budget sheds d", { base: planBase, detail: "", maxChars: qFrame(planBase, bare), questions: ladder }).out.questions) === JSON.stringify(bare), "bare budget sheds d");
    check(fit("ladder 4 under bare drops the picker", { base: planBase, detail: "", maxChars: qFrame(planBase, bare) - 4, questions: ladder }).out.questions === undefined, "drops the picker");
    // one fat description is shortened, the short one rides whole
    const fat = buildPermissionQuestions({ questions: [{ question: "Choose", options: [{ label: "Fast", description: "Smallest safe change" }, { label: "Thorough", description: "H".repeat(600) }] }] });
    const shortened = fit("long description shortened", { base: planBase, detail: "", maxChars: qFrame(planBase, fat) - 1, questions: fat }).out.questions;
    check(shortened?.[0].d?.[0] === "Smallest safe change" && shortened[0].d![1].endsWith("…"), "long description shortened, short kept");
    // plans
    const long = fit("6000-char plan", { base: planBase, detail: rep("p", 6000) });
    check(long.out.detail.length > 1200 && long.out.detail.endsWith("…") && long.out.detail.length - 1 + long.out.omitted === 6000 && long.chars <= BLOB_FIT_CHARS, "long plan kept and counted");
    const cjk = fit("multi-byte plan", { base: planBase, detail: rep("日本語のプラン", 500) });
    check([...cjk.out.detail].length - 1 + cjk.out.omitted === [...cjk.detail].length && cjk.chars <= BLOB_FIT_CHARS, "cjk plan counted in code points");
    // NOM-59: previews shed before any description is capped
    const pvBase = { sessionId: "s", title: "t" };
    const pv = buildPermissionQuestions({ questions: [{ question: "Layout?", options: [{ label: "Grid", description: "D".repeat(300), preview: "P".repeat(500) }] }] });
    fit("previews kept at full budget", { base: pvBase, detail: "", maxChars: qFrame(pvBase, pv), questions: pv });
    check(JSON.stringify(fit("previews shed one under", { base: pvBase, detail: "", maxChars: qFrame(pvBase, pv) - 1, questions: pv }).out.questions) === JSON.stringify(strip(pv, "p")), "previews shed first");
    // NOM-63: x survives down to the label-only picker
    const xq = buildPermissionQuestions({ questions: [{ question: "Pick?", isOther: true, options: [{ label: "A", description: "d".repeat(600) }] }] });
    check(fit("x survives to label-only", { base: { title: "t" }, detail: "", maxChars: 900, questions: xq }).out.questions?.[0].x === true, "x survives");
    // NOM-239: shedding descriptions alone (nothing over a cap) still marks the set cut
    const shedIn = { questions: [{ question: "Pick", options: Array.from({ length: 4 }, (_, i) => ({ label: `L${i}`, description: "d".repeat(590) })) }] };
    const shedQs = buildPermissionQuestions(shedIn);
    check(JSON.stringify(shedQs) === JSON.stringify(buildPermissionQuestions(shedIn, false)), "nothing capped");
    check(fit("descriptions shed alone is a cut", { base: { status: "decisionPending", title: "t".repeat(400) }, detail: "", questions: shedQs, fullQuestions: buildPermissionQuestions(shedIn, false) }).out.questionsTruncated === true, "shed is a cut");

    // ---- fitPermissionDiff ---------------------------------------------------------------------
    const patch = { $cat: ["*** Begin Patch\n*** Update File: big.ts\n@@\n", { $lines: "+line ", from: 0, to: 400, suffix: ` ${"x".repeat(40)}` }, "*** Delete File: gone.ts\n*** End Patch"] };
    const patchText = expand(patch) as string;
    const fitDiff = (name: string, frame: Record<string, unknown>, p: unknown) => {
      const tail = fitPermissionDiff(frame, p === null ? undefined : parseV4APatch(expand(p) as string));
      rows.push({ name: `fitDiff ${name}`, input: { frame, patch: p, maxChars: BLOB_FIT_CHARS }, expected: { tailText: JSON.stringify(tail), sealedChars: sealed({ ...frame, ...tail }) } });
      return tail;
    };
    const big = fitDiff("huge patch keeps summary and a cut preview", { status: "decisionPending", permissionSummary: "Edit 2 files", permissionDetailOmitted: patchText.length }, patch);
    check(big.diffSummary?.removedUnknown === true && big.diff?.truncated === true && big.diff.files.length === 1, "huge patch preview cut");
    check(Object.keys(fitDiff("no room at all", { pad: "y".repeat(2300) }, patch)).length === 0, "no room → {}");
    fitDiff("no files", { status: "decisionPending" }, null);

    // ---- whole card frames (runPermissionHook's seal site) --------------------------------------
    const frame = (name: string, base: Record<string, unknown>, toolName: string, toolInput: Record<string, unknown>, agent = "claude", suggestions?: unknown) => {
      const f = cardFrame(base, toolName, expand(toolInput) as Record<string, unknown>, agent, suggestions);
      rows.push({ name: `frame ${name}`, input: { base, toolName, toolInput, agent, suggestions: suggestions ?? null }, expected: { frameText: JSON.stringify(f), sealedChars: sealed(f) } });
      return f;
    };
    const b0 = hookBase("");
    const bash = frame("Bash multi-line command", b0, "Bash", { command: "cd /Users/x/proj\nbun test\necho done" });
    check(bash.permissionDetail === "cd /Users/x/proj\nbun test\necho done" && !("permissionDetailOmitted" in bash), "Bash detail whole");
    frame("Edit with only file_path", b0, "Edit", { file_path: "/Users/x/proj/src/main.ts" });
    const unknown = frame("unknown tool omits permissionDetail", b0, "SomethingElse", {});
    check(!("permissionDetail" in unknown) && !("permissionDetailOmitted" in unknown) && unknown.permissionToolName === "SomethingElse", "unknown omits detail");
    const ccq = frame("AskUserQuestion CC payload", b0, "AskUserQuestion", { questions: [{
      question: "Which testing approach should I use for the new parser?", header: "Testing", multiSelect: false,
      options: [{ label: "Unit tests only", description: "Fast and isolated; misses wiring bugs." }, { label: "Integration tests", description: "Slower but exercises the real pipeline." }],
    }] });
    check(Object.keys(ccq).at(-1) === "permissionQuestions", "questions last");
    const hugeQ = frame("AskUserQuestion 9000-char question", b0, "AskUserQuestion", { questions: [{ question: rep("q", 9000), options: [{ label: "A" }, { label: "B" }] }] });
    check(!("permissionDetail" in hugeQ) && JSON.stringify(Object.keys(hugeQ).slice(-2)) === '["permissionQuestions","permissionQuestionsTruncated"]', "huge question: no detail, marker last");
    const fatQuestions = (count: number, header = (_i: number) => "Header12chr", marker = "") => Array.from({ length: count }, (_, i) => ({
      question: { $cat: [`${i}`, marker ? " " : "", rep("Q", 400), marker ? ` ${marker}` : ""] }, header: header(i), multiSelect: true,
      options: Array.from({ length: 4 }, (_, j) => ({ label: { $cat: [marker ? `${i}${j}` : `${j}`, rep("L", 200)] }, description: rep("d", 300) })),
    }));
    const b120 = hookBase("y".repeat(120));
    const four = frame("four fat questions drop the picker", b120, "AskUserQuestion", { questions: fatQuestions(4) });
    check(!("permissionQuestions" in four) && four.permissionQuestionsTruncated === true && sealed(four) <= BLOB_FIT_CHARS, "four fat questions dropped");
    const three = frame("three fat questions keep bare labels", b120, "AskUserQuestion", { questions: fatQuestions(3) });
    check((three.permissionQuestions as PermissionQuestion[] | undefined)?.length === 3 && (three.permissionQuestions as PermissionQuestion[]).every((q) => !("d" in q)), "three fat questions ride bare");
    const marked = frame("four fat marked questions still say they were cut", b0, "AskUserQuestion", { questions: fatQuestions(4, (i) => `H${i}`, "SUNFLOWER-7f3a9c") });
    check(!("permissionQuestions" in marked) && marked.permissionQuestionsTruncated === true && sealed(marked) <= BLOB_FIT_CHARS, "marked set dropped with marker");
    const codex = frame("codex shell command", hookBase("", "codex"), "shell", { command: "rm -rf build\necho done" }, "codex");
    check(codex.permissionSummary === "rm -rf build" && codex.permissionDetail === "rm -rf build\necho done" && !("permissionGrant" in codex), "codex shell");

    // SWEEP: every base size across the detail-floor band stays under the worker's 3072 cap
    const sweepIn = { base: { ...hookBase(""), title: null }, titleChar: "y", from: 1500, to: 1965, toolName: "Bash", toolInput: { command: rep("c", 8000) }, agent: "claude" };
    const command = "c".repeat(8000);
    const sweep: [number, number, number, number][] = [];
    for (let n = sweepIn.from; n <= sweepIn.to; n++) {
      const f = cardFrame({ ...hookBase("y".repeat(n)) }, "Bash", { command }, "claude");
      const d = typeof f.permissionDetail === "string" ? Array.from(f.permissionDetail).length : 0;
      sweep.push([n, sealed(f), d, (f.permissionDetailOmitted as number | undefined) ?? 0]);
    }
    check(sweep.every(([, c]) => c <= 3072), "sweep stays under 3072");
    check(sweep.some(([, , d]) => d > 0) && sweep.some(([, , d]) => d === 0), "sweep straddles the floor");
    rows.push({ name: "frame sweep of base sizes stays under the cap", input: sweepIn, expected: { results: sweep } });
    return rows;
  },
};
export default family;
