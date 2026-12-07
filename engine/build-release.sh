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
# It never sets NOMO_DEV_BUILD (engine/build.rs); tools/dev-bin.sh exports it around this script for a
# developer's build, and the release workflow builds with it unset and checks `nomo --dev-build` exits 1.
# NOMO_CARGO_BUILD picks the cargo subcommand (default `build`; the release workflow's Linux builds use
# `zigbuild`, cargo-zigbuild, for static musl files).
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
# build.rs watches VERSION only while it exists; NOMO_VERSION tells cargo it appeared (or changed).
NOMO_VERSION=$(sed -n '1p' "$here/VERSION" | tr -d '[:space:]')
export NOMO_VERSION
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
extra=
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*)
    # Windows under Git Bash (NOM-320): rustc sees C:\... paths, so the prefixes are remapped in that
    # spelling. The C runtime is linked in (crt-static): the exe needs no Visual C++ Redistributable.
    # C code (aws-lc) is compiled by cl.exe, which --remap-path-prefix never reaches and which has no
    # -ffile-prefix-map: /d1trimfile cuts the registry prefix off every __FILE__, in both the long and
    # the 8.3 spelling (cl sees both on the runner).
    src="$cargo_home/registry/src"
    trim="/d1trimfile:$(cygpath -w "$src")\\"
    # The 8.3 spelling only where the volume makes short names (cygpath -d fails where it does not).
    if short=$(cygpath -d "$src" 2>/dev/null); then trim="$trim /d1trimfile:$short\\"; fi
    CFLAGS_x86_64_pc_windows_msvc="${CFLAGS_x86_64_pc_windows_msvc:-} $trim"
    export CFLAGS_x86_64_pc_windows_msvc
    cargo_home=$(cygpath -w "$cargo_home") rustup_home=$(cygpath -w "$rustup_home") repo=$(cygpath -w "$repo")
    extra="-C target-feature=+crt-static"
    ;;
esac
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$cargo_home=cargo --remap-path-prefix=$rustup_home=rustup --remap-path-prefix=$repo=nomo $extra"
cd "$here"
cargo "${NOMO_CARGO_BUILD:-build}" --release "$@"
