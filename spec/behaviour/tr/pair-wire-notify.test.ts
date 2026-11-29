// TR: `pair wire-notify` (Codex notify backstop) (checklist TR-137).
import { expect } from "bun:test";
import { PLUGIN, spec } from "../../harness";

spec("BS-TR-55", "pair wire-notify wires Codex notify through the stable shim, keeps the original command, backs up once, keeps the mode", { installShim: false }, async (sb) => {
  const toml = `${sb.codexHome}/config.toml`;
  const program = sb.path("~/.config/cc-status/hook-shim.sh");
  const wire = async () => {
    const r = await sb.run("pair", { args: ["wire-notify", PLUGIN] });
    return { code: r.exitCode, lines: r.stdout.split("\n").filter(Boolean) };
  };

  // No config.toml and no shim yet: the shim is installed 0700, config.toml created 0600, no backup.
  expect(await wire()).toEqual({ code: 0, lines: ["Codex notify backstop wired."] });
  expect(sb.file(program).mode).toBe("0700");
  expect(sb.file(toml).text).toBe(`notify = ${JSON.stringify([program, "codex-notify"])}\n`);
  expect(sb.file(toml).mode).toBe("0600");
  expect(sb.file(`${toml}.bak-nomo`).exists).toBe(false);

  // Unparseable notify line: refuse, print the manual line, touch nothing.
  sb.write(toml, 'notify = ["say", broken\n', { mode: 0o644 });
  expect(await wire()).toEqual({ code: 1, lines: [
    `Couldn't safely parse the existing notify line in ${toml} — set it manually to:`,
    `notify = ["${program}", "codex-notify", "--", <your original notify command…>]`,
  ] });
  expect(sb.file(toml).text).toBe('notify = ["say", broken\n');
  expect(sb.file(`${toml}.bak-nomo`).exists).toBe(false);

  // An existing notify: wrapped, original preserved after "--", one backup, mode kept.
  const original = 'model = "o3"\nnotify = ["say", "done"]\n\n[profiles.a]\nx = 1\n';
  sb.write(toml, original, { mode: 0o644 });
  expect(await wire()).toEqual({ code: 0, lines: ["Codex notify backstop wired (your original notify command is preserved and still runs)."] });
  expect(sb.file(toml).text).toBe(`model = "o3"\nnotify = ${JSON.stringify([program, "codex-notify", "--", "say", "done"])}\n\n[profiles.a]\nx = 1\n`);
  expect(sb.file(toml).mode).toBe("0644");
  expect(sb.file(`${toml}.bak-nomo`).text).toBe(original);
  expect(sb.file(`${toml}.bak-nomo`).mode).toBe("0644");

  // Second run: nothing to do.
  const wired = sb.file(toml).text;
  expect(await wire()).toEqual({ code: 0, lines: ["Codex notify backstop already wired — no change."] });
  expect(sb.file(toml).text).toBe(wired);

  // No notify at all: a plain one goes in above the first table; the first backup is never replaced.
  sb.write(toml, 'model = "o3"\n[profiles.a]\n', { mode: 0o600 });
  expect(await wire()).toEqual({ code: 0, lines: ["Codex notify backstop wired."] });
  expect(sb.file(toml).text).toBe(`model = "o3"\nnotify = ${JSON.stringify([program, "codex-notify"])}\n\n[profiles.a]\n`);
  expect(sb.file(toml).mode).toBe("0600");
  expect(sb.file(`${toml}.bak-nomo`).text).toBe(original);
});
