#!/bin/sh
# run.sh — the launcher for everything that still names it (plan 4.1). Hook lines start the engine
# directly (bin/nomo-<platform> <entry>, NOM-245); this file serves every older or slower path: old hook
# lines held by a Codex daemon, the installed hook-shim.sh, Cursor/Devin installs not re-run yet, the
# skills and slash commands, nomo-ai, and the dist/<entry>.mjs forwarding files. It:
#   1. keeps the version-stable hook shim installed (the HOOK-SHIM UPKEEP block below; the engine runs the
#      same check on every start, hook/shim_upkeep.rs, for the hooks that no longer pass through here);
#   2. takes an entry name (`cc-status`) or the old path form (`…/dist/cc-status.mjs`) and execs
#      bin/nomo-<platform> with it (THE ENGINE block);
#   3. until M13 only: runs the TypeScript bundle instead (THE TRANSITION block), so a tree without a
#      binary (every feature branch) keeps working.
#
# EXIT 0 ON NOTHING FOUND is deliberate and must not become an error for a HOOK: an unpaired, engine-less
# or runtime-less machine has to leave the user's agent completely undisturbed. A hook that exits non-zero
# is surfaced to the user as a failure, which is exactly the noise this file exists to prevent. A COMMAND
# (pair, status, …) is the opposite: silence reads as "did nothing", so it says why and exits 1.

# ATOMIC + OWNER-ONLY, matching every other file this plugin writes (config.json, the session records,
# the trace log are all 0600). A plain `> "$dest"` landed 0644 under the default umask and was readable
# half-written by a concurrent hook; temp-then-rename makes the swap all-or-nothing, and the chmod
# happens while the file is still under its private name. Entirely best-effort: a read-only or missing
# directory must never break the hook, so both helpers always return 0.
#
# Two variants because the callers differ in what they can afford. nomo_atomic_write takes a string and
# is fork-free (`printf` is a builtin) — it runs on the runtime-cache path. nomo_atomic_copy shells out
# to cp and is only ever reached on the rare shim-install path.
#
# NEVER INTO A LINKED FOLDER (NOM-236 F2): a state folder that is a symbolic link is not ours to write into
# or chmod (the engine refuses it too, plan D93), so both helpers do nothing when the target's folder is one.
nomo_atomic_write() {
  [ -L "${1%/*}" ] && return 0
  _tmp="$1.$$"
  (
    mkdir -p "${1%/*}" 2>/dev/null &&
    printf '%s\n' "$3" >"$_tmp" 2>/dev/null &&
    chmod "$2" "$_tmp" 2>/dev/null &&
    mv -f "$_tmp" "$1" 2>/dev/null
  ) || rm -f "$_tmp" 2>/dev/null
  return 0
}

nomo_atomic_copy() {
  [ -L "${1%/*}" ] && return 0
  _tmp="$1.$$"
  (
    mkdir -p "${1%/*}" 2>/dev/null &&
    cp "$3" "$_tmp" 2>/dev/null &&
    chmod "$2" "$_tmp" 2>/dev/null &&
    mv -f "$_tmp" "$1" 2>/dev/null
  ) || rm -f "$_tmp" 2>/dev/null
  return 0
}

