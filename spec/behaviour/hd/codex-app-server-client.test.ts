// HD: Codex app-server JSON-RPC client — what the helper does when the app-server cannot be reached:
// back off exponentially to a cap, give up after 10 failures in a row, and wait for the helper to re-arm.
import { expect } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";


spec("BS-HD-55", "reconnects back off from 5 s doubling to a 300 s cap, park after 10 failures, and resume when the helper re-arms", { timeoutMs: 60_000 }, async (sb) => {
  const scale = 0.005; // NOMO_TIME_SCALE: base 5 s → 25 ms, cap 300 s → 1.5 s
  const base = 5_000 * scale, cap = 300_000 * scale;
  const sweepMs = 15_000; // the helper's own re-arm comes with its next sweep
  await sb.codexAppServer(); // its daemon's control socket: the helper builds the bridge only when that accepts
  // Every proxy dies at once, in sh: the stand-in's own proxy is a bun process whose start-up (hundreds of ms on
  // a loaded runner, and uneven) sat inside every measured gap. Each spawn's time comes from the shim itself.
  const spawnLog = join(sb.root, "proxy-spawns");
  sb.fakeBin("codex", `[ "$1 $2" = "app-server proxy" ] && /usr/bin/perl -MTime::HiRes=time -e 'printf "%d\\n", time * 1000' >> '${spawnLog}'\nexit 1`);
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_TIME_SCALE: String(scale), NOMO_POLL_MS: String(sweepMs) } });

  const spawns = () => (existsSync(spawnLog) ? readFileSync(spawnLog, "utf8").split("\n").filter(Boolean).map(Number) : []);
  // The 12th spawn is the helper's re-arm. start() gives the client a fresh back-off from its base (as
  // TypeScript's did), so the 13th follows the 12th's failure after one base delay: waiting for it proves the
  // resume. (The case used to stop at 12 and count calls a moment later, by when the 13th had often begun.)
  await sb.waitFor(() => spawns().length >= 13 || null, { what: "the resumed cycle's first reconnect (13th spawn)", timeoutMs: 40_000 });
  const at = spawns();
  // When the helper saw each attempt fail: its own trace line, written after it armed the next back-off. One
  // per failure, worded by whichever the transport saw first: "stdout ended" or "exited with code 1".
  const failedAt = sb.trace("bridge").filter((t) => String(t.msg).startsWith("Codex app-server proxy ")).map((t) => t.ts as number);
  expect(failedAt.length).toBeGreaterThanOrEqual(12);
  // Each failure line falls between its own spawn and the next (both stamps floored to the ms), so a missed or
  // extra line cannot shift the pairs below and let a ceiling pass against the wrong failure.
  for (let n = 0; n <= 11; n++) {
    expect({ n, aligned: at[n]! <= failedAt[n]! && failedAt[n]! < at[n + 1]! }).toEqual({ n, aligned: true });
  }
  const gaps = at.slice(1).map((t, i) => t - at[i]!);
  // 1 attempt + 10 reconnects, each waiting base × 2^n (capped) after the previous failure.
  for (let n = 0; n < 10; n++) {
    const delay = Math.min(base * 2 ** n, cap);
    // At least: spawn to spawn. Attempt n was stamped before it died, so this gap holds the whole wait.
    expect({ n, atLeast: gaps[n]! >= delay - 5 }).toEqual({ n, atLeast: true });
    // At most: from the helper's failure line (no earlier than the back-off it armed) to the next stamp, so
    // only the timer's own lateness and a shell start sit on top of the delay.
    expect({ n, bounded: at[n + 1]! - failedAt[n]! < delay + 600 }).toEqual({ n, bounded: true });
  }
  // Then nothing until the helper re-arms the parked client on a later sweep.
  expect(gaps[10]!).toBeGreaterThan(cap * 2);
  // The re-armed attempt failed: ONE reconnect, after the base delay again (a re-arm racing a reconnect would
  // show here as a second spawn inside it).
  expect({ atLeast: gaps[11]! >= base - 5, bounded: at[12]! - failedAt[11]! < base + 600 }).toEqual({ atLeast: true, bounded: true });
  // Every proxy the helper ran was stamped, and nothing else was. The resumed client keeps spawning, and the
  // shim logs a call before it stamps it, so the call log is read on both sides of the stamp count.
  const proxies = () => sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server proxy").length;
  const called = proxies();
  const stamped = await sb.waitFor(() => { const n = spawns().length; return n >= called ? n : null; }, { what: "a stamp for every logged proxy call" });
  expect(proxies()).toBeGreaterThanOrEqual(stamped);
});
