// AG: Output, colour, banner, runner naming (bin/nomo-ai.mjs). Engine-independent: the installer stays JS.
import { expect } from "bun:test";
import { symlinkSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";
import { INSTALLER, INSTALLER_VERSION, installer, NOMO_AI, plain } from "./cli-kit";

const ONE_LINE = `nomo-ai ${INSTALLER_VERSION} — Nomo plugin installer\n`;
const BOLD_NAME = "\x1b[1mnomo-ai\x1b[0m";

spec("BS-AG-56", "installer (engine-independent): colour and the gradient banner only on a wide enough terminal; NO_COLOR and FORCE_COLOR are honoured", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const args = ["--dry-run", "--claude", "--no-global"];

  const wide = await cli.pty(args, [], { env: { NO_COLOR: undefined }, cols: 160 });
  expect(wide.exitCode).toBe(0);
  expect(wide.out).toContain("\x1b[38;2;");
  expect(plain(wide.out)).toContain(`\n  nomo-ai ${INSTALLER_VERSION}\n  ${"─".repeat(21)}\n  Nomo plugin installer\n`);
  expect(plain(wide.out)).not.toContain(ONE_LINE);

  const narrow = await cli.pty(args, [], { env: { NO_COLOR: undefined }, cols: 24 });
  expect(narrow.out).not.toContain("\x1b[38;2;");
  expect(plain(narrow.out)).toContain(ONE_LINE);

  const noColor = await cli.pty(args, [], { cols: 160 }); // the kit sets NO_COLOR=1
  expect(noColor.out.startsWith(ONE_LINE.replace("\n", "\r\n"))).toBe(true);
  expect(noColor.out).not.toContain("\x1b[");

  const piped = await cli.run(args, { env: { NO_COLOR: undefined } });
  expect(piped.stdout.startsWith(ONE_LINE)).toBe(true);
  expect(piped.stdout).not.toContain("\x1b[");

  const forced = await cli.run(args, { env: { NO_COLOR: undefined, FORCE_COLOR: "1" } });
  expect(forced.stdout.startsWith(`${BOLD_NAME} \x1b[2m${INSTALLER_VERSION}\x1b[0m — Nomo plugin installer\n`)).toBe(true);

  const forcedOff = await cli.run(args, { env: { NO_COLOR: undefined, FORCE_COLOR: "0" } });
  expect(forcedOff.stdout).not.toContain("\x1b[");
});

const NO_SUGGESTION = /(bunx|npx) nomo (pair|status|reset|unpair|uninstall)/;

spec("BS-AG-57", "installer (engine-independent): help names the runner it came through, and never suggests `bunx nomo` / `npx nomo`", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const bunx = await cli.run(["--help"]);
  expect(bunx.stdout).toContain("\n  bunx nomo-ai pair ");
  expect(bunx.stdout).toContain("\n  npx nomo-ai              same, without bun\n");
  expect(bunx.stdout).toContain("\nShort form:");
  expect(bunx.stdout).toContain("\n  Claude Code   claude plugin uninstall nomo-cc@nomo\n  Codex         codex plugin remove nomo@nomo\n  Devin plugin  devin plugins remove nomo");
  expect(bunx.stdout).not.toMatch(NO_SUGGESTION);

  const npx = await cli.run(["--help"], { env: { npm_config_user_agent: "npm/11.6.0 node/v22.20.0 darwin arm64" } });
  expect(npx.stdout).toContain("\n  npx nomo-ai pair ");
  expect(npx.stdout).not.toContain("bunx nomo-ai");
  expect(npx.stdout).not.toMatch(NO_SUGGESTION);
});

spec("BS-AG-58", "installer (engine-independent): run as `nomo`, the help says `nomo` and drops the short-form paragraph", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const nomo = join(sb.home, "nomo");
  symlinkSync(NOMO_AI, nomo);
  const r = await cli.run(["--help"], { argv0: nomo });

  expect(r.exitCode).toBe(0);
  expect(r.stdout.startsWith(`nomo ${INSTALLER_VERSION} —`)).toBe(true);
  expect(r.stdout).toContain("\n  nomo pair ");
  expect(r.stdout).not.toContain("Short form:");
  expect(r.stdout).not.toMatch(NO_SUGGESTION);
});
