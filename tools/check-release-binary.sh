#!/bin/sh
# check-release-binary.sh <file>… — refuse a release binary that carries a builder path (review N2, plan
# 4.6): any `/Users/` or `/home/` string (Windows: `C:\Users\`, or `D:\a\`, the CI runner's checkout) means it was not built through engine/build-release.sh (or a new
# dependency embeds a path the remap misses). Run by tools/sign-macos.sh and the release workflow before
# anything is signed or committed. Prints each hit and exits 1; prints one OK line per clean file.
set -eu
[ "$#" -gt 0 ] || { echo "usage: $0 <binary>…" >&2; exit 2; }
status=0
dev_test_key=04de6648ed72ddd1f38dc2d7bb383bb8bc8e01dacf6e4bcd49ee6bfc8c0239f75de0e3a5ea3abc2ca73cbf0bd55caae2df2fefdfc2395fc2316be0f2234c8af1e8
for f in "$@"; do
  # NOM-368 L8: the update test key's public point (update_manifest.rs DEV_TEST_KEY) only a developer's build
  # may hold: a release binary carrying it could trust files signed with the private half in this repo.
  # perl exits 0 when found, 1 when not; anything else (no perl, unreadable) fails too, never passes quietly.
  found=0
  perl -0777 -ne "exit(index(\$_, pack('H*', '$dev_test_key')) >= 0 ? 0 : 1)" "$f" || found=$?
  case "$found" in
    0) echo "check-release-binary: $f carries the update test key (a developer's build?)" >&2; status=1 ;;
    1) ;;
    *) echo "check-release-binary: $f could not be scanned for the update test key (perl exit $found)" >&2; status=1 ;;
  esac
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
