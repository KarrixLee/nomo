#!/usr/bin/env bash
# sign-update.sh <version> — the owner signs Nomo Desktop's self-update file for a PUBLISHED release
# (NOM-368 H2). Run it on the owner's Mac at go-live, after the release is merged into main (a merge commit),
# tag v<version> is signed and pushed, and nomo-ai@<version> is on npm (RELEASE.md, "Self-update file").
#
# Before anything is signed it checks, and stops at the first failure:
#   1. tag v<version> is the one on the remote, annotated, and its signature verifies against the owner's
#      allowed_signers (kept in ~/.nomo-release-keys, not in this repo, so a repo write cannot change it);
#   2. the tag's commit is on the remote's main;
#   3. the tag's plugin/bin/ is exactly the tree of the release workflow's commit "release: engine binaries for
#      <version>" (github-actions[bot]) in the tag's history: nobody changed a binary after CI committed it;
#   4. the tag's SHA256SUMS equals the one inside the published npm tarball (fetched from the registry), and
#      each Windows file's SHA-256 is its SHA256SUMS line;
#   5. plugin/bin/BUILD_STAMP is the stamp of the tag's engine/ source (tools/source-stamp.pl) and both Windows
#      files carry it.
# Then it prints the hashes, sizes and stamp, writes the JSON, signs it with `update-key sign` (Touch ID),
# opens the result with the ENGINE'S OWN parser (`nomo update --verify-file`, a developer's build of the tag's
# engine/, the parser installed copies run) and compares every field, and only then writes
# <nomo-site>/website/update/v1/windows-x86_64.signed. It prints the steps that follow (deploy, the PR into
# main, re-fetch and verify).
#
# It writes nothing to any server: git fetch, git ls-remote and one HTTPS download from the npm registry are
# its only network calls. It refuses a checkout with any change or untracked file.
#
# Environment (all optional):
#   NOMO_RELEASE_KEYS   the owner's folder (default ~/.nomo-release-keys): update-key, update-main.se, allowed_signers
#   NOMO_SITE_DIR       the nomo-site checkout (default ~/nomo-site)
#   NOMO_REMOTE         the remote (default origin)
#   CARGO_TARGET_DIR    where the verifier is built (default a temporary folder: a slow first build)
#   NOMO_NPM_TARBALL    a local tarball in place of the registry download (this script's own test)
#   NOMO_SIGN_TEST_KEY  this script's own test only: sign with that PEM key (`update-key sign-backup`) and expect
#                       the engine to name the developer test key; needs NOMO_SITE_DIR. Release builds never trust it.
set -euo pipefail

die() { echo "sign-update: $*" >&2; exit 1; }
say() { echo "sign-update: $*"; }

[ "$#" -eq 1 ] || die "usage: tools/sign-update.sh <version>   (e.g. 2.5.9)"
ver=$1
[[ $ver =~ ^(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})$ ]] || die "'$ver' is not a plain x.y.z version"
tag="v$ver"
repo=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo"
[ -z "$(git status --porcelain)" ] || die "the checkout has changes or untracked files; run it from a clean checkout"

keys=${NOMO_RELEASE_KEYS:-$HOME/.nomo-release-keys}
signers="$keys/allowed_signers"
tool="$keys/update-key"
remote=${NOMO_REMOTE:-origin}
if [ -n "${NOMO_SIGN_TEST_KEY:-}" ]; then
  [ -n "${NOMO_SITE_DIR:-}" ] || die "NOMO_SIGN_TEST_KEY needs NOMO_SITE_DIR (a scratch folder, never the real site)"
  key=$NOMO_SIGN_TEST_KEY signer=dev-test
else
  key="$keys/update-main.se" signer=main
