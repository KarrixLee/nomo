#!/bin/sh
# run.sh — the launcher for everything that still names it (plan 4.1). Hook lines start the engine
# directly (bin/nomo-<platform> <entry>, NOM-245); this file serves every older or slower path: old hook
# lines held by a Codex daemon, the installed hook-shim.sh, Cursor/Devin installs not re-run yet, the
# skills and slash commands, nomo-ai, and the dist/<entry>.mjs forwarding files. It:
#   1. keeps the version-stable hook shim installed (the HOOK-SHIM UPKEEP block below; the engine runs the
#      same check on every start, hook/shim_upkeep.rs, for the hooks that no longer pass through here);
#   2. takes an entry name (`cc-status`) or the old path form (`…/dist/cc-status.mjs`) and execs
#      bin/nomo-<platform> with it (THE ENGINE block).
#
# EXIT 0 ON NOTHING FOUND is deliberate and must not become an error for a HOOK: an unpaired or engine-less
# machine has to leave the user's agent completely undisturbed. A hook that exits non-zero
# is surfaced to the user as a failure, which is exactly the noise this file exists to prevent. A COMMAND
# (pair, status, …) is the opposite: silence reads as "did nothing", so it says why and exits 1.

# ATOMIC + OWNER-ONLY, matching every other file this plugin writes (config.json, the session records,
# the trace log are all 0600). A plain `> "$dest"` landed 0644 under the default umask and was readable
# half-written by a concurrent hook; temp-then-rename makes the swap all-or-nothing, and the chmod
# happens while the file is still under its private name. Entirely best-effort: a read-only or missing
# directory must never break the hook, so both helpers always return 0.
#
# Two variants: nomo_atomic_write takes a string and is fork-free (`printf` is a builtin) — the stamp;
# nomo_atomic_copy shells out to cp — the shim itself. Both run only on the rare shim-install path.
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
# string compares — no forks, nothing written. The old runtime probe (gone with the TypeScript engine)
# taught this file that a per-invocation write is an SSD tax and a concurrent-hook race; the install runs only when something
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
# rev 7 (v2.5.5, NOM-250): the shim execs a binary directly only once run.sh has seen it answer
# --version (its stamp in engine-ok/ newer than the binary, see ASK BEFORE EXEC); else through run.sh.
# rev 8 (v2.5.5, D98): the shim reads only a stamp it owns and runs only a root whose scripts/run.sh is a
# regular file it owns.
# rev 9 (v2.5.8, NOM-337): `usage` joins the entry whitelist, so /nomo-cc:usage still resolves when the root
# baked into the command file has gone stale (a rev-8 shim exits 0 on that name: "did nothing").
NOMO_SHIM_REV=9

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

# The engine file for this machine (THE ENGINE block below explains the rule). Picked here because the
# upkeep asks it one question first.
if [ -d /System/Library/CoreServices ]; then
  nomo_plat=nomo-darwin
else
  nomo_arch=
  read -r nomo_arch 2>/dev/null </proc/sys/kernel/arch || nomo_arch=$(uname -m 2>/dev/null)
  nomo_plat=nomo-linux-$nomo_arch
fi

# A developer's engine build never takes the user's shim or stamp: the engine's own upkeep has the same
# gate (hook/shim_upkeep.rs DEV_BUILD, NOMO_DEV_UPKEEP=1 lifts it). It matters here since NOM-250: a hook
# line whose binary run.sh has not asked yet comes through this file once. Asked only when an install is
# due, so a hook with nothing to change pays nothing. A binary that cannot answer counts as a release.
nomo_dev_engine() {
  [ "${NOMO_DEV_UPKEEP:-}" != 1 ] && [ -x "$nomo_root/bin/$nomo_plat" ] &&
    "$nomo_root/bin/$nomo_plat" --dev-build </dev/null >/dev/null 2>&1
}

