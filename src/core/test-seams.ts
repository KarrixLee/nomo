// test-seams — the explicit test switches of plan §6.3, in one place.
//
// Each switch is read from the environment ONCE, at start-up, and does nothing when its variable is
// unset or empty. No real install sets any of them; the behaviour suite (spec/) sets them per process.
// The Rust engine reads the same names, so the suite runs unchanged against both engines.
//
//   NOMO_TEST_NOW_MS=<ms>        "now" starts at <ms> for this process and then advances in real time
//   NOMO_POLL_MS=<ms>            the helper's sweep interval (default 5000)
//   NOMO_IDLE_GRACE_MS=<ms>      the helper's idle exit (default 1_800_000)
//   NOMO_NO_SERVICES=a,b         start the helper without: lan, bridge, activity, presence
//   cc-watchdog --sweep-once     (argv, not env) one loop iteration, drain the outbox, exit 0
//
// PORTABILITY: no Bun APIs (the bundle also runs under node).

type Env = Record<string, string | undefined>;

/** A millisecond setting from the environment, or `fallback` when unset, empty, negative or not a number. */
export function envMs(name: string, fallback: number, env: Env = process.env): number {
  const raw = env[name];
  if (raw === undefined || raw.trim() === "") return fallback;
  const n = Number(raw);
  return Number.isFinite(n) && n >= 0 ? n : fallback;
}

/** The helper services NOMO_NO_SERVICES switches off (lower-cased names; empty when unset). */
export function disabledServices(env: Env = process.env): ReadonlySet<string> {
  return new Set((env.NOMO_NO_SERVICES ?? "").split(",").map((s) => s.trim().toLowerCase()).filter(Boolean));
}

/** NOMO_TEST_NOW_MS: shift `Date.now()` so it reads <ms> at this moment and keeps ticking from there.
 *  It moves rather than freezes because the engine measures timeouts and deadlines with Date.now(); a
 *  frozen clock would turn every "wait until" loop into a hang. Only `Date.now()` moves (`new Date()`
 *  with no argument is not used for decisions anywhere in the engine). Returns whether it installed. */
export function installTestClock(env: Env = process.env, clock: { now: () => number } = Date): boolean {
  const raw = env.NOMO_TEST_NOW_MS;
  if (raw === undefined || raw.trim() === "") return false;
  const start = Number(raw);
  if (!Number.isFinite(start) || start <= 0) return false;
  const realNow = clock.now.bind(clock);
  const offset = start - realNow();
  clock.now = () => realNow() + offset;
  return true;
}
