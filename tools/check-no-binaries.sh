#!/bin/sh
# check-no-binaries.sh <base> <head> — fail when an engine binary or its checksum file is added or changed
# between two commits (plan 4.4): plugin/bin/ is committed only on release/<ver>, by the release workflow
# (`git add -f`), so a 5 MB file never slips into a feature commit. CI runs it on every branch but
# release/* and main.
set -eu
[ "$#" -eq 2 ] || { echo "usage: $0 <base> <head>" >&2; exit 2; }
files=$(git diff --name-only --diff-filter=AMRC "$1" "$2" -- 'plugin/bin/nomo-*' 'plugin/bin/SHA256SUMS' 'plugin/bin/BUILD_STAMP')
if [ -n "$files" ]; then
  echo "check-no-binaries: engine binaries belong only on release/* (built by CI). Remove them from this branch:" >&2
  printf '  %s\n' $files >&2
  echo "  git rm -q --cached -r plugin/bin && git commit  (main -> dev: tools/merge-main-into-dev.sh does it, NOM-251)" >&2
  exit 1
fi
echo "check-no-binaries: no plugin/bin files between ${1%"${1#???????}"} and ${2%"${2#???????}"}"
