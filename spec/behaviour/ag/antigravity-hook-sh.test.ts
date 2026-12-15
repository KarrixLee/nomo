// AG: antigravity-hook.sh (status wrapper) — what hooks.json runs. It prints `{}` at once and runs the
// bundle detached, unless the phone has something for THIS conversation; then it passes the bundle's
// first line through only when it is exactly that event's shape. The bundle is a stub run.sh here.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdirSync, openSync, writeSync } from "node:fs";
import { basename, join } from "node:path";
import { rustBinary, spec, type Sandbox } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const INJECT = '{"injectSteps":[{"userMessage":"hi"}]}';
const CONTINUE = '{"decision":"continue","reason":"x"}';
const payload = JSON.stringify({ conversationId: CONV, workspacePaths: ["/w/proj"] });

/** A plugin copy whose run.sh is `body` (sh); returns the wrapper path. Under rust the copy has an engine
 *  binary, which the wrapper starts instead of run.sh (plan 4.1), so the same stub stands in for it too: the
 *  event is `$2` either way (`run.sh <dist>/antigravity-status.mjs <Event>`, `nomo-… antigravity-status <Event>`). */
function wrapperWith(sb: Sandbox, body: string): { hook: string; setRun(body: string): void } {
  const root = sb.pluginCopy();
  const bin = join(root, "bin", basename(rustBinary(root)));
  const setRun = (b: string) => {
    for (const f of [join(root, "scripts/run.sh"), ...(existsSync(bin) ? [bin] : [])]) sb.write(f, `#!/bin/sh\n${b}\n`, { mode: 0o755 });
  };
  setRun(body);
  return { hook: join(root, "scripts/antigravity-hook.sh"), setRun };
}

/** Wait until no process started from the sandbox is left (no command line under its root): every wrapper
 *  and stub bundle has exited by itself. */
async function settled(sb: Sandbox): Promise<void> {
  const left = () => (spawnSync("/bin/ps", ["-axo", "args="], { encoding: "utf8" }).stdout ?? "").split("\n").some((l) => l.includes(sb.root));
  await sb.waitFor(() => !left(), { what: "every wrapper and bundle to exit", intervalMs: 50 });
}

/** A gate the stub bundle blocks on (`hold`: a read from a FIFO) until the case calls `release`. "The wrapper
 *  returned before the bundle finished" is then shown by ORDER, not by a clock: a held bundle cannot finish,
 *  so a wrapper that waited for it would never return (the exec's own 15 s kill fails the case), and `passed`
 *  is still false when it does. A `< 1 s` bound under a `sleep 2` bundle flaked on a loaded CI runner (NOM-399).
 *  `release(n)` lets n held bundles through, then waits until they have exited (`settled`). */
let gates = 0;
function gate(sb: Sandbox) {
  const fifo = join(sb.root, `gate.${++gates}`);
  const mk = spawnSync("/usr/bin/mkfifo", [fifo]);
  if (mk.status !== 0) throw new Error(`mkfifo ${fifo}: ${mk.stderr}`);
  return {
    hold: `read _ < '${fifo}'; : >> '${fifo}.passed'`,
    passed: () => existsSync(`${fifo}.passed`),
    async release(n = 1) {
      const fd = openSync(fifo, "r+"); // read-write: opens at once and keeps the lines until every held bundle reads one
      try {
        writeSync(fd, "go\n".repeat(n));
        await settled(sb);
      } finally {
        closeSync(fd);
      }
    },
  };
}

spec("BS-AG-170", "the fast path answers {} at once and hands the exact payload and its own parent pid to the bundle", async (sb) => {
  const out = join(sb.root, "out");
  mkdirSync(out);
  const g = gate(sb);
  const { hook } = wrapperWith(sb, `${g.hold}; cat > '${out}'/got.$2; echo "$NOMO_HOOK_PPID" > '${out}'/ppid.$2`);
  const events = ["PreInvocation", "PostInvocation", "PostToolUse", "Stop"];
  for (const ev of events) {
    const r = await sb.exec([hook, ev], { stdin: payload });
    expect([ev, r.exitCode, r.stdout, g.passed()]).toEqual([ev, 0, "{}\n", false]);
  }
  await g.release(events.length);
  for (const ev of events) {
    await sb.waitFor(() => sb.file(join(out, `ppid.${ev}`)).text, { what: `the detached bundle for ${ev}` });
    expect(sb.file(join(out, `got.${ev}`)).text).toBe(payload);
    expect(sb.file(join(out, `ppid.${ev}`)).text).toBe(`${sb.parentPid}\n`);
  }
});

spec("BS-AG-172", "a Claude flag or another conversation's stop flag keeps PostInvocation on the fast path", async (sb) => {
  const g = gate(sb);
  const { hook } = wrapperWith(sb, `${g.hold}; printf '%s\\n' '{"terminationBehavior":"terminate"}'`);
  sb.write(`sessions/${CONV}.interrupt`, { at: Date.now() });
  sb.write("sessions/feedface-0000-4000-8000-000000000009.agy-interrupt", { at: Date.now() });
  const r = await sb.exec([hook, "PostInvocation"], { stdin: payload });

  expect([r.exitCode, r.stdout, g.passed()]).toEqual([0, "{}\n", false]);
  await g.release();
});

