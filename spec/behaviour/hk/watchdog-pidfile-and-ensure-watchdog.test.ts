// HK: Watchdog pidfile and ensureWatchdog — when a hook spawns a helper, with what command line, and
// when it leaves (or SIGTERMs) the one named in watchdog.pid. The "helper" here is a stub runtime
// (NOMO_RUNTIME) that only logs its argv, so nothing real is ever started.
import { expect } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, type Sandbox, spec } from "../../harness";

const WATCHDOG = join(PLUGIN, "dist", "cc-watchdog.mjs");
const FENCE = ["--config=/dev/null", "--env-file=/dev/null"];
const ups = (session_id: string) => ({ session_id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });

/** Point NOMO_RUNTIME at a logging stub (the sandbox bin dir is only known inside the case). */
function stub(sb: Sandbox, name = "bun-stub"): Record<string, string> {
  return { NOMO_RUNTIME: sb.fakeBin(name) };
}
/** The argv of every spawn so far. The stub is detached, so give it a moment to log after the hook exits. */
async function spawnsAfter(sb: Sandbox, name: string, expected: number): Promise<string[][]> {
  if (expected > 0) await sb.waitFor(() => sb.fakeCalls(name).length >= expected || null, { what: `${expected} spawn(s) of ${name}` });
  await Bun.sleep(300); // a spawn that should NOT happen would have logged by now
  return sb.fakeCalls(name);
}
/** FNV-1a 32-bit over the helper bundle next to the hook, base 36 — the build stamp a helper writes. */
function buildStamp(path: string): string {
  let hash = 0x811c9dc5;
  for (const byte of readFileSync(path)) hash = Math.imul(hash ^ byte, 0x01000193);
  return (hash >>> 0).toString(36);
}
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };

spec("BS-HK-47", "with no helper running, a paired event spawns one (bun gets the fence flags), once per run; a suppressed event spawns none", { helper: true, env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const env = stub(sb, "bun-stub");
  await sb.run("cc-status", { stdin: ups("s1"), env });
  expect(await spawnsAfter(sb, "bun-stub", 1)).toEqual([[...FENCE, WATCHDOG]]);

  // A non-bun runtime gets the bare script path.
  await sb.run("cc-status", { stdin: ups("s1"), env: stub(sb, "node-stub") });
  expect(await spawnsAfter(sb, "node-stub", 1)).toEqual([[WATCHDOG]]);

  // A /clear run sends two frames (the predecessor's end and its own start) but checks the helper once.
  sb.record("A", { pid: sb.parentPid });
  const before = sb.relay.events().length;
  await sb.run("cc-status", { stdin: { ...ups("B"), hook_event_name: "SessionStart", source: "clear", transcript_path: sb.claudeTranscript([{ type: "ai-title", aiTitle: "T" }]) }, env });
  expect(sb.relay.events().slice(before).map((e) => e.sessionId)).toEqual(["A", "B"]);
  expect(await spawnsAfter(sb, "bun-stub", 2)).toHaveLength(2);

  await sb.run("cc-status", { stdin: ups("h1"), env, parentArgv: "claude -p --output-format stream-json" });
  expect(sb.file("sessions/h1.json").exists).toBe(false);
  expect(await spawnsAfter(sb, "bun-stub", 2)).toHaveLength(2);
});

spec("BS-HK-56", "a pidfile naming a live process that is not a watchdog is stale: a new helper is spawned, the process left alone", { helper: true }, async (sb) => {
  const stranger = sb.liveProcess(); // a plain `sleep`
  sb.write("watchdog.pid", `${stranger.pid} ${PLUGIN_VERSION}`);
  await sb.run("cc-status", { stdin: ups("s1"), env: stub(sb) });

  expect(await spawnsAfter(sb, "bun-stub", 1)).toHaveLength(1);
  expect(alive(stranger.pid)).toBe(true);
});

spec("BS-HK-57", "a live helper is SIGTERMed and replaced only when this build outranks it (older, bare pid, or another bundle of the same version)", { helper: true }, async (sb) => {
  const env = stub(sb);
  let spawned = 0;
  const holderWith = async (version: string | null, expectTakeover: boolean) => {
    const holder = sb.liveProcess(`bun ${WATCHDOG}`);
    sb.write("watchdog.pid", version === null ? `${holder.pid}` : `${holder.pid} ${version}`);
    await sb.run("cc-status", { stdin: ups("s1"), env });
    if (expectTakeover) spawned++;
    expect(await spawnsAfter(sb, "bun-stub", spawned)).toHaveLength(spawned);
    if (expectTakeover) await sb.waitFor(() => !alive(holder.pid) || null, { what: `the outranked helper (${version}) to be SIGTERMed` });
    else expect(alive(holder.pid)).toBe(true);
    await holder.kill();
  };

  await holderWith("2.5.3", true);                                     // older → replaced
  await holderWith(null, true);                                        // bare pid = version unknown = older
  await holderWith(`${PLUGIN_VERSION} ${buildStamp(WATCHDOG)}`, false); // same version, same bundle
  await holderWith(PLUGIN_VERSION, false);                             // same version, build unknown
  await holderWith(`${PLUGIN_VERSION} 0stale0`, true);                  // same version rebuilt in place → replaced
  await holderWith("99.0.0", false);                                   // newer peer install
  await holderWith("not-a-version", false);                            // unparseable: never evict
});
