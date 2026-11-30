// Replay input without a capture (plan 6.5): one "day" of hook events SYNTHESISED from the owner's real
// agent files, read-only, for when tools/replay/capture.sh has not recorded one yet. For each Claude
// transcript and Codex rollout written in the last `--hours` (default 24), it emits the events the agent
// would have fired: SessionStart, then per user turn UserPromptSubmit (the real prompt), PreToolUse /
// PostToolUse per real tool call (real tool names and inputs), Stop; a SessionEnd for every other session;
// for Codex (turns bounded by task_started/task_complete), the per-turn `turn_id`, Interrupt for an
// aborted turn, and a codex-notify `agent-turn-complete` after each completed one. Every event
// names the REAL transcript path, so the title, model, start-time and Plan-picker readers see real data.
//
//   bun tools/replay/synth-day.ts --out <file.jsonl> [--hours 24] [--max-sessions 10] [--max-events 40]
//
// The output has the capture.sh line shape. It holds prompts and paths in the clear: keep it in a temp
// dir and delete it after the replay (tools/replay/run.ts --input <file> does not keep it).

import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const arg = (name: string, fallback: string) => {
  const i = process.argv.indexOf(name);
  return i > 0 ? process.argv[i + 1] ?? fallback : fallback;
};
const OUT = arg("--out", "");
if (!OUT) throw new Error("synth-day: --out <file> is required");
const HOURS = Number(arg("--hours", "24"));
const MAX_SESSIONS = Number(arg("--max-sessions", "10"));
const MAX_EVENTS = Number(arg("--max-events", "40"));
const since = Date.now() - HOURS * 3_600_000;

type Line = { entry: string; args: string[]; stdin: string; env: Record<string, string>; parentArgv: string; ts: number };
const out: Line[] = [];
const push = (entry: string, payload: object | null, parentArgv: string, args: string[] = []) =>
  out.push({ entry, args, stdin: payload ? JSON.stringify(payload) : "", env: {}, parentArgv, ts: out.length });

function recentFiles(dir: string, match: (name: string) => boolean, depth: number): string[] {
  const found: string[] = [];
  const walk = (d: string, left: number) => {
    let names: string[] = [];
    try { names = readdirSync(d); } catch { return; }
    for (const n of names) {
      const p = join(d, n);
      let st;
      try { st = statSync(p); } catch { continue; }
      if (st.isDirectory() && left > 0) walk(p, left - 1);
      else if (st.isFile() && match(n) && st.mtimeMs >= since) found.push(p);
    }
  };
  walk(dir, depth);
  return found.sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
}

const lines = (path: string): Record<string, any>[] => readFileSync(path, "utf8").split("\n").flatMap((l) => {
  try { const v = JSON.parse(l); return v && typeof v === "object" ? [v] : []; } catch { return []; }
});

// ---- Claude Code transcripts -----------------------------------------------------------------------
const claude = recentFiles(join(homedir(), ".claude", "projects"), (n) => n.endsWith(".jsonl"), 1).slice(0, MAX_SESSIONS);
claude.forEach((path, index) => {
  const sid = path.split("/").pop()!.replace(/\.jsonl$/, "");
  const rows = lines(path);
  const cwd = rows.find((r) => typeof r.cwd === "string")?.cwd ?? "/tmp";
  const base = { session_id: sid, transcript_path: path, cwd, permission_mode: "default" };
  let n = 0;
  const event = (payload: object) => { if (n++ < MAX_EVENTS) push("cc-status", { ...base, ...payload }, "claude"); };
  event({ hook_event_name: "SessionStart", source: "startup" });
  let inTurn = false;
  for (const r of rows) {
    if (r.type === "user" && r.isMeta !== true && typeof r.message?.content === "string") {
      if (inTurn) event({ hook_event_name: "Stop", stop_hook_active: false });
      event({ hook_event_name: "UserPromptSubmit", prompt: r.message.content });
      inTurn = true;
    } else if (r.type === "assistant" && Array.isArray(r.message?.content)) {
      for (const part of r.message.content) {
        if (part?.type !== "tool_use") continue;
        event({ hook_event_name: "PreToolUse", tool_name: part.name, tool_input: part.input ?? {} });
        event({ hook_event_name: "PostToolUse", tool_name: part.name, tool_input: part.input ?? {}, tool_response: {} });
      }
    }
  }
  if (inTurn) event({ hook_event_name: "Stop", stop_hook_active: false });
  if (index % 2 === 1) push("cc-status", { ...base, hook_event_name: "SessionEnd", reason: "exit" }, "claude");
});

