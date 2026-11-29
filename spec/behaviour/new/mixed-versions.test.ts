// NEW: rows the plan adds — launch, mixed versions, downgrade. 2.5.3 is the vendored release in
// spec/fixtures/2.5.3 (sb.legacy); "the current helper" is whichever engine NOMO_ENGINE selects.
import { expect } from "bun:test";
import { PLUGIN_VERSION, spec } from "../../harness";

spec("BS-NEW-02", "a 2.5.3 hook leaves a newer running helper alone", { helper: true }, async (sb) => {
  const helper = await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } });
  expect(sb.file("watchdog.pid").text).toMatch(new RegExp(`^${helper.pid} ${PLUGIN_VERSION.replace(/\./g, "\\.")}\\b`));

  const old = sb.legacy("2.5.3");
  const r = await old.run("cc-status", {
    stdin: { session_id: "s1", hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" },
  });

  expect(r.exitCode).toBe(0);
  expect(sb.relay.events().map((e) => e.sessionId)).toContain("s1"); // the old hook still delivered
  expect(sb.file("watchdog.pid").text.split(" ")[0]).toBe(String(helper.pid));
  expect(() => process.kill(helper.pid, 0)).not.toThrow();
  expect(sb.helperProcesses().map((p) => p.pid)).toEqual([helper.pid]);
});
