// The sandbox's process parent: one small perl process per sandbox, detached from the test runner
// (double fork + setsid, so its parent is launchd) and named `spec-sandbox` in `ps`. Every process a
// case starts is forked by it, so:
//   - the parent chain a guard walks is exactly what the case asked for (`parentArgv`), then
//     `spec-sandbox`, then launchd — never the developer's terminal, herdr or Claude Code;
//   - its pid names the sandbox's process tag (NOMO_TEST_PROC_TAG, see sandbox.ts);
//   - it outlives every hook, like the agent that runs them (a hook's ppid stays alive for the case).
// It exits, killing its process group, when asked (close) or when the test runner or sandbox dir is gone.
//
// Protocol: the harness writes a request (JSON) to a file and its path as one line to a fifo. The child's
// pid and the pids above it ("<pid> <parent pids, outermost first>") land in `pidfile` as soon as it is forked, its wait status in `status` ("exit N" / "signal N") when
// it ends. stdout/stderr go to files (read once the process exits); stdin is a file, a fifo, or /dev/null.

import { type Subprocess } from "bun";
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, openSync, readFileSync, renameSync, writeFileSync, writeSync } from "node:fs";
import { constants } from "node:os";
import { join } from "node:path";

export interface SpawnRequest {
  argv: string[];
  env: Record<string, string>;
  cwd: string;
  /** A file to read stdin from; null = /dev/null. */
  stdin: string | null;
  /** `stdin` is a fifo the harness holds open: the child reads it through a plain pipe (fed by a feeder
   *  process the spawner runs beside it), because bun's async stdin misses EOF on a fifo. The harness
   *  writes frames to it, never raw bytes: see `writeStdinFrame`. */
  stdinFifo: boolean;
  /** The harness's own test only: the feeder waits this long before it starts (see RunOptions.feedDelayMs). */
  feedDelayMs?: number;
  /** A file, or "closed" for a pipe whose reader is gone. */
  stdout: string;
  stderr: string;
  /** Command lines of the processes above the child, outermost first ($0 rewrites). */
  parents: string[];
  pidfile: string;
  status: string;
}

export interface WaitStatus { exitCode: number | null; signal: string | null }

/** Write `text` to a `stdinFifo` fifo as one frame (`<byte count>\n<bytes>`); `null` writes the end frame
 *  (`0\n`), after which the feeder closes the child's stdin. The fifo's own EOF is not trusted (NOM-344, see
 *  `feed` in the spawner). Empty text writes nothing (an empty frame would be the end). */
export function writeStdinFrame(fd: number, text: string | null): void {
  const body = Buffer.from(text ?? "");
  if (text !== null && body.length === 0) return;
  const frame = Buffer.concat([Buffer.from(`${body.length}\n`), body]);
  for (let off = 0; off < frame.length;) off += writeSync(fd, frame, off);
}

const SIGNAL_NAMES = Object.fromEntries(Object.entries(constants.signals).map(([name, n]) => [n, name]));

/** The sandbox's spawner for this platform: the perl `spec-sandbox` (POSIX), or direct children (Windows). */
export type Spawner = PosixSpawner | WindowsSpawner;
export function newSpawner(dir: string): Spawner {
  return process.platform === "win32" ? new WindowsSpawner(dir) : new PosixSpawner(dir);
}

class PosixSpawner {
  readonly pid: number;
  private fd: number;
  private stopped = false;

  constructor(private dir: string) {
    const fifo = join(dir, "requests");
    const mk = spawnSync("/usr/bin/mkfifo", [fifo]);
    if (mk.status !== 0) throw new Error(`spawner: mkfifo failed: ${mk.stderr}`);
    const r = spawnSync("/usr/bin/env", ["-i", "/usr/bin/perl", "-e", SPAWNER_PL, fifo, String(process.pid), dir], { stdio: "ignore", timeout: 10_000 });
    const pidText = existsSync(join(dir, "spawner.pid")) ? readFileSync(join(dir, "spawner.pid"), "utf8").trim() : "";
    if (r.status !== 0 || !pidText) throw new Error(`spawner: did not start (exit ${r.status}); see ${join(dir, "spawner.log")}`);
    this.pid = Number(pidText);
    this.fd = openSync(fifo, "w"); // the spawner holds the fifo open read-write, so this never blocks
  }

