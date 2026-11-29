// WDA: Event posting — how the helper's /v1/cc/event POST reads the relay's answer: outcome per
// status, free mode, the approvals header, a non-JSON body, a hung relay, the LAN host hint.
import { expect } from "bun:test";
import { type Reply, type RelayRequest, type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
// Discovery scans the whole machine, so a Codex TUI running elsewhere on this Mac can add its own
// `codex-pid-<n>` POST to any sweep: scripted answers and assertions key on this case's session.
const postsFor = (sb: Sandbox, id: string) => sb.relay.find("POST /v1/cc/event").filter((p) => p.json?.sessionId === id);
/** Answer `id`'s POSTs with `replies` in order (the last repeats); everything else normally. */
const answerFor = (id: string, ...replies: Reply[]) => (req: RelayRequest): Reply | undefined =>
  req.json?.sessionId !== id ? undefined : replies.length > 1 ? replies.shift() : replies[0];

spec("BS-WDA-08", "401, 429, 409, 503 and a single 404 all keep the record and never touch config.json", async (sb) => {
  sb.record("s1", { pid: await sb.deadPid() });
  const config = sb.file("config.json").text;
  const statuses = [401, 429, 409, 503, 404];
  sb.relay.on("POST /v1/cc/event", answerFor("s1", ...statuses.map((status) => ({ status, json: { error: `status ${status}` } }))));

  for (const status of statuses) {
    await sb.helper.sweepOnce({ env: quiet });
    expect(postsFor(sb, "s1").at(-1)!.status).toBe(status);
    expect(sb.file("sessions/s1.json").exists).toBe(true);
    expect(sb.file("config.json").text).toBe(config);
  }
  expect(postsFor(sb, "s1")).toHaveLength(statuses.length);
});

spec("BS-WDA-09", "in free mode the sweep sends nothing and settles as if delivered", async (sb) => {
  sb.write("free-mode", String(Date.now()));
  sb.record("s1", { pid: await sb.deadPid() });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.requests).toEqual([]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
});

spec("BS-WDA-10", "a 403 entitlement suspended marks free mode and keeps the record; a later 2xx clears the mark", async (sb) => {
  sb.record("s1", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", answerFor("s1", { status: 403, json: { error: "entitlement suspended" } }, { status: 200, json: { ok: true } }));
  const t0 = Date.now();
  await sb.helper.sweepOnce({ env: quiet });

  expect(Number(sb.file("free-mode").text)).toBeGreaterThanOrEqual(t0);
  expect(sb.file("sessions/s1.json").exists).toBe(true);

  // Free mode lasts 15 min, and age gates never scale: age the mark so the next sweep may POST again.
  sb.write("free-mode", String(Date.now() - 16 * MIN));
  await sb.helper.sweepOnce({ env: quiet });
  expect(postsFor(sb, "s1").map((p) => p.status)).toEqual([403, 200]);
  expect(sb.file("free-mode").exists).toBe(false);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
});

spec("BS-WDA-11", "a local approvals pause (no-hold) reports x-cc-approvals: off", async (sb) => {
  sb.write("no-hold", "");
  sb.record("s1", { pid: await sb.deadPid() });
  await sb.helper.sweepOnce({ env: quiet });

  const [post] = postsFor(sb, "s1");
  expect(post!.headers["x-cc-approvals"]).toBe("off");
  expect(post!.headers["x-cc-role"]).toBe("watchdog");
});

spec("BS-WDA-19", "a 200 with a non-JSON body (captive portal) counts as delivered and the helper keeps running", async (sb) => {
  sb.record("s1", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", { status: 200, text: "<html>captive</html>" });
  const helper = await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => !sb.file("sessions/s1.json").exists, { what: "s1.json to be deleted" });
  await Bun.sleep(500); // several more sweeps

  expect(sb.runs.some((r) => r.pid === helper.pid)).toBe(false); // still running
  expect(postsFor(sb, "s1")).toHaveLength(1);
});

spec("BS-WDA-41", "a relay that never answers is abandoned after 2 s; the record stays for the next sweep", { timeoutMs: 20_000 }, async (sb) => {
  const POLL_MS = 200;
  sb.record("s1", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", { hang: true });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL_MS) } });
  const [first, second] = await sb.waitFor(() => postsFor(sb, "s1").length >= 2 && postsFor(sb, "s1"), { what: "two end POSTs for s1", timeoutMs: 15_000 });

  expect(first!.abortedAt).toBeDefined();
  const waited = first!.abortedAt! - first!.at;
  expect(waited).toBeGreaterThanOrEqual(1900); // the 2 s POST timeout never scales
  expect(waited).toBeLessThan(3500);
  // Then one poll interval to the next sweep — plus 2 s for each foreign discovery POST that hung in between.
  const foreign = sb.relay.find("POST /v1/cc/event").filter((p) => p.n > first!.n && p.n < second!.n).length;
  expect(second!.at - first!.abortedAt!).toBeGreaterThanOrEqual(POLL_MS - 50);
  expect(second!.at - first!.abortedAt!).toBeLessThan(POLL_MS + 1500 + 2100 * foreign);
  expect(second!.json).toMatchObject({ sessionId: "s1", op: "end" });
  expect(sb.file("sessions/s1.json").exists).toBe(true);
});

spec("BS-WDA-42", "the sealed LAN host hint rides the first delivered POST only, again after a failure, never in free mode", async (sb) => {
  // An EXPIRED free-mode mark lets the POST out but still keeps the LAN feed (and its hint) off.
  sb.write("free-mode", String(Date.now() - 20 * MIN));
  let failNext = false;
  sb.relay.on("POST /v1/cc/event", () => {
    if (!failNext) return undefined;
    failNext = false;
    return { status: 500, json: { error: "boom" } };
  });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json (listener bound)" });
  const reap = async (id: string) => {
    sb.record(id, { pid: await sb.deadPid() });
    await sb.waitFor(() => !sb.file(`sessions/${id}.json`).exists, { what: `${id} reaped` });
    return postsFor(sb, id);
  };

  const [free] = await reap("s0");
  expect(free!.json).not.toHaveProperty("lanHint");
  expect(sb.file("free-mode").exists).toBe(false); // that 2xx cleared the mark: Pro again

  // Whichever session posts next (the hint is per helper, not per session): fail the first POST.
  failNext = true;
  await reap("s1");
  await reap("s2");
  const [failed, retried, ...later] = sb.relay.find("POST /v1/cc/event").filter((p) => p.n > free!.n);
  expect(failed!.status).toBe(500);
  expect(Object.keys(failed!.json).at(-1)).toBe("lanHint");
  expect(retried!.status).toBe(200);
  expect(Object.keys(retried!.json).at(-1)).toBe("lanHint");
  expect(await sb.phone.open(retried!.json.lanHint)).toMatchObject({ port: sb.file("lan.json").json().port });
  expect(later.length).toBeGreaterThan(0);
  for (const p of later) expect(p.json).not.toHaveProperty("lanHint");
});
