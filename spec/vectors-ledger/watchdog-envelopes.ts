// The watchdog's corrective / heartbeat / discovery frame builders (src/entries/cc-watchdog.ts). Inputs mirror
// src/entries/cc-watchdog.test.ts. Sealed blobs use a random IV, so `expected.envelope.blob` is "<sealed>" and
// `expected.blob` is the decrypted plaintext (key order preserved).
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import type { SessionRecord } from "../../src/core/shared";
import { PLUGIN_VERSION } from "../../src/core/shared";
import type { DiscoveredSession } from "../../src/core/adapter";
import { decryptBlob, encryptBlobWithIVForVectors } from "../../src/core/crypto";
import {
  buildDoneEnvelope, buildHeartbeatEnvelope, buildNeedsAttentionEnvelope, buildProvisionalBlob, buildTitleRepairEnvelope, buildWorkingEnvelope,
  setCodexBridgeDown,
} from "../../src/entries/cc-watchdog";

type R = Partial<SessionRecord> & Record<string, unknown>;
type Bytes = Uint8Array<ArrayBuffer>;
const KEY = new Uint8Array(32).fill(9) as Bytes;
const KEY_HEX = Buffer.from(KEY).toString("hex");
const IV = new Uint8Array(12).fill(7) as Bytes;
const rec = (over: R = {}): SessionRecord => ({ pid: 4242, machine: "mac", label: "proj", ts: 1_000_000, ...over }) as SessionRecord;
const disc = (over: Partial<DiscoveredSession> = {}): DiscoveredSession =>
  ({ pid: 5150, sessionId: "codex-pid-5150", title: "api-status", label: "api-status", ...over });
const unversion = <T>(v: T): T => JSON.parse(JSON.stringify(v ?? null).split(PLUGIN_VERSION).join("<PLUGIN_VERSION>"));

/** An envelope with its sealed blob opened: { envelope (blob → "<sealed>"), blob (plaintext) }. */
async function opened(env: object | null): Promise<unknown> {
  if (env === null) return null;
  const e = env as Record<string, unknown>;
  if (typeof e.blob !== "string") return { envelope: e };
  return { envelope: { ...e, blob: "<sealed>" }, blob: await decryptBlob(KEY, e.blob) };
}

