#!/bin/bash
# sign-macos.sh — the macOS engine in two separate halves (docs/rust-engine-plan.md section 4.5):
# BUILD (cargo, no secrets) and SIGN (lipo, Developer ID signature with hardened runtime, notarisation;
# never runs cargo or any other build tool). The release workflow runs them in different jobs, so no
# dependency build script or proc-macro ever runs next to the signing secrets (review F2, NOM-231).
#
#   tools/sign-macos.sh build <outdir>
#       Builds both architectures through engine/build-release.sh and writes <outdir>/nomo-darwin-arm64,
#       <outdir>/nomo-darwin-x86_64, and the Nomo app's <outdir>/nomo-desktop-arm64 and
#       <outdir>/nomo-desktop-x86_64 (NOM-341), each path-checked. Reads no secret. (CI: the build job.)
#   tools/sign-macos.sh sign <arm64-file> <x86_64-file> <out> [--no-notarize | --unsigned]
#       Joins two prebuilt files with lipo, path-checks the result, signs, notarises, writes <out> and
#       prints its SHA-256. Never invokes cargo. (CI: the `release` environment job.)
#   tools/sign-macos.sh assemble <dir> <out.zip>
#       Nomo.app from the four files `build` wrote to <dir>, unsigned, as a ditto zip (NOM-341): both
#       programs universal in Contents/MacOS (nomo beside nomo-desktop), Info.plist, the icon (engine/macos),
#       and the plugin as git has it at HEAD, without bin/, in Contents/Resources/plugin (for `nomo setup
#       --from`). Runs lipo, plutil, git archive and ditto; never cargo, never a secret. (CI: the build job.)
#   tools/sign-macos.sh app <unsigned.zip> <nomo|-> <layout-dir> <outdir> [--no-notarize | --unsigned]
#       Signs the app `assemble` made, inside out. 1: its inner nomo becomes <nomo>, the file `sign` signed,
#       kept byte for byte (so the app's nomo and the plugin's are one build and one build stamp); `-` keeps
#       the app's own. 2: the app, which signs nomo-desktop, its main program. Then it notarises and staples
#       the app, zips it (<outdir>/nomo-desktop-macos.zip, for npx and the updater), makes the dmg from a
#       folder with hdiutil, its window from <layout-dir> (DS_Store and background.tiff, committed in
#       installer/macos/dmg-layout, NOM-398), giving
#       <outdir>/nomo-desktop-macos.dmg, signs, notarises and staples that, and writes both SHA-256s to
#       <outdir>/nomo-desktop-macos.sha256. Never invokes cargo. (CI: the `release` environment job; the
#       build job runs it with --unsigned as the dry run.)
#       --unsigned  ad-hoc signatures (`codesign -s -`), no identity, no notarisation; every other step runs
#   tools/sign-macos.sh dmg <app> <layout-dir> <out.dmg>
#       Only the dmg step of `app`, for a folder <app> as is (no signature): a local look at the window, and the
#       layout checks' test (test/release-flow.test.ts).
#   tools/sign-macos.sh [--no-notarize | --unsigned]
#       Local: build, then sign, into plugin/bin/nomo-darwin.
#       --no-notarize  sign only (a local check of the identity)
#       --unsigned     everything up to the signature: build, lipo, path check, install (the dry run; the
#                      file it writes must never be committed)
#
# WHAT THE OWNER MUST PROVIDE (once; RELEASE.md "Engine binaries" says where each comes from):
#   NOMO_SIGN_IDENTITY   `Developer ID Application: <Name> (<TEAMID>)` (`security find-identity -v -p codesigning`)
#   NOTARY_KEY_PATH, NOTARY_KEY_ID, NOTARY_ISSUER_ID   an App Store Connect API key (role "Developer")
#   CI only: MACOS_CERT_P12_PATH + MACOS_CERT_PASSWORD, the certificate with its key as a .p12, imported into
#   a throwaway keychain (NOMO_KEYCHAIN, default in a temp dir) that exists only around the codesign call.
#   Locally leave MACOS_CERT_P12_PATH unset: the login keychain is used.
#
# Secrets never go on an argument list here: every `security` command that takes a password reads it from
# stdin (`security -i`), and the notary key is a file. `notarytool` takes the Key ID and Issuer ID as
# arguments; they name the key and are not secret.
#
# Rules: sign AFTER lipo, and never modify the file afterwards (no strip, no chmod beyond +x): any
# change breaks the signature. A bare executable cannot be stapled; Gatekeeper looks the ticket up
# online, and files that arrive by git clone carry no quarantine flag anyway. The app and the dmg can be
# stapled and are, so a downloaded (quarantined) copy passes Gatekeeper offline.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
BUNDLE_ID="gg.nomo.engine"
# The Nomo app, as engine/src/desktop/mod.rs `ids` names it (APP_NAME, MACOS_APP_BUNDLE, BUNDLE_ID). The
# name is also the dmg's volume (make_dmg), which the layout's background alias names.
APP_NAME="Nomo"
APP_ID="gg.nomo.desktop"
# Physical path, as `hdiutil info` and `mount` list it (/var -> /private/var). In $TMPDIR, which macOS's bare
# `mktemp -d` ignores, so a test can find (and detach) what a killed run left behind.
WORK="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/sign-macos.XXXXXX")" && pwd -P)"
KEYCHAIN="${NOMO_KEYCHAIN:-$WORK/sign.keychain-db}"
KEYCHAIN_MADE=0
drop_keychain() {
  if [ "$KEYCHAIN_MADE" = 1 ]; then security delete-keychain "$KEYCHAIN" 2>/dev/null || true; KEYCHAIN_MADE=0; fi
}
# Every hdiutil call is bounded (a hung `hdiutil create` once sat for minutes): killed after 300 s.
hdi() { perl -e 'alarm 300; exec @ARGV or exit 127' hdiutil "$@"; }
# The whole-disk devices of every image attached from $WORK: its image or a mount point under $WORK. A killed
# `create -srcfolder` leaves its own attachment (the image being written, mounted in /Volumes). Fails when
# hdiutil cannot say, so the caller treats $WORK as still in use.
attached_in_work() {
  local info
  command -v hdiutil >/dev/null || return 0
  info="$(hdi info)" || return 1
  awk -v w="$WORK/" '
    /^=+$/ { if (hit && dev != "") print dev; hit = 0; dev = ""; next }
    /^image-path[ \t]*:/ { p = $0; sub(/^image-path[ \t]*:[ \t]*/, "", p); if (index(p, w) == 1) hit = 1; next }
    /^\/dev\/disk/ { split($0, f, "\t"); if (dev == "") dev = f[1]; if (index(f[3], w) == 1) hit = 1 }
    END { if (hit && dev != "") print dev }' <<<"$info"
}
# Whatever a failed or killed step left attached is detached first. $WORK is deleted only once nothing attached
# refers to it: never through a mount, never under an image still being served.
cleanup() {
  local devs dev
  drop_keychain
  if devs="$(attached_in_work)"; then
    for dev in $devs; do hdi detach "$dev" -force >/dev/null 2>&1 || true; done
    if devs="$(attached_in_work)" && [ -z "$devs" ]; then rm -rf "$WORK"; return; fi
  fi
  echo "sign-macos.sh: an image from $WORK may still be attached ($devs); $WORK is left in place" >&2
}
trap cleanup EXIT

