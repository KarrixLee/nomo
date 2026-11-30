// buildStatePlaintext — the blob plaintext the Mac authors for a state the record's own blob does not
// describe. Mirrors src/core/session-state.test.ts ("buildStatePlaintext — …") and the unknown-agent rows of
// src/entries/cc-watchdog.test.ts ("an agent kind this build does not know survives every rebuild path").
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { buildStatePlaintext } from "../../src/core/session-state";
import type { CCStatus, SessionRecord } from "../../src/core/shared";

const NOW = 1_800_000_000_000;
const rec = (over: Partial<SessionRecord> = {}): SessionRecord => ({
  pid: 4391, machine: "mac-mini", label: "api-status", ts: NOW, op: "update", prio: 0, blob: "sealed-blob", pairingId: "pairing-abc", ...over,
});

interface In { record: SessionRecord; status: CCStatus; at: number; titleFallback?: string; sessionId?: string; fixture?: Record<string, string> }

const family: LedgerFamily = {
  source: "src/core/session-state.ts (buildStatePlaintext)",
  note: "input mirrors the call buildStatePlaintext(record, status, at, titleFallback?, sessionId?). `fixture` (branch rows only): files to write under a temp dir before the call, relative to it; \"<root>\" in input/expected is that dir. The codex `dbg` tail embeds PLUGIN_VERSION, the unbundled 0.0.0-dev.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const call = (i: In) => buildStatePlaintext(i.record, i.status, i.at, i.titleFallback, i.sessionId);
    const add = (name: string, input: In) => {
      const i = JSON.parse(JSON.stringify(input)) as In;
      rows.push({ name: `buildStatePlaintext ${name}`, input: i, expected: JSON.parse(JSON.stringify(call(i))) });
    };
    add("keys: full codex record", { record: rec({ title: "Fix the LAN feed", model: "claude-fable-5", turnStartedAt: 1_700_000_000, agent: "codex" }), status: "done", at: NOW });
    add("shape: claude minimal key order", { record: rec({ title: "t" }), status: "working", at: NOW });
    add("shape: corrupt record coerces to empty strings", { record: { pid: 1, ts: NOW } as unknown as SessionRecord, status: "done", at: NOW });
    add("shape: no sessionId omits sid", { record: rec({}), status: "working", at: NOW });
    add("shape: sessionId rides as sid", { record: rec({ title: "t" }), status: "done", at: NOW, sessionId: "996bca26-c381-4cf3-acb8-314eb3e8c0a8" });
    add("shape: title fallback when the record has none", { record: rec({}), status: "done", at: NOW, titleFallback: "api-status-53" });
    add("shape: pluginVersion restamped", { record: rec({ title: "t", pluginVersion: "2.5.4" }), status: "working", at: NOW + 999 });
    const planFull = "- [x] read the feed\n- [ ] **fix the skip**";
    add("plan: ambient (opencode) restated", { record: rec({ title: "t", agent: "opencode", planFull }), status: "working", at: NOW });
    add("plan: claude proposal not restated", { record: rec({ title: "t", planFull }), status: "working", at: NOW });
    add("plan: codex proposal not restated", { record: rec({ title: "t", agent: "codex", planFull }), status: "working", at: NOW });
    add("plan: opencode with no parked plan", { record: rec({ title: "t", agent: "opencode" }), status: "done", at: NOW });
    add("fit: codex dbg rides when there is room", { record: rec({ agent: "codex", title: "short" }), status: "done", at: NOW });
    add("fit: dbg is the first sacrifice", { record: rec({ agent: "codex", title: "t".repeat(2_100) }), status: "done", at: NOW });

    // The unknown-agent literal (cc-watchdog.test.ts): carried raw; claude (absent) omits the key.
    const r = rec({ agent: "some-future-agent", title: "t", folderKey: "0123456789ab", blob: "sealed-by-the-peer", ts: 5_000, pairingId: "p1" });
    add("agent: unknown literal carried", { record: r, status: "done", at: 5_000 });
    add("agent: claude omitted", { record: { ...r, agent: undefined }, status: "done", at: 5_000 });

    // The LIVE branch: read from the pinned gitDir on every call, rides after folderKey, cwd never sent.
    for (const head of ["ref: refs/heads/feat/hybrid-lan\n", "ref: refs/heads/release/2.0\n"]) {
      const root = mkdtempSync(join(tmpdir(), "nomo-ledger-branch-"));
      try {
        mkdirSync(join(root, ".git"));
        writeFileSync(join(root, ".git", "HEAD"), head);
        const input: In = { record: rec({ title: "t", folderKey: "0123456789ab", cwd: root, gitDir: join(root, ".git") }), status: "working", at: NOW };
        const out = JSON.stringify(call(input));
        const rel = (s: string) => JSON.parse(s.split(root).join("<root>"));
        rows.push({
          name: `buildStatePlaintext branch: ${head.trim().slice(16)}`,
          input: { ...rel(JSON.stringify(input)), fixture: { ".git/HEAD": head } },
          expected: rel(out),
        });
      } finally {
        rmSync(root, { recursive: true, force: true });
      }
    }
    add("branch: no pinned cwd omits the key", { record: rec({ title: "t" }), status: "working", at: NOW });
    return rows;
  },
};
export default family;
