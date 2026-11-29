import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { hostname as osHostname, tmpdir } from "node:os";
import { join } from "node:path";
import {
  disabledServices, envMs, holdScale, hostname, installTestClock, lowerOnlyMs, platform, procTag, runtimeCandidates, scaled,
  tagScopedTable, testUid, timeScale, untagCommand, writeGate,
} from "./test-seams";
import { RESEND_BACKOFF_MAX_MS, WAITING_HEARTBEAT_AFTER_MS } from "../entries/cc-watchdog";
import { LAN_ANSWER_TTL_MS, LAN_HINT_REFRESH_MS } from "./lan-listener";
import { LAN_FRAME_RETIRE_GRACE_MS } from "./lan-frames";
import { ANTIGRAVITY_ENTRY_CAP_MS, ANTIGRAVITY_HOLD_DEADLINE_MS } from "./antigravity-approval";
import { DEVIN_ENTRY_CAP_MS, DEVIN_HOLD_DEADLINE_MS } from "./devin-approval";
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

  test("NOMO_TEST_UID is undefined unless it is a whole non-negative number", () => {
    for (const raw of [undefined, "", "  ", "-1", "1.5", "root", "0x1f5"]) expect(testUid({ NOMO_TEST_UID: raw })).toBeUndefined();
    expect(testUid({ NOMO_TEST_UID: "0" })).toBe(0);
    expect(testUid({ NOMO_TEST_UID: " 501 " })).toBe(501);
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

  test("NOMO_TEST_PROC_TAG unset scopes nothing; set, only tagged rows stay, tag removed", () => {
    for (const env of [{}, { NOMO_TEST_PROC_TAG: "" }, { NOMO_TEST_PROC_TAG: "  " }]) expect(procTag(env)).toBeUndefined();
    expect(procTag({ NOMO_TEST_PROC_TAG: "nomo-spec:42" })).toBe("nomo-spec:42");
    const table = "  10 ttys001 nomo-spec:42 /opt/bin/codex\n  11 ttys002 /opt/bin/codex\n  12 ttys003 nomo-spec:7 /opt/bin/codex";
    expect(tagScopedTable(table, undefined)).toBe(table);
    expect(tagScopedTable(table, "nomo-spec:42")).toBe("  10 ttys001 /opt/bin/codex");
    expect(untagCommand("nomo-spec:42 claude -p", undefined)).toBe("nomo-spec:42 claude -p");
    expect(untagCommand("nomo-spec:42 claude -p", "nomo-spec:42")).toBe("claude -p");
    expect(untagCommand("claude -p", "nomo-spec:42")).toBe("claude -p");
  });

  test("the waits NOMO_TIME_SCALE now also covers keep their production values when unset", () => {
    expect([LAN_ANSWER_TTL_MS, LAN_HINT_REFRESH_MS, LAN_FRAME_RETIRE_GRACE_MS]).toEqual([120_000, 300_000, 60_000]);
    expect([RESEND_BACKOFF_MAX_MS, WAITING_HEARTBEAT_AFTER_MS]).toEqual([60_000, 5_000]);
  });

  test("approve hold deadline / entry cap keep production values unset, and a seam can only lower them", () => {
    for (const v of ["NOMO_APPROVE_HOLD_DEADLINE_MS", "NOMO_APPROVE_ENTRY_CAP_MS"]) expect(process.env[v]).toBeUndefined();
    expect([ANTIGRAVITY_HOLD_DEADLINE_MS, ANTIGRAVITY_ENTRY_CAP_MS]).toEqual([85_800_000, 86_100_000]);
    expect([DEVIN_HOLD_DEADLINE_MS, DEVIN_ENTRY_CAP_MS]).toEqual([85_800_000, 86_100_000]);
    expect(lowerOnlyMs("X", 100, {})).toBe(100);
    expect(lowerOnlyMs("X", 100, { X: "999" })).toBe(100);
    expect(lowerOnlyMs("X", 100, { X: "40" })).toBe(40);
  });

  test("platform, runtime candidates and hostname are the real ones unless set", () => {
    for (const v of ["NOMO_TEST_PLATFORM", "NOMO_RUNTIME_CANDIDATES", "NOMO_TEST_HOSTNAME", "NOMO_TEST_WRITE_GATE", "NOMO_TEST_WATCHDOG_CHECK_LOG", "NOMO_TEST_NUMBERED_PROMPT"]) {
      expect(process.env[v]).toBeUndefined();
    }
    expect(platform({})).toBe(process.platform);
    expect(platform({ NOMO_TEST_PLATFORM: "" })).toBe(process.platform);
    expect(platform({ NOMO_TEST_PLATFORM: "linux" })).toBe("linux");
    const fixed = ["/a/bun", "/b/node"];
    expect(runtimeCandidates(fixed, {})).toBe(fixed);
    expect(runtimeCandidates(fixed, { NOMO_RUNTIME_CANDIDATES: " " })).toBe(fixed);
    expect(runtimeCandidates(fixed, { NOMO_RUNTIME_CANDIDATES: "/x/bun::/y/node" })).toEqual(["/x/bun", "/y/node"]);
    expect(hostname()).toBe(osHostname());
  });

  test("NOMO_TEST_WRITE_GATE unset does not pause; set, it waits while its file exists", async () => {
    const t0 = Date.now();
    await writeGate(undefined);
    expect(Date.now() - t0).toBeLessThan(50);
    const dir = mkdtempSync(join(tmpdir(), "gate-"));
    const file = join(dir, "gate");
    let open = true;
    const waiting = writeGate(file).then(() => { open = false; });
    await new Promise((r) => setTimeout(r, 60));
    expect([existsSync(file), open]).toEqual([true, true]);
    rmSync(file);
    await waiting;
    expect(open).toBe(false);
    rmSync(dir, { recursive: true });
  });

  test("this process's real clock was not shifted by importing the engine", () => {
    expect(Math.abs(Date.now() - new Date().getTime())).toBeLessThan(1000);
  });
});