usage() {
  echo "usage: $0 build <outdir>" >&2
  echo "       $0 assemble <dir> <out.zip>" >&2
  echo "       $0 app <unsigned.zip> <nomo|-> <layout-dir> <outdir> [--no-notarize|--unsigned]" >&2
  echo "       $0 dmg <app> <layout-dir> <out.dmg>" >&2
  echo "       $0 sign <arm64-file> <x86_64-file> <out> [--no-notarize|--unsigned]" >&2
  echo "       $0 [--no-notarize|--unsigned]" >&2
  exit 2
}
SIGN=1
NOTARIZE=1
options() {
  case "${1:-}" in
    '') ;;
    --no-notarize) NOTARIZE=0 ;;
    --unsigned) SIGN=0; NOTARIZE=0 ;;
    *) usage ;;
  esac
}

# BUILD ────────────────────────────────────────────────────────────────────────────────────────────────
build() {
  local out="$1" cargo target
  cargo="$(command -v cargo || echo "$HOME/.cargo/bin/cargo")"
  # Through build-release.sh: builder paths remapped, run from engine/ so its .cargo/config.toml applies,
  # engine/VERSION stamped.
  for t in aarch64-apple-darwin x86_64-apple-darwin; do
    PATH="${cargo%/*}:$PATH" "$REPO/engine/build-release.sh" --locked --target "$t"
  done
  # Wherever cargo put them (CARGO_TARGET_DIR is honoured, as in tools/dev-bin.sh).
  target="$(cd "$REPO/engine" && "$cargo" metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
  mkdir -p "$out"
  cp "$target/aarch64-apple-darwin/release/nomo" "$out/nomo-darwin-arm64"
  cp "$target/x86_64-apple-darwin/release/nomo" "$out/nomo-darwin-x86_64"
  cp "$target/aarch64-apple-darwin/release/nomo-desktop" "$out/nomo-desktop-arm64"
  cp "$target/x86_64-apple-darwin/release/nomo-desktop" "$out/nomo-desktop-x86_64"
  "$REPO/tools/check-release-binary.sh" "$out/nomo-darwin-arm64" "$out/nomo-darwin-x86_64" \
    "$out/nomo-desktop-arm64" "$out/nomo-desktop-x86_64"
}

