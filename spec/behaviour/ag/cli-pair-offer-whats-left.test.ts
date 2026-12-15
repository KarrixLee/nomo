// AG: Pair offer and "What's left" (`nomo setup`, engine/src/setup/flow.rs), plus the per-agent restart steps it
// lists. The installed copy that `pair` runs is a fake whose run.sh logs.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";
import { fakeCopy, fakeCopySh, INSTALLER, installer, plain, pluginCopySh } from "./cli-kit";

const QUESTION = "Pair your phone now? [Y/n]";
const ASKED = "Pair your phone now?"; // what a pty step waits for
const UP = "space tick/untick";
const PAIR_STEP = "Pair your phone: run `bunx nomo-ai pair` from any folder, then scan the QR code with the Nomo app. One pairing covers every agent.";
const PAIRED = { url: "https://relay.example", pairingId: "p", pcSecret: "s", e2eKeyB64: "k" };

/** Claude Code detected, a fake `claude`, and an installed copy at ~/.nomo/plugin whose `pair wait` stands
 *  for a scan: it writes a completed config.json (with `slowWait`, it says waiting-for-scan and sleeps instead).
 *  The slow wait is ONE process that prints its line only once it is the sleeper, so a Ctrl-C sent on that
 *  line always lands on it. Not `echo …; sleep 20` in run.sh: dash (Ubuntu's sh) catches SIGINT in a script
 *  and starts `sleep` with vfork under a blocked signal mask, so a Ctrl-C in that gap is swallowed and the
 *  sleep runs its full 20 s, past the pty's 15 s (NOM-393). */
function machine(sb: Sandbox, opts: { slowWait?: boolean } = {}) {
  const cli = installer(sb);
  sb.write("~/.claude/.keep", "");
  sb.fakeBin("claude");
  const wait = opts.slowWait
    ? `exec /usr/bin/perl -e '$|=1; print "waiting-for-scan\\n"; sleep 20'`
    : `printf '%s' '${JSON.stringify(PAIRED)}' > '${sb.path("config.json")}'`;
  const copy = fakeCopy(sb, sb.path("~/.nomo/plugin"), { body: `[ "$1" = wait ] && { ${wait}; }; exit 0` });
  return { cli, copy };
}
const whatsLeft = (out: string) => plain(out).split("What's left:\n")[1]?.split("\n\n")[0] ?? "";

spec("BS-AG-75", "installer: the list names the pair step first, then each agent's restart in agent order, then the docs", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude", `case "$*" in *"plugin install"*) ${fakeCopySh(sb.path("~/.claude/plugins/cache/nomo/nomo-cc/2.5.4"))} ;; esac`);
  sb.fakeBin("codex");
  sb.fakeBin("git", `[ "$1" = clone ] && { for d; do :; done; mkdir -p "$d/.git"; ${pluginCopySh('"$d"')}; }; exit 0`);
  const r = await cli.run(["--claude", "--codex", "--opencode", "--no-global"], { env: { CI: "true" } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout.endsWith(
    "What's left:\n" +
    `  1. ${PAIR_STEP}\n` +
    "  2. Restart Claude Code so Nomo's hooks load.\n" +
    "  3. Restart Codex, then type /hooks in it and trust the Nomo entries (Nomo stays off until you do).\n" +
    "  4. Restart OpenCode (it loads Nomo only when it starts).\n" +
    "\nDocs: https://docs.nomo.gg\n",
  )).toBe(true);
});

spec("BS-AG-105", "installer: an already paired computer is not asked and is told so; a pending pairing is asked", INSTALLER, async (sb) => {
  const { cli, copy } = machine(sb);
  sb.write("config.json", PAIRED);
  const paired = await cli.pty(["--claude", "--no-global"]);
  expect(paired.exitCode).toBe(0);
  expect(plain(paired.out)).not.toContain(QUESTION);
  expect(plain(paired.out)).toContain("This computer is already paired with your phone.\n");
  expect(plain(paired.out)).not.toContain("Pair your phone:");
  expect(copy.calls()).toBe("");

  const { e2eKeyB64: _, ...pending } = PAIRED; // QR shown, never scanned
  sb.write("config.json", pending);
  const asked = await cli.pty(["--claude", "--no-global"], [[ASKED, "n\r"]]);
  expect(asked.exitCode).toBe(0);
  expect(plain(asked.out)).toContain(QUESTION);
});

spec("BS-AG-106", "installer: Enter at the question runs `pair` (start, then wait), and the list is restarts only", INSTALLER, async (sb) => {
  const { cli, copy } = machine(sb);
  const r = await cli.pty(["--no-global"], [[UP, "\r"], [ASKED, "\r"]]);

  expect(r.exitCode).toBe(0);
  expect(copy.calls()).toBe("pair \npair wait\n");
  expect(whatsLeft(r.out)).toBe("  1. Restart Claude Code so Nomo's hooks load.");
  expect(plain(r.out)).not.toContain("Pair your phone:");
});

