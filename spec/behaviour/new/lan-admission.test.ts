// NEW (NOM-264, plan D81 as amended): the LAN listener's connection budget can no longer be held by
// connections that never authenticate. Before, 64 idle connections (any local process on loopback; one
// device with 8 addresses on the network) filled a budget and every newcomer was dropped unread, the
// phone's and the holds' included, for as long as the flood reconnected. A full budget now evicts its
// oldest never-authenticated connection for the newcomer.
import { expect } from "bun:test";
import { connect, type Socket } from "node:net";
import { spec } from "../../harness";

spec("BS-NEW-2645", "64 idle loopback connections holding the whole budget do not keep a sealed request out: the oldest idle one is closed unread, the request is answered", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" } });
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping")).status === 200, { what: "the LAN listener" });
  // The ready ping's keep-alive connection is closed by the listener after 5 s idle, so the ping below has
  // to open a connection of its own.
  await Bun.sleep(5_500);
  const port = sb.file("lan.json").json().port;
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
    await Bun.sleep(300); // accepted and admitted by the listener
    expect(flood.filter((c) => c.closed)).toHaveLength(0);

    const ping = await sb.phone.lan("ping").catch(() => ({ status: 0 }));
    expect(ping.status).toBe(200);
    expect(flood.flatMap((c, i) => (c.closed ? [i] : []))).toEqual([0]); // the oldest gave way, unread
    expect(flood[0]!.data).toBe("");
    expect(sb.trace("lan").filter((l) => l.result === "drop").map((l) => l.why)).toEqual(["evicted"]);
  } finally {
    for (const c of flood) c.s.destroy();
  }
});
