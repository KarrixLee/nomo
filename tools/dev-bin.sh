#!/bin/sh
# Build the engine and put it where plugin/scripts/run.sh and the behaviour suite look for it:
# plugin/bin/nomo-<platform> (plan 4.4). Development only: plugin/bin/ is git-ignored and
# release binaries are built by CI.
#
#   tools/dev-bin.sh            release profile (what users get)
#   tools/dev-bin.sh --debug    debug profile (faster to build)
#
# engine/VERSION is written from plugin/.claude-plugin/plugin.json for the build, so the binary reports the
# plugin's PLUGIN_VERSION (x-cc-version, pluginVersion, the pidfile), and removed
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
# (Windows: JSON writes the path's backslashes doubled; Git Bash takes forward slashes.)
target_dir=$(cd "$repo/engine" && cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' | sed 's|\\\\|/|g')
exe=
case "$(uname -s)" in
  Darwin) name=nomo-darwin ;;
  MINGW* | MSYS* | CYGWIN*) name=nomo-windows-x86_64.exe exe=.exe ;; # Git Bash on Windows (NOM-320)
  *) name="nomo-linux-$(uname -m)" ;;
esac
mkdir -p "$repo/plugin/bin"
cp "$target_dir/$profile/nomo$exe" "$repo/plugin/bin/$name.tmp"
mv "$repo/plugin/bin/$name.tmp" "$repo/plugin/bin/$name"
# Claude Code's hook launcher pair (NOM-333), as the release workflow ships it: plugin/hooks/hooks.json runs
# bin/nomo-hook, which is engine/nomo-hook.sh on macOS and Linux and the engine itself on Windows.
cp "$repo/engine/nomo-hook.sh" "$repo/plugin/bin/nomo-hook.tmp"
chmod 755 "$repo/plugin/bin/nomo-hook.tmp"
mv "$repo/plugin/bin/nomo-hook.tmp" "$repo/plugin/bin/nomo-hook"
if [ -n "$exe" ]; then
  cp "$repo/plugin/bin/$name" "$repo/plugin/bin/nomo-hook.exe.tmp"
  mv "$repo/plugin/bin/nomo-hook.exe.tmp" "$repo/plugin/bin/nomo-hook.exe"
fi
echo "dev-bin: plugin/bin/$name ($profile, $version) and its hook launcher"