# The state folder, spelled as the engine spells it (StatePaths::from_env, NOM-266): trailing slashes
# stripped once, since `[ -L "<link>/" ]` is false (the slash resolves the link), and only an absolute path
# counts: a relative one names a folder in whatever project the agent runs in, which the engine refuses.
nomo_cc=${NOMO_CC_DIR:-$HOME/.config/cc-status}
while :; do case $nomo_cc in ?*/) nomo_cc=${nomo_cc%/} ;; *) break ;; esac; done
case $nomo_cc in /*) ;; *) nomo_cc= ;; esac

# A state folder that is a symbolic link is skipped whole (NOM-236 F2): the chmod below would change the
# link's TARGET and the install would write the shim into it.
if [ -n "$HOME" ] && [ -n "$nomo_root" ] && [ -n "$nomo_cc" ] && [ ! -L "$nomo_cc" ]; then
  nomo_shim="$nomo_cc/hook-shim.sh"
  nomo_stamp="$nomo_cc/hook-shim.stamp"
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

  if [ "$nomo_want_install" = 1 ] && [ -f "$nomo_root/scripts/hook-shim.sh" ] && ! nomo_dev_engine; then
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
# Set by a dist/<entry>.mjs forwarding file; dropped here, so it never reaches the engine or its children.
unset NOMO_FORWARDED
case "$nomo_arg" in
  */*) nomo_entry=${nomo_arg##*/}; nomo_entry=${nomo_entry%.mjs} ;;
  *) nomo_entry=$nomo_arg ;;
esac
[ "$#" -gt 0 ] && shift
nomo_bin="${nomo_root:-${0%/*}/..}/bin/$nomo_plat"

# No engine to run: a hook stays silent; a command says why (and how to fix it) and exits 1.
nomo_no_engine() {
  case "$nomo_entry" in
    pair|unpair|reset|status-cmd|opencode-update|usage) ;;
    cc-permission|codex-permission) case "$1" in on|off|status) ;; *) exit 0 ;; esac ;;
    *) exit 0 ;;
  esac
  # macOS 11 or older (Darwin 20 and below): the engine is built for macOS 12 (plan 4.3, owner decision
  # NOM-264), so it cannot start there whatever its state. One fork, on this failure path only.
  # Windows (NOM-305): Git Bash, MSYS2 and Cygwin run this file and land on a Linux build that can never
  # start there, so the generic lines below would send the user to reinstall or chmod it. What does work on
  # Windows (2.5.8) is `npx nomo-ai` (NOM-331: the Windows engine, pairing, usage limits) and Claude Code's
  # hooks (NOM-333: exec form, so Claude Code starts bin/nomo-hook.exe itself and never comes here). What
  # still comes here is a slash command run through Git Bash, and anything else that runs the sh files.
  # Plain ASCII: a Windows console may not print UTF-8.
  case "$(uname -sr 2>/dev/null)" in
    'Darwin '[0-9].*|'Darwin '1[0-9].*|'Darwin '20.*) printf 'Nomo needs macOS 12 or newer.\n'; exit 1 ;;
    MINGW*|MSYS*|CYGWIN*)
      printf "%s %s %s\n" "Nomo's commands don't run in Git Bash yet." \
        "To pair this computer or check it, run npx nomo-ai in PowerShell." \
        "Details: https://docs.nomo.gg/setup/install"
      exit 1 ;;
  esac
  if [ -x "$nomo_bin" ]; then
    # Executable, yet it did not start (the probe below): corrupt, or another machine's build.
    printf '! The Nomo engine cannot run: %s\n' "$nomo_bin"
    printf '→ Reinstall the plugin.\n'
  elif [ -e "$nomo_bin" ]; then
    printf '! The Nomo engine cannot run: %s\n' "$nomo_bin"
    printf '→ Reinstall the plugin, or make it executable: chmod +x '"'"'%s'"'"'\n' "$nomo_bin"
  else
    printf 'Nomo has no engine for this system (%s %s).\n' "$(uname -s 2>/dev/null)" "$(uname -m 2>/dev/null)"
  fi
  exit 1
}

