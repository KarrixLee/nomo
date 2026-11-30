// Record builders and the stale-snapshot write guards of the watchdog (src/entries/cc-watchdog.ts). Inputs mirror
// src/entries/cc-watchdog.test.ts.
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import type { SessionRecord } from "../../src/core/shared";
import { PLUGIN_VERSION } from "../../src/core/shared";
import type { DiscoveredSession } from "../../src/core/adapter";
import {
  buildHeartbeatEnvelope, buildProvisionalRecord, pendingDoneRetryWrite, pendingDoneSettleWrite, recordMovedSince, titleRepairedRecord,
} from "../../src/entries/cc-watchdog";

type R = Partial<SessionRecord> & Record<string, unknown>;
const rec = (over: R = {}): SessionRecord => ({ pid: 4242, machine: "mac", label: "proj", ts: 1_000_000, ...over }) as SessionRecord;
const disc = (over: Partial<DiscoveredSession> = {}): DiscoveredSession =>
  ({ pid: 5150, sessionId: "codex-pid-5150", title: "api-status", label: "api-status", ...over });
/** The plugin version inside a `dbg` breadcrumb changes every release; vectors carry a placeholder. */
const unversion = <T>(v: T): T => JSON.parse(JSON.stringify(v ?? null).split(PLUGIN_VERSION).join("<PLUGIN_VERSION>"));

const family: LedgerFamily = {
  source: "src/entries/cc-watchdog.ts (titleRepairedRecord, buildProvisionalRecord, recordMovedSince, pendingDoneSettleWrite, pendingDoneRetryWrite; buildHeartbeatEnvelope for the restamp check)",
  note: "\"<PLUGIN_VERSION>\" in a dbg string stands for the running plugin version. buildProvisionalRecord rows use discoveries with no cwd, so no gitDir/cwd/tuiCwd/branch is resolved. expected null = the guard writes nothing.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const push = (name: string, input: unknown, expected: unknown) => rows.push({ name, input, expected: unversion(expected) });

    // titleRepairedRecord
    const tr = (name: string, record: SessionRecord, title: string, blob: string, pairingId: string) =>
      push(`titleRepairedRecord ${name}`, { record, title, blob, pairingId }, titleRepairedRecord(record, title, blob, pairingId));
    tr("stale pairingId replaced", rec({ agent: "codex", pairingId: "old-pairing" }), "Refactor the parser", "NEWBLOB", "current-pairing");
    tr("missing pairingId stamped", rec({ agent: "codex" }), "t", "B", "current-pairing");
    tr("empty pairingId keeps the old stamp", rec({ agent: "codex", pairingId: "old-pairing" }), "t", "B", "");
    const stale = rec({ agent: "codex", op: "update", prio: 0, pairingId: "old-pairing" });
    const repaired = titleRepairedRecord(stale, "Refactor the parser", "NEWBLOB", "current-pairing");
    push("titleRepairedRecord then heartbeat passes the key-rotation guard",
      { record: stale, title: "Refactor the parser", blob: "NEWBLOB", pairingId: "current-pairing", heartbeat: { sessionId: "s", now: 99, currentPairingId: "current-pairing" } },
      { heartbeatBefore: buildHeartbeatEnvelope("s", stale, 99, "current-pairing"), heartbeatAfter: buildHeartbeatEnvelope("s", repaired, 99, "current-pairing") });

    // buildProvisionalRecord
    const pr = (name: string, d: DiscoveredSession, blobAgentFields: { agent?: "codex" }, now: number, pairingId?: string, idle = false) =>
      push(`buildProvisionalRecord ${name}`, { discovered: d, machine: "Mac", blob: "BLOB", blobAgentFields, now, pairingId: pairingId ?? null, idle },
        buildProvisionalRecord(d, "Mac", "BLOB", blobAgentFields, now, pairingId, idle));
    pr("working codex discovery", disc(), { agent: "codex" }, 4242);
    pr("idle codex discovery with pairing", disc({ idle: true }), { agent: "codex" }, 4242, "p1", true);
    pr("title-less discovery stores no title", disc({ title: undefined }), { agent: "codex" }, 1);
    pr("empty agent fields omit agent and dbg", disc(), {}, 1);
    pr("unknown agent literal carried", disc(), { agent: "some-future-agent" as "codex" }, 5_000, "p1");

    // stale-snapshot guard
    const NOW = 9_000_000;
    const snap = rec({ lastEvent: "done", op: "done", sentDone: true, donePending: true, blob: "B", ts: NOW - 60_000 });
    for (const [name, fresh] of [
      ["identical → not moved", { ...snap }],
      ["ts differs → moved", { ...snap, ts: snap.ts + 1 }],
      ["lastEvent differs → moved", { ...snap, lastEvent: "working" }],
      ["op differs → moved", { ...snap, op: "update" }],
      ["blob re-seal only → not moved", { ...snap, blob: "other" }],
    ] as const) push(`recordMovedSince ${name}`, { snapshot: snap, fresh }, recordMovedSince(snap, fresh as SessionRecord));

    const settled = { ...snap, lastEvent: "done", sentDone: true, op: "done", donePending: undefined, doneAttempts: undefined } as SessionRecord;
    for (const [name, fresh] of [
      ["unchanged → settled", { ...snap }],
      ["unreadable → settled", null],
      ["moved to working → nothing", { ...snap, ts: NOW, lastEvent: "working", op: "update", donePending: undefined }],
      ["moved but still done → fresh minus debt", { ...snap, ts: NOW, title: "newer", doneAttempts: 2 }],
      ["moved, done, debt already cleared → nothing", { ...snap, ts: NOW, donePending: undefined }],
    ] as const) push(`pendingDoneSettleWrite ${name}`, { snapshot: snap, fresh, settled },
      pendingDoneSettleWrite(snap, fresh as SessionRecord | null, settled));

    for (const [name, fresh] of [
      ["unreadable → snapshot + attempts", null],
      ["unchanged → fresh + attempts", { ...snap, title: "fresh" }],
      ["moved to working → nothing", { ...snap, ts: NOW, lastEvent: "working", op: "update" }],
      ["moved but still done → fresh + attempts", { ...snap, ts: NOW, title: "newer" }],
    ] as const) push(`pendingDoneRetryWrite ${name}`, { snapshot: snap, fresh, attempts: 3 },
      pendingDoneRetryWrite(snap, fresh as SessionRecord | null, 3));

    return JSON.parse(JSON.stringify(rows)) as LedgerRow[];
  },
};
export default family;
