import { describe, expect, test } from "bun:test";
import { disabledServices, envMs, holdScale, installTestClock, procScopeRoot, scaled, scopeProcessTable, timeScale } from "./test-seams";
import { ANTIGRAVITY_SETTLE_TICK_MS, IDLE_GRACE_MS, LAN_ANSWER_ECHO_DELAY_MS, POLL_MS } from "../entries/cc-watchdog";
import { POLL_INTERVAL_MS, POLL_JITTER_MAX_MS, POST_RETRY_PAUSE_MS } from "./decision-poll";
import { PRESENCE_CHECK_MS, PRESENCE_EVERY_MS, PRESENCE_MIN_GAP_MS } from "./presence";
import { CODEX_REQUIREMENTS_PATH } from "./permission";

// Plan §6.3: every test switch is inert unless set. These pin the "unset" side; spec/ covers the set side
// end to end against the built engine.
describe("test seams are inert by default", () => {
  test("the helper keeps its production cadence when NOMO_POLL_MS / NOMO_IDLE_GRACE_MS are unset", () => {
    expect(process.env.NOMO_POLL_MS).toBeUndefined();
    expect(process.env.NOMO_IDLE_GRACE_MS).toBeUndefined();
    expect(POLL_MS).toBe(5000);
    expect(IDLE_GRACE_MS).toBe(1_800_000);
  });

  test("hold, background and path seams keep production values when unset", () => {
    for (const v of ["NOMO_HOLD_POLL_MS", "NOMO_TIME_SCALE", "NOMO_CODEX_REQUIREMENTS_PATH"]) expect(process.env[v]).toBeUndefined();
    expect([POLL_INTERVAL_MS, POLL_JITTER_MAX_MS, POST_RETRY_PAUSE_MS]).toEqual([3000, 500, 1000]);
    expect([PRESENCE_CHECK_MS, PRESENCE_EVERY_MS, PRESENCE_MIN_GAP_MS]).toEqual([5000, 60_000, 27_000]);
    expect([LAN_ANSWER_ECHO_DELAY_MS, ANTIGRAVITY_SETTLE_TICK_MS]).toEqual([5000, 10_000]);
    expect(CODEX_REQUIREMENTS_PATH).toBe("/etc/codex/requirements.toml");
  });

  test("holdScale / timeScale are 1 unless validly set; scaled(x, 1) is x exactly", () => {
    expect(holdScale({})).toBe(1);
    expect(holdScale({ NOMO_HOLD_POLL_MS: "0" })).toBe(1);
    expect(holdScale({ NOMO_HOLD_POLL_MS: "150" })).toBe(0.05);
    for (const raw of [undefined, "", "0", "-1", "2", "fast"]) expect(timeScale({ NOMO_TIME_SCALE: raw })).toBe(1);
    expect(timeScale({ NOMO_TIME_SCALE: "0.01" })).toBe(0.01);
    expect(scaled(4000, 1)).toBe(4000);
    expect(scaled(4000, 0.05)).toBe(200);
    expect(scaled(3, 0.01)).toBe(1);
  });

  test("envMs falls back for unset, empty, negative and junk values", () => {
    for (const raw of [undefined, "", "  ", "-1", "abc", "NaN", "Infinity"]) {
      expect(envMs("X", 42, { X: raw })).toBe(42);
    }
    expect(envMs("X", 42, { X: "0" })).toBe(0);
    expect(envMs("X", 42, { X: "250" })).toBe(250);
  });

  test("NOMO_NO_SERVICES unset or empty disables nothing; set, it names services", () => {
    expect([...disabledServices({})]).toEqual([]);
    expect([...disabledServices({ NOMO_NO_SERVICES: "" })]).toEqual([]);
    expect([...disabledServices({ NOMO_NO_SERVICES: " LAN, bridge,,presence " })]).toEqual(["lan", "bridge", "presence"]);
  });

  test("NOMO_TEST_NOW_MS unset (or junk) leaves the clock alone; set, now starts there and keeps ticking", () => {
    const realNow = () => 1_000;
    for (const env of [{}, { NOMO_TEST_NOW_MS: "" }, { NOMO_TEST_NOW_MS: "soon" }, { NOMO_TEST_NOW_MS: "-5" }]) {
      const clock = { now: realNow };
      expect(installTestClock(env, clock)).toBe(false);
      expect(clock.now).toBe(realNow);
    }
    let t = 1_000;
    const clock = { now: () => t };
    expect(installTestClock({ NOMO_TEST_NOW_MS: "1700000000000" }, clock)).toBe(true);
    expect(clock.now()).toBe(1_700_000_000_000);
    t += 250;
    expect(clock.now()).toBe(1_700_000_000_250);
  });

  test("NOMO_TEST_PROC_ROOT unset (or not a pid > 1) scopes nothing; set, only descendants of that pid stay", () => {
    for (const env of [{}, { NOMO_TEST_PROC_ROOT: "" }, { NOMO_TEST_PROC_ROOT: "1" }, { NOMO_TEST_PROC_ROOT: "x" }]) expect(procScopeRoot(env)).toBeUndefined();
    expect(procScopeRoot({ NOMO_TEST_PROC_ROOT: "4242" })).toBe(4242);
    const table = "  10 ttys001 codex\n  11 ttys002 codex\n  12 ?? other\n";
    const parentOf = new Map([[10, 5], [5, 4242], [4242, 1], [11, 1], [12, 10]]);
    expect(scopeProcessTable(table, undefined, parentOf)).toBe(table);
    expect(scopeProcessTable(table, 4242, parentOf)).toBe("  10 ttys001 codex\n  12 ?? other");
  });

  test("this process's real clock was not shifted by importing the engine", () => {
    expect(Math.abs(Date.now() - new Date().getTime())).toBeLessThan(1000);
  });
});
