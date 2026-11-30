// AG: Build, packaging and versions. build.ts shrinks in M11 (versions baked into the binary); these pin the
// TypeScript line's build, the version every request reports, and the Codex dev install helper.
import { expect } from "bun:test";
import { cpSync, lstatSync, readdirSync, readFileSync, readlinkSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, REPO, spec } from "../../harness";

const DIST_FILES = [
  "antigravity-approve.mjs", "antigravity-status.mjs", "cc-permission.mjs", "cc-status.mjs", "cc-watchdog.mjs",
  "codex-notify.mjs", "codex-permission.mjs", "codex-status.mjs", "cursor-status.mjs", "devin-approve.mjs",
  "devin-status.mjs", "opencode-bridge.mjs", "opencode-update.mjs", "opencode.js", "pair.mjs", "reset.mjs", "status-cmd.mjs", "unpair.mjs",
];
const prompt = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" };

spec("BS-AG-38", "build.ts refuses on any manifest version drift before touching dist, and otherwise stamps all 18 artifacts", { timeoutMs: 90_000 }, async (sb) => {
  const repo = join(sb.root, "repo");
  for (const p of ["build.ts", "package.json", "src", "plugin", ".claude-plugin", ".agents", ".devin-plugin"]) cpSync(join(REPO, p), join(repo, p), { recursive: true });
  const devin = join(repo, ".devin-plugin", "plugin.json");
  const good = readFileSync(devin, "utf8");
  const dist = join(repo, "plugin", "dist");
  const before = readdirSync(dist).map((f) => [f, statSync(join(dist, f)).mtimeMs]);

  writeFileSync(devin, good.replace(`"version": "${PLUGIN_VERSION}"`, `"version": "9.9.9"`));
  const refused = await sb.exec([join(sb.binDir, "bun"), "build.ts"], { cwd: repo, timeoutMs: 60_000 });
  expect(refused.exitCode).not.toBe(0);
  expect(refused.stderr).toContain(`.devin-plugin/plugin.json: 9.9.9`);
  expect(readdirSync(dist).map((f) => [f, statSync(join(dist, f)).mtimeMs])).toEqual(before);

  writeFileSync(devin, good);
  const built = await sb.exec([join(sb.binDir, "bun"), "build.ts"], { cwd: repo, timeoutMs: 60_000 });
  expect(built.exitCode).toBe(0);
  expect(readdirSync(dist).sort()).toEqual(DIST_FILES);
  for (const f of DIST_FILES) expect([f, readFileSync(join(dist, f), "utf8").includes(JSON.stringify(PLUGIN_VERSION))]).toEqual([f, true]);
});

spec("BS-AG-39", "the built bundle reports the manifest version as x-cc-version; an unbundled source run reports 0.0.0-dev", { allowViolations: true, env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const built = await sb.run("cc-status", { stdin: prompt });
  expect(built.exitCode).toBe(0);
  const [bundled] = sb.relay.find("POST /v1/cc/event");
  expect(bundled!.headers["x-cc-version"]).toBe(PLUGIN_VERSION);
  expect(bundled!.violation).toBeUndefined();

  const source = await sb.exec([join(sb.binDir, "bun"), join(REPO, "src", "entries", "cc-status.ts")], { stdin: { ...prompt, session_id: "s2" } });
  expect(source.exitCode).toBe(0);
  const unbundled = sb.relay.find("POST /v1/cc/event").at(-1)!;
  expect(unbundled.headers["x-cc-version"]).toBe("0.0.0-dev");
  // The real worker refuses a version that is not plain numbers: an unbundled run is dev-only.
  expect(sb.relay.violations.every((v) => v.includes("x-cc-version"))).toBe(true);
});

spec("BS-AG-40", "codex-install.sh re-creates every vanished version dir as a link to the new snapshot (open sessions keep working)", async (sb) => {
  const cache = sb.path("~/.codex/plugins/cache/nomo/nomo");
  sb.write(join(cache, "2.5.0", "keep"), "real");
  sb.write(join(cache, "2.5.3", "old"), "real");
  symlinkSync("2.5.1", join(cache, "2.5.2")); // a backfill link from an earlier run, now dangling
  sb.fakeBin("codex", `mkdir -p '${cache}/2.5.4' && rm -rf '${cache}/2.5.3'`);
  const r = await sb.exec([join(REPO, "plugin", "scripts", "codex-install.sh")]);

  expect(r.exitCode).toBe(0);
  expect(sb.fakeCalls("codex")).toEqual([["plugin", "add", "nomo@nomo"]]);
  expect(r.stdout).toContain("codex-install: installed 2.5.4\n");
  for (const v of ["2.5.2", "2.5.3"]) expect([v, lstatSync(join(cache, v)).isSymbolicLink(), readlinkSync(join(cache, v))]).toEqual([v, true, "2.5.4"]);
  expect(lstatSync(join(cache, "2.5.0")).isDirectory()).toBe(true);
  expect(sb.file(join(cache, "2.5.0", "keep")).text).toBe("real");
  expect(lstatSync(join(cache, "2.5.4")).isDirectory()).toBe(true);
});
