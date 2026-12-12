#!/bin/sh
# check-shipped-binaries.sh [<repo>] — refuse a tree that would ship without its engine (NOM-249). Every user
# auto-updates from main (RELEASE.md), and a hook that finds no runnable binary exits 0 in silence: a main
# without the binaries is Nomo dead for every agent with no error anywhere. CI runs this on every push to main
# and every pull request into main, on Linux x86_64, Linux aarch64 and macOS.
#
# It passes only when:
#   - nomo-darwin, nomo-linux-x86_64, nomo-linux-aarch64, nomo-windows-x86_64.exe (NOM-320) and Nomo Desktop for
#     Windows, nomo-desktop-windows-x86_64.exe (NOM-331), are committed under plugin/bin/, mode 100755, and
#     nothing else is (NOM-266: plugin/bin is exactly those five, SHA256SUMS, BUILD_STAMP, Claude Code's hook
#     launcher pair, and nomo-desktop-macos.sha256 when the release made the Mac app);
#   - plugin/bin/nomo-desktop-macos.sha256 (NOM-341), when committed, lists exactly the signed Mac app's two
#     downloads, nomo-desktop-macos.dmg and nomo-desktop-macos.zip, each with a SHA-256. The files themselves are
#     too big for git: the release workflow attests them and the owner attaches them to the GitHub release, so
#     only the sums' shape can be checked here. It is optional: the Mac app never holds back the engines (an
#     Apple rejection leaves a release without it, and the release workflow warns), so its absence is a notice;
#   - the launcher pair (NOM-333) is committed, mode 100755: plugin/bin/nomo-hook is byte for byte
#     engine/nomo-hook.sh and plugin/bin/nomo-hook.exe byte for byte nomo-windows-x86_64.exe (hooks.json runs
#     bin/nomo-hook, which Windows completes with .exe), so neither is listed in SHA256SUMS;
#   - plugin/bin/SHA256SUMS is committed, lists exactly those five, and every sum matches, and nothing under
#     plugin/bin changed after the commit that last touched SHA256SUMS (NOM-341);
#   - engine/, rust-toolchain.toml and plugin/ (bin/ aside) are unchanged since the commit that
#     last touched SHA256SUMS (NOM-266): this catches a stale build (binaries made from a source that changed
#     after them). It does not prove who built a binary: the binary prints its own stamp, so a hand-made one
#     could lie. The macOS file's signature (team check below) proves its origin. release.yml attests every
#     binary it commits (NOM-280, done), but only the two Windows exes and the Mac app's zip are verified:
#     tools/sign-update.sh runs `gh attestation verify` on them before signing. Nothing verifies the darwin or
#     Linux engines' attestations, and this script runs no `gh attestation verify` (no gh auth in this CI
#     step). Needs the history (CI checks out with fetch-depth: 0). That commit must
#     look like the release workflow's: it changes files under plugin/bin/ only, and a binary as well as the
#     sums, so a later commit that only rewrites SHA256SUMS, or slips source in beside the binaries, cannot
#     pose as "the binary commit";
#   - this machine's binary prints the version in plugin/.claude-plugin/plugin.json, is no developer's
#     build (`--dev-build` exits 1), lists `setup` in `--entries` (NOM-340: `bunx nomo-ai` and the old
#     installer paths run `<engine> setup`, and an engine without it exits 0 in silence), and its `--build-stamp` (the source hash engine/build.rs baked in) equals
#     the stamp tools/source-stamp.pl computes from the checked-out engine/ (NOM-266, needs perl), and both
#     Windows files carry that same stamp in their bytes (NOM-369: they cannot run here), and plugin/bin/BUILD_STAMP
#     (NOM-368: the stamp tools/sign-update.sh signs into the self-update file) says that same stamp;
#   - on macOS (NOM-266), it passes `codesign --verify --strict`, is signed by the expected team and has the
#     hardened runtime (both read from `codesign -dv --verbose=4`): a laptop build, ad-hoc or signed by anyone
#     else, fails. The team is H79Y35YW74 (`Developer ID Application: Pok Man Li (H79Y35YW74)`, RELEASE.md);
#     a Team ID is printed in every signature, so it is no secret. CI passes the repository variable
#     NOMO_TEAM_ID, which overrides it when set (a new certificate under another team).
# NOMO_CHECK_OS (default `uname -s`) and NOMO_CODESIGN (default codesign) stand in for the platform in
# test/release-flow.test.ts. SHA256SUMS sits beside the files it lists, so it catches a corrupted file, not
# a tampered tree; the codesign check and the release workflow are what tie the macOS file to the release.
# Prints every problem it finds, then exits 1; one OK line per check otherwise.
set -eu
cd "${1:-.}"
status=0
fail() { echo "check-shipped-binaries: $*" >&2; status=1; }
names="nomo-darwin nomo-desktop-windows-x86_64.exe nomo-linux-aarch64 nomo-linux-x86_64 nomo-windows-x86_64.exe"
os=${NOMO_CHECK_OS:-$(uname -s)}

