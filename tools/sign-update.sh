#!/usr/bin/env bash
# sign-update.sh <version> — the owner signs Nomo Desktop's self-update file for a PUBLISHED release
# (NOM-368 H2). Run it on the owner's Mac at go-live, from a clean checkout AT the tag (`git checkout v<version>`),
# after the release is merged into main (a merge commit), tag v<version> is signed and pushed, and
# nomo-ai@<version> is on npm (RELEASE.md, "Self-update file").
#
# Before anything is signed it checks, and stops at the first failure:
#   1. tag v<version> is the remote's, an annotated tag object named v<version> whose signature is an SSH one
#      that verifies against the owner's allowed_signers (kept in ~/.nomo-release-keys, not in this repo, so a
#      repo write cannot change it; gpg and gpgsm are switched off, so an OpenPGP or X.509 signature never counts);
#   2. this checkout is clean and its HEAD is the tag's commit (so this script, and everything below it, is the
#      code the owner's tag vouches for), and package.json, plugin.json and engine/Cargo.toml say <version>;
#   3. the tag's commit is on the remote's main;
#   4. the tag's plugin/bin/ is the tree of the newest commit in the tag's history whose author is the text
#      "github-actions[bot]" with subject "release: engine binaries for <version> (". That text is free: anyone
#      with push access can write it. This proves only that no LATER commit changed plugin/bin. What ties the
#      binaries to the release workflow is the next check;
#   5. both Windows files carry a build provenance attestation (release.yml, Sigstore-signed) made by
#      KarrixLee/nomo's .github/workflows/release.yml on refs/heads/release/<version>, building the commit just
#      before that binary commit, on a GitHub-hosted runner (`gh attestation verify`);
#   6. the tag's SHA256SUMS equals the one inside the published npm tarball (fetched from the registry), and each
#      Windows file's SHA-256 is its SHA256SUMS line;
#   7. plugin/bin/BUILD_STAMP is the stamp of this checkout's engine/ source (tools/source-stamp.pl) and both
#      Windows files carry it.
# Then it prints the hashes, sizes and stamp, writes the JSON from those checked values only, and signs it with
# `update-key sign` (Touch ID). The signed file's SHA-256 is kept in memory. ONLY THEN does any code from the
# tag's engine/ run: a developer's build of it (build scripts, proc macros, its cargo config), inside
# sandbox-exec with writes denied to ~/.nomo-release-keys, the nomo-site checkout, this checkout and the signed
# file. That build opens the signed file with the ENGINE'S OWN parser (`nomo update --verify-file`, what
# installed copies run) and every field is compared. The file's SHA-256 is checked again, and only then is it
# written to <nomo-site>/website/update/v1/windows-x86_64.signed. Last, it prints what follows (deploy, the PR
# into main, re-fetch and verify).
#
# It writes nothing to any server: git fetch, git ls-remote, gh's attestation lookup and one HTTPS download
# from the npm registry are its only network calls, plus whatever the sandboxed cargo build fetches.
#
# Environment (all optional):
#   NOMO_RELEASE_KEYS   the owner's folder (default ~/.nomo-release-keys): update-key, update-key.sha256 (written
#                       right after building it), update-main.se, allowed_signers
#   NOMO_SITE_DIR       the nomo-site checkout (default ~/nomo-site)
#   NOMO_REMOTE         the remote (default origin)
#   CARGO_TARGET_DIR    where the verifier is built (default a temporary folder: a slow first build)
#   NOMO_SIGN_TEST_KEY  this script's own test only: sign with that PEM key (`update-key sign-backup`) and expect
#                       the engine to name the developer test key; needs NOMO_SITE_DIR. Release builds never trust it.
#   NOMO_NPM_TARBALL    with NOMO_SIGN_TEST_KEY only: a local tarball in place of the registry download.
set -euo pipefail

die() { echo "sign-update: $*" >&2; exit 1; }
say() { echo "sign-update: $*"; }

[ "$#" -eq 1 ] || die "usage: tools/sign-update.sh <version>   (e.g. 2.5.9), from a clean checkout at tag v<version>"
ver=$1
[[ $ver =~ ^(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})$ ]] || die "'$ver' is not a plain x.y.z version"
tag="v$ver"
repo=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$repo"
[ -z "$(git status --porcelain)" ] || die "the checkout has changes or untracked files; run it from a clean checkout at $tag"

