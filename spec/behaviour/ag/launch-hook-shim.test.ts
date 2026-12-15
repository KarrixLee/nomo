// AG: Version-stable shim: plugin/scripts/hook-shim.sh. Engine-independent shell (kept under option A).
// BS-AG-19 (the entry whitelist) is the exemplar in launch-and-agents.test.ts.
import { expect } from "bun:test";
import { readFileSync, realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { claudeHookArgv, PLUGIN, type Sandbox, spec } from "../../harness";
import { launcherOnly, ran, SHIM_REV, shell, standinRoot } from "./launch-kit";

const CODEX = "~/.codex/plugins/cache";
const CLAUDE = "~/.claude/plugins/cache";
const prompt = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" };
const shim = (sb: Sandbox, args: string[], opts: Parameters<Sandbox["exec"]>[1] = {}) => sb.exec([sb.path("hook-shim.sh"), ...args], opts);
const noStamp = (sb: Sandbox) => rmSync(sb.path("hook-shim.stamp"), { force: true });
/** The version dir (basename) each stand-in run came from. */
const versions = (sb: Sandbox) => ran(sb).map((r) => r.bundle.split("/").slice(-3)[0]);
const manifestCommand = (file: string, event: string): string =>
  JSON.parse(readFileSync(join(PLUGIN, "hooks", file), "utf8")).hooks[event][0].hooks[0].command;

spec("BS-AG-16", "the cache scan picks the newest version numerically, not lexically", async (sb) => {
  noStamp(sb);
  for (const v of ["1.7.9", "1.7.10", "1.10.0"]) standinRoot(sb, `${CODEX}/nomo/nomo/${v}`);
  const r = await shim(sb, ["cc-status"], { stdin: prompt });

  expect(r.exitCode).toBe(0);
  expect(versions(sb)).toEqual(["1.10.0"]);
});

spec("BS-AG-17", "a prerelease loses to the release with the same numbers", async (sb) => {
  noStamp(sb);
  standinRoot(sb, `${CODEX}/nomo/nomo/1.8.0-rc1`);
  standinRoot(sb, `${CODEX}/nomo/nomo/1.8.0`);
  await shim(sb, ["cc-status"], { stdin: prompt });

  expect(versions(sb)).toEqual(["1.8.0"]);
});

spec("BS-AG-20", "with HOME unset the shim exits 0 and runs nothing", async (sb) => {
  const root = standinRoot(sb, `${CODEX}/nomo/nomo/2.5.4`);
  sb.write("hook-shim.stamp", `${SHIM_REV} ${root}\n`);
  const r = await shim(sb, ["cc-status"], { stdin: prompt, env: { HOME: undefined } });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(ran(sb)).toEqual([]);
});

spec("BS-AG-21", "the stamped root wins even when the cache holds a newer version", async (sb) => {
  const v253 = standinRoot(sb, `${CODEX}/nomo/nomo/2.5.3`);
  standinRoot(sb, `${CODEX}/nomo/nomo/2.5.4`);
  sb.write("hook-shim.stamp", `${SHIM_REV} ${v253}\n`);
  await shim(sb, ["cc-status"], { stdin: prompt });

  expect(versions(sb)).toEqual(["2.5.3"]);
});

spec("BS-AG-22", "a Codex manifest command with a deleted PLUGIN_ROOT still launches the newest cached codex-status with its stdin", async (sb) => {
  const gone = join(sb.root, "deleted", "nomo", "2.5.2");
  sb.write("hook-shim.stamp", `${SHIM_REV} ${gone}\n`);
  standinRoot(sb, `${CODEX}/nomo/nomo/2.5.3`, ["codex-status"]);
  standinRoot(sb, `${CODEX}/nomo/nomo/2.5.4`, ["codex-status"]);
  const stdin = JSON.stringify({ session_id: "c1", hook_event_name: "UserPromptSubmit", prompt: "hi" });
  const r = await shell(sb, manifestCommand("codex-hooks.json", "UserPromptSubmit"), { env: { PLUGIN_ROOT: gone }, stdin });

  expect(r.exitCode).toBe(0);
  expect(ran(sb)).toEqual([{ bundle: realpathSync(sb.path(`${CODEX}/nomo/nomo/2.5.4/dist/codex-status.mjs`)), args: [], stdin }]);
});

spec("BS-AG-23", "the scan takes only `nomo`/`nomo-cc` dirs from either cache, any marketplace name, skipping orphaned and incomplete ones", async (sb) => {
  noStamp(sb);
  standinRoot(sb, `${CLAUDE}/my market/nomo-cc/2.5.4`);
  standinRoot(sb, `${CODEX}/m/other/9.9.9`); // not Nomo
  standinRoot(sb, `${CODEX}/m/nomo/9.0.0`);
  sb.write(`${CODEX}/m/nomo/9.0.0/.orphaned_at`, "1700000000000"); // superseded
  standinRoot(sb, `${CLAUDE}/x/nomo-cc/3.0.0`, ["pair"], { binary: false }); // an old-layout copy without dist/cc-status.mjs
  await shim(sb, ["cc-status"], { stdin: prompt });

  expect(ran(sb).map((r) => r.bundle)).toEqual([realpathSync(sb.path(`${CLAUDE}/my market/nomo-cc/2.5.4/dist/cc-status.mjs`))]);
});

spec("BS-AG-24", "an added-but-not-installed marketplace checkout is never launched", async (sb) => {
  noStamp(sb);
  standinRoot(sb, "~/.claude/plugins/marketplaces/nomo/plugin");
  standinRoot(sb, "~/.codex/plugins/marketplaces/nomo/plugin");
  const r = await shim(sb, ["cc-status"], { stdin: prompt });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(ran(sb)).toEqual([]);
});

spec("BS-AG-25", "nothing resolvable: the shim is silent, and a stale-root Claude hook without a shim runs nothing", async (sb) => {
  noStamp(sb);
  const r = await shim(sb, ["cc-status"], { stdin: prompt });
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);

  rmSync(sb.path("hook-shim.sh"));
  standinRoot(sb, `${CLAUDE}/nomo/nomo-cc/2.5.4`);
  // Claude Code's launcher (exec form, NOM-333) in a root whose engine and run.sh are gone.
  const stale = launcherOnly(sb, join(sb.root, "emptied"));
  const r2 = await sb.exec(claudeHookArgv("UserPromptSubmit", stale), { env: { CLAUDE_PLUGIN_ROOT: stale }, stdin: prompt });
  expect([r2.exitCode, r2.stdout, r2.stderr]).toEqual([0, "", ""]);
  expect(ran(sb)).toEqual([]);
});

