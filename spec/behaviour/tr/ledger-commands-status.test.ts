// TR: `status` (status-cmd) — ledger GAP fills (checklist TR-147, TR-149, TR-151): the Codex plugin
// states and double-fire problems, the Plan-answer bridge row, the hooks-not-firing gates, the Plan row
// when the tier is unknown, the unpaired machine block, per-agent session counts, Devin, the no-argument
// render and OpenCode's installed stub.
import { expect } from "bun:test";
import { readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, spec, type Sandbox } from "../../harness";

const MIN = 60_000;
const DAY = 24 * 60 * MIN;
// "now" for the status process: ages on this screen are floored, so fixtures are dated from the same T.
const at = (T: number) => ({ NOMO_TEST_NOW_MS: String(T) });
const sub = (label: string, value: string) => `  ${label.padEnd(12)}${value}`;
const cont = (text: string) => `${" ".repeat(14)}${text}`;
const isProblem = (l: string) => l.startsWith(cont("!"));

async function status(sb: Sandbox, args: string[] = [], env: Record<string, string | undefined> = {}): Promise<string[]> {
  const r = await sb.run("status-cmd", { args, env });
  expect(r.exitCode).toBe(0);
  expect(r.stderr).toBe("");
  return r.stdout.split("\n");
}

/** Codex's config.toml: the native nomo plugin section (unless installed:false) + trusted-hook sections. */
function codexToml(o: { installed?: boolean; enabled?: boolean; trusted?: number; ccTrusted?: number }): string {
  const parts: string[] = [];
  if (o.installed !== false) {
    parts.push('[plugins."nomo@nomo"]');
    if (o.enabled !== undefined) parts.push(`enabled = ${o.enabled}`);
    parts.push("");
  }
  for (let i = 0; i < (o.trusted ?? 0); i++) parts.push(`[hooks.state."nomo@nomo:hooks/codex-hooks.json#h${i}"]`, `trusted_hash = "deadbeef${i}"`, "");
  for (let i = 0; i < (o.ccTrusted ?? 0); i++) parts.push(`[hooks.state."nomo-cc@nomo:hooks/hooks.json#h${i}"]`, `trusted_hash = "cafebabe${i}"`, "");
  return parts.join("\n");
}
/** A legacy ~/.codex/hooks.json registering our command under `n` events. */
const legacyHooks = (n: number) => ({
  hooks: Object.fromEntries(["SessionStart", "Stop", "PreToolUse", "PostToolUse", "UserPromptSubmit", "PermissionRequest"].slice(0, n)
    .map((e) => [e, [{ hooks: [{ command: "node ~/.codex/plugins/nomo/dist/codex-status.mjs" }] }]])),
});