# ── HOOK-SHIM UPKEEP ─────────────────────────────────────────────────────────────────────────────
#
# WHY (2026-08-06, field): both hosts install a plugin into a VERSION-PINNED cache directory, and Codex
# deletes the previous one on update. The Codex `app-server` daemon that spawns every Codex hook
# resolves $PLUGIN_ROOT once and keeps it for its whole (multi-day) life, so after ANY version bump the
# path baked into its hook command lines is gone and every hook — including new sessions' — dies with
# 127, silently, until the user restarts a daemon they don't know exists. The manifests therefore fall
# back to a shim at a path that never changes; this block is what puts it there and keeps it current.
#
# SELF-BOOTSTRAPPING: on a fresh install $PLUGIN_ROOT is still valid, the hook runs run.sh directly,
# and run.sh installs the shim that the NEXT bump will need. Nothing asks the user to do anything.
#
# NOT ON EVERY HOOK. The check is a stamp read (one open, one builtin read) plus two stats and three
# string compares — no forks, nothing written. The runtime probe already taught this file that a
# per-invocation write is an SSD tax and a concurrent-hook race; the install runs only when something
# genuinely changed.
#
# BUMP NOMO_SHIM_REV whenever scripts/hook-shim.sh changes, or installed copies will never refresh.
# rev 2 (v1.7.9): the shim forwards extra argv to the bundle and carries the Codex `notify` fan-out,
# so config.toml's notify can name it instead of a version-pinned notify-chain.sh. A rev-1 shim still
# launches every hook correctly; it just drops the notify payload, and this block replaces it on the
# first hook after the upgrade — which is BEFORE the SessionStart self-repair rewrites config.toml,
# because that repair runs inside a bundle this file exec's.
# rev 3 (v2.1.22): `opencode-update` joins the entry whitelist, so /nomo-update still resolves when the
# root baked into the command file has gone stale. A rev-2 shim silently exits 0 on that name, which
# for an interactive command reads as "did nothing" — the one outcome this project treats as worse
# than an error.
# rev 4 (v2.3.4): the marketplace-checkout fallback scan is gone (NOM-134), so installed shims must refresh.
# rev 5: NEVER RELEASED, but it exists in the wild. The parked omg-cloud-box dev branch (06505d4) installed a
# rev-5 shim from a 2.3.x dev build, and every released run.sh since (rev 4) has left it alone because the rev
# only moves forward. So the next shim had to skip 5: a rev 5 would tie with that stray copy and never
# replace it.
# rev 6 (v2.5.5, NOM-245): launches a root's bin/nomo-<platform> directly when it has one, else the old
# run.sh + dist/<entry>.mjs layout (a 2.5.4 root after a downgrade). The engine installs it too
# (hook/shim_upkeep.rs carries the same number; a behaviour case pins the two equal).
NOMO_SHIM_REV=6

# Numeric semver compare: true when $1 sorts strictly AFTER $2. A DELIBERATE TWIN of the function in
# hook-shim.sh — run.sh has to stay a standalone file that works when nothing else on disk does, so it
# cannot source a shared helper. Lexical comparison is not an option: it orders 1.7.10 below 1.7.9,
# which is precisely the bump most likely to exercise this code.
nomo_newer() {
  _a=${1%%[-+]*}; _b=${2%%[-+]*}
  for _i in 1 2 3; do
    _x=${_a%%.*}; _y=${_b%%.*}
    case "$_x" in ''|*[!0-9]*) _x=0 ;; esac
    case "$_y" in ''|*[!0-9]*) _y=0 ;; esac
    [ "$_x" -gt "$_y" ] && return 0
    [ "$_x" -lt "$_y" ] && return 1
    case "$_a" in *.*) _a=${_a#*.} ;; *) _a=0 ;; esac
    case "$_b" in *.*) _b=${_b#*.} ;; *) _b=0 ;; esac
  done
  case "$1" in *-*) return 1 ;; esac
  case "$2" in *-*) return 0 ;; esac
  return 1
}

