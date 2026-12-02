// NEW (NOM-290): Codex pauses Nomo's hooks after every update until the user re-trusts them in `/hooks`
// (it re-hashes the whole plugin folder before each hook). Nomo now decides that exactly as Codex does
// (`agents/codex/trust.rs`), says it in `status`, and sends the verdict to the phone as the presence ping's
// `x-cc-codex-hooks` header. Anything uncertain is `unknown`, which the phone never shows.
//
// The plugin folder below is the "gold" tree whose hashes came from Codex itself (codex-cli 0.173.0,
// `codex app-server` `hooks/list` in a scratch CODEX_HOME; the same vectors are the Rust unit tests'), here
// installed as `nomo@nomo`. Its bytes must stay exactly as written.
import { expect } from "bun:test";
import { mkdirSync, rmSync, renameSync } from "node:fs";
import { join } from "node:path";
import { spec, type Sandbox } from "../../harness";

const MANIFEST = '{"name": "gold", "version": "1.0.0", "hooks": "./hooks/hooks.json"}';
const HOOKS = '{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true", "timeout": 5}]}], "PreToolUse": [{"matcher": "*", "hooks": [{"type": "command", "command": "echo hi", "statusMessage": "s"}]}]}}';
const DECL: Record<string, string> = {
  pre_tool_use: "sha256:e674eaa1694fc46b54f8dd267b63a2a0a0d3be2be3187758b5887714a31539d2",
  stop: "sha256:99551a51b888f6dc725f1199663b7b1e1ef9bb9b9cab0612d84e5e9218aca6f5",
};
/** Codex's content hash of the minimal tree, and of the nested one. */
const MINIMAL = "sha256:0899b0ed422d83a1c2890f8de8fb3afd26e34a42c0b7423eed689f0cc65ad723";
const NESTED = "sha256:f86617c68699fefdadd8cb477d4857616174e3fb6b78f5d14867ac3181d979c7";

const sub = (label: string, value: string) => `  ${label.padEnd(12)}${value}`;
const cont = (text: string) => `${" ".repeat(14)}${text}`;
const isProblem = (l: string) => l.startsWith(cont("!"));
const PAUSED = "Codex: Nomo's hooks are paused until you re-trust them in Codex — Codex asks again after every Nomo update, and until then Codex sessions don't reach your phone.";
const UNTRUSTED = "Codex has not trust-reviewed Nomo's hooks, so Codex sessions stay invisible.";
const FIX = "in Codex run /hooks and trust the Nomo entries";
const CC_DOUBLE = "Also runs the Claude Code plugin's hooks on every Codex event — double the work, no benefit.";

const root = (sb: Sandbox) => join(sb.codexHome, "plugins/cache/nomo/nomo/2.5.5");

/** The gold plugin as Codex's active `nomo@nomo` copy (replaced whole), or built at `opts.at`. */
function plugin(sb: Sandbox, kind: "minimal" | "nested", opts: { hooks?: string; at?: string } = {}): void {
  const r = opts.at ?? root(sb);
  rmSync(r, { recursive: true, force: true });
  sb.write(join(r, ".codex-plugin/plugin.json"), MANIFEST);
  sb.write(join(r, "hooks/hooks.json"), opts.hooks ?? HOOKS);
  if (kind === "nested") {
    sb.write(join(r, "a/b/c.txt"), "deep\n");
    sb.write(join(r, "a/z.bin"), new Uint8Array(Array.from({ length: 768 }, (_, i) => i % 256)));
    mkdirSync(join(r, "empty-dir"));
    sb.write(join(r, "B upper"), "");
    sb.write(join(r, "odd name ✓ é.txt"), "unicode name");
    sb.write(join(r, "x\ny"), "newline in name");
  }
}

/** `config.toml` as Codex writes it: the plugin enabled, one trust entry per hook (`content` null: none). */
function config(o: { content: string | null; decl?: Record<string, string>; keyFor?: (event: string) => string; extra?: string }): string {
  const parts = ['[plugins."nomo@nomo"]', "enabled = true", ""];
  if (o.content !== null) {
    for (const event of ["pre_tool_use", "stop"]) {
      const key = o.keyFor ? o.keyFor(event) : `nomo@nomo:hooks/hooks.json:${event}:0:0`;
      parts.push(`[hooks.state."${key}"]`, `trusted_hash = "${(o.decl ?? DECL)[event]}"`, `trusted_content_hash = "${o.content}"`, "");
    }
  }
  if (o.extra) parts.push(o.extra);
  return parts.join("\n");
}