spec("BS-AG-173", "with a reply queued, PreInvocation passes only injectSteps and Stop only continue; everything else is {}", async (sb) => {
  sb.write(`sessions/${CONV}.mid-00001.agy-inbox`, { mid: "mid-00001", text: "hi", ts: 1 });
  const { hook, setRun } = wrapperWith(sb, ":");
  const cases: [string, string, string][] = [
    ["PreInvocation", `printf '%s\\n' '${INJECT}'`, `${INJECT}\n`],
    ["Stop", `printf '%s\\n' '${CONTINUE}'`, `${CONTINUE}\n`],
    ["PreInvocation", `printf '%s\\n' '${CONTINUE}'`, "{}\n"],
    ["Stop", `printf '%s\\n' '${INJECT}'`, "{}\n"],
    ["PreInvocation", `echo noise; printf '%s\\n' '${INJECT}'`, "{}\n"],
    ["Stop", "echo garbage", "{}\n"],
    ["PreInvocation", "echo", "{}\n"],
    ["Stop", "kill -9 $$", "{}\n"],
    ["PostToolUse", `printf '%s\\n' '${INJECT}'`, "{}\n"],
    ["PostToolUse", `printf '%s\\n' '${CONTINUE}'`, "{}\n"],
  ];
  for (const [ev, body, want] of cases) {
    setRun(body);
    const r = await sb.exec([hook, ev], { stdin: payload });
    expect([ev, body, r.exitCode, r.stdout]).toEqual([ev, body, 0, want]);
  }

  // A FOREIGN conversation's inbox: fast path.
  const other = JSON.stringify({ conversationId: "feedface-0000-4000-8000-000000000009" });
  await settled(sb); // the fast-path bundles above, which a slow machine may start late, must not run the gated stub
  const g = gate(sb);
  setRun(`${g.hold}; printf '%s\\n' '${INJECT}'`);
  const r = await sb.exec([hook, "PreInvocation"], { stdin: other });
  expect([r.exitCode, r.stdout, g.passed()]).toEqual([0, "{}\n", false]);
  await g.release();
});

spec("BS-AG-174", "a sync run returns at the bundle's first line, not when the bundle exits", async (sb) => {
  sb.write(`sessions/${CONV}.mid-00001.agy-inbox`, { mid: "mid-00001", text: "hi", ts: 1 });
  const g = gate(sb);
  const { hook, setRun } = wrapperWith(sb, `printf '%s\\n' '${INJECT}'; ${g.hold}`);
  const a = await sb.exec([hook, "PreInvocation"], { stdin: payload });
  expect([a.exitCode, a.stdout, g.passed()]).toEqual([0, `${INJECT}\n`, false]);
  await g.release();
  expect(g.passed()).toBe(true);

  const g2 = gate(sb);
  setRun(`echo; ${g2.hold}`);
  const b = await sb.exec([hook, "PreInvocation"], { stdin: payload });
  expect([b.exitCode, b.stdout, g2.passed()]).toEqual([0, "{}\n", false]);
  await g2.release();
  expect(g2.passed()).toBe(true);
});

spec("BS-AG-175", "no private temp file (bad TMPDIR): {} and the bundle is never run", async (sb) => {
  const marks = join(sb.root, "marks");
  mkdirSync(marks);
  const { hook } = wrapperWith(sb, `: > '${marks}'/ran.$2`);
  const locked = join(sb.root, "locked");
  mkdirSync(locked, { mode: 0o500 });
  for (const [ev, tmpdir] of [["Stop", join(sb.root, "no-such-dir")], ["PostToolUse", locked]]) {
    const r = await sb.exec([hook, ev], { stdin: payload, env: { TMPDIR: tmpdir } });
    expect([ev, r.exitCode, r.stdout]).toEqual([ev, 0, "{}\n"]);
  }
  // A control run with a usable TMPDIR: once its detached bundle has run, the refused ones would have too.
  await sb.exec([hook, "PreInvocation"], { stdin: payload });
  await sb.waitFor(() => sb.ls(marks).includes("ran.PreInvocation"), { what: "the control run's bundle" });
  expect(sb.ls(marks)).toEqual(["ran.PreInvocation"]);
});

spec("BS-AG-176", "a bundle that crashes or prints noise still leaves {} and exit 0, on the fast and the sync path", async (sb) => {
  const { hook } = wrapperWith(sb, "echo noise; echo err >&2; exit 3");
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  sb.write(`sessions/${CONV}.mid-00001.agy-inbox`, { mid: "mid-00001", text: "hi", ts: 1 });
  for (const ev of ["SessionStart", "PreInvocation", "PostInvocation", "PostToolUse", "Stop"]) {
    const r = await sb.exec([hook, ev], { stdin: payload });
    expect([ev, r.exitCode, r.stdout, r.stderr]).toEqual([ev, 0, "{}\n", ""]);
  }
});
