// AG: Picker (interactive) and plan rendering (bin/nomo-ai.mjs). Engine-independent: the installer stays JS.
// Driven on a real terminal (cli.pty). The non-interactive plan render is BS-AG-52. BS-AG-72's numbered fallback
// prompt (stdin.setRawMode missing or throwing) is forced with NOMO_TEST_NUMBERED_PROMPT=1 (test seam).
import { expect } from "bun:test";
import { type Sandbox, spec } from "../../harness";
import { fakeCopy, INSTALLER, installer, plain, type PtyStep } from "./cli-kit";

const HINT = "enter install the ticked agents · space tick/untick · ↑↓ move · q quit";
const SHOW_CURSOR = "\x1b[?25h";
/** What a pty step waits for once the picker is up (short and ASCII, see PtyStep). */
const UP = "space tick/untick";
/** A machine where only Claude Code is detected (its folder, and a fake `claude`). */
function claudeOnly(sb: Sandbox) {
  const cli = installer(sb);
  sb.write("~/.claude/.keep", "");
  sb.fakeBin("claude");
  return cli;
}
/** The frames painted, in order, as visible lines (a paint is `ESC[2K<line>` joined by newlines, then ESC[0J). */
const frames = (out: string) => out.split("\x1b[0J").slice(0, -1).map((f) => plain(f.slice(f.indexOf("\x1b[2K"))).split("\n").slice(0, -1));
/** The settled frame: the last one painted, without the cursor marker or the hint. */
const settled = (out: string) => frames(out).at(-1)!.join("\n");

spec("BS-AG-55", "installer (engine-independent): Ctrl-C in the picker exits 130, repaints the settled frame and shows the cursor again", INSTALLER, async (sb) => {
  const cli = claudeOnly(sb);
  const r = await cli.pty([], [[UP, "\x03"]]);

  expect(r.exitCode).toBe(130);
  const tail = r.out.slice(r.out.lastIndexOf(HINT));
  expect(tail).toContain(SHOW_CURSOR);
  expect(settled(r.out)).toContain("  1. [*] Claude Code  (detected)");
  expect(settled(r.out)).not.toContain("❯");
  expect(settled(r.out)).not.toContain(HINT);
  expect(sb.fakeCalls("claude")).toEqual([]);
});

spec("BS-AG-67", "installer (engine-independent): the picker opens on the first detected agent, ticked; Enter installs exactly the ticked ones", INSTALLER, async (sb) => {
  const cli = claudeOnly(sb);
  const r = await cli.pty(["--dry-run", "--no-global"], [[UP, "\r"]]);

  expect(r.exitCode).toBe(0);
  expect(r.out).toContain("\x1b[?25l");
  expect(frames(r.out)[0]).toEqual([
    "",
    "  ❯ 1. [*] Claude Code  (detected)",
    "         claude plugin marketplace add KarrixLee/nomo",
    "         claude plugin install nomo-cc@nomo -y",
    "    2. [ ] OpenAI Codex  (not detected)",
    "    3. [ ] OpenCode  (not detected)",
    "    4. [ ] Cursor  (not detected)",
    "    5. [ ] Antigravity  (not detected)",
    "    6. [ ] Devin  (not detected)",
    "",
    `  ${HINT}`,
  ]);
  const out = plain(r.out);
  expect(out).toContain("would run: claude plugin install nomo-cc@nomo -y");
  expect(out).not.toContain("would run: codex");
  expect(out).not.toContain("Pair your phone now?");
});

spec("BS-AG-68", "installer (engine-independent): q, Esc, Ctrl-D, or Enter with nothing ticked quits with no changes", INSTALLER, async (sb) => {
  const cli = claudeOnly(sb);
  const ways: [string, PtyStep[]][] = [
    ["q", [[UP, "q"]]],
    ["Esc", [[UP, "\x1b"]]],
    ["Ctrl-D", [[UP, "\x04"]]],
    ["untick, then Enter", [[UP, " "], ["[ ] Claude Code", "\r"]]],
  ];
  for (const [label, steps] of ways) {
    const r = await cli.pty([], steps);
    expect([label, r.exitCode]).toEqual([label, 0]);
    expect(plain(r.out)).toContain("\nnomo-ai: nothing selected — no changes made.\n");
  }
  expect(sb.fakeCalls("claude")).toEqual([]);
});

spec("BS-AG-69", "installer (engine-independent): Ctrl-C or SIGINT in the picker exits 130 and leaves the terminal cooked with the cursor shown", INSTALLER, async (sb) => {
  const cli = claudeOnly(sb);
  const r = await cli.pty([], [[UP, "\x03"], [SHOW_CURSOR, "@sleep 300"], ["", "@stty"]]);
  expect(r.exitCode).toBe(130);
  const stty = /<<stty:([\s\S]*?)>>/.exec(r.out)![1]!;
  expect(stty).toMatch(/(^|\s)icanon(\s|$)/);
  expect(stty).toMatch(/(^|\s)echo(\s|$)/);

  const signal = await cli.pty([], [[UP, "@kill INT"]]);
  expect(signal.exitCode).toBe(130);
  expect(signal.out.slice(signal.out.lastIndexOf(HINT))).toContain(SHOW_CURSOR);
});

