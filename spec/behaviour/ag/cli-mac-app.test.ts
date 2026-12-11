// AG: `nomo setup` on macOS installs Nomo Desktop.app (engine/src/setup/macos_app.rs, NOM-341 slice 7). Through
// `npx nomo-ai` the bootstrap passes the zip's SHA-256 from the package's plugin/bin/nomo-desktop-macos.sha256
// (NOMO_AI_APP_SHA256); setup sets the agents up, then downloads nomo-desktop-macos.zip from the GitHub release of
// its own version, checks the hash before unpacking, unpacks it with ditto, checks the signature, and renames it
// into ~/Applications (or over the copy in /Applications). macOS only.
//
// Stand-ins: a local server for github.com's release download (NOMO_TEST_APP_RELEASES), which redirects to a
// storage path as GitHub does; an ad-hoc signed app built here with codesign (NOMO_TEST_APP_ADHOC: no Developer ID
// in a test, so the requirement keeps only the identifier and spctl is not asked; a release build reads neither);
// the sandbox's own folder for /Applications (NOMO_TEST_SYSTEM_APPS). The sandbox sets NOMO_SKIP_WATCHDOG=1, so
// Nomo Desktop is never started (no `open`, no process escapes the case).
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";
import { INSTALLER, installer } from "./cli-kit";

const MAC = { ...INSTALLER, platforms: ["darwin" as const] };
const APP = "Nomo Desktop.app";
const sha = (b: Buffer) => createHash("sha256").update(b).digest("hex");
const rows = (out: string) => out.split("\n").filter(Boolean).map((l) => JSON.parse(l));

const plist = (id: string, version: string) => `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>nomo-desktop</string>
<key>CFBundleIdentifier</key><string>${id}</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key>
<string>${version}</string>
</dict></plist>
`;

function must(cmd: string, args: string[]): void {
  const r = spawnSync(cmd, args, { encoding: "utf8" });
  if (r.status !== 0) throw new Error(`${cmd} ${args.join(" ")}: ${r.stderr}`);
}

/** An app bundle at `<dir>/Nomo Desktop.app` (two tiny Mach-O programs, /usr/bin/true's copies), ad-hoc signed as
 *  `id` when `sign`. */
function standInApp(dir: string, opts: { id?: string; version?: string; sign?: boolean } = {}): string {
  const app = join(dir, APP);
  mkdirSync(join(app, "Contents", "MacOS"), { recursive: true });
  writeFileSync(join(app, "Contents", "Info.plist"), plist(opts.id ?? "gg.nomo.desktop", opts.version ?? PLUGIN_VERSION));
  for (const exe of ["nomo-desktop", "nomo"]) copyFileSync("/usr/bin/true", join(app, "Contents", "MacOS", exe));
  if (opts.sign !== false) {
    must("codesign", ["--force", "--sign", "-", "--identifier", "gg.nomo.engine", join(app, "Contents", "MacOS", "nomo")]);
    must("codesign", ["--force", "--sign", "-", app]);
  }
  return app;
}

let zips = 0;
/** The release zip as tools/sign-macos.sh makes it (`ditto -c -k --keepParent`), of a stand-in app. */
function standInZip(sb: Sandbox, opts: { id?: string } = {}): Buffer {
  const work = join(sb.root, `zip-${zips++}`);
  const app = standInApp(work, opts);
  must("ditto", ["-c", "-k", "--keepParent", app, join(work, "z.zip")]);
  return readFileSync(join(work, "z.zip"));
}

/** github.com's release download: `/r/v<version>/nomo-desktop-macos.zip` answers 302 to its storage path, which
 *  serves the zip. Every path asked is recorded. */
