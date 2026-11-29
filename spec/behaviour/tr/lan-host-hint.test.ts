// TR: LAN sealed host hint — discovery via the worker (checklist TR-88…TR-92).
import { expect } from "bun:test";
import { networkInterfaces } from "node:os";
import { expectJson, spec, type RelayRequest, type Sandbox } from "../../harness";

const env = { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" };

/** This machine's advertisable addresses, by the rule the hint must follow: non-internal, no IPv4
 *  169.254/16, no IPv6 fe80:/::, de-duplicated. (Order inside a family is the OS's, so it is not pinned.) */
function localHosts(): { v4: string[]; v6: string[] } {
  const all = Object.values(networkInterfaces()).flat().filter((i) => i && !i.internal);
  const v4 = all.filter((i) => i!.family === "IPv4" && !i!.address.startsWith("169.254.")).map((i) => i!.address);
  const v6 = all.filter((i) => i!.family === "IPv6" && !/^(fe80:|::)/i.test(i!.address)).map((i) => i!.address);
  return { v4: [...new Set(v4)], v6: [...new Set(v6)] };
}

const withHint = (sb: Sandbox) => sb.relay.find("POST /v1/cc/event").filter((r) => typeof r.json?.lanHint === "string");

async function openHint(sb: Sandbox, post: RelayRequest): Promise<Record<string, any>> {
  const hint = await sb.phone.open(post.json.lanHint); // sealed under the pairing e2eKey, not K_lan
  expectJson(hint, { v: 1, hosts: expect.any(Array), port: expect.any(Number), lid: expect.any(String), ts: expect.any(Number) });
  return hint;
}

spec("BS-TR-44", "the hint rides the first watchdog POST after bind, not the next ones; a failed POST's hint is re-attached", async (sb) => {
  const { v4, v6 } = localHosts();
  expect(v4.length + v6.length).toBeGreaterThan(0); // the case needs one advertisable interface on this machine
  sb.record("q", { blob: await sb.phone.seal({ status: "working" }) }); // a quiet session: its greet beat carries the hint
  let failed = 0;
  sb.relay.on("POST /v1/cc/event", (req) => (req.json?.lanHint && failed++ === 0 ? { status: 503, json: { error: "busy" } } : undefined));
  const t0 = Date.now();
  await sb.helper.start({ env });

  const again = await sb.waitFor(() => withHint(sb)[1], { what: "the hint re-attached after the 503" });
  const lanState = sb.file("lan.json").json();
  const bound = sb.trace("lan").find((l) => l.result === "bound")!;
  // The first POST after the listener bound carries the hint (and that POST failed).
  const firstAfterBind = sb.relay.find("POST /v1/cc/event").find((r) => r.at >= bound.ts)!;
  expect(firstAfterBind.json.lanHint).toBeString();
  expect(withHint(sb)[0]!.status).toBe(503);
  expect(again.status).toBe(200);

  const hint = await openHint(sb, again);
  expect({ port: hint.port, lid: hint.lid }).toEqual({ port: lanState.port, lid: lanState.lid });
  expect(hint.ts).toBeGreaterThanOrEqual(t0);
  expect(new Set(hint.hosts)).toEqual(new Set([...v4, ...v6])); // the whole list fits in 2048 chars here
  expect(hint.hosts.slice(0, v4.length).sort()).toEqual([...v4].sort()); // IPv4 first, then IPv6
  expect(again.json.lanHint.length).toBeLessThanOrEqual(2048);

  // Delivered: the following POSTs carry none (the next unchanged copy is due in 5 minutes).
  sb.record("d1", { pid: await sb.deadPid() });
  sb.record("d2", { pid: await sb.deadPid() });
  await sb.waitFor(() => ["d1", "d2"].every((id) => sb.relay.events().some((e) => e.sessionId === id && e.op === "end")), { what: "end POSTs for d1 and d2" });
  for (const e of sb.relay.events().filter((x) => x.sessionId === "d1" || x.sessionId === "d2")) expect(e.lanHint).toBeUndefined();
  expect(withHint(sb)).toHaveLength(2);
  // Not asserted here: the unchanged hint re-sent byte-identically after 5 minutes — no seam scales
  // LAN_HINT_REFRESH_MS.
});

spec("BS-TR-45", "a listener instance the worker has not heard of gets one greet beat to carry its hint, again after a restart", async (sb) => {
  const blob = await sb.phone.seal({ status: "working" });
  sb.record("q", { blob }); // quiet: no staleness heartbeat is due, so only the greet speaks

  // Each start is a new listener instance (new lid). The helper's Codex discovery may POST a row for a
  // `codex` TUI another suite runs on this Mac; if the hint happened to ride that POST, restart and retry.
  for (let round = 1, attempt = 1; round <= 2; attempt++) {
    await sb.helper.stop();
    const before = withHint(sb).length;
    await sb.helper.start({ env });
    const post = await sb.waitFor(() => withHint(sb)[before], { what: `the greet carrying round ${round}'s hint` });
    if (post.json.sessionId.startsWith("codex-pid-") && attempt < 4) continue;
    expect(post.status).toBe(200);
    expect(post.json).toMatchObject({ v: 2, sessionId: "q", op: "update", prio: 0, blob }); // the session's own beat
    const hint = await openHint(sb, post);
    expect(hint.lid).toBe(sb.file("lan.json").json().lid);
    await Bun.sleep(500); // five more sweeps: nothing else carries a hint
    expect(withHint(sb)).toHaveLength(before + 1);
    round++;
  }
});
