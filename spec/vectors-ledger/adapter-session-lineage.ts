// Session/process lineage rows the ledger had no vector for: the provisional pid matcher's ancestor
// fallback and miss, the Codex child-session ghost negatives, and the tty-preserving TUI candidates.
import { codexChildSessionGhost, codexTuiCandidates, filterCodexTuis, findProvisionalForPid, parseCodexProcs } from "../../src/core/adapter";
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
  source: "src/core/adapter.ts findProvisionalForPid, codexChildSessionGhost, codexTuiCandidates (filterCodexTuis = its pid-only projection)",
  note: "findProvisionalForPid: input.ancestors maps a pid to its ancestor chain (missing = none). codexTuiCandidates: input.rows are parseCodexProcs rows; expected.pids is filterCodexTuis.",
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
    return rows;
  },
};
export default family;