# ASSEMBLE (no secret, no cargo) ──────────────────────────────────────────────────────────────────────
version() { sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([0-9.]*\)".*/\1/p' "$REPO/plugin/.claude-plugin/plugin.json" | head -n 1; }
# The macOS a file was linked for (LC_BUILD_VERSION minos), which engine/.cargo/config.toml sets.
minos() { otool -l "$1" | awk '/LC_BUILD_VERSION/ { b = 1 } b && $1 == "minos" { print $2; exit }'; }
universal() {
  lipo -create -output "$3" "$1" "$2"
  [ "$(lipo -archs "$3")" = "x86_64 arm64" ] || { echo "$3 is missing an architecture" >&2; exit 1; }
}

assemble() {
  local dir="$1" zip="$2" app="$WORK/$APP_NAME.app" ver floor f
  ver="$(version)"
  [ -n "$ver" ] || { echo "no version in plugin/.claude-plugin/plugin.json" >&2; exit 1; }
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
  universal "$dir/nomo-desktop-arm64" "$dir/nomo-desktop-x86_64" "$app/Contents/MacOS/nomo-desktop"
  universal "$dir/nomo-darwin-arm64" "$dir/nomo-darwin-x86_64" "$app/Contents/MacOS/nomo"
  # The app asks for the macOS its programs were linked for, so the two never disagree.
  floor="$(minos "$dir/nomo-desktop-arm64")"
  for f in "$dir/nomo-desktop-x86_64" "$dir/nomo-darwin-arm64" "$dir/nomo-darwin-x86_64"; do
    [ "$(minos "$f")" = "$floor" ] || { echo "$f is linked for macOS $(minos "$f"), nomo-desktop for $floor" >&2; exit 1; }
  done
  # The icon, compiled from engine/macos/AppIcon.icon by actool and committed (Assets.car: macOS 26's glass;
  # AppIcon.icns: older systems). The plugin as git has it, without bin/: the programs live in Contents/MacOS,
  # and Resources holds no Mach-O file.
  cp "$REPO/engine/macos/AppIcon.icns" "$REPO/engine/macos/Assets.car" "$app/Contents/Resources/"
  git -C "$REPO" archive --format=tar HEAD -- plugin ':(exclude)plugin/bin' | tar -x -C "$app/Contents/Resources"
  # LSUIElement: menu bar only, no Dock icon. The version is the plugin's (one version line, NOM-341).
  cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>$APP_NAME</string>
	<key>CFBundleExecutable</key>
	<string>nomo-desktop</string>
	<key>CFBundleIconFile</key>
	<string>AppIcon</string>
	<key>CFBundleIconName</key>
	<string>AppIcon</string>
	<key>CFBundleIdentifier</key>
	<string>$APP_ID</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>$APP_NAME</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$ver</string>
	<key>CFBundleVersion</key>
	<string>$ver</string>
	<key>LSMinimumSystemVersion</key>
	<string>$floor</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
</dict>
</plist>
PLIST
  check_app "$app"
  mkdir -p "$(dirname "$zip")"
  rm -f "$zip"
  ditto -c -k --keepParent "$app" "$zip"
  shasum -a 256 "$zip"
}

# What every app this script writes is, signed or not.
check_app() {
  local c="$1/Contents" plist="$1/Contents/Info.plist" f
  plutil -lint "$plist"
  key() { /usr/libexec/PlistBuddy -c "Print :$1" "$plist"; }
  [ "$(key CFBundleIdentifier)" = "$APP_ID" ] || { echo "$plist: CFBundleIdentifier is not $APP_ID" >&2; exit 1; }
  [ "$(key CFBundleExecutable)" = nomo-desktop ] || { echo "$plist: CFBundleExecutable is not nomo-desktop" >&2; exit 1; }
  [ "$(key LSUIElement)" = true ] || { echo "$plist: LSUIElement is not true (the app would get a Dock icon)" >&2; exit 1; }
  [ "$(key CFBundleShortVersionString)" = "$(version)" ] || { echo "$plist: the version is not plugin.json's" >&2; exit 1; }
  [ "$(key LSMinimumSystemVersion)" = "$(minos "$c/MacOS/nomo-desktop")" ] || { echo "$plist: LSMinimumSystemVersion is not the programs' macOS" >&2; exit 1; }
  [ "$(ls "$c/MacOS" | tr '\n' ' ')" = "nomo nomo-desktop " ] || { echo "$c/MacOS holds $(ls "$c/MacOS" | tr '\n' ' '), not exactly nomo and nomo-desktop" >&2; exit 1; }
  for f in nomo nomo-desktop; do
    [ "$(lipo -archs "$c/MacOS/$f")" = "x86_64 arm64" ] || { echo "$c/MacOS/$f is not universal" >&2; exit 1; }
  done
  "$REPO/tools/check-release-binary.sh" "$c/MacOS/nomo" "$c/MacOS/nomo-desktop"
  # Every hook starts nomo: it links no framework (NOM-244, NOM-338), in the app as in the plugin.
  if otool -L "$c/MacOS/nomo" | tail -n +2 | grep '\.framework/'; then echo "$c/MacOS/nomo links a framework" >&2; exit 1; fi
  for f in AppIcon.icns Assets.car plugin/.claude-plugin/plugin.json plugin/hooks/hooks.json \
    plugin/hooks/interrupt-hooks.json; do
    [ -s "$c/Resources/$f" ] || { echo "$c/Resources/$f is missing" >&2; exit 1; }
  done
  [ ! -e "$c/Resources/plugin/bin" ] || { echo "$c/Resources/plugin/bin exists: the programs belong in Contents/MacOS" >&2; exit 1; }
  # Code lives in Contents/MacOS only (TN2206): no Mach-O file anywhere in Resources.
  while IFS= read -r -d '' f; do
    case "$(file -b "$f")" in *Mach-O*) echo "$f is a Mach-O file in Resources: code belongs in Contents/MacOS" >&2; exit 1 ;; esac
  done < <(find "$c/Resources" -type f -print0)
  echo "check_app: $APP_ID $(version), menu bar only, macOS $(key LSMinimumSystemVersion) or later, both programs universal"
}