function releases(zip: () => Buffer) {
  const asked: string[] = [];
  const server = Bun.serve({
    port: 0,
    fetch(req) {
      const path = new URL(req.url).pathname;
      asked.push(path);
      if (path === `/r/v${PLUGIN_VERSION}/nomo-desktop-macos.zip`) return new Response(null, { status: 302, headers: { location: "/storage/nomo-desktop-macos.zip" } });
      if (path === "/storage/nomo-desktop-macos.zip") return new Response(zip());
      return new Response("no", { status: 404 });
    },
  });
  return { base: `http://127.0.0.1:${server.port}/r`, asked, stop: () => server.stop(true) };
}

/** What the npx bootstrap and the test seams pass. */
const through = (base: string, hash: string) => ({ NOMO_AI_APP_SHA256: hash, NOMO_TEST_APP_RELEASES: base, NOMO_TEST_APP_ADHOC: "1" });

const version = (app: string) => /<key>CFBundleShortVersionString<\/key>\s*<string>([^<]*)</.exec(readFileSync(join(app, "Contents", "Info.plist"), "utf8"))?.[1];

spec("BS-AG-822", "installer on macOS: through npx the agents, then Nomo Desktop.app from the release of the engine's own version (a redirect to storage, as GitHub), checked, into ~/Applications, not started in a test run; run again with this release's app there, nothing is downloaded", MAC, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const zip = standInZip(sb);
  const gh = releases(() => zip);
  try {
    const r = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect([r.exitCode, rows(r.stdout)]).toEqual([0, [{ agent: "claude", ok: true, action: "installed" }, { agent: "nomo", ok: true, action: "installed" }]]);
    expect(gh.asked).toEqual([`/r/v${PLUGIN_VERSION}/nomo-desktop-macos.zip`, "/storage/nomo-desktop-macos.zip"]);
    const apps = join(sb.home, "Applications");
    // Only the app: the temp folder (download, unpacked copy) is gone.
    expect(readdirSync(apps)).toEqual([APP]);
    expect(version(join(apps, APP))).toBe(PLUGIN_VERSION);
    must("codesign", ["--verify", "--deep", "--strict", join(apps, APP)]);
    expect(r.stderr).toContain(`Nomo Desktop\n  $ download ${gh.base}/v${PLUGIN_VERSION}/nomo-desktop-macos.zip\n`);
    expect(r.stderr).toContain(`  $ installed ${join(apps, APP)}\n  not starting Nomo Desktop (NOMO_SKIP_WATCHDOG=1)\n  ok\n`);
    expect(existsSync(join(sb.root, "Applications"))).toBe(false);
    // The marker is written before the legs, so the app's first launch does not set the agents up again.
    expect(readFileSync(join(sb.ccDir, "desktop-setup"), "utf8")).toBe(PLUGIN_VERSION);

    // This release's app is there (its nomo is this very engine, as the release builds it): kept, no download.
    copyFileSync(rustBinary(), join(apps, APP, "Contents", "MacOS", "nomo"));
    const again = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect([again.exitCode, rows(again.stdout).at(-1)]).toEqual([0, { agent: "nomo", ok: true, action: "already-installed" }]);
    expect(again.stderr).toContain(`  already installed: ${join(apps, APP)}\n`);
    expect(gh.asked.length).toBe(2);
  } finally {
    gh.stop();
  }
});

