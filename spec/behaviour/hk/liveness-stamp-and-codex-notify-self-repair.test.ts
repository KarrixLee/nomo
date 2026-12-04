// HK: Liveness stamp and Codex notify self-repair — both run before the pairing gate, so they work on
// an unpaired machine too.
import { expect } from "bun:test";
import { existsSync, lstatSync, mkdirSync, readlinkSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";

spec("BS-HK-10", "an unpaired hook still stamps last-hook-<agent> with the epoch ms, and does nothing else", { paired: false }, async (sb) => {
  const t0 = Date.now();
  const r = await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "SessionStart", source: "startup", cwd: "/tmp/p", transcript_path: "" } });

  expect(r.exitCode).toBe(0);
  const stamp = Number(sb.file("last-hook-claude").text);
  expect(stamp).toBeGreaterThanOrEqual(t0);
  expect(stamp).toBeLessThanOrEqual(Date.now());
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-HK-11", "a Codex SessionStart re-points a stale nomo notify at the stable hook shim, once, keeping mode and a backup", { paired: false }, async (sb) => {
  const toml = (notify: string) => `model = "gpt-5"\n${notify}\n\n[profiles.fast]\nmodel = "gpt-5-mini"\n`;
  const stale = toml(`notify = ["/old/plugin/1.7.8/scripts/notify-chain.sh","/old/dist/codex-notify.mjs","--","say","hi"]`);
  const config = `${sb.codexHome}/config.toml`;
  const bak = `${config}.bak-nomo`;
  const sessionStart = (id: string) => ({ session_id: id, hook_event_name: "SessionStart", source: "startup", cwd: "/tmp/p", transcript_path: "" });

  // Not on any other event: a PreToolUse leaves the stale value byte-identical.
  sb.write(config, stale);
  await sb.run("codex-status", { stdin: { ...sessionStart("c0"), hook_event_name: "PreToolUse", tool_name: "Bash" } });
  expect(sb.file(config).text).toBe(stale);

  await sb.run("codex-status", { stdin: sessionStart("c1") });
  const repaired = toml(`notify = ${JSON.stringify([`${sb.home}/.config/cc-status/hook-shim.sh`, "codex-notify", "--", "say", "hi"])}`);
  expect(sb.file(config).text).toBe(repaired);
  expect(sb.file(config).mode).toBe("0600");
  expect(sb.file(bak).text).toBe(stale);
  expect(sb.file(bak).mode).toBe("0600");

  // Idempotent: a second session changes nothing, and the first backup is never overwritten.
  await sb.run("codex-status", { stdin: sessionStart("c2") });
  expect(sb.file(config).text).toBe(repaired);
  expect(sb.file(bak).text).toBe(stale);

  // A notify nomo never wrote is never touched.
  const foreign = toml(`notify = ["/usr/local/bin/notifier","--sound"]`);
  sb.write(config, foreign);
  await sb.run("codex-status", { stdin: sessionStart("c3") });
  expect(sb.file(config).text).toBe(foreign);
});

spec("BS-HK-2651", "a linked ~/.codex/config.toml stays a link: the self-repair and wire-notify write through to its target, and a dangling link is refused", { paired: false }, async (sb) => {
  const shim = `${sb.home}/.config/cc-status/hook-shim.sh`;
  const target = sb.path("~/dotfiles/codex.toml");
  const config = `${sb.codexHome}/config.toml`;
  sb.write(target, `model = "gpt-5"\nnotify = ["/old/plugin/1.7.8/scripts/notify-chain.sh","/old/dist/codex-notify.mjs","--","say","hi"]\n`);
  mkdirSync(sb.codexHome, { recursive: true });
  symlinkSync(target, config);
  const isLink = () => lstatSync(config).isSymbolicLink() && readlinkSync(config) === target;

  await sb.run("codex-status", { stdin: { session_id: "c1", hook_event_name: "SessionStart", source: "startup", cwd: "/tmp/p", transcript_path: "" } });
  expect(isLink()).toBe(true);
  expect(sb.file(target).text).toBe(`model = "gpt-5"\nnotify = ${JSON.stringify([shim, "codex-notify", "--", "say", "hi"])}\n`);
  expect(sb.file(target).mode).toBe("0600");

  // `pair wire-notify` (the pair flow's step) writes through the same link.
  sb.write(target, `model = "o3"\nnotify = ["prev","x"]\n`);
  const wired = await sb.run("pair", { args: ["wire-notify", PLUGIN], env: { NOMO_CC_DIR: join(sb.root, "cc") } });
  expect(wired.exitCode).toBe(0);
  expect(isLink()).toBe(true);
  expect(sb.file(target).text).toBe(`model = "o3"\nnotify = ${JSON.stringify([shim, "codex-notify", "--", "prev", "x"])}\n`);

  // A link to nothing: never replaced by a file of ours.
  rmSync(target);
  const dangling = await sb.run("pair", { args: ["wire-notify", PLUGIN], env: { NOMO_CC_DIR: join(sb.root, "cc") } });
  expect(dangling.exitCode).toBe(1);
  expect(dangling.stderr).toBe("nomo pair: could not write config.toml\n");
  expect(isLink()).toBe(true);
  expect(existsSync(target)).toBe(false);
});
