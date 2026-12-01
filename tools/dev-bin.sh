#!/bin/sh
# Build the engine and put it where plugin/scripts/run.sh (and the behaviour suite's NOMO_ENGINE=rust)
# looks for it: plugin/bin/nomo-<platform> (plan 4.4). Development only: plugin/bin/ is git-ignored and
# release binaries are built by CI.
#
#   tools/dev-bin.sh            release profile (what users get; what bench-hook measures)
#   tools/dev-bin.sh --debug    debug profile (faster to build)
#
# engine/VERSION is written from plugin/.claude-plugin/plugin.json for the build, so the binary reports the
# same PLUGIN_VERSION the TypeScript build does (x-cc-version, pluginVersion, the pidfile), and removed
# after it: `cargo test` builds without it and its vectors pin the unbundled `0.0.0-dev`.
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)
version=$(sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([0-9.]*\)".*/\1/p' "$repo/plugin/.claude-plugin/plugin.json" | head -n 1)
[ -n "$version" ] || { echo "dev-bin: no version in plugin.json" >&2; exit 1; }
printf '%s\n' "$version" > "$repo/engine/VERSION"
export NOMO_VERSION="$version" # engine/build.rs: VERSION is watched only while it exists; this says it does
trap 'rm -f "$repo/engine/VERSION"' EXIT
profile=release
[ "${1:-}" = "--debug" ] && profile=debug
# A developer's build (engine/build.rs): it never rewrites the real hook shim when run by hand from this
# checkout, unless NOMO_DEV_UPKEEP=1 (the behaviour suite's sandboxes). Release builds never set it.
export NOMO_DEV_BUILD=1
if [ "$profile" = release ]; then
  "$repo/engine/build-release.sh"
else
  (cd "$repo/engine" && cargo build)
fi
target_dir=$(cd "$repo/engine" && cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
case "$(uname -s)" in
  Darwin) name=nomo-darwin ;;
  *) name="nomo-linux-$(uname -m)" ;;
esac
mkdir -p "$repo/plugin/bin"
cp "$target_dir/$profile/nomo" "$repo/plugin/bin/$name.tmp"
mv "$repo/plugin/bin/$name.tmp" "$repo/plugin/bin/$name"
echo "dev-bin: plugin/bin/$name ($profile, $version)"
