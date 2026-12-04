// TR: LAN bind and lan.json (checklist TR-87).
import { expect } from "bun:test";
import { createServer } from "node:net";
import { expectJson, spec, type Sandbox } from "../../harness";

const lanOnly = { NOMO_NO_SERVICES: "bridge,activity,presence" };

/** Start the helper and return the lan.json it (re)wrote — a new `lid` every bind. */
async function bind(sb: Sandbox, prevLid?: string): Promise<{ port: number; lid: string; createdAt: number }> {
  await sb.helper.start({ env: lanOnly });
  const state = await sb.waitFor(() => {
    let s;
    try { s = sb.file("lan.json").json(); } catch { return null; } // absent, or the corrupt one not yet replaced
    return s.lid !== prevLid ? s : null;
  }, { what: "the helper to write lan.json" });
  // Serving on the port lan.json names (keyed by the first sweep).
  await sb.waitFor(async () => (await sb.phone.lan("ping")).status === 200, { what: `the listener on port ${state.port}` });
  return state;
}

spec("BS-TR-43", "lan.json {port,lid,createdAt} 0600: the port is reused across restarts, the lid never; corrupt or taken → fresh port", { entries: ["cc-watchdog"] }, async (sb) => {
  const t0 = Date.now();
  const first = await bind(sb);
  expect(sb.file("lan.json").mode).toBe("0600");
  expectJson(first, { port: expect.any(Number), lid: expect.any(String), createdAt: expect.any(Number) });
  expect(first.createdAt).toBeGreaterThanOrEqual(t0);

  // Restart: same port, new listener instance.
  await sb.helper.stop();
  const second = await bind(sb, first.lid);
  expect(second.port).toBe(first.port);
  expect(second.lid).not.toBe(first.lid);
  expect(sb.trace("lan").filter((l) => l.result === "bound").map((l) => l.reused)).toEqual([false, true]);

  // A corrupt lan.json is ignored: the helper binds fresh and rewrites it.
  await sb.helper.stop();
  sb.write("lan.json", "{not json");
  const third = await bind(sb, second.lid);

  // The persisted port is taken by someone else: an ephemeral port instead, and lan.json says so.
  await sb.helper.stop();
  const squatter = createServer();
  await new Promise<void>((resolve) => squatter.listen(third.port, "0.0.0.0", resolve));
  try {
    const fourth = await bind(sb, third.lid);
    expect(fourth.port).not.toBe(third.port);
  } finally {
    squatter.close();
  }
  expect(sb.trace("lan").filter((l) => l.result === "bound").map((l) => l.reused)).toEqual([false, true, false, false]);
});
