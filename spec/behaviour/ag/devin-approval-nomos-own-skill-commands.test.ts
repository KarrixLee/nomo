// AG: Devin approval: Nomo's own skill commands (src/core/devin-approval.ts) — the safe /nomo-* commands
// are approved byte for byte, with no phone card; everything else, and every lookalike, asks.
import { expect } from "bun:test";
import { readFileSync, realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" } };
const ID = "brawny-shirt";
const APPROVE = '{"decision":"approve"}\n';
const GLOB = '"$HOME"/.local/share/devin/cli/plugins/cache/*nomo*/*/plugin';

/** The shim fallback's test: since D98 the shim must be this user's own file; before it, only executable. */
const SHIM_TEST = '[ -x "$NOMOS" ] && [ -O "$NOMOS" ]';
const SHIM_TEST_BEFORE_D98 = '[ -x "$NOMOS" ]';
/** The exact line a Devin skill runs (plugin/devin-skills, and the installer's copies). */
const skill = (loop: string, script: string, args: string, reinstall: string, shim = SHIM_TEST) =>
  `/bin/sh -c 'NOMOS="$HOME/.config/cc-status/hook-shim.sh"; for NOMOR in ${loop}; do [ -x "$NOMOR/scripts/run.sh" ] && [ -f "$NOMOR/dist/${script}.mjs" ] && exec "$NOMOR/scripts/run.sh" "$NOMOR/dist/${script}.mjs"${args ? ` ${args}` : ""}; done; ${shim} && exec "$NOMOS" ${script}${args ? ` ${args}` : ""}; echo "Nomo could not find its installed files - ${reinstall}"; exit 1'`;
const pluginForm = (script: string, args: string, shim = SHIM_TEST) => skill(GLOB, script, args, "reinstall: devin plugins install KarrixLee/nomo", shim);
const installerForm = (root: string, script: string, args: string, shim = SHIM_TEST) => skill(`"${root}"`, script, args, "re-run: bunx nomo-ai --devin", shim);

spec("BS-AG-258", "only the exact safe skill commands (status, approvals on|status) are approved without the phone, and only when paired", { ...S0, entries: ["devin-approve"] }, async (sb) => {
  // Real path: both runtimes report the module's resolved path (TMPDIR /var is a symlink on macOS).
  const root = realpathSync(sb.pluginCopy());
  const run = (tool_input: Record<string, unknown>) =>
    sb.run("devin-approve", { pluginRoot: root, stdin: { hook_event_name: "PermissionRequest", session_id: ID, tool_name: "exec", tool_input } });

  const safe = [
    pluginForm("status-cmd", "devin"), installerForm(root, "status-cmd", "devin"),
    pluginForm("cc-permission", "status"), pluginForm("cc-permission", "on"), installerForm(root, "cc-permission", "on"),
    `${pluginForm("status-cmd", "devin")}\n`, // one trailing newline is forgiven
    // A skill an installer wrote before D98 (no owner test on the shim) stays Nomo's own until it is re-run.
    pluginForm("status-cmd", "devin", SHIM_TEST_BEFORE_D98), installerForm(root, "cc-permission", "on", SHIM_TEST_BEFORE_D98),
  ];
  // The plugin's own skill lines are these, byte for byte.
  const shipped = readFileSync(join(PLUGIN, "devin-skills", "status", "SKILL.md"), "utf8").split("\n").filter((l) => l.startsWith("/bin/sh -c '"));
  expect(shipped).toEqual([pluginForm("status-cmd", "devin")]);
  for (const command of safe) {
    for (const extra of [{}, { workdir: "/w/api" }]) {
      const r = await run({ command, ...extra });
      expect([command, extra, r.stdout]).toEqual([command, extra, APPROVE]);
    }
  }
  expect(sb.relay.requests).toEqual([]);

  // Everything else asks the phone (the card expires at once, so each hold ends with no opinion).
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  const status = pluginForm("status-cmd", "devin");
  const asks: Record<string, unknown>[] = [
    { command: pluginForm("cc-permission", "off") },
    { command: pluginForm("pair", "") },
    { command: pluginForm("pair", "wait --timeout 60") },
    { command: pluginForm("reset", "") },
    { command: pluginForm("unpair", "") },
    { command: `${status} && rm -rf ~` },
    { command: `${status} ` },
    { command: `${status}\r` },
    { command: `${status}\n\n` },
    { command: installerForm(join(root, "other"), "status-cmd", "devin") },
    { command: status, env: { HOME: "/tmp" } },
  ];
  for (const input of asks) {
    const r = await run(input);
    expect([input, r.stdout]).toEqual([input, ""]);
  }
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(asks.length);

  // Unpaired: never auto-approved.
  rmSync(sb.path("config.json"));
  const before = sb.relay.requests.length;
  const r = await run({ command: status });
  expect(r.stdout).toBe("");
  expect(sb.relay.requests).toHaveLength(before);
});
