// Host-agent fingerprints and the Devin session reader the ledger had no vector for: cursorHostInvocation
// on a genuine Claude/Codex hook and on junk payloads, devinHostInvocation on no env and non-object
// payloads, and devinSessionMeta's blank-field drop, missing row/db and unsafe-id refusal.
import { Database } from "bun:sqlite";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { cursorHostInvocation, devinHostInvocation, devinSessionMeta } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const UNDEFINED = "<undefined>";
type Env = Record<string, string | undefined>;

const family: LedgerFamily = {
  source: "src/core/adapter.ts cursorHostInvocation(input, env), devinHostInvocation(input, env), devinSessionMeta(sessionId, db)",
  note: `input.payload "${UNDEFINED}" = no payload at all (undefined). devinSessionMeta rows read a sessions.db built from input.rows (columns id, working_directory, model, title; null = SQL NULL); db "<missing>" = a path that does not exist.`,
  rows: () => {
    const rows: LedgerRow[] = [];
    const payload = (p: unknown) => (p === UNDEFINED ? undefined : p);
    const cursor: [string, unknown, Env][] = [
      ["a genuine Claude Code hook under VS Code", { session_id: "s", hook_event_name: "Stop" }, { HOME: "/x", TERM_PROGRAM: "vscode" }],
      ["no payload, no env", UNDEFINED, {}],
      ["a string payload naming the key", "cursor_version", {}],
      ["a null payload", null, {}],
      ["CURSOR_VERSION present", {}, { CURSOR_VERSION: "1.7.52" }],
      ["CURSOR_VERSION empty, no payload", UNDEFINED, { CURSOR_VERSION: "" }],
      ["a payload cursor_version key", { hook_event_name: "PreToolUse", cursor_version: "1.7.52" }, {}],
    ];
    for (const [name, p, env] of cursor) rows.push({ name: `cursorHostInvocation ${name}`, input: { payload: p, env }, expected: { host: cursorHostInvocation(payload(p), env) } });
    const devin: [string, unknown, Env][] = [
      ["a Devin payload under DEVIN_PROJECT_DIR", { session_id: "brawny-shirt", prompt_id: "p" }, { DEVIN_PROJECT_DIR: "/w" }],
      ["a real Claude payload under an inherited Devin env", { session_id: "s", transcript_path: "/x.jsonl" }, { DEVIN_PROJECT_DIR: "/w" }],
      ["no env", { session_id: "s" }, {}],
      ["no payload under DEVIN_PROJECT_DIR", UNDEFINED, { DEVIN_PROJECT_DIR: "/w" }],
      ["an array payload under DEVIN_PROJECT_DIR", ["x"], { DEVIN_PROJECT_DIR: "/w" }],
      ["a null payload under DEVIN_PROJECT_DIR", null, { DEVIN_PROJECT_DIR: "/w" }],
    ];
    for (const [name, p, env] of devin) rows.push({ name: `devinHostInvocation ${name}`, input: { payload: p, env }, expected: { host: devinHostInvocation(payload(p), env) } });

    const dbRows: [string, string | null, string | null, string | null][] = [
      ["special-knight", "/w", "swe-2-flash-medium", "Create hello.txt file"],
      ["blank-one", "", "  ", null],
      ["placeholder", "/w", "m", `${"x".repeat(77)}...`],
    ];
    const dir = mkdtempSync(join(tmpdir(), "nomo-vec-devin-db-"));
    try {
      const db = join(dir, "sessions.db");
      const w = new Database(db);
      w.exec("create table sessions(id text primary key, working_directory text, model text, title text)");
      for (const r of dbRows) w.run("insert into sessions values (?, ?, ?, ?)", r);
      w.close();
      for (const [name, id, missingDb] of [
        ["title, model and cwd", "special-knight", false],
        ["blank fields are dropped", "blank-one", false],
        ["the 77-char ... placeholder is not a title", "placeholder", false],
        ["a missing row", "missing-row", false],
        ["an unsafe id is refused before any query", "x' or '1'='1", false],
        ["a missing db", "special-knight", true],
      ] as const) {
        rows.push({ name: `devinSessionMeta ${name}`, input: { rows: dbRows, sessionId: id, db: missingDb ? "<missing>" : "sessions.db" },
          expected: { meta: devinSessionMeta(id, missingDb ? join(dir, "nope.db") : db) } });
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
    return rows;
  },
};
export default family;
