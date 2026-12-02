// NEW (NOM-264, plan D81 as amended): the LAN listener's connection budget can no longer be held by
// connections that never authenticate. Before, 64 idle connections (any local process on loopback; one
// device with 8 addresses on the network) filled a budget and every newcomer was dropped unread, the
// phone's and the holds' included, for as long as the flood reconnected. A full budget now evicts its
// oldest never-authenticated connection for the newcomer.
import { expect } from "bun:test";
import { connect, type Socket } from "node:net";
import { spec } from "../../harness";

spec("BS-NEW-2645", "64 idle loopback connections holding the whole budget do not keep a sealed request out: the oldest idle one is closed unread, the request is answered", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  // No ready ping, on purpose. Past the first sweep the listener holds the pairing key (keyed at the cycle's
  // start), and lan.json is written only once its socket listens, so the one ping below is the first request
  // it sees. A ready-ping loop had two races: each ping refused before the key loaded spends one of the
  // listener's 20 trace lines a minute, so a slow first sweep could leave no line for the eviction asserted
  // below; and the last ping's keep-alive connection held an authenticated place until the listener's 5 s
  // idle close, which a fixed sleep only just outlasted.
  await sb.helper.startPastFirstSweep({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" } });
  const port = await sb.waitFor(() => sb.file("lan.json").exists && sb.file("lan.json").json().port, { what: "the LAN listener to bind" });
  const flood = Array.from({ length: 64 }, () => {
    const s: Socket = connect(port, "127.0.0.1");
    const c = { s, data: "", closed: false, connected: false };
    s.on("connect", () => { c.connected = true; });
    s.on("data", (d) => { c.data += d.toString("latin1"); });
    s.on("error", () => { c.closed = true; });
    s.on("close", () => { c.closed = true; });
    return c;
  });
  try {
    await sb.waitFor(() => flood.every((c) => c.connected) || null, { what: "the 64 idle connections" });
    // No wait for the listener to accept them: a connected socket is in the listener's accept queue, which
    // is first in, first out, so the ping's connection below is accepted after all 64 however far behind
    // the listener is. The trace line and the one closed index below prove nothing was evicted before it.
    expect(flood.filter((c) => c.closed)).toHaveLength(0);

    const ping = await sb.phone.lan("ping").catch(() => ({ status: 0 }));
    expect(ping.status).toBe(200);
    // The listener closes the oldest before it reads the ping, but its close reaches this process as an
    // event on another socket, which can come after the ping's answer (seen under load).
    await sb.waitFor(() => flood[0]!.closed || null, { what: "the oldest idle connection to be closed" });
    expect(flood.flatMap((c, i) => (c.closed ? [i] : []))).toEqual([0]); // the oldest gave way, unread
    expect(flood[0]!.data).toBe("");
    expect(sb.trace("lan").filter((l) => l.result === "drop").map((l) => l.why)).toEqual(["evicted"]);
  } finally {
    for (const c of flood) c.s.destroy();
  }
});