# SIGN (nothing below runs cargo) ─────────────────────────────────────────────────────────────────────
# One `security` command per call, fed on stdin so no password is ever an argument; the exit status is
# the command's.
sec() { printf '%s\n' "$1" | security -i; }
# One word for `security -i`: double-quoted, with \ and " escaped.
q() { printf '"%s"' "$(printf '%s' "$1" | sed 's/[\\"]/\\&/g')"; }
placeholder() { case "$1" in '' | *'<'*'>'*) return 0 ;; *) return 1 ;; esac; }

# CI: import the certificate into a throwaway keychain that codesign can use without a prompt.
make_keychain() {
  local pass p12="$MACOS_CERT_P12_PATH" pw="${MACOS_CERT_PASSWORD:-}"
  [ -r "$p12" ] || { echo "Cannot read MACOS_CERT_P12_PATH" >&2; exit 2; }
  case "$pw" in *$'\n'*) echo "MACOS_CERT_PASSWORD contains a newline" >&2; exit 2 ;; esac
  pass="$(uuidgen)"
  KEYCHAIN_MADE=1
  sec "create-keychain -p $(q "$pass") $(q "$KEYCHAIN")"
  sec "set-keychain-settings -lut 900 $(q "$KEYCHAIN")"
  sec "unlock-keychain -p $(q "$pass") $(q "$KEYCHAIN")"
  # -x: the private key cannot be exported from the keychain again.
  sec "import $(q "$p12") -k $(q "$KEYCHAIN") -f pkcs12 -x -P $(q "$pw") -T /usr/bin/codesign"
  sec "set-key-partition-list -S apple-tool:,apple: -s -k $(q "$pass") $(q "$KEYCHAIN")" >/dev/null
  # shellcheck disable=SC2046  # the existing list is whitespace-separated paths in quotes
  security list-keychains -d user -s "$KEYCHAIN" $(security list-keychains -d user | tr -d '"')
}

