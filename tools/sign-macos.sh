#!/bin/bash
# sign-macos.sh — build, lipo, sign (Developer ID, hardened runtime) and notarise the macOS engine
# (docs/rust-engine-plan.md section 4.5). Writes plugin/bin/nomo-darwin and prints its SHA-256.
#
# The signing steps need the owner's Developer ID (not provided yet). Fill the placeholders below (as
# environment variables; CI reads them from secrets), then:
#
#   tools/sign-macos.sh                # build both architectures, sign, notarise
#   tools/sign-macos.sh --no-notarize  # sign only (a local check of the identity)
#   tools/sign-macos.sh --unsigned     # everything up to the signature: build, lipo, path check, install
#                                      # (the dry run; the file it writes must never be committed)
#
# WHAT THE OWNER MUST PROVIDE (once):
#   1. A "Developer ID Application" certificate (developer.apple.com > Certificates > +), exported from
#      Keychain Access with its private key as a .p12 with a password.
#   2. Its exact identity string and Team ID: `security find-identity -v -p codesigning` prints
#      `Developer ID Application: <Name> (<TEAMID>)`.
#   3. An App Store Connect API key for notarisation (App Store Connect > Users and Access >
#      Integrations > Team Keys, role "Developer"): the AuthKey_<KEYID>.p8 file, its Key ID and the
#      Issuer ID shown on that page. The .p8 downloads once; keep it.
#   In CI these become secrets on the nomo repository, usable only by release/* workflows, never on
#   pull requests from forks (the repository is public):
#   MACOS_CERT_P12_BASE64, MACOS_CERT_PASSWORD, NOMO_SIGN_IDENTITY, NOTARY_KEY_P8_BASE64,
#   NOTARY_KEY_ID, NOTARY_ISSUER_ID. The workflow decodes the two base64 secrets into files in
#   $RUNNER_TEMP and passes their paths as MACOS_CERT_P12_PATH and NOTARY_KEY_PATH.
#
# Rules: sign AFTER lipo, and never modify the file afterwards (no strip, no chmod beyond +x): any
# change breaks the signature. A bare executable cannot be stapled; Gatekeeper looks the ticket up
# online, and files that arrive by git clone carry no quarantine flag anyway.
set -euo pipefail

# ── Placeholders ────────────────────────────────────────────────────────────────────────────────────
SIGN_IDENTITY="${NOMO_SIGN_IDENTITY:-Developer ID Application: <NAME> (<TEAMID>)}"
NOTARY_KEY_PATH="${NOTARY_KEY_PATH:-<path/to/AuthKey_KEYID.p8>}"
NOTARY_KEY_ID="${NOTARY_KEY_ID:-<KEYID>}"
NOTARY_ISSUER_ID="${NOTARY_ISSUER_ID:-<ISSUER-UUID>}"
# CI only: a .p12 to import into a throwaway keychain. Leave unset locally (the login keychain is used).
CERT_P12_PATH="${MACOS_CERT_P12_PATH:-}"
CERT_PASSWORD="${MACOS_CERT_PASSWORD:-}"
BUNDLE_ID="gg.nomo.engine"
# ────────────────────────────────────────────────────────────────────────────────────────────────────

NOTARIZE=1
SIGN=1
case "${1:-}" in
  --no-notarize) NOTARIZE=0 ;;
  --unsigned) NOTARIZE=0; SIGN=0 ;;
esac

CARGO="$(command -v cargo || echo "$HOME/.cargo/bin/cargo")"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
ENGINE="$REPO/engine"
OUT="$REPO/plugin/bin/nomo-darwin"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"; [ -n "${KEYCHAIN:-}" ] && security delete-keychain "$KEYCHAIN" 2>/dev/null || true' EXIT

placeholder() { case "$1" in *'<'*'>'*) return 0 ;; *) return 1 ;; esac; }
[ "$SIGN" = 1 ] && placeholder "$SIGN_IDENTITY" && { echo "Set NOMO_SIGN_IDENTITY (see the header)." >&2; exit 2; }
if [ "$NOTARIZE" = 1 ]; then
  for v in "$NOTARY_KEY_PATH" "$NOTARY_KEY_ID" "$NOTARY_ISSUER_ID"; do
    placeholder "$v" && { echo "Set NOTARY_KEY_PATH, NOTARY_KEY_ID and NOTARY_ISSUER_ID (see the header)." >&2; exit 2; }
  done
  [ -r "$NOTARY_KEY_PATH" ] || { echo "Cannot read $NOTARY_KEY_PATH" >&2; exit 2; }
