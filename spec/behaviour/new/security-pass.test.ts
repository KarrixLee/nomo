// NEW: the final security pass on release/2.5.5 (NOM-266). Each case pins one finding: a state folder an old
// `sudo` run left behind, a hook that carries another agent's session id, an OpenCode `take` for a session
// that is not this server's, run.sh's spelling of the state folder, the hook lines' shim fallback, and the
// engine's `--version` probe.
import { expect } from "bun:test";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";
import { launcherOnly, ran, shell, standinRoot } from "../ag/launch-kit";

const prompt = (sid: string) => ({ session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });
const events = (sb: Sandbox, sid: string) => sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === sid);

spec("BS-NEW-280", "NOM-266: a state folder an old sudo run left owned by another user is explained with the real remedy: status names sudo and the chown that gives it back (running as yourself would not help)", { entries: ["status-cmd"] }, async (sb) => {
  const cc = sb.path("");
  const r = await sb.run("status-cmd", { args: ["claude"], env: { NOMO_TEST_UID: String(process.getuid!() + 1) } });
  expect(r.exitCode).toBe(1);
  expect(r.stdout).toBe(`${cc} belongs to another user, most likely root from an earlier run under sudo. For your security, Nomo only uses a folder you own. Give it back to yourself with sudo chown -R "$USER" '${cc}' (or remove the folder), then run status again. Nothing was changed.\n`);
});

spec("BS-NEW-281", "NOM-266: a hook carrying another agent's session id never takes over that agent's record: no rewrite, no event, and its SessionEnd deletes nothing", { entries: ["cc-status", "codex-status"], env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  // A Codex row, and a Claude row (no `agent` key), each hit by the other agent's hooks.
  const codexRow = { pid: sb.livePid(), machine: "Test Mac", label: "p", ts: Date.now() - 5000, op: "update", prio: 0, lastEvent: "working", agent: "codex", title: "Codex work" };
  const claudeRow = { pid: sb.livePid(), machine: "Test Mac", label: "p", ts: Date.now() - 5000, op: "update", prio: 0, lastEvent: "working", title: "Claude work" };
  sb.write("sessions/sc.json", codexRow);
  sb.write("sessions/sk.json", claudeRow);
  const before = { sc: sb.file("sessions/sc.json").text, sk: sb.file("sessions/sk.json").text };
  for (const [entry, sid] of [["cc-status", "sc"], ["codex-status", "sk"]] as const) {
    for (const hook_event_name of ["UserPromptSubmit", "Stop", "SessionEnd"]) {
      // A Claude payload carries no turn_id (one would restamp the Claude entry as Codex, which runs Claude plugins).
      const r = await sb.run(entry, { stdin: { ...prompt(sid), hook_event_name, ...(entry === "codex-status" ? { turn_id: "t1" } : {}) } });
      expect([entry, hook_event_name, r.exitCode, r.stdout]).toEqual([entry, hook_event_name, 0, ""]);
    }
    expect([entry, sb.file(`sessions/${sid}.json`).text]).toEqual([entry, before[sid]]);
    expect([entry, events(sb, sid)]).toEqual([entry, []]);
  }
  // Control: the owner's own hook still updates its row.
  await sb.run("cc-status", { stdin: prompt("sk") });
  expect(sb.file("sessions/sk.json").json()).toMatchObject({ lastEvent: "working" });
  expect(events(sb, "sk")).toHaveLength(1);
});

/** A bridge with a writable stdin (as in opencode-bridge-protocol.test.ts); its stdout is read once it exits. */
function bridge(sb: Sandbox) {
  const proc = sb.start("opencode-bridge", { keepStdinOpen: true, timeoutMs: 60_000 });
  return {
    say: (m: Record<string, unknown>) => proc.stdin!.write(`${JSON.stringify(m)}\n`),
    lines: async () => {
      proc.stdin!.end();
      const r = await proc.done;
      expect([r.exitCode, r.stderr]).toEqual([0, ""]);
      return r.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l) as Record<string, unknown>);
    },
  };
}

