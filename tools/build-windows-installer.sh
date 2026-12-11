#!/usr/bin/env bash
# Builds Nomo Desktop's Windows installer (NOM-341) from the two release files with Inno Setup's compiler
# (installer/windows/nomo-desktop.iss), on Windows under Git Bash: release-build.yml's windows job.
#
#   tools/build-windows-installer.sh <nomo-windows-x86_64.exe> <nomo-desktop-windows-x86_64.exe> <out dir>
#
# Writes <out dir>/Nomo-Desktop-Setup-<version>.exe. The two files' SHA-256s are baked into the installer, and the
# engine checks each copy against them inside the install folder. The plugin copy for first launch is the plugin as
# git has it at HEAD, without bin/ (as tools/sign-macos.sh puts it in the Mac app). ISCC: $ISCC, else Inno Setup 6's
# default place (preinstalled on GitHub's Windows runners). The .iss refuses anything older than 6.3 and has ISCC
# print the version it is ("Inno Setup 6.x.y").
set -euo pipefail
[ $# -eq 3 ] || { echo "usage: $0 <engine.exe> <nomo-desktop.exe> <out dir>" >&2; exit 2; }
engine=$1 desktop=$2 out=$3
root=$(cd "$(dirname "$0")/.." && pwd)
version=$(sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([0-9.]*\)".*/\1/p' "$root/plugin/.claude-plugin/plugin.json" | head -n 1)
iscc=${ISCC:-"/c/Program Files (x86)/Inno Setup 6/ISCC.exe"}
[ -f "$iscc" ] || { echo "::error title=Inno Setup missing::Inno Setup 6's compiler is not at $iscc (set ISCC to its ISCC.exe)" >&2; exit 1; }
sha() { sha256sum "$1" | cut -d' ' -f1; }
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
git -C "$root" archive --format=tar HEAD -- plugin ':(exclude)plugin/bin' | tar -x -C "$stage"
[ -f "$stage/plugin/.claude-plugin/plugin.json" ] || { echo "the plugin copy has no plugin.json" >&2; exit 1; }
[ ! -e "$stage/plugin/bin" ] || { echo "the plugin copy has a bin/ folder" >&2; exit 1; }
# Git Bash would rewrite the /D and /O switches as paths: no argument of ISCC's is converted, so the paths are
# spelled the Windows way here, and absolute (ISCC reads a relative one against the script's folder).
MSYS2_ARG_CONV_EXCL='*' "$iscc" \
  "/DAppVersion=$version" \
  "/DEngineExe=$(cygpath -wa "$engine")" \
  "/DDesktopExe=$(cygpath -wa "$desktop")" \
  "/DEngineSha=$(sha "$engine")" \
  "/DDesktopSha=$(sha "$desktop")" \
  "/DPluginDir=$(cygpath -wa "$stage/plugin")" \
  "/O$(cygpath -wa "$out")" \
  "$(cygpath -wa "$root/installer/windows/nomo-desktop.iss")"
test -s "$out/Nomo-Desktop-Setup-$version.exe"
