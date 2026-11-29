// HD: Codex app-server JSON-RPC client — what the helper does when the app-server cannot be reached:
// back off exponentially to a cap, give up after 10 failures in a row, and wait for the helper to re-arm.
import { expect } from "bun:test";
import { spec } from "../../harness";


spec("BS-HD-55", "reconnects back off from 5 s doubling to a 300 s cap, park after 10 failures, and resume when the helper re-arms", { timeoutMs: 60_000 }, async (sb) => {
  const scale = 0.005; // NOMO_TIME_SCALE: base 5 s → 25 ms, cap 300 s → 1.5 s
  const base = 5_000 * scale, cap = 300_000 * scale;
  const sweepMs = 15_000; // the helper's own re-arm comes with its next sweep
  const app = await sb.codexAppServer({ connections: ["exit"] }); // every proxy dies at once
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_TIME_SCALE: String(scale), NOMO_POLL_MS: String(sweepMs) } });

  const spawns = () => app.log().filter((e) => e.kind === "spawn").map((e) => e.at as number);
  await sb.waitFor(() => spawns().length >= 12 || null, { what: "the re-armed 12th attempt", timeoutMs: 40_000 });
  const at = spawns();
  const gaps = at.slice(1).map((t, i) => t - at[i]!);
  // 1 attempt + 10 reconnects, each waiting base × 2^n (capped) after the previous failure.
  for (let n = 0; n < 10; n++) {
    const delay = Math.min(base * 2 ** n, cap);
    expect({ n, atLeast: gaps[n]! >= delay - 5 }).toEqual({ n, atLeast: true });
    expect({ n, bounded: gaps[n]! < delay + 600 }).toEqual({ n, bounded: true });
  }
  // Then nothing until the helper re-arms the parked client on a later sweep.
  expect(gaps[10]!).toBeGreaterThan(cap * 2);
  expect(sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server proxy")).toHaveLength(at.length);
});
