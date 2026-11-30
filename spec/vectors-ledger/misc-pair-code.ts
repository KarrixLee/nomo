// Pairing code wordlist — BIP39_WORDLIST (src/core/wordlist.ts): exactly 2048 words in the frozen order the
// iPhone app shares. Recorded as count, first/last word and the sha256 of the words one per line (trailing
// newline) — the same digest the source file's header pins. Mirrors src/core/pair-code.test.ts.

import { createHash } from "node:crypto";
import { BIP39_WORDLIST } from "../../src/core/wordlist";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

function rows(): LedgerRow[] {
  return [{
    name: "wordlist/BIP39 English: count, ends, sha256 of one word per line",
    input: null,
    expected: {
      count: BIP39_WORDLIST.length, first: BIP39_WORDLIST[0], last: BIP39_WORDLIST.at(-1),
      index564: BIP39_WORDLIST[564],
      sha256: createHash("sha256").update(`${BIP39_WORDLIST.join("\n")}\n`).digest("hex"),
    },
  }];
}

export default {
  source: "src/core/wordlist.ts (BIP39_WORDLIST)",
  note: "sha256 is over the words joined by \"\\n\" plus one trailing \"\\n\". index564 is the word pair-code.test.ts's uniformIndex example lands on.",
  rows,
} satisfies LedgerFamily;