# The identity and notary key the mode needs, or exit 2.
need_keys() {
  if [ "$SIGN" = 1 ] && placeholder "${NOMO_SIGN_IDENTITY:-}"; then echo "Set NOMO_SIGN_IDENTITY (see the header)." >&2; exit 2; fi
  if [ "$NOTARIZE" = 1 ]; then
    for v in "${NOTARY_KEY_PATH:-}" "${NOTARY_KEY_ID:-}" "${NOTARY_ISSUER_ID:-}"; do
      placeholder "$v" && { echo "Set NOTARY_KEY_PATH, NOTARY_KEY_ID and NOTARY_ISSUER_ID (see the header)." >&2; exit 2; }
    done
    [ -r "$NOTARY_KEY_PATH" ] || { echo "Cannot read NOTARY_KEY_PATH" >&2; exit 2; }
  fi
}

# Submit <file> (a zip or a dmg) and wait; fails unless Apple accepts it.
notarize() {
  local file="$1" json="$WORK/notary-${1##*/}.json" log="$WORK/notary-log-${1##*/}.json" id
  xcrun notarytool submit "$file" --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" \
    --wait --output-format json | tee "$json"
  id="$(sed -n 's/.*"id" *: *"\([^"]*\)".*/\1/p' "$json" | head -n 1)"
  # The log lists every issue even on success; print it for the release record.
  xcrun notarytool log "$id" --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" "$log"
  cat "$log"
  grep -q '"status" *: *"Accepted"' "$json" || { echo "notarisation of ${file##*/} was not Accepted" >&2; exit 1; }
}

sign() {
  local arm="$1" x86="$2" out="$3" f="$WORK/nomo-darwin" info
  local identity="${NOMO_SIGN_IDENTITY:-}"
  need_keys

  # 1. Join the two architectures.
  lipo -create -output "$f" "$arm" "$x86"
  [ "$(lipo -archs "$f")" = "x86_64 arm64" ] || { echo "universal file is missing an architecture" >&2; exit 1; }
  "$REPO/tools/check-release-binary.sh" "$f"

  if [ "$SIGN" = 1 ]; then
    # 2. Sign: hardened runtime, secure timestamp, stable identifier. No entitlements are needed (no JIT,
    #    no unsigned executable memory). The CI keychain exists only around this one call.
    if [ -n "${MACOS_CERT_P12_PATH:-}" ]; then make_keychain; fi
    codesign --force --sign "$identity" --identifier "$BUNDLE_ID" --options runtime --timestamp "$f"
    drop_keychain
    codesign --verify --strict --verbose=2 "$f"
    # Captured first: `codesign | grep -q` fails under pipefail when grep exits early (SIGPIPE).
    info="$(codesign -dv --verbose=4 "$f" 2>&1)"
    printf '%s\n' "$info" | grep -E '^(Identifier|TeamIdentifier|Authority|Timestamp|CodeDirectory)'
    case "$info" in *'flags=0x10000(runtime)'*) ;; *) echo "hardened runtime flag missing" >&2; exit 1 ;; esac
  fi

  # 3-4. Notarise. The zip is only the upload container and is discarded.
  if [ "$NOTARIZE" = 1 ]; then
    ditto -c -k --keepParent "$f" "$WORK/nomo-darwin.zip"
    notarize "$WORK/nomo-darwin.zip"
    # 5. A bare Mach-O cannot be stapled: nothing to do. Gatekeeper's online check now passes.
    spctl --assess --type execute --verbose=2 "$f" || true  # informational: spctl judges apps, not bare tools
  fi

  # 6. Install. cp keeps the bytes; never touch the file after this.
  mkdir -p "$(dirname "$out")"
  cp "$f" "$out"
  chmod +x "$out"
  if [ "$SIGN" = 1 ]; then codesign --verify --strict "$out"; fi
  shasum -a 256 "$out"
}

