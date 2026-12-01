// gen-vectors — golden vectors for pure functions, generated FROM the TypeScript engine (plan §6.1).
//
//   bun spec/gen-vectors.ts            write every spec/vectors/<family>.json
//   bun spec/gen-vectors.ts --check    exit 1 if any committed file differs from a fresh generation
//
// Each file: {family, source, note?, rows: [{name, input, expected}]}. The TypeScript side checks them in
// spec/vectors/vectors.test.ts; the Rust engine loads the same files in `cargo test` (M2+). Strings that
// must match byte for byte (sealed JSON text, envelope text) are stored as strings, never re-parsed.
//
// Adding a family: one entry in FAMILIES with its `source` and a `rows()` that calls the TS function.
// Inputs must be deterministic (fixed keys, IVs, clocks, non-existent cwds so no git lookup happens).
//
// HAND-WRITTEN families (a planned difference, plan §5.6, where Rust must NOT copy TypeScript): `rows()`
// returns literal expected values written here and only validates them, never calling the TS function.
// Regeneration rewrites the same bytes, so `--check` passes. Their `note` says so; never swap in TS output.
// One exception, truncate-utf16: its hand-written `expected` predates D1's final wording, so each row whose
// TypeScript cut splits a surrogate pair also carries `d1`, the decided form, COMPUTED here from the input
// (TypeScript's cut with the half character replaced by U+FFFD). Rust checks `d1` where present.

import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { decryptBlob, encryptBlobWithIVForVectors } from "../src/core/crypto";
import { truncateOnWord } from "../src/core/adapter";
import { buildEnvelope, planOp } from "../src/core/hook";
import { markDoneDeliveredAt, markUpdatePendingAt } from "../src/core/outbox";
import { openFullText, redactCommandLine, stampPermissionDetailFullAt } from "../src/core/shared";
import type { FullTextKind } from "../src/core/shared";
import fullTextVectors from "../src/core/full-text-vectors.json";

const DIR = join(import.meta.dir, "vectors");
const KEY_HEX = "256a40ccc3cbb4c7338d5fe2bfbf7ae2f021d46a71a99c0d9a935f48e9a6fe22"; // the `lan` vector's e2eKey
const hex = (h: string) => Uint8Array.from(h.match(/../g)!, (x) => parseInt(x, 16)) as Uint8Array<ArrayBuffer>;

interface Row { name: string; input: unknown; expected: unknown }
interface Family { source: string; note?: string; rows: () => Promise<Row[]> }

