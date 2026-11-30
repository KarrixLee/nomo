// The v1 LAN `frames` projection: lanFrameContent (op/prio defaults, refusals, attentionKind gate, the hold
// overlay) and lanFrameSessionLive. Mirrors src/core/lan-listener.test.ts ("frames — pure helpers", "the v1
// projection is byte-identical…") and the unknown-agent rows of src/entries/cc-watchdog.test.ts.
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { LAN_HOLD_MAX_AGE_MS, lanFrameContent, lanFrameSessionLive } from "../../src/core/lan-frames";
import type { DecisionHold, SessionRecord } from "../../src/core/shared";

const j = <T>(x: T): T => JSON.parse(JSON.stringify(x ?? null));

const NOW = 1_800_000_000_000;
const HOLD_AT = NOW - 6_000;
const rec = (over: Partial<SessionRecord> = {}): SessionRecord => ({
  pid: 4242, machine: "mac-mini", label: "api-status", ts: NOW, op: "update", prio: 0, blob: "sealed-blob", pairingId: "pairing-abc", ...over,
});
const hold = (over: Partial<DecisionHold> = {}): DecisionHold => ({ blob: "sealed-decision-pending", at: HOLD_AT, pid: 4242, ...over });

interface ContentIn { record: SessionRecord; pairingId?: string; hold: DecisionHold | null; now: number; alive: boolean }
interface LiveIn { record: SessionRecord; now: number; alive: boolean }

const family: LedgerFamily = {
  source: "src/core/lan-frames.ts (lanFrameContent, lanFrameSessionLive)",
  note: "`alive` is the injected liveness probe's answer for every pid (the hold's holder and the session's). pairingId absent = unpaired listener. expected null = no frame.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const content = (name: string, record: SessionRecord, opts: { pairingId?: string | null; hold?: DecisionHold | null; now?: number; alive?: boolean } = {}) => {
      const i = j({
        record, ...(opts.pairingId === null ? {} : { pairingId: opts.pairingId ?? "pairing-abc" }),
        hold: opts.hold ?? null, now: opts.now ?? NOW, alive: opts.alive ?? true,
      }) as ContentIn;
      rows.push({ name: `lanFrameContent ${name}`, input: i, expected: j(lanFrameContent(i.record, i.pairingId, i.hold, i.now, () => i.alive)) });
    };
    const live = (name: string, record: SessionRecord, alive = true) => {
      const i = j({ record, now: NOW, alive }) as LiveIn;
      rows.push({ name: `lanFrameSessionLive ${name}`, input: i, expected: lanFrameSessionLive(i.record, i.now, () => i.alive) });
    };

    content("defaults: plain record", rec());
    content("defaults: pre-v2 record has no op/prio", rec({ op: undefined, prio: undefined }));
    content("defaults: codex done carries agent", rec({ op: "done", agent: "codex" }));
    content("refusal: no blob", rec({ blob: undefined }));
    content("refusal: empty blob", rec({ blob: "" }));
    content("refusal: other pairing", rec({ pairingId: "pairing-old" }));
    content("refusal: record pairing unknown", rec({ pairingId: undefined }));
    content("refusal: unpaired listener", rec(), { pairingId: null });
    content("refusal: no ts", rec({ ts: undefined as unknown as number }));
    content("refusal: retired codex record", rec({ agent: "codex", retiredAt: NOW }));
    content("attentionKind: rides a prio-1 frame", rec({ prio: 1, attentionKind: "userInput" }));
    content("attentionKind: dropped on a done prio-0 frame", rec({ op: "done", prio: 0, attentionKind: "userInput" }));
    content("legacy: record without the attentionKind key", JSON.parse('{"pid":4242,"machine":"mac-mini","label":"api-status","ts":1800000000000,"op":"update","prio":1,"blob":"sealed-blob","pairingId":"pairing-abc"}'));

    content("hold overlay: live hold over a concurrent prio-1 write", rec({ prio: 1 }), { hold: hold() });
    content("hold overlay: record older than the hold, stamped at the hold", rec({ ts: HOLD_AT - 1_000, prio: 0 }), { hold: hold() });
    content("hold overlay: codex question keeps agent and attentionKind", rec({ prio: 1, agent: "codex", attentionKind: "userInput" }), { hold: hold() });
    content("hold release: prio-0 write after the hold speaks", rec({ prio: 0 }), { hold: hold() });
    content("hold release: done write after the hold speaks", rec({ op: "done", prio: 0 }), { hold: hold() });
    content("hold release: dead holder", rec({ prio: 1 }), { hold: hold(), alive: false });
    content("hold release: TTL", rec({ prio: 1 }), { hold: hold(), now: HOLD_AT + LAN_HOLD_MAX_AGE_MS + 1 });
    content("hold release: TTL edge still live", rec({ prio: 1 }), { hold: hold(), now: HOLD_AT + LAN_HOLD_MAX_AGE_MS });
    content("hold release: empty marker", rec({ prio: 1 }), { hold: hold({ blob: "" }) });
    content("hold release: no marker", rec({ prio: 1 }), { hold: null });

    // The store golden corpus: record x hold x liveness -> the v1 frame (hold at NOW-1000, pid 4242).
    const card = { blob: "sealed-card", at: NOW - 1_000, pid: 4242 };
    const corpus: [string, Partial<SessionRecord>, DecisionHold | undefined, boolean][] = [
      ["plain", {}, undefined, true],
      ["prio 1", { prio: 1 }, undefined, true],
      ["prio 1 question", { prio: 1, attentionKind: "userInput" }, undefined, true],
      ["done", { op: "done" }, undefined, true],
      ["codex, prio absent", { op: "update", prio: undefined, agent: "codex" }, undefined, true],
      ["prio 1 under a live hold", { prio: 1 }, card, true],
      ["prio 0 under a live hold", { prio: 0 }, card, true],
      ["prio 1 under a hold, dead holder", { prio: 1 }, card, false],
    ];
    for (const [name, over, h, alive] of corpus) content(`corpus: ${name}`, rec(over), { hold: h ?? null, alive });

    // The unknown-agent literal (cc-watchdog.test.ts): carried raw; claude (absent) omits the key.
    const r = rec({ agent: "some-future-agent", title: "t", folderKey: "0123456789ab", blob: "sealed-by-the-peer", ts: 5_000, pairingId: "p1" });
    content("agent: unknown literal carried", r, { pairingId: "p1", now: 5_000 });
    content("agent: claude omitted", { ...r, agent: undefined }, { pairingId: "p1", now: 5_000 });

    live("live pid", rec());
    live("dead pid", rec(), false);
    live("24 h cap: 1 ms past", rec({ ts: NOW - 86_400_001 }));
    live("24 h cap: exactly at", rec({ ts: NOW - 86_400_000 }));
    live("no pid", rec({ pid: undefined as unknown as number }));
    live("no ts", rec({ ts: undefined as unknown as number }));
    live("codex retiredAt", rec({ agent: "codex", retiredAt: NOW }));
    return rows;
  },
};
export default family;
