#!/bin/bash
# layout.sh <outdir>: the dmg window's layout (NOM-398), made by release-build.yml's dmg-layout job, which has
# no secret and builds nothing else (no engine, no app). dmgbuild (pinned by hash in requirements.txt) writes
# an HFS+ image named "Nomo" with an empty stand-in Nomo.app, the Applications link and the background, and
# lays its window out in the .DS_Store (window, icon positions, background picture). Only two plain files
# leave this job: <outdir>/DS_Store and <outdir>/background.tiff (the 1x and 2x pictures in one TIFF).
# tools/sign-macos.sh checks them and makes the real dmg from a folder with hdiutil, in the sign job: no
# Python and no image from a build job ever meet the signing secrets (review F2, NOM-231).
# check-layout.py then reads the two files back. Needs uv (release-build.yml installs it, pinned) and hdiutil.
set -euo pipefail
[ "$#" = 1 ] || { echo "usage: $0 <outdir>" >&2; exit 2; }
HERE="$(cd "$(dirname "$0")" && pwd)"
out="$1"
# Physical path: `mount` lists the mountpoint with symlinks resolved (/var -> /private/var).
WORK="$(cd "$(mktemp -d)" && pwd -P)"
mnt="$WORK/mnt"
# Never delete through an image that is still attached.
cleanup() {
  if mount | grep -qF " on $mnt ("; then
    hdiutil detach "$mnt" -force -quiet 2>/dev/null || true
    if mount | grep -qF " on $mnt ("; then echo "layout.sh: $mnt is still attached; $WORK is left in place" >&2; return; fi
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

# The system Python 3 (never a download), no uv config file, wheels only, each one by its hash.
uv venv -q --no-config --no-python-downloads --python 3 "$WORK/venv"
VIRTUAL_ENV="$WORK/venv" uv pip install -q --no-config --require-hashes --only-binary :all: --no-deps -r "$HERE/requirements.txt"
mkdir "$WORK/Nomo.app"
"$WORK/venv/bin/python" -I -m dmgbuild -s "$HERE/settings.py" -D app="$WORK/Nomo.app" -D background="$HERE/background.png" Nomo "$WORK/layout.dmg"

mkdir "$mnt"
hdiutil attach "$WORK/layout.dmg" -readonly -nobrowse -noautoopen -mountpoint "$mnt" >/dev/null
[ "$(diskutil info "$mnt" | sed -n 's/^ *Volume Name: *//p')" = Nomo ] || { echo "the volume is not named Nomo" >&2; exit 1; }
ls -lA "$mnt"
rm -rf "$out"
mkdir -p "$out"
cp -X "$mnt/.DS_Store" "$out/DS_Store"
cp -X "$mnt/.background.tiff" "$out/background.tiff"
hdiutil detach "$mnt" >/dev/null
"$WORK/venv/bin/python" -I "$HERE/check-layout.py" "$out"
(cd "$out" && shasum -a 256 DS_Store background.tiff)
