// TR: LAN sealed host hint — discovery via the worker (checklist TR-88…TR-92).
import { expect } from "bun:test";
import { networkInterfaces } from "node:os";
import { expectJson, spec, type RelayRequest, type Sandbox } from "../../harness";

const env = { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" };

/** This machine's advertisable addresses right now, by the rule the hint must follow: non-internal, no IPv4
 *  169.254/16, no IPv6 fe80:/::, de-duplicated. (Order inside a family is the OS's, so it is not pinned.)
 *  The set is live: a VPN tunnel or a VM bridge coming up or going away, or an IPv6 temporary address
 *  rotating, changes it at any moment, so a case compares the hint with samples taken around the helper's
 *  own listing, never with one taken earlier (the helper republishes a changed list at once, TR-90). */
function localHosts(): string[] {
  const all = Object.values(networkInterfaces()).flat().filter((i) => i && !i.internal);
  const v4 = all.filter((i) => i!.family === "IPv4" && !i!.address.startsWith("169.254.")).map((i) => i!.address);
  const v6 = all.filter((i) => i!.family === "IPv6" && !/^(fe80:|::)/i.test(i!.address)).map((i) => i!.address);
  return [...new Set(v4), ...new Set(v6)];
}

const withHint = (sb: Sandbox) => sb.relay.find("POST /v1/cc/event").filter((r) => typeof r.json?.lanHint === "string");

async function openHint(sb: Sandbox, post: RelayRequest): Promise<Record<string, any>> {
  const hint = await sb.phone.open(post.json.lanHint); // sealed under the pairing e2eKey, not K_lan
  expectJson(hint, { v: 1, hosts: expect.any(Array), port: expect.any(Number), lid: expect.any(String), ts: expect.any(Number) });
  return hint;
}

/** Same addresses, order aside: an order that flips between listings is an engine bug, never a change. */
const sameHosts = (a: string[], b: string[]) => Bun.deepEquals(new Set(a), new Set(b));

/** The hint POSTs after `last` (a delivered one), in order: each carries other addresses than the one before
 *  it (a change, published at once), never a resend of the same state inside the refresh window. Returns the
 *  last delivered one. On a machine whose addresses held still, `posts` must be empty. */
async function onlyChanges(sb: Sandbox, last: { post: RelayRequest; hint: Record<string, any> }, posts: RelayRequest[]) {
  for (const post of posts) {
    const hint = await openHint(sb, post);
    expect(sameHosts(hint.hosts, last.hint.hosts)).toBe(false);
    expect((await sb.relay.answered(post)).status).toBe(200);
    last = { post, hint };
  }
  return last;
}

spec("BS-TR-44", "the hint rides the first watchdog POST after bind, not the next ones; a failed POST's hint is re-attached", { timeoutMs: 60_000 }, async (sb) => {
  const before = localHosts();
  expect(before.length).toBeGreaterThan(0); // the case needs one advertisable interface on this machine
  sb.record("q", { blob: await sb.phone.seal({ status: "working" }) }); // a quiet session: its greet beat carries the hint
  let failed = 0;
  sb.relay.on("POST /v1/cc/event", (req) => (req.json?.lanHint && failed++ === 0 ? { status: 503, json: { error: "busy" } } : undefined));
  const t0 = Date.now();
  const scale = 0.02; // NOMO_TIME_SCALE: the 5-minute refresh of an unchanged hint becomes 6 s
  await sb.helper.start({ env: { ...env, NOMO_TIME_SCALE: String(scale) } });

  const again = await sb.relay.answered(await sb.waitFor(() => withHint(sb)[1], { what: "the hint re-attached after the 503" }));
  const after = localHosts(); // the helper listed the interfaces between `before` and here
  const lanState = sb.file("lan.json").json();
  const bound = sb.trace("lan").find((l) => l.result === "bound")!;
  // The first POST after the listener bound carries the hint (and that POST failed).
  const firstAfterBind = sb.relay.find("POST /v1/cc/event").find((r) => r.at >= bound.ts)!;
  expect(firstAfterBind.json.lanHint).toBeString();
  await sb.relay.answered(withHint(sb)[0]!);
  expect(withHint(sb)[0]!.status).toBe(503);
  expect(again.status).toBe(200);

  const hint = await openHint(sb, again);
  expect({ port: hint.port, lid: hint.lid }).toEqual({ port: lanState.port, lid: lanState.lid });
  expect(hint.ts).toBeGreaterThanOrEqual(t0);
  // The whole list fits in 2048 chars here: every address the machine had at both samples, nothing it had at
  // neither, each once. (Equal samples, the usual case, pin the exact set.)
  expect(new Set(hint.hosts).size).toBe(hint.hosts.length);
  expect(hint.hosts).toEqual(expect.arrayContaining(before.filter((h) => after.includes(h))));
  expect([...before, ...after]).toEqual(expect.arrayContaining(hint.hosts));
  const v6At = hint.hosts.findIndex((h: string) => h.includes(":"));
  expect(hint.hosts.slice(v6At < 0 ? hint.hosts.length : v6At).every((h: string) => h.includes(":"))).toBe(true); // IPv4 first, then IPv6
  expect(again.json.lanHint.length).toBeLessThanOrEqual(2048);

  // Delivered: the following POSTs carry none (the next unchanged copy is due in 5 minutes); only a host list
  // the machine changed meanwhile would ride one.
  sb.record("d1", { pid: await sb.deadPid() });
  sb.record("d2", { pid: await sb.deadPid() });
  await sb.waitFor(() => ["d1", "d2"].every((id) => sb.relay.events().some((e) => e.sessionId === id && e.op === "end")), { what: "end POSTs for d1 and d2" });
  const early = withHint(sb).slice(2);
  let last = await onlyChanges(sb, { post: again, hint }, early);
  let checked = 2 + early.length; // hint POSTs judged so far

  // After 5 minutes (scaled) the unchanged hint rides the next POST again, byte-identical. A change meanwhile
  // is published instead and restarts the clock: wait out its window too. Every hint is judged in order,
  // including one that landed during the sleep (a same-state one must then pass the refresh checks below).
  for (let n = 3; ; n++) {
    if (n > 7) throw new Error("this machine's addresses kept changing: no refresh window (6 s scaled) held still for the unchanged hint");
    await Bun.sleep(Math.max(0, last.post.at + 300_000 * scale + 300 - Date.now()));
    if (withHint(sb).length === checked) sb.record(`d${n}`, { pid: await sb.deadPid() }); // a POST for it to ride
    const refresh = await sb.waitFor(() => withHint(sb)[checked], { what: "the refreshed hint" });
    checked++;
    if (!sameHosts((await openHint(sb, refresh)).hosts, last.hint.hosts)) {
      last = await onlyChanges(sb, last, [refresh]);
      continue;
    }
    expect(refresh.json.lanHint).toBe(last.post.json.lanHint);
    // From the hint's own `ts`: the moment it was sealed, which is when the helper's refresh clock starts. The
    // relay's `at` of that POST is read later, and a late read shrank the gap (NOM-366).
    expect(refresh.at - last.hint.ts).toBeGreaterThanOrEqual(300_000 * scale);
    break;
  }
});

spec("BS-TR-45", "a listener instance the worker has not heard of gets one greet beat to carry its hint, again after a restart", async (sb) => {
  const blob = await sb.phone.seal({ status: "working" });
  sb.record("q", { blob }); // quiet: no staleness heartbeat is due, so only the greet speaks

  // Each start is a new listener instance (new lid).
  for (const round of [1, 2]) {
    await sb.helper.stop();
    const before = withHint(sb).length;
    await sb.helper.start({ env });
    const post = await sb.relay.answered(await sb.waitFor(() => withHint(sb)[before], { what: `the greet carrying round ${round}'s hint` }));
    expect(post.status).toBe(200);
    expect(post.json).toMatchObject({ v: 2, sessionId: "q", op: "update", prio: 0, blob }); // the session's own beat
    const hint = await openHint(sb, post);
    expect(hint.lid).toBe(sb.file("lan.json").json().lid);
    await Bun.sleep(500); // five more sweeps: nothing else carries a hint (but a host list the machine changed)
    await onlyChanges(sb, { post, hint }, withHint(sb).slice(before + 1));
  }
});
