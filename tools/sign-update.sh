#!/usr/bin/env bash
# sign-update.sh <version> — the owner signs Nomo Desktop's self-update files for a PUBLISHED release
# (NOM-368 H2): Windows' always, and the Mac app's when the release shipped it (NOM-341 slice 8). Run it on the owner's Mac at go-live, from a checkout AT the tag (`git checkout v<version>`),
# after the release is merged into main (a merge commit), tag v<version> is signed and pushed, and
# nomo-ai@<version> is on npm (RELEASE.md, "Self-update file").
#
# Every git object it reads comes from a fresh, empty repository in a temp folder, fetched straight from
# https://github.com/KarrixLee/nomo.git with a config this script writes: no hook, filter, fsmonitor, URL rewrite
# or attribute of the checkout (or of ~/.gitconfig) ever applies. The checkout is used only to check that HEAD is
# the tag's commit and that this script is the tag's own copy (hashed with --no-filters).
#
# Before anything is signed it checks, and stops at the first failure:
#   1. tag v<version> is GitHub's, an annotated tag object named v<version> whose signature is an SSH one that
#      verifies against the owner's allowed_signers (kept in ~/.nomo-release-keys, not in this repo, so a repo
#      write cannot change it; gpg and gpgsm are switched off, so an OpenPGP or X.509 signature never counts);
#   2. the checkout's HEAD is the tag's commit and this script is byte-for-byte the tag's tools/sign-update.sh
#      (so the code running now is what the owner's tag vouches for), and package.json, plugin.json and
#      engine/Cargo.toml at the tag say <version>;
#   3. the tag's commit is on GitHub's main;
#   4. the tag's plugin/bin/ is the tree of the newest commit in the tag's history whose author is the text
#      "github-actions[bot]" with subject "release: engine binaries for <version> (", a single-parent commit.
#      That text is free: anyone with push access can write it. This proves only that no LATER commit changed
#      plugin/bin. What ties the binaries to the release workflow is the next check;
#   5. both Windows files carry a build provenance attestation (release.yml, Sigstore-signed) whose certificate
#      identity is exactly KarrixLee/nomo's .github/workflows/release.yml@refs/heads/release/<version>, building
#      the binary commit's parent, on a GitHub-hosted runner (`gh attestation verify`), and the release
#      workflows and their tools at the tag are the ones that built them;
#   6. the tag's SHA256SUMS equals the one inside the published npm tarball (fetched from the registry), and each
#      Windows file's SHA-256 is its SHA256SUMS line;
#   7. plugin/bin/BUILD_STAMP is the stamp of the tag's engine/ source (the tag's tools/source-stamp.pl on a
#      `git archive` of the tag) and both Windows files carry it;
#   7b. only when the tag's plugin/bin has nomo-desktop-macos.sha256 (the release shipped the Mac app): the app's
#      zip, downloaded from the tag's GitHub release, has that file's SHA-256 and the same attestation as step 5;
#      its Contents/MacOS/nomo is byte for byte the tag's nomo-darwin, which matches its SHA256SUMS line (npm's,
#      step 6) and carries the stamp.
# Then it prints the hashes, sizes and stamp, writes the JSON from those checked values only, and signs it with
# `update-key sign` (Touch ID; a second touch for the Mac file). Each signed file's SHA-256 is kept in memory. ONLY THEN does any code from the
# tag's engine/ run: a developer's build of it (build scripts, proc macros, its cargo config), inside
# sandbox-exec. That sandbox may write only its own build folder and temp folders, may not read the keys, may
# not reach the network, any agent socket or any macOS service (LaunchServices, cfprefsd, Apple Events), and may
# not run open, osascript or launchctl. The build opens the signed file with the ENGINE'S OWN parser
# (`nomo update --verify-file`, what installed copies run) and every field is compared. The file's SHA-256 is
# checked again, and only then is it written to <nomo-site>/website/update/v1/windows-x86_64.signed (and
# macos-universal.signed). Last, it prints what follows (deploy, the PR into main, re-fetch and verify).
#
# It writes nothing to any server: git fetch, git ls-remote, gh's attestation lookup, one HTTPS download from
# the npm registry and (7b) one of the Mac app from the tag's GitHub release are its only network calls, plus
# `cargo fetch` of the tag's locked crates.
#
# Environment (all optional):
#   NOMO_RELEASE_KEYS   the owner's folder (default ~/.nomo-release-keys): update-key, update-key.sha256 (written
#                       right after building it), update-main.se, allowed_signers
#   NOMO_SITE_DIR       the nomo-site checkout (default ~/nomo-site)
#   NOMO_SIGN_TEST_KEY  this script's own test only: sign with that PEM key (`update-key sign-backup`) and expect
#                       the engine to name the developer test key; needs NOMO_SITE_DIR set to a folder that is
#                       not a git checkout (never the real site). Release builds never trust that key. It also
#                       fetches from the checkout's own remote (NOMO_REMOTE, default origin), which must be a
#                       local folder, instead of GitHub.
#   NOMO_NPM_TARBALL    with NOMO_SIGN_TEST_KEY only: a local tarball in place of the registry download.
#   NOMO_MAC_ZIP        with NOMO_SIGN_TEST_KEY only: a local nomo-desktop-macos.zip in place of the release's.
set -euo pipefail
# No GIT_* setting of the calling shell reaches any git below (GIT_CONFIG_COUNT/KEY/VALUE, GIT_CONFIG_PARAMETERS,
# GIT_EXEC_PATH, GIT_ALLOW_PROTOCOL, GIT_OBJECT_DIRECTORY, GIT_ALTERNATE_OBJECT_DIRECTORIES, ...): each can run a
# command or swap objects. The script sets its own (G below).
unset "${!GIT_@}"

