#!/bin/bash
# render-background.sh: draws the dmg window's background (NOM-398) from background.html into background.png
# (600 x 400) and background@2x.png (1200 x 800), beside this script. A developer's tool, run by hand after a
# change to background.html; CI never runs it. The PNGs are committed, and test/release-flow.test.ts checks
# their sizes. The faint icon is the app's own, taken from engine/macos/AppIcon.icns with iconutil.
#
# Needs Chrome's headless shell: CHROME=<path>, or the copy Playwright caches
# (~/Library/Caches/ms-playwright/chromium_headless_shell-*). Each run is bounded to 40 s.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
if [ -z "${CHROME:-}" ]; then
  CHROME="$(ls -d "$HOME"/Library/Caches/ms-playwright/chromium_headless_shell-*/chrome-headless-shell-mac-*/chrome-headless-shell 2>/dev/null | tail -n 1)"
fi
[ -x "${CHROME:-}" ] || { echo "no chrome-headless-shell: set CHROME=<path>" >&2; exit 2; }
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
iconutil -c iconset -o "$WORK/AppIcon.iconset" "$REPO/engine/macos/AppIcon.icns"
cp "$WORK/AppIcon.iconset/icon_128x128@2x.png" "$WORK/icon.png"
cp "$HERE/background.html" "$WORK/background.html"
render() { # <out.png> <scale>
  perl -e 'alarm 40; exec @ARGV' "$CHROME" --headless --disable-gpu --hide-scrollbars --no-first-run \
    --user-data-dir="$WORK/profile" --allow-file-access-from-files --default-background-color=00000000 \
    --virtual-time-budget=3000 --force-device-scale-factor="$2" --window-size=600,400 \
    --screenshot="$1" "file://$WORK/background.html" >/dev/null 2>&1
}
render "$HERE/background.png" 1
render "$HERE/background@2x.png" 2
sips -g pixelWidth -g pixelHeight "$HERE/background.png" "$HERE/background@2x.png" | grep -v '^/'
