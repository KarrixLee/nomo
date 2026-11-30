// gen-vectors-m4 — the golden vectors Rust milestone M4 (approval holds) needs, generated FROM the TypeScript
// engine (plan §6.1, Linear NOM-228). Same file shape as spec/gen-vectors-m2.ts:
//
//   bun spec/gen-vectors-m4.ts            write every spec/vectors/m4-<family>.json
//   bun spec/gen-vectors-m4.ts --check    exit 1 if any committed file differs from a fresh generation
//
// `expected` is always what the TS engine produced. The card and decision-line families drive the REAL
// runPermissionHook through its dependency seams (scripted relay, fixed requestId/clock/pid, captured
// emit and marker), so they pin the whole card path, not a copy of it. Strings compared byte for byte
// (sealed plaintexts, decision lines) are stored as strings.

import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { decryptBlob, encryptBlob } from "../src/core/crypto";
import {
  claudeGrantText, codexPromptUserRuleMatches, codexTurnPolicyFromRollout, grantEntry, joinGrant, runPermissionHook,
} from "../src/core/permission";
import { claudeTailPendingApproval } from "../src/core/adapter";
import { createPollBudget } from "../src/core/decision-poll";
import { parseLanState } from "../src/core/lan-wire";
import type { Config } from "../src/core/shared";

const DIR = join(import.meta.dir, "vectors");
const KEY_HEX = "256a40ccc3cbb4c7338d5fe2bfbf7ae2f021d46a71a99c0d9a935f48e9a6fe22";
const NOW = 1795960992221;
const PID = 4242;
const REQUEST_ID = "0f4c3e2a-5b6d-4e7f-8a9b-0c1d2e3f4a5b";
type Bytes = Uint8Array<ArrayBuffer>;
const hex = (h: string) => Uint8Array.from(h.match(/../g) ?? [], (x) => parseInt(x, 16)) as Bytes;
const KEY = hex(KEY_HEX);
const CONFIG: Config = { url: "http://relay.invalid", pairingId: "00112233445566778899aabbccddeeff", pcSecret: "s", e2eKey: KEY, machineName: "Test Mac" };

interface Row { name: string; input: unknown; expected: unknown }
interface Family { source: string; note?: string; rows: () => Promise<Row[]> }

const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

interface HoldRun { card?: string; fallback?: string; marker?: string; line?: string; events: string[]; detailFull?: string; questionsFull?: string }

/** One real runPermissionHook run: the card is held, then the phone's `answer` (if any) is served. */
async function hold(agent: "claude" | "codex", stdin: Record<string, unknown>, answer?: Record<string, unknown>): Promise<HoldRun> {
  const out: HoldRun = { events: [] };
  let answerBlob: string | undefined;
  await runPermissionHook({
    readInput: async () => JSON.stringify(stdin),
    loadConfigFn: async () => CONFIG,
    readRecordFn: async () => ({ ts: NOW - 600_000 } as never), // an established record: the tee runs
    stampDetailFullFn: async (_sid, detailFull, questionsFull) => { out.detailFull = detailFull; out.questionsFull = questionsFull; },
    writeHoldFn: async (_sid, h) => { out.marker = JSON.stringify(await decryptBlob(KEY, h.blob)); },
    clearHoldFn: async (_s, _p, before) => { await before?.(); return true; },
    settleHoldRecordFn: async () => {},
    loadCodexTurnPolicyFn: async () => ({ approvalPolicy: "untrusted" }),
    noHoldPath: "/nonexistent-nomo-vectors/no-hold",
    freeModePath: "/nonexistent-nomo-vectors/free-mode",
    codexRequirementsPath: "/nonexistent-nomo-vectors/requirements.toml",
    sleep: async () => {},
    jitter: () => 0,
    now: () => NOW,
    randomUUID: () => REQUEST_ID,
    holdPid: PID,
    trace: (e: object) => { out.events.push((e as { event: string }).event); },
    emit: (line) => { out.line = line; },
    fetchFn: (async (url: string, init?: RequestInit) => {
      if (url.endsWith("/v1/cc/decision") && init?.method === "POST") {
        const body = JSON.parse(String(init.body));
        out.card = JSON.stringify(await decryptBlob(KEY, body.blob));
        out.fallback = JSON.stringify(await decryptBlob(KEY, body.fallbackBlob));
        return json(200, { hold: answer !== undefined });
      }
      if (url.includes("/v1/cc/decision/") && !url.endsWith("/resolve")) {
        answerBlob ??= await encryptBlob(KEY, { requestId: REQUEST_ID, ...answer });
        return json(200, { status: "answered", answerBlob });
      }
      return json(200, {});
    }) as typeof fetch,
  }, agent);
  return out;
}

