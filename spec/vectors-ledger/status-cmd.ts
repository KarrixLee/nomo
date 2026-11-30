// Ledger vectors: the pure parsers and wording of src/entries/status-cmd.ts (mirrors src/entries/cc-status.test.ts,
// src/entries/pair.test.ts humanAge and src/core/antigravity.test.ts plainAge).
import {
  hooksAppearStale, humanAge, parseCodexPluginState, parseLanTrace, plainAge, runtimeFloorWarning,
} from "../../src/entries/status-cmd";
import type { LedgerFamily } from "../gen-vectors-ledger";

const plugin = (name: string, toml: string) => ({ name: `parseCodexPluginState ${name}`, input: { toml }, expected: parseCodexPluginState(toml) });

const NOW = 1_000_000_000_000;
const MIN = 60_000;
const DAY = 24 * 60 * MIN;
const stale = (name: string, now: number, sessionMtime: number, hookStamp: number) => ({
  name: `hooksAppearStale ${name}`, input: { now, sessionMtime, hookStamp }, expected: hooksAppearStale(now, sessionMtime, hookStamp),
});

const LAN_NOW = 1_000_000_000;
const lanLine = (o: object) => JSON.stringify({ ts: LAN_NOW, pid: 1, event: "lan", ...o });
/** parseLanTrace's summary with `undefined` optional fields dropped (JSON-safe). */
const lan = (raw: string) => JSON.parse(JSON.stringify(parseLanTrace(raw)));

const family: LedgerFamily = {
  source: "src/entries/status-cmd.ts (parseCodexPluginState, parseLanTrace, hooksAppearStale, runtimeFloorWarning, humanAge, plainAge)",
  note: "runtimeFloorWarning null = no warning. parseLanTrace omits absent optional fields (op/why).",
  rows: () => [
    plugin("empty config", ""),
    plugin("unrelated section", "[other.section]\nkey = 1\n"),
    plugin("nomo section without enabled key", `[plugins."nomo@nomo"]\n`),
    plugin("enabled = false in the nomo section, a later section's enabled ignored", `[plugins."nomo@nomo"]\nenabled = false\n\n[plugins."other@x"]\nenabled = true\n`),
    plugin("nomo-cc trust sections count as ccTrusted", `[plugins."nomo@nomo"]\n\n[hooks.state."nomo@nomo:hooks/codex-hooks.json#0"]\ntrusted_hash = "a"\n\n${
      Array.from({ length: 3 }, (_, i) => `[hooks.state."nomo-cc@nomo:hooks/hooks.json#${i}"]\ntrusted_hash = "c${i}"`).join("\n\n")}\n`),
    plugin("an unrelated plugin's enabled = false does not flip nomo", `[plugins."other@x"]\nenabled = false\n\n[plugins."nomo@nomo"]\n`),
    (() => {
      const raw = [
        "{ this is a torn line",
        lanLine({ result: "bound", port: 1111, lid: "aaaaaaaa-old", ts: LAN_NOW - 60_000 }),
        JSON.stringify({ ts: LAN_NOW - 5_000, pid: 1, event: "lan", result: "bound", port: 2222, lid: "bbbbbbbb-new" }),
        JSON.stringify({ ts: LAN_NOW - 1_000, pid: 1, event: "focus", result: "ok" }),
      ].join("\n");
      return { name: "parseLanTrace newest bound wins, torn and foreign lines skipped", input: { raw }, expected: lan(raw) };
    })(),
    (() => {
      const raw = [
        JSON.stringify({ ts: LAN_NOW - 90_000, pid: 1, event: "lan", result: "bound", port: 5000, lid: "abcdefgh-1" }),
        JSON.stringify({ ts: LAN_NOW - 40_000, pid: 1, event: "lan", result: "hint", hosts: 2 }),
        JSON.stringify({ ts: LAN_NOW - 30_000, pid: 1, event: "lan", result: "reject", why: "bad key" }),
        JSON.stringify({ ts: LAN_NOW - 20_000, pid: 1, event: "lan", result: "reject" }),
        JSON.stringify({ ts: LAN_NOW - 10_000, pid: 1, event: "lan", result: "ok", op: "ping" }),
        JSON.stringify({ ts: LAN_NOW - 5_000, pid: 1, event: "lan", result: "bind-failed", why: "EADDRINUSE" }),
      ].join("\n");
      return { name: "parseLanTrace every result kind, newest of each", input: { raw }, expected: lan(raw) };
    })(),
    stale("session mtime 0, no stamp", NOW, 0, 0),
    stale("session mtime 0, old stamp", NOW, 0, NOW - DAY),
    stale("stamp 9 min behind the newest session", NOW, NOW - 2 * MIN, NOW - 11 * MIN),
    stale("stamp exactly 10 min behind the newest session", NOW, NOW - 2 * MIN, NOW - 12 * MIN),
    stale("stamp 18 min behind the newest session", NOW, NOW - 2 * MIN, NOW - 20 * MIN),
    stale("activity 8 days old, no stamp", NOW, NOW - 8 * DAY, 0),
    stale("activity 8 days old, 30-day-old stamp", NOW, NOW - 8 * DAY, NOW - 30 * DAY),
    ...[["bun", "1.4.3"], ["bun", "1.4.2"], ["bun", "1.3.9"], ["bun", "1.4.4"], ["bun", "1.5.0"], ["node", "22.23.3"], ["node", "v22.23.3"],
      ["node", "22.23.4"], ["node", "20.1.0"], ["bun", "garbage"]].map(([name, version]) => ({
      name: `runtimeFloorWarning ${name} ${version}`, input: { name, version }, expected: runtimeFloorWarning(name, version) ?? null,
    })),
    ...[12_000, 59_999, 60_000, 5 * MIN, 3_600_000 - 1, 3 * 3_600_000, 86_400_000 - 1, 2 * 86_400_000, -5].map((ms) => ({
      name: `humanAge ${ms}`, input: { ms }, expected: humanAge(ms),
    })),
    ...[0, 59_000, 60_000, 120_000, 3_600_000, 7_200_000, 86_400_000, 86_400_000 * 3, -5].map((ms) => ({
      name: `plainAge ${ms}`, input: { ms }, expected: plainAge(ms),
    })),
  ],
};
export default family;