fi

# 0. CI: import the certificate into a throwaway keychain that codesign can use without a prompt.
if [ -n "$CERT_P12_PATH" ]; then
  KEYCHAIN="$WORK/sign.keychain-db"
  KEYCHAIN_PASS="$(uuidgen)"
  security create-keychain -p "$KEYCHAIN_PASS" "$KEYCHAIN"
  security set-keychain-settings -lut 3600 "$KEYCHAIN"
  security unlock-keychain -p "$KEYCHAIN_PASS" "$KEYCHAIN"
  security import "$CERT_P12_PATH" -k "$KEYCHAIN" -P "$CERT_PASSWORD" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple: -s -k "$KEYCHAIN_PASS" "$KEYCHAIN" >/dev/null
  # shellcheck disable=SC2046  # the existing list is whitespace-separated paths in quotes
  security list-keychains -d user -s "$KEYCHAIN" $(security list-keychains -d user | tr -d '"')
fi

# 1. Build both architectures (through build-release.sh: builder paths remapped, run from engine/ so its
#    .cargo/config.toml applies, engine/VERSION stamped) and join them.
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  PATH="${CARGO%/*}:$PATH" "$ENGINE/build-release.sh" --locked --target "$t"
done
# Wherever cargo put them (CARGO_TARGET_DIR is honoured, as in tools/dev-bin.sh).
TARGET="$(cd "$ENGINE" && "$CARGO" metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
lipo -create -output "$WORK/nomo-darwin" \
  "$TARGET/aarch64-apple-darwin/release/nomo" \
  "$TARGET/x86_64-apple-darwin/release/nomo"
[ "$(lipo -archs "$WORK/nomo-darwin")" = "x86_64 arm64" ] || { echo "universal file is missing an architecture" >&2; exit 1; }
"$REPO/tools/check-release-binary.sh" "$WORK/nomo-darwin"

if [ "$SIGN" = 1 ]; then
# 2. Sign: hardened runtime, secure timestamp, stable identifier. No entitlements are needed (no JIT,
#    no unsigned executable memory).
codesign --force --sign "$SIGN_IDENTITY" --identifier "$BUNDLE_ID" --options runtime --timestamp "$WORK/nomo-darwin"
codesign --verify --strict --verbose=2 "$WORK/nomo-darwin"
codesign -dv --verbose=4 "$WORK/nomo-darwin" 2>&1 | grep -E '^(Identifier|TeamIdentifier|Authority|Timestamp|CodeDirectory)'
codesign -dv "$WORK/nomo-darwin" 2>&1 | grep -q 'flags=0x10000(runtime)' || { echo "hardened runtime flag missing" >&2; exit 1; }

# 3-4. Notarise. The zip is only the upload container and is discarded.
if [ "$NOTARIZE" = 1 ]; then
  ditto -c -k --keepParent "$WORK/nomo-darwin" "$WORK/nomo-darwin.zip"
  xcrun notarytool submit "$WORK/nomo-darwin.zip" \
    --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" \
    --wait --output-format json | tee "$WORK/notary.json"
  id="$(sed -n 's/.*"id" *: *"\([^"]*\)".*/\1/p' "$WORK/notary.json" | head -n 1)"
  # The log lists every issue even on success; keep it next to the build output for the release record.
  xcrun notarytool log "$id" --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" "$WORK/notary-log.json"
  cat "$WORK/notary-log.json"
  grep -q '"status" *: *"Accepted"' "$WORK/notary.json" || { echo "notarisation was not Accepted" >&2; exit 1; }
  # 5. A bare Mach-O cannot be stapled: nothing to do. Gatekeeper's online check now passes.
  spctl --assess --type execute --verbose=2 "$WORK/nomo-darwin" || true  # informational: spctl judges apps, not bare tools
fi
fi

# 6. Install. cp keeps the bytes; never touch the file after this.
mkdir -p "${OUT%/*}"
cp "$WORK/nomo-darwin" "$OUT"
chmod +x "$OUT"
[ "$SIGN" = 1 ] && codesign --verify --strict "$OUT"
shasum -a 256 "$OUT"
