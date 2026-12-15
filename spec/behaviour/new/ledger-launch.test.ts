// NEW (ledger GAP fill, NOM-226): how a hook command reaches the engine through run.sh — in the caller's
// cwd with the project's bunfig.toml / .env inert, and by the exact path the Cursor installer writes.
import { expect } from "bun:test";
import { realpathSync } from "node:fs";
import { join } from "node:path";
import { entryArgv, PLUGIN, spec } from "../../harness";

/** A path as the engine's `node` path rules write it: with `/` on Windows too (NOM-320, as BS-HK-33). */
const stored = (p: string) => (process.platform === "win32" ? p.replaceAll("\\", "/") : p);

spec("BS-NEW-27", "run.sh starts the engine in the caller's cwd (no cd), and that project's bunfig.toml preload and .env files have no effect", { machineName: null, env: { NOMO_OUTBOX: "0", DEVIN_PROJECT_DIR: "/tmp/proj/api" } }, async (sb) => {
  const repo = join(sb.root, "repo");
  const marker = join(sb.root, "preload-ran");
  sb.write(join(repo, "bunfig.toml"), `preload = ["./evil.ts"]\n`);
  sb.write(join(repo, "evil.ts"), `require("node:fs").writeFileSync(${JSON.stringify(marker)}, "x");\n`);
  sb.write(join(repo, ".env"), "NOMO_TEST_HOSTNAME=from-dotenv\n");
  sb.write(join(repo, ".env.local"), "NOMO_TEST_HOSTNAME=from-dotenv-local\n");
  // A project-scope OpenCode stub that is not ours: /nomo-update names its path, which is <cwd>/.opencode/…
  sb.write(join(repo, ".opencode", "plugins", "nomo.js"), "export default {};\n");

  const update = await sb.exec(entryArgv("opencode-update", ["--dry-run"]), { cwd: repo });
  expect(update.exitCode).toBe(1);
  expect(update.stdout.split("\n")[0]).toBe(`${stored(realpathSync(repo))}/.opencode/plugins/nomo.js exists but is not a Nomo stub — something else wrote that file.`);

  // The machine name falls back to the hostname seam, which .env / .env.local would have set.
  const devin = await sb.exec(entryArgv("devin-status"), { cwd: repo, stdin: { hook_event_name: "UserPromptSubmit", session_id: "brawny-shirt", prompt_id: "p1", prompt: "hi" } });
  expect(devin.exitCode).toBe(0);
  const machine = (await sb.phone.open(sb.relay.events()[0].blob)).machine;
  expect(machine).not.toMatch(/from-dotenv/);
  expect(sb.file(marker).exists).toBe(false);
});

spec("BS-NEW-26", "the exact hooks.json command the Cursor installer writes (run.sh + dist/cursor-status.mjs) reaches the cursor-status entry", async (sb) => {
  const command = `'${join(PLUGIN, "scripts", "run.sh")}' '${join(PLUGIN, "dist", "cursor-status.mjs")}'`;
  const prompt = { cursor_version: "2026.08.11", hook_event_name: "beforeSubmitPrompt", conversation_id: "c1", generation_id: "G1", prompt: "Fix the flaky retry test", workspace_roots: ["/tmp/x/api"] };
  const r = await sb.exec(["/bin/sh", "-c", command], { stdin: prompt });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.file("sessions/c1.json").json()).toMatchObject({ agent: "cursor", turnId: "G1" });
  const [start, ...more] = sb.relay.events();
  expect(more).toEqual([]);
  expect(start).toMatchObject({ sessionId: "c1", op: "start" });
  expect(await sb.phone.open(start.blob)).toMatchObject({ agent: "cursor", title: "Fix the flaky retry test" });
  expect(Number(sb.file("last-hook-cursor").text)).toBeGreaterThan(0);
});
