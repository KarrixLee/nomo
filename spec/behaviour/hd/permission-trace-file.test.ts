// HD: permission trace file — permission-trace.log, the hold's only diagnostic: one JSON line per event,
// 0600, rotated once per process past 256 KiB.
import { expect } from "bun:test";
import { existsSync, rmSync } from "node:fs";
import { spec } from "../../harness";

const noSession = { hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "ls" }, permission_mode: "default" };

spec("BS-HD-46", "the trace is created 0600, is truncated once past 256 KiB, and every line is JSON with ts and pid", async (sb) => {
  const first = await sb.run("cc-permission", { stdin: noSession });
  expect(first.stdout).toBe("");
  const created = sb.file("permission-trace.log");
  expect(created.mode).toBe("0600");

  // Under the cap: appended to.
  const under = `${JSON.stringify({ ts: 1, pid: 1, event: "old" })}\n`.repeat(3_000);
  sb.write("permission-trace.log", under);
  await sb.run("cc-permission", { stdin: noSession });
  expect(sb.file("permission-trace.log").text.startsWith(under)).toBe(true);

  // Past the cap (300 KiB): truncated before this run's first line.
  const over = `${JSON.stringify({ ts: 1, pid: 1, event: "old", pad: "x".repeat(200) })}\n`.repeat(1_400);
  sb.write("permission-trace.log", over);
  expect(sb.file("permission-trace.log").size).toBeGreaterThan(262_144);
  const t0 = Date.now();
  const r = await sb.run("cc-permission", { stdin: noSession });
  const after = sb.file("permission-trace.log");
  expect(after.size).toBeLessThan(10_000);
  const lines = after.text.trim().split("\n").map((l) => JSON.parse(l));
  expect(lines.length).toBeGreaterThan(0);
  for (const line of lines) {
    expect(Object.keys(line).slice(0, 2)).toEqual(["ts", "pid"]);
    expect(line.pid).toBe(r.pid);
    expect(line.ts).toBeGreaterThanOrEqual(t0);
  }
  expect(lines.map((l) => l.event)).toContain("exit");
  expect(r.stdout).toBe("");
});

spec("BS-HD-60", "the hold's start line says hasAgentId (a boolean), and no trace line ever carries a boolean `agent`", async (sb) => {
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false } }); // the main-agent run ends without holding
  for (const [input, has] of [[{ ...noSession, session_id: "s1" }, false], [{ ...noSession, session_id: "s2", agent_id: "sub-1" }, true], [{ ...noSession, session_id: "s3", agent_id: "" }, false]] as const) {
    const r = await sb.run("cc-permission", { stdin: input, env: { NOMO_HOLD_POLL_MS: "100" } });
    expect(r.stdout).toBe("");
    const mine = sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === r.pid);
    const start = mine.filter((t) => t.event === "start");
    expect(start).toEqual([expect.objectContaining({ event: "start", session_id: input.session_id, tool_name: "Bash", hasAgentId: has })]);
    expect(Object.keys(start[0]!)).not.toContain("agent");
    expect(mine.filter((t) => typeof t.agent === "boolean")).toEqual([]);
  }
});

