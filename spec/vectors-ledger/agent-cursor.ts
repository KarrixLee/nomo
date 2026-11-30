// Cursor hook — the pure pieces (src/core/cursor.ts, cursorModel in src/core/adapter.ts): the shape fallback of
// the event kind, the tolerant session-id reader, the owner pid out of an ancestor chain, and the planCursor
// state mapping (generations, stops, re-arming). Rows mirror src/core/cursor.test.ts.

import { cursorModel } from "../../src/core/adapter";
import { CURSOR_KEEPALIVE_MS, cursorEventKind, cursorOwnerPid, cursorSessionIds, planCursor, type CursorEventKind } from "../../src/core/cursor";
import type { SessionRecord } from "../../src/core/shared";
import { shouldRepairTitle } from "../../src/entries/cc-watchdog";
import { CURSOR_TITLE_REPAIR_MS } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const CONV = "8f2c1d7e-0000-4000-8000-000000000001";
const GEN1 = "gen-0001";
const GEN2 = "gen-0002";
const NOW = 1_800_000_000_000;
const common = (event: string, extra: Record<string, unknown> = {}): Record<string, unknown> => ({
  conversation_id: CONV, generation_id: GEN1, model: "cursor-grok-4.6-high-fast", hook_event_name: event,
  cursor_version: "2026.08.11-e8db854", workspace_roots: ["/tmp/nomo-cursor-fixture/api"], user_email: "someone@example.com",
  transcript_path: null, ...extra,
});
const PROMPT = common("beforeSubmitPrompt", { prompt: "Fix the flaky retry test", attachments: [] });
const TOOL = common("postToolUse", { tool_name: "Shell", tool_input: { command: "bun test" }, tool_output: "{}", tool_use_id: "t1", cwd: "/tmp/nomo-cursor-fixture/api", duration: 12 });
const rec = (over: Record<string, unknown> = {}): Record<string, unknown> => ({
  pid: 1, machine: "m", label: "api", ts: NOW - 60_000, transcript: "", lastEvent: "working",
  sentDone: false, op: "update", prio: 0, agent: "cursor", turnStartedAt: 111, turnId: GEN1, ...over,
});
const sh = { pid: 30, command: "/bin/sh -c '/x/run.sh'" };

