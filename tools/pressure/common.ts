// Shared pieces of the pressure rounds (tools/pressure/README.md). A round is one driver process per engine:
// `NOMO_ENGINE=<ts|rust> bun tools/pressure/<round>.ts <outdir>`. It builds a spec sandbox (temp HOME and
// state dir, the fake relay, the test pairing; LAN off), starts that sandbox's helper, writes
// `<engine>.pid`, runs its script, writes `<engine>.done` and then waits for SIGTERM, which closes the
// sandbox (every process it started is killed, the temp dir removed). Nothing touches the real
// ~/.config/cc-status, an agent's config or the real relay.
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Sandbox } from "../../spec/harness/sandbox";
import { ENGINE, entryArgv as runShArgv, rustBinary } from "../../spec/harness/engine";

export { ENGINE };
export const OUT = process.argv[2] ?? "";
export const P = (name: string) => join(OUT, `${ENGINE}.${name}`);
export const log = (msg: string) => appendFileSync(P("log"), `${Math.floor(Date.now() / 1000)} ${msg}\n`);
/** Shrinks every duration of a round (smoke runs); 1 = the full round. */
export const SCALE = Number(process.env.PRESSURE_SCALE ?? 1);

/** The hook command line a real hook uses: since option B (NOM-245) the lines start the engine binary
 *  directly; the TypeScript line goes through run.sh. */
export const hookArgv = (entry: string, args: string[] = []) => (ENGINE === "rust" ? [rustBinary(), entry, ...args] : runShArgv(entry, args));

/** A paired sandbox with a long-lived helper (no idle exit during the round), LAN off. */
export async function startRound(extraEnv: Record<string, string> = {}) {
  if (!OUT) throw new Error("usage: NOMO_ENGINE=<ts|rust> bun tools/pressure/<round>.ts <outdir> (run.ts does this)");
  const sb = await Sandbox.create({ helper: true, env: { NOMO_NO_SERVICES: "lan", NOMO_IDLE_GRACE_MS: "10800000", ...extraEnv } });
  // The engine under test, recorded so a result names its build.
  const bin = ENGINE === "rust" ? rustBinary() : join(import.meta.dir, "../../plugin/dist/cc-watchdog.mjs");
  writeFileSync(P("build"), `${ENGINE} ${Bun.hash(readFileSync(bin)).toString(16)}\n`);
  let stopping = false;
  const shutdown = async () => {
    if (stopping) return;
    stopping = true;
    log("close");
    await sb.close().catch((e) => log(`close-error ${e}`));
    process.exit(0);
  };
  process.on("SIGTERM", shutdown);
  process.on("SIGINT", shutdown);
  const helper = await sb.helper.start({ timeoutMs: 4 * 3600_000 });
  writeFileSync(P("pid"), `${helper.pid}\n`);
  log(`helper-start pid=${helper.pid} root=${sb.root}`);
  helper.done.then((r) => log(`helper-exit code=${r.exitCode} sig=${r.signal} stderr=${JSON.stringify(r.stderr.slice(-400))}`));
  // The sandbox's environment, for hooks spawned directly (latency = spawn to exit, no harness polling).
  const env = (sb as unknown as { baseEnv: Record<string, string> }).baseEnv;
  return { sb, helper, env, stopping: () => stopping };
}

/** Marks the round finished and keeps the sandbox (and its helper) alive for the final samples. */
export async function finish(): Promise<never> {
  log("done");
  writeFileSync(P("done"), "1");
  return await new Promise<never>(() => {});
}

export interface Hooked { code: number | null; signal: string | null; out: string; err: string; ms: number; t0: number; pid: number }
/** One hook through the real hook line, stdin as JSON. */
export function spawnHook(env: Record<string, string>, cwd: string, entry: string, stdin: unknown, args: string[] = [], killAfterMs = 15_000) {
  const t0 = Date.now(), tp = performance.now();
  const p = Bun.spawn(hookArgv(entry, args), { env, cwd, stdin: stdin === undefined ? "ignore" : new Blob([JSON.stringify(stdin)]), stdout: "pipe", stderr: "pipe" });
  const timer = setTimeout(() => p.kill("SIGKILL"), killAfterMs);
  const done: Promise<Hooked> = Promise.all([p.exited, new Response(p.stdout).text(), new Response(p.stderr).text()]).then(([code, out, err]) => {
    clearTimeout(timer);
    return { code: p.signalCode ? null : code, signal: p.signalCode ?? null, out, err, ms: performance.now() - tp, t0, pid: p.pid };
  });
  return { pid: p.pid, t0, done, kill: (s: NodeJS.Signals) => p.kill(s) };
}

export const pct = (xs: number[], p: number) => {
  const s = [...xs].sort((a, b) => a - b);
  return s.length ? s[Math.min(s.length - 1, Math.floor(p * (s.length - 1) + 0.5))]! : NaN;
};

// ── one agent's hook payloads (the shapes the behaviour suite uses) ──────────────────────────────
export type Step = { entry: string; stdin?: unknown; args?: string[] };
export const claude = (id: string, ev: string, x: object = {}): Step => ({ entry: "cc-status", stdin: { session_id: id, hook_event_name: ev, cwd: "/tmp/p", transcript_path: "", ...x } });
export const codex = (id: string, rollout: string, ev: string, x: object = {}): Step => ({ entry: "codex-status", stdin: { session_id: id, turn_id: "t1", hook_event_name: ev, cwd: "/tmp/p", transcript_path: rollout, ...x } });
export const codexNotify = (id: string): Step => ({ entry: "codex-notify", args: [JSON.stringify({ type: "agent-turn-complete", "thread-id": id, "turn-id": "t1", cwd: "/tmp/p", "input-messages": ["Fix the bug"], "last-assistant-message": "done" })] });
export const cursor = (id: string, ev: string, x: object = {}): Step => ({ entry: "cursor-status", stdin: { cursor_version: "2026.08.11", conversation_id: id, generation_id: `g-${id}`, model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"], hook_event_name: ev, ...x } });
export const devin = (id: string, ev: string, x: object = {}): Step => ({ entry: "devin-status", stdin: { hook_event_name: ev, session_id: id, prompt_id: "p1", ...x } });
export const antigravity = (id: string, ev: string): Step => ({ entry: "antigravity-status", args: [ev], stdin: { conversationId: id, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro" } });
export const rolloutLines = (id: string, policy?: string) => [
  { timestamp: new Date().toISOString(), type: "session_meta", payload: { id, cwd: "/tmp/p" } },
  { type: "event_msg", payload: { type: "user_message", message: "Fix the parser" } },
  ...(policy ? [{ type: "turn_context", payload: { turn_id: "t1", approval_policy: policy } }] : []),
];
