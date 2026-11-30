// Antigravity reply inbox — the pure validators and router (src/core/antigravity-inbox.ts): message text, message
// id, the surface a transcript path names, and where a phone send-message goes. Rows mirror
// src/core/antigravity-inbox.test.ts.

import { REPLY_TEXT_MAX_CHARS, antigravitySurface, replyMessageId, replyRoute, replyText } from "../../src/core/antigravity-inbox";
import type { SessionRecord } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const CONV = "c0ffee00-0000-4000-8000-000000000002";
const NOW = 1_800_000_000_000;
const CLI_TRANSCRIPT = `/Users/x/.gemini/antigravity-cli/brain/${CONV}/.system_generated/logs/transcript_full.jsonl`;
const APP_TRANSCRIPT = `/Users/x/.gemini/antigravity/brain/${CONV}/.system_generated/logs/transcript_full.jsonl`;
const rec = (over: Record<string, unknown> = {}): Record<string, unknown> =>
  ({ op: "update", lastEvent: "working", ts: NOW, agent: "antigravity", pid: 4242, cwd: "/w/proj", transcript: CLI_TRANSCRIPT, ...over });
const done = (over: Record<string, unknown> = {}) => rec({ op: "done", lastEvent: "done", ...over });

function rows(): LedgerRow[] {
  const out: LedgerRow[] = [];
  const text = (name: string, v: unknown) => out.push({ name: `replyText/${name}`, input: v, expected: replyText(v) ?? null });
  text("plain", "also say BANANA");
  text("embedded newline ok", "line 1\nline 2");
  text("exactly 4000 UTF-16 units ok", "x".repeat(REPLY_TEXT_MAX_CHARS));
  text("4000 units of astral chars (2000 emoji) ok", "😀".repeat(REPLY_TEXT_MAX_CHARS / 2));
  text("4001 units refused", "x".repeat(4001));
  text("empty refused", "");
  text("blank refused", "   \n");
  text("tab refused", "a\tb");
  text("CR refused", "a\rb");
  text("NUL refused", "a\u0000b");
  text("ESC refused", "a\u001bb");
  text("DEL refused", "a\u007fb");
  text("number refused", 5);
  text("null refused", null);

  const mid = (name: string, v: unknown) => out.push({ name: `replyMessageId/${name}`, input: v, expected: replyMessageId(v) ?? null });
  mid("12-char mixed case _ - accepted", "AbC_-1234567");
  mid("8 chars accepted", "abcdefgh");
  mid("64 chars accepted", "a".repeat(64));
  mid("short refused", "short");
  mid("dot refused", "has.dot12345");
  mid("traversal refused", "../../etc/x");
  mid("65 chars refused", "a".repeat(65));
  mid("non-string refused", 7);

  for (const [name, p] of [["CLI brain → cli", CLI_TRANSCRIPT], ["app brain → app", APP_TRANSCRIPT], ["elsewhere → none", "/tmp/x"], ["non-string → none", 5]] as [string, unknown][]) {
    out.push({ name: `antigravitySurface/${name}`, input: p, expected: antigravitySurface(p) ?? null });
  }

  const route = (name: string, record: Record<string, unknown>, resumeAlive: boolean, alivePids: number[]) => out.push({
    name: `replyRoute/${name}`, input: { record, resumeAlive, alivePids },
    expected: replyRoute(record as unknown as SessionRecord, resumeAlive, (p) => alivePids.includes(p)),
  });
  route("running turn → queue", rec(), false, []);
  route("idle desktop app → reject", done({ transcript: APP_TRANSCRIPT }), false, [4242]);
  route("idle CLI, owner pid alive (open agy TUI) → queue", done(), false, [4242]);
  route("idle CLI, process gone → resume", done(), false, []);
  route("own resume still running → queue", done(), true, []);
  route("transcript outside both brain dirs → reject", done({ transcript: "/elsewhere" }), false, []);
  route("no cwd → reject", done({ cwd: undefined }), false, []);
  route("relative cwd → reject", done({ cwd: "w/proj" }), false, []);
  route("origin.cwd used when cwd absent → resume", done({ cwd: undefined, origin: { cwd: "/w/proj" } }), false, []);
  route("pid 1 is never 'alive' → resume", done({ pid: 1 }), false, [1]);
  return out;
}

export default {
  source: "src/core/antigravity-inbox.ts (replyText, replyMessageId, antigravitySurface, replyRoute)",
  note: "replyText length is in UTF-16 code units (JS string length). replyRoute input carries the alive-pid list (alive(pid) = alivePids.includes(pid)). null expected = undefined (refused).",
  rows,
} satisfies LedgerFamily;
