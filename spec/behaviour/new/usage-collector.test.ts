// NEW (NOM-307/308/309): the usage collector. The helper (never a hook) runs `agy usage --json` in a
// locked-down child (cleared environment, private TMPDIR and working folder, auto-update off), seals the
// reading with the pairing key as `{v:1, kind:"usage", …}` and uploads it to /v1/cc/full (`what:"usage"`).
// The phone's sealed `usage-refresh` asks for one fresh read (at most one a minute), uploaded even unchanged.
import { expect } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { rebuildPluginCopy, type Sandbox, spec } from "../../harness";

const RECORDED = readFileSync(join(import.meta.dir, "../../../engine/tests/fixtures/agy-usage-1.5.22.json"), "utf8");
const env = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100", ANTHROPIC_API_KEY: "sk-must-not-reach-agy" };

/** A stand-in agy 1.5.22: `--version`, else the recorded answer, writing the environment and folder it ran in.
 *  Returns the helper's env naming it (the harness points `NOMO_AGY_BIN` at a missing file by default). */
function fakeAgy(sb: Sandbox): Record<string, string> {
  const bin = sb.fakeBin("agy", `if [ "$1" = --version ]; then echo 1.5.22; exit 0; fi
env > ${JSON.stringify(sb.path("~/agy-env"))}; pwd > ${JSON.stringify(sb.path("~/agy-pwd"))}
cat <<'JSON'
${RECORDED.trim()}
JSON`);
  return { ...env, NOMO_AGY_BIN: bin };
}

const usageUploads = (sb: Sandbox) => sb.relay.find("POST /v1/cc/full").filter((r) => (r.json as any)?.what === "usage");

spec("BS-NEW-3070", "the helper reads agy usage in a locked-down child and uploads one sealed usage blob", async (sb) => {
  await sb.helper.start({ env: fakeAgy(sb) });
  await sb.waitFor(() => usageUploads(sb).length >= 1, { what: "the usage upload" });
  const up = usageUploads(sb)[0]!;
  expect(Object.keys(up.json)).toEqual(["v", "sessionId", "what", "blob"]);
  expect(up.json).toMatchObject({ v: 2, sessionId: "usage", what: "usage" });
  expect(up.json.blob).not.toContain("gemini");
  const plain = await sb.phone.open(up.json.blob);
  expect(Object.keys(plain)).toEqual(["v", "kind", "gen", "mid", "machine", "providers"]);
  expect(plain).toMatchObject({ v: 1, kind: "usage", mid: sb.file("machine-id").text.trim() });
  expect(plain.providers).toEqual([{
    p: "antigravity", state: "ok", src: "agy-usage", ver: "1.5.22", at: expect.any(Number),
    groups: [{ name: "Gemini Models", buckets: [{ id: "gemini-weekly", window: "weekly", left: 1, resets: "2026-12-13T19:13:39Z", name: "Weekly Limit Remaining" }] }],
    checked: expect.any(Number),
  }]);

  // The child: only the allow-list, auto-update off, no browser, a private folder as TMPDIR and cwd.
  const childEnv = sb.file("~/agy-env").text;
  expect(childEnv).toContain("AGY_CLI_DISABLE_AUTO_UPDATE=true\n");
  expect(childEnv).toContain("BROWSER=/usr/bin/false\n");
  expect(childEnv).toContain(`TMPDIR=${sb.path("usage-tmp")}\n`);
  expect(childEnv).not.toContain("sk-must-not-reach-agy");
  expect(childEnv).not.toContain("NOMO_");
  expect(sb.file("~/agy-pwd").text.trim()).toEndWith("/usage-tmp");
  expect(sb.fakeCalls("agy")).toEqual([["--version"], ["usage", "--json"]]);
  await sb.waitFor(() => sb.trace("usage-read").length > 0, { what: "the usage-read trace line" });
  expect(sb.trace("usage-read")).toEqual([expect.objectContaining({ provider: "antigravity", state: "ok", upload: "sent", status: 200 })]);
  expect(sb.file("usage-state.json").mode).toBe("0600");
  await Bun.sleep(500); // more sweeps: nothing is read or sent again inside the cadence
  expect(usageUploads(sb)).toHaveLength(1);
  expect(sb.ls()).not.toContain("usage-tmp"); // emptied after the read
});