for n in $names nomo-hook nomo-hook.exe SHA256SUMS BUILD_STAMP; do
  mode=$(git ls-files -s -- "plugin/bin/$n" | cut -d' ' -f1)
  if [ -z "$mode" ]; then fail "plugin/bin/$n is not committed (run the release workflow on release/<version> first)"
  elif [ "$n" != SHA256SUMS ] && [ "$n" != BUILD_STAMP ] && [ "$mode" != 100755 ]; then fail "plugin/bin/$n is committed as mode $mode, not 100755"
  fi
done
app=
[ -z "$(git ls-files -- plugin/bin/nomo-desktop-macos.sha256)" ] || app="plugin/bin/nomo-desktop-macos.sha256 "
files=$(git ls-files plugin/bin | LC_ALL=C sort | tr '\n' ' ')
want="plugin/bin/BUILD_STAMP plugin/bin/SHA256SUMS plugin/bin/nomo-darwin ${app}plugin/bin/nomo-desktop-windows-x86_64.exe plugin/bin/nomo-hook plugin/bin/nomo-hook.exe plugin/bin/nomo-linux-aarch64 plugin/bin/nomo-linux-x86_64 plugin/bin/nomo-windows-x86_64.exe "
[ "$files" = "$want" ] || fail "plugin/bin holds '$files', not exactly '$want'"
[ "$status" = 0 ] || exit 1
echo "check-shipped-binaries: the five binaries, the hook launcher pair, SHA256SUMS and BUILD_STAMP are committed, the programs 100755, nothing else"
[ -n "$app" ] || echo "check-shipped-binaries: NOTICE: no plugin/bin/nomo-desktop-macos.sha256, so this release has no Mac app (NOM-341: see the release run's warning)"

if [ "$(git rev-parse --is-shallow-repository)" != false ]; then
  fail "the checkout is shallow, so the binary commit cannot be found (check out with fetch-depth: 0)"
  exit 1
fi
built=$(git log -1 --format=%H -- plugin/bin/SHA256SUMS)
short=$(printf %.12s "$built")
# A merge as the found commit lists nothing here (no combined diff), so it fails the binary test: the release
# workflow never makes one.
touched=$(git diff-tree --root --no-commit-id --name-only -r "$built")
outside=$(printf '%s\n' "$touched" | grep -v '^plugin/bin/' || true)
[ -z "$outside" ] || fail "the binary commit $short also changes $(echo $outside): the release workflow's commit changes plugin/bin/ only"
printf '%s\n' "$touched" | grep -Eqx 'plugin/bin/nomo-(darwin|linux-aarch64|linux-x86_64|windows-x86_64\.exe|desktop-windows-x86_64\.exe)' ||
  fail "the binary commit $short changes plugin/bin/SHA256SUMS but no binary: the release workflow's commit changes both"
[ "$status" = 0 ] || exit 1
# engine/tests is left out: integration tests are never compiled into the binary (tools/source-stamp.pl, which
# build.rs bakes into it, skips them too), so a test-only fix after a release build needs no new signed build.
# plugin/ (bin/ aside, which the binary commit writes) is compiled in: the Windows engine carries the whole plugin
# copy (NOM-378, build.rs plugin_table), so the plugin a release ships is the one its engine carries.
changed=$(git diff --name-only "$built" HEAD -- engine ':(exclude)engine/tests' rust-toolchain.toml plugin ':(exclude)plugin/bin')
if [ -n "$changed" ]; then
  fail "the source changed since the binary commit $short: $(echo $changed). Run the release workflow on this commit again"
  exit 1
fi
echo "check-shipped-binaries: engine/ (tests aside), rust-toolchain.toml and plugin/ (bin/ aside) are as the binary commit $short built them"

