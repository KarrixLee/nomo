// Codex sessions-tree scans the ledger had no vector for: the cwd+recency fallback picking by mtime (not
// filename order) inside ONE day dir, and the filename-only rollout-exists scan's negatives (a non-rollout
// file carrying the id, an empty id, a missing sessions tree).
import { mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { codexNewestRolloutForCwd, codexRolloutExistsForSession } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const metaFor = (cwd: string) => `${JSON.stringify({ timestamp: "2026-07-10T02:00:00Z", type: "session_meta", payload: { id: "x", cwd } })}\n`;

const family: LedgerFamily = {
  source: "src/core/adapter.ts codexNewestRolloutForCwd(cwd, home), codexRolloutExistsForSession(sessionId, home)",
  note: "input.files: CODEX_HOME-relative path → { text, mtimeMs }. Paths in expected are rewritten to <root> (= CODEX_HOME). home \"<missing>\" = a CODEX_HOME that does not exist. Null = undefined.",
  rows: async () => {
    const rows: LedgerRow[] = [];
    const day = "sessions/2026/07/10";
    const sid = "019f4a6a-1111-7ed3-8f0a-abcabcabcabc";
    const newest: Record<string, { text: string; mtimeMs: number }> = {
      [`${day}/rollout-2026-07-10T01-00-00-aaa.jsonl`]: { text: metaFor("/x/proj"), mtimeMs: 1000 },
      [`${day}/rollout-2026-07-10T02-00-00-bbb.jsonl`]: { text: metaFor("/elsewhere"), mtimeMs: 3000 },
      [`${day}/rollout-2026-07-10T03-00-00-ccc.jsonl`]: { text: metaFor("/x/proj"), mtimeMs: 2000 },
    };
    const exists: Record<string, { text: string; mtimeMs: number }> = {
      [`${day}/rollout-2026-07-10T01-00-00-${sid}.jsonl`]: { text: "", mtimeMs: 1000 },
      [`${day}/notes-019f4a6a-2222.txt`]: { text: "", mtimeMs: 1000 },
    };
    const withTree = async <T>(files: Record<string, { text: string; mtimeMs: number }>, fn: (home: string) => Promise<T>): Promise<T> => {
      const home = mkdtempSync(join(tmpdir(), "nomo-vec-codex-home-"));
      try {
        for (const [rel, { text, mtimeMs }] of Object.entries(files)) {
          const p = join(home, rel);
          mkdirSync(join(p, ".."), { recursive: true });
          writeFileSync(p, text);
          utimesSync(p, new Date(mtimeMs), new Date(mtimeMs));
        }
        return await fn(home);
      } finally {
        rmSync(home, { recursive: true, force: true });
      }
    };
    const rel = (home: string, p: string | undefined) => (p === undefined ? null : p.replace(home, "<root>"));
    for (const [name, cwd] of [
      ["newest mtime in one day dir beats a later filename", "/x/proj"],
      ["no rollout in that cwd", "/never/seen"],
    ] as const) {
      const path = await withTree(newest, async (home) => rel(home, await codexNewestRolloutForCwd(cwd, home)));
      rows.push({ name: `codexNewestRolloutForCwd ${name}`, input: { files: newest, cwd }, expected: { path } });
    }
    for (const [name, id] of [
      ["a rollout filename carrying the id", sid],
      ["an id no rollout carries", "019f4a6a-88ad-7ed3-8f0a-cdfcc32ff98f"],
      ["a non-rollout file carrying the id does not count", "019f4a6a-2222"],
      ["an empty id never matches", ""],
    ] as const) {
      const found = await withTree(exists, (home) => codexRolloutExistsForSession(id, home));
      rows.push({ name: `codexRolloutExistsForSession ${name}`, input: { files: exists, sessionId: id }, expected: { exists: found } });
    }
    rows.push({ name: "codexRolloutExistsForSession a missing sessions tree is false", input: { files: {}, sessionId: "x", home: "<missing>" },
      expected: { exists: await codexRolloutExistsForSession("x", "/nonexistent/codex-home") } });
    return rows;
  },
};
export default family;
