// NEW (NOM-307/308/309): the usage collector. The helper (never a hook) runs `agy usage --json` in a
// locked-down child (cleared environment, private TMPDIR and working folder, auto-update off), seals the
// reading with the pairing key as `{v:1, kind:"usage", …}` and uploads it to /v1/cc/full (`what:"usage"`).
// The phone's sealed `usage-refresh` asks for one fresh read (at most one a minute), uploaded even unchanged.
import { expect } from "bun:test";
import { existsSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { rebuildPluginCopy, type Sandbox, spec, TEST_PAIRING } from "../../harness";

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

/** One provider's `usage-read` lines: a pass writes one per provider, a missing tool's included. */
const readsOf = (sb: Sandbox, provider = "antigravity") => sb.trace("usage-read").filter((r) => r.provider === provider);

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
  expect(readsOf(sb)).toEqual([expect.objectContaining({ provider: "antigravity", state: "ok", upload: "sent", status: 200 })]);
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
  await sb.waitFor(() => readsOf(sb).length >= 2, { what: "the refresh's usage-read line" });
  expect(readsOf(sb)[1]).toMatchObject({ forced: true, upload: "sent" });
});

// PC test (9 Dec): Nomo Desktop starts the helper before pairing completes. Unpaired, the collector sleeps
// its whole 15-minute wake (NOMO_TIME_SCALE is 1 here); the pairing appearing must wake it at once.
spec("BS-NEW-3074", "a helper started mid-pairing reads and uploads usage as soon as the pairing completes", { entries: ["pair"], paired: false }, async (sb) => {
  expect((await sb.run("pair")).exitCode).toBe(0);
  await sb.helper.start({ env: fakeAgy(sb) });
  await sb.relay.waitFor("GET /v1/cc/pair/status"); // the helper's self-heal is checking the pending pairing
  expect(sb.trace("usage-read")).toEqual([]);
  await sb.phone.claim();
  await sb.waitFor(() => usageUploads(sb).length >= 1, { what: "the first usage upload after pairing", timeoutMs: 10_000 });
  await sb.waitFor(() => sb.trace("usage-read").length > 0, { what: "the usage-read trace line" });
  const [read] = readsOf(sb);
  expect(read).toMatchObject({ provider: "antigravity", state: "ok", upload: "sent", status: 200 });
  expect(read).not.toHaveProperty("forced"); // a wake, not a forced read
  expect((await sb.phone.open(usageUploads(sb)[0]!.json.blob)).providers[0].p).toBe("antigravity");
});

// The phone names a usage-only computer (Windows: no sessions) from the blob's `machine`, and shows "sign in"
// or "couldn't read" from the state: a signed-out or failed read still goes up. (Not installed sends nothing:
// the phone must not add a card for a tool the user never set up, BS-NEW-3072.)
spec("BS-NEW-3075", "a signed-out or failed read still uploads one blob with the computer's machine and mid and the state", async (sb) => {
  const cases = [
    { state: "signed-out", run: `echo "Error: Please sign in to view account usage. Launch the CLI without arguments to sign in." >&2; exit 1` },
    { state: "error", run: "echo boom >&2; exit 3", why: "exit" },
  ];
  for (const [i, c] of cases.entries()) {
    rmSync(sb.path("usage-state.json"), { force: true }); // a fresh collector: due at once
    const bin = sb.fakeBin("agy", `if [ "$1" = --version ]; then echo 1.5.22; exit 0; fi\n${c.run}`);
    await sb.helper.start({ env: { ...env, NOMO_AGY_BIN: bin } });
    await sb.waitFor(() => usageUploads(sb).length > i, { what: `the ${c.state} upload` });
    await sb.helper.stop();
    const plain = await sb.phone.open(usageUploads(sb)[i]!.json.blob);
    expect(Object.keys(plain)).toEqual(["v", "kind", "gen", "mid", "machine", "providers"]);
    expect(plain).toMatchObject({ v: 1, kind: "usage", mid: sb.file("machine-id").text.trim(), machine: expect.stringMatching(/./) });
    expect(plain.providers).toEqual([{ p: "antigravity", state: c.state, src: "agy-usage", ver: "1.5.22", checked: expect.any(Number), ...(c.why ? { why: c.why } : {}) }]);
  }
});

// PC test (9 Dec): a reading read (and uploaded, or not) under one pairing reached nothing after a re-pair, and a
// failed upload waited for the next read (up to 3 h idle). The reading already held is owed to the current
// pairing without a new read: at once to a pairing not yet tried, 15 minutes after a failed attempt for it.
const GROUPS = [{ name: "Gemini Models", buckets: [{ id: "gemini-weekly", window: "weekly", left: 1, resets: "2026-12-13T19:13:39Z" }] }];
/** usage-state.json: an ok read a minute ago (not due again for hours), and `upload` as the last upload. */
const readMinuteAgo = (upload: Record<string, unknown>, t = Date.now() - 60_000) => {
  return { antigravity: { checked: t, state: "ok", ver: "1.5.22", fails: 0, at: t, groups: GROUPS }, muse: { checked: t, state: "not-installed" }, upload };
};
const OLD_PAIRING = "ffffffffffffffffffffffffffffffff";