# $0 is the only trustworthy statement of which plugin copy is actually executing: $PLUGIN_ROOT may be
# a lie (that is the whole bug) and the shim may have exec'd us from somewhere else entirely. An
# invocation that does not look like "<root>/scripts/run.sh", or whose root is relative, is left alone
# — recording a relative path would produce a stamp that resolves to nothing from a hook's cwd.
nomo_root=${0%/scripts/run.sh}
case "$nomo_root" in
  "$0") nomo_root= ;;  # $0 did not end in /scripts/run.sh at all
  /*) ;;               # absolute root — usable
  *) nomo_root= ;;     # relative invocation
esac

# A state folder that is a symbolic link is skipped whole (NOM-236 F2): the chmod below would change the
# link's TARGET and the install would write the shim into it.
if [ -n "$HOME" ] && [ -n "$nomo_root" ] && [ ! -L "${NOMO_CC_DIR:-$HOME/.config/cc-status}" ]; then
  nomo_shim="${NOMO_CC_DIR:-$HOME/.config/cc-status}/hook-shim.sh"
  nomo_stamp="${NOMO_CC_DIR:-$HOME/.config/cc-status}/hook-shim.stamp"
  nomo_rev=
  nomo_recorded=
  # Fields: "<shim-rev> <plugin-root>"; the root is last so a path with spaces survives IFS splitting.
  [ -r "$nomo_stamp" ] && read -r nomo_rev nomo_recorded <"$nomo_stamp" 2>/dev/null

  nomo_want_install=0
  if [ ! -x "$nomo_shim" ]; then
    # Missing or never installed. Install ours even if the stamp claims a newer rev once lived here —
    # a working older shim beats no shim, and that newer version's run.sh will re-upgrade it.
    nomo_want_install=1
  elif [ "$nomo_rev" != "$NOMO_SHIM_REV" ]; then
    # Only ever move the rev FORWARD. Two versions of this plugin can be installed at once (Claude's
    # cache keeps every version it has ever seen), and letting the older one rewrite the newer one's
    # shim would make the two fight over the file on every single hook.
    case "$nomo_rev" in
      ''|*[!0-9]*) nomo_want_install=1 ;;
      *) [ "$NOMO_SHIM_REV" -gt "$nomo_rev" ] && nomo_want_install=1 ;;
    esac
  elif [ "$nomo_recorded" != "$nomo_root" ]; then
    # Someone else's root is recorded. Take it over only if theirs is gone, or ours is genuinely newer
    # (STRICTLY newer — on a tie the incumbent keeps it, which is what stops a Claude hook and a Codex
    # hook of the same version from rewriting the stamp back and forth forever).
    if [ ! -x "$nomo_recorded/scripts/run.sh" ]; then
      nomo_want_install=1
    elif nomo_newer "${nomo_root##*/}" "${nomo_recorded##*/}"; then
      nomo_want_install=1
    fi
  fi

  if [ "$nomo_want_install" = 1 ] && [ -f "$nomo_root/scripts/hook-shim.sh" ]; then
    # 0700 on the directory too: it holds config.json, i.e. the pairing key this plugin's whole
    # end-to-end encryption story rests on, and it has no business being world-readable.
    mkdir -p "${nomo_shim%/*}" 2>/dev/null && chmod 700 "${nomo_shim%/*}" 2>/dev/null
    # Shim first, stamp second. A crash in between leaves a stale stamp, which merely re-runs this
    # block on the next hook; the reverse order would advertise a shim that is not there yet.
    nomo_atomic_copy "$nomo_shim" 700 "$nomo_root/scripts/hook-shim.sh"
    nomo_atomic_write "$nomo_stamp" 600 "$NOMO_SHIM_REV $nomo_root"
  fi
fi

# ── THE ENGINE (plan 4.1) ────────────────────────────────────────────────────────────────────────
#
# Both spellings of the first argument: an entry name, or the old path form every pre-2.5.5 holder uses,
# reduced to the name with built-ins (the binary validates the name; an unknown one exits 0 in silence).
# The platform pick is the same rule the hook lines use: macOS takes the universal nomo-darwin; Linux
# reads the machine name from /proc/sys/kernel/arch (Linux 6.1+, no fork), else forks `uname -m` once.
# The names after nomo-linux- are exactly what uname -m prints, so there is no mapping table.
nomo_arg=$1
# Set only by a forwarding file (see below); read once and dropped, so it never reaches the engine's children.
nomo_forwarded=$NOMO_FORWARDED
unset NOMO_FORWARDED
case "$nomo_arg" in
  */*) nomo_entry=${nomo_arg##*/}; nomo_entry=${nomo_entry%.mjs} ;;
  *) nomo_entry=$nomo_arg ;;
esac
[ "$#" -gt 0 ] && shift
if [ -d /System/Library/CoreServices ]; then
  nomo_bin=nomo-darwin
else
  nomo_arch=
  read -r nomo_arch 2>/dev/null </proc/sys/kernel/arch || nomo_arch=$(uname -m 2>/dev/null)
  nomo_bin=nomo-linux-$nomo_arch
fi
nomo_bin="${nomo_root:-${0%/*}/..}/bin/$nomo_bin"

# No engine to run: a hook stays silent; a command says why (and how to fix it) and exits 1.
nomo_no_engine() {
  case "$nomo_entry" in
    pair|unpair|reset|status-cmd|opencode-update) ;;
    cc-permission|codex-permission) case "$1" in on|off|status) ;; *) exit 0 ;; esac ;;
    *) exit 0 ;;
  esac
  if [ -e "$nomo_bin" ]; then
    printf '! The Nomo engine cannot run: %s\n' "$nomo_bin"
    printf '→ Reinstall the plugin, or make it executable: chmod +x '"'"'%s'"'"'\n' "$nomo_bin"
  else
    printf 'Nomo has no engine for this system (%s %s).\n' "$(uname -s 2>/dev/null)" "$(uname -m 2>/dev/null)"
  fi
  exit 1
}

if [ "$NOMO_ENGINE" != ts ]; then
  [ -x "$nomo_bin" ] && exec "$nomo_bin" "$nomo_entry" "$@"
  # No engine to run. NOMO_ENGINE=rust (the behaviour suite) or a binary that is there but cannot run
  # means "this is an engine tree": answer now. Otherwise fall through to THE TRANSITION (until M13,
  # which deletes the condition and the block below it, leaving only this answer).
  if [ "$NOMO_ENGINE" = rust ] || [ -e "$nomo_bin" ]; then nomo_no_engine "$@"; fi