spec("BS-AG-26", "argv after the entry name reaches the bundle verbatim", async (sb) => {
  noStamp(sb);
  standinRoot(sb, `${CODEX}/nomo/nomo/2.5.4`, ["pair"]);
  await shim(sb, ["pair", "wait", "--timeout", "60"]);

  expect(ran(sb).map((r) => r.args)).toEqual([["wait", "--timeout", "60"]]);
});

spec("BS-AG-27", "codex-notify alone: the bundle gets the JSON payload as its single argument, the shim exits 0", async (sb) => {
  noStamp(sb);
  standinRoot(sb, `${CODEX}/nomo/nomo/2.5.4`, ["codex-notify"]);
  const payload = '{"type":"agent-turn-complete"}';
  const r = await shim(sb, ["codex-notify", payload]);

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]); // the bundle runs in the background, output dropped
  const got = await sb.waitFor(() => ran(sb)[0], { what: "the codex-notify bundle to run" });
  expect(got.args).toEqual([payload]);
});

spec("BS-AG-28", "codex-notify chained: the bundle gets the payload and the previous notify program runs with its own argv", async (sb) => {
  noStamp(sb);
  standinRoot(sb, `${CODEX}/nomo/nomo/2.5.4`, ["codex-notify"]);
  sb.fakeBin("prev-notify");
  const payload = '{"type":"agent-turn-complete"}';
  const r = await shim(sb, ["codex-notify", "--", "prev-notify", "turn-ended", payload]);

  expect(r.exitCode).toBe(0);
  expect(sb.fakeCalls("prev-notify")).toEqual([["turn-ended", payload]]);
  const got = await sb.waitFor(() => ran(sb)[0], { what: "the codex-notify bundle to run" });
  expect(got.args).toEqual([payload]);
});

spec("BS-AG-29", "a chained notify program that no longer exists is skipped silently; the bundle still runs", async (sb) => {
  noStamp(sb);
  standinRoot(sb, `${CODEX}/nomo/nomo/2.5.4`, ["codex-notify"]);
  const payload = '{"type":"agent-turn-complete"}';
  const r = await shim(sb, ["codex-notify", "--", "gone-notify", "turn-ended", payload]);

  expect([r.exitCode, r.stderr]).toEqual([0, ""]);
  const got = await sb.waitFor(() => ran(sb)[0], { what: "the codex-notify bundle to run" });
  expect(got.args).toEqual([payload]);
});

spec("BS-AG-19", "the shim refuses entry names outside its whitelist", async (sb) => {
  for (const name of ["../x", "cc-status;id", "cursor-status", ""]) {
    const r = await sb.exec([sb.path("hook-shim.sh"), name], { stdin: prompt });
    expect([name, r.exitCode, r.stdout, r.stderr]).toEqual([name, 0, "", ""]);
  }
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls().filter((f) => f.startsWith("last-hook-"))).toEqual([]);
});
