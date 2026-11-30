// sessionBranch rows the ledger had no vector for: a cached gitDir that stops resolving falls back to a
// FRESH walk from the pinned cwd, else no branch. Layout rows like m2-folder's resolveGitDir.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { sessionBranch } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

type Entry = { path: string; kind: "dir" | "file"; content?: string };

const family: LedgerFamily = {
  source: "src/core/shared.ts sessionBranch({cwd, gitDir})",
  note: "Each row builds `layout` under a fresh temp root; input.cwd and input.gitDir are relative to that root (null = absent). expected branch null = no branch key.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const repo: Entry[] = [{ path: "r/.git", kind: "dir" }, { path: "r/.git/HEAD", kind: "file", content: "ref: refs/heads/main\n" }];
    const cases: [string, Entry[], string | null, string | null][] = [
      ["dead cached gitDir falls back to a fresh walk", repo, "r", "r/gone/worktrees/x"],
      ["dead cached gitDir and no repo: no branch", [{ path: "bare", kind: "dir" }], "bare", "bare/gone"],
      ["live cached gitDir answers without a walk", [...repo, { path: "elsewhere", kind: "dir" }], "elsewhere/does/not/exist", "r/.git"],
      ["cached gitDir with an unreadable HEAD re-derives the same dir: no branch", [{ path: "r/.git", kind: "dir" }], "r", "r/.git"],
    ];
    for (const [name, layout, cwd, gitDir] of cases) {
      const root = mkdtempSync(join(tmpdir(), "nomo-ledger-folder-"));
      try {
        for (const e of layout) {
          const p = join(root, e.path);
          if (e.kind === "dir") mkdirSync(p, { recursive: true });
          else { mkdirSync(join(p, ".."), { recursive: true }); writeFileSync(p, e.content ?? ""); }
        }
        const branch = sessionBranch({ ...(cwd !== null ? { cwd: join(root, cwd) } : {}), ...(gitDir !== null ? { gitDir: join(root, gitDir) } : {}) });
        rows.push({ name: `sessionBranch ${name}`, input: { layout, cwd, gitDir }, expected: { branch: branch ?? null } });
      } finally {
        rmSync(root, { recursive: true, force: true });
      }
    }
    return rows;
  },
};
export default family;
