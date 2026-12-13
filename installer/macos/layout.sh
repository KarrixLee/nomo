#!/bin/bash
# layout.sh <outdir> [<committed-dir>]: the dmg window's layout (NOM-398). dmgbuild (pinned by hash in
# requirements.txt) writes an HFS+ image named "Nomo" with an empty stand-in Nomo.app, the Applications link
# and the background, and lays its window out in the .DS_Store (window, icon positions, background picture).
# Two plain files come out: <outdir>/DS_Store and <outdir>/background.tiff (the 1x and 2x pictures in one
# TIFF), and check-layout.py checks them.
#
# They are COMMITTED, in installer/macos/dmg-layout/: the release's sign job takes them from its own checkout
# and makes the dmg from a folder with hdiutil (tools/sign-macos.sh), so no Python, no package download and
# no image from another job is on the release path. After a design change (background.html, settings.py),
# regenerate them with `installer/macos/layout.sh installer/macos/dmg-layout` and commit both.
# With <committed-dir>, the dmg-layout CI check (.github/workflows/dmg-layout.yml): <outdir> is also compared
# with the committed files (check-layout.py says how), so they can never drift from their source, and
# check-layout-test.py proves that comparison refuses a changed file.
# Needs uv (the CI check installs it, pinned) and hdiutil.
set -euo pipefail
[ "$#" = 1 ] || [ "$#" = 2 ] || { echo "usage: $0 <outdir> [<committed-dir>]" >&2; exit 2; }
HERE="$(cd "$(dirname "$0")" && pwd)"
out="$1"
# Physical path: `mount` lists the mountpoint with symlinks resolved (/var -> /private/var).
WORK="$(cd "$(mktemp -d)" && pwd -P)"
mnt="$WORK/mnt"
# Each hdiutil call is bounded: killed after 300 s.
hdi() { perl -e 'alarm 300; exec @ARGV or exit 127' hdiutil "$@"; }
# The whole-disk devices of every image attached from $WORK (its image or a mount point under it), as in
# tools/sign-macos.sh; fails when hdiutil cannot say.
attached_in_work() {
  local info
  info="$(hdi info)" || return 1
  awk -v w="$WORK/" '
    /^=+$/ { if (hit && dev != "") print dev; hit = 0; dev = ""; next }
    /^image-path[ \t]*:/ { p = $0; sub(/^image-path[ \t]*:[ \t]*/, "", p); if (index(p, w) == 1) hit = 1; next }
    /^\/dev\/disk/ { split($0, f, "\t"); if (dev == "") dev = f[1]; if (index(f[3], w) == 1) hit = 1 }
    END { if (hit && dev != "") print dev }' <<<"$info"
}
# Whatever is still attached from $WORK is detached first; $WORK is deleted only once nothing refers to it.
cleanup() {
  local devs dev
  if devs="$(attached_in_work)"; then
    for dev in $devs; do hdi detach "$dev" -force >/dev/null 2>&1 || true; done
    if devs="$(attached_in_work)" && [ -z "$devs" ]; then rm -rf "$WORK"; return; fi
  fi
  echo "layout.sh: an image from $WORK may still be attached ($devs); $WORK is left in place" >&2
}
trap cleanup EXIT

# The system Python 3 (never a download), no uv config file, wheels only, each one by its hash.
uv venv -q --no-config --no-python-downloads --python 3 "$WORK/venv"
VIRTUAL_ENV="$WORK/venv" uv pip install -q --no-config --require-hashes --only-binary :all: --no-deps -r "$HERE/requirements.txt"
mkdir "$WORK/Nomo.app"
"$WORK/venv/bin/python" -I -m dmgbuild -s "$HERE/settings.py" -D app="$WORK/Nomo.app" -D background="$HERE/background.png" Nomo "$WORK/layout.dmg"

mkdir "$mnt"
hdi attach "$WORK/layout.dmg" -readonly -nobrowse -noautoopen -mountpoint "$mnt" >/dev/null
[ "$(diskutil info "$mnt" | sed -n 's/^ *Volume Name: *//p')" = Nomo ] || { echo "the volume is not named Nomo" >&2; exit 1; }
ls -lA "$mnt"
rm -rf "$out"
mkdir -p "$out"
cp -X "$mnt/.DS_Store" "$out/DS_Store"
cp -X "$mnt/.background.tiff" "$out/background.tiff"
hdi detach "$mnt" >/dev/null
"$WORK/venv/bin/python" -I "$HERE/check-layout.py" "$out" ${2:+"$2"}
# The comparison's own test: it must refuse a DS_Store that only decodes the same.
if [ -n "${2:-}" ]; then "$WORK/venv/bin/python" -I "$HERE/check-layout-test.py" "$2"; fi
(cd "$out" && shasum -a 256 DS_Store background.tiff)