spec("BS-TR-73", "status codex: the Plugin row's states, the untrusted / disabled / legacy problems, and both double-fire warnings", { entries: ["status-cmd"] }, async (sb) => {
  const toml = `${sb.codexHome}/config.toml`;
  const hooksJson = `${sb.codexHome}/hooks.json`;
  const codex = async (cfg: string | null, legacy: number | null) => {
    rmSync(toml, { force: true });
    rmSync(hooksJson, { force: true });
    if (cfg !== null) sb.write(toml, cfg);
    if (legacy !== null) sb.write(hooksJson, legacyHooks(legacy));
    const out = await status(sb, ["codex"]);
    return { out, plugin: out.find((l) => l.startsWith("  Plugin")), problems: out.filter(isProblem) };
  };
  /** The `!` line `what` and, right under it, its `→` fix. */
  const problemWithFix = (out: string[], what: string, fix: string) => {
    const i = out.indexOf(cont(`! ${what}`));
    expect(i).toBeGreaterThan(0);
    expect(out[i + 1]).toBe(cont(`→ ${fix}`));
  };
  const CC_DOUBLE = "Also runs the Claude Code plugin's hooks on every Codex event — double the work, no benefit.";

  let r = await codex(null, null);
  expect(r.plugin).toBe(sub("Plugin", "not installed"));
  expect(r.problems).toEqual([]);

  // Since NOM-290 the row is Codex's own verdict (BS-NEW-2910…2913), read from the installed copy: give
  // Codex the real plugin's manifest and hook declarations, never trusted.
  const cache = `${sb.codexHome}/plugins/cache/nomo/nomo/${PLUGIN_VERSION}`;
  sb.write(`${cache}/.codex-plugin/plugin.json`, readFileSync(join(PLUGIN, ".codex-plugin/plugin.json")));
  sb.write(`${cache}/hooks/codex-hooks.json`, readFileSync(join(PLUGIN, "hooks/codex-hooks.json")));
  r = await codex(codexToml({ enabled: true, trusted: 0 }), null);
  expect(r.plugin).toBe(sub("Plugin", "installed, hooks NOT trusted"));
  problemWithFix(r.out, "Codex has not trust-reviewed Nomo's hooks, so Codex sessions stay invisible.", "in Codex run /hooks and trust the Nomo entries");

  r = await codex(codexToml({ enabled: false, trusted: 7 }), null);
  expect(r.plugin).toBe(sub("Plugin", "installed, disabled"));
  problemWithFix(r.out, "The Nomo plugin is switched off in Codex — Codex sessions never reach your phone.", "re-enable the nomo plugin in Codex");

  r = await codex(null, 6);
  expect(r.plugin).toBe(sub("Plugin", "legacy hooks.json (6 events)"));
  expect(r.out[r.out.indexOf(r.plugin!) + 1]).toBe(cont("these still work, but the native Nomo plugin is the supported path now"));
  expect(r.problems).toEqual([]);

  // Native enabled + trusted AND the legacy entries: every event fires twice; no migrate hint. (These
  // `#h<n>` entries are a key shape Codex no longer writes: the verdict is unknown, never a count.)
  r = await codex(codexToml({ enabled: true, trusted: 10 }), 6);
  expect(r.plugin).toBe(sub("Plugin", "installed, hook trust unknown"));
  problemWithFix(r.out, "~/.codex/hooks.json still has 6 legacy Nomo event(s) — every Codex event is sent twice.",
    "delete the Nomo entries (command contains codex-status.mjs) from ~/.codex/hooks.json");
  expect(r.out.join("\n")).not.toContain("the supported path now");

  // Codex also runs the Claude plugin's hooks (nomo-cc trusted in config.toml) next to the native ones.
  r = await codex(codexToml({ enabled: true, trusted: 7, ccTrusted: 6 }), null);
  problemWithFix(r.out, CC_DOUBLE, "in Codex run /hooks and untrust the `nomo-cc@nomo` entries");
  // Only one of the two trusted: no auto-discovery warning.
  r = await codex(codexToml({ enabled: true, trusted: 7 }), null);
  expect(r.plugin).toBe(sub("Plugin", "installed, hook trust unknown"));
  expect(r.problems).toEqual([]);
  r = await codex(codexToml({ installed: false, ccTrusted: 6 }), null);
  expect(r.plugin).toBe(sub("Plugin", "not installed"));
  expect(r.problems).toEqual([]);
});

spec("BS-TR-74", "the Codex Plan row says whether a live app-server control socket makes Plan questions answerable from the phone; never a problem", { entries: ["status-cmd"] }, async (sb) => {
  const HERE = sub("Plan", "questions can only be answered here — run `codex app-server daemon start` before launching Codex");
  const PHONE = sub("Plan", "questions are answerable from your phone");
  sb.write(`${sb.codexHome}/config.toml`, codexToml({ enabled: true, trusted: 10 }));

  let out = await status(sb, ["codex"]);
  expect(out).toContain(HERE);
  expect(out.filter(isProblem)).toEqual([]);
  // Somebody else's view drops the capability row altogether.
  out = await status(sb, ["claude"]);
  expect(out.join("\n")).not.toContain("questions");
  expect(out.filter(isProblem)).toEqual([]);

  const daemon = await sb.codexAppServer();
  out = await status(sb, ["codex"]);
  expect(out).toContain(PHONE);
  expect(out).not.toContain(HERE);
  expect(out.filter(isProblem)).toEqual([]);
  await daemon.stop();
});