// ---- Codex rollouts ----------------------------------------------------------------------------------
const codexHome = process.env.CODEX_HOME || join(homedir(), ".codex");
const codex = recentFiles(join(codexHome, "sessions"), (n) => n.startsWith("rollout-") && n.endsWith(".jsonl"), 3).slice(0, MAX_SESSIONS);
codex.forEach((path, index) => {
  const rows = lines(path);
  const meta = rows.find((r) => r.type === "session_meta")?.payload ?? {};
  const sid = typeof meta.id === "string" ? meta.id : path.split("/").pop()!.replace(/\.jsonl$/, "");
  const cwd = typeof meta.cwd === "string" ? meta.cwd : "/tmp";
  const base = { session_id: sid, transcript_path: path, cwd };
  let n = 0;
  let turn = 0;
  const event = (payload: object) => { if (n++ < MAX_EVENTS) push("codex-status", { ...base, ...payload }, "codex"); };
  const notify = (inputs: string[]) => {
    if (n++ < MAX_EVENTS) push("codex-notify", null, "codex", [JSON.stringify({ type: "agent-turn-complete", "thread-id": sid, "turn-id": `turn-${turn}`, cwd, "input-messages": inputs })]);
  };
  event({ hook_event_name: "SessionStart", source: "startup" });
  // Turns: `task_started` … `task_complete` (Codex Desktop rollouts carry no event_msg user_message; the
  // prompt is the turn's first user `response_item` message that is not an injected `<…>` context block).
  let open = false;
  let prompt: string | undefined;
  const userText = (p: any): string | undefined => Array.isArray(p.content)
    ? p.content.map((c: any) => (typeof c?.text === "string" ? c.text : "")).join("") : undefined;
  for (const r of rows) {
    const p = r.payload ?? {};
    if (r.type === "event_msg" && p.type === "task_started") {
      turn++;
      open = true;
      prompt = undefined;
    } else if (open && prompt === undefined && r.type === "response_item" && p.type === "message" && p.role === "user") {
      const text = userText(p);
      if (text && !text.trimStart().startsWith("<")) {
        prompt = text;
        event({ hook_event_name: "UserPromptSubmit", prompt, turn_id: `turn-${turn}` });
      }
    } else if (open && r.type === "response_item" && (p.type === "function_call" || p.type === "custom_tool_call") && typeof p.name === "string") {
      let input: unknown = {};
      try { input = JSON.parse(p.arguments ?? "{}"); } catch { input = { input: p.input ?? "" }; }
      event({ hook_event_name: "PreToolUse", tool_name: p.name, tool_input: input, turn_id: `turn-${turn}` });
      event({ hook_event_name: "PostToolUse", tool_name: p.name, tool_input: input, turn_id: `turn-${turn}` });
    } else if (open && r.type === "event_msg" && (p.type === "task_complete" || p.type === "turn_aborted")) {
      event({ hook_event_name: p.type === "task_complete" ? "Stop" : "Interrupt", turn_id: `turn-${turn}` });
      if (p.type === "task_complete") notify(prompt ? [prompt] : []);
      open = false;
    }
  }
  if (index % 2 === 1) push("codex-status", { ...base, hook_event_name: "SessionEnd" }, "codex");
});

writeFileSync(OUT, out.map((l) => JSON.stringify(l)).join("\n") + "\n", { mode: 0o600 });
console.log(`synth-day: ${out.length} events from ${claude.length} Claude and ${codex.length} Codex sessions → ${OUT}`);
