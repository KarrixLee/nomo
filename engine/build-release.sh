#!/bin/sh
# Release build of the engine with no builder paths inside the binary (review N2, NOM-227).
#
# Panic locations and debug strings embed source paths; without remapping they would carry the
# builder's home directory and checkout path into every shipped binary. `trim-paths` is not stable yet,
# so the prefixes are remapped explicitly: the cargo registry becomes `cargo/` and the checkout `nomo/`.
# Every release build goes through here (tools/dev-bin.sh, tools/sign-macos.sh, the release workflow),
# and it runs cargo FROM engine/, so engine/.cargo/config.toml applies (SQLite flags, macOS 12 floor).
#
# The plugin version: engine/VERSION is written from plugin/.claude-plugin/plugin.json for this build when
# it is not there already, and removed afterwards (`cargo test` builds without it; its vectors pin the
# unbundled 0.0.0-dev), so the binary reports the same PLUGIN_VERSION as the manifests (plan 5.4).
# Usage: engine/build-release.sh [extra cargo args, e.g. --locked --target x86_64-apple-darwin]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
if [ ! -f "$here/VERSION" ]; then
  version=$(sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([0-9.]*\)".*/\1/p' "$repo/plugin/.claude-plugin/plugin.json" | head -n 1)
  [ -n "$version" ] || { echo "build-release: no version in plugin/.claude-plugin/plugin.json" >&2; exit 1; }
  printf '%s\n' "$version" >"$here/VERSION"
  trap 'rm -f "$here/VERSION"' EXIT
fi
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$cargo_home=cargo --remap-path-prefix=$rustup_home=rustup --remap-path-prefix=$repo=nomo"
cd "$here"
cargo build --release "$@"