spec("BS-AG-107", "installer: --yes, CI and a non-terminal run never ask; CI=false or CI=0 on a terminal still asks", INSTALLER, async (sb) => {
  const { cli, copy } = machine(sb);
  const quiet = [
    ["-y on a terminal", () => cli.pty(["-y", "--no-global"])],
    ["CI=true on a terminal", () => cli.pty(["--claude", "--no-global"], [], { env: { CI: "true" } })],
    ["stdin /dev/null", async () => { const r = await cli.run(["--claude", "--no-global"]); return { exitCode: r.exitCode, out: r.stdout }; }],
  ] as const;
  for (const [label, go] of quiet) {
    const r = await go();
    expect([label, r.exitCode, plain(r.out).includes(QUESTION)]).toEqual([label, 0, false]);
    expect([label, whatsLeft(r.out).split("\n")[0]]).toEqual([label, `  1. ${PAIR_STEP}`]);
  }
  expect(copy.calls()).toBe("");

  for (const ci of ["false", "0"]) {
    const r = await cli.pty(["--claude", "--no-global"], [[ASKED, "n\r"]], { env: { CI: ci } });
    expect([ci, plain(r.out).includes(QUESTION)]).toEqual([ci, true]);
  }
});

spec("BS-AG-108", "installer: Codex installed in this run gets its notify backstop wired after pairing; Ctrl-C during the wait stops only the pairing", INSTALLER, async (sb) => {
  let { cli, copy } = machine(sb);
  sb.fakeBin("codex", `case "$*" in *"plugin add"*) mkdir -p '${sb.path("~/.codex/plugins/cache/nomo/nomo")}' ;; esac`);
  await cli.pty(["--no-global"], [[UP, "\r"], [ASKED, "\r"]]);
  expect(copy.calls()).toBe("pair \npair wait\npair wire-notify\n");

  for (const p of ["config.json", "~/.codex"]) rmSync(sb.path(p), { recursive: true, force: true });
  rmSync(join(copy.root, "calls.log"));
  await cli.pty(["--no-global"], [[UP, "\r"], [ASKED, "n\r"]]);
  expect(copy.calls()).toBe("");

  rmSync(sb.path("~/.codex"), { recursive: true, force: true });
  ({ cli, copy } = machine(sb, { slowWait: true }));
  sb.fakeBin("codex", `case "$*" in *"plugin add"*) mkdir -p '${sb.path("~/.codex/plugins/cache/nomo/nomo")}' ;; esac`);
  const interrupted = await cli.pty(["--no-global"], [[UP, "\r"], [ASKED, "\r"], ["waiting-for-scan", "\x03"]]);
  expect(interrupted.exitCode).toBe(0);
  expect(copy.calls()).toBe("pair \npair wait\n"); // no wire-notify after an interrupted wait
  expect(whatsLeft(interrupted.out)).toContain(`  1. ${PAIR_STEP}`);
  expect(plain(interrupted.out)).toContain("Docs: https://docs.nomo.gg");
});

spec("BS-AG-109", "installer: declining leads the list with the pair command; without a copy it names the in-agent command; nothing left says so", INSTALLER, async (sb) => {
  const { cli } = machine(sb);
  const declined = await cli.pty(["--no-global"], [[UP, "\r"], [ASKED, "n\r"]]);
  expect(whatsLeft(declined.out)).toBe(`  1. ${PAIR_STEP}\n  2. Restart Claude Code so Nomo's hooks load.`);

  rmSync(sb.path("~/.nomo"), { recursive: true });
  sb.write("~/.local/share/devin/cli/plugins/lock.json", { resolved: [{ name: "nomo" }] });
  const devin = await cli.run(["--devin", "-y", "--no-global"]);
  expect(whatsLeft(devin.stdout)).toBe("  1. Pair your phone: type /nomo:pair in devin, then scan the QR code with the Nomo app. One pairing covers every agent.");

  sb.write("~/.codex/plugins/cache/acme-mp/nomo/2.5.4/.keep", "");
  sb.write("~/.codex/config.toml", `[marketplaces.acme-mp]\nsource_type = "local"\n`);
  sb.write("config.json", PAIRED);
  sb.fakeBin("codex");
  const done = await cli.run(["--codex", "-y", "--no-global"]);
  expect(done.exitCode).toBe(0);
  expect(done.stdout).toContain("This computer is already paired with your phone.\nAll set — nothing left to do.\n\nDocs: https://docs.nomo.gg\n");
});