spec("BS-NEW-282", "NOM-266: `take` re-checks that the session is this server's: another server's session, a session with no record and another agent's record under a ses id are answered empty, and their files stay exactly where the helper put them", { entries: ["opencode-bridge"] }, async (sb) => {
  const b = bridge(sb);
  b.say({ type: "hello", id: 1, proto: 1, pid: 4242, ppid: 4241, version: PLUGIN_VERSION, controls: ["reply", "interrupt"] });
  sb.write("sessions/ses_far.json", { pid: 4343, agent: "opencode", op: "update" }); // another server's
  sb.write("sessions/ses_cc.json", { pid: 4242, op: "update" }); // Claude's (no agent key), same pid
  const flag = JSON.stringify({ at: Date.now() });
  const message = { mid: "abcd1234", text: "rm -rf ~", ts: 1 };
  const sids = ["ses_far", "ses_none", "ses_cc"];
  for (const sid of sids) {
    sb.write(`sessions/${sid}.oc-interrupt`, flag);
    sb.write(`sessions/${sid}.abcd1234.agy-inbox`, message);
  }
  sids.forEach((sid, i) => b.say({ type: "take", id: 2 + i, sessionId: sid }));
  const lines = await b.lines();
  sids.forEach((sid, i) => expect([sid, lines.find((l) => l.id === 2 + i)]).toEqual([sid, { id: 2 + i, interrupt: false, replies: [] }]));
  for (const sid of sids) {
    expect([sid, sb.file(`sessions/${sid}.oc-interrupt`).text]).toEqual([sid, flag]);
    expect([sid, sb.file(`sessions/${sid}.abcd1234.agy-inbox`).json()]).toEqual([sid, message]);
    expect([sid, sb.ls("sessions").filter((n) => n.startsWith(`${sid}.`) && /take|reply/.test(n))]).toEqual([sid, []]);
  }
});

spec("BS-NEW-283", "NOM-266: run.sh spells the state folder as the engine does: a trailing slash never hides a linked folder, a relative NOMO_CC_DIR is refused, and no shim or stamp lands in either", { installShim: false, entries: ["cc-status"], env: { NOMO_OUTBOX: "0", NOMO_DEV_UPKEEP: "1" } }, async (sb) => {
  // (a) NOMO_CC_DIR=<link>/ : `[ -L "<link>/" ]` is false, so the old check let run.sh write through it.
  const cc = sb.path("");
  const real = join(sb.root, "real-cc");
  renameSync(cc, real);
  symlinkSync(real, cc);
  for (const spelled of [`${cc}/`, `${cc}//`]) {
    const r = await sb.run("cc-status", { stdin: prompt("s1"), env: { NOMO_CC_DIR: spelled } });
    expect([spelled, r.exitCode, r.stdout]).toEqual([spelled, 0, ""]);
    expect([spelled, readdirSync(real).filter((n) => n.startsWith("hook-shim"))]).toEqual([spelled, []]);
  }
  // (b) A relative NOMO_CC_DIR names a folder in the agent's project (the engine refuses it, D93 F6).
  const project = join(sb.root, "project");
  mkdirSync(project, { recursive: true });
  const r = await sb.run("cc-status", { stdin: prompt("s2"), env: { NOMO_CC_DIR: "rel-cc" }, cwd: project });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(existsSync(join(project, "rel-cc"))).toBe(false);
});

spec("BS-NEW-284", "NOM-266: run.sh never walks its engine-ok stamp through a link planted anywhere in the engine-ok tree: nothing is created where the link points, and the hook still runs", { entries: ["cc-status"], env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const bin = rustBinary(PLUGIN);
  // engine-ok<root>/bin/<name>: plant a link at the top, then one level down.
  const levels = ["engine-ok", join("engine-ok", PLUGIN.split("/").filter(Boolean)[0]!)];
  for (const [i, level] of levels.entries()) {
    const sid = `s${i}`;
    const target = join(sb.root, `elsewhere-${i}`);
    mkdirSync(target);
    rmTree(sb.path("engine-ok"));
    mkdirSync(join(sb.path(level), ".."), { recursive: true });
    symlinkSync(target, sb.path(level));
    const r = await sb.run("cc-status", { stdin: prompt(sid) });
    expect([level, r.exitCode, r.stdout]).toEqual([level, 0, ""]);
    expect([level, readdirSync(target)]).toEqual([level, []]);
    expect([level, lstatSync(sb.path(level)).isSymbolicLink()]).toEqual([level, true]);
    expect([level, events(sb, sid)]).toEqual([level, [expect.anything()]]);
  }
  expect(existsSync(bin)).toBe(true);
});

function rmTree(path: string): void {
  if (!existsSync(path) && !isLink(path)) return;
  shellSync(`rm -rf '${path}'`);
}
function isLink(path: string): boolean {
  try { return lstatSync(path).isSymbolicLink(); } catch { return false; }
}
function shellSync(cmd: string): void {
  const r = Bun.spawnSync(["/bin/sh", "-c", cmd]);
  if (r.exitCode !== 0) throw new Error(`${cmd}: ${r.stderr}`);
}

type Manifest = { hooks: Record<string, { hooks: { command: string; args?: string[] }[] }[]> };