async function codexStatus(sb: Sandbox, toml: string | null) {
  const path = `${sb.codexHome}/config.toml`;
  rmSync(path, { force: true });
  if (toml !== null) sb.write(path, toml);
  const r = await sb.run("status-cmd", { args: ["codex"] });
  expect(r.exitCode).toBe(0);
  expect(r.stderr).toBe("");
  const out = r.stdout.split("\n");
  return { out, plugin: out.find((l) => l.startsWith("  Plugin")), problems: out.filter(isProblem) };
}
/** The `!` line `what` and, right under it, its `→` fix. */
function problemWithFix(out: string[], what: string, fix: string): void {
  const i = out.indexOf(cont(`! ${what}`));
  expect(i).toBeGreaterThan(0);
  expect(out[i + 1]).toBe(cont(`→ ${fix}`));
}

spec("BS-NEW-2910", "status codex: hooks Codex really trusts (both hashes match) read `installed, hooks trusted`, no problem", { entries: ["status-cmd"] }, async (sb) => {
  plugin(sb, "minimal");
  const r = await codexStatus(sb, config({ content: MINIMAL }));
  expect(r.plugin).toBe(sub("Plugin", "installed, hooks trusted"));
  expect(r.problems).toEqual([]);
  expect(r.out.join("\n")).not.toContain("re-trust");
});

spec("BS-NEW-2911", "status codex: a changed plugin folder or a changed hook declaration reads PAUSED with the re-trust problem and its /hooks fix", { entries: ["status-cmd"] }, async (sb) => {
  // An update: the folder Codex trusted (MINIMAL) is not the folder installed now.
  plugin(sb, "nested");
  let r = await codexStatus(sb, config({ content: MINIMAL }));
  expect(r.plugin).toBe(sub("Plugin", "installed, hooks PAUSED until you re-trust them"));
  problemWithFix(r.out, PAUSED, FIX);
  expect(r.problems).toEqual([cont(`! ${PAUSED}`)]);

  // The plugin's own hook declaration changes (a timeout): a re-trust too.
  plugin(sb, "minimal", { hooks: HOOKS.replace('"timeout": 5', '"timeout": 6') });
  r = await codexStatus(sb, config({ content: MINIMAL }));
  expect(r.plugin).toBe(sub("Plugin", "installed, hooks PAUSED until you re-trust them"));
  problemWithFix(r.out, PAUSED, FIX);

  // After the user's Trust (Codex stores the new folder's hash): trusted again.
  plugin(sb, "nested");
  r = await codexStatus(sb, config({ content: NESTED }));
  expect(r.plugin).toBe(sub("Plugin", "installed, hooks trusted"));
  expect(r.problems).toEqual([]);
});

spec("BS-NEW-2912", "status codex: never trusted reads NOT trusted; no Codex, a garbage config, an unknown key shape or a declaration-only mismatch is `unknown` and never a problem", { entries: ["status-cmd"] }, async (sb) => {
  // Codex not installed at all.
  let r = await codexStatus(sb, null);
  expect(r.plugin).toBe(sub("Plugin", "not installed"));
  expect(r.problems).toEqual([]);

  plugin(sb, "minimal");
  r = await codexStatus(sb, config({ content: null }));
  expect(r.plugin).toBe(sub("Plugin", "installed, hooks NOT trusted"));
  problemWithFix(r.out, UNTRUSTED, FIX);

  const unknown = [
    // An unclosed table header: Codex itself could not read this file.
    '[plugins."nomo@nomo"]\nenabled = true\n[hooks.state."nomo@nomo:hooks/hooks.json:stop:0:0"\ntrusted_hash = "x"\n',
    // A key shape this port does not know (the pre-0.167 `#n` form).
    config({ content: MINIMAL, keyFor: (e) => `nomo@nomo:hooks/hooks.json#${e}` }),
    // The folder matches but a stored declaration hash does not: Codex's recipe or our port? Unknown.
    config({ content: MINIMAL, decl: { ...DECL, stop: `sha256:${"b".repeat(64)}` } }),
    // A hash scheme this port does not know.
    config({ content: `blake3:${"0".repeat(64)}` }),
  ];
  for (const toml of unknown) {
    r = await codexStatus(sb, toml);
    expect(r.plugin).toBe(sub("Plugin", "installed, hook trust unknown"));
    expect(r.problems).toEqual([]);
  }
});

