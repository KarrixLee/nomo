// The planned run.sh tail (plan section 4.1) and a scratch plugin root that uses it: shared by
// tools/bench-spike.ts (M0) and tools/bench-hook.ts under NOMO_ENGINE=rust, until M11 ships the tail in
// plugin/scripts/run.sh itself. The shipped run.sh is never modified.

import { chmodSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

// The new tail. Everything above the runtime-resolution half (the hook-shim upkeep) is kept verbatim.
export const NEW_TAIL = `# ── ENGINE LAUNCH (plan section 4.1) ─────────────────────────────────────────────────────────────
# $1 is an entry name (cc-status) or the old path form (<root>/dist/cc-status.mjs) that every manifest
# holds today; both reduce to the name with built-ins, no fork. The binary ignores names it does not know.
nomo_entry=\${1##*/}
nomo_entry=\${nomo_entry%.mjs}
[ "$#" -gt 0 ] && shift
case "$0" in */*) nomo_bin=\${0%/*}/../bin ;; *) nomo_bin=../bin ;; esac
# macOS ships one universal file, so no uname fork there; Linux names files after uname -m.
if [ -d /System/Library/CoreServices ]; then
  nomo_bin=$nomo_bin/nomo-darwin
else
  nomo_bin=$nomo_bin/nomo-linux-$(uname -m 2>/dev/null)
fi
[ -x "$nomo_bin" ] && exec "$nomo_bin" "$nomo_entry" "$@"
# No engine for this system: hooks stay silent (exit 0), commands say so.
case "$nomo_entry" in
  pair|unpair|reset|status-cmd|opencode-update)
    echo "Nomo has no engine for this system ($(uname -s) $(uname -m))." >&2
    exit 1 ;;
esac
exit 0
`;
/** Write `<plugin>/scripts/run.sh`: the shipped file's hook-shim upkeep half plus the new tail. */
export function writeScratchRunSh(repo: string, plugin: string): string {
  const shipped = readFileSync(join(repo, "plugin/scripts/run.sh"), "utf8");
  const cut = shipped.indexOf("# NEVER LET BUN READ THE USER'S REPO");
  if (cut < 0) throw new Error("run.sh layout changed: runtime block marker not found");
  const runSh = join(plugin, "scripts/run.sh");
  writeFileSync(runSh, shipped.slice(0, cut) + NEW_TAIL);
  chmodSync(runSh, 0o755);
  return runSh;
}