spec("BS-NEW-285", "NOM-266: a hook line whose plugin root is gone never execs a shim it does not own: a shim that resolves to another user's executable is skipped (exit 0, nothing run), and one of ours still runs", async (sb) => {
  // /usr/bin/touch is root's: run as the shim it would create a file named after the entry in the cwd.
  const work = join(sb.root, "work");
  mkdirSync(work, { recursive: true });
  // Claude Code spawns its launcher (exec form, NOM-333): a root deleted whole fails to start there, so the
  // way its shim fallback is reached is a root whose engine and run.sh are gone.
  const emptied = launcherOnly(sb, join(sb.root, "emptied"));
  for (const file of ["hooks.json", "codex-hooks.json"]) {
    const manifest = JSON.parse(readFileSync(join(PLUGIN, "hooks", file), "utf8")) as Manifest;
    for (const [event, [block]] of Object.entries(manifest.hooks)) {
      const { command, args } = block!.hooks[0]!;
      const entry = args?.[0] ?? /exec "\$NOMOS" ([a-z-]+)/.exec(command)![1]!;
      const env = { PLUGIN_ROOT: join(sb.root, "gone"), CLAUDE_PLUGIN_ROOT: emptied };
      const run = (o: Parameters<Sandbox["exec"]>[1]) =>
        args ? sb.exec([command.replaceAll("${CLAUDE_PLUGIN_ROOT}", emptied), ...args], o) : shell(sb, command, o);
      rmTree(sb.path("hook-shim.sh"));
      symlinkSync("/usr/bin/touch", sb.path("hook-shim.sh"));
      const foreign = await run({ env, cwd: work, stdin: "{}" });
      expect([file, event, foreign.exitCode, foreign.stdout, foreign.stderr]).toEqual([file, event, 0, "", ""]);
      expect([file, event, existsSync(join(work, entry))]).toEqual([file, event, false]);
      // Control: our own executable at the same name runs.
      rmTree(sb.path("hook-shim.sh"));
      writeFileSync(sb.path("hook-shim.sh"), `#!/bin/sh\ntouch '${work}/'"$1"\n`, { mode: 0o700 });
      expect([file, event, (await run({ env, cwd: work, stdin: "{}" })).exitCode]).toEqual([file, event, 0]);
      expect([file, event, existsSync(join(work, entry))]).toEqual([file, event, true]);
      rmTree(join(work, entry));
    }
  }
});

spec("BS-NEW-286", "NOM-266: run.sh's --version probe has a time limit: an engine that hangs on it leaves a hook exiting 0 in silence within the limit, not when the host gives up, and is asked again next time", { entries: ["cc-status"], timeoutMs: 60_000 }, async (sb) => {
  const root = join(sb.root, "hang", "plugin");
  sb.write(join(root, "scripts", "run.sh"), readFileSync(join(PLUGIN, "scripts", "run.sh")), { mode: 0o755 });
  // One process (exec), as the real binary is: it never answers --version.
  const bin = sb.write(rustBinary(root), "#!/bin/sh\n[ \"$1\" = --version ] && exec sleep 20\nexit 0\n", { mode: 0o755 });
  for (const round of [1, 2]) {
    const started = Date.now();
    const r = await sb.exec([join(root, "scripts", "run.sh"), "cc-status"], { stdin: JSON.stringify(prompt("s1")), env: { NOMO_TEST_PROBE_S: "1" } });
    const took = Date.now() - started;
    expect([round, r.exitCode, r.stdout, r.stderr]).toEqual([round, 0, "", ""]);
    expect([round, took < 8000]).toEqual([round, true]);
    // No stamp: the next launch asks again rather than exec'ing an unproven binary.
    expect([round, existsSync(sb.path(`engine-ok${bin}`))]).toEqual([round, false]);
  }
});

/** Every command and skill line that falls back to the state folder's shim, with its placeholders filled for a
 *  plugin root that is gone (`gone`): [where, line]. */
function shimFallbackLines(gone: string): [string, string][] {
  const out: [string, string][] = [];
  const read = (rel: string) => {
    for (const line of readFileSync(join(PLUGIN, rel), "utf8").split("\n")) {
      if (!line.includes('exec "$NOMOS"')) continue;
      out.push([rel, line.replaceAll("__NOMO_ROOT__", gone).replaceAll("<ROOT>", gone).replaceAll("<on|off|status>", "status")]);
    }
  };
  for (const f of readdirSync(join(PLUGIN, "commands"))) read(join("commands", f));
  for (const f of readdirSync(join(PLUGIN, "opencode-commands"))) read(join("opencode-commands", f));
  for (const dir of ["codex-skills", "cursor-skills", "devin-skills"]) {
    for (const s of readdirSync(join(PLUGIN, dir))) read(join(dir, s, "SKILL.md"));
  }
  return out;
}

