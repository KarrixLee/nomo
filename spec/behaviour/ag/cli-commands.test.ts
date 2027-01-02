// AG: Commands: pair / status / reset / unpair / usage (`nomo setup`, engine/src/setup/commands.rs). The installer
// only runs an installed copy's `run.sh <entry>`; every copy here is a fake whose run.sh logs `<entry> <args>`.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";
import { fakeCopy, INSTALLER, INSTALLER_VERSION, installer } from "./cli-kit";

const NOT_INSTALLED = (runner: string) => `nomo-ai: Nomo is not installed on this computer yet — run \`${runner}\` first.\n`;
const USAGE_HEAD = `nomo-ai ${INSTALLER_VERSION} — install (or update) the Nomo plugin for your coding agents.`;
const stamp = (sb: Sandbox, root: string) => sb.write("hook-shim.stamp", `4 ${root}\n`);
/** Forget every installed copy and the stamp (between scenarios of one case). */
const wipe = (sb: Sandbox) => {
  for (const p of ["~/.nomo", "~/.codex", "~/.claude", "~/copies"]) rmSync(sb.path(p), { recursive: true, force: true });
  rmSync(sb.path("hook-shim.stamp"), { force: true });
};

spec("BS-AG-90", "installer: a command runs the installed copy's entry; stdout, args and exit code pass straight through", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const copy = fakeCopy(sb, sb.path("~/.nomo/plugin"), { body: "exit 3" });
  const status = await cli.run(["status", "--plain", "claude"]);
  expect([status.exitCode, status.stdout]).toEqual([3, "from-status-cmd\n"]);
  expect(copy.calls()).toBe("status-cmd --plain claude\n");

  await cli.run(["unpair", "--check"]);
  expect(copy.calls()).toBe("status-cmd --plain claude\nunpair --check\n");

  // `nomo usage off` (and `npx nomo-ai usage off`): the same `usage` entry /nomo-cc:usage runs.
  await cli.run(["usage", "off"]);
  expect(copy.calls()).toBe("status-cmd --plain claude\nunpair --check\nusage off\n");

  // `nomo approvals`: the switch /nomo-approvals runs, never the hook (which would wait for an event).
  rmSync(join(copy.root, "calls.log"));
  for (const args of [["approvals", "on"], ["approvals", "off"], ["approvals"]]) await cli.run(args);
  expect(copy.calls()).toBe("cc-permission on\ncc-permission off\ncc-permission status\n");
  const typo = await cli.run(["approvals", "of"]);
  expect([typo.exitCode, typo.stdout]).toEqual([2, ""]);
  expect(typo.stderr).toStartWith("usage: nomo approvals [on|off|status]");
  expect(copy.calls()).toBe("cc-permission on\ncc-permission off\ncc-permission status\n");
});

spec("BS-AG-91", "installer: `pair` is start then wait, `pair code` the typeable form; a failed start, --check and --help never wait", INSTALLER, async (sb) => {
  const cli = installer(sb);
  let copy = fakeCopy(sb, sb.path("~/.nomo/plugin"));
  await cli.run(["pair"]);
  await cli.run(["pair", "code"]);
  expect(copy.calls()).toBe("pair \npair wait\npair --show-code\npair wait\n");

  rmSync(join(copy.root, "calls.log"));
  copy = fakeCopy(sb, copy.root, { body: "exit 1" });
  const failed = await cli.run(["pair"]);
  expect(failed.exitCode).toBe(1);
  expect(copy.calls()).toBe("pair \n");

  rmSync(join(copy.root, "calls.log"));
  copy = fakeCopy(sb, copy.root);
  await cli.run(["pair", "--check"]);
  expect(copy.calls()).toBe("pair --check\n");

  rmSync(join(copy.root, "calls.log"));
  const help = await cli.run(["pair", "--help"]);
  expect(help.exitCode).toBe(0);
  expect(help.stdout.startsWith(USAGE_HEAD)).toBe(true);
  expect(copy.calls()).toBe("");
});

spec("BS-AG-92", "installer: the copy hooks last ran (the shim stamp, a path with a space) wins over ~/.nomo at the same version", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const nomo = fakeCopy(sb, sb.path("~/.nomo/plugin"), { version: "2.4.2" });
  const stamped = fakeCopy(sb, sb.path("~/cache copy/2.4.2"), { version: "2.4.2" });
  stamp(sb, stamped.root);
  await cli.run(["reset"]);

  expect(stamped.calls()).toBe("reset \n");
  expect(nomo.calls()).toBe("");
});