  /** Fork `req` from the spawner; returns the child's pid, its parent's, and the pids of its `parents`
   *  (outermost first) once it exists (a few ms). */
  spawn(req: SpawnRequest, requestFile: string): { pid: number; ppid: number; parents: number[] } {
    if (this.stopped) throw new Error("spawner: the sandbox is closed");
    writeFileSync(`${requestFile}.tmp`, JSON.stringify(req));
    renameSync(`${requestFile}.tmp`, requestFile);
    writeSync(this.fd, `${requestFile}\n`);
    const deadline = Date.now() + 10_000;
    for (;;) {
      const text = existsSync(req.pidfile) ? readFileSync(req.pidfile, "utf8").trim() : "";
      if (text) { const [pid, ...above] = text.split(" ").map(Number); return { pid: pid!, ppid: above.at(-1)!, parents: req.parents.length ? above : [] }; }
      if (Date.now() > deadline || !this.alive()) throw new Error(`spawner: no pid for ${req.argv.join(" ")} (see ${join(this.dir, "spawner.log")})`);
      Bun.sleepSync(1);
    }
  }

  /** Resolves with the wait status once `status` is written; never rejects (a child the spawner could not
   *  report on, because it was killed with its sandbox, reads as SIGKILL). */
  async waitStatus(status: string): Promise<WaitStatus> {
    for (;;) {
      if (existsSync(status)) {
        const [kind, n] = readFileSync(status, "utf8").trim().split(" ");
        return kind === "exit" ? { exitCode: Number(n), signal: null } : { exitCode: null, signal: SIGNAL_NAMES[Number(n)] ?? `SIG${n}` };
      }
      if (this.stopped && !this.alive()) return { exitCode: null, signal: "SIGKILL" };
      await Bun.sleep(5);
    }
  }

  alive(): boolean {
    try { process.kill(this.pid, 0); return true; } catch { return false; }
  }

  /** Kill the spawner and everything still in its process group. */
  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    try { process.kill(this.pid, "SIGTERM"); } catch { /* gone */ }
    for (let i = 0; i < 100 && this.alive(); i++) await Bun.sleep(10);
    try { closeSync(this.fd); } catch { /* closed */ }
  }
}

/** Windows (NOM-320): no fork, no `$0` rewrite and no fifo, so no `spec-sandbox` process. Every process is
 *  the test runner's own child, started directly, and its pid stands for the sandbox's parent (`sb.parentPid`,
 *  the tag). What only the POSIX spawner can do — a parent chain (`parentArgv`, `parents`), a stdin kept open,
 *  a closed stdout — throws here, so a case needing it fails and must be listed in spec/windows-skip.txt. */
class WindowsSpawner {
  readonly pid = process.pid;
  private children = new Map<number, Subprocess>();
  private stopped = false;

  constructor(_dir: string) {}

  spawn(req: SpawnRequest, _requestFile: string): { pid: number; ppid: number; parents: number[] } {
    if (this.stopped) throw new Error("spawner: the sandbox is closed");
    const unsupported = req.parents.length ? "a parent chain (parentArgv / parents)" : req.stdinFifo ? "a stdin kept open (keepStdinOpen)"
      : req.stdout === "closed" ? "a closed stdout" : undefined;
    if (unsupported) throw new Error(`spawner: ${unsupported} needs the POSIX spawner (fork, $0, fifos); not on Windows (spec/windows-skip.txt)`);
    const fds = [req.stdin ? openSync(req.stdin, "r") : undefined, openSync(req.stdout, "w"), openSync(req.stderr, "w")];
    let child: Subprocess;
    try {
      child = Bun.spawn(req.argv, { env: req.env, cwd: req.cwd, stdin: fds[0] ?? "ignore", stdout: fds[1]!, stderr: fds[2]!, windowsHide: true });
    } finally {
      for (const fd of fds) if (fd !== undefined) closeSync(fd);
    }
    const pid = child.pid;
    this.children.set(pid, child);
    void child.exited.then(() => {
      const sig = child.signalCode;
      writeFileSync(req.status, sig ? `signal ${constants.signals[sig] ?? 9}` : `exit ${child.exitCode ?? 0}`);
      this.children.delete(pid);
    });
    writeFileSync(req.pidfile, `${pid} ${this.pid}`);
    return { pid, ppid: this.pid, parents: [] };
  }