spec("BS-AG-70", "installer (engine-independent): number keys tick and move, j/k/arrows wrap, space toggles, and an unknown key repaints nothing", INSTALLER, async (sb) => {
  const cli = claudeOnly(sb);
  const byNumber = await cli.pty(["--dry-run", "--no-global"], [[UP, "2"], ["[*] OpenAI Codex", "\r"]]);
  expect(settled(byNumber.out)).toContain("  2. [*] OpenAI Codex  (not detected)\n         codex plugin marketplace add KarrixLee/nomo\n         codex plugin add nomo@nomo");

  // j → Codex, space ticks it, k → Claude, ↑ wraps to Devin, space ticks it.
  const moves = await cli.pty(["--dry-run", "--no-global"], [[UP, "j"], ["❯ 2.", " "], ["[*] OpenAI Codex", "k"], ["❯ 1.", "\x1b[A"], ["❯ 6.", " "], ["[*] Devin", "\r"]]);
  const ticks = settled(moves.out).split("\n").filter((l) => /^ {4}\d\. \[/.test(l)).map((l) => l.slice(4, 10));
  expect(ticks).toEqual(["1. [*]", "2. [*]", "3. [ ]", "4. [ ]", "5. [ ]", "6. [*]"]);

  const unknown = await cli.pty([], [[UP, "x"], ["", "@sleep 300"], ["", "q"]]);
  expect(unknown.exitCode).toBe(0);
  expect(plain(unknown.out).split(HINT)).toHaveLength(2); // the first frame only; q's settled frame has no hint
});

spec("BS-AG-71", "installer (engine-independent): picker lines are cut to the terminal width with …, and a resize repaints without a keypress", INSTALLER, async (sb) => {
  const cli = claudeOnly(sb);
  const r = await cli.pty([], [["enter install", "@cols 30"], ["the ticked a…", "q"]], { cols: 40 });
  expect(r.exitCode).toBe(0);

  const all = frames(r.out);
  const wide = all[0]!;
  expect(wide.filter((l) => l.endsWith("…")).length).toBeGreaterThan(0);
  expect(Math.max(...wide.map((l) => l.length))).toBe(39); // 38 (= 40 − 2) characters, then …

  const resized = all.find((f) => f.some((l) => l.endsWith("the ticked a…")))!;
  for (const line of resized) {
    expect(line.length).toBeLessThanOrEqual(29); // 28 (= 30 − 2) characters, then …
    if (line.length === 29) expect(line.endsWith("…")).toBe(true);
  }
});

spec("BS-AG-73", "installer (engine-independent): Ctrl-D at the pair question is a plain no: exit 0 (not node's 13), and the list still prints", INSTALLER, async (sb) => {
  const cli = claudeOnly(sb);
  const copy = fakeCopy(sb, sb.path("~/.nomo/plugin")); // something `pair` could run, so the question is asked
  const r = await cli.pty(["--no-global"], [[UP, "\r"], ["Pair your phone now?", "\x04"]]);

  expect(r.exitCode).toBe(0);
  expect(plain(r.out)).toContain("What's left:\n  1. Pair your phone: run `bunx nomo-ai pair` from any folder");
  expect(copy.calls()).toBe("");
});

spec("BS-AG-72", "installer (engine-independent): a terminal that cannot go raw gets the numbered prompt; junk is named, numbers toggle, Enter installs, EOF is a no", INSTALLER, async (sb) => {
  const cli = claudeOnly(sb);
  const PROMPT = "q to quit: ";
  const numbered = { env: { NOMO_TEST_NUMBERED_PROMPT: "1" } };
  // "1,3" toggles both ways: Claude off, OpenCode on (its dry run needs no CLI on PATH).
  const r = await cli.pty(["--dry-run", "--no-global"], [[PROMPT, "9\r"], ["not a choice: 9", "1,3\r"], ["[*] OpenCode", "\r"]], numbered);

  expect(r.exitCode).toBe(0);
  const out = plain(r.out);
  expect(out).toContain("  1. [*] Claude Code\n");
  expect(out).toContain("\nEnter to install the ticked agents, a number to tick/untick, q to quit: ");
  expect(out).toContain("\n  not a choice: 9\n");
  expect(out).toContain("  1. [ ] Claude Code\n");
  expect(out).toContain("  3. [*] OpenCode  (not detected)\n");
  expect(out).not.toContain(HINT); // never the arrow picker
  expect(out).not.toContain("would run: claude");
  expect(out).toContain("would run: git clone --depth 1 https://github.com/KarrixLee/nomo.git");

  const eof = await cli.pty([], [[PROMPT, "\x04"]], numbered);
  expect(eof.exitCode).toBe(0);
  expect(plain(eof.out)).not.toContain("would run:");
  expect(sb.fakeCalls("claude")).toEqual([]);
});