spec("BS-HD-65", "a withdrawing hold exit writes its exit line first, then a withdraw line with the outcome: 2xx, a relay error, or no card to withdraw", { timeoutMs: 60_000 }, async (sb) => {
  const holdInput = { ...noSession, session_id: "s1" };
  const FAST = { NOMO_HOLD_POLL_MS: "100" };
  /** This process's exit line and the withdraw line after it. */
  const exitThenWithdraw = (pid: number) => {
    const mine = sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === pid);
    const exit = mine.findIndex((t) => t.event === "exit");
    const withdraw = mine.findIndex((t) => t.event === "withdraw");
    return { exitFirst: exit >= 0 && withdraw > exit, exit: mine[exit], withdraw: mine[withdraw], withdraws: mine.filter((t) => t.event === "withdraw").length };
  };

  // SIGTERM mid-hold: the card is withdrawn; the relay answers the resolve 200, then 500.
  for (const status of [200, 500]) {
    if (status === 500) sb.relay.on("POST /v1/cc/decision/resolve", { status: 500, json: { error: "x" } });
    const polls = sb.relay.find("GET /v1/cc/decision/:id").length;
    const hold = sb.start("cc-permission", { stdin: holdInput, env: FAST });
    await sb.relay.waitFor("GET /v1/cc/decision/:id", { count: polls + 1 });
    hold.kill("SIGTERM");
    const r = await hold.done;
    expect(r.stdout).toBe("");
    const t = exitThenWithdraw(hold.pid);
    expect({ status, exitFirst: t.exitFirst, withdraws: t.withdraws }).toEqual({ status, exitFirst: true, withdraws: 1 });
    expect(t.exit).toMatchObject({ event: "exit", reason: "abandoned", seq: expect.any(Number) });
    expect(t.exit).not.toHaveProperty("resolveSent");
    expect(t.withdraw).toEqual({ ts: expect.any(Number), pid: hold.pid, event: "withdraw", reason: "abandoned", seq: t.exit.seq, resolveSent: status === 200, status });
  }

  // A signal before any card was POSTed (it lands while the hook still reads its stdin): nothing to
  // withdraw, and the withdraw line says so. A signal that beats the handler's install kills the process
  // outright (no trace at all), so that attempt is simply repeated with a longer head start.
  const posts = sb.relay.find("POST /v1/cc/decision").length;
  for (let headStartMs = 300; ; headStartMs *= 2) {
    const hook = sb.start("cc-permission", { keepStdinOpen: true, env: FAST });
    await Bun.sleep(headStartMs);
    hook.kill("SIGTERM");
    hook.stdin!.write(JSON.stringify(holdInput));
    hook.stdin!.end();
    const r = await hook.done;
    if (r.signal === "SIGTERM" && headStartMs < 5_000) continue;
    expect([r.exitCode, r.stdout]).toEqual([0, ""]);
    const t = exitThenWithdraw(hook.pid);
    expect(t.exitFirst).toBe(true);
    expect(t.exit).toMatchObject({ event: "exit", reason: "abandoned", seq: 0 });
    expect(t.withdraw).toEqual({ ts: expect.any(Number), pid: hook.pid, event: "withdraw", reason: "abandoned", seq: 0, resolveSent: false, skipped: "no-card" });
    break;
  }
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(posts); // no card went up
});

// The gap BS-HD-65's third part hits only under load, held open on purpose: the hold has read its stdin and
// built its card, and stops at NOMO_TEST_HOLD_GATE right before the first card POST; the signal lands
// there. A signal before the card POST means no card at all (TypeScript's signalledNow() check), never a
// card put up and then withdrawn.
spec("BS-HD-400", "a signal that lands after stdin is read but before the first card POST puts no card up", async (sb) => {
  const gate = sb.path("~/hold-gate");
  const hook = sb.start("cc-permission", { stdin: { ...noSession, session_id: "s1" }, env: { NOMO_HOLD_POLL_MS: "100", NOMO_TEST_HOLD_GATE: gate } });
  await sb.waitFor(() => existsSync(gate) || null, { what: "the hold at its first card POST" });
  hook.kill("SIGTERM");
  await Bun.sleep(300); // delivery: the signal is the process's before the gate opens
  rmSync(gate);
  const r = await hook.done;

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(0);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(0);
  const mine = sb.trace(undefined, "permission-trace.log").filter((t) => t.pid === hook.pid);
  expect(mine.some((t) => t.event === "signal" && t.signal === "SIGTERM")).toBe(true);
  expect(mine.filter((t) => t.event === "posted")).toEqual([]);
  const exit = mine.findIndex((t) => t.event === "exit");
  expect(mine[exit]).toMatchObject({ event: "exit", reason: "abandoned", seq: 0 });
  expect(mine.slice(exit + 1).find((t) => t.event === "withdraw")).toEqual({ ts: expect.any(Number), pid: hook.pid, event: "withdraw", reason: "abandoned", seq: 0, resolveSent: false, skipped: "no-card" });
  expect(mine.at(-1)).toMatchObject({ event: "exit-event", code: 0 });
});
