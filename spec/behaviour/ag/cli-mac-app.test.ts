// AG: `nomo setup` on macOS installs Nomo.app (engine/src/setup/macos_app.rs, NOM-341 slice 7). Through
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
import { chmodSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";
import { INSTALLER, installer } from "./cli-kit";

const MAC = { ...INSTALLER, platforms: ["darwin" as const] };
const APP = "Nomo.app";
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

/** An app bundle at `<dir>/Nomo.app` (two tiny Mach-O programs, /usr/bin/true's copies), ad-hoc signed as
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
/** The release zip as tools/sign-macos.sh makes it (`ditto -c -k --keepParent`), of a stand-in app. `escape`: a
 *  link inside the bundle pointing out of it, added after signing. `extra`: a file beside the app in the zip. */
function standInZip(sb: Sandbox, opts: { id?: string; escape?: boolean; extra?: boolean } = {}): Buffer {
  const work = join(sb.root, `zip-${zips++}`);
  const app = standInApp(join(work, "in"), opts);
  if (opts.escape) {
    mkdirSync(join(app, "Contents", "Resources"));
    symlinkSync("../../../../../outside", join(app, "Contents", "Resources", "escape"));
  }
  if (opts.extra) {
    writeFileSync(join(work, "in", "extra.txt"), "x");
    must("ditto", ["-c", "-k", join(work, "in"), join(work, "z.zip")]);
  } else {
    must("ditto", ["-c", "-k", "--keepParent", app, join(work, "z.zip")]);
  }
  return readFileSync(join(work, "z.zip"));
}

const ASSET = `/r/v${PLUGIN_VERSION}/nomo-desktop-macos.zip`;
/** github.com's release download: the asset answers `first` (default: 302 to its storage path, which serves the
 *  zip). Every path asked is recorded. */
function releases(zip: () => Buffer, first: () => Response = () => new Response(null, { status: 302, headers: { location: "/storage/nomo-desktop-macos.zip" } })) {
  const asked: string[] = [];
  const server = Bun.serve({
    port: 0,
    fetch(req) {
      const path = new URL(req.url).pathname;
      asked.push(path);
      if (path === ASSET) return first();
      if (path === "/storage/nomo-desktop-macos.zip") return new Response(zip());
      return new Response("no", { status: 404 });
    },
  });
  return { base: `http://127.0.0.1:${server.port}/r`, asked, stop: () => server.stop(true) };
}

/** What the npx bootstrap and the test seams pass. */
const through = (base: string, hash: string) => ({ NOMO_AI_APP_SHA256: hash, NOMO_TEST_APP_RELEASES: base, NOMO_TEST_APP_ADHOC: "1" });

const version = (app: string) => /<key>CFBundleShortVersionString<\/key>\s*<string>([^<]*)</.exec(readFileSync(join(app, "Contents", "Info.plist"), "utf8"))?.[1];

spec("BS-AG-822", "installer on macOS: through npx the agents, then Nomo.app from the release of the engine's own version (a redirect to storage, as GitHub), checked, into ~/Applications, not started in a test run; run again with this release's app there, nothing is downloaded", MAC, async (sb) => {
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
    expect(r.stderr).toContain(`Nomo app\n  $ download ${gh.base}/v${PLUGIN_VERSION}/nomo-desktop-macos.zip\n`);
    expect(r.stderr).toContain(`  $ installed ${join(apps, APP)}\n  not starting the Nomo app (NOMO_SKIP_WATCHDOG=1)\n  ok\n`);
    expect(existsSync(join(sb.root, "Applications"))).toBe(false);
    // The marker is written before the legs, so the app's first launch does not set the agents up again.
    expect(readFileSync(join(sb.ccDir, "desktop-setup"), "utf8")).toBe(PLUGIN_VERSION);

    // This release's app is there (its nomo is this very engine, as the release builds it, and the bundle is
    // signed): kept, no download. Signing changes a program, so the engine run here is the signed copy.
    const engine = join(sb.root, "engine", "nomo-darwin");
    mkdirSync(join(sb.root, "engine"));
    copyFileSync(rustBinary(), engine);
    must("codesign", ["--force", "--sign", "-", "--identifier", "gg.nomo.engine", engine]);
    copyFileSync(engine, join(apps, APP, "Contents", "MacOS", "nomo"));
    must("codesign", ["--force", "--sign", "-", join(apps, APP)]);
    const again = await sb.exec([engine, "setup", "--json", "--claude"], { env: { NO_COLOR: "1", PATH: `${sb.binDir}:/usr/bin:/bin`, ...through(gh.base, sha(zip)) } });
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
    expect(wrong.stderr).toContain("nomo-ai: Nomo app — FAILED\n");
    untouched();

    zip = standInZip(sb, { id: "gg.nomo.other" });
    const other = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect([other.exitCode, rows(other.stdout).at(-1)]).toEqual([1, { agent: "nomo", ok: false, action: "failed", error: expect.stringContaining("its signature is not Nomo's (Developer ID, team H79Y35YW74)") }]);
    untouched();

    const asked = gh.asked.length;
    const none = await cli.run(["--json", "--claude"], { env: through(gh.base, "") });
    expect([none.exitCode, rows(none.stdout).at(-1)]).toEqual([0, { agent: "nomo", ok: true, action: "skipped", reason: "this nomo-ai package carries no checksum for the Nomo app" }]);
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

spec("BS-AG-825", "installer on macOS: the download goes nowhere but the release host and the zip must hold just Nomo's signed app: a redirect to another host, too many redirects, a body over the cap, a zip with more than the app, and an app with a link out of its bundle are each refused, naming why, with nothing installed", MAC, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  let zip = standInZip(sb);
  let first: () => Response = () => new Response(null, { status: 302, headers: { location: "http://127.0.0.1:9/elsewhere.zip" } });
  const gh = releases(() => zip, () => first());
  const failed = async (why: string, env: Record<string, string> = {}) => {
    const r = await cli.run(["--json", "--claude"], { env: { ...through(gh.base, sha(zip)), ...env } });
    expect([r.exitCode, rows(r.stdout).at(-1)]).toEqual([1, { agent: "nomo", ok: false, action: "failed", error: expect.stringContaining(why) }]);
    expect(existsSync(join(sb.home, "Applications")) ? readdirSync(join(sb.home, "Applications")) : []).toEqual([]);
  };
  try {
    await failed("redirect to 127.0.0.1:9 refused");
    first = () => new Response(null, { status: 302, headers: { location: ASSET } });
    await failed("too many redirects");
    first = () => new Response(null, { status: 302, headers: { location: "/storage/nomo-desktop-macos.zip" } });
    await failed("over 100 bytes", { NOMO_TEST_APP_MAX_ZIP: "100" });
    zip = standInZip(sb, { extra: true });
    await failed("not just Nomo.app");
    zip = standInZip(sb, { escape: true });
    await failed("its signature is not Nomo's");
  } finally {
    gh.stop();
  }
});

spec("BS-AG-826", "installer on macOS: what is already at the location is trusted only as far as it proves: a newer signed copy is kept; one only an administrator may replace is kept, and not started unsigned; a link is left as it is by install and uninstall (which still forgets the login item); another app named Nomo Desktop is never replaced, started or removed; nothing is downloaded for any of them", MAC, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const zip = standInZip(sb);
  const gh = releases(() => zip);
  const apps = join(sb.home, "Applications");
  const app = join(apps, APP);
  const system = join(sb.root, "Applications");
  const kept = async (reason: string, line: string) => {
    const r = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect([r.exitCode, rows(r.stdout).at(-1)]).toEqual([0, { agent: "nomo", ok: true, action: "skipped", reason }]);
    expect(r.stderr).toContain(line);
    return r.stderr;
  };
  try {
    standInApp(apps, { version: "99.0.0" });
    expect(await kept("a newer Nomo app is installed", `  a newer Nomo app (99.0.0) is installed at ${app}; left as it is\n  not starting the Nomo app (NOMO_SKIP_WATCHDOG=1)\n`)).toBeTruthy();
    must("rm", ["-rf", app]);

    // Unsigned, it claims nothing; only an administrator may replace it, and it is not started.
    standInApp(system, { version: "99.0.0", sign: false });
    chmodSync(join(system, APP), 0o555);
    chmodSync(system, 0o555);
    try {
      await kept("only an administrator can replace the installed Nomo app", `  ${join(system, APP)}: not Nomo's signature; left alone and not started\n`);
    } finally {
      chmodSync(system, 0o755);
      chmodSync(join(system, APP), 0o755);
    }
    must("rm", ["-rf", system]);

    const real = standInApp(join(sb.root, "real"));
    mkdirSync(apps, { recursive: true });
    symlinkSync(real, app);
    const linked = await kept("the Nomo app's location is a link", `  ${app} is a link to ${real}; left as it is\n`);
    expect(linked).not.toContain("not starting");
    writeFileSync(join(sb.ccDir, "login-item"), "on");
    const unlinked = await cli.run(["uninstall", "--json"]);
    expect([unlinked.exitCode, rows(unlinked.stdout)]).toEqual([0, [{ agent: "nomo", ok: true, action: "skipped", reason: "no copy of the Nomo app to remove" }]]);
    expect(unlinked.stderr).toContain(`  ${app} is a link to ${real}; left as it is\n  ok\n`);
    expect([existsSync(app), existsSync(real), existsSync(join(sb.ccDir, "login-item"))]).toEqual([true, true, false]);
    must("rm", [app]);

    standInApp(apps, { id: "com.example.unrelated", version: "99.0.0" });
    const other = await kept("a different app is named Nomo", `  a different app is named Nomo at ${app}; left alone\n`);
    expect(other).not.toContain("not starting");
    const notRemoved = await cli.run(["uninstall", "--json"]);
    expect([notRemoved.exitCode, rows(notRemoved.stdout)]).toEqual([0, [{ agent: "nomo", ok: true, action: "skipped", reason: "no copy of the Nomo app to remove" }]]);
    expect(notRemoved.stderr).toContain(`  a different app is named Nomo at ${app}; left alone\n`);
    expect(version(app)).toBe("99.0.0");
    expect(gh.asked).toEqual([]);
  } finally {
    gh.stop();
  }
});

spec("BS-AG-832", "installer on macOS: another app at /Applications/Nomo.app (the Nomo iPhone app on an Apple silicon Mac) does not stop setup: the Nomo app goes in ~/Applications, one line says why, and uninstall removes that copy and leaves the other app", MAC, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const zip = standInZip(sb);
  const gh = releases(() => zip);
  const apps = join(sb.home, "Applications");
  const system = join(sb.root, "Applications");
  try {
    const other = standInApp(system, { id: "gg.nomo.ios", version: "2.5.6" });
    const r = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect([r.exitCode, rows(r.stdout).at(-1)]).toEqual([0, { agent: "nomo", ok: true, action: "installed" }]);
    expect(r.stderr).toContain(`Nomo app\n  ${other} is a different app, so the Nomo app goes in ${join(apps, APP)}\n  $ download `);
    expect(r.stderr).toContain(`  $ installed ${join(apps, APP)}\n`);
    expect([version(join(apps, APP)), version(other)]).toEqual([PLUGIN_VERSION, "2.5.6"]);
    const removed = await cli.run(["uninstall", "--json"]);
    expect([removed.exitCode, rows(removed.stdout)]).toEqual([0, [{ agent: "nomo", ok: true, action: "removed" }]]);
    expect(removed.stderr).toContain(`  a different app is named Nomo at ${other}; left alone\n`);
    expect(removed.stderr).toContain(`  $ removed ${join(apps, APP)}\n`);
    expect([existsSync(join(apps, APP)), version(other)]).toEqual([false, "2.5.6"]);
  } finally {
    gh.stop();
  }
});