die() { echo "sign-update: $*" >&2; exit 1; }
say() { echo "sign-update: $*"; }

[ "$#" -eq 1 ] || die "usage: tools/sign-update.sh <version>   (e.g. 2.5.9), from a checkout at tag v<version>"
ver=$1
[[ $ver =~ ^(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})$ ]] || die "'$ver' is not a plain x.y.z version"
tag="v$ver"

# Tools. gh and cargo come from the caller's PATH, resolved once. gh only if no OTHER account can change it: the
# file and its folder owned by this account or root and not group- or world-writable (Homebrew's bin folder is
# group-writable, so its symlink is followed to the Cellar file). That does not guard against a process running
# as this account, which could change gh, cargo or this script alike. cargo only ever runs inside the sandbox.
# Everything else runs from the system folders, by this fixed PATH.
owned_by_me_only() {
  local p
  for p in "$1" "$(dirname "$1")"; do
    read -r uid mode < <(/usr/bin/stat -f '%u %Lp' "$p")
    { [ "$uid" = "$(/usr/bin/id -u)" ] || [ "$uid" = 0 ]; } && [ $((8#$mode & 8#022)) -eq 0 ] || return 1
  done
}
gh=$(command -v gh) || die "gh is not installed"
gh=$(/usr/bin/perl -MCwd=abs_path -e 'print abs_path(shift)' "$gh")
owned_by_me_only "$gh" || die "$gh, or its folder, can be written by other users: not running it"
cargo=$(command -v cargo) || die "cargo is not installed"
caller_path=$PATH
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
for program in git perl shasum curl tar unzip ssh-keygen sandbox-exec lsappinfo; do
  [ -x "/usr/bin/$program" ] || die "/usr/bin/$program is missing"
done

self="$(cd "$(dirname "$0")" && pwd -P)/$(basename "$0")"
repo=$(cd "$(dirname "$self")/.." && pwd -P)
# The checkout: read only through plumbing that runs no filter, hook or fsmonitor.
checkout() { /usr/bin/git -C "$repo" -c core.fsmonitor=false -c core.hooksPath=/dev/null "$@"; }
common=$(cd "$repo" && cd "$(checkout rev-parse --git-common-dir)" && pwd -P)

keys=${NOMO_RELEASE_KEYS:-$HOME/.nomo-release-keys}
signers="$keys/allowed_signers"
tool="$keys/update-key"
tarball=
mac_zip_given=
if [ -n "${NOMO_SIGN_TEST_KEY:-}" ]; then
  [ -n "${NOMO_SITE_DIR:-}" ] || die "NOMO_SIGN_TEST_KEY needs NOMO_SITE_DIR (a scratch folder, never the real site)"
  [ ! -e "$NOMO_SITE_DIR/.git" ] || die "NOMO_SIGN_TEST_KEY with NOMO_SITE_DIR at a git checkout: test files never go into a real site"
  key=$NOMO_SIGN_TEST_KEY signer=dev-test tarball=${NOMO_NPM_TARBALL:-} mac_zip_given=${NOMO_MAC_ZIP:-}
  url=$(checkout config --get "remote.${NOMO_REMOTE:-origin}.url") || die "no remote ${NOMO_REMOTE:-origin}"
  [[ $url == /* ]] && [ -d "$url" ] || die "with NOMO_SIGN_TEST_KEY the remote must be a local folder, not '$url'"
  protocol="file"
else
  [ -z "${NOMO_NPM_TARBALL:-}" ] || die "NOMO_NPM_TARBALL is for NOMO_SIGN_TEST_KEY runs only"
  [ -z "${NOMO_MAC_ZIP:-}" ] || die "NOMO_MAC_ZIP is for NOMO_SIGN_TEST_KEY runs only"
  key="$keys/update-main.se" signer=main url=https://github.com/KarrixLee/nomo.git protocol=https
fi
site=${NOMO_SITE_DIR:-$HOME/nomo-site}
[ -s "$signers" ] || die "no $signers (the tag-signing key's public line; RELEASE.md, Self-update keys)"
[ -x "$tool" ] || die "no $tool (build it from tools/update-key/main.swift; RELEASE.md, Self-update keys)"
[ -s "$key" ] || die "no signing key $key"
[ -d "$site/website" ] || die "no $site/website: set NOMO_SITE_DIR to the nomo-site checkout"
# The signing tool, as built: its SHA-256 was written beside it right after `swiftc` (RELEASE.md). The pin
# lives in the same folder, so it catches a swapped binary, not someone who rewrites both.
pinned=$(cut -d' ' -f1 "$tool.sha256" 2>/dev/null || true)
[ -n "$pinned" ] || die "no $tool.sha256: right after building update-key, run: shasum -a 256 $tool > $tool.sha256"
[ "$(shasum -a 256 "$tool" | cut -d' ' -f1)" = "$pinned" ] || die "$tool is not the binary pinned in $tool.sha256"
keys=$(cd "$keys" && pwd -P)
site=$(cd "$site" && pwd -P)
cargo_home=$(cd "${CARGO_HOME:-$HOME/.cargo}" && pwd -P)
out="$site/website/update/v1/windows-x86_64.signed"
mac_out="$site/website/update/v1/macos-universal.signed"

work=$(mktemp -d "${TMPDIR:-/tmp}/nomo-sign-update.XXXXXX")
work=$(cd "$work" && pwd -P)
trap 'rm -rf "$work"' EXIT
onepassword="$HOME/Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock"
agent=${SSH_AUTH_SOCK:-$onepassword}
for path in "$keys" "$site" "$repo" "$common" "$work" "$cargo_home" "$onepassword" "$agent"; do
  case "$path" in *[\"\\]*) die "a path with a quote or backslash cannot go into the sandbox profile: $path" ;; esac
done

# Every object read: a fresh repository, no system or global config, only $protocol allowed.
GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null /usr/bin/git init --quiet --bare "$work/git"
G() {
  GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null /usr/bin/git --git-dir="$work/git" -c core.fsmonitor=false \
    -c core.hooksPath=/dev/null -c protocol.allow=never -c "protocol.$protocol.allow=always" "$@"
}

# 1. The tag: GitHub's, an annotated tag object named $tag, signed with SSH by the owner. One object id, pinned
#    here and used for every later read. Only ssh-keygen may verify: gpg and gpgsm are `false`, so git cannot
#    accept an OpenPGP or X.509 signature that ignores allowed_signers. The LAST signature header in the object
#    is the one git uses, so that is the one that must be SSH.
G fetch --quiet --no-tags "$url" "+refs/heads/main:refs/remotes/origin/main" "refs/tags/$tag:refs/tags/$tag" ||
  die "could not fetch main and $tag from $url (is the tag pushed?)"
tag_oid=$(G rev-parse --verify --quiet "refs/tags/$tag") || die "no tag $tag"
remote_oid=$(G ls-remote "$url" "refs/tags/$tag" | awk -v r="refs/tags/$tag" '$2 == r { print $1 }')
[ "$remote_oid" = "$tag_oid" ] || die "$tag fetched is not $url's $tag"
[ "$(G cat-file -t "$tag_oid")" = tag ] || die "$tag is not an annotated tag"
G cat-file tag "$tag_oid" >"$work/tag-object"
commit=$(G rev-parse --verify --quiet "$tag_oid^{commit}") || die "$tag does not point at a commit"
header() { sed -n "/^\$/q; s/^$1 //p" "$work/tag-object"; }
[ "$(header object)" = "$commit" ] && [ "$(header type)" = commit ] || die "$tag's object is not a commit"
[ "$(header tag)" = "$tag" ] || die "the tag object pushed as $tag is named '$(header tag)'"
[ "$(awk '/^-----BEGIN / { last = $0 } END { print last }' "$work/tag-object")" = "-----BEGIN SSH SIGNATURE-----" ] ||
  die "$tag is not signed with an SSH key"
G -c gpg.ssh.allowedSignersFile="$signers" -c gpg.ssh.program=/usr/bin/ssh-keygen \
  -c gpg.program=false -c gpg.openpgp.program=false -c gpg.x509.program=false verify-tag "$tag_oid" ||
  die "$tag's signature does not verify against $signers"
say "1. $tag ($(printf %.12s "$commit")) is $url's, and its SSH signature verifies against $signers"

# 2. The checkout is the tag, and the script running now is the tag's own copy (hashed with --no-filters: no
#    clean filter runs). The tag's tree, from the fresh repository, is the source for everything below.
[ "$(checkout rev-parse --verify --quiet HEAD)" = "$commit" ] || die "HEAD is not $tag: run it from a checkout at the tag (git checkout $tag)"
[ "$(G hash-object --no-filters "$self")" = "$(G rev-parse "$commit:tools/sign-update.sh")" ] ||
  die "$self is not $tag's tools/sign-update.sh: run the tag's own copy"
mkdir "$work/src"
G archive "$commit" -- . ':(exclude)plugin/bin' | tar -x -C "$work/src"
json_version() { sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([^"]*\)".*/\1/p' "$1" | head -n 1; }
for file in package.json plugin/.claude-plugin/plugin.json; do
  [ "$(json_version "$work/src/$file")" = "$ver" ] || die "$file says version '$(json_version "$work/src/$file")', not $ver"
done
cargo_version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$work/src/engine/Cargo.toml" | head -n 1)
[ "$cargo_version" = "$ver" ] || die "engine/Cargo.toml says version '$cargo_version', not $ver"
say "2. HEAD is $tag, this script is $tag's, and package.json, plugin.json and engine/Cargo.toml say $ver"

# 3. On main: only a published release is signed.
G merge-base --is-ancestor "$commit" refs/remotes/origin/main || die "$tag is not on $url's main"
say "3. $tag is on $url's main"

# 4. No commit after the binary commit changed plugin/bin (the author and subject are free text; step 5 is the
#    tie to the release workflow). The release workflow's commit has one parent: the commit it built.
ci=$(G log -1 -F --format=%H --author='github-actions[bot] <41898282+github-actions[bot]@users.noreply.github.com>' \
  --grep="release: engine binaries for $ver (" "$commit")
[ -n "$ci" ] || die "no \"release: engine binaries for $ver\" commit by github-actions[bot] in $tag's history"
[ "$(G rev-list --parents -n 1 "$ci" | wc -w | tr -d ' ')" = 2 ] || die "the binary commit $(printf %.12s "$ci") does not have exactly one parent"
[ "$(G rev-parse "$commit:plugin/bin")" = "$(G rev-parse "$ci:plugin/bin")" ] ||
  die "$tag's plugin/bin is not the tree of the binary commit $(printf %.12s "$ci"): a binary changed after it"
built=$(G rev-parse "$ci^")
say "4. $tag's plugin/bin is the binary commit $(printf %.12s "$ci")'s (built from $(printf %.12s "$built"))"

engine_name=nomo-windows-x86_64.exe
desktop_name=nomo-desktop-windows-x86_64.exe
for name in "$engine_name" "$desktop_name"; do
  G cat-file blob "$commit:plugin/bin/$name" >"$work/$name"
done

# 5. Made by the release workflow: the build provenance attestation release.yml's commit job signs. The exact
#    certificate identity (gh's --signer-workflow only matches a prefix), and the workflows that ran, and the
#    tools they ran, are the ones at the tag.
for name in "$engine_name" "$desktop_name"; do
  "$gh" attestation verify "$work/$name" --repo KarrixLee/nomo \
    --cert-identity "https://github.com/KarrixLee/nomo/.github/workflows/release.yml@refs/heads/release/$ver" \
    --source-ref "refs/heads/release/$ver" --source-digest "$built" --deny-self-hosted-runners >"$work/attestation" 2>&1 ||
    die "$name has no build provenance attestation from release.yml on release/$ver at $(printf %.12s "$built"): $(cat "$work/attestation")"
done
G diff --quiet "$built" "$commit" -- .github/workflows/release.yml .github/workflows/release-build.yml \
  tools/check-release-binary.sh tools/source-stamp.pl tools/check-windows-imports.sh ||
  die "the release workflows or their tools at $tag differ from the ones that built the binaries ($(printf %.12s "$built"))"
say "5. both Windows files carry release.yml's build provenance attestation (release/$ver, $(printf %.12s "$built")), and the workflows are unchanged since"

# 6. The npm package's SHA256SUMS (bin/nomo-ai.mjs checks downloads against it) is the tag's.
G show "$commit:plugin/bin/SHA256SUMS" >"$work/SHA256SUMS"
if [ -z "$tarball" ]; then
  tarball="$work/npm.tgz"
  curl -fsSL --proto '=https' --tlsv1.2 --max-time 120 --max-filesize 20971520 -o "$tarball" \
    "https://registry.npmjs.org/nomo-ai/-/nomo-ai-$ver.tgz" ||
    die "could not download nomo-ai@$ver from the npm registry (published yet?)"
fi
tar -xzOf "$tarball" package/plugin/bin/SHA256SUMS >"$work/SHA256SUMS.npm" 2>/dev/null ||
  die "the npm tarball has no package/plugin/bin/SHA256SUMS"
cmp -s "$work/SHA256SUMS" "$work/SHA256SUMS.npm" || die "the npm package's SHA256SUMS differs from $tag's"
for name in "$engine_name" "$desktop_name"; do
  listed=$(awk -v f="$name" '{ n = $2; sub(/^\*/, "", n) } n == f { print $1 }' "$work/SHA256SUMS")
  [[ $listed =~ ^[0-9a-f]{64}$ ]] || die "SHA256SUMS has no single line for $name"
  [ "$(shasum -a 256 "$work/$name" | cut -d' ' -f1)" = "$listed" ] || die "$name at $tag does not match its SHA256SUMS line"
done
say "6. the npm package's SHA256SUMS is $tag's, and both Windows files match it"

# 7. The build stamp of the tag's own tree (the archive above), by the tag's source-stamp.pl. The stamp covers
#    engine/src, Cargo.toml, Cargo.lock, build.rs and rust-toolchain.toml only. Files the engine also compiles in
#    from plugin/ and the repo root (the Windows engine's whole plugin copy, NOM-378; hooks.json) and
#    engine/.cargo/config.toml are NOT in it; for those the tie is step 5 (the attestation names the commit the
#    binaries were built from) and main's shipped-binaries check (engine/, the toolchain and plugin/ unchanged
#    since the binary commit).
stamp=$(G show "$commit:plugin/bin/BUILD_STAMP")
[[ $stamp =~ ^[0-9a-z]{1,16}$ ]] || die "plugin/bin/BUILD_STAMP at $tag is not a build stamp: '$stamp'"
source_stamp=$(perl "$work/src/tools/source-stamp.pl" "$work/src/engine")
[ "$stamp" = "$source_stamp" ] || die "BUILD_STAMP says '$stamp', $tag's engine/ stamps '$source_stamp'"
for name in "$engine_name" "$desktop_name"; do
  LC_ALL=C grep -a -F -q -- "$stamp" "$work/$name" || die "$name does not carry the stamp '$stamp'"
done
say "7. BUILD_STAMP '$stamp' is $tag's engine/ source, and both Windows files carry it"

# 7b. The Mac app, when the release shipped it (its sums file is in the binary commit's plugin/bin, step 4). The
#     zip is a release asset, not in git: downloaded from the tag's release (GitHub redirects to its asset host,
#     HTTPS only), then held to the committed SHA-256 and to the same attestation as the Windows files. Its own
#     engine must be the tag's nomo-darwin, the file SHA256SUMS (npm's, step 6) lists: the app carries the
#     plugin's engine byte for byte, and installed apps check that hash too.
mac=
zip_name=nomo-desktop-macos.zip
mac_engine=nomo-darwin
if G cat-file -e "$commit:plugin/bin/nomo-desktop-macos.sha256" 2>/dev/null; then
  mac=1
  zip_listed=$(G show "$commit:plugin/bin/nomo-desktop-macos.sha256" | awk -v f="$zip_name" '{ n = $2; sub(/^\*/, "", n) } n == f { print $1 }')
  [[ $zip_listed =~ ^[0-9a-f]{64}$ ]] || die "plugin/bin/nomo-desktop-macos.sha256 at $tag has no single line for $zip_name"
  if [ -n "$mac_zip_given" ]; then
    cp "$mac_zip_given" "$work/$zip_name"
  else
    curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --max-time 300 --max-filesize 67108864 \
      -o "$work/$zip_name" "https://github.com/KarrixLee/nomo/releases/download/$tag/$zip_name" ||
      die "could not download $zip_name from $tag's GitHub release (attached yet? RELEASE.md, Publish the downloads)"
  fi
  [ "$(shasum -a 256 "$work/$zip_name" | cut -d' ' -f1)" = "$zip_listed" ] ||
    die "$tag's release $zip_name is not the one plugin/bin/nomo-desktop-macos.sha256 names"
  "$gh" attestation verify "$work/$zip_name" --repo KarrixLee/nomo \
    --cert-identity "https://github.com/KarrixLee/nomo/.github/workflows/release.yml@refs/heads/release/$ver" \
    --source-ref "refs/heads/release/$ver" --source-digest "$built" --deny-self-hosted-runners >"$work/attestation" 2>&1 ||
    die "$zip_name has no build provenance attestation from release.yml on release/$ver at $(printf %.12s "$built"): $(cat "$work/attestation")"
  G cat-file blob "$commit:plugin/bin/$mac_engine" >"$work/$mac_engine"
  listed=$(awk -v f="$mac_engine" '{ n = $2; sub(/^\*/, "", n) } n == f { print $1 }' "$work/SHA256SUMS")
  [[ $listed =~ ^[0-9a-f]{64}$ ]] || die "SHA256SUMS has no single line for $mac_engine"
  [ "$(shasum -a 256 "$work/$mac_engine" | cut -d' ' -f1)" = "$listed" ] || die "$mac_engine at $tag does not match its SHA256SUMS line"
  unzip -p "$work/$zip_name" "Nomo Desktop.app/Contents/MacOS/nomo" | cmp -s - "$work/$mac_engine" ||
    die "the app's Contents/MacOS/nomo is not $tag's $mac_engine"
  LC_ALL=C grep -a -F -q -- "$stamp" "$work/$mac_engine" || die "$mac_engine does not carry the stamp '$stamp'"
  say "7b. the Mac app's zip is $tag's release asset, attested like the Windows files, and its nomo is $tag's $mac_engine"
else
  say "7b. $tag shipped no Mac app (no plugin/bin/nomo-desktop-macos.sha256): only the Windows file is signed"
fi

engine_sha=$(shasum -a 256 "$work/$engine_name" | cut -d' ' -f1)
desktop_sha=$(shasum -a 256 "$work/$desktop_name" | cut -d' ' -f1)
engine_size=$(wc -c <"$work/$engine_name" | tr -d ' ')
desktop_size=$(wc -c <"$work/$desktop_name" | tr -d ' ')
echo
echo "  version  $ver"
echo "  build    $stamp"
echo "  engine   $engine_name  $engine_size bytes  sha256 $engine_sha"
echo "  desktop  $desktop_name  $desktop_size bytes  sha256 $desktop_sha"
if [ -n "$mac" ]; then
  mac_engine_sha=$(shasum -a 256 "$work/$mac_engine" | cut -d' ' -f1)
  mac_engine_size=$(wc -c <"$work/$mac_engine" | tr -d ' ')
  zip_sha=$(shasum -a 256 "$work/$zip_name" | cut -d' ' -f1)
  zip_size=$(wc -c <"$work/$zip_name" | tr -d ' ')
  echo "  mac engine   $mac_engine  $mac_engine_size bytes  sha256 $mac_engine_sha"
  echo "  mac desktop  $zip_name  $zip_size bytes  sha256 $zip_sha"
fi
echo

# 8. Sign, from the checked values only, before any of the tag's engine code runs.
issued=$(perl -MPOSIX -e 'print strftime("%Y-%m-%dT%H:%M:%SZ", gmtime(time))')
expires=$(perl -MPOSIX -e 'print strftime("%Y-%m-%dT%H:%M:%SZ", gmtime(time + 180 * 86400))')
mkdir "$work/signed"
printf '{"schema":1,"product":"nomo-desktop-windows-x86_64","version":"%s","build":"%s","issued":"%s","expires":"%s","files_host":"github","engine":{"sha256":"%s","size":%s},"desktop":{"sha256":"%s","size":%s}}' \
  "$ver" "$stamp" "$issued" "$expires" "$engine_sha" "$engine_size" "$desktop_sha" "$desktop_size" >"$work/signed/update.json"
signed="$work/signed/windows-x86_64.signed"
if [ "$signer" = main ]; then
  say "Touch ID asks now: this is the signing command you just started (cancel any other prompt)"
  "$tool" sign "$key" "$work/signed/update.json" "$signed"
else
  "$tool" sign-backup "$work/signed/update.json" "$signed" <"$key"
fi
signed_sha=$(shasum -a 256 "$signed" | cut -d' ' -f1)
mac_signed="$work/signed/macos-universal.signed"
if [ -n "$mac" ]; then
  printf '{"schema":1,"product":"nomo-desktop-macos","version":"%s","build":"%s","issued":"%s","expires":"%s","files_host":"github","engine":{"sha256":"%s","size":%s},"desktop":{"sha256":"%s","size":%s}}' \
    "$ver" "$stamp" "$issued" "$expires" "$mac_engine_sha" "$mac_engine_size" "$zip_sha" "$zip_size" >"$work/signed/update-mac.json"
  if [ "$signer" = main ]; then
    say "Touch ID asks once more: the Mac file (cancel any other prompt)"
    "$tool" sign "$key" "$work/signed/update-mac.json" "$mac_signed"
  else
    "$tool" sign-backup "$work/signed/update-mac.json" "$mac_signed" <"$key"
  fi
  mac_signed_sha=$(shasum -a 256 "$mac_signed" | cut -d' ' -f1)
  say "8. Mac file signed ($mac_signed_sha)"
fi
say "8. signed ($signed_sha). From here on, any Touch ID or 1Password prompt is NOT this script: cancel it"

# 9. The engine's own reading, in three sandboxed steps. Each sandbox denies every write except its own
#    folders, every read of the keys, every agent socket, every macOS service lookup (LaunchServices could
#    start an app outside the sandbox, cfprefsd write preferences), Apple Events, and running open, osascript
#    or launchctl. None of the three steps needs a service (`(deny mach-lookup)` with no exception: checked by
#    running them). The denies at the end of the profile win.
#      fetch:  `cargo fetch` of the locked crates, from $work so the tag's cargo config and toolchain file are
#              not read: no code of the tag runs. Network on (crates.io), Unix sockets off but name lookups.
#      build:  the tag's engine/, build scripts, proc macros and its cargo config: offline, no network at all,
#              writes only to a fresh build folder and a temp folder.
#      verify: the built verifier reads the signed file: no network, writes only to its own state folders.
#    sandbox-exec's man page calls it deprecated, yet macOS 27 still enforces it; the probes below fail closed.
mkdir "$work/target" "$work/tmp" "$work/state" "$work/home"
chmod 700 "$work/state" "$work/home"
sandboxed() { # sandboxed <fetch|build|verify> <command...>
  local phase=$1 allow network
  shift
  case "$phase" in
    fetch)
      allow="(subpath \"$cargo_home/registry\") (subpath \"$cargo_home/git\") (literal \"$cargo_home/.package-cache\") (literal \"$cargo_home/.package-cache-mutate\") (literal \"$cargo_home/.global-cache\")"
      network="(deny network-outbound (remote unix-socket))
(allow network-outbound (remote unix-socket (path-literal \"/private/var/run/mDNSResponder\")))" ;;
    build) allow="(subpath \"$work/target\")" network="(deny network*)" ;;
    verify) allow="(subpath \"$work/home\") (subpath \"$work/state\")" network="(deny network*)" ;;
  esac
  sandbox-exec -p "(version 1)
(allow default)
(deny mach-lookup)
(deny appleevent-send)
(deny process-exec (literal \"/usr/bin/open\") (literal \"/usr/bin/osascript\") (literal \"/bin/launchctl\"))
(deny file-write*)
(allow file-write* (subpath \"/dev\") (subpath \"$work/tmp\") $allow)
$network
(deny network-outbound (remote unix-socket (path-literal \"$onepassword\")) (remote unix-socket (path-literal \"$agent\")))
(deny file-read* (subpath \"$keys\") (literal \"$onepassword\") (literal \"$agent\"))
(deny file-write* (subpath \"$keys\") (subpath \"$site\") (subpath \"$repo\") (subpath \"$common\") (subpath \"$work/signed\"))" \
    env -u SSH_AUTH_SOCK -u CARGO_TARGET_DIR PATH="$caller_path" TMPDIR="$work/tmp" "$@"
}
# The probes: each must be refused, or the tag's code does not run. A refused Unix socket or TCP connect fails
# with EPERM (anything else means it was let through); LaunchServices, when reachable, answers with an ASN.
perl -MIO::Socket::UNIX -e 'IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 1) or die "$!\n"' "$work/probe.sock"
eperm='exit($!{EPERM} ? 0 : 1)'
for phase in fetch build verify; do
  failed=
  sandboxed "$phase" /usr/bin/touch "$work/signed/.probe" "$work/.probe" 2>/dev/null && failed="a denied write"
  { [ -e "$work/signed/.probe" ] || [ -e "$work/.probe" ]; } && failed="a denied write"
  sandboxed "$phase" /bin/cat "$signers" >/dev/null 2>&1 && failed="a read of the keys"
  sandboxed "$phase" /usr/bin/perl -MIO::Socket::UNIX -MErrno -e "IO::Socket::UNIX->new(Peer => \$ARGV[0]) and exit 2; $eperm" \
    "$work/probe.sock" || failed="a Unix socket"
  if [ "$phase" != fetch ]; then
    sandboxed "$phase" /usr/bin/perl -MIO::Socket::INET -MErrno \
      -e "IO::Socket::INET->new(PeerAddr => '127.0.0.1:9', Timeout => 2) and exit 2; $eperm" || failed="a network connect"
  fi
  case "$(sandboxed "$phase" /usr/bin/lsappinfo front 2>&1 || true)" in *ASN:*) failed="LaunchServices" ;; esac
  sandboxed "$phase" /usr/bin/osascript -e 'return 1' >/dev/null 2>&1 && failed="osascript"
  [ -z "$failed" ] || die "sandbox-exec let $failed through ($phase); not running $tag's code without it"
done
say "building the verifier from $tag's engine/ in a sandbox (a developer's build in a fresh folder: a minute or more)"
(cd "$work" && sandboxed fetch "$cargo" fetch --locked --manifest-path "$work/src/engine/Cargo.toml") ||
  die "could not fetch $tag's locked crates"
(cd "$work/src/engine" && sandboxed build env NOMO_DEV_BUILD=1 CARGO_TARGET_DIR="$work/target" "$cargo" build --offline --locked --bin nomo) ||
  die "the verifier did not build (if the toolchain in rust-toolchain.toml is not installed: rustup toolchain install it, then run this again)"
cp "$work/target/debug/nomo" "$work/verifier"
sandboxed verify env NOMO_CC_DIR="$work/state" HOME="$work/home" "$work/verifier" update --verify-file "$signed" >"$work/verified" ||
  die "the engine refuses the file it was just given: $(cat "$work/verified")"
base="https://raw.githubusercontent.com/KarrixLee/nomo/$tag/plugin/bin"
cat >"$work/expected" <<EOF
ok: signed by $signer
version $ver
build $stamp
issued $issued
expires $expires
files_host github
engine $engine_sha $engine_size $base/$engine_name
desktop $desktop_sha $desktop_size $base/$desktop_name
EOF
diff -u "$work/expected" "$work/verified" >&2 || die "the engine reads the signed file differently from what was signed (diff above)"
[ "$(shasum -a 256 "$signed" | cut -d' ' -f1)" = "$signed_sha" ] || die "the signed file changed after it was signed"
if [ -n "$mac" ]; then
  sandboxed verify env NOMO_CC_DIR="$work/state" HOME="$work/home" "$work/verifier" update --verify-file "$mac_signed" >"$work/verified-mac" ||
    die "the engine refuses the Mac file it was just given: $(cat "$work/verified-mac")"
  printf '%s\n' "ok: signed by $signer" "version $ver" "build $stamp" "issued $issued" "expires $expires" "files_host github" \
    "engine $mac_engine_sha $mac_engine_size $base/$mac_engine" \
    "desktop $zip_sha $zip_size https://github.com/KarrixLee/nomo/releases/download/$tag/$zip_name" >"$work/expected-mac"
  diff -u "$work/expected-mac" "$work/verified-mac" >&2 || die "the engine reads the Mac file differently from what was signed (diff above)"
  [ "$(shasum -a 256 "$mac_signed" | cut -d' ' -f1)" = "$mac_signed_sha" ] || die "the Mac file changed after it was signed"
fi
say "9. signed by $signer; the engine's own parser reads back every field, and the file is the one signed"

# 10. Into nomo-site (deployed by the owner, never here): a temporary file in the same folder, then a rename.
mkdir -p "$(dirname "$out")"
next=$(mktemp "$(dirname "$out")/.windows-x86_64.signed.XXXXXX")
cp "$signed" "$next"
chmod 644 "$next"
mv -f "$next" "$out"
say "10. wrote $out ($signed_sha)"
if [ -n "$mac" ]; then
  next=$(mktemp "$(dirname "$mac_out")/.macos-universal.signed.XXXXXX")
  cp "$mac_signed" "$next"
  chmod 644 "$next"
  mv -f "$next" "$mac_out"
  say "10. wrote $mac_out ($mac_signed_sha)"
fi

cat <<EOF

Next, in this order (RELEASE.md, "Self-update file"). Where it says windows-x86_64.signed, do the same for
macos-universal.signed when step 10 wrote it.
  a. Deploy nomo.gg with it: in $site, commit website/update/v1/windows-x86_64.signed ("update: signed $tag")
     and get it into nomo-site main as that repo asks (a PR), then on its clean main:
     git pull && bun run build && bun run check && bun run deploy
  b. The GitHub copy (the fallback URL): a PR into KarrixLee/nomo main that adds update/v1/windows-x86_64.signed,
     a byte copy of $out (main takes changes only by PR). Merge it when green.
  c. When both are live, check that each URL serves exactly this file:
       for u in https://nomo.gg/update/v1/windows-x86_64.signed \\
                https://raw.githubusercontent.com/KarrixLee/nomo/main/update/v1/windows-x86_64.signed; do
         curl -fsS "\$u" | cmp - "$out" && echo "same: \$u"
       done
     Each must print "same". Then, on a Windows PC with an older Nomo Desktop: nomo update --check offers $ver.
EOF