const family: LedgerFamily = {
  source: "src/entries/cc-watchdog.ts (buildDoneEnvelope, buildNeedsAttentionEnvelope, buildWorkingEnvelope, buildTitleRepairEnvelope, buildHeartbeatEnvelope, buildProvisionalBlob; OpenCode append-last keys via core/shared.ts carriedSessionKeys)",
  note: "keyHex is the e2e key (32 × 0x09). A builder that seals returns expected {envelope, blob}: envelope.blob is \"<sealed>\" (random IV) and blob is the decrypted plaintext; buildProvisionalBlob's expected is {blob}. Heartbeat frames are not sealed here (they re-send record.blob verbatim). Every argument is named in input; a null argument is undefined. \"<PLUGIN_VERSION>\" in dbg stands for the running plugin version. Records and discoveries carry no cwd/gitDir, so no live branch is read. OpenCode record blobs are sealed with IV 12 × 0x07 so the input is fixed. Rows named \"…while the Codex bridge is down\" are built with the helper's cxbridge:down state set (the control socket missing); every other row with it clear.",
  rows: async () => {
    const rows: LedgerRow[] = [];
    const push = (name: string, input: Record<string, unknown>, expected: unknown) =>
      rows.push({ name, input: { keyHex: KEY_HEX, ...input }, expected: unversion(expected) });

    const done = async (name: string, a: { sessionId: string; record: SessionRecord; now: number; agent?: string; at?: number }) =>
      push(`buildDoneEnvelope ${name}`, { ...a, agent: a.agent ?? null, at: a.at ?? null },
        await opened(await buildDoneEnvelope(a.sessionId, a.record, a.now, KEY, a.agent as "claude", a.at)));
    const attn = async (name: string, a: { sessionId: string; record: SessionRecord; now: number; agent?: string; at?: number }) =>
      push(`buildNeedsAttentionEnvelope ${name}`, { ...a, agent: a.agent ?? null, at: a.at ?? null },
        await opened(await buildNeedsAttentionEnvelope(a.sessionId, a.record, a.now, KEY, a.agent as "claude", a.at)));
    const working = async (name: string, a: { sessionId: string; record: SessionRecord; now: number; agent?: string }) =>
      push(`buildWorkingEnvelope ${name}`, { ...a, agent: a.agent ?? null },
        await opened(await buildWorkingEnvelope(a.sessionId, a.record, a.now, KEY, a.agent as "claude")));
    const repair = async (name: string, a: { sessionId: string; record: SessionRecord; title: string; now: number; agent?: string; at?: number; held?: boolean }) =>
      push(`buildTitleRepairEnvelope ${name}`, { ...a, agent: a.agent ?? null, at: a.at ?? null, held: a.held ?? false },
        await opened(await buildTitleRepairEnvelope(a.sessionId, a.record, a.title, a.now, KEY, a.agent as "codex", a.at, a.held)));
    const hb = (name: string, a: { sessionId: string; record: SessionRecord; now: number; currentPairingId?: string; held?: boolean }) =>
      push(`buildHeartbeatEnvelope ${name}`, { ...a, currentPairingId: a.currentPairingId ?? null, held: a.held ?? false },
        buildHeartbeatEnvelope(a.sessionId, a.record, a.now, a.currentPairingId, a.held));

    // an agent kind this build does not know survives every rebuild
    const FUTURE = "some-future-agent";
    const fr = rec({ agent: FUTURE, title: "t", folderKey: "0123456789ab", blob: "sealed-by-the-peer", ts: 5_000, pairingId: "p1" });
    await done("unknown agent literal", { sessionId: "s", record: fr, now: 5_000, agent: FUTURE, at: 5 });
    await attn("unknown agent literal", { sessionId: "s", record: fr, now: 5_000, agent: FUTURE, at: 5 });
    await working("unknown agent literal", { sessionId: "s", record: fr, now: 5_000, agent: FUTURE });
    await repair("unknown agent literal", { sessionId: "s", record: fr, title: "fixed", now: 5_000, agent: FUTURE, at: 5 });

    // corrupt-but-parsed record / no cached title
    const bad = { pid: 1, ts: 1 } as unknown as SessionRecord;
    await done("corrupt record coerces machine/label to empty", { sessionId: "s", record: bad, now: 5 });
    await attn("corrupt record coerces machine/label to empty", { sessionId: "s", record: bad, now: 5 });
    await done("no cached title seals empty title", { sessionId: "s", record: rec(), now: 5 });
    await done("cached sessionStartedAt rides as startedAt", { sessionId: "s", record: rec({ machine: "m", label: "l", sessionStartedAt: 700 }), now: 5 });

    // attention: turn anchor, session start, model
    await attn("turnStartedAt in blob, startedAt on envelope", { sessionId: "s", record: rec({ turnStartedAt: 1_751_900_000, sessionStartedAt: 700 }), now: 5 });
    await attn("bare record omits turnStartedAt and startedAt", { sessionId: "s", record: rec(), now: 5 });
    await attn("codex model rides the blob", { sessionId: "s", record: rec({ model: "gpt-5-codex" }), now: 5, agent: "codex" });
    await attn("empty model omitted", { sessionId: "s", record: rec({ model: "" }), now: 5 });

    // title repair
    await repair("needsAttention record keeps prio 1", { sessionId: "sess-10", record: rec({ agent: "codex", lastEvent: "needsAttention", op: "update", prio: 1 }), title: "Approve the patch?", now: 7, agent: "codex" });
    const q = rec({ agent: "codex", lastEvent: "needsAttention", op: "update", prio: 1, attentionKind: "userInput" });
    await repair("userInput record carries attentionKind", { sessionId: "s", record: q, title: "t", now: 7, agent: "codex" });
    await repair("userInput record held withholds attentionKind", { sessionId: "s", record: q, title: "t", now: 7, agent: "codex", at: 1, held: true });
    await repair("userInput marker on a prio-0 working record withheld", { sessionId: "s", record: { ...q, prio: 0, lastEvent: "working" }, title: "t", now: 7, agent: "codex" });

    // heartbeat
    hb("done op/prio 1 re-sent as is", { sessionId: "s", record: rec({ op: "done", prio: 1, blob: "B" }), now: 5 });
    const hq = rec({ op: "update", prio: 1, blob: "Q", attentionKind: "userInput" });
    hb("update/prio 1 userInput carries attentionKind", { sessionId: "s", record: hq, now: 5 });
    hb("prio 0 withholds attentionKind", { sessionId: "s", record: { ...hq, prio: 0 }, now: 5 });
    hb("done withholds attentionKind", { sessionId: "s", record: { ...hq, op: "done" }, now: 5 });
    hb("unmarked record sends none", { sessionId: "s", record: { ...hq, attentionKind: undefined }, now: 5 });
    hb("held withholds attentionKind", { sessionId: "s", record: hq, now: 5, held: true });
    hb("cached sessionStartedAt rides as startedAt", { sessionId: "s", record: rec({ op: "update", blob: "B", sessionStartedAt: 700 }), now: 5 });
    hb("no cached start omits startedAt", { sessionId: "s", record: rec({ op: "update", blob: "B" }), now: 5 });
    hb("guard armed, no pairingId stamp → null", { sessionId: "s", record: rec({ op: "update", prio: 0, blob: "B" }), now: 5, currentPairingId: "pair-live" });

    // provisional blob
    const pb = async (name: string, d: DiscoveredSession, blobAgentFields: Record<string, unknown>, at?: number) =>
      push(`buildProvisionalBlob ${name}`, { discovered: d, machine: "Mac", blobAgentFields, at: at ?? null },
        { blob: await decryptBlob(KEY, await buildProvisionalBlob(d, "Mac", blobAgentFields as { agent?: "codex" }, KEY, at)) });
    await pb("title-less discovery seals empty title", disc({ title: undefined }), { agent: "codex" });
    await pb("empty agent fields omit agent", disc(), {});
    await pb("codex discovery carries no model", disc({ model: "gpt-5-codex" } as Partial<DiscoveredSession>), { agent: "codex" });
    await pb("unknown agent literal carried", disc({ sessionId: "s", pid: 4242, title: "t", label: "proj" }), { agent: FUTURE }, 5);

    // OpenCode 2.x append-last keys (carriedSessionKeys)
    const ALL = {
      controls: ["reply", "interrupt", "denyNote"], phase: "compacting", retryAt: 9, retryReason: "rateLimited",
      outcome: "interrupted", outcomeReason: "r", bgAgents: 2, replies: { "mid-aaaaaaaa": "d" },
    };
    const oc = async (status: string, agent = "opencode") =>
      ({ pid: 1, machine: "m", label: "l", ts: 1, title: "t", agent, blob: await encryptBlobWithIVForVectors(KEY, { status, ...ALL }, IV) }) as SessionRecord;
    await done("opencode done keeps done keys", { sessionId: "ses_1", record: await oc("done"), now: 1, agent: "opencode" });
    await working("opencode working keeps working keys", { sessionId: "ses_1", record: await oc("working"), now: 1, agent: "opencode" });
    await attn("opencode attention keeps only session-level keys", { sessionId: "ses_1", record: await oc("needsAttention"), now: 1, agent: "opencode" });
    await done("opencode corrective over a working blob inherits no outcome", { sessionId: "ses_1", record: await oc("working"), now: 1, agent: "opencode" });
    await done("claude record with opencode keys in its blob carries none", { sessionId: "s", record: await oc("done", "claude"), now: 1 });

    // ── wave 2 (ledger fill) ──
    await repair("codex working record keeps op/prio/status, title fixed, model kept", {
      sessionId: "sess-9", record: rec({ agent: "codex", lastEvent: "working", op: "update", prio: 0, model: "gpt-5-codex" }), title: "Refactor the parser", now: 4242, agent: "codex",
    });
    const attnQ = async (name: string, a: { record: SessionRecord; agent: string; detail?: string; attentionKind?: "userInput" }) =>
      push(`buildNeedsAttentionEnvelope ${name}`, { sessionId: "s", record: a.record, now: 5, agent: a.agent, at: 5, detail: a.detail ?? null, attentionKind: a.attentionKind ?? null },
        await opened(await buildNeedsAttentionEnvelope("s", a.record, 5, KEY, a.agent as "claude", 5, a.detail, a.attentionKind)));
    await attnQ("codex recovered question carries detail and attentionKind", { record: rec({ machine: "Mac", label: "proj" }), agent: "codex", detail: "Scope: Which API should the plan preserve?", attentionKind: "userInput" });
    await attnQ("codex plain approval carries neither", { record: rec(), agent: "codex" });
    await attnQ("claude question never carries attentionKind", { record: rec(), agent: "claude", detail: "Question?", attentionKind: "userInput" });

    // the record's own integration version, never the helper's
    const v240 = { pid: 1, machine: "m", label: "l", ts: 1, title: "t", agent: "opencode", pluginVersion: "2.4.0" } as SessionRecord;
    await done("record pluginVersion 2.4.0 restated", { sessionId: "ses_1", record: v240, now: 1, agent: "opencode" });
    await attn("record pluginVersion 2.4.0 restated", { sessionId: "ses_1", record: v240, now: 1, agent: "opencode" });

    // cxbridge:down rides every Codex frame while the control socket is missing
    setCodexBridgeDown(true);
    try {
      const bare = { pid: 1, machine: "m", label: "l", ts: 1, blob: "" } as SessionRecord;
      await done("codex while the Codex bridge is down", { sessionId: "s1", record: bare, now: 1_000, agent: "codex" });
      await working("codex while the Codex bridge is down", { sessionId: "s1", record: bare, now: 1_000, agent: "codex" });
      await attn("codex while the Codex bridge is down", { sessionId: "s1", record: bare, now: 1_000, agent: "codex" });
      await pb("codex discovery while the Codex bridge is down", { sessionId: "s1", pid: 2, label: "l", title: "t" } as DiscoveredSession, { agent: "codex" });
      await done("claude while the Codex bridge is down", { sessionId: "s1", record: bare, now: 1_000 });
    } finally {
      setCodexBridgeDown(false);
    }

    return rows;
  },
};
export default family;