spec("BS-TR-75", "Codex hooks NOT FIRING: paired + plugin installed + a rollout within 7 days + no stamp; every other gate stays quiet", { entries: ["status-cmd"] }, async (sb) => {
  const T = Date.now();
  const rollout = `${sb.codexHome}/sessions/2026/07/08/rollout-2026-07-08T00-00-00-abc.jsonl`;
  const toml = `${sb.codexHome}/config.toml`;
  const installed = () => sb.write(toml, '[plugins."nomo@nomo"]\n\n[hooks.state."nomo@nomo:hooks/codex-hooks.json#h0"]\ntrusted_hash = "d0"\n');
  const warned = (out: string[]) => out.some((l) => l.startsWith(cont("! Codex was active")));

  installed();
  sb.write(rollout, "{}\n", { mtimeMs: T - 3 * MIN });
  let out = await status(sb, [], at(T));
  const i = out.indexOf(cont("! Codex was active 3m ago but Nomo never heard about it (none has ever run) — nothing new will reach your phone."));
  expect(i).toBeGreaterThan(0);
  expect(out[i + 1]).toBe(cont("→ run /hooks in Codex to re-trust, or reinstall the plugin — known upstream bugs #16430/#30835"));
  expect(out).toContain(sub("Hooks", "NOT FIRING"));

  // A fresh stamp: healthy.
  sb.write("last-hook-codex", String(T - 2 * MIN));
  out = await status(sb, [], at(T));
  expect(warned(out)).toBe(false);
  expect(out).toContain(sub("Hooks", "firing · last 2m ago"));
  rmSync(sb.path("last-hook-codex"));

  // The rollout is older than 7 days.
  sb.write(rollout, "{}\n", { mtimeMs: T - 8 * DAY });
  expect(warned(await status(sb, [], at(T)))).toBe(false);
  sb.write(rollout, "{}\n", { mtimeMs: T - 3 * MIN });

  // Plain Codex with no Nomo plugin: not judged.
  rmSync(toml);
  expect(warned(await status(sb, [], at(T)))).toBe(false);
  installed();

  // Not paired: hooks are inert by design.
  rmSync(sb.path("config.json"));
  expect(warned(await status(sb, [], at(T)))).toBe(false);
  sb.write("config.json", sb.pairing);

  // No sessions directories at all: neither agent is warned about.
  rmSync(`${sb.codexHome}/sessions`, { recursive: true });
  out = await status(sb, [], at(T));
  expect(warned(out)).toBe(false);
  expect(out.filter((l) => l.includes("was active"))).toEqual([]);
});

spec("BS-TR-76", "Claude hooks NOT FIRING from another agent's view: only a stamp lagging the newest transcript by over 10 min; a never-written stamp is not judged", { entries: ["status-cmd"] }, async (sb) => {
  const T = Date.now();
  sb.write("~/.claude/projects/-x-proj/sess.jsonl", "{}\n", { mtimeMs: T - 2 * MIN });
  const warned = (out: string[]) => out.some((l) => l.startsWith(cont("! Claude Code was active")));

  sb.write("last-hook-claude", String(T - 20 * MIN));
  let out = await status(sb, [], at(T));
  const i = out.indexOf(cont("! Claude Code was active 2m ago but Nomo never heard about it (the last one was 20m ago) — nothing new will reach your phone."));
  expect(i).toBeGreaterThan(0);
  expect(out[i + 1]).toBe(cont("→ run /plugin in Claude Code, check the nomo plugin is enabled, then restart Claude Code"));

  // Within the 10-minute grace: healthy.
  sb.write("last-hook-claude", String(T - 9 * MIN));
  out = await status(sb, [], at(T));
  expect(warned(out)).toBe(false);
  expect(out).toContain(sub("Hooks", "firing · last 9m ago"));

  // Never stamped: indistinguishable from "not installed" unless Claude Code itself asked (BS-TR-62).
  rmSync(sb.path("last-hook-claude"));
  expect(warned(await status(sb, [], at(T)))).toBe(false);
  expect(warned(await status(sb, ["codex"], at(T)))).toBe(false);
});

spec("BS-TR-77", "no Plan row while the tier is unknown: just paired, an expired free-mode marker (with or without last-send), or unpaired", { entries: ["status-cmd"] }, async (sb) => {
  const T = Date.now();
  const plan = async () => (await status(sb, [], at(T))).filter((l) => l.startsWith("Plan"));

  expect(await plan()).toEqual([]);
  sb.write("free-mode", String(T - 16 * MIN));
  expect(await plan()).toEqual([]);
  sb.write("last-send", String(T - 5 * MIN));
  expect(await plan()).toEqual([]);
  rmSync(sb.path("free-mode"));
  rmSync(sb.path("config.json"));
  expect(await plan()).toEqual([]);
});