const FAMILIES: Record<string, Family> = {
  "blob-seal": {
    source: "src/core/crypto.ts encryptBlob (fixed IV via encryptBlobWithIVForVectors), decryptBlob",
    note: "blob = std padded base64 of iv‖AES-256-GCM(JSON text)‖tag, no AAD. plaintextText is the exact sealed UTF-8.",
    rows: async () => {
      const cases: [string, string, object][] = [
        ["ascii", "000102030405060708090a0b", { status: "working", title: "Fix the parser", machine: "Test Mac", label: "p" }],
        ["non-ascii and slash stay raw", "0b0a09080706050403020100", { title: "修正 /parser 🚀", detail: "a/b \"q\"" }],
        ["integers stay integers", "ffffffffffffffffffffffff", { at: 1795960992, prio: 0, n: -1, f: 1.5 }],
        ["empty object", "aaaaaaaaaaaaaaaaaaaaaaaa", {}],
      ];
      return Promise.all(cases.map(async ([name, ivHex, plaintext]) => {
        const blob = await encryptBlobWithIVForVectors(hex(KEY_HEX), plaintext, hex(ivHex));
        const opened = await decryptBlob(hex(KEY_HEX), blob);
        if (JSON.stringify(opened) !== JSON.stringify(plaintext)) throw new Error(`blob-seal ${name}: round trip failed`);
        return { name, input: { keyHex: KEY_HEX, ivHex, plaintext }, expected: { blob, plaintextText: JSON.stringify(plaintext) } };
      }));
    },
  },

  "plan-op": {
    source: "src/core/hook.ts planOp(hookName, input, sentDone)",
    note: "expected null = the event sends nothing.",
    rows: async () => {
      const cases: [string, string, Record<string, unknown>, boolean][] = [
        ["session start", "SessionStart", { source: "startup" }, false],
        ["start after a done re-arms as update", "SessionStart", { source: "startup" }, true],
        ["compact after a done sends nothing", "SessionStart", { source: "compact" }, true],
        ["prompt", "UserPromptSubmit", { prompt: "hi" }, false],
        ["tool use", "PreToolUse", { tool_name: "Bash" }, false],
        ["AskUserQuestion needs attention", "PreToolUse", { tool_name: "AskUserQuestion" }, false],
        ["interrupted tool failure sends nothing", "PostToolUseFailure", { is_interrupt: true }, false],
        ["idle notification sends nothing", "Notification", { notification_type: "idle_prompt", message: "please allow" }, false],
        ["permission notification", "Notification", { notification_type: "permission_prompt" }, false],
        ["manual compact sends nothing", "PreCompact", { trigger: "manual" }, false],
        ["stop", "Stop", {}, false],
        ["stop with a running subagent stays working", "Stop", { background_tasks: [{ type: "subagent", status: "running" }] }, false],
        ["stop failure", "StopFailure", {}, false],
        ["session end", "SessionEnd", {}, false],
        ["unknown event", "Bogus", {}, false],
      ];
      return cases.map(([name, hookName, input, sentDone]) => ({
        name, input: { hookName, input: { hook_event_name: hookName, ...input }, sentDone },
        expected: planOp(hookName, { hook_event_name: hookName, ...input }, sentDone),
      }));
    },
  },

  envelope: {
    source: "src/core/hook.ts buildEnvelope → buildBlob",
    note: "envelopeText has the sealed blob replaced by \"@blob\"; blobPlaintextText is the exact sealed JSON. pluginVersion is the unbundled sentinel 0.0.0-dev, which a port passes in as the version. cwds do not exist, so no git branch is read.",
    rows: async () => {
      type Args = { hook: Record<string, unknown>; machine: string; now: number; title?: string; sentDone: boolean; agent: "claude" | "codex"; startedAt?: number; turnStartedAt?: number; model?: string };
      const base = { session_id: "s1", cwd: "/nonexistent/proj", transcript_path: "" };
      const cases: [string, Args][] = [
        ["claude prompt", { hook: { ...base, hook_event_name: "UserPromptSubmit", prompt: "hi" }, machine: "Test Mac", now: 1795960992221, title: "Fix the parser", sentDone: false, agent: "claude" }],
        ["claude tool use with model, turn and start", { hook: { ...base, hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" } }, machine: "Test Mac", now: 1795960992221, title: "修正 /parser 🚀", sentDone: false, agent: "claude", startedAt: 1795960000000, turnStartedAt: 1795960990, model: "claude-test-1" }],
        ["codex request_user_input carries attentionKind", { hook: { ...base, hook_event_name: "PreToolUse", tool_name: "request_user_input", turn_id: "t1" }, machine: "Test Mac", now: 1795960992221, title: "Plan", sentDone: false, agent: "codex" }],
        ["claude stop is done", { hook: { ...base, hook_event_name: "Stop" }, machine: "Test Mac", now: 1795960992221, title: "T", sentDone: false, agent: "claude" }],
        ["claude session end keeps a done blob", { hook: { ...base, hook_event_name: "SessionEnd" }, machine: "Test Mac", now: 1795960992221, sentDone: true, agent: "claude" }],
      ];
      const rows: Row[] = [];
      for (const [name, a] of cases) {
        let plain: unknown;
        const env = await buildEnvelope(a.hook, a.machine, a.now, a.title, hex(KEY_HEX), a.sentDone, a.agent, a.startedAt, a.turnStartedAt,
          undefined, a.model, undefined, undefined, undefined, undefined, (p) => { plain = p; });
        if (!env) throw new Error(`envelope ${name}: no envelope`);
        const opened = await decryptBlob(hex(KEY_HEX), env.blob as string);
        if (JSON.stringify(opened) !== JSON.stringify(plain)) throw new Error(`envelope ${name}: tee and sealed blob disagree`);
        rows.push({ name, input: { ...a, pluginVersion: "0.0.0-dev" }, expected: { envelopeText: JSON.stringify({ ...env, blob: "@blob" }), blobPlaintextText: JSON.stringify(plain) } });
      }
      return rows;
    },
  },

  "record-roundtrip": {
    source: "src/core/outbox.ts markDoneDeliveredAt, markUpdatePendingAt; src/core/shared.ts stampPermissionDetailFullAt (each: readRecord, then atomicWrite of JSON.stringify({...record, <key>}))",
    note: "input.recordText is a session record as 2.5.3 writes it, with a key this engine does not know (fromAnotherVersion). input.call is the function and its arguments after (sessionsDir, sessionId); a missing argument is undefined. expected.recordText is the file afterwards: unknown keys keep their slot, a changed key keeps its slot, a new key goes last, a cleared marker is REMOVED (never null or false), a call that changes nothing leaves the file as it was, and the text is re-serialised as JSON.stringify does (escapes become raw UTF-8, 1.50 becomes 1.5).",
    rows: async () => {
      const fns = { markDoneDeliveredAt, markUpdatePendingAt, stampPermissionDetailFullAt } as Record<string, (dir: string, id: string, ...args: unknown[]) => Promise<void>>;
      const rec = (fields: Record<string, unknown>) => JSON.stringify({
        pid: 4242, machine: "Test Mac", label: "proj", fromAnotherVersion: { kept: [1, "two"] }, ts: 1795960992221,
        transcript: "/nonexistent/t.jsonl", ...fields, pluginVersion: "2.5.3",
      });
      const done = rec({ lastEvent: "done", sentDone: true, donePending: true, op: "done", prio: 0, blob: "B1" });
      const working = rec({ lastEvent: "working", sentDone: false, op: "update", prio: 0, blob: "B2" });
      const cases: [string, string, string, unknown[]][] = [
        ["a delivered done removes donePending; the unknown key keeps its slot", done, "markDoneDeliveredAt", ["B1"]],
        ["a done delivered for another blob leaves the debt", done, "markDoneDeliveredAt", ["B0"]],
        ["a failed update appends updatePending last", working, "markUpdatePendingAt", ["B2"]],
        ["a new key goes last", working, "stampPermissionDetailFullAt", ["rm -rf build"]],
        ["a changed key keeps its slot", rec({ permissionDetailFull: "old", op: "update", prio: 1, blob: "B3" }), "stampPermissionDetailFullAt", ["new"]],
        ["an undefined value removes the key", rec({ permissionDetailFull: "old", op: "update", prio: 1, blob: "B3" }), "stampPermissionDetailFullAt", []],
        ["re-serialised like JSON.stringify", `{"pid":4242,"title":"caf\\u00e9 \\ud83d\\ude80","n":1.50,"big":1795960992221,"op":"update","prio":0,"blob":"B4"}`, "markUpdatePendingAt", ["B4"]],
      ];
      const dir = mkdtempSync(join(tmpdir(), "nomo-vectors-"));
      try {
        const rows: Row[] = [];
        for (const [name, recordText, fn, args] of cases) {
          writeFileSync(join(dir, "s1.json"), recordText);
          await fns[fn]!(dir, "s1", ...args);
          rows.push({ name, input: { recordText, call: { fn, args } }, expected: { recordText: readFileSync(join(dir, "s1.json"), "utf8") } });
        }
        return rows;
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    },
  },

  "full-text-open": {
    source: "src/core/full-text-vectors.json (frozen NOM-239 contract the iOS app shares), checked against src/core/shared.ts openFullText",
    note: "Open a parked full text: blob = std base64 of iv12‖AES-256-GCM(JSON {sessionId, what, requestId?, content, complete})‖tag16 under keyB64. Accept ONLY when sessionId, what and requestId equal the ask (requestId absent on both sides for plan, required and equal for permission-detail / permission-questions; requestId:null is not absent), and content is a non-blank string. complete is true only for the JSON boolean true. expected null = reject. The rows are copied from the frozen file (sealed with random IVs, so never re-sealed); the generator only proves TypeScript opens each one exactly as recorded.",
    rows: async () => {
      const keyB64 = fullTextVectors.e2eKeyB64;
      const key = new Uint8Array(Buffer.from(keyB64, "base64"));
      return Promise.all(fullTextVectors.cases.map(async (v) => {
        const got = await openFullText(key, v.blob, { sessionId: v.ask.sessionId, what: v.ask.what as FullTextKind, requestId: v.ask.requestId ?? undefined });
        if (JSON.stringify(got) !== JSON.stringify(v.expect)) throw new Error(`full-text-open ${v.name}: TypeScript opened ${JSON.stringify(got)}, the vector says ${JSON.stringify(v.expect)}`);
        return { name: v.name, input: { keyB64, blob: v.blob, ask: v.ask }, expected: v.expect };
      }));
    },
  },

  "redact-command-line": {
    source: "src/core/shared.ts redactCommandLine(command) (NOM-242)",
    note: "The one on-disk shape of a process command line (origin.ppid_command, the trace's create line). Split on whitespace; keep argv[0] when it is an absolute path with no `=` (≤ 200 chars) or a known agent name, else ‹…›; keep the fixed classifier words (-p --print --output-format --fork-session --reply-on-resume --resume --bg-spare --bg-pty-host --origin daemon run transient app-server exec server), a `--flag=value` of a kept flag as `--flag=‹…›`; every other token becomes ‹…›, a run of them one ‹…›; capped at 256 chars ending in ‹…›. Idempotent: expected redacts to itself.",
    rows: async () => {
      const cases: [string, string][] = [
        ["headless claude keeps its classifier flags", "claude -p --output-format stream-json --model opus \"fix the bug\""],
        ["fork-resume keeps --resume, not the path", "/opt/claude --fork-session --resume /Users/x/.claude/a.jsonl --reply-on-resume"],
        ["a kept flag's =value is redacted, an unknown flag and its secret too", "claude --resume=0d0d0d0d-1111 --api-key sk-live-123"],
        ["the Claude daemon markers stay whole", "claude daemon run --origin transient"],
        ["desktop spare host", "/x/claude.app/Contents/MacOS/claude --bg-spare 3 --bg-pty-host"],
        ["codex app-server keeps /standalone/ and app-server", "/Users/x/.codex/standalone/1.2/codex app-server --listen unix:///tmp/s.sock"],
        ["codex exec", "codex exec --json \"do it\""],
        ["the macOS empty-argv[0] shift (an env var printed as an argument)", "9 SECRETX=hunter2"],
        ["a bare env assignment", "SECRETX=hunter2"],
        ["env-looking arguments after a real executable", "/bin/sleep SECRETX=hunter2 exec=hunter2"],
        ["an absolute path carrying = is not an executable", "/a=b/claude -p"],
        ["a bare unknown first token is redacted", "hunter2 -p"],
        ["a login shell", "-zsh"],
        ["herdr server", "herdr server --socket /tmp/h.sock"],
        ["surrounding and repeated whitespace", "  node   /opt/nomo/dist/cc-watchdog.mjs   "],
        ["the 256-char cap", `claude ${"-p ".repeat(500)}`],
        ["an over-long absolute path", `/${"d".repeat(500)}/claude -p`],
        ["already redacted is a no-op", "claude --resume=‹…› ‹…›"],
      ];
      return cases.map(([name, command]) => {
        const expected = redactCommandLine(command);
        if (redactCommandLine(expected) !== expected) throw new Error(`redact-command-line ${name}: not idempotent`);
        if (/hunter2|sk-live/.test(expected)) throw new Error(`redact-command-line ${name}: a secret survived`);
        return { name, input: { command }, expected };
      });
    },
  },

  "truncate-utf16": {
    source: "HAND-WRITTEN for planned difference D1 (plan §5.6); NOT generated from TypeScript",
    note: "HAND-WRITTEN: these expected values are what the Rust engine must do, not what TypeScript does. TypeScript cuts titles, models and branches at UTF-16 code units and can leave HALF a surrogate pair (src/core/adapter.ts:279 truncateOnWord, :2584 and :2721 titles, :2905 model, src/core/shared.ts:1017 branch). Rule: cut at `max` UTF-16 units; when the cut would split a surrogate pair, drop that whole character. mode \"slice\" = the hard cut (titles and model 80, branch 60); mode \"word\" = truncateOnWord (at or under max verbatim; else back off to the last space inside the cut, strip trailing [\\s,;:.!?-], append …). The generator only checks these rows (no lone surrogate, within max); it never computes them. `d1` (only on a row where TypeScript's cut splits a surrogate pair): the owner's final D1 decision (NOM-227, plan §5.6), which supersedes `expected` for Rust: the half character becomes U+FFFD (one UTF-16 unit, so lengths stay TypeScript's). The generator computes it from the input: TypeScript's own cut (`text.slice(0, max)`, or truncateOnWord) with every lone surrogate replaced by U+FFFD; on every other row TypeScript's cut must equal `expected`.",
    rows: async () => {
      const a = (n: number) => "a".repeat(n);
      const rows: Row[] = [
        { name: "slice: under the cap is verbatim", input: { mode: "slice", max: 80, text: "Fix the parser 🚀" }, expected: "Fix the parser 🚀" },
        { name: "slice: an emoji ending exactly at the cap stays", input: { mode: "slice", max: 80, text: `${a(78)}🚀tail` }, expected: `${a(78)}🚀` },
        { name: "slice: an emoji straddling the cap is dropped whole", input: { mode: "slice", max: 80, text: `${a(79)}🚀b` }, expected: a(79) },
        { name: "slice: branch cap 60, emoji straddling", input: { mode: "slice", max: 60, text: `feat/${"x".repeat(54)}🌿-more` }, expected: `feat/${"x".repeat(54)}` },
        { name: "slice: BMP characters (CJK) are single units, cut normally", input: { mode: "slice", max: 80, text: "修".repeat(85) }, expected: "修".repeat(80) },
        { name: "slice: a cap inside the only character leaves nothing", input: { mode: "slice", max: 1, text: "🚀" }, expected: "" },
        { name: "word: one long word straddling the cap drops the half emoji, then …", input: { mode: "word", max: 80, text: `${a(79)}🚀bbb` }, expected: `${a(79)}…` },
        { name: "word: a space inside the cut still wins", input: { mode: "word", max: 80, text: `${a(70)} ${"b".repeat(8)}🚀c` }, expected: `${a(70)}…` },
      ];
      const lone = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/;
      const loneAll = new RegExp(lone.source, "g");
      return rows.map((row) => {
        const { mode, max, text } = row.input as { mode: string; max: number; text: string };
        const limit = max + (mode === "word" ? 1 : 0);
        const e = row.expected as string;
        if (lone.test(e) || e.length > limit) throw new Error(`truncate-utf16 ${row.name}: bad hand-written value`);
        const cut = mode === "slice" ? text.slice(0, max) : truncateOnWord(text, max);
        if (!lone.test(cut)) {
          if (cut !== e) throw new Error(`truncate-utf16 ${row.name}: TypeScript's whole-character cut differs from expected`);
          return row;
        }
        const d1 = cut.replace(loneAll, "\uFFFD");
        if (lone.test(d1) || d1.length !== cut.length || d1.length > limit) throw new Error(`truncate-utf16 ${row.name}: bad d1 value`);
        return { ...row, d1 };
      });
    },
  },
};

export const families = Object.keys(FAMILIES);
export const vectorPath = (family: string) => join(DIR, `${family}.json`);

/** The file text for one family, freshly generated. */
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
      if (old !== text) { stale++; console.error(`stale: spec/vectors/${family}.json (run bun spec/gen-vectors.ts)`); }
    } else if (old !== text) {
      writeFileSync(vectorPath(family), text);
      console.log(`wrote spec/vectors/${family}.json`);
    }
  }
  process.exit(stale ? 1 : 0);
}
