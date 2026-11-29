// WDB: Single instance, ownership, pidfile — one helper per machine, decided by watchdog.pid
// ("<pid> <version>[ <build>]"): a live same-build or newer helper keeps it, anything else is taken over,
// and a helper that finds the pidfile no longer names it stops at its next cycle.
import { expect } from "bun:test";
import { PLUGIN_VERSION, type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const withLan = { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" };
const claimedBy = (pid: number) => new RegExp(`^${pid} ${PLUGIN_VERSION.replace(/\./g, "\\.")}( \\S+)?$`);

/** Does the helper's LAN port still accept a connection? */
async function lanAnswers(sb: Sandbox, port: number): Promise<boolean> {
  return sb.phone.lan("ping", {}, { port }).then(() => true, () => false);
}

spec("BS-WDB-26", "a live same-build or newer helper keeps the pidfile; a stale, foreign, dead or older holder is taken over", async (sb) => {
  // (a) the incumbent is a real running helper of this build: the newcomer leaves at once, binding nothing.
  await sb.helper.start({ env: quiet });
  const pidfile = sb.file("watchdog.pid").text;
  const loser = await sb.run("cc-watchdog", { env: withLan });
  expect(loser.exitCode).toBe(0);
  expect(loser.ms).toBeLessThan(1000);
  expect(sb.file("watchdog.pid").text).toBe(pidfile);
  expect(sb.file("lan.json").exists).toBe(false);
  await sb.helper.stop();

  // (e) a live helper of a NEWER version is never overthrown.
  const newer = sb.liveProcess(`bun ${sb.root}/plugin/dist/cc-watchdog.mjs`);
  sb.write("watchdog.pid", `${newer.pid} 99.0.0`);
  expect((await sb.run("cc-watchdog", { env: quiet })).exitCode).toBe(0);
  expect(sb.file("watchdog.pid").text).toBe(`${newer.pid} 99.0.0`);

  // (b) a live process that is not a helper, (c) a dead pid, (d) a live helper of an OLDER version: claimed.
  const older = sb.liveProcess(`bun ${sb.root}/plugin/dist/cc-watchdog.mjs`);
  for (const holder of [`${sb.livePid()} ${PLUGIN_VERSION}`, `${await sb.deadPid()} ${PLUGIN_VERSION}`, `${older.pid} 0.0.1`]) {
    sb.write("watchdog.pid", holder);
    const h = await sb.helper.start({ env: quiet });
    expect(sb.file("watchdog.pid").text).toMatch(claimedBy(h.pid));
    await sb.helper.stop();
  }
});

spec("BS-WDB-27", "a helper whose pidfile was taken stops at its next cycle without touching it; SIGTERM stops it within ~250 ms", async (sb) => {
  const h = await sb.helper.start({ env: withLan });
  await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json" });
  const port = sb.file("lan.json").json().port;
  expect(await lanAnswers(sb, port)).toBe(true);

  const successor = `${sb.livePid()} ${PLUGIN_VERSION}`;
  sb.write("watchdog.pid", successor);
  const t0 = Date.now();
  const r = await h.done;
  expect(r.exitCode).toBe(0);
  expect(Date.now() - t0).toBeLessThan(100 + 2000); // POLL_MS plus one cycle
  expect(sb.file("watchdog.pid").text).toBe(successor);
  expect(await lanAnswers(sb, port)).toBe(false);

  // SIGTERM: the pidfile is released and the LAN socket closed.
  sb.write("watchdog.pid", "");
  await sb.helper.start({ env: withLan });
  await sb.waitFor(() => sb.file("lan.json").exists && sb.file("lan.json").json().port, { what: "lan.json" });
  const port2 = sb.file("lan.json").json().port;
  await sb.waitFor(() => lanAnswers(sb, port2), { what: "the LAN listener" });
  const t1 = Date.now();
  const stopped = (await sb.helper.stop())!;
  expect(stopped.exitCode).toBe(0);
  expect(Date.now() - t1).toBeLessThan(750);
  expect(sb.file("watchdog.pid").exists).toBe(false);
  expect(await lanAnswers(sb, port2)).toBe(false);
});