keys=${NOMO_RELEASE_KEYS:-$HOME/.nomo-release-keys}
signers="$keys/allowed_signers"
tool="$keys/update-key"
remote=${NOMO_REMOTE:-origin}
tarball=
if [ -n "${NOMO_SIGN_TEST_KEY:-}" ]; then
  [ -n "${NOMO_SITE_DIR:-}" ] || die "NOMO_SIGN_TEST_KEY needs NOMO_SITE_DIR (a scratch folder, never the real site)"
  key=$NOMO_SIGN_TEST_KEY signer=dev-test tarball=${NOMO_NPM_TARBALL:-}
else
  key="$keys/update-main.se" signer=main
fi
site=${NOMO_SITE_DIR:-$HOME/nomo-site}
[ -s "$signers" ] || die "no $signers (the tag-signing key's public line; RELEASE.md, Self-update keys)"
[ -x "$tool" ] || die "no $tool (build it from tools/update-key/main.swift; RELEASE.md, Self-update keys)"
[ -s "$key" ] || die "no signing key $key"
[ -d "$site/website" ] || die "no $site/website: set NOMO_SITE_DIR to the nomo-site checkout"
for program in git perl shasum curl tar cargo ssh-keygen gh sandbox-exec; do
  command -v "$program" >/dev/null || die "$program is not installed"
done
# The signing tool, as built: its SHA-256 was written beside it right after `swiftc` (RELEASE.md). The pin
# lives in the same folder, so it catches a swapped binary, not someone who rewrites both.
pinned=$(cut -d' ' -f1 "$tool.sha256" 2>/dev/null || true)
[ -n "$pinned" ] || die "no $tool.sha256: right after building update-key, run: shasum -a 256 $tool > $tool.sha256"
[ "$(shasum -a 256 "$tool" | cut -d' ' -f1)" = "$pinned" ] || die "$tool is not the binary pinned in $tool.sha256"
keys=$(cd "$keys" && pwd -P)
site=$(cd "$site" && pwd -P)
out="$site/website/update/v1/windows-x86_64.signed"