listed=$(awk '{ sub(/^\*/, "", $2); print $2 }' plugin/bin/SHA256SUMS | sort | tr '\n' ' ')
[ "$listed" = "$names " ] || fail "plugin/bin/SHA256SUMS lists '$listed', not exactly '$names'"
if command -v sha256sum >/dev/null 2>&1; then sum="sha256sum"; else sum="shasum -a 256"; fi
(cd plugin/bin && $sum -c SHA256SUMS) || fail "a binary does not match plugin/bin/SHA256SUMS"
if [ -n "$app" ]; then
  app_sums=$(LC_ALL=C sort -k2 plugin/bin/nomo-desktop-macos.sha256 | tr '\n' ';')
  printf '%s\n' "$app_sums" | grep -Eqx '[0-9a-f]{64}  nomo-desktop-macos\.dmg;[0-9a-f]{64}  nomo-desktop-macos\.zip;' ||
    fail "plugin/bin/nomo-desktop-macos.sha256 is not one SHA-256 each for nomo-desktop-macos.dmg and nomo-desktop-macos.zip"
fi
# Nothing in plugin/bin changed after the binary commit (NOM-341): no hand commit can add, keep or edit a file
# there, the Mac app's sums included (the release workflow removes an earlier release's when it made no app).
git diff --quiet "$built" HEAD -- plugin/bin || fail "plugin/bin changed after the binary commit $short ($(git diff --name-only "$built" HEAD -- plugin/bin | tr '\n' ' ')): only the release workflow writes it"
cmp -s plugin/bin/nomo-hook engine/nomo-hook.sh || fail "plugin/bin/nomo-hook is not engine/nomo-hook.sh byte for byte: run the release workflow on this commit again"
cmp -s plugin/bin/nomo-hook.exe plugin/bin/nomo-windows-x86_64.exe || fail "plugin/bin/nomo-hook.exe is not nomo-windows-x86_64.exe byte for byte: run the release workflow on this commit again"
[ "$status" = 0 ] || exit 1

want=$(sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([0-9.]*\)".*/\1/p' plugin/.claude-plugin/plugin.json | head -n 1)
if [ "$os" = Darwin ]; then bin=plugin/bin/nomo-darwin; else bin=plugin/bin/nomo-linux-$(uname -m); fi
got=$("$bin" --version 2>&1) || got="(exit $?) $got"
[ "$got" = "$want" ] || fail "$bin --version says '$got', plugin.json says '$want'"
if "$bin" --dev-build >/dev/null 2>&1; then fail "$bin is a developer's build"; fi
"$bin" --entries 2>/dev/null | grep -qx setup || fail "$bin --entries does not list setup: bunx nomo-ai and the installer paths would run nothing"
stamp=$("$bin" --build-stamp 2>&1) || stamp="(exit $?) $stamp"
source=$(perl tools/source-stamp.pl engine 2>&1) || source="(tools/source-stamp.pl failed) $source"
[ "$stamp" = "$source" ] || fail "$bin was built from source stamped '$stamp', the checked-out engine/ stamps '$source'"
# NOM-369: the two Windows files cannot run here, so look for the stamp in their bytes (env! stores it as a
# plain string). A CRLF checkout once stamped them from other bytes than the tree CI tests.
for w in nomo-windows-x86_64.exe nomo-desktop-windows-x86_64.exe; do
  LC_ALL=C grep -a -F -q -- "$source" "plugin/bin/$w" || fail "plugin/bin/$w does not carry the checked-out engine/'s stamp '$source': built from other source bytes"
done
built_stamp=$(cat plugin/bin/BUILD_STAMP)
[ "$built_stamp" = "$source" ] || fail "plugin/bin/BUILD_STAMP says '$built_stamp', the checked-out engine/ stamps '$source': run the release workflow on this commit again"
[ "$status" = 0 ] || exit 1
echo "check-shipped-binaries: $bin reports $want, is a release build, lists setup, and was built from this engine/ ($stamp)"

[ "$os" = Darwin ] || exit 0
codesign=${NOMO_CODESIGN:-codesign}
"$codesign" --verify --strict "$bin" >/dev/null 2>&1 || fail "$bin: codesign --verify --strict fails (not signed, or not intact)"
# Captured once: both checks below read it.
info=$("$codesign" -dv --verbose=4 "$bin" 2>&1) || info=
team=$(printf '%s\n' "$info" | sed -n 's/^TeamIdentifier=//p')
want_team=${NOMO_TEAM_ID:-H79Y35YW74}
[ "$team" = "$want_team" ] || fail "$bin is signed by team '$team', not '$want_team'"
printf '%s\n' "$info" | grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*runtime' || fail "$bin is not signed with the hardened runtime"
[ "$status" = 0 ] || exit 1
echo "check-shipped-binaries: $bin is signed by team $want_team with the hardened runtime"
