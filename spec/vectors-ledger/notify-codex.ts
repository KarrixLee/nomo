// Codex notify backstop — notifyFallbackTitle (src/entries/codex-notify.ts): the first usable user input-message,
// whitespace-collapsed and cleaned like a transcript first prompt; command-UI (<…>) and skill/plugin ([$… / [@…)
// artifacts skipped. Rows mirror src/entries/codex-notify.test.ts.

import { notifyFallbackTitle } from "../../src/entries/codex-notify";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

function rows(): LedgerRow[] {
  return ([
    ["markdown cleaned", ["**refactor** the parser"]],
    ["whitespace collapsed", ["  fix\n\tthe   bug  "]],
    ["skips <…> and [@…", ["<local-command>", "[@nomo-cc](x) pair", "real ask"]],
    ["skips [$…", ["[$skill](x) run", "second"]],
    ["skips blank and non-string", ["   ", 7, "third"]],
    ["empty array → none", []],
    ["only command-UI → none", ["<cmd>"]],
    ["not an array → none", null],
    ["objects only → none", [{ role: "user" }]],
  ] as [string, unknown][]).map(([name, input]) => ({ name: `notifyFallbackTitle/${name}`, input, expected: notifyFallbackTitle(input) ?? null }));
}

export default {
  source: "src/entries/codex-notify.ts (notifyFallbackTitle)",
  note: "input is the notify payload's input-messages value (null = undefined / not an array). null expected = undefined.",
  rows,
} satisfies LedgerFamily;