# ASK BEFORE EXEC (NOM-250). A file that is there and executable can still fail to start: an interrupted
# write keeps mode 755, another machine's build can sit under this machine's name, a proxy's error page can
# be saved in its place. `exec` cannot fail softly: binary bytes exit 126 with an error on stderr (bash and
# dash alike), and a text file is run as a shell script (ENOEXEC) and exits 2 on its syntax, which BLOCKS a
# PreToolUse hook. So the binary must first answer --version with a version.
#
# The answer is kept in the state folder as engine-ok<root>/bin/<name>, the root's absolute path spelled
# out as folders (built-ins only, nothing to escape). The hook lines and the shim exec the binary directly
# only while that file is NEWER than the binary (`-nt`: one stat, no fork), else they come here. A replaced
# binary is newer than its stamp and is asked again. Never in the plugin folder: Codex trusts a plugin's
# hooks by a hash of its content (section 4.1 of the plan rejected a bin/ link for the same reason). The
# lines spell the folder $HOME/.config/cc-status, so this writes exactly there; under a relative $0 there
# is no root to key on, and every launch asks.
# ponytail: a binary corrupted in place with its old mtime kept (cp -p, rsync -a) stays trusted; a content
# hash in the stamp would catch it at the cost of hashing 5 MB on every launch.
nomo_ok=
[ -n "$HOME" ] && [ -n "$nomo_root" ] && nomo_ok="$HOME/.config/cc-status/engine-ok$nomo_root/bin/$nomo_plat"

# The stamp's folders, made ONE LEVEL AT A TIME (NOM-266): `mkdir -p` walks through a link planted at any
# level of the engine-ok tree and creates folders wherever it points. Every level, the state folder first,
# must be a real folder (never a link) owned by this user; a missing one is made 0700 with plain `mkdir`,
# which never follows a link at its own name. Built-ins and tests only, but for each missing level's mkdir.
nomo_ok_dirs() {
  _d="$HOME/.config/cc-status"
  _rest=${nomo_ok#"$_d"/}
  _rest=${_rest%/*}
  [ -L "$_d" ] && return 1
  [ -d "$_d" ] || (umask 077 && mkdir -p "$_d") 2>/dev/null || return 1
  while :; do
    [ ! -L "$_d" ] && [ -d "$_d" ] && [ -O "$_d" ] || return 1
    [ -n "$_rest" ] || return 0
    _d="$_d/${_rest%%/*}"
    case $_rest in */*) _rest=${_rest#*/} ;; *) _rest= ;; esac
    [ -e "$_d" ] || [ -L "$_d" ] || (umask 077 && mkdir "$_d") 2>/dev/null || return 1
  done
}

# THE PROBE HAS A TIME LIMIT (NOM-266): a binary that hangs on --version would hold the hook until the host
# gives up (an hour for a Codex approval hook). POSIX sh has no built-in timer (`read -t` is not in dash),
# so a watcher subshell sleeps (one fork of sleep, only on this rare path) and kills the probe; the probe's
# answer comes back through the command substitution as before. A probe that answers kills the watcher, whose
# orphaned sleep then ends on its own without killing anything. NOMO_TEST_PROBE_S shortens it for the suite.
nomo_probe() {
  "$nomo_bin" --version </dev/null 2>/dev/null &
  _probe=$!
  (sleep "${NOMO_TEST_PROBE_S:-10}"; kill -9 "$_probe") </dev/null >/dev/null 2>&1 &
  _watch=$!
  wait "$_probe"
  kill "$_watch" 2>/dev/null
}

if [ -x "$nomo_bin" ] && ! { [ -n "$nomo_ok" ] && [ "$nomo_ok" -nt "$nomo_bin" ]; }; then
  # </dev/null: the probe must never eat the hook's stdin. Its own output goes nowhere but the test. The
  # braces' 2>/dev/null covers every line a SHELL may print about the probe, the watcher included: a binary
  # the loader refuses (macOS 11 meeting this macOS 12 build, NOM-264) dies of SIGABRT, and dash, /bin/sh
  # on Debian and on Macs set up that way, prints "Abort trap: 6" for a command substitution or a waited
  # job killed by a signal.
  { nomo_ver=$(nomo_probe 2>/dev/null); } 2>/dev/null
  case $nomo_ver in
    # umask 077: a state folder this creates (first hook ever) is 0700, like the engine makes it.
    # A link anywhere on the way gets no stamp (NOM-236 F2, NOM-266): see nomo_ok_dirs.
    [0-9]*.[0-9]*.[0-9]*) [ -n "$nomo_ok" ] && nomo_ok_dirs && nomo_atomic_write "$nomo_ok" 600 "ok" ;;
    *) nomo_no_engine "$@" ;;
  esac
fi
[ -x "$nomo_bin" ] && exec "$nomo_bin" "$nomo_entry" "$@"
nomo_no_engine "$@"
