#!/bin/bash
# layout.sh <out.dmg>: the dmg window's layout (NOM-398), built in release-build.yml's macos job, which has no
# secret. dmgbuild (pinned by hash in requirements.txt) writes an HFS+ image named "Nomo" holding an EMPTY
# stand-in folder Nomo.app, the Applications link, the background picture and the .DS_Store (window, icon
# positions, background). tools/sign-macos.sh app, in the sign job, only fills the signed app in with
# hdiutil and ditto: no Python, no package manager next to the signing secrets (review F2, NOM-231).
# Then check-layout.py reads the .DS_Store back from the image, attached read-only and out of Finder's sight.
# Needs uv (release-build.yml installs it, pinned) and macOS's hdiutil.
set -euo pipefail
[ "$#" = 1 ] || { echo "usage: $0 <out.dmg>" >&2; exit 2; }
HERE="$(cd "$(dirname "$0")" && pwd)"
out="$1"
WORK="$(mktemp -d)"
mnt="$WORK/mnt"
trap 'hdiutil detach "$mnt" -quiet 2>/dev/null || true; rm -rf "$WORK"' EXIT

# The system Python 3 (never a download), no uv config file, wheels only, each one by its hash.
uv venv -q --no-config --no-python-downloads --python 3 "$WORK/venv"
VIRTUAL_ENV="$WORK/venv" uv pip install -q --no-config --require-hashes --only-binary :all: --no-deps -r "$HERE/requirements.txt"
mkdir "$WORK/Nomo.app"
mkdir -p "$(dirname "$out")"
rm -f "$out"
"$WORK/venv/bin/python" -I -m dmgbuild -s "$HERE/settings.py" -D app="$WORK/Nomo.app" -D background="$HERE/background.png" Nomo "$out"

mkdir "$mnt"
hdiutil attach "$out" -readonly -nobrowse -noautoopen -mountpoint "$mnt" >/dev/null
"$WORK/venv/bin/python" -I "$HERE/check-layout.py" "$mnt"
[ "$(diskutil info "$mnt" | sed -n 's/^ *Volume Name: *//p')" = Nomo ] || { echo "the volume is not named Nomo" >&2; exit 1; }
ls -lA "$mnt"
hdiutil detach "$mnt" >/dev/null
shasum -a 256 "$out"