spec("BS-NEW-3076", "re-paired: the reading held for the old pairing goes to the new one at once, with no new read", async (sb) => {
  const t = Date.now() - 60_000;
  sb.write("usage-state.json", readMinuteAgo({ at: t, hash: "old", pairing: OLD_PAIRING, tried: t, status: 200, triedPairing: OLD_PAIRING }, t));
  await sb.helper.start({ env: fakeAgy(sb) });
  await sb.waitFor(() => usageUploads(sb).length >= 1, { what: "the upload to the new pairing" });
  expect((await sb.phone.open(usageUploads(sb)[0]!.json.blob)).providers).toEqual([
    { p: "antigravity", state: "ok", src: "agy-usage", ver: "1.5.22", at: t, groups: GROUPS, checked: t },
  ]);
  await sb.waitFor(() => sb.trace("usage-upload").length > 0, { what: "the usage-upload trace line" });
  expect(sb.trace("usage-upload")).toEqual([expect.objectContaining({ upload: "sent", status: 200 })]);
  expect([sb.trace("usage-read"), sb.fakeCalls("agy")]).toEqual([[], []]);
  await Bun.sleep(500); // up to date now: nothing more
  expect(usageUploads(sb)).toHaveLength(1);
});

// The live PC end to end: a running helper, paired and up to date, is re-paired (`pair`, then the phone claims
// while the helper's self-heal waits). The new pairing gets the held reading within a cycle, without a read.
spec("BS-NEW-3078", "a running helper re-paired to a new pairing sends it the held reading within a cycle, with no new read", { entries: ["pair"] }, async (sb) => {
  const t = Date.now() - 60_000;
  const A = TEST_PAIRING.pairingId;
  sb.write("usage-state.json", readMinuteAgo({ at: t, hash: "a", pairing: A, tried: t, status: 200, triedPairing: A }, t));
  await sb.helper.start({ env: fakeAgy(sb) });
  await Bun.sleep(500); // up to date with A: nothing goes up
  expect(usageUploads(sb)).toEqual([]);

  expect((await sb.run("pair")).exitCode).toBe(0); // revokes A, writes B's pending config
  await sb.phone.claim();
  await sb.waitFor(() => usageUploads(sb).length >= 1, { what: "the upload to the new pairing" });
  const [up] = usageUploads(sb);
  expect(up!.headers["x-cc-pairing"]).toBe(sb.phone.pairingId);
  expect(sb.phone.pairingId).not.toBe(A);
  expect((await sb.phone.open(up!.json.blob)).providers).toEqual([
    { p: "antigravity", state: "ok", src: "agy-usage", ver: "1.5.22", at: t, groups: GROUPS, checked: t },
  ]);
  expect([sb.trace("usage-read"), sb.fakeCalls("agy")]).toEqual([[], []]);
});