# One codesign call with the identity (the CI keychain exists only around it), or ad-hoc for --unsigned.
codesign_one() {
  if [ "$SIGN" = 0 ]; then codesign --force --sign - --timestamp=none "$@"; return; fi
  if [ -n "${MACOS_CERT_P12_PATH:-}" ]; then make_keychain; fi
  codesign --force --sign "$NOMO_SIGN_IDENTITY" --timestamp "$@"
  drop_keychain
}

# One retry: hdiutil fails now and then on hosted runners ("Resource busy"), a flake, not our input. Each try is
# bounded (hdi); a timed-out create leaves an attachment, which the retry's -ov and cleanup take care of.
hdiutil_twice() {
  hdi "$@" || { echo "hdiutil $1 failed (exit $?); retrying once in 15 s" >&2; sleep 15; hdi "$@"; }
}

# The dmg window (NOM-398), committed in installer/macos/dmg-layout (installer/macos/layout.sh made it; the
# dmg-layout CI check keeps it equal to its source): exactly two plain files, DS_Store (the window, icon
# positions and background) and background.tiff, and nothing else. Checked here and copied into $WORK/layout
# without extended attributes or resource forks. No disk image is ever attached here but the one make_dmg
# makes from a folder (review of NOM-398, F2).
take_layout() {
  local dir="$1" f max
  if [ ! -d "$dir" ] || [ -L "$dir" ]; then echo "$dir is not a folder" >&2; exit 1; fi
  [ "$(LC_ALL=C ls -A "$dir" | tr '\n' ' ')" = "DS_Store background.tiff " ] ||
    { echo "$dir holds $(LC_ALL=C ls -A "$dir" | tr '\n' ' '), want exactly DS_Store and background.tiff" >&2; exit 1; }
  # Caps well above today's sizes (16 KB, 520 KB).
  for f in DS_Store:65536 background.tiff:4194304; do
    max="${f#*:}" f="${f%%:*}"
    if [ ! -f "$dir/$f" ] || [ -L "$dir/$f" ]; then echo "$dir/$f is not a plain file" >&2; exit 1; fi
    [ "$(($(wc -c <"$dir/$f")))" -le "$max" ] || { echo "$dir/$f is over $max bytes" >&2; exit 1; }
  done
  mkdir "$WORK/layout"
  cp -X "$dir/DS_Store" "$dir/background.tiff" "$WORK/layout/"
}

