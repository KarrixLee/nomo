// NOM-166 edit diffs (src/core/permission.ts): parseV4APatch (Codex apply_patch) and buildPermissionDiff for
// Claude Code Edit / MultiEdit / Write, with buildPermissionDetail's rendered V4A. A Write over an existing
// file is diffed against the file on disk, so those rows stage the old file in a temp dir (path → "<root>").
// Mirrors permission.test.ts › NOM-166 diff parsing.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildPermissionDetail, buildPermissionDiff, parseV4APatch } from "../../src/core/permission";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { check, expand, sha256 } from "./hold-card";

const family: LedgerFamily = {
  source: "src/core/permission.ts parseV4APatch, buildPermissionDiff, buildPermissionDetail (rendered V4A)",
  note: "parse rows: expected.files = parseV4APatch(patch). edit rows: expected.files = buildPermissionDiff(toolName, toolInput) (null = undefined) and expected.v4a = buildPermissionDetail(toolName, toolInput). Write rows: input.old (when present) is written to input.toolInput.file_path first (\"<root>\" = a fresh temp dir; absent old = no such file); paths in expected are rewritten to \"<root>\". The seeded row lists 300 Edit cases [old_string, new_string] (the TS test's LCG, pre-rolled) with [added, removed, hunkCount, v4a] each; every case is a minimal edit script (added + removed = |a| + |b| − 2·LCS). The cap row is pinned by counts, hunk count and sha256 of JSON.stringify(files). Text specs as in ledger-hold-card.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const root = mkdtempSync(join(tmpdir(), "nomo-hold-diff-"));
    const rel = <T>(v: T): T => JSON.parse(JSON.stringify(v ?? null).split(root).join("<root>"));
    try {
      // ---- V4A parse ----
      const patch = "*** Begin Patch\n*** Delete File: old.txt\n*** Update File: a.ts\n*** Move to: b.ts\n@@ function f() {\n x\n-y\n*** End Patch";
      const parsed = parseV4APatch(patch);
      check(parsed[0].removed === null && parsed[1].kind === "renamed" && parsed[1].from === "a.ts" && parsed[1].hunks[0].header === "function f() {", "V4A delete/move/header");
      rows.push({ name: "parse V4A delete move and context header", input: { patch }, expected: { files: parsed } });

      // ---- Edit / MultiEdit / Write ----
      type EditIn = { toolName: string; toolInput: Record<string, unknown>; old?: unknown };
      const edit = (name: string, a: EditIn, pin = false) => {
        const ti = expand(a.toolInput) as Record<string, unknown>;
        let fp = ti.file_path as string;
        if (typeof fp === "string" && fp.startsWith("<root>")) { fp = fp.replace("<root>", root); ti.file_path = fp; }
        if (a.old !== undefined) writeFileSync(fp, expand(a.old) as string);
        const files = buildPermissionDiff(a.toolName, ti);
        const v4a = buildPermissionDetail(a.toolName, ti);
        const expected = pin && files
          ? { kind: files[0].kind, added: files[0].added, removed: files[0].removed, hunks: files[0].hunks.length, filesSha256: sha256(rel(JSON.stringify(files))), v4aSha256: sha256(rel(v4a)), v4aLines: v4a.split("\n").length }
          : { files: rel(files ?? null), v4a: rel(v4a) };
        rows.push({ name: `edit ${name}`, input: a, expected });
        return { files, v4a };
      };

      // seeded minimal-edit-script cases (the TS test's generator, pre-rolled into the input)
      let seed = 7;
      const rnd = (n: number) => Math.floor(((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648) * n);
      const cases: [string, string][] = [];
      const results: [number, number, number, string][] = [];
      for (let c = 0; c < 300; c++) {
        const a = Array.from({ length: rnd(14) }, () => "abcd"[rnd(4)]);
        const b = Array.from({ length: rnd(14) }, () => "abcd"[rnd(4)]);
        const lcs = Array.from({ length: a.length + 1 }, () => new Array<number>(b.length + 1).fill(0));
        for (let i = a.length - 1; i >= 0; i--) for (let j = b.length - 1; j >= 0; j--)
          lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
        const ti = { file_path: "/p", old_string: a.join("\n"), new_string: b.join("\n") };
        const d = buildPermissionDiff("Edit", ti)![0];
        check(d.added + d.removed! === a.length + b.length - 2 * lcs[0][0], `seeded case ${c} not minimal`);
        cases.push([ti.old_string, ti.new_string]);
        results.push([d.added, d.removed!, d.hunks.length, buildPermissionDetail("Edit", ti)]);
      }
      rows.push({ name: "edit seeded minimal edit scripts", input: { toolName: "Edit", file_path: "/p", cases }, expected: { results } });

      edit("Edit shared lines become context", { toolName: "Edit", toolInput: { file_path: "/p/a.ts", old_string: "one\ntwo\nthree", new_string: "one\nTWO\nthree" } });
      edit("Edit one changed line", { toolName: "Edit", toolInput: { file_path: "/p/a.ts", old_string: "two", new_string: "TWO" } });
      check(edit("Edit file_path only (OpenCode mapped) has no diff", { toolName: "Edit", toolInput: { file_path: "/p/a.ts" } }).files === undefined, "OpenCode Edit no diff");

      const sixty = Array.from({ length: 60 }, (_, i) => `row ${i}`);
      const scattered = edit("Edit scattered changes in a 60-line old_string", { toolName: "Edit", toolInput: {
        file_path: "/p/a.ts", old_string: sixty.join("\n"), new_string: sixty.map((l, i) => (i === 5 || i === 30 || i === 55 ? `${l}!` : l)).join("\n"),
      } });
      check(scattered.files![0].added === 3 && scattered.files![0].removed === 3 && scattered.files![0].hunks.length === 3, "scattered 3 hunks");
      const multi = edit("MultiEdit one hunk per edit", { toolName: "MultiEdit", toolInput: { file_path: "/p/a.ts", edits: [{ old_string: "a", new_string: "b" }, { old_string: "c", new_string: "" }] } });
      check(multi.files![0].hunks.length === 2, "multiedit 2 hunks");
      check(edit("Write to a missing file is added", { toolName: "Write", toolInput: { file_path: "/does/not/exist/new.txt", content: "x\ny\n" } }).files![0].kind === "added", "missing file added");

      const new13 = { $lines: "new ", from: 0, to: 13 };
      const w16 = edit("Write 16 lines over by 13", { toolName: "Write", old: { $lines: "old ", from: 0, to: 16 }, toolInput: { file_path: "<root>/retry.ts", content: new13 } });
      check(w16.files![0].added === 13 && w16.files![0].removed === 16 && w16.v4a.split("\n").filter((l) => l.startsWith("-")).length === 16, "16 over by 13");
      const one = edit("Write one changed line in 500", { toolName: "Write", old: { $lines: "line ", from: 0, to: 500 }, toolInput: {
        file_path: "<root>/big.ts", content: { $cat: [{ $lines: "line ", from: 0, to: 250 }, "CHANGED\n", { $lines: "line ", from: 251, to: 500 }] },
      } });
      check(one.files![0].hunks[0].lines.length === 8, "one change, 3 context each side");
      const tenParts: unknown[] = [];
      for (let k = 0; k < 10; k++) tenParts.push({ $lines: "line ", from: k === 0 ? 0 : (k - 1) * 100 + 51, to: k * 100 + 50 }, `CHANGED ${k * 100 + 50}\n`);
      tenParts.push({ $lines: "line ", from: 951, to: 1000 });
      const ten = edit("Write ten scattered changes in 1000", { toolName: "Write", old: { $lines: "line ", from: 0, to: 1000 }, toolInput: { file_path: "<root>/scatter.ts", content: { $cat: tenParts } } });
      check(ten.files![0].added === 10 && ten.files![0].removed === 10 && ten.files![0].hunks.length === 10 && ten.v4a.split("\n").filter((l) => l === "@@").length === 10, "ten hunks, one block");
      const merged = edit("Write overlapping context merges", { toolName: "Write", old: { $lines: "line ", from: 0, to: 40 }, toolInput: {
        file_path: "<root>/merge.ts",
        content: { $cat: [{ $lines: "line ", from: 0, to: 10 }, { $lines: "line ", from: 11, to: 16 }, "ins a\nins b\n", { $lines: "line ", from: 16, to: 30 }, "THIRTY\n", { $lines: "line ", from: 31, to: 40 }] },
      } });
      check(merged.files![0].added === 3 && merged.files![0].removed === 2 && merged.files![0].hunks.length === 2, "merge into 2 hunks");
      // Past the Myers edit cap: a half rotation of 20k lines needs 20k edits (cap 2000) → one del block + one add block.
      const cap = edit("Write over the diff cap", { toolName: "Write", old: { $lines: "l", from: 0, to: 20000 }, toolInput: {
        file_path: "<root>/rotated.txt", content: { $cat: [{ $lines: "l", from: 10000, to: 20000 }, { $lines: "l", from: 0, to: 10000 }] },
      } }, true);
      check(cap.files![0].added === 20000 && cap.files![0].removed === 20000 && cap.files![0].hunks.length === 1, "over the cap → one block");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
    return rows;
  },
};
export default family;