spec("BS-NEW-3077", "a failed upload is retried 15 minutes after the attempt, not before, and without a new read", async (sb) => {
  const failedAgo = (ms: number) => readMinuteAgo({ tried: Date.now() - ms, status: 500, triedPairing: TEST_PAIRING.pairingId });
  sb.write("usage-state.json", failedAgo(60_000));
  await sb.helper.start({ env: fakeAgy(sb) });
  await Bun.sleep(1000); // many helper cycles: the retry gap holds
  expect(usageUploads(sb)).toEqual([]);
  await sb.helper.stop();

  sb.write("usage-state.json", failedAgo(16 * 60_000));
  await sb.helper.start({ env: fakeAgy(sb) });
  await sb.waitFor(() => usageUploads(sb).length >= 1, { what: "the retried upload" });
  await sb.waitFor(() => sb.trace("usage-upload").length > 0, { what: "the usage-upload trace line" });
  expect(sb.trace("usage-upload")).toEqual([expect.objectContaining({ upload: "sent", status: 200 })]);
  expect([sb.trace("usage-read"), sb.fakeCalls("agy")]).toEqual([[], []]);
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

// Muse Code: the same collector, `muse usage --json`. Muse's `muse` is a launcher whose version is in a file beside it.
const MUSE_ANSWER = { schemaVersion: 1, allowance: { tier: "Muse Code Everyday Usage", window: { usedPercent: 130, resetsAtMs: 1798859920000 }, weekly: { usedPercent: 20, resetsAtMs: 1799020800000 }, asOfMs: 1798842007883, source: "mint" }, reason: null, hint: null };
const MUSE_NONE = { schemaVersion: 1, allowance: null, reason: "server_sent_no_usage", hint: "Try later." };

spec("BS-NEW-3090", "the helper reads muse usage in the same locked-down child; no data keeps the last numbers; an older muse is never asked", async (sb) => {
  const answer = sb.path("~/muse-answer");
  const bin = sb.fakeBin("muse", `if [ "$1" = --version ]; then echo "Muse Code $(cat ${JSON.stringify(sb.path("~/muse-version"))})"; exit 0; fi
env > ${JSON.stringify(sb.path("~/muse-env"))}; cat ${JSON.stringify(answer)}`);
  const run = async (version: string, reply: object, n: number) => {
    sb.write("~/muse-version", version);
    sb.write("~/muse-answer", JSON.stringify(reply));
    await sb.helper.start({ env: { ...env, NOMO_MUSE_BIN: bin } });
    await sb.waitFor(() => usageUploads(sb).length >= n, { what: `usage upload ${n}` });
    await sb.helper.stop();
    return (await sb.phone.open(usageUploads(sb)[n - 1]!.json.blob)).providers;
  };
  const numbers = {
    at: 1798842007883, acct: { plan: "Muse Code Everyday Usage" },
    groups: [{ name: "Muse Code", buckets: [
      { id: "muse-5h", window: "5h", left: 0, resets: "2027-01-02T03:18:40Z" },
      { id: "muse-weekly", window: "weekly", left: 0.8, resets: "2027-01-04T00:00:00Z" },
    ] }],
  };
  const head = { p: "muse", src: "muse-usage", ver: "1.5.5", checked: expect.any(Number) };
  expect(await run("1.5.5", MUSE_ANSWER, 1)).toEqual([{ ...head, state: "ok", ...numbers }]);
  const childEnv = sb.file("~/muse-env").text;
  for (const line of ["MUSE_NO_AUTO_UPDATE=1", "MUSE_LOGIN=0", "BROWSER=/usr/bin/false", `TMPDIR=${sb.path("usage-tmp")}`]) expect(childEnv).toContain(`${line}\n`);
  expect(childEnv).not.toContain("sk-must-not-reach-agy");
  expect(childEnv).not.toContain("NOMO_");

  // Due again (the last read is made to look a day old), now with no data.
  const aged = () => {
    const s = sb.file("usage-state.json").json<any>();
    sb.write("usage-state.json", { ...s, muse: { ...s.muse, checked: s.muse.checked - 86_400_000 } });
  };
  aged();
  expect(await run("1.5.5", MUSE_NONE, 2)).toEqual([{ ...head, state: "error", ...numbers, why: "no-data" }]);
  expect(sb.fakeCalls("muse")).toEqual([["--version"], ["usage", "--json"], ["usage", "--json"]]);

  rmSync(sb.path("usage-state.json"), { force: true });
  expect(await run("1.4.12", MUSE_ANSWER, 3)).toEqual([{ ...head, state: "too-old", ver: "1.4.12" }]);
  expect(sb.fakeCalls("muse").slice(3)).toEqual([["--version"]]);
});

spec("BS-NEW-3092", "a refresh uploads and saves agy's reading while muse hangs", async (sb) => {
  const t = Date.now() - 60_000;
  const A = TEST_PAIRING.pairingId;
  sb.write("usage-state.json", readMinuteAgo({ at: t, hash: "a", pairing: A, tried: t, status: 200, triedPairing: A }, t));
  const muse = sb.fakeBin("muse", `if [ "$1" = --version ]; then echo "Muse Code 1.5.5"; exit 0; fi\nexec sleep 60`);
  sb.relay.queueCommand(await sb.phone.seal({ kind: "usage-refresh", ts: Date.now(), nonce: "u1" }), "c1");
  sb.record("trigger-hung", { pid: await sb.deadPid() });
  await sb.helper.start({ env: { ...fakeAgy(sb), NOMO_MUSE_BIN: muse } });
  await sb.waitFor(() => usageUploads(sb).length >= 1 && sb.fakeCalls("muse").length >= 2, { what: "agy's upload, and muse asked" });
  const [agy] = (await sb.phone.open(usageUploads(sb)[0]!.json.blob)).providers;
  expect([agy.p, agy.state, agy.at > t]).toEqual(["antigravity", "ok", true]);
  expect(sb.file("usage-state.json").json<any>().antigravity.at).toBe(agy.at);
  expect(sb.fakeCalls("muse")).toEqual([["--version"], ["usage", "--json"]]);
  expect(sb.trace("usage-read")).toEqual([]); // the pass is still waiting for muse
});