# <dmg> from a folder this script fills itself: the layout's two files (attributes stripped), an Applications
# link it makes, and <app> byte for byte. hdiutil makes the volume ("Nomo", the name the layout's background
# alias names). Then the image, this script's own, is checked read-only: those four entries and nothing else.
make_dmg() {
  local app="$1" dmg="$2" stage="$WORK/dmg" mnt="$WORK/mnt"
  mkdir "$stage"
  cp -X "$WORK/layout/DS_Store" "$stage/.DS_Store"
  cp -X "$WORK/layout/background.tiff" "$stage/.background.tiff"
  chmod 644 "$stage/.DS_Store" "$stage/.background.tiff"
  xattr -c "$stage/.DS_Store" "$stage/.background.tiff"
  ln -s /Applications "$stage/Applications"
  ditto "$app" "$stage/$APP_NAME.app"
  hdiutil_twice create -volname "$APP_NAME" -fs HFS+ -format ULFO -srcfolder "$stage" -ov -quiet "$dmg"
  mkdir "$mnt"
  hdiutil_twice attach "$dmg" -readonly -nobrowse -noautoopen -mountpoint "$mnt" >/dev/null
  if [ "$(LC_ALL=C ls -A "$mnt" | tr '\n' ' ')" != ".DS_Store .background.tiff Applications $APP_NAME.app " ] ||
    [ "$(readlink "$mnt/Applications")" != /Applications ] ||
    ! cmp -s "$mnt/.DS_Store" "$stage/.DS_Store" || ! cmp -s "$mnt/.background.tiff" "$stage/.background.tiff" ||
    ! diff -r "$app" "$mnt/$APP_NAME.app"; then
    echo "the dmg holds $(LC_ALL=C ls -A "$mnt" | tr '\n' ' '), not exactly the layout, the Applications link and the app byte for byte" >&2
    exit 1
  fi
  hdiutil_twice detach "$mnt" >/dev/null
  rmdir "$mnt"
}

