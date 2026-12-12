// TR: `status` (status-cmd) (checklist TR-145…TR-152).
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { PLUGIN_VERSION, spec, terminalCommand, TEST_PAIRING, type Sandbox } from "../../harness";

// Ages on this screen are floored to whole seconds/minutes, so every case pins "now" for the status
// process (NOMO_TEST_NOW_MS) and dates its fixtures from the same T: "30s ago" stays 30s on a busy box.
const at = (T: number) => ({ NOMO_TEST_NOW_MS: String(T) });
const PENDING = { url: "http://127.0.0.1:9", pairingId: TEST_PAIRING.pairingId, pcSecret: TEST_PAIRING.pcSecret, qrSecretB64: "AQEBAQEBAQEBAQEBAQEBAQ", createdAt: 1 };
const pad = (label: string, value: string) => `${label.padEnd(14)}${value}`;
const cont = (text: string) => `${" ".repeat(14)}${text}`;
// Windows (2.5.8, usage only): no agent runs there, so no prompt is held.
const WINDOWS = process.platform === "win32";
const APPROVALS_WINDOWS = "not on Windows yet — agent sessions and their prompts come in a later version";
// The LAN rows call a Windows PC "this computer", and there a phone that never arrived most likely met the
// firewall (NOM-347), which the computer cannot read: it says so as a likelihood.
const MACHINE = WINDOWS ? "this computer" : "this Mac";
const NEVER_REACHED = WINDOWS
  ? ["phone has not reached this computer directly yet — it uses the cloud",
     "if Local network is on in the app and both are on the same Wi-Fi, Windows Firewall is probably blocking Nomo engine (nomo.exe): allow it on Private networks"]
  : ["phone has NEVER reached this Mac — LAN has not worked yet on this machine"];
// No hooks or turns on Windows: Nomo Desktop starts the helper at sign-in.
const HELPER_IDLE_WINDOWS = "helper not running — Nomo Desktop starts it at sign-in";

// Every case runs `status-cmd` through status() below, outside the case bodies the harness scans: the
// entries are declared.
async function status(sb: Sandbox, args: string[] = [], env: Record<string, string | undefined> = {}): Promise<string[]> {
  const r = await sb.run("status-cmd", { args, env });
  expect(r.exitCode).toBe(0);
  expect(r.stderr).toBe("");
  return r.stdout.split("\n");
}

spec("BS-TR-58", "the header names the asking agent and the Phone row says paired / waiting / NOT PAIRED with the right pair hint", { entries: ["status-cmd"], paired: false }, async (sb) => {
  const pair = terminalCommand("pair"); // Windows: "npx nomo-ai pair" (no short command there)
  const anyAgent = `${pair}, or your agent's pair command`;
  const claude = `/nomo-cc:pair, or ${pair} in a terminal`;
  const codex = `$nomo-pair, or ${pair} in a terminal`;
  const NOT_PAIRED = pad("Phone", "NOT PAIRED — nothing from this computer reaches the app");
  const WAITING = pad("Phone", "waiting for the QR scan — pairing was started but no phone has claimed it");

  expect((await status(sb)).slice(0, 4)).toEqual([`Nomo ${PLUGIN_VERSION}`, "", NOT_PAIRED, cont(`→ run ${anyAgent}`)]);
  expect((await status(sb, ["claude"])).slice(0, 4)).toEqual([`Nomo ${PLUGIN_VERSION} · Claude Code`, "", NOT_PAIRED, cont(`→ run ${claude}`)]);
  expect((await status(sb, ["codex"])).slice(0, 4)).toEqual([`Nomo ${PLUGIN_VERSION} · Codex`, "", NOT_PAIRED, cont(`→ run ${codex}`)]);

  sb.write("config.json", PENDING);
  expect((await status(sb)).slice(0, 4)).toEqual([`Nomo ${PLUGIN_VERSION}`, "", WAITING, cont(`→ run ${anyAgent} to finish or retry`)]);
  expect((await status(sb, ["claude"])).slice(2, 4)).toEqual([WAITING, cont(`→ run ${claude} to finish or retry`)]);

  sb.write("config.json", sb.pairing);
  const paired = await status(sb, ["claude"]);
  expect(paired.slice(0, 3)).toEqual([`Nomo ${PLUGIN_VERSION} · Claude Code`, "", pad("Phone", `paired · ${sb.relay.url} · pairing 01234567…`)]);
  expect(paired).not.toContainEqual(expect.stringContaining("→ run /nomo-cc:pair"));
  // The installer's short-command record picks the terminal form.
  sb.write("config.json", PENDING);
  sb.write("short-command", "0");
  expect((await status(sb)).at(3)).toBe(cont(`→ run ${terminalCommand("pair", "0")}, or your agent's pair command to finish or retry`));
});

