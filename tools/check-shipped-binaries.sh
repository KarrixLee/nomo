#!/bin/sh
# check-shipped-binaries.sh [<repo>] — refuse a tree that would ship without its engine (NOM-249). Every user
# auto-updates from main (RELEASE.md), and a hook that finds no runnable binary exits 0 in silence: a main
# without the binaries is Nomo dead for every agent with no error anywhere. CI runs this on every push to main
# and every pull request into main, on Linux x86_64, Linux aarch64 and macOS.
#
# It passes only when:
#   - nomo-darwin, nomo-linux-x86_64 and nomo-linux-aarch64 are committed under plugin/bin/, mode 100755;
#   - plugin/bin/SHA256SUMS is committed, lists exactly those three, and every sum matches;
#   - this machine's binary prints the version in plugin/.claude-plugin/plugin.json and is no developer's
#     build (`--dev-build` exits 1).
# Prints every problem it finds, then exits 1; one OK line per check otherwise.
set -eu
cd "${1:-.}"
status=0
fail() { echo "check-shipped-binaries: $*" >&2; status=1; }
names="nomo-darwin nomo-linux-aarch64 nomo-linux-x86_64"

for n in $names SHA256SUMS; do
  mode=$(git ls-files -s -- "plugin/bin/$n" | cut -d' ' -f1)
  if [ -z "$mode" ]; then fail "plugin/bin/$n is not committed (run the release workflow on release/<version> first)"
  elif [ "$n" != SHA256SUMS ] && [ "$mode" != 100755 ]; then fail "plugin/bin/$n is committed as mode $mode, not 100755"
  fi
done
[ "$status" = 0 ] || exit 1
echo "check-shipped-binaries: the three binaries and SHA256SUMS are committed, the binaries 100755"

listed=$(awk '{ sub(/^\*/, "", $2); print $2 }' plugin/bin/SHA256SUMS | sort | tr '\n' ' ')
[ "$listed" = "$names " ] || fail "plugin/bin/SHA256SUMS lists '$listed', not exactly '$names'"
if command -v sha256sum >/dev/null 2>&1; then sum="sha256sum"; else sum="shasum -a 256"; fi
(cd plugin/bin && $sum -c SHA256SUMS) || fail "a binary does not match plugin/bin/SHA256SUMS"
[ "$status" = 0 ] || exit 1

want=$(sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([0-9.]*\)".*/\1/p' plugin/.claude-plugin/plugin.json | head -n 1)
if [ -d /System/Library/CoreServices ]; then bin=plugin/bin/nomo-darwin; else bin=plugin/bin/nomo-linux-$(uname -m); fi
got=$("$bin" --version 2>&1) || got="(exit $?) $got"
[ "$got" = "$want" ] || fail "$bin --version says '$got', plugin.json says '$want'"
if "$bin" --dev-build >/dev/null 2>&1; then fail "$bin is a developer's build"; fi
[ "$status" = 0 ] || exit 1
echo "check-shipped-binaries: $bin reports $want and is a release build"
