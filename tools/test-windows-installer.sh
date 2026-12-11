#!/usr/bin/env bash
# Nomo Desktop's Windows installer on a real Windows machine (NOM-341), in release-build.yml's windows job:
#
#   tools/test-windows-installer.sh <Nomo-Desktop-Setup-<version>.exe> <the engine it bundles> [<older plugin/bin>]
#
# 1. With an older plugin/bin (the last release's files), `npx nomo-ai`'s path installs that build first and starts
#    its Nomo Desktop, so step 2 is an upgrade in place over running programs.
# 2. Setup with /DIR= elsewhere is refused (exit 7) and installs nothing; so is an elevated Setup (the runner's
#    account) without NOMO_ALLOW_ELEVATED, in the installer's words. Then Setup, silent: the programs and the
#    stamp of THIS build in %LOCALAPPDATA%\Programs\Nomo Desktop, exactly one Nomo Desktop running and it is this
#    build (companion.pid), the plugin copy (no bin/), the Start-menu shortcut and the Settings > Apps entry; and
#    Setup's log shows Nomo Desktop started only after the plugin copy was written.
# 3. Setup again, silent: Inno's own upgrade over its install. The same checks.
# 4. A Run value as a paired Nomo Desktop writes it, then the uninstaller, silent: no Nomo Desktop running, the
#    programs, the plugin copy, the folder, the Run value, the shortcut and the entry gone; the state folder stays.
#
# Machine-wide: it installs into this account and runs Nomo Desktop. CI runners only, never a developer's PC.
set -euo pipefail
[ $# -ge 2 ] || { echo "usage: $0 <setup.exe> <engine.exe> [<older plugin/bin>]" >&2; exit 2; }
setup=$(cygpath -u "$1") engine=$2 older=${3:-}
# Windows programs' /switches go through as they are (Git Bash would rewrite them as paths).
export MSYS2_ARG_CONV_EXCL='*'
app_w="$(cygpath -w "$LOCALAPPDATA")\\Programs\\Nomo Desktop"
app=$(cygpath -u "$app_w")
entry='HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{196F6724-26C9-41A1-B2BF-2D8268353018}_is1'
run_key='HKCU\Software\Microsoft\Windows\CurrentVersion\Run'
shortcut="$(cygpath -u "$APPDATA")/Microsoft/Windows/Start Menu/Programs/Nomo Desktop.lnk"
state="$(cygpath -u "$USERPROFILE")/.config/cc-status"
logs="${RUNNER_TEMP:-$PWD}/nomo-installer-logs"
mkdir -p "$logs"
build="$("$engine" --version | tr -d '\r') $("$engine" --build-stamp | tr -d '\r')"

fail() {
  echo "::error title=Windows installer::$*" >&2
  for f in "$logs"/*.log; do [ -f "$f" ] && { echo "== $f"; cat "$f"; }; done
  exit 1
}
companions() { { tasklist /FI "IMAGENAME eq nomo-desktop.exe" /FO CSV /NH || true; } | grep -ci 'nomo-desktop.exe' || true; }
# Up to ~20 s for `want` Nomo Desktop processes (an older one gets 5 s to stop before a hard stop).
settle() {
  local want=$1 n
  for _ in $(seq 40); do n=$(companions); [ "$n" = "$want" ] && return 0; sleep 0.5; done
  fail "$(companions) Nomo Desktop process(es) running, want $want"
}
setup_silent() {
  local log=$1
  "$setup" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART "/LOG=$(cygpath -w "$logs/$log.log")" || fail "Setup ($log) exited with $?"
}
# Setup's log, in order: the engine installed the programs without starting anything, Inno copied the plugin copy,
# and only then did the installed engine start Nomo Desktop (its first launch reads {app}\plugin).
started_after_files() {
  local step=$1 log="$logs/$2.log" installed copied starting started
  line() { grep -n -- "$1" "$log" | sed -n "${2}p" | cut -d: -f1; }
  installed=$(line '"action":"installed"' 1)
  copied=$(line 'Dest filename: .*\\plugin\\\.claude-plugin\\plugin\.json' '$')
  starting=$(line 'files in place; starting Nomo Desktop' 1)
  started=$(line '"action":"started"' 1)
  { [ -n "$installed" ] && [ -n "$copied" ] && [ -n "$starting" ] && [ -n "$started" ] &&
    [ "$installed" -lt "$copied" ] && [ "$copied" -lt "$starting" ] && [ "$starting" -lt "$started" ]; } ||
    fail "$step: Setup's log is not install (line ${installed:-none}) < plugin copy (${copied:-none}) < start (${starting:-none}, started ${started:-none})"
}
installed() {
  local step=$1
  started_after_files "$step" "$2"
  for f in nomo.exe nomo-desktop.exe build-stamp unins000.exe; do test -f "$app/$f" || fail "$step: $app_w\\$f is missing"; done
  [ "$(tr -d '\r\n' <"$app/build-stamp")" = "$build" ] || fail "$step: the stamp says '$(cat "$app/build-stamp")', want '$build'"
  reg query "$entry" /v UninstallString >/dev/null || fail "$step: no Settings > Apps entry ($entry)"
  reg query "$entry" /v DisplayVersion | grep -q "${build%% *}" || fail "$step: the entry's DisplayVersion is not ${build%% *}"
  test -f "$shortcut" || fail "$step: no Start-menu shortcut"
  test -f "$app/plugin/.claude-plugin/plugin.json" || fail "$step: no plugin copy in $app_w\\plugin"
  [ ! -e "$app/plugin/bin" ] || fail "$step: the plugin copy has a bin folder"
  settle 1
  # The one running is THIS build's (its pidfile, `<pid> <version> <stamp>`), not an older one that kept the slot.
  local running=
  for _ in $(seq 40); do
    running=$(cut -d' ' -f2- "$state/companion.pid" 2>/dev/null | tr -d '\r\n' || true)
    [ "$running" = "$build" ] && break
    sleep 0.5
  done
  [ "$running" = "$build" ] || fail "$step: the running Nomo Desktop is '$running' (companion.pid), want '$build'"
  echo "$step: ok (1 Nomo Desktop running, $build)"
}

label=install
if [ -n "$older" ]; then
  sums="$older/SHA256SUMS"
  sum_of() { awk -v n="$1" '$2 == n || $2 == "*"n { print $1 }' "$sums"; }
  old_build="$("$older/nomo-windows-x86_64.exe" --version | tr -d '\r') $("$older/nomo-windows-x86_64.exe" --build-stamp | tr -d '\r')"
  NOMO_AI_SHA256="$(sum_of nomo-windows-x86_64.exe) $(sum_of nomo-desktop-windows-x86_64.exe)" \
    "$older/nomo-windows-x86_64.exe" setup --json --yes >"$logs/older-setup.log" 2>&1 \
    || fail "the older build's setup exited with $?"
  settle 1
  echo "older build installed and running: $old_build"
  label="install over $old_build"
fi

elsewhere="${RUNNER_TEMP:-$PWD}/nomo-elsewhere"
code=0
MSYS2_ARG_CONV_EXCL='*' "$setup" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART "/DIR=$(cygpath -w "$elsewhere")" "/LOG=$(cygpath -w "$logs/dir.log")" || code=$?
[ "$code" = 7 ] || fail "Setup with /DIR= elsewhere exited with $code, want 7 (refused in PrepareToInstall)"
[ ! -e "$elsewhere/nomo.exe" ] || fail "Setup with /DIR= elsewhere installed into it"
grep -q "installs only into" "$logs/dir.log" || echo "::warning title=Windows installer::the /DIR refusal's reason is not in Setup's log"
echo "/DIR elsewhere: refused (exit 7)"
# The runner's account is an elevated administrator: without the override, Setup says the installer's own refusal.
if [ "${NOMO_ALLOW_ELEVATED:-}" = 1 ]; then
  code=0
  env -u NOMO_ALLOW_ELEVATED "$setup" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART "/LOG=$(cygpath -w "$logs/elevated.log")" || code=$?
  [ "$code" = 7 ] || fail "elevated Setup without the override exited with $code, want 7"
  grep -q 'started with "Run as administrator"' "$logs/elevated.log" || fail "elevated Setup did not give the installer's refusal"
  echo "elevated: refused with the installer's words (exit 7)"
fi

setup_silent install
installed "$label" install
setup_silent reinstall
installed reinstall reinstall

reg add "$run_key" /v "Nomo Desktop" /t REG_SZ /d "\"$app_w\\nomo-desktop.exe\"" /f >/dev/null
reg query "$run_key" /v "Nomo Desktop" >/dev/null || fail "the stand-in Run value was not written"
"$app/unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART "/LOG=$(cygpath -w "$logs/uninstall.log")" || fail "the uninstaller exited with $?"
# The uninstaller hands over to a copy of itself in the temp folder; the folder goes when that copy is done.
for _ in $(seq 120); do [ -d "$app" ] || break; sleep 0.5; done
[ -d "$app" ] && fail "$app_w is still there: $(find "$app" -mindepth 1 -maxdepth 1 -printf '%f ')"
settle 0
if reg query "$run_key" /v "Nomo Desktop" >/dev/null 2>&1; then fail "the Run value is still there"; fi
if reg query "$entry" >/dev/null 2>&1; then fail "the Settings > Apps entry is still there"; fi
test -f "$shortcut" && fail "the Start-menu shortcut is still there"
test -d "$state" || fail "the state folder $state is gone (pairing and state must stay)"
echo "uninstall: ok (no Nomo Desktop running; folder, Run value, entry and shortcut gone; $state kept)"