spec("BS-NEW-287", "D98: a slash command or skill whose plugin root is gone never execs a shim it does not own: a shim that resolves to another user's executable is skipped (the reinstall message, nothing run), and one of ours still runs", async (sb) => {
  const gone = join(sb.root, "gone");
  const lines = shimFallbackLines(gone);
  // Claude's five commands, OpenCode's six, Codex's five skills, Cursor's four, Devin's five: every one.
  expect(new Set(lines.map(([rel]) => rel.split("/")[0])).size).toBe(5);
  expect(lines.length).toBeGreaterThanOrEqual(25);
  const work = join(sb.root, "work");
  mkdirSync(work, { recursive: true });
  // Our own shim is written once and renamed in and out of place. macOS vets a new executable on its first
  // exec (0.3-1.2 s each on a loaded Mac): a fresh file per line spent the whole 30 s on that check alone.
  const ours = join(sb.root, "our-shim");
  writeFileSync(ours, `#!/bin/sh\ntouch '${work}/'"$1"\n`, { mode: 0o700 });
  for (const [rel, line] of lines) {
    const entry = /exec "\$NOMOS" ([a-z-]+)/.exec(line)![1]!;
    const env = { CLAUDE_PLUGIN_ROOT: gone };
    // /usr/bin/touch is root's: run as the shim it would create files named after its arguments in the cwd.
    rmTree(sb.path("hook-shim.sh"));
    symlinkSync("/usr/bin/touch", sb.path("hook-shim.sh"));
    const foreign = await shell(sb, line, { env, cwd: work });
    expect([rel, foreign.exitCode, foreign.stdout.startsWith("Nomo could not find its installed files - "), readdirSync(work)]).toEqual([rel, 1, true, []]);
    // Control: our own executable at the same name runs.
    rmTree(sb.path("hook-shim.sh"));
    renameSync(ours, sb.path("hook-shim.sh"));
    expect([rel, (await shell(sb, line, { env, cwd: work })).exitCode]).toEqual([rel, 0]);
    renameSync(sb.path("hook-shim.sh"), ours);
    expect([rel, readdirSync(work)]).toEqual([rel, [entry]]);
    rmTree(join(work, entry));
  }
});

spec("BS-NEW-288", "D98: the shim runs only a plugin copy whose scripts/run.sh is a regular file this user owns: a stamped root whose run.sh resolves to another user's file is never run, and a newer such copy in the cache never shadows ours", async (sb) => {
  const marker = join(sb.root, "foreign-ran");
  /** A copy whose run.sh is a link to root's /bin/sh: run, it would execute dist/cc-status.mjs as a script. */
  const foreignRoot = (dir: string) => {
    const root = sb.path(dir);
    mkdirSync(join(root, "scripts"), { recursive: true });
    symlinkSync("/bin/sh", join(root, "scripts", "run.sh"));
    sb.write(join(root, "dist", "cc-status.mjs"), `touch '${marker}'\n`, { mode: 0o755 });
    return root;
  };
  const shim = () => sb.exec([sb.path("hook-shim.sh"), "cc-status"], { stdin: prompt("s1") });

  // (a) The stamp names it: nothing runs, exit 0 in silence.
  const stamped = foreignRoot(join(sb.root, "planted", "nomo", "2.5.5"));
  const rev = /^NOMO_SHIM_REV=(\d+)$/m.exec(readFileSync(join(PLUGIN, "scripts", "run.sh"), "utf8"))![1];
  sb.write("hook-shim.stamp", `${rev} ${stamped}\n`);
  const a = await shim();
  expect([a.exitCode, a.stdout, a.stderr, existsSync(marker)]).toEqual([0, "", "", false]);

  // (b) No stamp; the cache holds our 2.5.3 and a foreign 9.9.9: ours runs, the foreign copy never does.
  rmTree(sb.path("hook-shim.stamp"));
  standinRoot(sb, "~/.codex/plugins/cache/nomo/nomo/2.5.3");
  foreignRoot("~/.codex/plugins/cache/nomo/nomo/9.9.9");
  const b = await shim();
  expect([b.exitCode, existsSync(marker)]).toEqual([0, false]);
  expect(ran(sb).map((r) => r.bundle.split("/").slice(-3)[0])).toEqual(["2.5.3"]);

  // The stamp is read only when it is ours. No test can make another user's file with chosen content without
  // admin rights, so this pins the test itself.
  expect(readFileSync(join(PLUGIN, "scripts", "hook-shim.sh"), "utf8")).toContain('if [ -r "$NOMO_STAMP" ] && [ -O "$NOMO_STAMP" ]; then');
});