spec("BS-TR-59", "Delivery, Approvals PAUSED with its fix, and a free pairing's Plan and Approvals rows", { entries: ["status-cmd", "cc-permission"] }, async (sb) => {
  const T = Date.now();
  const pid = sb.livePid();
  sb.write("watchdog.pid", `${pid} ${PLUGIN_VERSION}`);
  sb.write("last-send", String(T - 30_000));
  sb.write("no-hold", "");
  let out = await status(sb, ["claude"], at(T));
  expect(out).toContain(pad("Plan", "Nomo Pro"));
  expect(out).toContain(pad("Delivery", `last event sent 30s ago · ${WINDOWS ? "helper" : "watchdog"} running (pid ${pid})`));
  if (WINDOWS) {
    // No agent hooks on Windows yet (2.5.8 is usage only): nothing is held, whatever the switch or the plan says.
    for (const prep of [() => {}, () => rmSync(sb.path("no-hold")), () => sb.write("free-mode", String(T - 60_000))]) {
      prep();
      out = await status(sb, ["claude"], at(T));
      expect(out.filter((l) => l.startsWith("Approvals") || l.includes("approvals on"))).toEqual([pad("Approvals", APPROVALS_WINDOWS)]);
    }
    // No helper running: Nomo Desktop starts it at sign-in (no turns on Windows).
    sb.write("watchdog.pid", `${await sb.deadPid()} ${PLUGIN_VERSION}`);
    sb.write("last-send", "");
    expect(await status(sb, [], at(T))).toContain(pad("Delivery", `nothing sent yet · ${HELPER_IDLE_WINDOWS}`));
    return;
  }
  const paused = out.indexOf(pad("Approvals", "PAUSED — prompts stay in this terminal, your phone is never asked"));
  expect(paused).toBeGreaterThan(0);
  expect(out[paused + 1]).toBe(cont("→ run /nomo-cc:approvals on"));

  // No pidfile, nothing sent, approvals on.
  sb.write("watchdog.pid", `${await sb.deadPid()} ${PLUGIN_VERSION}`);
  sb.write("last-send", "");
  await sb.run("cc-permission", { args: ["on"] });
  out = await status(sb, [], at(T));
  expect(out).toContain(pad("Delivery", "nothing sent yet · watchdog idle (the next turn starts it)"));
  expect(out).toContain(pad("Approvals", "on — permission prompts are held and sent to your phone"));

  // A fresh free-mode marker: the Free plan rows, and approvals are off whatever no-hold says.
  sb.write("free-mode", String(T - 60_000));
  sb.write("no-hold", "");
  out = await status(sb, ["claude"], at(T));
  const plan = out.indexOf(pad("Plan", "Nomo Free — your streak, coding time and live status sync."));
  expect(plan).toBeGreaterThan(0);
  expect(out[plan + 1]).toBe(cont("Live sessions, the Dynamic Island and approvals come with Nomo Pro."));
  expect(out).toContain(pad("Approvals", "off — free pairing, prompts stay in this terminal"));
  expect(out).not.toContainEqual(expect.stringContaining("PAUSED"));
});

spec("BS-TR-60", "the Outbox row counts waiting frames and the oldest age, or names the kill switch", { entries: ["status-cmd"] }, async (sb) => {
  const T = Date.now();
  for (const [age, n] of [[12_000, 0], [5_000, 1], [1_000, 2]] as const) sb.write(`outbox/${T - age}-4242-${n}.json`, "{}");
  sb.write("outbox/notes.txt", "not a frame");
  expect(await status(sb, [], at(T))).toContain(pad("Outbox", "on, 3 waiting, oldest 12 s"));

  expect(await status(sb, [], { NOMO_OUTBOX: "0" })).toContain(pad("Outbox", "off (NOMO_OUTBOX=0) — hooks upload directly"));
  sb.write("no-outbox", "");
  expect(await status(sb)).toContain(pad("Outbox", "off (no-outbox file) — hooks upload directly"));
});

