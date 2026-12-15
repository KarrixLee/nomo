#!/bin/sh
# Forwards to `nomo setup opencode-install` (engine/src/setup/opencode.rs), which replaced this script in
# 2.5.8 (NOM-340). Kept because a 2.5.5/2.5.6 engine's /nomo-update runs this path after it pulls.
root=$(cd "$(dirname "$0")/.." && pwd -P) || exit 1
if [ -d /System/Library/CoreServices ]; then
  plat=nomo-darwin
else
  arch=
  read -r arch 2>/dev/null </proc/sys/kernel/arch || arch=$(uname -m 2>/dev/null)
  plat=nomo-linux-$arch
fi
[ -x "$root/bin/$plat" ] || { echo "opencode-install: $root/bin/$plat is missing — this copy of Nomo has no engine for this computer" >&2; exit 1; }
# An engine older than 2.5.8 has no `setup` and exits 0 in silence on a name it does not know.
"$root/bin/$plat" --entries 2>/dev/null | grep -qx setup || { echo "opencode-install: $root/bin/$plat has no \`nomo setup\` (older than 2.5.8), so nothing was changed — update Nomo (bunx nomo-ai@latest) and try again" >&2; exit 1; }
exec "$root/bin/$plat" setup opencode-install "$@"
