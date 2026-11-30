// Session/process lineage rows the ledger had no vector for: the provisional pid matcher's ancestor
// fallback and miss, the Codex child-session ghost negatives, the tty-preserving TUI candidates, the Claude
// fork-replay / clear predecessor classifiers, and the Codex desktop-app pick (helpers and copies).
import {
  claudeClearPredecessor, claudeForkResumePredecessor, codexChildSessionGhost, codexDesktopAppPid, codexTuiCandidates, filterCodexTuis,
  findProvisionalForPid, parseCodexProcs,
} from "../../src/core/adapter";
import type { TrackedSessionLite } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const PS_FIXTURE = [
  "  333 ??       /System/Library/CoreServices/powerd.bundle/powerd",
  " 8750 ??       /Applications/Codex.app/Contents/Resources/codex app-server --analytics-default-enabled",
  "61648 ??       /Users/karrix/.cursor/extensions/openai.chatgpt/bin/codex app-server --analytics-default-enabled",
  "16029 ttys017  codex",
  "33198 ttys018  codex resume",
  " 2500 ??       /Users/karrix/.bun/bin/bun /path/dist/cc-watchdog.mjs",
].join("\n");

const family: LedgerFamily = {
  source: "src/core/adapter.ts findProvisionalForPid, codexChildSessionGhost, codexTuiCandidates (filterCodexTuis = its pid-only projection), claudeForkResumePredecessor, claudeClearPredecessor, codexDesktopAppPid",
  note: "findProvisionalForPid: input.ancestors maps a pid to its ancestor chain (missing = none). codexTuiCandidates: input.rows are parseCodexProcs rows; expected.pids is filterCodexTuis. codexDesktopAppPid: input.ps is ps text (parseCodexProcs) or input.rows the parsed rows. Null = undefined.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const provs = [{ sessionId: "codex-pid-16029", pid: 16029 }, { sessionId: "codex-pid-500", pid: 500 }];
    for (const [name, provisionals, hookPid, ancestors] of [
      ["an ancestor of the hook pid matches", provs, 99999, { 99999: [7777, 16029, 1] }],
      ["neither the pid nor an ancestor matches", provs, 123, { 123: [456, 789] }],
      ["no provisionals", [], 16029, {}],
    ] as const) {
      const sessionId = findProvisionalForPid([...provisionals], hookPid, (pid) => [...((ancestors as Record<number, readonly number[]>)[pid] ?? [])]);
      rows.push({ name: `findProvisionalForPid ${name}`, input: { provisionals, hookPid, ancestors }, expected: { sessionId } });
    }
    const real: TrackedSessionLite = { sessionId: "019f480f-6b91-real", pid: 81879, agent: "codex" };
    const ghosts: [string, string, string, number, TrackedSessionLite[]][] = [
      ["a child id with rollout content is never a ghost", "019f480f-6b91-real2", '{"timestamp":"2026-07-10T00:00:00Z","type":"session_meta"}', 81879, [real]],
      ["no other session on the pid", "new-id", "", 4242, [real]],
      ["no tracked sessions", "new-id", "", 4242, []],
      ["a claude record on the same pid does not count", "new-id", "", 81879, [{ sessionId: "cc", pid: 81879 }]],
      ["the session's own id does not count", "same-id", "", 81879, [{ sessionId: "same-id", pid: 81879, agent: "codex" }]],
    ];
    for (const [name, sessionId, transcriptPrefix, hookPid, tracked] of ghosts) {
      rows.push({ name: `codexChildSessionGhost ${name}`, input: { sessionId, transcriptPrefix, hookPid, tracked }, expected: { ghost: codexChildSessionGhost(sessionId, transcriptPrefix, hookPid, tracked) } });
    }
    const fixture = parseCodexProcs(PS_FIXTURE);
    for (const [name, procRows, known] of [
      ["survivors keep their tty", fixture, []],
      ["a tty-holding codex app-server is surfaced", parseCodexProcs("42 ttys001  /usr/local/bin/codex app-server"), []],
      ["one known pid is excluded", fixture, [16029]],
      ["every known pid is excluded", fixture, [16029, 33198]],
    ] as const) {
      const set = new Set<number>(known);
      rows.push({ name: `codexTuiCandidates ${name}`, input: { rows: procRows, knownPids: known }, expected: { candidates: codexTuiCandidates([...procRows], set), pids: filterCodexTuis([...procRows], set).map((r) => r.pid) } });
    }
    const oldId = "11111111-2222-4333-8444-555555555555";
    const newId = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    for (const [name, command] of [
      ["fork replay with a transcript path", `claude --fork-session --resume /Users/x/.claude/projects/p/${oldId}.jsonl --reply-on-resume`],
      ["fork replay with --resume= and a quoted path holding a space", `claude --fork-session --resume="/Users/x/a b/${oldId}.jsonl" --reply-on-resume`],
      ["a plain resume is not a fork replay", `claude --resume ${oldId}`],
      ["a fork without --reply-on-resume is not a replay", `claude --fork-session --resume ${oldId}.jsonl`],
    ] as const) rows.push({ name: `claudeForkResumePredecessor ${name}`, input: { command }, expected: { predecessor: claudeForkResumePredecessor(command) ?? null } });
    const foreign: TrackedSessionLite[] = [
      { sessionId: "oc", pid: 42, ts: 30, agent: "opencode" },
      { sessionId: "future", pid: 42, ts: 40, agent: "somethingnew" as never },
    ];
    for (const [name, tracked] of [
      ["newest same-pid claude row only", [
        { sessionId: oldId, pid: 42, ts: 10 }, { sessionId: "newer-old", pid: 42, ts: 20 },
        { sessionId: "codex", pid: 42, ts: 30, agent: "codex" }, { sessionId: "other-pid", pid: 99, ts: 40 },
      ]],
      ["an opencode row and an unknown literal on the pid are never retired", foreign],
      ["a keyless row behind newer foreign rows still matches", [...foreign, { sessionId: oldId, pid: 42, ts: 10 }]],
      ["an explicit agent claude matches", [{ sessionId: oldId, pid: 42, ts: 10, agent: "claude" }]],
    ] as [string, TrackedSessionLite[]][]) {
      rows.push({ name: `claudeClearPredecessor ${name}`, input: { sessionId: newId, hookPid: 42, tracked }, expected: { predecessor: claudeClearPredecessor(newId, 42, tracked) ?? null } });
    }
    const PS_DESKTOP = [
      "83329 ??       /Applications/ChatGPT.app/Contents/MacOS/ChatGPT",
      "83396 ??       /Applications/ChatGPT.app/Contents/Resources/codex -c features.code_mode_host=true app-server",
      "83409 ??       /Applications/ChatGPT.app/Contents/Frameworks/Codex Framework.framework/Versions/151.0/Helpers/Codex (Renderer).app/Contents/MacOS/Codex (Renderer) --type=renderer",
      "16029 ttys017  codex",
    ].join("\n");
    for (const [name, ps] of [
      ["the app's own executable, not the app-server or renderer helper", PS_DESKTOP],
      ["helpers alone are no app", PS_DESKTOP.split("\n").slice(1).join("\n")],
      ["a lone terminal TUI is no app", "16029 ttys017  codex"],
    ] as const) rows.push({ name: `codexDesktopAppPid ${name}`, input: { ps }, expected: { pid: codexDesktopAppPid(parseCodexProcs(ps)) ?? null } });
    const copies = [
      { pid: 1, args: "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT" },
      { pid: 2, args: "/Users/x/Applications/ChatGPT.app/Contents/MacOS/ChatGPT" },
    ];
    rows.push({ name: "codexDesktopAppPid two app processes (one a ~/Applications copy) is no guess", input: { rows: copies }, expected: { pid: codexDesktopAppPid(copies) ?? null } });
    return rows;
  },
};
export default family;