spec("BS-TR-61", "the LAN rows are read back from the trace, and no LAN history prints no row", { entries: ["status-cmd"] }, async (sb) => {
  const T = Date.now();
  const line = (ago: number, fields: object) => JSON.stringify({ ts: T - ago, pid: 1, event: "lan", ...fields });
  const lanRows = (out: string[]) => {
    const i = out.findIndex((l) => l.startsWith("LAN "));
    if (i < 0) return [];
    const end = out.findIndex((l, j) => j > i && !l.startsWith(" ".repeat(14)));
    return out.slice(i, end);
  };

  expect(lanRows(await status(sb, [], at(T)))).toEqual([]);

  sb.write("session-trace.log", [
    line(300_000, { result: "bound", port: 51234, lid: "abcdef12-3456-7890" }),
    line(120_000, { result: "hint", hosts: 2 }),
    line(30_000, { result: "ok", op: "ping" }),
    line(10_000, { result: "reject", why: "decrypt" }),
    JSON.stringify({ ts: T, pid: 1, event: "post-failed" }),
  ].join("\n") + "\n");
  expect(lanRows(await status(sb, [], at(T)))).toEqual([
    pad("LAN", "listening on port 51234 (id abcdef12) since 5m ago"),
    cont(`phone last reached ${MACHINE} 30s ago (ping)`),
    cont("address last advertised 2m ago (2 interfaces)"),
    cont("last request REFUSED 10s ago: decrypt"),
  ]);

  // A refusal older than the last served request is not shown; a bind failure with no bind and no hint.
  sb.write("session-trace.log", [
    line(7_200_000, { result: "bind-failed", why: "EADDRINUSE" }),
    line(60_000, { result: "reject", why: "stale" }),
    line(5_000, { result: "ok", op: "frames" }),
  ].join("\n") + "\n");
  expect(lanRows(await status(sb, [], at(T)))).toEqual([
    pad("LAN", "NOT listening — bind failed 2h ago (EADDRINUSE)"),
    cont(`phone last reached ${MACHINE} 5s ago (frames)`),
    cont("address NEVER advertised — it rides on watchdog POSTs, so this needs an active session"),
  ]);

  // Advertised but never reached: a hold's loopback answer-poll is this computer, not the phone.
  sb.write("session-trace.log", [line(60_000, { result: "hint", hosts: 1 }), line(1_000, { result: "ok", op: "answer-poll" })].join("\n") + "\n");
  expect(lanRows(await status(sb, [], at(T)))).toEqual([
    pad("LAN", "not listening"),
    ...NEVER_REACHED.map(cont),
    cont("address last advertised 1m ago (1 interface)"),
  ]);
});

spec("BS-TR-62", "Claude hooks NOT FIRING after recent transcript activity, and Codex plugin trust read from config.toml", { entries: ["status-cmd"] }, async (sb) => {
  const T = Date.now();
  sb.write("~/.claude/projects/proj/t.jsonl", "{}\n", { mtimeMs: T - 60_000 });
  let out = await status(sb, ["claude"], at(T));
  const hooks = out.indexOf("  Hooks       NOT FIRING");
  expect(hooks).toBeGreaterThan(0);
  expect(out.slice(hooks - 1, hooks + 4)).toEqual([
    "Claude Code — you are here",
    "  Hooks       NOT FIRING",
    "  Sessions    none yet",
    cont("! Claude Code was active 1m ago but Nomo never heard about it (none has ever run) — nothing new will reach your phone."),
    cont("→ run /plugin in Claude Code, check the nomo plugin is enabled, then restart Claude Code"),
  ]);

  // A stamp newer than the activity reads healthy.
  sb.write("last-hook-claude", String(T - 30_000));
  out = await status(sb, ["claude"], at(T));
  expect(out).toContain("  Hooks       firing · last 30s ago");

  sb.write(`${sb.codexHome}/config.toml`, [
    '[plugins."nomo@nomo"]', "enabled = true", "",
    ...Array.from({ length: 7 }, (_, i) => `[hooks.state."nomo@nomo:hook${i}"]\ntrusted_hash = "x"`),
  ].join("\n") + "\n");
  out = await status(sb, ["codex"], at(T));
  expect(out).toContain("Codex — you are here");
  // NOM-290: never a count of entries; these keys are a shape Codex does not write, so the verdict is
  // unknown (the real verdicts: BS-NEW-2910…2913).
  expect(out).toContain("  Plugin      installed, hook trust unknown");
});

spec("BS-TR-63", "status antigravity --plain prints only the plain emoji lines", { entries: ["status-cmd"], paired: false }, async (sb) => {
  const T = Date.now();
  const plain = async () => (await status(sb, ["antigravity", "--plain"], at(T))).filter(Boolean);
  const NOT_SET_UP = "⚠️ Antigravity isn't set up to send sessions to Nomo yet. Run the Nomo installer (bunx nomo-ai --antigravity), then restart Antigravity.";

  expect(await plain()).toEqual(["❌ This computer isn't connected to your phone yet. Type /nomo-pair to connect it.", NOT_SET_UP]);

  sb.write("config.json", PENDING);
  expect(await plain()).toEqual(["⏳ Pairing was started, but your phone hasn't scanned the code yet. Type /nomo-pair to try again.", NOT_SET_UP]);

  sb.write("config.json", sb.pairing);
  sb.write("~/.gemini/config/hooks.json", { hooks: { command: "/x/antigravity-hook.sh" } });
  expect(await plain()).toEqual(["✅ Connected to your phone as “Test Mac” · Phone approvals: on · Last activity: none yet"]);

  sb.write("last-hook-antigravity", String(T - 120_000));
  sb.write("no-hold", "");
  expect(await plain()).toEqual([
    "✅ Connected to your phone as “Test Mac” · Phone approvals: paused · Last activity: 2 min ago",
    "⏸️ Phone approvals are paused. Type /nomo-approvals on to turn them back on.",
  ]);
});