work=$(mktemp -d "${TMPDIR:-/tmp}/nomo-sign-update.XXXXXX")
work=$(cd "$work" && pwd -P)
trap 'rm -rf "$work"' EXIT
for path in "$keys" "$site" "$repo" "$work"; do
  case "$path" in *[\"\\]*) die "a path with a quote or backslash cannot go into the sandbox profile: $path" ;; esac
done

# 1. The tag: the remote's, an annotated tag object named $tag, signed with SSH by the owner. One object id,
#    pinned here and used for every later read. Only ssh-keygen may verify: gpg and gpgsm are `false`, so git
#    cannot accept an OpenPGP or X.509 signature that ignores allowed_signers. The LAST signature header in the
#    object is the one git uses, so that is the one that must be SSH.
git fetch --quiet --no-tags "$remote" "+refs/heads/main:refs/remotes/$remote/main" "refs/tags/$tag:refs/tags/$tag" ||
  die "could not fetch main and $tag from $remote (is the tag pushed? a local $tag that differs from the remote's also stops here)"
tag_oid=$(git rev-parse --verify --quiet "refs/tags/$tag") || die "no tag $tag"
remote_oid=$(git ls-remote "$remote" "refs/tags/$tag" | awk -v r="refs/tags/$tag" '$2 == r { print $1 }')
[ "$remote_oid" = "$tag_oid" ] || die "$tag here is not $remote's $tag"
[ "$(git cat-file -t "$tag_oid")" = tag ] || die "$tag is not an annotated tag"
git cat-file tag "$tag_oid" >"$work/tag-object"
commit=$(git rev-parse --verify --quiet "$tag_oid^{commit}") || die "$tag does not point at a commit"
header() { sed -n "/^\$/q; s/^$1 //p" "$work/tag-object"; }
[ "$(header object)" = "$commit" ] && [ "$(header type)" = commit ] || die "$tag's object is not a commit"
[ "$(header tag)" = "$tag" ] || die "the tag object pushed as $tag is named '$(header tag)'"
[ "$(awk '/^-----BEGIN / { last = $0 } END { print last }' "$work/tag-object")" = "-----BEGIN SSH SIGNATURE-----" ] ||
  die "$tag is not signed with an SSH key"
git -c gpg.ssh.allowedSignersFile="$signers" -c gpg.ssh.program=ssh-keygen \
  -c gpg.program=false -c gpg.openpgp.program=false -c gpg.x509.program=false verify-tag "$tag_oid" ||
  die "$tag's signature does not verify against $signers"
say "1. $tag ($(printf %.12s "$commit")) is $remote's, and its SSH signature verifies against $signers"

# 2. This checkout is the tag: the script running now, source-stamp.pl and the engine below are what the
#    owner's tag vouches for. The version is the tag's everywhere.
[ "$(git rev-parse HEAD)" = "$commit" ] || die "HEAD is not $tag: run it from a clean checkout at the tag (git checkout $tag)"
json_version() { sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([^"]*\)".*/\1/p' "$1" | head -n 1; }
[ "$(json_version package.json)" = "$ver" ] || die "package.json says version '$(json_version package.json)', not $ver"
[ "$(json_version plugin/.claude-plugin/plugin.json)" = "$ver" ] || die "plugin.json says version '$(json_version plugin/.claude-plugin/plugin.json)', not $ver"
cargo_version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' engine/Cargo.toml | head -n 1)
[ "$cargo_version" = "$ver" ] || die "engine/Cargo.toml says version '$cargo_version', not $ver"
say "2. HEAD is $tag, the checkout is clean, and package.json, plugin.json and engine/Cargo.toml say $ver"

# 3. On main: only a published release is signed.
git merge-base --is-ancestor "$commit" "refs/remotes/$remote/main" || die "$tag is not on $remote/main"
say "3. $tag is on $remote/main"

# 4. No commit after the binary commit changed plugin/bin (the author and subject are free text; step 5 is the
#    tie to the release workflow).
ci=$(git log -1 -F --format=%H --author='github-actions[bot] <41898282+github-actions[bot]@users.noreply.github.com>' \
  --grep="release: engine binaries for $ver (" "$commit")
[ -n "$ci" ] || die "no \"release: engine binaries for $ver\" commit by github-actions[bot] in $tag's history"
[ "$(git rev-parse "$commit:plugin/bin")" = "$(git rev-parse "$ci:plugin/bin")" ] ||
  die "$tag's plugin/bin is not the tree of the binary commit $(printf %.12s "$ci"): a binary changed after it"
built=$(git rev-parse "$ci^")
say "4. $tag's plugin/bin is the binary commit $(printf %.12s "$ci")'s (built from $(printf %.12s "$built"))"

engine_name=nomo-windows-x86_64.exe
desktop_name=nomo-desktop-windows-x86_64.exe
for name in "$engine_name" "$desktop_name"; do
  git cat-file blob "$commit:plugin/bin/$name" >"$work/$name"
done

# 5. Made by the release workflow: the build provenance attestation release.yml's commit job signs.
for name in "$engine_name" "$desktop_name"; do
  gh attestation verify "$work/$name" --repo KarrixLee/nomo \
    --signer-workflow KarrixLee/nomo/.github/workflows/release.yml \
    --source-ref "refs/heads/release/$ver" --source-digest "$built" --deny-self-hosted-runners >"$work/attestation" 2>&1 ||
    die "$name has no build provenance attestation from release.yml on release/$ver at $(printf %.12s "$built"): $(cat "$work/attestation")"
done
say "5. both Windows files carry release.yml's build provenance attestation (release/$ver, $(printf %.12s "$built"))"

# 6. The npm package's SHA256SUMS (bin/nomo-ai.mjs checks downloads against it) is the tag's.
git show "$commit:plugin/bin/SHA256SUMS" >"$work/SHA256SUMS"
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

# 7. The build stamp: this checkout's engine/ (the tag's), by this checkout's source-stamp.pl. The stamp covers
#    engine/src, Cargo.toml, Cargo.lock, build.rs and rust-toolchain.toml only. Files the engine also compiles in
#    from plugin/ and the repo root (skill texts, hooks.json) and engine/.cargo/config.toml are NOT in it; for
#    those the tie is step 5 (the attestation names the commit the binaries were built from) and main's
#    shipped-binaries check (engine/, the toolchain and plugin.json unchanged since the binary commit).
stamp=$(git show "$commit:plugin/bin/BUILD_STAMP")
[[ $stamp =~ ^[0-9a-z]{1,16}$ ]] || die "plugin/bin/BUILD_STAMP at $tag is not a build stamp: '$stamp'"
source_stamp=$(perl tools/source-stamp.pl engine)
[ "$stamp" = "$source_stamp" ] || die "BUILD_STAMP says '$stamp', $tag's engine/ stamps '$source_stamp'"
for name in "$engine_name" "$desktop_name"; do
  LC_ALL=C grep -a -F -q -- "$stamp" "$work/$name" || die "$name does not carry the stamp '$stamp'"
done
say "7. BUILD_STAMP '$stamp' is $tag's engine/ source, and both Windows files carry it"

engine_sha=$(shasum -a 256 "$work/$engine_name" | cut -d' ' -f1)
desktop_sha=$(shasum -a 256 "$work/$desktop_name" | cut -d' ' -f1)
engine_size=$(wc -c <"$work/$engine_name" | tr -d ' ')
desktop_size=$(wc -c <"$work/$desktop_name" | tr -d ' ')
echo
echo "  version  $ver"
echo "  build    $stamp"
echo "  engine   $engine_name  $engine_size bytes  sha256 $engine_sha"
echo "  desktop  $desktop_name  $desktop_size bytes  sha256 $desktop_sha"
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
say "8. signed ($signed_sha). From here on, any Touch ID or 1Password prompt is NOT this script: cancel it"

# 9. The engine's own reading. The tag's engine/ is built and run only inside this sandbox: no writes to the
#    keys, the site, this checkout or the signed file (reads and the network stay open for cargo).
sandboxed() {
  sandbox-exec -p "(version 1)
(allow default)
(deny file-write* (subpath \"$keys\") (subpath \"$site\") (subpath \"$repo\") (subpath \"$work/signed\"))" \
    env -u SSH_AUTH_SOCK "$@"
}
# sandbox-exec's man page calls it deprecated, yet macOS 27 still enforces it. Fail closed if a later macOS
# stops doing so: a write the profile denies must fail before the tag's code runs under it.
if sandboxed /usr/bin/touch "$work/signed/.probe" 2>/dev/null || [ -e "$work/signed/.probe" ]; then
  die "sandbox-exec did not stop a denied write; not running $tag's code without it"
fi
say "building the verifier from $tag's engine/ in a sandbox (a developer's build; minutes on a cold target folder)"
mkdir "$work/src" "$work/state" "$work/home"
chmod 700 "$work/state" "$work/home"
git archive "$commit" -- . ':(exclude)plugin/bin' | tar -x -C "$work/src"
target=${CARGO_TARGET_DIR:-$work/target}
(cd "$work/src/engine" && sandboxed env NOMO_DEV_BUILD=1 CARGO_TARGET_DIR="$target" cargo build --locked --quiet --bin nomo) ||
  die "the verifier did not build"
# Its own copy at once: the target folder may be shared with other builds.
cp "$target/debug/nomo" "$work/verifier"
sandboxed env NOMO_CC_DIR="$work/state" HOME="$work/home" "$work/verifier" update --verify-file "$signed" >"$work/verified" ||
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
say "9. signed by $signer; the engine's own parser reads back every field, and the file is the one signed"

# 10. Into nomo-site (deployed by the owner, never here): a temporary file in the same folder, then a rename.
mkdir -p "$(dirname "$out")"
next=$(mktemp "$(dirname "$out")/.windows-x86_64.signed.XXXXXX")
cp "$signed" "$next"
chmod 644 "$next"
mv -f "$next" "$out"
say "10. wrote $out ($signed_sha)"

cat <<EOF

Next, in this order (RELEASE.md, "Self-update file"):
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