fi
# A call a dist/<entry>.mjs FORWARDING file made (it sets NOMO_FORWARDED=1) must never reach the JavaScript
# runtime: that runtime would run the forwarding file again, which calls this script again, without end.
# It means an engine tree with no binary for this system.
[ -n "$nomo_forwarded" ] && nomo_no_engine "$@"

# ── THE TRANSITION (until M13, plan 4.1): the TypeScript engine in dist/ ──────────────────────────
#
# NOMO_ENGINE=ts (the behaviour suite under ts) or a tree with no binary at all. The bundle is the path
# the caller named, or dist/<entry>.mjs next to this script for the name form. Everything below this
# line is deleted by the M13 switch-over.
case "$nomo_arg" in
  */*) set -- "$nomo_arg" "$@" ;;
  *) set -- "${nomo_root:-${0%/*}/..}/dist/$nomo_entry.mjs" "$@" ;;
esac

# NEVER LET BUN READ THE USER'S REPO (NOM-133). bun auto-loads <cwd>/bunfig.toml at startup — whose
# `preload` runs arbitrary code — and <cwd>/.env* (NOMO_WORKER_URL, OMG_API_KEY, NOMO_SKIP_WATCHDOG…), and
# a hook's cwd is whatever project the agent is in. `--config=/dev/null --env-file=/dev/null` turns both
# off (verified on bun 1.1.0, 1.1.30, 1.2.0, 1.2.10, 1.3.0, 1.4.4; `--no-env-file` is NOT enough on 1.3).
# The cwd itself is KEPT: version-manager shims (asdf, mise, proto, nodenv) pick the runtime from it, and
# an earlier `cd /` made them exit non-zero for users with no global version. node loads neither file, so
# it is exec'd untouched. Matched on the basename, so a shim or a versioned path named bun* gets the flags
# too. Fork-free: a case and an exec. shared.ts runtimeArgs is the TypeScript twin.
nomo_exec() {
  case "${1##*/}" in
    bun*) _rt=$1; shift; exec "$_rt" --config=/dev/null --env-file=/dev/null "$@" ;;
    *) exec "$@" ;;
  esac
}

if command -v bun >/dev/null 2>&1; then nomo_exec bun "$@"; fi
if command -v node >/dev/null 2>&1; then nomo_exec node "$@"; fi

# NOMO_RUNTIME_CANDIDATES (test seam, src/core/test-seams.ts): a colon-separated list that replaces the
# fixed candidates below, so the behaviour suite can reach the cache and the probe on a machine that has
# them. Unset or empty (every real install), the fixed list runs exactly as before.
if [ -n "$NOMO_RUNTIME_CANDIDATES" ]; then
  _ifs=$IFS; IFS=:; set -f
  for rt in $NOMO_RUNTIME_CANDIDATES; do
    if [ -x "$rt" ]; then IFS=$_ifs; set +f; nomo_exec "$rt" "$@"; fi
  done
  IFS=$_ifs; set +f
else
  for rt in \
    "$HOME/.bun/bin/bun" \
    "/opt/homebrew/bin/bun" \
    "/usr/local/bin/bun" \
    "/opt/homebrew/bin/node" \
    "/usr/local/bin/node" \
    "/usr/bin/node"
  do
    if [ -x "$rt" ]; then nomo_exec "$rt" "$@"; fi
  done
fi

# CACHED RESULT of the login-shell probe below. Checked before the probe, never before PATH or the
# fixed candidates — so installing bun later still takes effect immediately, and the cache can only
# ever short-circuit the SLOW path. A cached path that no longer exists (node upgraded, version
# switched) simply fails the -x test and falls through to a fresh probe that rewrites it.
#
# The location deliberately MIRRORS CC_DIR in src/core/shared.ts ("$HOME/.config/cc-status", with no
# XDG_CONFIG_HOME branch) so every piece of this plugin's state lives in exactly one tree.
cache="${NOMO_CC_DIR:-$HOME/.config/cc-status}/runtime"
NEGATIVE_CACHE_TTL=3600

# Owner-only and atomic, via the shared helper defined at the top of this file (see the comment there
# for why a plain redirect was not good enough).
write_cache() { nomo_atomic_write "$cache" 600 "$1"; }

