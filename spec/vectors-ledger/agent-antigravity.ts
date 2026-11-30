// Antigravity hook — the pure pieces (src/core/antigravity.ts; antigravityDataDirFor in src/core/adapter.ts): the
// state mapping, the argv/payload event kind, the workspace cwd, the owner pid out of an ancestor chain, and the
// data dir a transcript path selects. Rows mirror src/core/antigravity.test.ts.

import { antigravityDataDirFor } from "../../src/core/adapter";
import {
  ANTIGRAVITY_KEEPALIVE_MS, antigravityCwd, antigravityEventKind, antigravityOwnerPid, planAntigravity, type AntigravityEventKind,
} from "../../src/core/antigravity";
import type { SessionRecord } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const NOW = 1_800_000_000_000;
const CONV = "c0ffee00-0000-4000-8000-000000000001";
const rec = (over: Record<string, unknown>): Record<string, unknown> => ({ op: "update", lastEvent: "working", ts: NOW - 60_000, agent: "antigravity", ...over });

function withHome<T>(home: string, fn: () => T): T {
  const real = process.env.HOME;
  process.env.HOME = home;
  try { return fn(); } finally { process.env.HOME = real; }
}

function rows(): LedgerRow[] {
  const out: LedgerRow[] = [];
  const plan = (name: string, kind: AntigravityEventKind, record: Record<string, unknown> | null) => out.push({
    name: `planAntigravity/${name}`, input: { kind, record, now: NOW }, expected: planAntigravity(kind, record as SessionRecord | null, NOW),
  });
  plan("no record: turn starts", "turn", null);
  for (const k of ["start", "beat", "stop"] as const) plan(`no record: ${k} → nothing`, k, null);
  plan("turn on a done row → new turn anchor", "turn", rec({ op: "done", lastEvent: "done", turnStartedAt: 1 }));
  plan("beat on a working row past keep-alive → cached anchor", "beat", rec({ turnStartedAt: 5 }));
  plan("beat inside keep-alive → nothing", "beat", rec({ ts: NOW - ANTIGRAVITY_KEEPALIVE_MS + 1 }));
  plan("turn on a working row inside keep-alive → nothing", "turn", rec({ ts: NOW - 1 }));
  plan("beat on a done row → nothing", "beat", rec({ op: "done", lastEvent: "done" }));
  plan("stop → done", "stop", rec({}));
  plan("second stop on a delivered done → nothing", "stop", rec({ op: "done", lastEvent: "done" }));
  plan("stop on a done still owed → done", "stop", rec({ op: "done", lastEvent: "done", donePending: true }));

  const kind = (name: string, argName: string | null, input: Record<string, unknown>) => out.push({
    name: `antigravityEventKind/${name}`, input: { argName, input }, expected: antigravityEventKind(argName ?? undefined, input) ?? null,
  });
  for (const a of ["SessionStart", "PreInvocation", "PostInvocation", "PostToolUse", "Stop", "PreToolUse"]) kind(`argv ${a}`, a, {});
  kind("argv wins over payload shape", "PreInvocation", { fullyIdle: true });
  kind("no argv: invocationNum → beat", null, { invocationNum: 0 });
  kind("no argv: toolCall → beat", null, { toolCall: {} });
  kind("no argv: fullyIdle → stop", null, { fullyIdle: true });
  kind("no argv: terminationReason → stop", null, { terminationReason: "x" });
  kind("no argv: executionNum → stop", null, { executionNum: 1 });
  kind("no argv: stop shape beats beat shape", null, { executionNum: 1, invocationNum: 0 });
  kind("no argv: nothing → none", null, {});

  for (const [name, input] of [
    ["absolute path kept", { workspacePaths: ["/a/b"] }], ["file:// URI decoded", { workspacePaths: ["file:///a/my%20b"] }],
    ["relative → none", { workspacePaths: ["relative"] }], ["missing → none", {}], ["empty string → none", { workspacePaths: [""] }],
  ] as [string, Record<string, unknown>][]) out.push({ name: `antigravityCwd/${name}`, input, expected: antigravityCwd(input) ?? null });

  const app = "/Applications/Antigravity.app/Contents/MacOS/Antigravity --x";
  const owner = (name: string, chain: { pid: number; command: string | null }[]) => out.push({
    name: `antigravityOwnerPid/${name}`, input: chain,
    expected: antigravityOwnerPid(chain.map((p) => ({ pid: p.pid, command: p.command ?? undefined }))) ?? null,
  });
  owner("nearest agy beats the app", [{ pid: 9, command: "sh" }, { pid: 8, command: "/usr/local/bin/agy" }, { pid: 1, command: app }]);
  owner("outermost app main executable", [{ pid: 9, command: "sh" }, { pid: 3, command: app }, { pid: 2, command: app }]);
  owner("app path as an argument is not it", [{ pid: 9, command: "vim /Applications/Antigravity.app/Contents/MacOS/Antigravity" }]);
  owner("app under a path with a space", [{ pid: 9, command: "sh" }, { pid: 4, command: "/Users/John Doe/Applications/Antigravity.app/Contents/MacOS/Antigravity" }]);
  owner("linux antigravity basename", [{ pid: 9, command: "sh" }, { pid: 5, command: "/opt/antigravity/antigravity --y" }]);
  owner("unknown command and nothing else → none", [{ pid: 9, command: null }, { pid: 8, command: "-zsh" }]);

  const HOME = "/h";
  const dataDir = (name: string, p: string | null) => out.push({
    name: `antigravityDataDirFor/${name}`, input: { home: HOME, transcriptPath: p },
    expected: withHome(HOME, () => antigravityDataDirFor(p ?? undefined)) ?? null,
  });
  dataDir("CLI dir", `/h/.gemini/antigravity-cli/brain/${CONV}/.system_generated/logs/transcript_full.jsonl`);
  dataDir("app dir", `/h/.gemini/antigravity/brain/${CONV}/x.jsonl`);
  dataDir("foreign dir → none", "/tmp/evil/brain/x");
  dataDir("no path → none", null);
  dataDir("traversal out of a known dir → none", "/h/.gemini/antigravity-cli/brain/../../../etc/passwd");
  dataDir("traversal INTO a known dir → that dir", "/tmp/evil/../../h/.gemini/antigravity/brain/x");
  dataDir("sibling dir via .. → none", "/h/.gemini/antigravity-cli/../antigravity-x/brain/x");
  dataDir("relative → none", ".gemini/antigravity/brain/x");
  return out;
}

export default {
  source: "src/core/antigravity.ts (planAntigravity, antigravityEventKind, antigravityCwd, antigravityOwnerPid); src/core/adapter.ts (antigravityDataDirFor)",
  note: "antigravityOwnerPid input: chain nearest first (command null = unreadable). antigravityDataDirFor rows run with HOME = input.home; the path is resolve()-normalised before the /brain/ prefix check. null expected = undefined / no plan.",
  rows,
} satisfies LedgerFamily;
