// Presence heartbeat — presenceVersion (src/core/presence.ts): per agent the highest pluginVersion its own records
// stamped, one agent per heartbeat minute (agents sorted, index = floor(now / 60 000) mod count); none when no
// record names a version. Mirrors src/core/presence.test.ts.

import { PRESENCE_EVERY_MS, presenceVersion } from "../../src/core/presence";
import type { SessionRecord } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const rec = (over: Record<string, unknown>): Record<string, unknown> => ({ pid: 1, machine: "m", label: "l", ts: 1, ...over });

function rows(): LedgerRow[] {
  if (PRESENCE_EVERY_MS !== 60_000) throw new Error(`misc-presence: PRESENCE_EVERY_MS is ${PRESENCE_EVERY_MS} (NOMO_TIME_SCALE set?)`);
  const out: LedgerRow[] = [];
  const v = (name: string, records: Record<string, unknown>[], now: number) => out.push({
    name: `presenceVersion/${name}`, input: { records, now }, expected: presenceVersion(records as unknown as SessionRecord[], now) ?? null,
  });
  const mixed = [rec({ agent: "opencode", pluginVersion: "2.5.3" }), rec({ pluginVersion: "2.5.1" }), rec({ pluginVersion: "2.5.0" }), rec({ agent: "codex" })];
  v("minute 0 → claude, its highest", mixed, 0);
  v("minute 1 → opencode", mixed, PRESENCE_EVERY_MS);
  v("minute 2 → claude again", mixed, 2 * PRESENCE_EVERY_MS);
  v("late in minute 1 → still opencode", mixed, 2 * PRESENCE_EVERY_MS - 1);
  v("no record names a version → none", [rec({ agent: "codex" })], 0);
  v("empty version string ignored → none", [rec({ agent: "codex", pluginVersion: "" })], 0);
  v("no records → none", [], 0);
  v("numeric outranking, not string order (2.5.10 > 2.5.9)", [rec({ pluginVersion: "2.5.9" }), rec({ pluginVersion: "2.5.10" })], 0);
  v("three agents rotate (minute 5 → index 2)", [rec({ agent: "cursor", pluginVersion: "2.5.4" }), rec({ agent: "devin", pluginVersion: "2.5.4" }), rec({ pluginVersion: "2.5.3" })], 5 * PRESENCE_EVERY_MS);
  return out;
}

export default {
  source: "src/core/presence.ts (presenceVersion)",
  note: "PRESENCE_EVERY_MS = 60000 (generation refuses a scaled clock). A record with no agent is claude. null expected = undefined (no version to report).",
  rows,
} satisfies LedgerFamily;
