// AG: antigravity-approve.sh — the approval wrapper. Whatever the bundle does, Antigravity gets exactly
// one of the three lines Nomo sends, and exit 0. Driven with a stub run.sh in a throwaway plugin root.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Sandbox } from "../../harness";

const FALLBACK = '{"decision":"allow"}\n';
const RUN = {
  conversationId: "c0ffee00-0000-4000-8000-000000000001", workspacePaths: ["/w/proj"],
  toolCall: { name: "run_command", args: { CommandLine: "rm -rf build" } },
};

/** A plugin root holding the real wrapper and a run.sh stub whose body is `script`. Returns the wrapper. */
function wrapperWith(sb: Sandbox, script: string): string {
  const root = join(sb.root, `agy-${Math.random().toString(36).slice(2)}`);
  mkdirSync(join(root, "scripts"), { recursive: true });
  copyFileSync(join(PLUGIN, "scripts/antigravity-approve.sh"), join(root, "scripts/antigravity-approve.sh"));
  sb.write(join(root, "scripts/run.sh"), `#!/bin/sh\n${script}\n`, { mode: 0o755 });
  return join(root, "scripts/antigravity-approve.sh");
}
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };

spec("BS-AG-199", "only the three shapes Nomo sends pass; everything else becomes the fallback; stdin reaches the bundle", async (sb) => {
  for (const script of [
    "echo noise; echo err >&2; exit 3",
    "exit 0",
    "echo garbage",
    "echo '{}'",
    `echo '{"decision":"auto_approve"}'; echo '{"decision":"auto_approve"}'`,
    `echo '{"decision":"force_ask"}'`,
    `echo '{"decision":"auto_approve","overwrite":{}}'`,
  ]) {
    const r = await sb.exec([wrapperWith(sb, script)], { stdin: RUN });
    expect([script, r.exitCode, r.stdout]).toEqual([script, 0, FALLBACK]);
  }
  for (const line of ['{"decision":"auto_approve"}', '{"decision":"deny","reason":"no \\"thanks\\""}', '{"decision":"allow"}']) {
    const r = await sb.exec([wrapperWith(sb, `cat >/dev/null; printf '%s\\n' '${line}'`)], { stdin: RUN });
    expect([r.exitCode, r.stdout]).toEqual([0, `${line}\n`]);
  }
  const r = await sb.exec([wrapperWith(sb, `grep -q run_command && echo '{"decision":"auto_approve"}'`)], { stdin: RUN });
  expect(r.stdout).toBe('{"decision":"auto_approve"}\n');
});

spec("BS-AG-200", "a bundle that hangs is killed by the guard (NOMO_AGY_GUARD_S) → the fallback, well inside the timeout", async (sb) => {
  const r = await sb.exec([wrapperWith(sb, `sleep 30; echo '{"decision":"auto_approve"}'`)], { stdin: RUN, env: { NOMO_AGY_GUARD_S: "1" } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe(FALLBACK);
  expect(r.ms).toBeLessThan(10_000);
});

spec("BS-AG-201", "TERM, INT or HUP to the wrapper: one fallback line, exit 0, bundle and guard gone", async (sb) => {
  for (const sig of ["SIGTERM", "SIGINT", "SIGHUP"] as const) {
    const bundlePid = join(sb.root, `bundle-${sig}.pid`);
    const wrapperPid = join(sb.root, `wrapper-${sig}.pid`);
    const wrapper = wrapperWith(sb, `echo $$ > '${bundlePid}'\nexec sleep 30`);
    const run = sb.exec(["/bin/sh", "-c", `echo $$ > '${wrapperPid}'; exec '${wrapper}'`], { stdin: RUN });
    const bundle = await sb.waitFor(() => Number(sb.file(bundlePid).text.trim()), { what: "the stub bundle started" });
    const pid = Number(sb.file(wrapperPid).text.trim());
    const kids = () => (spawnSync("/usr/bin/pgrep", ["-P", String(pid)], { encoding: "utf8" }).stdout ?? "").trim().split("\n").filter(Boolean).map(Number);
    const children = await sb.waitFor(() => { const k = kids(); return k.length === 2 && k; }, { what: "the bundle and the kill guard" });
    expect(children).toContain(bundle);

    process.kill(pid, sig);
    const r = await run;
    expect([sig, r.exitCode, r.stdout]).toEqual([sig, 0, FALLBACK]);
    await Bun.sleep(300);
    expect([sig, children.filter(alive)]).toEqual([sig, []]);
  }
});