spec("BS-NEW-2913", "status codex: the Claude plugin's stale `nomo-cc@nomo` trust entries, switched off in Codex, are neither read nor a double-fire warning", { entries: ["status-cmd"] }, async (sb) => {
  plugin(sb, "minimal");
  const stale = ["pre_tool_use", "permission_request", "post_tool_use", "session_start", "user_prompt_submit", "stop"]
    .map((e) => `[hooks.state."nomo-cc@nomo:hooks/hooks.json:${e}:0:0"]\ntrusted_hash = "sha256:${"0".repeat(64)}"\n`).join("\n");
  let r = await codexStatus(sb, config({ content: MINIMAL, extra: `[plugins."nomo-cc@nomo"]\nenabled = false\n\n${stale}` }));
  expect(r.plugin).toBe(sub("Plugin", "installed, hooks trusted"));
  expect(r.problems).toEqual([]);
  // Control: the same entries with the Claude plugin switched on in Codex do double-fire.
  r = await codexStatus(sb, config({ content: MINIMAL, extra: `[plugins."nomo-cc@nomo"]\nenabled = true\n\n${stale}` }));
  expect(r.plugin).toBe(sub("Plugin", "installed, hooks trusted"));
  problemWithFix(r.out, CC_DOUBLE, "in Codex run /hooks and untrust the `nomo-cc@nomo` entries");
});

const ROUTE = "POST /v1/cc/presence";
const presenceOnly = { NOMO_NO_SERVICES: "lan,bridge,activity" };

spec("BS-NEW-2914", "every presence ping carries Codex's verdict as `x-cc-codex-hooks` (trusted / needs-retrust / untrusted / unknown); the body is unchanged", async (sb) => {
  const header = async (toml: string | null) => {
    rmSync(`${sb.codexHome}/config.toml`, { force: true });
    if (toml !== null) sb.write(`${sb.codexHome}/config.toml`, toml);
    const before = sb.relay.find(ROUTE).length;
    expect((await sb.helper.sweepOnce({ env: presenceOnly })).exitCode).toBe(0);
    const pings = sb.relay.find(ROUTE).slice(before);
    expect(pings).toHaveLength(1);
    expect(pings[0]!.json).toEqual({ coding: [], waiting: false });
    return pings[0]!.headers["x-cc-codex-hooks"];
  };
  expect(await header(null)).toBe("unknown");
  plugin(sb, "nested");
  expect(await header(config({ content: MINIMAL }))).toBe("needs-retrust");
  expect(await header(config({ content: NESTED }))).toBe("trusted");
  expect(await header(config({ content: null }))).toBe("untrusted");
});

spec("BS-NEW-2915", "a running helper sends the flip within the 27 s gap, both ways: paused after an update, trusted again after the user's Trust", { timeoutMs: 40_000 }, async (sb) => {
  // NOMO_TIME_SCALE=0.05: check every 250 ms, at least 1350 ms between two pings, heartbeat 3000 ms.
  const k = 0.05;
  const every = 60_000 * k;
  plugin(sb, "minimal");
  sb.write(`${sb.codexHome}/config.toml`, config({ content: MINIMAL }));
  await sb.helper.start({ env: { ...presenceOnly, NOMO_TIME_SCALE: String(k) } });
  const first = await sb.relay.waitFor(ROUTE, { count: 1 });
  expect(first.headers["x-cc-codex-hooks"]).toBe("trusted");

  // An update replaces the version folder (Codex's atomic swap): the next ping says paused, before the heartbeat.
  const staged = join(sb.root, "staged-2.5.5");
  plugin(sb, "nested", { at: staged });
  rmSync(root(sb), { recursive: true, force: true });
  renameSync(staged, root(sb));
  const paused = await sb.relay.waitFor(ROUTE, { count: 2 });
  expect(paused.headers["x-cc-codex-hooks"]).toBe("needs-retrust");
  expect(paused.at - first.at).toBeLessThan(every);

  // The user picks Trust: Codex rewrites config.toml with the new folder's hash. Cleared, before the heartbeat.
  const tmp = `${sb.codexHome}/config.toml.tmp`;
  sb.write(tmp, config({ content: NESTED }));
  renameSync(tmp, `${sb.codexHome}/config.toml`);
  const cleared = await sb.relay.waitFor(ROUTE, { count: 3 });
  expect(cleared.headers["x-cc-codex-hooks"]).toBe("trusted");
  expect(cleared.at - paused.at).toBeLessThan(every);
  await sb.helper.stop();
});
