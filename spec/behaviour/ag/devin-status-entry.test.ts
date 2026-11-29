// AG: Devin status entry (src/entries/devin-status.ts) — stdin in, exit 0, silent; the plugin copy stands down.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0" } };
const ID = "brawny-shirt";
const prompt = { hook_event_name: "UserPromptSubmit", session_id: ID, prompt_id: "p1", prompt: "fix the login bug" };

spec("BS-AG-228", "a Devin prompt stamps liveness, creates a 0600 devin row and posts one sealed start", S0, async (sb) => {
  const t0 = Date.now();
  const r = await sb.run("devin-status", { stdin: prompt });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  const stamp = sb.file("last-hook-devin").text;
  expect(stamp).toMatch(/^\d+$/);
  expect(Number(stamp)).toBeGreaterThanOrEqual(t0);
  const rec = sb.file(`sessions/${ID}.json`);
  expect(rec.mode).toBe("0600");
  expect(rec.json()).toMatchObject({ agent: "devin", op: "start", turnId: "p1" });
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  expect(events[0]).toMatchObject({ v: 2, sessionId: ID, op: "start", prio: 0 });
  const blob = await sb.phone.open(events[0].blob);
  expect(blob).toMatchObject({ agent: "devin", status: "working", title: "fix the login bug", label: "api" });
  expect(blob).not.toHaveProperty("model");
});

spec("BS-AG-230", "outside Devin (no DEVIN_PROJECT_DIR) or on junk stdin the status hook writes and sends nothing", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const r = await sb.run("devin-status", { stdin: prompt });
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(sb.file("last-hook-devin").exists).toBe(false);

  for (const stdin of ["garbage", "[]", "null", ""]) {
    const j = await sb.run("devin-status", { stdin, env: S0.env });
    expect([stdin, j.exitCode, j.stdout, j.stderr]).toEqual([stdin, 0, "", ""]);
  }
  expect(sb.file("last-hook-devin").exists).toBe(false);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-249", "the native plugin's status hook stands down only while a live installer install is in Devin's config", { paired: true }, async (sb) => {
  const root = join(sb.home, ".nomo/plugin");
  sb.write(join(root, "scripts/run.sh"), "#!/bin/sh\n", { mode: 0o755 });
  const cmd = (b: string, tail = "") => `'${root}/scripts/run.sh' '${root}/dist/${b}'${tail}`;
  const installer = { hooks: { UserPromptSubmit: [{ hooks: [{ type: "command", command: cmd("devin-status.mjs") }] }], PermissionRequest: [{ hooks: [{ type: "command", command: cmd("devin-approve.mjs", "; exit 0") }] }] } };
  const config = sb.write(join(sb.root, "devin-config.json"), installer);
  const env = { ...S0.env, NOMO_DEVIN_CONFIG: config };
  const plugin = (id: string) => sb.run("devin-status", { args: ["--via=devin-plugin"], env, stdin: { ...prompt, session_id: id } });

  // Installer live → the plugin copy is silent: no stamp, no record, no frame.
  let r = await plugin("a1");
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.file("last-hook-devin").exists).toBe(false);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);

  // The same hook without the flag is the installer's own → runs.
  r = await sb.run("devin-status", { env, stdin: { ...prompt, session_id: "a2" } });
  expect(sb.file("last-hook-devin").exists).toBe(true);
  expect(sb.file("sessions/a2.json").exists).toBe(true);

  // No installer hooks / a dead checkout → the plugin copy runs.
  sb.write(config, { version: 1 });
  await plugin("a3");
  expect(sb.file("sessions/a3.json").exists).toBe(true);

  sb.write(config, installer);
  await plugin("a4");
  expect(sb.file("sessions/a4.json").exists).toBe(false);
  rmSync(join(root, "scripts/run.sh"));
  await plugin("a5");
  expect(sb.file("sessions/a5.json").exists).toBe(true);

  // JSONC (a comment and a trailing comma) with a live checkout still counts.
  sb.write(join(root, "scripts/run.sh"), "#!/bin/sh\n", { mode: 0o755 });
  sb.write(config, `{\n  // my org\n  "hooks": { "Stop": [ { "hooks": [ { "command": ${JSON.stringify(cmd("devin-status.mjs"))}, }, ], }, ], },\n}\n`);
  await plugin("a6");
  expect(sb.file("sessions/a6.json").exists).toBe(false);
});