let triggers = 0;
spec("BS-NEW-3071", "a sealed usage-refresh reads again and uploads even an unchanged reading; a second within a minute is rate-limited", async (sb) => {
  await sb.helper.start({ env: fakeAgy(sb) });
  await sb.waitFor(() => usageUploads(sb).length >= 1, { what: "the first usage upload" });
  const refresh = (nonce: string, extra: Record<string, unknown> = {}) => sb.phone.seal({ kind: "usage-refresh", ts: Date.now(), nonce, ...extra });
  sb.relay.queueCommand(await refresh("u1"), "c1");
  sb.relay.queueCommand(await refresh("u2"), "c2");
  sb.relay.queueCommand(await refresh("u3", { sessionId: "s1" }), "c3");
  sb.record(`trigger-${++triggers}`, { pid: await sb.deadPid() });
  await sb.waitFor(() => sb.trace("focus-terminal").length >= 3, { what: "3 command trace lines" });
  await sb.waitFor(() => usageUploads(sb).length >= 2, { what: "the refreshed upload" });

  expect(sb.trace("focus-terminal").map((t) => [t.id, t.kind, t.result])).toEqual([
    ["c1", "usage-refresh", "usage-refresh"], ["c2", "usage-refresh", "rate-limited"], ["c3", undefined, "malformed"],
  ]);
  const [first, second] = await Promise.all(usageUploads(sb).map((u) => sb.phone.open(u.json.blob)));
  expect(second.gen).toBeGreaterThan(first.gen);
  expect(second.providers[0].groups).toEqual(first.providers[0].groups);
  expect(sb.fakeCalls("agy")).toEqual([["--version"], ["usage", "--json"], ["usage", "--json"]]); // version cached
  await sb.waitFor(() => sb.trace("usage-read").length >= 2, { what: "the refresh's usage-read line" });
  expect(sb.trace("usage-read")[1]).toMatchObject({ forced: true, upload: "sent" });
});

// Hermetic on a developer's Mac with agy installed: the harness's NOMO_AGY_BIN (a missing file) replaces the
// search, so /opt/homebrew/bin/agy and /usr/local/bin/agy are never found.
spec("BS-NEW-3072", "no agy installed: nothing is uploaded; the no-usage file sends one empty list and then nothing", async (sb) => {
  await sb.helper.start({ env });
  const state = () => sb.file("usage-state.json");
  await sb.waitFor(() => state().exists && state().json<any>().antigravity?.state, { what: "the first usage read" });
  expect(state().json<any>().antigravity.state).toBe("not-installed");
  await Bun.sleep(300);
  expect(usageUploads(sb)).toHaveLength(0);
  await sb.helper.stop();

  sb.write("no-usage", "");
  await sb.helper.start({ env });
  await sb.waitFor(() => usageUploads(sb).length >= 1, { what: "the opted-out upload" });
  expect((await sb.phone.open(usageUploads(sb)[0]!.json.blob)).providers).toEqual([]);
  await Bun.sleep(300);
  expect(usageUploads(sb)).toHaveLength(1);
});

spec("BS-NEW-3073", "a release build never runs NOMO_AGY_BIN: the test seam is a developer's build's only (NOM-359)", { timeoutMs: 600_000 }, async (sb) => {
  const root = sb.pluginCopy();
  rebuildPluginCopy(root); // a release build: no NOMO_DEV_BUILD (spec/harness/rebuild.ts)
  // Not named `agy`: the sandbox's PATH holds the fake bin folder, and the real search must not find it either.
  const marker = sb.path("~/seam-ran");
  const seam = sb.fakeBin("seam-agy", `: > ${JSON.stringify(marker)}\n[ "$1" = --version ] && echo 1.5.22\nexit 0`);
  await sb.helper.start({ pluginRoot: root, env: { ...env, NOMO_AGY_BIN: seam } });
  await sb.waitFor(() => sb.trace("usage-read").length > 0, { what: "the usage-read trace line" });
  expect([existsSync(marker), sb.fakeCalls("seam-agy")]).toEqual([false, []]);
});