function rows(): LedgerRow[] {
  const out: LedgerRow[] = [];
  const bare = (extra: Record<string, unknown>) => ({ conversation_id: CONV, ...extra });
  for (const [name, input] of [
    ["hookEventName spelling", bare({ hookEventName: "stop" })], ["prompt → prompt", bare({ prompt: "hi" })],
    ["reason → end", bare({ reason: "window_close" })], ["tool_name → tool", bare({ tool_name: "Read" })],
    ["status → stop", bare({ status: "aborted" })], ["nothing → none", bare({})],
  ] as [string, Record<string, unknown>][]) out.push({ name: `cursorEventKind/no hook_event_name: ${name}`, input, expected: cursorEventKind(input) ?? null });

  for (const [name, input] of [
    ["conversation id first, both spellings", { session_id: "a", sessionId: "b", conversation_id: "c", conversationId: "d" }],
    ["camelCase only", { conversationId: "only" }],
    ["de-duplicated", { session_id: CONV, conversation_id: CONV }],
    ["unsafe session_id dropped, safe conversation_id kept", { session_id: "../../etc/passwd", conversation_id: "ok-1" }],
    ["dot-led and non-string dropped", { session_id: ".hidden", conversation_id: 7 }],
  ] as [string, Record<string, unknown>][]) out.push({ name: `cursorSessionIds/${name}`, input, expected: cursorSessionIds(input) });

  // cursorOwnerPid: chain nearest first; `realpaths` stands in for the injected resolver (argv0 → realpath).
  const owner = (name: string, chain: { pid: number; command: string | null }[], realpaths: Record<string, string> = {}) => out.push({
    name: `cursorOwnerPid/${name}`, input: { chain, realpaths },
    expected: cursorOwnerPid(chain.map((p) => ({ pid: p.pid, command: p.command ?? undefined })), (p) => realpaths[p]) ?? null,
  });
  owner("CLI: nearest cursor-agent", [sh, { pid: 20, command: "cursor-agent" }, { pid: 10, command: "-zsh" }]);
  owner("CLI: bundled node layout", [sh, { pid: 21, command: "/Users/x/.local/share/cursor-agent/versions/2026.08.11/node /Users/x/.local/share/cursor-agent/versions/2026.08.11/index.js" }]);
  owner("desktop: outermost app, not the helper", [
    sh,
    { pid: 40, command: "/Applications/Cursor.app/Contents/Frameworks/Cursor Helper (Plugin).app/Contents/MacOS/Cursor Helper (Plugin) --type=utility" },
    { pid: 41, command: "/Applications/Cursor.app/Contents/MacOS/Cursor" },
  ]);
  owner("desktop: two app processes → the outermost", [sh, { pid: 41, command: "/Applications/Cursor.app/Contents/MacOS/Cursor" }, { pid: 42, command: "/Applications/Cursor.app/Contents/MacOS/Cursor" }]);
  owner("CLI inside Cursor's terminal → the CLI", [sh, { pid: 20, command: "cursor-agent" }, { pid: 41, command: "/Applications/Cursor.app/Contents/MacOS/Cursor" }]);
  for (const command of [
    "vim /Users/k/dev/cursor", "node /Users/k/cursor --x", "tail -f /var/log/cursor-agent",
    "/usr/bin/vim /Applications/Cursor.app/Contents/MacOS/Cursor", "node /Users/k/.local/share/cursor-agent/versions/1.2.3/index.js", "/bin/zsh -c cursor-agent",
  ]) owner(`argument only, not an owner: ${command}`, [sh, { pid: 50, command }]);
  owner("app under a path with a space, with args", [sh, { pid: 51, command: "/Users/John Doe/Applications/Cursor.app/Contents/MacOS/Cursor --no-sandbox" }]);
  owner("cursor-agent with args", [sh, { pid: 52, command: "/usr/local/bin/cursor-agent --resume abc" }]);
  owner("linux /opt/cursor/cursor", [sh, { pid: 53, command: "/opt/cursor/cursor --type=x" }]);
  const agent = [sh, { pid: 60, command: "/Users/x/.local/bin/agent chat" }];
  owner("agent unresolved → none", agent);
  owner("agent resolving under cursor-agent → CLI", agent, { "/Users/x/.local/bin/agent": "/Users/x/.local/share/cursor-agent/versions/1.2.3/cursor-agent" });
  owner("agent resolving elsewhere → none", agent, { "/Users/x/.local/bin/agent": "/opt/some-other/agent" });
  owner("vim agent never", [sh, { pid: 61, command: "vim agent" }], { vim: "/x/cursor-agent/agent", agent: "/x/cursor-agent/agent" });
  owner("no Cursor process → none", [sh, { pid: 10, command: "-zsh" }, { pid: 9, command: null }]);
  owner("empty chain → none", []);

  // planCursor.
  const plan = (name: string, kind: CursorEventKind, input: Record<string, unknown>, record: Record<string, unknown> | null) => out.push({
    name: `planCursor/${name}`, input: { kind, input, record, now: NOW },
    expected: planCursor(kind, input, record as SessionRecord | null, NOW),
  });
  plan("no record: prompt starts", "prompt", PROMPT, null);
  for (const k of ["start", "tool", "stop", "end"] as const) plan(`no record: ${k} → nothing`, k, TOOL, null);
  plan("prompt on a done row → working, fresh anchor", "prompt", { generation_id: GEN2 }, rec({ op: "done", lastEvent: "done", sentDone: true }));
  plan("tool inside keep-alive → nothing", "tool", TOOL, rec({ ts: NOW - 1000 }));
  plan("tool at keep-alive edge → update, cached anchor", "tool", TOOL, rec({ ts: NOW - CURSOR_KEEPALIVE_MS }));
  const done = rec({ op: "done", lastEvent: "done", sentDone: true, turnId: GEN1, stoppedGeneration: GEN1 });
  plan("stopped row: tool of the stopped gen → nothing", "tool", { generation_id: GEN1 }, done);
  plan("stopped row: tool with no gen → nothing", "tool", {}, done);
  plan("stopped row: tool of a foreign gen → nothing", "tool", { generation_id: GEN2 }, done);
  plan("bare-stopped row: tool of a foreign gen → nothing", "tool", { generation_id: GEN2 }, { ...done, stoppedGeneration: "" });
  plan("stopped row: prompt → working", "prompt", { generation_id: GEN2 }, done);
  const reaped = rec({ op: "done", lastEvent: "done", sentDone: true, turnId: GEN1 });
  plan("reaped row: tool of the turn → re-arm", "tool", { generation_id: GEN1 }, reaped);
  plan("reaped row: tool with no gen → re-arm", "tool", {}, reaped);
  plan("reaped row: tool of a foreign gen → nothing", "tool", { generation_id: GEN2 }, reaped);
  plan("reaped row: its own stop → done with stoppedGeneration", "stop", { generation_id: GEN1 }, reaped);
  plan("keep-alive keeps the prompt's generation", "tool", { generation_id: GEN2 }, rec({ ts: NOW - CURSOR_KEEPALIVE_MS, turnId: GEN1 }));
  const working2 = rec({ turnId: GEN2 });
  plan("stale stop for previous gen → nothing", "stop", { generation_id: GEN1, status: "completed" }, working2);
  plan("own stop → done", "stop", { generation_id: GEN2 }, working2);
  plan("bare stop → done", "stop", { status: "completed" }, working2);
  plan("no-turnId row: gen stop is never foreign", "stop", { generation_id: GEN1 }, rec({ turnId: undefined }));
  plan("no-turnId row: bare stop → stoppedGeneration empty", "stop", {}, rec({ turnId: undefined }));
  for (const status of ["completed", "aborted", "error"]) plan(`stop status ${status} → done prio 0`, "stop", { generation_id: GEN1, status }, rec());
  const doneStopped = rec({ op: "done", lastEvent: "done", sentDone: true, stoppedGeneration: GEN1 });
  plan("duplicate stop → nothing", "stop", { generation_id: GEN1 }, doneStopped);
  plan("duplicate stop still owed (donePending) → done", "stop", { generation_id: GEN1 }, { ...doneStopped, donePending: true });
  plan("end → end", "end", common("sessionEnd", { session_id: CONV, reason: "user_close" }), rec());
  plan("start on a row → nothing", "start", common("sessionStart", { session_id: CONV }), rec());
  const records: [string, Record<string, unknown> | null][] = [["null", null], ["working", rec()], ["done", rec({ op: "done", lastEvent: "done", sentDone: true })]];
  for (const kind of ["start", "prompt", "tool", "stop", "end"] as const) {
    for (const [rn, r] of records) plan(`never attention: ${kind} on ${rn}`, kind, { generation_id: GEN2 }, r);
  }

  for (const [name, input] of [
    ["model over model_id", { model: "a", model_id: "b" }], ["model_id alone", { model_id: "b" }],
    ["blank model → none", { model: "" }], ["capped at 80", { model: "m".repeat(500) }],
  ] as [string, Record<string, unknown>][]) out.push({ name: `cursorModel/${name}`, input, expected: cursorModel(input) ?? null });
  // shouldRepairTitle (the watchdog's title-repair gate) for a Cursor row: only a row that finished moments ago.
  const T = 100_000_000_000;
  const doneRec = (over: Record<string, unknown>) => ({ pid: 1, machine: "m", label: "l", ts: T - 1000, transcript: "", lastEvent: "done", sentDone: true, op: "done", prio: 0, agent: "cursor", title: "first prompt", ...over });
  for (const [name, r] of [
    ["done 1 s ago → yes", doneRec({})],
    ["working (the hook's frames carry the title) → no", doneRec({ lastEvent: "working", op: "update" })],
    ["done exactly CURSOR_TITLE_REPAIR_MS ago → no", doneRec({ ts: T - CURSOR_TITLE_REPAIR_MS })],
  ] as const) out.push({ name: `shouldRepairTitle/cursor ${name}`, input: { record: r, now: T }, expected: shouldRepairTitle(r as unknown as SessionRecord, T) });
  return out;
}

export default {
  source: "src/core/cursor.ts (cursorEventKind, cursorSessionIds, cursorOwnerPid, planCursor); src/core/adapter.ts (cursorModel); src/entries/cc-watchdog.ts (shouldRepairTitle on Cursor rows)",
  note: "cursorOwnerPid input: chain nearest first (command null = unreadable) and realpaths, the injected resolver as an argv0 → realpath map (missing = cannot tell). planCursor `now` is epoch ms; turnStartedAt is seconds. null expected = undefined / no plan.",
  rows,
} satisfies LedgerFamily;
