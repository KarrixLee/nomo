// HD: permission trace file — permission-trace.log, the hold's only diagnostic: one JSON line per event,
// 0600, rotated once per process past 256 KiB.
import { expect } from "bun:test";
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