fi
site=${NOMO_SITE_DIR:-$HOME/nomo-site}
out="$site/website/update/v1/windows-x86_64.signed"
[ -s "$signers" ] || die "no $signers (the tag-signing key's public line; RELEASE.md, Self-update keys)"
[ -x "$tool" ] || die "no $tool (build it from tools/update-key/main.swift; RELEASE.md, Self-update keys)"
[ -s "$key" ] || die "no signing key $key"
[ -d "$site/website" ] || die "no $site/website: set NOMO_SITE_DIR to the nomo-site checkout"
for program in git perl shasum curl tar cargo ssh-keygen; do
  command -v "$program" >/dev/null || die "$program is not installed"
done

work=$(mktemp -d "${TMPDIR:-/tmp}/nomo-sign-update.XXXXXX")
trap 'rm -rf "$work"' EXIT

# 1. The tag: the remote's, annotated, signed by the owner. ssh-keygen verifies (repo config may name
#    1Password's op-ssh-sign as the program, which signs but is not needed to verify).
git fetch --quiet --no-tags "$remote" "+refs/heads/main:refs/remotes/$remote/main" "refs/tags/$tag:refs/tags/$tag" ||
  die "could not fetch main and $tag from $remote (is the tag pushed? a local $tag that differs from the remote's also stops here)"
remote_tag=$(git ls-remote "$remote" "refs/tags/$tag" | cut -f1)
[ "$remote_tag" = "$(git rev-parse "refs/tags/$tag")" ] || die "$tag here is not $remote's $tag"
[ "$(git cat-file -t "refs/tags/$tag")" = tag ] || die "$tag is not an annotated tag"
git -c gpg.ssh.allowedSignersFile="$signers" -c gpg.ssh.program=ssh-keygen verify-tag "refs/tags/$tag" ||
  die "$tag's signature does not verify against $signers"
commit=$(git rev-parse "refs/tags/$tag^{commit}")
say "1. $tag ($(printf %.12s "$commit")) is $remote's, and its signature verifies"

# 2. On main: only a published release is signed.
git merge-base --is-ancestor "$commit" "refs/remotes/$remote/main" || die "$tag is not on $remote/main"
say "2. $tag is on $remote/main"

# 3. The binaries are the release workflow's (its commit job's identity and subject, release.yml).
ci=$(git log -1 -F --format=%H --author='github-actions[bot] <41898282+github-actions[bot]@users.noreply.github.com>' \
  --grep="release: engine binaries for $ver (" "$commit")
[ -n "$ci" ] || die "no \"release: engine binaries for $ver\" commit by github-actions[bot] in $tag's history"
[ "$(git rev-parse "$commit:plugin/bin")" = "$(git rev-parse "$ci:plugin/bin")" ] ||
  die "$tag's plugin/bin is not the tree the release workflow committed ($(printf %.12s "$ci")): a binary changed after CI"
say "3. $tag's plugin/bin is the release workflow's commit $(printf %.12s "$ci")"

# 4. The npm package's SHA256SUMS (bin/nomo-ai.mjs checks downloads against it) is the tag's.
git show "$commit:plugin/bin/SHA256SUMS" >"$work/SHA256SUMS"
tarball=${NOMO_NPM_TARBALL:-}
if [ -z "$tarball" ]; then
  tarball="$work/npm.tgz"
  curl -fsSL --proto '=https' --tlsv1.2 --max-time 120 -o "$tarball" "https://registry.npmjs.org/nomo-ai/-/nomo-ai-$ver.tgz" ||
    die "could not download nomo-ai@$ver from the npm registry (published yet?)"
fi
tar -xzOf "$tarball" package/plugin/bin/SHA256SUMS >"$work/SHA256SUMS.npm" 2>/dev/null ||
  die "the npm tarball has no package/plugin/bin/SHA256SUMS"
