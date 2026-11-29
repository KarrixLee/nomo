// AG: launch (run.sh, hook-shim.sh) and the other agents' hooks.
import { expect } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";

const prompt = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" };

spec("BS-AG-09", "the first hook from a fresh plugin root installs the version-stable shim", { installShim: false, env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const root = sb.pluginCopy();
  const r = await sb.exec([join(root, "scripts/run.sh"), join(root, "dist/cc-status.mjs")], { stdin: prompt });

  expect(r.exitCode).toBe(0);
  const shim = sb.file("hook-shim.sh");
  expect(shim.mode).toBe("0700");
  expect(shim.text).toBe(readFileSync(join(root, "scripts/hook-shim.sh"), "utf8"));
  const stamp = sb.file("hook-shim.stamp");
  expect(stamp.text).toBe(`4 ${root}\n`);
  expect(stamp.mode).toBe("0600");
  expect(sb.file("").mode).toBe("0700");
  expect(sb.relay.events()).toHaveLength(1); // the bundle ran
});

spec("BS-AG-19", "the shim refuses entry names outside its whitelist", async (sb) => {
  for (const name of ["../x", "cc-status;id", "cursor-status", ""]) {
    const r = await sb.exec([sb.path("hook-shim.sh"), name], { stdin: prompt });
    expect([name, r.exitCode, r.stdout, r.stderr]).toEqual([name, 0, "", ""]);
  }
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls().filter((f) => f.startsWith("last-hook-"))).toEqual([]);
});

spec("BS-AG-157", "an Antigravity PreInvocation creates a working row and posts it", { machineName: "M", env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const conv = "c0ffee00-0000-4000-8000-000000000001";
  const t0 = Date.now();
  const r = await sb.run("antigravity-status", {
    args: ["PreInvocation"], stdin: { conversationId: conv, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro" },
  });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  // The checklist row says lastEvent "working"; an op:start record says "sessionStart" (facts, SessionRecord
  // field 9), which is what the engine writes. Reported to the architect; pinned to the facts here.
  expect(sb.file(`sessions/${conv}.json`).json()).toMatchObject({ agent: "antigravity", op: "start", lastEvent: "sessionStart", pid: expect.any(Number) });
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(await sb.phone.open(events[0].blob)).toMatchObject({ status: "working", agent: "antigravity", model: "gemini-3-pro", machine: "M" });
  expect(Number(sb.file("last-hook-antigravity").text)).toBeGreaterThanOrEqual(t0);
});
