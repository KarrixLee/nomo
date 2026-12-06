// AG: One install wins: plugin vs installer (src/core/devin.ts) — the native plugin's copy goes quiet behind a
// live `nomo-ai --devin` install, and the installer refuses to take over a plugin install.
import { expect } from "bun:test";
import { cpSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";

spec("BS-AG-250", "the plugin's approve hook posts no card and prints no decision while the installer's hooks are live", { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0" } }, async (sb) => {
  const root = join(sb.home, ".nomo/plugin");
  sb.write(join(root, "scripts/run.sh"), "#!/bin/sh\n", { mode: 0o755 });
  const config = sb.write(join(sb.root, "devin-config.json"), {
    hooks: { PermissionRequest: [{ hooks: [{ type: "command", command: `'${root}/scripts/run.sh' '${root}/dist/devin-approve.mjs'; exit 0` }] }] },
  });
  const r = await sb.run("devin-approve", {
    args: ["--via=devin-plugin"], env: { NOMO_DEVIN_CONFIG: config },
    stdin: { hook_event_name: "PermissionRequest", session_id: "brawny-shirt", tool_name: "exec", tool_input: { command: "touch x" } },
  });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-276", "with Nomo in Devin's plugin lock.json the installer says so in one line and writes nothing", async (sb) => {
  const at = join(sb.root, "nomo/plugin");
  cpSync(join(PLUGIN, "scripts/devin-install.mjs"), join(at, "scripts/devin-install.mjs"));
  sb.write(join(at, "scripts/run.sh"), "#!/bin/sh\n", { mode: 0o755 });
  for (const b of ["devin-status", "devin-approve"]) sb.write(join(at, `dist/${b}.mjs`), "");
  sb.write("~/.local/share/devin/cli/plugins/lock.json", { resolved: [{ name: "devin-playbooks" }, { name: "nomo" }] });
  const r = await sb.exec([join(sb.binDir, "node"), join(realpathSync(at), "scripts/devin-install.mjs")]);

  expect([r.exitCode, r.stdout]).toEqual([0, "devin-install: Nomo is already installed as a Devin plugin — nothing to do\n"]);
  expect(sb.file("~/.config/devin/config.json").exists).toBe(false);
  expect(sb.file("~/.config/devin/skills").exists).toBe(false);
});