spec("BS-AG-93", "installer: the highest plugin version runs (numeric, release over prerelease); the stamp only breaks ties", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const codexCache = (v: string) => sb.path(`~/.codex/plugins/cache/nomo/nomo/${v}`);
  const claudeCache = (v: string) => sb.path(`~/.claude/plugins/cache/nomo/nomo-cc/${v}`);
  const scenarios: [label: string, stamped: [dir: string, version: string], other: [dir: string, version: string], winner: "stamped" | "other"][] = [
    ["older stamp", [sb.path("~/copies/a"), "2.3.53"], [sb.path("~/.nomo/plugin"), "2.4.2"], "other"],
    ["newer stamp", [sb.path("~/copies/a"), "2.5.0"], [sb.path("~/.nomo/plugin"), "2.4.2"], "stamped"],
    ["numeric, not lexical", [sb.path("~/copies/a"), "2.10.0"], [sb.path("~/.nomo/plugin"), "2.9.9"], "stamped"],
    ["stale stamp to a Codex cache", [codexCache("2.3.53"), "2.3.53"], [claudeCache("2.4.2"), "2.4.2"], "other"],
    ["tie", [sb.path("~/copies/a"), "2.4.2"], [sb.path("~/.nomo/plugin"), "2.4.2"], "stamped"],
    ["release over prerelease", [sb.path("~/copies/a"), "2.5.0-rc1"], [sb.path("~/.nomo/plugin"), "2.5.0"], "other"],
  ];
  for (const [label, [sd, sv], [od, ov], winner] of scenarios) {
    wipe(sb);
    const s = fakeCopy(sb, sd, { version: sv });
    const o = fakeCopy(sb, od, { version: ov });
    stamp(sb, s.root);
    await cli.run(["reset"]);
    expect([label, s.calls(), o.calls()]).toEqual([label, winner === "stamped" ? "reset \n" : "", winner === "other" ? "reset \n" : ""]);
  }
});

spec("BS-AG-94", "installer: a malformed stamp (one field, or a relative root) can never mean the current folder", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const evil = [fakeCopy(sb, sb.path("~/4")), fakeCopy(sb, sb.path("~/relative/plugin"))];
  for (const text of ["4\n", "4 relative/plugin\n"]) {
    sb.write("hook-shim.stamp", text);
    const r = await cli.run(["reset"], { cwd: sb.home });
    expect([text, r.exitCode, r.stderr]).toEqual([text, 1, NOT_INSTALLED("bunx nomo-ai")]);
  }
  expect(evil.map((c) => c.calls())).toEqual(["", ""]);
});

spec("BS-AG-95", "installer: a superseded (.orphaned_at) cache copy never runs, nor a copy missing the entry", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const orphan = fakeCopy(sb, sb.path("~/.codex/plugins/cache/nomo/nomo/2.9.0"));
  sb.write(join(orphan.root, ".orphaned_at"), "1700000000000");
  const live = fakeCopy(sb, sb.path("~/.codex/plugins/cache/nomo/nomo/2.4.2"));
  await cli.run(["status"]);
  expect([orphan.calls(), live.calls()]).toEqual(["", "status-cmd \n"]);

  wipe(sb);
  const partial = fakeCopy(sb, sb.path("~/.claude/plugins/cache/nomo/nomo-cc/2.9.0"), { entries: ["pair", "status-cmd", "unpair"] });
  const nomo = fakeCopy(sb, sb.path("~/.nomo/plugin"), { version: "2.5.0" });
  await cli.run(["reset"]);
  expect([partial.calls(), nomo.calls()]).toEqual(["", "reset \n"]);
});

spec("BS-AG-96", "installer: with nothing installed every command says so in one line naming the runner, exit 1", INSTALLER, async (sb) => {
  const cli = installer(sb);
  for (const command of ["pair", "status", "reset", "unpair", "usage"]) {
    const r = await cli.run([command]);
    expect([command, r.exitCode, r.stdout, r.stderr]).toEqual([command, 1, "", NOT_INSTALLED("bunx nomo-ai")]);
  }
  const npx = await cli.run(["status"], { env: { npm_config_user_agent: "npm/11.6.0 node/v22.20.0 darwin arm64" } });
  expect(npx.stderr).toBe(NOT_INSTALLED("npx nomo-ai"));
});

spec("BS-AG-97", "installer: with Codex installed `pair` also wires Codex's notify backstop; a failure there is one quiet line", INSTALLER, async (sb) => {
  const cli = installer(sb);
  let copy = fakeCopy(sb, sb.path("~/.nomo/plugin"));
  await cli.run(["pair"]);
  expect(copy.calls()).toBe("pair \npair wait\n"); // no Codex: nothing to wire

  sb.write("~/.codex/plugins/cache/nomo/nomo/.keep", "");
  rmSync(join(copy.root, "calls.log"));
  await cli.run(["pair"]);
  expect(copy.calls()).toBe("pair \npair wait\npair wire-notify\n");

  rmSync(join(copy.root, "calls.log"));
  copy = fakeCopy(sb, copy.root, { body: `[ "$1" = wire-notify ] && exit 1; exit 0` });
  const r = await cli.run(["pair"]);
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("from-pair\nfrom-pair\nfrom-pair\nCodex's notify backstop was not wired — $nomo-pair in Codex retries it.\n");
});
