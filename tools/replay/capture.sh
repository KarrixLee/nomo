#!/bin/sh
# Replay capture (plan 6.5, step 1), DEVELOPMENT CHECKOUT ONLY: a drop-in for plugin/scripts/run.sh in a
# dev hook command line (`<repo>/tools/replay/capture.sh <repo>/plugin/dist/cc-status.mjs`). When the
# directory `$CC_DIR/capture` exists (opt-in: `mkdir ~/.config/cc-status/capture`), each hook appends
# one JSON line to `$CC_DIR/capture/<day>.jsonl` (0600): entry, args, stdin, the environment the engines
# read, the parent's argv and the time. Then it execs run.sh with the same stdin. The capture holds
# prompts and file paths in the clear: it never leaves the Mac, and is deleted after a replay. Removed
# before the switch-over commit, with the rest of tools/replay.
set -u
here=$(cd "$(dirname "$0")" && pwd)
run_sh="$here/../../plugin/scripts/run.sh"
cc_dir=${NOMO_CC_DIR:-$HOME/.config/cc-status}
if [ -d "$cc_dir/capture" ] && command -v perl >/dev/null 2>&1; then
  stdin_file=$(mktemp "${TMPDIR:-/tmp}/nomo-capture.XXXXXX") || exec "$run_sh" "$@"
  case "${1:-}" in
    */codex-notify.mjs|codex-notify) : > "$stdin_file" ;;  # the notify backstop reads no stdin
    *) cat > "$stdin_file" ;;
  esac
  parent_argv=$(ps -o args= -p "$PPID" 2>/dev/null)
  umask 077
  NOMO_CAP_PARENT="$parent_argv" perl -MJSON::PP -MPOSIX=strftime -e '
    my ($file, $out, @args) = @ARGV;
    open(my $in, "<", $file) or exit 0; local $/; my $stdin = <$in> // ""; close $in;
    my %env = map { $_ => $ENV{$_} } grep { exists $ENV{$_} } qw(CODEX_HOME CURSOR_VERSION DEVIN_PROJECT_DIR CLAUDE_CODE_ENTRYPOINT NOMO_OUTBOX);
    my $entry = $args[0] // ""; $entry =~ s{.*/}{}; $entry =~ s{\.mjs$}{};
    my $line = JSON::PP->new->canonical->encode({ entry => $entry, args => [@args[1..$#args]], stdin => $stdin,
      env => \%env, parentArgv => $ENV{NOMO_CAP_PARENT}, ts => int(time() * 1000) });
    open(my $fh, ">>", $out) or exit 0; print $fh "$line\n"; close $fh;
  ' "$stdin_file" "$cc_dir/capture/$(date +%Y-%m-%d).jsonl" "$@" 2>/dev/null
  # Hand the saved event to run.sh on an open descriptor, so the temp file is gone before the exec.
  exec 3< "$stdin_file"
  rm -f "$stdin_file"
  exec "$run_sh" "$@" <&3 3<&-
fi
exec "$run_sh" "$@"
