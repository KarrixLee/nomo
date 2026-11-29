#!/bin/sh
# Release build of the engine with no builder paths inside the binary (review N2, NOM-227).
#
# Panic locations and debug strings embed source paths; without remapping they would carry the
# builder's home directory and checkout path into every shipped binary. `trim-paths` is not stable yet,
# so the prefixes are remapped explicitly: the cargo registry becomes `cargo/` and the checkout `nomo/`.
# Usage: engine/build-release.sh [extra cargo args, e.g. --target x86_64-apple-darwin]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$cargo_home=cargo --remap-path-prefix=$rustup_home=rustup --remap-path-prefix=$repo=nomo"
cd "$here"
exec cargo build --release "$@"