spec("BS-AG-827", "installer on macOS: a swap a killed run left half done (no app, its only copy parked as `Nomo.app.<pid>.swap`) is put back before anything else looks or downloads; a download that then fails (another SHA-256, the host gone) leaves the restored app as it was; a dry run changes nothing. In /Applications, a swap BACK cut off half way (the failed new app parked, the old one in the dead work folder as `old.app`) brings back the old app, not the parked one; `uninstall` puts a parked copy back first, then removes every copy", MAC, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const apps = join(sb.home, "Applications");
  const parked = `${APP}.99999.swap`; // pid 99999 is above macOS's highest: a dead run's
  standInApp(apps, { version: "0.0.1" });
  renameSync(join(apps, APP), join(apps, parked));
  const zip = standInZip(sb);
  const gh = releases(() => zip);
  let up = true;
  try {
    const dry = await cli.run(["--json", "--claude", "--dry-run"], { env: through(gh.base, sha(zip)) });
    expect(dry.exitCode).toBe(0);
    expect(readdirSync(apps)).toEqual([parked]);

    const wrong = await cli.run(["--json", "--claude"], { env: through(gh.base, "0".repeat(64)) });
    expect([wrong.exitCode, rows(wrong.stdout).at(-1)]).toEqual([1, { agent: "nomo", ok: false, action: "failed", error: expect.stringContaining("does not match the release's SHA-256") }]);
    expect(readdirSync(apps)).toEqual([APP]);
    expect(version(join(apps, APP))).toBe("0.0.1");

    gh.stop();
    up = false;
    const offline = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) });
    expect([offline.exitCode, rows(offline.stdout).at(-1)]).toEqual([1, { agent: "nomo", ok: false, action: "failed", error: expect.stringContaining("could not download") }]);
    expect(readdirSync(apps)).toEqual([APP]);
    expect(version(join(apps, APP))).toBe("0.0.1");
    must("codesign", ["--verify", "--deep", "--strict", join(apps, APP)]);

    // The stand-in /Applications: `nomo update`'s swap back (two renames: a volume that cannot exchange) killed
    // after its first rename. The failed 0.0.3 is parked; the working 0.0.2 is in the dead run's work folder.
    const system = join(sb.root, "Applications");
    const work = join(system, `.${APP}.99998.tmp`);
    renameSync(standInApp(work, { version: "0.0.2" }), join(work, "old.app"));
    renameSync(standInApp(join(sb.root, "failed"), { version: "0.0.3" }), join(system, `${APP}.99998.swap`));
    const back = await cli.run(["--json", "--claude"], { env: through(gh.base, sha(zip)) }); // the host is gone
    expect(rows(back.stdout).at(-1)).toEqual({ agent: "nomo", ok: false, action: "failed", error: expect.stringContaining("could not download") });
    expect([readdirSync(system), version(join(system, APP))]).toEqual([[APP], "0.0.2"]);

    // `uninstall` recovers first: the parked ~/Applications copy goes back, then both copies are removed.
    renameSync(join(apps, APP), join(apps, parked));
    const removed = await cli.run(["uninstall", "--json"]);
    expect([removed.exitCode, rows(removed.stdout)]).toEqual([0, [{ agent: "nomo", ok: true, action: "removed" }]]);
    expect(removed.stderr).toContain(`  $ removed ${join(apps, APP)}\n`);
    expect([readdirSync(apps), readdirSync(system)]).toEqual([[], []]);
  } finally {
    if (up) gh.stop();
  }
});
