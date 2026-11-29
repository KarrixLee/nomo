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

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { decryptBlob, encryptBlobWithIVForVectors } from "../src/core/crypto";
import { buildEnvelope, planOp } from "../src/core/hook";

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
