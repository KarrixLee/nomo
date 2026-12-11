// NEW (NOM-341 slice 8): `nomo update` on the Mac, through the real binary. A developer's build reads its update
// file only from NOMO_UPDATE_MANIFEST_URL and trusts only the test key (engine/tests/fixtures/update-test-key.pem),
// so a local server stands in for nomo.gg. The app is found as a real install finds it: `~/Applications/Nomo
// Desktop.app` (the sandbox's HOME). The swap itself, codesign against the team and the release redirect are
// the engine's own tests (desktop::mac_app, desktop::self_update::tests::mac); here: discovery, the Mac product,
// and the "can't replace it here" path, which never downloads and never asks for a password.
import { expect } from "bun:test";
import { chmodSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, REPO, rustBinary, spec } from "../../harness";

const MANIFEST_PATH = "/update/v1/macos-universal.signed";

/** The test key as WebCrypto's: its ECDSA P-256 signature is the 64-byte `r || s` the engine reads. */
async function testKey(): Promise<CryptoKey> {
  const pem = readFileSync(join(REPO, "engine", "tests", "fixtures", "update-test-key.pem"), "utf8");
  const der = Buffer.from(pem.replace(/-----[^-]+-----/g, "").replace(/\s+/g, ""), "base64");
  return crypto.subtle.importKey("pkcs8", der, { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);
}

/** A v1 envelope for `product` at `version`, signed with the test key. */
async function envelope(product: string, version: string): Promise<string> {
  const hex = "ab".repeat(32);
  const issued = new Date().toISOString().replace(/\.\d+Z$/, "Z");
  const json = `{"schema":1,"product":"${product}","version":"${version}","build":"1a2b3c","issued":"${issued}","expires":"2099-06-18T03:00:00Z","files_host":"github","engine":{"sha256":"${hex}","size":10},"desktop":{"sha256":"${hex}","size":10}}`;
  const sig = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, await testKey(), new TextEncoder().encode(`nomo-update-v1\n${json}`));
  return `nomo-update-v1 ${Buffer.from(sig).toString("base64")}\n${json}`;
}

/** A stand-in nomo.gg serving `body` at the Mac path; every path asked is recorded. */
function host(body: string): { url: string; asked: string[]; stop(): void } {
  const asked: string[] = [];
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(req) {
      const path = new URL(req.url).pathname;
      asked.push(path);
      return path === MANIFEST_PATH ? new Response(body) : new Response("", { status: 404 });
    },
  });
  return { url: `http://127.0.0.1:${server.port}${MANIFEST_PATH}`, asked, stop: () => server.stop(true) };
}

/** `~/Applications/Nomo Desktop.app` with an Info.plist naming `version`. */
function installApp(home: string, version: string): string {
  const apps = join(home, "Applications");
  const contents = join(apps, "Nomo Desktop.app", "Contents");
  mkdirSync(join(contents, "MacOS"), { recursive: true });
  writeFileSync(join(contents, "Info.plist"), `<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0">\n<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>gg.nomo.desktop</string>\n\t<key>CFBundleShortVersionString</key>\n\t<string>${version}</string>\n</dict>\n</plist>\n`);
  return apps;
}

spec("BS-NEW-3811", "Mac: `nomo update --check` finds the app in ~/Applications and offers a newer version from the Mac's own signed file; a Windows file at that path is refused (exit 1) [darwin only]", {
  platforms: ["darwin"],
}, async (sb) => {
  installApp(sb.home, PLUGIN_VERSION);
  const good = host(await envelope("nomo-desktop-macos", "99.0.0"));
  try {
    const r = await sb.exec([rustBinary(), "update", "--check"], { env: { NOMO_TEST_SYSTEM_APPS: join(sb.root, "Applications"), NOMO_UPDATE_MANIFEST_URL: good.url } });
    expect([r.exitCode, r.stdout.trim()]).toEqual([0, `Nomo 99.0.0 is available (you have ${PLUGIN_VERSION}). Run \`nomo update\` to install it.`]);
    expect(good.asked).toEqual([MANIFEST_PATH]);
  } finally {
    good.stop();
  }
  const windows = host(await envelope("nomo-desktop-windows-x86_64", "99.0.0"));
  try {
    const r = await sb.exec([rustBinary(), "update", "--check"], { env: { NOMO_TEST_SYSTEM_APPS: join(sb.root, "Applications"), NOMO_UPDATE_MANIFEST_URL: windows.url } });
    expect(r.exitCode).toBe(1);
    expect(r.stdout).toContain("update file: bad product");
  } finally {
    windows.stop();
  }
});

spec("BS-NEW-3812", "Mac: an app in a folder this account can't write is never downloaded or touched: `nomo update` names https://nomo.gg/download/mac, exits 0 and records the version for the menu's \"Update available\" [darwin only]", {
  platforms: ["darwin"],
}, async (sb) => {
  const apps = installApp(sb.home, PLUGIN_VERSION);
  const server = host(await envelope("nomo-desktop-macos", "99.0.0"));
  chmodSync(apps, 0o555);
  try {
    const r = await sb.exec([rustBinary(), "update"], { env: { NOMO_TEST_SYSTEM_APPS: join(sb.root, "Applications"), NOMO_UPDATE_MANIFEST_URL: server.url } });
    expect(r.exitCode).toBe(0);
    expect(r.stdout).toContain("Nomo 99.0.0 is available");
    expect(r.stdout).toContain("Download it from https://nomo.gg/download/mac.");
    expect(server.asked).toEqual([MANIFEST_PATH]);
  } finally {
    chmodSync(apps, 0o755);
    server.stop();
  }
  const state = sb.file("update-state.json").json();
  expect([state.by_hand, state.last_result]).toEqual(["99.0.0", "by-hand"]);
  expect(sb.ls("update")).toEqual([]);
});

spec("BS-NEW-3813", "Mac: with no Nomo Desktop.app installed (not in ~/Applications, not in the stand-in /Applications), `nomo update` says there is nothing to update and asks no server [darwin only]", {
  platforms: ["darwin"],
}, async (sb) => {
  rmSync(join(sb.home, "Applications"), { recursive: true, force: true });
  const server = host(await envelope("nomo-desktop-macos", "99.0.0"));
  try {
    const r = await sb.exec([rustBinary(), "update", "--check"], { env: { NOMO_TEST_SYSTEM_APPS: join(sb.root, "Applications"), NOMO_UPDATE_MANIFEST_URL: server.url } });
    expect([r.exitCode, r.stdout]).toEqual([0, expect.stringContaining("Nomo Desktop is not installed on this computer")]);
    expect(server.asked).toEqual([]);
  } finally {
    server.stop();
  }
});