  async waitStatus(status: string): Promise<WaitStatus> {
    for (;;) {
      if (existsSync(status)) {
        const [kind, n] = readFileSync(status, "utf8").trim().split(" ");
        return kind === "exit" ? { exitCode: Number(n), signal: null } : { exitCode: null, signal: SIGNAL_NAMES[Number(n)] ?? `SIG${n}` };
      }
      if (this.stopped && !this.children.size) return { exitCode: null, signal: "SIGKILL" };
      await Bun.sleep(5);
    }
  }

  alive(): boolean {
    return !this.stopped;
  }

  /** Kill every child still running (Windows: TerminateProcess) and wait for them, at most ~1 s. */
  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    const left = [...this.children.values()];
    for (const c of left) c.kill();
    await Promise.race([Promise.all(left.map((c) => c.exited)), Bun.sleep(1000)]);
  }
}

// argv: <request fifo> <test runner pid> <dir>. Started with an empty environment (so `ps` of a parent
// shows nothing after its command line) from `perl -e`, whose long script text leaves room for $0.
const SPAWNER_PL = String.raw`
use strict; use warnings; use POSIX (); use JSON::PP ();
my ($fifo, $runner, $dir) = @ARGV;
open(STDIN, '<', '/dev/null'); open(STDOUT, '>', '/dev/null'); open(STDERR, '>>', "$dir/spawner.log");
my $pidfile = "$dir/spawner.pid";
my $first = fork() // die "fork: $!";
if ($first) { for (1 .. 1000) { exit 0 if -s $pidfile; select(undef, undef, undef, 0.01) } exit 1 }
POSIX::setsid();
exit 0 if fork() // die "fork: $!";
$0 = 'spec-sandbox';
sub put { my ($path, $text) = @_; open(my $f, '>', "$path.tmp") or return; print $f $text; close $f; rename("$path.tmp", $path) }
sub status_text { my $s = shift; ($s & 127) ? 'signal ' . ($s & 127) : 'exit ' . ($s >> 8) }
put($pidfile, $$);
my %own;    # direct children whose status this process reports: pid => status path
my $quit = 0;
$SIG{TERM} = sub { $quit = 1 };
$SIG{CHLD} = sub { };
$SIG{PIPE} = 'DEFAULT';
sysopen(my $req, $fifo, POSIX::O_RDWR()) or die "open $fifo: $!";
my $buf = '';

sub child {
  my ($r, $stdin) = @_;
  my @parents = @{ $r->{parents} };
  $SIG{TERM} = 'DEFAULT'; $SIG{CHLD} = 'DEFAULT';
  close($req);
  my @chain;
  for my $i (0 .. $#parents) {
    $0 = $parents[$i];
    push(@chain, $$);
    my $c = fork() // POSIX::_exit(127);
    next unless $c;
    if ($i == $#parents) { put($r->{pidfile}, "$c @chain"); waitpid($c, 0); put($r->{status}, status_text($?)) } else { waitpid($c, 0) }
    POSIX::_exit(0);
  }
  chdir($r->{cwd}) or do { print STDERR "spawner: chdir $r->{cwd}: $!\n"; POSIX::_exit(127) };
  %ENV = %{ $r->{env} };
  if ($stdin) { open(STDIN, '<&', $stdin) or POSIX::_exit(127) } else { open(STDIN, '<', $r->{stdin} // '/dev/null') or POSIX::_exit(127) }
  if ($r->{stdout} eq 'closed') { pipe(my $rd, my $wr) or POSIX::_exit(127); close($rd); open(STDOUT, '>&', $wr) or POSIX::_exit(127) }
  else { open(STDOUT, '>', $r->{stdout}) or POSIX::_exit(127) }
  open(STDERR, '>', $r->{stderr}) or POSIX::_exit(127);
  my @argv = @{ $r->{argv} };
  { no warnings 'exec'; exec { $argv[0] } @argv; }
  print STDERR "spawner: exec $argv[0]: $!\n";
  POSIX::_exit(127);
}

# The stdin feeder (keepStdinOpen): copies the harness's frames ("<byte count>\n" then the bytes) from the
# fifo to the child's pipe, and closes the pipe on the empty frame "0\n". EOF travels IN BAND because the
# fifo's own EOF is not reliable: now and then macOS never wakes a reader blocked in read() on a fifo once
# its last writer closes (NOM-344: about 1 in 5000 under load, reproduced with perl and /bin/cat alone; it
# left BS-AG-723's bridge waiting for an EOF that never came). A fifo EOF (the harness died) still ends it.
sub put_all {
  my ($fh, $s) = @_;
  while (length $s) {
    my $k = syswrite($fh, $s);
    unless (defined $k) { next if $! == POSIX::EINTR(); return 0 }
    substr($s, 0, $k, '');
  }
  return 1;
}

sub feed {
  my ($in, $out) = @_;
  my ($buf, $want) = ('', undef);
  for (;;) {
    if (defined $want && length $buf) {
      my $chunk = substr($buf, 0, $want, '');
      put_all($out, $chunk) or POSIX::_exit(0);
      $want -= length $chunk;
      $want = undef unless $want;
      next;
    }
    if (!defined $want && $buf =~ s/^(\d+)\n//) {
      POSIX::_exit(0) unless $1;
      $want = $1;
      next;
    }
    my $n = sysread($in, $buf, 65536, length $buf);
    next if !defined($n) && $! == POSIX::EINTR();
    POSIX::_exit(0) unless $n;
  }
}

sub spawn_one {
  my $path = shift;
  my $r = eval { open(my $f, '<', $path) or die "$!"; local $/; JSON::PP::decode_json(<$f>) };
  unless ($r) { print STDERR "spawner: bad request $path: $@\n"; return }
  my $stdin;
  if ($r->{stdinFifo}) {
    # The fifo is opened HERE, before the pid is reported (NOM-344). The harness may write a short line and
    # close it the moment it has the pid. A fifo whose ends are all closed drops what it held, and a feeder
    # that opened it only then waited forever for a writer, holding the child's stdin open: the child never
    # saw EOF. The harness holds the fifo open read-write until the pid arrives, so this open never blocks.
    open(my $fifo, '<', $r->{stdin}) or do { print STDERR "spawner: open $r->{stdin}: $!\n"; return };
    pipe($stdin, my $feed) or do { print STDERR "spawner: pipe: $!\n"; return };
    my $feeder = fork() // do { print STDERR "spawner: fork: $!\n"; return };
    if ($feeder == 0) {
      close($req); close($stdin);
      $SIG{TERM} = "DEFAULT"; $SIG{CHLD} = "DEFAULT";
      $0 = "spec-sandbox stdin";
      select(undef, undef, undef, $r->{feedDelayMs} / 1000) if $r->{feedDelayMs};
      feed($fifo, $feed);
    }
    close($feed); close($fifo);
  }
  my $pid = fork();
  unless (defined $pid) { print STDERR "spawner: fork: $!\n"; return }
  child($r, $stdin) if $pid == 0;
  close($stdin) if $stdin;
  return if @{ $r->{parents} };    # the innermost parent reports pid and status
  $own{$pid} = $r->{status};
  put($r->{pidfile}, "$pid $$");
}

until ($quit) {
  my $rin = ''; vec($rin, fileno($req), 1) = 1;
  if (select(my $rout = $rin, undef, undef, 0.05) > 0) {
    sysread($req, $buf, 65536, length $buf);
    spawn_one($1) while $buf =~ s/^([^\n]*)\n//;
  }
  while ((my $pid = waitpid(-1, POSIX::WNOHANG())) > 0) {
    my $status = delete $own{$pid};
    put($status, status_text($?)) if $status;
  }
  last unless kill(0, $runner) && -d $dir;
}
$SIG{TERM} = 'IGNORE';
kill('KILL', -getpgrp());
`;