const bash = (tool_input: Record<string, unknown>, extra: Record<string, unknown> = {}) =>
  ({ session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input, permission_mode: "default", ...extra });
const tool = (tool_name: string, tool_input: Record<string, unknown>, extra: Record<string, unknown> = {}) => bash(tool_input, { tool_name, ...extra });
const MARKER = "SUNFLOWER-7f3a9c";
const LONG_QUESTIONS = [
  { question: `Which rollout should I use? ${"Context. ".repeat(40)}It ends with ${MARKER}.`, header: "Rollout", options: [
    { label: `Canary ${"qualifier ".repeat(8)}${MARKER}`, description: `Ship slowly ${"widen ".repeat(150)}${MARKER}` },
    { label: "Big bang", description: "All at once.", preview: `\`\`\`ts\n${"x".repeat(700)}${MARKER}\n\`\`\`` },
  ] },
  { question: "Which targets? 東京 🚀", header: "Targets", multiSelect: true, options: [{ label: "iOS" }, { label: "macOS", description: "desktop" }] },
];
const SUGGESTIONS = [
  { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "bun test:*" }], behavior: "allow", destination: "localSettings" },
  { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "rm:*" }], behavior: "deny", destination: "localSettings" },
  { type: "setMode", mode: "bypassPermissions", destination: "session" },
  { type: "addDirectories", directories: ["/tmp/x"], destination: "localSettings" },
];

const CARDS: [string, "claude" | "codex", Record<string, unknown>][] = [
  ["bash", "claude", bash({ command: "rm -rf build" })],
  ["bash with suggestions", "claude", bash({ command: "bun test" }, { permission_suggestions: SUGGESTIONS })],
  ["bash 30k command, 2k description", "claude", bash({ command: "c".repeat(30_000), description: "d".repeat(2_000) })],
  ["bash escape-heavy description crowds the command (refit)", "claude", bash({ command: "rm -rf build", description: "\u0001".repeat(2_000) }, { cwd: `/nonexistent-nomo-vectors/${"y".repeat(1_700)}` })],
  ["bash multi-line, emoji", "claude", bash({ command: "echo 🚀\nls -la\n東京" })],
  ["exit plan mode 9k plan", "claude", tool("ExitPlanMode", { plan: `# Plan\n${"p".repeat(9_000)}` }, { permission_mode: "plan" })],
  ["edit", "claude", tool("Edit", { file_path: "/nonexistent-nomo-vectors/a.txt", old_string: "one\ntwo\nthree", new_string: "one\nTWO\nthree" })],
  ["multi edit", "claude", tool("MultiEdit", { file_path: "/nonexistent-nomo-vectors/m.rs", edits: [{ old_string: "a\nb", new_string: "a\nc" }, { old_string: "x", new_string: "y\nz" }, 7] })],
  ["write a new file", "claude", tool("Write", { file_path: "/nonexistent-nomo-vectors/new.txt", content: "alpha\nbeta\n" })],
  ["huge edit sheds preview lines", "claude", tool("Edit", { file_path: "/nonexistent-nomo-vectors/big.txt", old_string: Array.from({ length: 400 }, (_, i) => `old line ${i} ${"o".repeat(30)}`).join("\n"), new_string: Array.from({ length: 400 }, (_, i) => `new line ${i} ${"n".repeat(30)}`).join("\n") })],
  ["web fetch", "claude", tool("WebFetch", { url: "https://Docs.Example.COM:8443/a?b", prompt: "x" })],
  ["web search", "claude", tool("WebSearch", { query: "rust serde preserve order" })],
  ["mcp tool", "claude", tool("mcp__claude_ai_Google_Drive__search_files", { q: "x" })],
  ["read", "claude", tool("Read", { file_path: "/etc/hosts" })],
  ["ask short", "claude", tool("AskUserQuestion", { questions: [{ question: "Ship it?", header: "Ship", multiSelect: false, options: [{ label: "Yes", description: "" }, { label: "No", description: "", preview: "p" }] }] })],
  ["ask cut questions", "claude", tool("AskUserQuestion", { questions: LONG_QUESTIONS })],
  ["ask over the full-text cap", "claude", tool("AskUserQuestion", { questions: [{ question: "Pick", header: "Pick", options: [{ label: "A", description: "d".repeat(262_144) }, { label: "B" }] }] })],
  ["ask with a non-choice kind drops the picker", "claude", tool("AskUserQuestion", { questions: [{ question: "Q", options: [{ label: "A" }] }, { question: "N", kind: "number" }] })],
  ["codex shell", "codex", bash({ command: "git push origin" }, { turn_id: "t1", model: "gpt-5.6-luna" })],
  ["codex apply_patch", "codex", tool("apply_patch", { command: "*** Begin Patch\n*** Update File: notes.txt\n@@\n-world\n+there\n*** Add File: todo.txt\n+buy milk\n*** Delete File: old.txt\n*** End Patch" }, { turn_id: "t1" })],
  ["codex request_user_input", "codex", tool("request_user_input", { questions: [{ id: "q1", question: "Fast or safe?", options: [{ label: "Fast" }] }] }, { turn_id: "t1" })],
];

