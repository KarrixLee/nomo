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