if [ -r "$cache" ] && [ ! -L "${cache%/*}" ]; then
  rt=$(cat "$cache" 2>/dev/null)
  case "$rt" in
    # NEGATIVE CACHE. A machine with genuinely no runtime anywhere used to re-run the full login-shell
    # probe (~100ms+) on EVERY hook — several times per assistant turn, forever, to re-learn the same
    # nothing. The sentinel remembers that for an hour: still self-healing (a bun installed later is
    # picked up by the PATH/candidate checks above immediately, and the probe re-runs once the hour is
    # up), but no longer a per-hook tax. A malformed or future-dated stamp re-probes.
    NONE:*)
      probed=${rt#NONE:}
      case "$probed" in
        ""|*[!0-9]*) ;;
        *)
          now=$(date +%s 2>/dev/null)
          case "$now" in
            ""|*[!0-9]*) ;;
            *)
              if [ "$now" -ge "$probed" ] && [ $((now - probed)) -lt "$NEGATIVE_CACHE_TTL" ]; then
                exit 0
              fi
              ;;
          esac
          ;;
      esac
      ;;
    *)
      if [ -n "$rt" ] && [ -x "$rt" ]; then nomo_exec "$rt" "$@"; fi
      ;;
  esac
fi

# LAST RESORT: a login shell. Version managers (nvm, fnm, volta, asdf) install node under a
# per-version directory no fixed list can enumerate, and they publish it by editing the user's shell
# rc — so the only portable way to find that node is to ask the shell that has it. It costs a shell
# spawn (~100ms), and a hook fires on every tool use, so the result is CACHED above: a version-manager
# user pays this once per machine, not once per hook. `-i` matters — nvm/fnm are commonly set up in
# .zshrc, which a non-interactive login shell does not read.
#
# THE ANSWER IS FRAMED, not positional. `-i` makes the rc files behave as they do for a human, which
# means MOTDs, neofetch, fnm/nvm version notices and "a new release is available" banners — all on
# stdout, all BEFORE our answer. Taking `head -n 1` handed those banners back as a runtime path, which
# broke exactly the version-manager users this block exists for. The shell prints NOMORT:<path> and we
# pick that line out; `tail -n 1` keeps the last one if an rc somehow echoes the marker too.
#
# BOUNDED, AND BOUNDED AT THE PROCESS GROUP. An rc that blocks (a `read`, a prompt theme waiting on a
# slow git/network call, a stale mount) previously hung the shell — and therefore the hook, and
# therefore the user's agent — with no ceiling at all. macOS ships no timeout(1), so perl carries the
# deadline. It is NOT the one-line `alarm 5; exec` trick: alarm does survive exec, but killing only the
# shell leaves its CHILDREN holding the write end of our pipe, so the command substitution keeps
# waiting for EOF and the hook hangs anyway (measured: a `sleep 60` rc still cost the full 60s). So the
# child is put in its OWN process group and the whole group is killed on the alarm, which is the part
# that actually ends the hang. `</dev/null` is the other half: it gives a reading rc immediate EOF
# instead of a hang, and — just as important — stops any rc from consuming the HOOK EVENT JSON on our
# stdin, which we hand to the runtime we exec. Without perl (not on the box at all) the probe still
# runs, just unbounded — a missing timeout must not mean a missing runtime.
if [ -n "$SHELL" ] && [ -x "$SHELL" ]; then
  nomo_probe='p=$(command -v bun || command -v node) && printf "NOMORT:%s\n" "$p"'
  if command -v perl >/dev/null 2>&1; then
    rt=$(perl -e 'my $p = fork(); exit(1) unless defined $p; unless ($p) { setpgrp(0, 0); exec @ARGV; exit(127); } $SIG{ALRM} = sub { kill("KILL", -$p); exit(0) }; alarm(5); waitpid($p, 0); exit(0);' \
      -- "$SHELL" -ilc "$nomo_probe" </dev/null 2>/dev/null \
      | sed -n 's/^NOMORT://p' | tail -n 1)
  else
    rt=$("$SHELL" -ilc "$nomo_probe" </dev/null 2>/dev/null | sed -n 's/^NOMORT://p' | tail -n 1)
  fi
  if [ -n "$rt" ] && [ -x "$rt" ]; then
    write_cache "$rt"
    nomo_exec "$rt" "$@"
  fi
fi

# Nothing, anywhere. Remember that (see the negative-cache note above) and leave the agent alone.
now=$(date +%s 2>/dev/null)
case "$now" in
  ""|*[!0-9]*) ;;
  *) write_cache "NONE:$now" ;;
esac
exit 0
