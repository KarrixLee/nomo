// OpenCode self-update — REMOTE_IS_OURS (src/core/shared.ts): checkUpdate only ever acts on a checkout whose
// origin is github.com KarrixLee/nomo (any case, optional .git and trailing slash, https / ssh:// / scp form).
// Look-alike names, look-alike hosts and subgroup paths are refused. Rows mirror src/entries/opencode-update.test.ts.

import { REMOTE_IS_OURS } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const OK = [
  "https://github.com/KarrixLee/nomo", "https://github.com/KarrixLee/nomo.git", "https://github.com/KarrixLee/nomo/",
  "https://github.com/KarrixLee/nomo.git/", "ssh://git@github.com/KarrixLee/nomo.git", "git@github.com:KarrixLee/nomo.git",
  "git@github.com:KarrixLee/nomo", "https://github.com/karrixlee/nomo.git", "git@github.com:karrixlee/NOMO",
];
const BAD = [
  "https://github.com/KarrixLee/nomo-evil.git",
  "https://evil.example/KarrixLee/nomo.git", "git@evil.example:KarrixLee/nomo.git", "ssh://git@evil.example/KarrixLee/nomo",
  "https://github.com.evil.example/KarrixLee/nomo", "https://evil.example/github.com/KarrixLee/nomo",
  "https://gitlab.com/group/KarrixLee/nomo.git", "https://github.com/group/KarrixLee/nomo", "git@github.com:group/KarrixLee/nomo",
  "/Users/me/KarrixLee/nomo", "KarrixLee/nomo", "",
  // Extra edges of the same regex: a second slash, a tail after .git, http, a trailing newline.
  "https://github.com/KarrixLee/nomo//", "https://github.com/KarrixLee/nomo.git.bak", "http://github.com/KarrixLee/nomo",
  "https://github.com/KarrixLee/nomo\n",
];

function rows(): LedgerRow[] {
  return [...OK, ...BAD].map((url) => ({ name: `REMOTE_IS_OURS/${JSON.stringify(url)}`, input: url, expected: REMOTE_IS_OURS.test(url) }));
}

export default {
  source: "src/core/shared.ts (REMOTE_IS_OURS)",
  note: `input = an origin URL; expected = REMOTE_IS_OURS.test(url). The regex: ${REMOTE_IS_OURS.source} (flags ${REMOTE_IS_OURS.flags}).`,
  rows,
} satisfies LedgerFamily;