spec("BS-TR-78", "unpaired: no Delivery, Outbox, LAN or Approvals row, and the pair hint follows the recorded short command, in a terminal and in an agent", { entries: ["status-cmd"], paired: false }, async (sb) => {
  for (const [rec, terminal, inClaude] of [
    ["1", "→ run nomo pair, or your agent's pair command", "→ run /nomo-cc:pair, or nomo pair in a terminal"],
    ["0", "→ run bunx nomo-ai pair, or your agent's pair command", "→ run /nomo-cc:pair, or bunx nomo-ai pair in a terminal"],
  ] as const) {
    sb.write("short-command", `${rec}\n`);
    for (const [args, hint] of [[[], terminal], [["claude"], inClaude]] as const) {
      const out = await status(sb, [...args]);
      expect(out[3]).toBe(cont(hint));
      expect(out.filter((l) => /^(Delivery|Outbox|LAN|Approvals|Plan) /.test(l))).toEqual([]);
    }
  }
});

spec("BS-TR-79", "the Sessions row counts the asking agent's *.json records (no agent key = Claude) and ignores other files", { entries: ["status-cmd"] }, async (sb) => {
  sb.write("sessions/s1.json", "{}");
  sb.write("sessions/s2.json", "{}");
  sb.write("sessions/ignore.tmp", "");
  let out = await status(sb, ["claude"]);
  expect(out).toContain("Claude Code — you are here");
  expect(out).toContain(sub("Sessions", "2 tracked"));

  sb.write("sessions/c1.json", { agent: "codex" });
  out = await status(sb, ["claude"]);
  expect(out).toContain(sub("Sessions", "2 of 3 tracked here"));
});

spec("BS-TR-80", "status devin: the Devin block (Hooks firing, sessions, Install plugin / hooks / both) and the pair hint the install implies", { entries: ["devin-status", "status-cmd"] }, async (sb) => {
  const T = Date.now();
  const root = join(sb.root, "checkout", "plugin");
  sb.write(join(root, "scripts", "run.sh"), "#!/bin/sh\n", { mode: 0o755 });
  const hooks = { version: 1, hooks: { Stop: [{ hooks: [{ type: "command", command: `'${root}/scripts/run.sh' '${root}/dist/devin-status.mjs'` }] }] } };
  const lock = { resolved: [{ name: "nomo" }] };
  const install = async (config: object | null, lockJson: object | null) => {
    rmSync(sb.path("~/.config/devin/config.json"), { force: true });
    rmSync(sb.path("~/.local/share/devin/cli/plugins/lock.json"), { force: true });
    if (config) sb.write("~/.config/devin/config.json", config);
    if (lockJson) sb.write("~/.local/share/devin/cli/plugins/lock.json", lockJson);
    return status(sb, ["devin"], at(T));
  };

  sb.write("last-hook-devin", String(T - MIN));
  sb.write("sessions/brawny-shirt.json", { agent: "devin" });
  let out = await install(hooks, null);
  const i = out.indexOf("Devin — you are here");
  expect(i).toBeGreaterThan(0);
  expect(out.slice(i, i + 5)).toEqual([
    "Devin — you are here",
    sub("Hooks", "firing · last 1m ago"),
    sub("Sessions", "1 tracked"),
    sub("Install", "hooks (nomo-ai --devin)"),
    sub("Mode", "sessions show on your phone; answer its prompts and questions, or interrupt it"),
  ]);

  expect(await install(null, lock)).toContain(sub("Install", "plugin"));
  expect(await install(hooks, lock)).toContain(sub("Install", "both installed — plugin idle (Nomo uses the nomo-ai hooks)"));
  expect((await install(null, null)).filter((l) => l.startsWith("  Install"))).toEqual([]);

  // Unpaired: the fix names the plugin's own skill only when the plugin alone is installed.
  rmSync(sb.path("config.json"));
  expect((await install(null, lock))[3]).toBe(cont("→ run /nomo:pair, or nomo pair (or bunx nomo-ai pair) in a terminal"));
  expect((await install(hooks, null))[3]).toBe(cont("→ run /nomo-pair, or nomo pair (or bunx nomo-ai pair) in a terminal"));
  expect((await install(hooks, lock))[3]).toBe(cont("→ run /nomo-pair, or nomo pair (or bunx nomo-ai pair) in a terminal"));
});

spec("BS-TR-81", "with no argument every agent is rendered in full under its own heading, in the fixed order, and nothing says you are here", { entries: ["status-cmd"] }, async (sb) => {
  const out = await status(sb);
  expect(out[0]).toBe(`Nomo ${PLUGIN_VERSION}`);
  const headings = ["Claude Code", "Codex", "OpenCode", "Cursor", "Antigravity", "Devin"].map((h) => out.indexOf(h));
  expect(headings.every((n) => n > 0)).toBe(true);
  expect([...headings].sort((a, b) => a - b)).toEqual(headings);
  for (const n of headings) expect(out[n - 1]).toBe("");
  expect(out.join("\n")).not.toContain("you are here");
  expect(out).not.toContain("Also on this computer");
});