cmp -s "$work/SHA256SUMS" "$work/SHA256SUMS.npm" || die "the npm package's SHA256SUMS differs from $tag's"
engine_name=nomo-windows-x86_64.exe
desktop_name=nomo-desktop-windows-x86_64.exe
for name in "$engine_name" "$desktop_name"; do
  listed=$(awk -v f="$name" '{ n = $2; sub(/^\*/, "", n) } n == f { print $1 }' "$work/SHA256SUMS")
  [[ $listed =~ ^[0-9a-f]{64}$ ]] || die "SHA256SUMS has no single line for $name"
  git cat-file blob "$commit:plugin/bin/$name" >"$work/$name"
  [ "$(shasum -a 256 "$work/$name" | cut -d' ' -f1)" = "$listed" ] || die "$name at $tag does not match its SHA256SUMS line"
done
say "4. the npm package's SHA256SUMS is $tag's, and both Windows files match it"

# 5. The build stamp: the tag's engine/ source, and both Windows files carry it.
stamp=$(git show "$commit:plugin/bin/BUILD_STAMP")
[[ $stamp =~ ^[0-9a-z]{1,16}$ ]] || die "plugin/bin/BUILD_STAMP at $tag is not a build stamp: '$stamp'"
mkdir "$work/src"
# The whole tree but the binaries: the engine also compiles in files from plugin/ and the repo root.
git archive "$commit" -- . ':(exclude)plugin/bin' | tar -x -C "$work/src"
source_stamp=$(perl "$work/src/tools/source-stamp.pl" "$work/src/engine")
[ "$stamp" = "$source_stamp" ] || die "BUILD_STAMP says '$stamp', $tag's engine/ stamps '$source_stamp'"
for name in "$engine_name" "$desktop_name"; do
  LC_ALL=C grep -a -F -q -- "$stamp" "$work/$name" || die "$name does not carry the stamp '$stamp'"
done
say "5. BUILD_STAMP '$stamp' is $tag's engine/ source, and both Windows files carry it"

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

# The verifier, built before Touch ID is asked: a developer's build of the TAG's engine/ (the parser the
# installed copies run), whatever this checkout holds.
say "building the verifier from $tag's engine/ (a developer's build; minutes on a cold target folder)"
target=${CARGO_TARGET_DIR:-$work/target}
(cd "$work/src/engine" && NOMO_DEV_BUILD=1 CARGO_TARGET_DIR="$target" cargo build --locked --quiet --bin nomo) ||
  die "the verifier did not build"
verifier="$target/debug/nomo"

# 6. The JSON, exactly as the engine requires it (update_manifest.rs): whole-second UTC times, 180 days valid.
issued=$(perl -MPOSIX -e 'print strftime("%Y-%m-%dT%H:%M:%SZ", gmtime(time))')
expires=$(perl -MPOSIX -e 'print strftime("%Y-%m-%dT%H:%M:%SZ", gmtime(time + 180 * 86400))')
printf '{"schema":1,"product":"nomo-desktop-windows-x86_64","version":"%s","build":"%s","issued":"%s","expires":"%s","files_host":"github","engine":{"sha256":"%s","size":%s},"desktop":{"sha256":"%s","size":%s}}' \
  "$ver" "$stamp" "$issued" "$expires" "$engine_sha" "$engine_size" "$desktop_sha" "$desktop_size" >"$work/update.json"
signed="$work/windows-x86_64.signed"
if [ "$signer" = main ]; then
  say "Touch ID asks now: this is the signing command you just started (cancel any other prompt)"
  "$tool" sign "$key" "$work/update.json" "$signed"
else
  "$tool" sign-backup "$work/update.json" "$signed" <"$key"
fi

# The engine's own reading, field by field (a private state folder: nothing of the owner's is touched).
mkdir -m 700 "$work/state" "$work/home"
NOMO_CC_DIR="$work/state" HOME="$work/home" "$verifier" update --verify-file "$signed" >"$work/verified" ||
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
say "6. signed by $signer; the engine's own parser reads back every field"

# 7. Into nomo-site (deployed by the owner, never here).
mkdir -p "$(dirname "$out")"
cp "$signed" "$out.tmp"
mv "$out.tmp" "$out"
say "7. wrote $out ($(shasum -a 256 "$out" | cut -d' ' -f1))"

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
