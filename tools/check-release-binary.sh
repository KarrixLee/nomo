#!/bin/sh
# check-release-binary.sh <file>… — refuse a release binary that carries a builder path (review N2, plan
# 4.6): any `/Users/` or `/home/` string (Windows: `C:\Users\`, or `D:\a\`, the CI runner's checkout) means it was not built through engine/build-release.sh (or a new
# dependency embeds a path the remap misses). Run by tools/sign-macos.sh and the release workflow before
# anything is signed or committed. Prints each hit and exits 1; prints one OK line per clean file.
set -eu
[ "$#" -gt 0 ] || { echo "usage: $0 <binary>…" >&2; exit 2; }
status=0
for f in "$@"; do
  hits=$(LC_ALL=C grep -a -o -E '/(Users|home)/[[:print:]]{0,60}|[A-Za-z]:\\(Users|a)\\[[:print:]]{0,60}' "$f" | sort -u || true)
  if [ -n "$hits" ]; then
    echo "check-release-binary: $f carries builder paths:" >&2
    printf '%s\n' "$hits" | sed 's/^/  /' >&2
    status=1
  else
    echo "check-release-binary: $f: no builder paths"
  fi
done
exit "$status"