app() {
  local zip="$1" nomo="$2" layout="$3" out="$4" app="$WORK/app/$APP_NAME.app" dmg="$WORK/nomo-desktop-macos.dmg" info team
  need_keys
  take_layout "$layout"
  mkdir -p "$WORK/app"
  ditto -x -k "$zip" "$WORK/app"
  # Exactly the app, and no symlink anywhere in it: nothing the copies below could be steered through.
  [ "$(ls -A "$WORK/app")" = "$APP_NAME.app" ] || { echo "$zip holds more than $APP_NAME.app" >&2; exit 1; }
  if [ -n "$(find "$WORK/app" -type l)" ]; then echo "$zip holds a symlink: $(find "$WORK/app" -type l | head -n 3)" >&2; exit 1; fi
  check_app "$app"

  # 1. The inner nomo. With an identity it is the file `sign` made, already signed (Developer ID, hardened
  #    runtime, gg.nomo.engine) and NEVER re-signed: the app must carry the plugin's nomo byte for byte.
  #    Ad-hoc (--unsigned), the app's own unsigned file gets the same signature shape without an identity.
  if [ "$nomo" != - ]; then rm -f "$app/Contents/MacOS/nomo" && cp "$nomo" "$app/Contents/MacOS/nomo"; fi
  if [ "$SIGN" = 1 ]; then
    codesign --verify --strict "$app/Contents/MacOS/nomo"
  else
    codesign_one --identifier "$BUNDLE_ID" --options runtime "$app/Contents/MacOS/nomo"
  fi

  # 2. The app: this signs nomo-desktop (the main program, Info.plist bound in) and seals the rest; nested
  #    code is not re-signed (no --deep). Hardened runtime, no entitlements (no JIT, no unsigned memory).
  codesign_one --options runtime "$app"
  codesign --verify --deep --strict --verbose=2 "$app"
  info="$(codesign -dv --verbose=4 "$app" 2>&1)"
  printf '%s\n' "$info" | grep -E '^(Identifier|TeamIdentifier|Authority|Timestamp|CodeDirectory)'
  printf '%s\n' "$info" | grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*runtime' || { echo "hardened runtime flag missing on the app" >&2; exit 1; }
  case "$info" in *"Identifier=$APP_ID"*) ;; *) echo "the app is not signed as $APP_ID" >&2; exit 1 ;; esac
  # One team for the app and the nomo inside it.
  team="$(printf '%s\n' "$info" | sed -n 's/^TeamIdentifier=//p')"
  [ "$(codesign -dv --verbose=4 "$app/Contents/MacOS/nomo" 2>&1 | sed -n 's/^TeamIdentifier=//p')" = "$team" ] ||
    { echo "the inner nomo is signed by another team than the app ($team)" >&2; exit 1; }

  # 3. Notarise the app (a zip is the upload container) and staple its ticket.
  if [ "$NOTARIZE" = 1 ]; then
    ditto -c -k --keepParent "$app" "$WORK/notarize-app.zip"
    notarize "$WORK/notarize-app.zip"
    xcrun stapler staple "$app"
    xcrun stapler validate "$app"
    spctl --assess --type execute --verbose=2 "$app" || true  # informational: the runner's Gatekeeper may be off
  fi

  # 4. The zip (npx and the updater): the signed, stapled app as is.
  mkdir -p "$out"
  rm -f "$out/nomo-desktop-macos.zip" "$out/nomo-desktop-macos.dmg"
  ditto -c -k --keepParent "$app" "$out/nomo-desktop-macos.zip"

  # 5. The dmg: the app with the committed window (make_dmg). Signed (no hardened runtime:
  #    not code), notarised and stapled, so a browser download opens offline with only the usual question.
  make_dmg "$app" "$dmg"
  codesign_one "$dmg"
  codesign --verify --strict --verbose=2 "$dmg"
  if [ "$NOTARIZE" = 1 ]; then
    notarize "$dmg"
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
    spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg" || true  # informational
  fi
  cp "$dmg" "$out/nomo-desktop-macos.dmg"
  (cd "$out" && shasum -a 256 nomo-desktop-macos.zip nomo-desktop-macos.dmg >nomo-desktop-macos.sha256 && cat nomo-desktop-macos.sha256)
  ls -l "$out/nomo-desktop-macos.zip" "$out/nomo-desktop-macos.dmg"
}

case "${1:-}" in
  build)
    [ "$#" = 2 ] || usage
    build "$2" ;;
  assemble)
    [ "$#" = 3 ] || usage
    assemble "$2" "$3" ;;
  dmg)
    [ "$#" = 4 ] || usage
    take_layout "$3"
    # Made inside $WORK, so cleanup finds anything it leaves attached.
    make_dmg "$2" "$WORK/out.dmg"
    cp "$WORK/out.dmg" "$4" ;;
  app)
    [ "$#" = 5 ] || [ "$#" = 6 ] || usage
    options "${6:-}"
    app "$2" "$3" "$4" "$5" ;;
  sign)
    [ "$#" = 4 ] || [ "$#" = 5 ] || usage
    options "${5:-}"
    sign "$2" "$3" "$4" ;;
  *)
    [ "$#" -le 1 ] || usage
    options "${1:-}"
    build "$WORK/thin"
    sign "$WORK/thin/nomo-darwin-arm64" "$WORK/thin/nomo-darwin-x86_64" "$REPO/plugin/bin/nomo-darwin" ;;
esac