spec("BS-TR-82", "OpenCode presence comes from its installed stub: absent, a calm installed row (plugins/ or plugin/), and a dangling stub's problem", { entries: ["status-cmd"] }, async (sb) => {
  const PLURAL = "~/.config/opencode/plugins/nomo.js";
  const SINGULAR = "~/.config/opencode/plugin/nomo.js";
  const stub = (target: string) => `// nomo-opencode-install\nexport { default } from "${target}";\n`;
  const bundle = sb.write(join(sb.root, "oc", "dist", "opencode.js"), "export default {};");
  const CALM = sub("OpenCode", "installed · no activity yet");

  let out = await status(sb, ["claude"]);
  expect(out.join("\n")).not.toContain("OpenCode");

  sb.write(PLURAL, stub(bundle));
  out = await status(sb, ["claude"]);
  expect(out).toContain("Also on this computer");
  expect(out).toContain(CALM);
  expect(out.filter(isProblem)).toEqual([]);
  out = await status(sb, ["opencode"]);
  expect(out).toContain(sub("Plugin", "installed · no activity yet"));
  expect(out).toContain(cont("plugins load once at OpenCode start — restart it if sessions aren't reaching your phone"));
  expect(out.filter(isProblem)).toEqual([]);

  // The singular directory name an older installer wrote still counts.
  rmSync(sb.path(PLURAL));
  sb.write(SINGULAR, stub(bundle));
  expect(await status(sb, ["claude"])).toContain(CALM);

  // A stub whose checkout moved away.
  const gone = join(sb.root, "moved-away", "dist", "opencode.js");
  sb.write(SINGULAR, stub(gone));
  out = await status(sb, ["claude"]);
  const i = out.indexOf(cont(`! The OpenCode plugin points at ${gone}, which is gone — OpenCode loads nothing.`));
  expect(i).toBeGreaterThan(0);
  expect(out.slice(i + 1, i + 3)).toEqual([
    cont("→ re-run plugin/scripts/opencode-install.sh from your nomo checkout"),
    cont("→ full detail: run /nomo-status inside OpenCode, or nomo status (or bunx nomo-ai status)"),
  ]);
});

spec("BS-TR-94", "unpaired, the asking agent is the subject and its pair fix is the one THAT host accepts (OpenCode's /nomo-pair too); untraced agents are never mentioned", { entries: ["status-cmd"], paired: false }, async (sb) => {
  for (const [audience, name, pair] of [
    ["claude", "Claude Code", "/nomo-cc:pair"],
    ["codex", "Codex", "$nomo-pair"],
    ["opencode", "OpenCode", "/nomo-pair"],
  ] as const) {
    const out = await status(sb, [audience]);
    expect(out[0]).toBe(`Nomo ${PLUGIN_VERSION} · ${name}`);
    expect(out).toContain(`${name} — you are here`);
    expect(out).toContain(cont(`→ run ${pair}, or nomo pair (or bunx nomo-ai pair) in a terminal`));
    expect(out).not.toContain("Also on this computer");
    for (const other of ["Claude Code", "Codex", "OpenCode"].filter((n) => n !== name)) {
      expect(out.filter((l) => l.includes(other))).toEqual([]);
    }
  }
});

spec("BS-TR-95", "Approvals PAUSED points at the asking host's own switch ($nomo-approvals on for Codex), and from a terminal names whose it is", { entries: ["status-cmd"] }, async (sb) => {
  const approvals = (out: string[]) => out.find((l) => l.startsWith("Approvals"));
  expect(approvals(await status(sb, ["codex"]))).toBe("Approvals     on — permission prompts are held and sent to your phone");
  sb.write("no-hold", "");
  const codex = await status(sb, ["codex"]);
  const at = codex.findIndex((l) => l.startsWith("Approvals     PAUSED"));
  expect(at).toBeGreaterThan(0);
  expect(codex[at + 1]).toBe(cont("→ run $nomo-approvals on"));
  const terminal = await status(sb);
  const t = terminal.findIndex((l) => l.startsWith("Approvals     PAUSED"));
  expect(terminal[t + 1]).toBe(cont("→ run your agent's approvals command, e.g. /nomo-cc:approvals on"));
});