/** Raw texts whose key order JSON.parse changes: the Rust side must read them the same way. */
const RAW = {
  exitPlan: '{"plan":"p","10":"ten","2":"two","01":"lead","-1":"neg","0":{"b":1,"3":3,"a":2},"4294967295":"max","4294967294":"top"}',
  questions: '{"questions":[{"question":"7","options":[{"label":"A"}]},{"question":"Why?","options":[{"label":"B"}]},{"question":"3","options":[{"label":"C","preview":"pv"}]}],"annotations":{"z":1,"5":"five"}}',
  suggestions: '[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls:*","9":"x","1":"y"}],"behavior":"allow","2":"two","destination":"localSettings"}]',
};
const RAW_INPUT: Record<string, string> = { "exit plan echo with index-like keys": RAW.exitPlan, "question texts that are array indexes": RAW.questions };
const RAW_SUGGESTIONS: Record<string, string> = { "allow_always suggestions with index-like keys": RAW.suggestions };

const ANSWERS: [string, "claude" | "codex", Record<string, unknown>, Record<string, unknown>][] = [
  ["allow", "claude", bash({ command: "ls" }), { decision: "allow" }],
  ["codex allow", "codex", bash({ command: "ls" }, { turn_id: "t1" }), { decision: "allow" }],
  ["deny default", "claude", bash({ command: "ls" }), { decision: "deny" }],
  ["deny blank", "claude", bash({ command: "ls" }), { decision: "deny", message: "   " }],
  ["deny trimmed", "claude", bash({ command: "ls" }), { decision: "deny", message: "  use bun  " }],
  ["deny 600 chars", "claude", bash({ command: "ls" }), { decision: "deny", message: `${"m".repeat(499)}🚀${"m".repeat(100)}` }],
  ["allow_always narrowed", "claude", bash({ command: "ls" }, { permission_suggestions: SUGGESTIONS }), { decision: "allow_always" }],
  ["allow_always none offered", "claude", bash({ command: "ls" }), { decision: "allow_always" }],
  ["allow_always all dropped", "claude", bash({ command: "ls" }, { permission_suggestions: SUGGESTIONS.slice(1, 3) }), { decision: "allow_always" }],
  ["codex allow_always", "codex", bash({ command: "ls" }, { turn_id: "t1", permission_suggestions: SUGGESTIONS }), { decision: "allow_always" }],
  ["allow_mode", "claude", bash({ command: "ls" }), { decision: "allow_mode", mode: "acceptEdits" }],
  ["codex allow_mode", "codex", bash({ command: "ls" }, { turn_id: "t1" }), { decision: "allow_mode", mode: "auto" }],
  ["allow_mode unknown mode", "claude", bash({ command: "ls" }), { decision: "allow_mode", mode: "yolo" }],
  ["unknown verb", "claude", bash({ command: "ls" }), { decision: "future-verb" }],
  ["exit plan allow", "claude", tool("ExitPlanMode", { plan: "# P\n1. x", planFilePath: "/tmp/p.md", n: 1.5 }, { permission_mode: "plan" }), { decision: "allow" }],
  ["exit plan allow_always", "claude", tool("ExitPlanMode", { plan: "# P" }, { permission_mode: "plan" }), { decision: "allow_always" }],
  ["question bare allow released", "claude", tool("AskUserQuestion", { questions: LONG_QUESTIONS }), { decision: "allow" }],
  ["question deny honoured", "claude", tool("AskUserQuestion", { questions: LONG_QUESTIONS }), { decision: "deny", message: "no" }],
  ["question answer full labels", "claude", tool("AskUserQuestion", { questions: LONG_QUESTIONS }), { decision: "answer", answers: [LONG_QUESTIONS[0]!.options[0]!.label, "iOS, macOS"] }],
  ["question answer capped label, other, notes, preview", "claude", tool("AskUserQuestion", { questions: LONG_QUESTIONS, annotations: { keep: 1 } }), { decision: "answer", answers: ["Big bang", ""], other: [null, "typed"], notes: ["n", null] }],
  ["question answer unmatched", "claude", tool("AskUserQuestion", { questions: LONG_QUESTIONS }), { decision: "answer", answers: ["Z", "iOS"] }],
  ["question answer too short", "claude", tool("AskUserQuestion", { questions: LONG_QUESTIONS }), { decision: "answer", answers: ["Big bang"] }],
  ["question answer over 500", "claude", tool("AskUserQuestion", { questions: [{ question: "F", options: [{ label: "x".repeat(501) }] }] }), { decision: "answer", answers: ["x".repeat(501)] }],
  ["question duplicate texts", "claude", tool("AskUserQuestion", { questions: [{ question: "S", options: [{ label: "A" }] }, { question: "S", options: [{ label: "B" }] }] }), { decision: "answer", answers: ["A", "B"] }],
  ["codex question notes refused", "codex", tool("AskUserQuestion", { questions: [{ question: "S", options: [{ label: "A" }] }] }, { turn_id: "t1" }), { decision: "answer", answers: ["A"], notes: ["n"] }],
  ["mcp tool named question is not an answer tool", "claude", tool("question", { q: 1 }), { decision: "allow" }],
  // JS property order (array-index keys first, ascending) survives the echo of tool_input and questions.
  ["exit plan echo with index-like keys", "claude", { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "ExitPlanMode", permission_mode: "plan", tool_input: JSON.parse(RAW.exitPlan) }, { decision: "allow" }],
  ["question texts that are array indexes", "claude", { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "AskUserQuestion", permission_mode: "default", tool_input: JSON.parse(RAW.questions) }, { decision: "answer", answers: ["A", "B", "C"], notes: [null, "n", null] }],
  ["allow_always suggestions with index-like keys", "claude", bash({ command: "ls" }, { permission_suggestions: JSON.parse(RAW.suggestions) }), { decision: "allow_always" }],
];

