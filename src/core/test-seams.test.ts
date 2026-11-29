import { describe, expect, test } from "bun:test";
import { disabledServices, envMs, installTestClock } from "./test-seams";
import { IDLE_GRACE_MS, POLL_MS } from "../entries/cc-watchdog";

// Plan §6.3: every test switch is inert unless set. These pin the "unset" side; spec/ covers the set side
// end to end against the built engine.
describe("test seams are inert by default", () => {
  test("the helper keeps its production cadence when NOMO_POLL_MS / NOMO_IDLE_GRACE_MS are unset", () => {
    expect(process.env.NOMO_POLL_MS).toBeUndefined();
    expect(process.env.NOMO_IDLE_GRACE_MS).toBeUndefined();
    expect(POLL_MS).toBe(5000);
    expect(IDLE_GRACE_MS).toBe(1_800_000);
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

  test("this process's real clock was not shifted by importing the engine", () => {
    expect(Math.abs(Date.now() - new Date().getTime())).toBeLessThan(1000);
  });
});