spec("BS-AG-823", "installer on macOS: a zip that is not the release's (SHA-256) is deleted unopened, an app signed as something else is refused, both before the installed copy in /Applications is touched; a package with no sums downloads nothing; a good one replaces the /Applications copy in place; the agents are set up every time", MAC, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const system = join(sb.root, "Applications");
  standInApp(system, { version: "0.0.1", sign: false });
  const installed = join(system, APP);
  let zip = standInZip(sb);
  const gh = releases(() => zip);
  const untouched = () => {
    expect(version(installed)).toBe("0.0.1");
    expect(readdirSync(system)).toEqual([APP]);
    expect(existsSync(join(sb.home, "Applications"))).toBe(false);
  };
  try {
    const wrong = await cli.run(["--json", "--claude"], { env: through(gh.base, "0".repeat(64)) });
    expect(wrong.exitCode).toBe(1);
    const [claude, nomo] = rows(wrong.stdout);
    expect(claude).toEqual({ agent: "claude", ok: true, action: "installed" });
    expect(nomo).toEqual({ agent: "nomo", ok: false, action: "failed", error: expect.stringContaining(`the downloaded nomo-desktop-macos.zip does not match the release's SHA-256 (expected ${"0".repeat(64)}, got ${sha(zip)}), so it was deleted unopened`) });
    expect(wrong.stderr).toContain("nomo-ai: Nomo Desktop — FAILED\n");
    untouched();

    zip = standInZip(sb, { id: "gg.nomo.other" });
    const other = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect([other.exitCode, rows(other.stdout).at(-1)]).toEqual([1, { agent: "nomo", ok: false, action: "failed", error: expect.stringContaining("its signature is not Nomo's (Developer ID, team H79Y35YW74)") }]);
    untouched();

    const asked = gh.asked.length;
    const none = await cli.run(["--json", "--claude"], { env: through(gh.base, "") });
    expect([none.exitCode, rows(none.stdout).at(-1)]).toEqual([0, { agent: "nomo", ok: true, action: "skipped", reason: "this nomo-ai package carries no checksum for Nomo Desktop" }]);
    expect(gh.asked.length).toBe(asked);
    untouched();

    zip = standInZip(sb);
    const good = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect([good.exitCode, rows(good.stdout).at(-1)]).toEqual([0, { agent: "nomo", ok: true, action: "updated" }]);
    expect(version(installed)).toBe(PLUGIN_VERSION);
    expect(readdirSync(system)).toEqual([APP]);
    expect(existsSync(join(sb.home, "Applications"))).toBe(false);
  } finally {
    gh.stop();
  }
});

spec("BS-AG-824", "installer on macOS: --dry-run downloads and writes nothing; --agents-only (Nomo Desktop's own runs) and a run not through npx never touch the app; a bare `uninstall` removes the app, and with none installed still asks which agent", MAC, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const zip = standInZip(sb);
  const gh = releases(() => zip);
  const apps = join(sb.home, "Applications");
  try {
    const dry = await cli.run(["--json", "--claude", "--dry-run"], { env: through(gh.base, sha(zip)) });
    expect([dry.exitCode, rows(dry.stdout).at(-1)]).toEqual([0, { agent: "nomo", ok: true, action: "would-install" }]);
    expect(dry.stderr).toContain(`  would download ${gh.base}/v${PLUGIN_VERSION}/nomo-desktop-macos.zip\n`);
    for (const r of [
      await cli.run(["--json", "--claude", "--agents-only"], { env: through(gh.base, sha(zip)) }),
      await cli.run(["--json", "--claude"]),
    ]) {
      expect([r.exitCode, rows(r.stdout)]).toEqual([0, [{ agent: "claude", ok: true, action: "installed" }]]);
    }
    expect([gh.asked, existsSync(apps)]).toEqual([[], false]);

    const installed = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect(installed.exitCode).toBe(0);
    expect(readdirSync(apps)).toEqual([APP]);
    writeFileSync(join(sb.ccDir, "login-item"), "on");
    const removed = await cli.run(["uninstall", "--json"]);
    expect([removed.exitCode, rows(removed.stdout)]).toEqual([0, [{ agent: "nomo", ok: true, action: "removed" }]]);
    expect(removed.stderr).toContain(`  $ removed ${join(apps, APP)}\n  ok\n`);
    expect(readdirSync(apps)).toEqual([]);
    // Nomo's record that it added the login item goes too, so a reinstall adds it again.
    expect(existsSync(join(sb.ccDir, "login-item"))).toBe(false);

    const bare = await cli.run(["uninstall"]);
    expect([bare.exitCode, bare.stderr]).toEqual([2, expect.stringContaining("nomo-ai: --uninstall needs to know which agent")]);
  } finally {
    gh.stop();
  }
});
