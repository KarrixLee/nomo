// AG: antigravity-hook.sh (status wrapper) — what hooks.json runs. It prints `{}` at once and runs the
// bundle detached, unless the phone has something for THIS conversation; then it passes the bundle's
// first line through only when it is exactly that event's shape. The bundle is a stub run.sh here.
import { expect } from "bun:test";
import { existsSync, mkdirSync } from "node:fs";
import { basename, join } from "node:path";
import { rustBinary, spec, type Sandbox } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const INJECT = '{"injectSteps":[{"userMessage":"hi"}]}';
const CONTINUE = '{"decision":"continue","reason":"x"}';
const payload = JSON.stringify({ conversationId: CONV, workspacePaths: ["/w/proj"] });

/** A plugin copy whose run.sh is `body` (sh); returns the wrapper path. Under rust the copy has an engine
 *  binary, which the wrapper starts instead of run.sh (plan 4.1), so the same stub stands in for it too: the
 *  event is `$2` either way (`run.sh <dist>/antigravity-status.mjs <Event>`, `nomo-… antigravity-status <Event>`).
 *
 *  macOS assesses a freshly written executable on its first exec (0.4-0.9 s measured on a busy Mac, more in
 *  Low Power Mode, against ~20 ms for every exec after it). That is the OS's one-off cost for a new file, not
 *  the wrapper's work, and it used to land inside the `< 1 s` checks below. So each new file is exec'd once
 *  off the clock: the stub with `__warm` as its event (its first line exits at once), and the wrapper with
 *  `__warm` as its event (no sync path: it prints {} and detaches the stub, which exits). */
async function wrapperWith(sb: Sandbox, body: string): Promise<{ hook: string; setRun(body: string): Promise<void> }> {
  const root = sb.pluginCopy();
  const hook = join(root, "scripts/antigravity-hook.sh");
  const runSh = join(root, "scripts/run.sh");
  const bin = join(root, "bin", basename(rustBinary(root)));
  const setRun = async (b: string) => {
    for (const f of existsSync(bin) ? [runSh, bin] : [runSh]) {
      sb.write(f, `#!/bin/sh\n[ "$2" = __warm ] && exit 0\n${b}\n`, { mode: 0o755 });
      await sb.exec([f, "-", "__warm"]);
    }
  };
  await setRun(body);
  await sb.exec([hook, "__warm"]);
  return { hook, setRun };
}

spec("BS-AG-170", "the fast path answers {} at once and hands the exact payload and its own parent pid to the bundle", async (sb) => {
  const out = join(sb.root, "out");
  mkdirSync(out);
  const { hook } = await wrapperWith(sb, `sleep 2; cat > '${out}'/got.$2; echo "$NOMO_HOOK_PPID" > '${out}'/ppid.$2`);
  const events = ["PreInvocation", "PostInvocation", "PostToolUse", "Stop"];
  for (const ev of events) {
    const r = await sb.exec([hook, ev], { stdin: payload });
    expect([ev, r.exitCode, r.stdout]).toEqual([ev, 0, "{}\n"]);
    expect(r.ms).toBeLessThan(1_000);
  }
  for (const ev of events) {
    await sb.waitFor(() => sb.file(join(out, `ppid.${ev}`)).text, { what: `the detached bundle for ${ev}` });
    expect(sb.file(join(out, `got.${ev}`)).text).toBe(payload);
    expect(sb.file(join(out, `ppid.${ev}`)).text).toBe(`${sb.parentPid}\n`);
  }
});

spec("BS-AG-172", "a Claude flag or another conversation's stop flag keeps PostInvocation on the fast path", async (sb) => {
  const { hook } = await wrapperWith(sb, `sleep 2; printf '%s\\n' '{"terminationBehavior":"terminate"}'`);
  sb.write(`sessions/${CONV}.interrupt`, { at: Date.now() });
  sb.write("sessions/feedface-0000-4000-8000-000000000009.agy-interrupt", { at: Date.now() });
  const r = await sb.exec([hook, "PostInvocation"], { stdin: payload });

  expect([r.exitCode, r.stdout]).toEqual([0, "{}\n"]);
  expect(r.ms).toBeLessThan(1_000);
});

spec("BS-AG-173", "with a reply queued, PreInvocation passes only injectSteps and Stop only continue; everything else is {}", async (sb) => {
  sb.write(`sessions/${CONV}.mid-00001.agy-inbox`, { mid: "mid-00001", text: "hi", ts: 1 });
  const { hook, setRun } = await wrapperWith(sb, ":");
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
    await setRun(body);
    const r = await sb.exec([hook, ev], { stdin: payload });
    expect([ev, body, r.exitCode, r.stdout]).toEqual([ev, body, 0, want]);
  }

  // A FOREIGN conversation's inbox: fast path.
  const other = JSON.stringify({ conversationId: "feedface-0000-4000-8000-000000000009" });
  await setRun(`sleep 2; printf '%s\\n' '${INJECT}'`);
  const r = await sb.exec([hook, "PreInvocation"], { stdin: other });
  expect([r.exitCode, r.stdout]).toEqual([0, "{}\n"]);
  expect(r.ms).toBeLessThan(1_000);
});

spec("BS-AG-174", "a sync run returns at the bundle's first line, not when the bundle exits", async (sb) => {
  sb.write(`sessions/${CONV}.mid-00001.agy-inbox`, { mid: "mid-00001", text: "hi", ts: 1 });
  const { hook, setRun } = await wrapperWith(sb, `printf '%s\\n' '${INJECT}'; sleep 2`);
  const a = await sb.exec([hook, "PreInvocation"], { stdin: payload });
  expect([a.exitCode, a.stdout]).toEqual([0, `${INJECT}\n`]);
  expect(a.ms).toBeLessThan(1_000);

  await setRun("echo; sleep 2");
  const b = await sb.exec([hook, "PreInvocation"], { stdin: payload });
  expect([b.exitCode, b.stdout]).toEqual([0, "{}\n"]);
  expect(b.ms).toBeLessThan(1_000);
});

spec("BS-AG-175", "no private temp file (bad TMPDIR): {} and the bundle is never run", async (sb) => {
  const marks = join(sb.root, "marks");
  mkdirSync(marks);
  const { hook } = await wrapperWith(sb, `: > '${marks}'/ran.$2`);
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
  const { hook } = await wrapperWith(sb, "echo noise; echo err >&2; exit 3");
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  sb.write(`sessions/${CONV}.mid-00001.agy-inbox`, { mid: "mid-00001", text: "hi", ts: 1 });
  for (const ev of ["SessionStart", "PreInvocation", "PostInvocation", "PostToolUse", "Stop"]) {
    const r = await sb.exec([hook, ev], { stdin: payload });
    expect([ev, r.exitCode, r.stdout, r.stderr]).toEqual([ev, 0, "{}\n", ""]);
  }
});