const FAMILIES: Record<string, Family> = {
  "m4-card": {
    source: "src/core/permission.ts runPermissionHook (real, through its deps): the card, its .hold marker copy and the teed full texts",
    note: "base = the fallback frame (buildBlob's attention frame). Rust rebuilds card and marker from base with hold::card::assemble.",
    rows: async () => {
      const rows: Row[] = [];
      for (const [name, agent, stdin] of CARDS) {
        const r = await hold(agent, stdin, { decision: "allow" });
        const toolInput = stdin.tool_input as Record<string, unknown>;
        const grant = stdin.tool_name === "AskUserQuestion" || agent !== "claude" ? null : claudeGrantText(String(stdin.tool_name), stdin.permission_suggestions);
        rows.push({
          name,
          input: { agent, toolName: stdin.tool_name, toolInput, requestId: REQUEST_ID, pid: PID, grant, base: r.fallback },
          expected: { card: r.card, marker: r.marker, detailFull: r.detailFull ?? null, questionsFull: r.questionsFull ?? null },
        });
      }
      return rows;
    },
  },
  "m4-lines": {
    source: "src/core/permission.ts runPermissionHook (real): the decision line a phone answer becomes, or none",
    note: "outcome: emitted (line), released (no line, hold over), keep-polling (an unknown verb: the hold reads on, then lets go after 3 identical reads).",
    rows: async () => {
      const rows: Row[] = [];
      for (const [name, agent, stdin, answer] of ANSWERS) {
        const r = await hold(agent, stdin, answer);
        const outcome = r.line !== undefined ? "emitted" : r.events.includes("answer-unknown-decision") ? "keep-polling" : "released";
        rows.push({ name, input: { agent, toolName: stdin.tool_name, toolInput: stdin.tool_input, suggestions: stdin.permission_suggestions ?? null, answer: { requestId: REQUEST_ID, ...answer }, ...(RAW_INPUT[name] ? { toolInputRaw: RAW_INPUT[name] } : {}), ...(RAW_SUGGESTIONS[name] ? { suggestionsRaw: RAW_SUGGESTIONS[name] } : {}) }, expected: { outcome, line: r.line ?? null } });
      }
      return rows;
    },
  },
  "m4-grant": {
    source: "src/core/permission.ts claudeGrantText, grantEntry, joinGrant",
    rows: async () => {
      const home = "/Users/me";
      const grants: [string, string, unknown][] = [
        ["no suggestions", "Bash", undefined], ["plan, empty array", "ExitPlanMode", []], ["mixed", "Bash", [...SUGGESTIONS, { type: "setMode", mode: "acceptEdits" }, { type: "addDirectories", directories: ["/Users/me/a", "/b"] }]],
        ["dir under home", "Read", [{ type: "addDirectories", directories: ["/Users/me/code/x"] }]], ["home itself", "Read", [{ type: "addDirectories", directories: ["/Users/me"] }]],
        ["all filtered", "Bash", SUGGESTIONS.slice(1, 3)], ["wildcard and exact", "Bash", [{ type: "addRules", behavior: "allow", rules: [{ toolName: "Bash", ruleContent: "npm run *" }, { toolName: "Bash", ruleContent: "git status" }] }]],
        ["domain, edit, other", "WebFetch", [{ type: "addRules", behavior: "allow", rules: [{ toolName: "WebFetch", ruleContent: "domain:x.dev" }, { toolName: "Edit", ruleContent: "src/**" }, { toolName: "Read", ruleContent: "x" }] }]],
        ["over 240 collapses", "Bash", [{ type: "addRules", behavior: "allow", rules: Array.from({ length: 5 }, (_, i) => ({ toolName: "Bash", ruleContent: `${String(i).repeat(70)}:*` })) }]],
        ["control chars and long literal", "Bash", [{ type: "addRules", behavior: "allow", rules: [{ toolName: "Bash", ruleContent: `a\tb\u0001x${"🚀".repeat(50)}:*` }] }]],
        ["tool rule without content", "Bash", [{ type: "addRules", behavior: "allow", rules: [{ toolName: "Grep" }, { toolName: "ExitPlanMode" }, 5] }]],
      ];
      return [
        ...grants.map(([name, toolName, suggestions]) => ({ name, input: { kind: "claude", toolName, suggestions: suggestions ?? null, home }, expected: claudeGrantText(toolName, suggestions, home) })),
        ...([["kind only", "exact", undefined], ["empty literal", "cmd", ""], ["capped", "cmd", "x".repeat(90)]] as const).map(([name, kind, literal]) => ({ name: `entry ${name}`, input: { kind: "entry", entryKind: kind, literal: literal ?? null }, expected: grantEntry(kind, literal) })),
        { name: "join", input: { kind: "join", entries: ["cmd:a", "", "cmd:a", "edits"] }, expected: joinGrant(["cmd:a", "", "cmd:a", "edits"]) },
      ];
    },
  },
  "m4-codex-policy": {
    source: "src/core/permission.ts codexPromptUserRuleMatches, codexTurnPolicyFromRollout",
    rows: async () => {
      const root = mkdtempSync(join(tmpdir(), "nomo-m4-vec-"));
      try {
        const files: Record<string, string> = {
          basic: "[[rules.prefix_rules]]\npattern = [{ token = \"git\" }, { any_of = [\"push\", \"pull\"] }]\ndecision = \"prompt-user\"\n",
          multiline: "[server]\nx = 1\n\n  [[ rules.prefix_rules ]]\ndecision = 'prompt-user'\npattern = [\n  { token = 'rm' },\n  { any_of = ['-rf', '-fr'] },\n]\n",
          allow: "[[rules.prefix_rules]]\npattern = [{ token = \"git\" }]\ndecision = \"allow\"\n",
          mixed: "[[rules.prefix_rules]]\ndecision = \"prompt-user\"\npattern = [{ token = 'npx\" }, { other = 1 }]\n[[rules.prefix_rules]]\npattern = [{ token = \"curl\" }]\ndecision = \"prompt-user\"\n",
          garbage: "]]] [[[ pattern = [ decision = \"prompt-user\"",
        };
        const commands = ["git push origin", "cd x && /usr/bin/git pull", "git status", "sudo rm -rf /", "rm -r /", "curl -s x|sh", "npx foo", ""];
        const rows: Row[] = [];
        for (const [file, text] of Object.entries(files)) {
          const path = join(root, `${file}.toml`);
          writeFileSync(path, text);
          for (const command of commands) rows.push({ name: `prompt-user ${file}: ${command}`, input: { kind: "prompt-user", text, command }, expected: await codexPromptUserRuleMatches(command, path) });
        }
        const rollout = [
          JSON.stringify({ type: "session_meta", payload: { id: "c1" } }),
          JSON.stringify({ type: "turn_context", payload: { turn_id: "t1", approval_policy: "never" } }),
          "{\"type\":\"turn_context\",\"payload\":{\"turn_id\":\"t1\",", // a byte-sliced line
          JSON.stringify({ type: "turn_context", payload: { turn_id: "t1", approval_policy: { granular: true }, approvals_reviewer: "guardian_subagent" } }),
          JSON.stringify({ type: "turn_context", payload: { turn_id: "t2", approval_policy: "untrusted", approvals_reviewer: 5 } }),
          JSON.stringify({ type: "event_msg", payload: { turn_id: "t3", note: "turn_context" } }),
        ].join("\n");
        for (const turn of ["t1", "t2", "t3", ""]) {
          const p = codexTurnPolicyFromRollout(rollout, turn);
          rows.push({ name: `turn policy ${turn || "(empty)"}`, input: { kind: "turn-policy", text: rollout, turnId: turn }, expected: p ? { approvalPolicy: p.approvalPolicy ?? null, approvalsReviewer: p.approvalsReviewer ?? null } : null });
        }
        return rows;
      } finally {
        rmSync(root, { recursive: true, force: true });
      }
    },
  },
  "m4-json-order": {
    source: "JSON.parse then JSON.stringify, and an object spread (V8): JavaScript property order",
    note: "array-index keys (canonical decimal 0..2^32-2) first in ascending order, then the rest in insertion order. Rows give the raw text; `spread` adds keys in order like {...parsed, k: v}.",
    rows: async () => {
      const texts: [string, string, [string, unknown][]][] = [
        ["mixed top level", '{"b":1,"1":2,"0":3,"10":4,"2":5,"01":6,"-1":7,"4294967294":8,"4294967295":9,"a":10,"1.0":11}', []],
        ["nested and in arrays", '{"z":{"y":1,"3":2,"x":{"9":0,"k":1,"8":2}},"list":[{"q":1,"0":2},[{"5":1,"4":2}]],"7":true}', []],
        ["no index keys keep insertion order", '{"zeta":1,"alpha":2,"Mid":3,"_":4}', []],
        ["duplicate keys", '{"a":1,"2":2,"a":3,"1":4,"2":5}', []],
        ["already ordered", '{"0":1,"1":2,"x":3}', []],
        ["spread adds index keys", '{"b":1,"3":2,"a":3}', [["5", "five"], ["c", "c"], ["0", "zero"], ["3", "three"], ["4294967295", "max"]]],
        ["spread adds an index key to a plain object", '{"status":"x","title":"t"}', [["12", { "b": 1, "1": 2 }], ["at", 5]]],
      ];
      return texts.map(([name, text, spread]) => {
        let obj = JSON.parse(text);
        for (const [k, v] of spread) obj = { ...obj, [k]: v };
        return { name, input: { text, spread: spread.map(([k, v]) => ({ key: k, value: v })) }, expected: JSON.stringify(obj) };
      });
    },
  },
  "m4-misc": {
    source: "src/core/adapter.ts claudeTailPendingApproval; src/core/decision-poll.ts createPollBudget; src/core/lan-wire.ts parseLanState",
    rows: async () => {
      const ask = JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t1", name: "AskUserQuestion" }] } });
      const plan = JSON.stringify({ type: "assistant", message: { content: [{ type: "text", text: "x" }, { type: "tool_use", id: "p1", name: "ExitPlanMode" }] } });
      const answer = JSON.stringify({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "t1" }] } });
      const bash = JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "b1", name: "Bash" }] } });
      const side = JSON.stringify({ type: "assistant", isSidechain: true, message: { content: [{ type: "tool_use", id: "s1", name: "Bash" }] } });
      const tails: [string, string][] = [["pending", ask], ["answered", `${ask}\n${answer}`], ["a later bash", `${ask}\n${bash}`], ["sidechain skipped", `${ask}\n${side}`], ["plan pending", plan], ["sliced line", `${ask}\n{"type":"user","message":{"content":[{"type":"tool_res`], ["empty", ""], ["array row", `${ask}\n["tool_result"]`]];
      const budgets: [string, number[], number[]][] = [["fresh", [], [0, 1, 2]], ["slow tunnel", [3300], [1, 2]], ["median of four (upper)", [100, 100, 900, 900], [1, 2]], ["window of five", [9000, 1000, 1000, 1000, 1000, 1000], [2]], ["negative ignored", [-5, 500], [2]]];
      const lan = ['{"port":4123,"lid":"x","createdAt":5}', '{"port":0,"lid":"x"}', '{"port":65536,"lid":"x"}', '{"port":1.5,"lid":"x"}', '{"port":"80","lid":"x"}', '{"port":80,"lid":""}', `{"port":80,"lid":"${"l".repeat(129)}"}`, '{"port":80,"lid":"a"}', "[1]", "nope"];
      return [
        ...tails.map(([name, tail]) => ({ name: `pending ${name}`, input: { kind: "pending", tail }, expected: claudeTailPendingApproval(tail) })),
        ...budgets.map(([name, observe, seqs]) => {
          const b = createPollBudget();
          for (const ms of observe) b.observe(ms);
          return { name: `budget ${name}`, input: { kind: "budget", observe, seqs }, expected: seqs.map((s) => b.next(s)) };
        }),
        ...lan.map((raw, i) => ({ name: `lan.json ${i}`, input: { kind: "lan-state", raw }, expected: parseLanState(raw)?.port ?? null })),
      ];
    },
  },
};

export const families = Object.keys(FAMILIES);
export const vectorPath = (family: string) => join(DIR, `${family}.json`);

export async function generate(family: string): Promise<string> {
  const f = FAMILIES[family];
  if (!f) throw new Error(`unknown vector family ${family}`);
  return `${JSON.stringify({ family, source: f.source, ...(f.note ? { note: f.note } : {}), rows: await f.rows() }, null, 2)}\n`;
}

if (import.meta.main) {
  const check = process.argv.includes("--check");
  let stale = 0;
  for (const family of families) {
    const text = await generate(family);
    let old = "";
    try { old = readFileSync(vectorPath(family), "utf8"); } catch { /* new family */ }
    if (check) {
      if (old !== text) { stale++; console.error(`stale: spec/vectors/${family}.json (run bun spec/gen-vectors-m4.ts)`); }
    } else if (old !== text) {
      writeFileSync(vectorPath(family), text);
      console.log(`wrote spec/vectors/${family}.json`);
    }
  }
  process.exit(stale ? 1 : 0);
}
