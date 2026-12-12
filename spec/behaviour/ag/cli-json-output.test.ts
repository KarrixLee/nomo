// AG: `nomo setup --json` (engine/src/setup/flow.rs + out.rs, NOM-340): the Nomo app's first launch and the
// Windows installer. Never asks, never pairs, never installs the short command; stdout carries one JSON object
// per agent and nothing else, every human line (and every child's output) goes to stderr.
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync, renameSync } from "node:fs";
import { join } from "node:path";
import { expectJson, PLUGIN_VERSION, spec } from "../../harness";
import { fakeCopy, INSTALLER, installer, plain } from "./cli-kit";

const REFUSED = "nomo-ai: --json never asks, so name the agents (--claude, --opencode, … or --all) or pass --yes.\n";
const lines = (stdout: string) => stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l));

spec("BS-AG-373", "installer: --json without named agents or --yes refuses with exit 2, even on a terminal, and asks nothing", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  sb.write("~/.claude/.keep", "");

  const piped = await cli.run(["--json"]);
  expect([piped.exitCode, piped.stdout, piped.stderr]).toEqual([2, "", REFUSED]);

  const tty = await cli.pty(["--json"], [], { waitS: 8 });
  expect(tty.exitCode).toBe(2);
  expect(plain(tty.out)).toContain(REFUSED);
  expect(plain(tty.out)).not.toContain("space tick/untick"); // no picker
  expect(sb.fakeCalls("claude")).toEqual([]);
});

spec("BS-AG-374", "installer: --json prints one JSON object per agent on stdout, the human text and the child's output on stderr, and exits 1 when any agent failed", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude", "echo claude-said-this");
  sb.fakeBin("codex", `[ "$2" = add ] && [ "$3" = nomo@nomo ] && exit 4; exit 0`);
  const r = await cli.run(["--json", "--claude", "--codex", "--all"]);

  expect(r.exitCode).toBe(1);
  const out = lines(r.stdout);
  expect(out.map((o) => o.agent)).toEqual(["cursor", "antigravity", "devin", "claude", "codex", "opencode"]); // the --all skips first
  expectJson(out.find((o) => o.agent === "claude"), { agent: "claude", ok: true, action: "installed" });
  expectJson(out.find((o) => o.agent === "codex"), {
    agent: "codex", ok: false, action: "failed",
    error: "codex plugin add nomo@nomo\n  exited 4",
    hint: "Run that command by hand. Codex >= 0.142 is required for `codex plugin`.",
  });
  expectJson(out.find((o) => o.agent === "cursor"), { agent: "cursor", ok: true, action: "skipped", reason: "not found on this machine" });
  expect(out.find((o) => o.agent === "opencode")).toMatchObject({ agent: "opencode", ok: false, action: "failed" }); // the kit's git refuses the clone
  expect(r.stderr).toContain("Claude Code\n  $ claude plugin marketplace add KarrixLee/nomo\nclaude-said-this\n");
  expect(r.stderr).toContain("nomo-ai: OpenAI Codex — FAILED\n");
  expect(r.stdout).not.toContain("claude-said-this");
  expect(r.stdout).not.toContain("Nomo plugin installer");
});

spec("BS-AG-375", "installer: --json on a terminal never asks to pair, never pairs, never installs the short command and prints no What's left", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  sb.fakeBin("npm");
  const copy = fakeCopy(sb, sb.path("~/.nomo/plugin")); // something `pair` could run, so a person would be asked
  const r = await cli.pty(["--json", "--claude"], [], { waitS: 8 });

  expect(r.exitCode).toBe(0);
  const out = plain(r.out);
  expect(out).toContain('{"agent":"claude","ok":true,"action":"installed"}\n');
  expect(out).not.toContain("Pair your phone");
  expect(out).not.toContain("What's left");
  expect(copy.calls()).toBe("");
  expect(sb.fakeCalls("npm")).toEqual([]);
  expect(sb.fakeCalls("claude")).toHaveLength(3); // marketplace add, marketplace update, install
});

spec("BS-AG-818", "installer: --json with the minimal PATH a Nomo app launched from Finder passes (launchd's /usr/bin:/bin) still detects and runs the agents installed outside it: Claude Code in ~/.local/bin (its own installer's folder) and Codex in Homebrew's folder (the suite's stand-in); with neither, nothing is found", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const minimal = { env: { PATH: "/usr/bin:/bin" } };
  const none = await cli.run(["--json", "--yes"], minimal);
  expect(none.exitCode).toBe(1);
  expect(lines(none.stdout).every((o) => o.action === "skipped" && o.reason === "not found on this machine")).toBe(true);
  expect(none.stderr).toContain("found no Claude Code, Codex");

  // A logged fake (sb.fakeBin), moved out of the sandbox bin, which is not on this PATH.
  const plantIn = (dir: string, name: string) => {
    mkdirSync(dir, { recursive: true });
    renameSync(sb.fakeBin(name), join(dir, name));
  };
  plantIn(sb.path("~/.local/bin"), "claude");
  plantIn(sb.installBin, "codex");
  const r = await cli.run(["--json", "--yes"], minimal);

  expect(r.exitCode).toBe(0);
  expect(lines(r.stdout)).toEqual([
    { agent: "claude", ok: true, action: "installed" },
    { agent: "codex", ok: true, action: "installed" },
  ]);
  expect(sb.fakeCalls("claude").map((a) => a.slice(0, 2).join(" "))).toEqual(["plugin marketplace", "plugin marketplace", "plugin install"]);
  expect(sb.fakeCalls("codex").length).toBeGreaterThan(0);
});

spec("BS-AG-819", "installer: every agent install (not a dry run, not an uninstall) records its version in desktop-setup, so Nomo Desktop's first launch does not set the agents up again or open a second pairing page", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const marker = join(sb.ccDir, "desktop-setup");
  sb.fakeBin("claude");

  await cli.run(["--json", "--claude", "--dry-run"]);
  expect(existsSync(marker)).toBe(false);
  const removed = await cli.run(["uninstall", "--cursor", "--json"]);
  expect([removed.exitCode, existsSync(marker)]).toEqual([0, false]);

  const r = await cli.run(["--json", "--claude"]);
  expect(r.exitCode).toBe(0);
  expect(readFileSync(marker, "utf8")).toMatch(new RegExp(`^${PLUGIN_VERSION.replaceAll(".", "\\.")} \\S+$`)); // "<version> <build>"

  // Nomo Desktop's own runs pass --agents-only (Windows: never Nomo itself); elsewhere it changes nothing.
  const own = await cli.run(["--json", "--agents-only", "--claude"]);
  expect([own.exitCode, lines(own.stdout)]).toEqual([0, [{ agent: "claude", ok: true, action: "installed" }]]);
  const refused = await cli.run(["uninstall", "--agents-only", "--claude", "--json"]);
  expect([refused.exitCode, refused.stdout, refused.stderr]).toEqual([2, "", expect.stringContaining("--agents-only is for setting agents up, not for uninstall")]);
});
