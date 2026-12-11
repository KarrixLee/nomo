// Tests for bin/nomo-ai.mjs, the npm bootstrap of `nomo setup` (NOM-340): it gets the engine file for this
// computer, checks its SHA-256 against the SHA256SUMS shipped in the package, and runs `<engine> setup <args>`.
//
// THE PROPERTY UNDER TEST: nothing is ever run that does not match the hash the package carries. Driven as a
// subprocess against a throwaway package folder (a copy of the bootstrap + package.json + a SHA256SUMS naming a
// fake engine) and a local server standing in for raw.githubusercontent.com (NOMO_AI_DOWNLOAD_BASE).

import { createHash } from "node:crypto";
import { chmod, cp, mkdir, mkdtemp, readdir, readFile, rm, symlink, utimes, writeFile } from "node:fs/promises";
import { existsSync, realpathSync } from "node:fs";
import { tmpdir, userInfo } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, describe, expect, test } from "bun:test";
import { createProcessHygiene, isolatedTestEnv } from "../src/test/process-hygiene";

const { spawnTestProcess } = createProcessHygiene();
const BOOTSTRAP = join(import.meta.dir, "../bin/nomo-ai.mjs");
const NODE = Bun.which("node") ?? "node";

const ENGINE = process.platform === "darwin" ? "nomo-darwin"
  : process.platform === "linux" ? (process.arch === "arm64" ? "nomo-linux-aarch64" : "nomo-linux-x86_64")
  : "nomo-windows-x86_64.exe";

/** A fake engine: lists `setup` in --entries; otherwise records its arguments and the two env vars, then exits
 *  with $FAKE_EXIT (default 0). */
const FAKE = `#!/bin/sh\nif [ "$1" = --entries ]; then printf 'cc-status\\nsetup\\n'; exit 0; fi\necho "ran: $* | invoked=$NOMO_AI_INVOKED runtime=$NOMO_AI_RUNTIME app=\${NOMO_AI_APP_SHA256-unset}"\nexit "\${FAKE_EXIT:-0}"\n`;
const sha = (s: string | Buffer) => createHash("sha256").update(s).digest("hex");

type Box = { tmp: string; pkg: string; cache: string; base: string; hits: () => number; serve: (body: string | (() => ReadableStream<Uint8Array>)) => void; stop: () => void };
let boxes: Box[] = [];

async function box(): Promise<Box> {
  const tmp = await mkdtemp(join(tmpdir(), "nomo-ai-boot-"));
  const pkg = join(tmp, "pkg");
  await mkdir(join(pkg, "bin"), { recursive: true });
  await mkdir(join(pkg, "plugin", "bin"), { recursive: true });
  await cp(BOOTSTRAP, join(pkg, "bin", "nomo-ai.mjs"));
  await writeFile(join(pkg, "package.json"), JSON.stringify({ name: "nomo-ai", version: "9.9.9", type: "module" }));
  await writeFile(join(pkg, "plugin", "bin", "SHA256SUMS"), `${"0".repeat(64)}  nomo-other\n${sha(FAKE)}  ${ENGINE}\n`);
  let body: string | (() => ReadableStream<Uint8Array>) = FAKE;
  let hits = 0;
  const server = Bun.serve({
    port: 0,
    fetch(req) {
      hits++;
      return new URL(req.url).pathname === `/${ENGINE}` ? new Response(typeof body === "string" ? body : body()) : new Response("no", { status: 404 });
    },
  });
  const b: Box = {
    tmp, pkg, cache: join(tmp, "cache"), base: `http://127.0.0.1:${server.port}`,
    hits: () => hits,
    serve: (s) => { body = s; },
    stop: () => server.stop(true),
  };
  boxes.push(b);
  return b;
}

afterEach(async () => {
  for (const b of boxes) { b.stop(); await rm(b.tmp, { recursive: true, force: true }); }
  boxes = [];
});

async function run(b: Box, args: string[], opts: { script?: string; env?: Record<string, string> } = {}) {
  const proc = spawnTestProcess({
    cmd: [NODE, opts.script ?? join(b.pkg, "bin", "nomo-ai.mjs"), ...args],
    cwd: b.tmp,
    env: isolatedTestEnv(join(b.tmp, "home"), {
      XDG_CACHE_HOME: b.cache,
      NOMO_AI_DOWNLOAD_BASE: b.base,
      // Not inherited: any of them sends the download through curl.
      HTTPS_PROXY: undefined, https_proxy: undefined, ALL_PROXY: undefined, all_proxy: undefined,
      ...opts.env,
    }),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  return { code: await proc.exited, out, err };
}

const cached = (b: Box) => join(b.cache, "nomo-ai", sha(FAKE), ENGINE);

/** A `getent` first on PATH that answers `group <gid>` with `line` (e.g. `karrix:x:1000:`). */
async function fakeGetent(b: Box, line: string) {
  const dir = join(b.tmp, "getentbin");
  await mkdir(dir, { recursive: true });
  await writeFile(join(dir, "getent"), `#!/bin/sh\n[ "$1" = group ] && [ "$2" = "${process.getgid?.()}" ] && { echo '${line}'; exit 0; }\nexit 2\n`);
  await chmod(join(dir, "getent"), 0o755);
  return { PATH: `${dir}:${process.env.PATH}` };
}

/** A `curl` first on PATH that copies $FAKE_CURL_SRC to its --output and logs its arguments to <tmp>/curl.log. */
async function fakeCurl(b: Box, served: string) {
  const dir = join(b.tmp, "fakebin");
  await mkdir(dir, { recursive: true });
  await writeFile(join(b.tmp, "served"), served);
  await writeFile(join(dir, "curl"), `#!/bin/sh\necho "$*" >>'${join(b.tmp, "curl.log")}'\npwd >'${join(b.tmp, "curl.cwd")}'\nwhile [ $# -gt 0 ]; do [ "$1" = --output ] && out=$2; shift; done\ncp '${join(b.tmp, "served")}' "$out"\n`);
  await chmod(join(dir, "curl"), 0o755);
  return { PATH: `${dir}:${process.env.PATH}`, log: () => readFile(join(b.tmp, "curl.log"), "utf8"), cwd: () => readFile(join(b.tmp, "curl.cwd"), "utf8") };
}

describe.skipIf(process.platform === "win32")("nomo-ai bootstrap", () => {
  test("downloads the engine, checks it, runs `setup <args>` and passes its exit status through", async () => {
    const b = await box();
    const r = await run(b, ["--cursor", "--dry-run"], { env: { FAKE_EXIT: "3" } });
    expect(r.out).toContain("ran: setup --cursor --dry-run | invoked=nomo-ai runtime=node ");
    expect(r.err).toContain(`downloading the Nomo program 9.9.9 (${ENGINE})`);
    expect(r.code).toBe(3);
    expect(await readFile(cached(b), "utf8")).toBe(FAKE);
    expect(b.hits()).toBe(1);
  });

  test("a second run uses the verified cache and downloads nothing", async () => {
    const b = await box();
    expect((await run(b, ["-v"])).code).toBe(0);
    const r = await run(b, ["status"]);
    expect(r.out).toContain("ran: setup status");
    expect(r.err).not.toContain("downloading");
    expect(b.hits()).toBe(1);
  });

  test("a download that does not match SHA256SUMS is refused and never run", async () => {
    const b = await box();
    b.serve(FAKE.replace("ran:", "EVIL:"));
    const r = await run(b, ["--claude"]);
    expect(r.code).toBe(1);
    expect(r.err).toContain(`the downloaded ${ENGINE} does not match its SHA-256`);
    expect(r.err).toContain("Nothing was run.");
    expect(r.out).not.toContain("EVIL");
    expect(await Bun.file(cached(b)).exists()).toBe(false);
  });

  test("a cached copy that changed is not run: it is fetched again and checked", async () => {
    const b = await box();
    await run(b, ["-v"]);
    await writeFile(cached(b), FAKE.replace("ran:", "EVIL:"));
    await chmod(cached(b), 0o755);
    const r = await run(b, ["-v"]);
    expect(r.out).toContain("ran: setup -v");
    expect(r.out).not.toContain("EVIL");
    expect(b.hits()).toBe(2);
  });

  test("called as `nomo`, the engine is told so", async () => {
    const b = await box();
    const link = join(b.pkg, "bin", "nomo");
    await Bun.$`ln -s ${join(b.pkg, "bin", "nomo-ai.mjs")} ${link}`.quiet();
    const r = await run(b, ["pair"], { script: link });
    expect(r.out).toContain("ran: setup pair | invoked=nomo ");
  });

  test("`npx nomo-ai usage off` reaches the engine as `setup usage off`: no command list in the bootstrap", async () => {
    const b = await box();
    const r = await run(b, ["usage", "off"]);
    expect([r.code, r.out]).toEqual([0, expect.stringContaining("ran: setup usage off |")]);
  });

  test("`nomo setup <args>` is `nomo <args>`: the engine is not handed `setup` twice", async () => {
    const b = await box();
    const r = await run(b, ["setup", "cursor-install", "--uninstall"]);
    expect(r.out).toContain("ran: setup cursor-install --uninstall |");
  });

  test.if(process.platform === "darwin")("macOS: the engine is told Nomo Desktop's zip SHA-256 from the package's nomo-desktop-macos.sha256, or empty when the package has none; a caller's value never counts", async () => {
    const b = await box();
    const zip = "a".repeat(64);
    const none = await run(b, ["--yes"], { env: { NOMO_AI_APP_SHA256: zip } });
    expect(none.out).toMatch(/ app=\n/);
    await writeFile(join(b.pkg, "plugin", "bin", "nomo-desktop-macos.sha256"), `${"b".repeat(64)}  nomo-desktop-macos.dmg\n${zip}  nomo-desktop-macos.zip\n`);
    const r = await run(b, ["--yes"], { env: { NOMO_AI_APP_SHA256: "c".repeat(64) } });
    expect([r.code, r.out]).toEqual([0, expect.stringContaining(` app=${zip}\n`)]);
  });

  test("no SHA256SUMS in the package: nothing is downloaded or run", async () => {
    const b = await box();
    await rm(join(b.pkg, "plugin", "bin", "SHA256SUMS"));
    const r = await run(b, []);
    expect(r.code).toBe(1);
    expect(r.err).toContain("has no SHA256SUMS");
    expect(b.hits()).toBe(0);
  });

  test("a download that fails says where it tried and exits 1", async () => {
    const b = await box();
    await writeFile(join(b.pkg, "plugin", "bin", "SHA256SUMS"), `${sha(FAKE)}  ${ENGINE}\n`);
    const r = await run(b, [], { env: { NOMO_AI_DOWNLOAD_BASE: `${b.base}/missing` } });
    expect(r.code).toBe(1);
    expect(r.err).toContain(`could not download ${b.base}/missing/${ENGINE}: HTTP 404`);
  });

  test("a body past the size cap with no Content-Length is cut off, never buffered whole", async () => {
    const b = await box();
    const mb = new Uint8Array(1024 * 1024);
    // Chunked (no Content-Length), 1 MB a pull, for as long as it is read: a client that never stops hangs here.
    b.serve(() => new ReadableStream({ pull(c) { c.enqueue(mb); } }));
    // Counted in the client, as the bootstrap takes each chunk. What the server has sent also holds what sits in
    // the TCP buffers, which grow to ~10 MB on a fast loopback (NOM-396), so it says nothing about the cap.
    const taken = join(b.tmp, "taken");
    const counter = join(b.tmp, "count-body.mjs");
    await writeFile(counter, `import { writeFileSync } from "node:fs";
let n = 0;
const fetch0 = globalThis.fetch;
globalThis.fetch = async (...a) => {
  const res = await fetch0(...a);
  const reader = res.body.getReader();
  const body = new ReadableStream({
    async pull(c) { const { done, value } = await reader.read(); if (done) c.close(); else { n += value.length; c.enqueue(value); } },
    cancel(why) { return reader.cancel(why); },
  }, { highWaterMark: 0 });
  Object.defineProperty(res, "body", { value: body });
  return res;
};
process.on("exit", () => writeFileSync(${JSON.stringify(taken)}, String(n)));
`);
    const r = await run(b, [], { env: { NODE_OPTIONS: `--import=${pathToFileURL(counter).href}` } });
    expect(r.code).toBe(1);
    expect(r.err).toContain(`could not download ${b.base}/${ENGINE}: the file is too large to be Nomo`);
    // Read up to the cap (100 MB), then stopped within the chunk that crossed it.
    const n = Number(await readFile(taken, "utf8"));
    expect(n).toBeGreaterThan(100 * 1024 * 1024);
    expect(n).toBeLessThanOrEqual(101 * 1024 * 1024);
    expect(existsSync(join(b.cache, "nomo-ai", sha(FAKE), ENGINE))).toBe(false);
  }, 30_000);

  test("SHA256SUMS with no line for this computer's engine: refused, nothing downloaded", async () => {
    const b = await box();
    await writeFile(join(b.pkg, "plugin", "bin", "SHA256SUMS"), `${sha(FAKE)}  nomo-other\n`);
    const r = await run(b, []);
    expect([r.code, r.out]).toEqual([1, ""]);
    expect(r.err).toBe(`nomo-ai: SHA256SUMS lists no ${ENGINE}. Reinstall nomo-ai.\n`);
    expect(b.hits()).toBe(0);
  });

  test("a verified engine without `setup` (pre-2.5.8) is refused and `setup` is never run", async () => {
    const b = await box();
    const old = `#!/bin/sh\nif [ "$1" = --entries ]; then printf 'cc-status\\npair\\n'; exit 0; fi\necho "ran: $*"\n`;
    await writeFile(join(b.pkg, "plugin", "bin", "SHA256SUMS"), `${sha(old)}  ${ENGINE}\n`);
    b.serve(old);
    const r = await run(b, ["--cursor"]);
    expect([r.code, r.out]).toEqual([1, ""]);
    expect(r.err).toContain(`nomo-ai: the Nomo program in this nomo-ai 9.9.9 (${join(b.cache, "nomo-ai", sha(old), ENGINE)}) has no \`nomo setup\`, so it cannot install anything. Nothing was changed. Upgrade nomo-ai (bunx nomo-ai@latest) and try again.\n`);
  });

  test("a cache folder that is a symbolic link is refused, not followed", async () => {
    const b = await box();
    const elsewhere = join(b.tmp, "elsewhere");
    await mkdir(elsewhere, { recursive: true, mode: 0o700 });
    await mkdir(b.cache, { recursive: true });
    await symlink(elsewhere, join(b.cache, "nomo-ai"));
    const r = await run(b, []);
    expect([r.code, r.out]).toEqual([1, ""]);
    expect(r.err).toBe(`nomo-ai: ${join(b.cache, "nomo-ai")} is not a plain folder (a symbolic link or a file), so nothing is run from it. Remove it (or fix it) and try again.\n`);
    expect(b.hits()).toBe(0);
    expect(await readdir(elsewhere)).toEqual([]);
  });

  // Not tested: a folder owned by another user (making one needs root).
  test("a cache folder others can write to is refused, its cached engine never run", async () => {
    const b = await box();
    expect((await run(b, ["-v"])).code).toBe(0);
    await chmod(join(b.cache, "nomo-ai", sha(FAKE)), 0o770);
    const r = await run(b, ["-v"]);
    expect([r.code, r.out]).toEqual([1, ""]);
    expect(r.err).toBe(`nomo-ai: ${join(b.cache, "nomo-ai", sha(FAKE))} can be written by other users, so nothing is run from it. Remove it (or fix it) and try again.\n`);
    expect(b.hits()).toBe(1);
  });

  test("the cache base (XDG_CACHE_HOME) others can write to is refused too", async () => {
    const b = await box();
    expect((await run(b, ["-v"])).code).toBe(0);
    await chmod(b.cache, 0o777);
    const r = await run(b, ["-v"]);
    expect([r.code, r.out]).toEqual([1, ""]);
    expect(r.err).toBe(`nomo-ai: ${b.cache} can be written by other users, so nothing is run from it. Run \`chmod go-w '${b.cache}'\` (or set XDG_CACHE_HOME to a folder only you can write), then try again.\n`);
  });

  // The base holds every app's cache: its advice never says to remove it.
  test("a cache base that is a symbolic link is refused with advice to point XDG_CACHE_HOME elsewhere", async () => {
    const b = await box();
    const real = join(b.tmp, "real-cache");
    await mkdir(real);
    await symlink(real, b.cache);
    const r = await run(b, ["-v"]);
    expect([r.code, r.out, r.err]).toEqual([1, "", `nomo-ai: ${b.cache} is not a plain folder (a symbolic link or a file), so nothing is run from it. Set XDG_CACHE_HOME to a folder only you can write, then try again.\n`]);
    expect([b.hits(), await readdir(real)]).toEqual([0, []]);
  });

  // Fedora/RHEL: umask 002 and a group per user leave ~/.cache at 0775. That group is the user's alone.
  test("a group-writable cache base is fine when the group is your own private group (0775, umask 002)", async () => {
    const b = await box();
    const me = userInfo().username;
    const env = await fakeGetent(b, `${me}:x:${process.getgid?.()}:`);
    await mkdir(b.cache, { recursive: true });
    await chmod(b.cache, 0o775);
    const r = await run(b, ["-v"], { env });
    expect([r.code, r.err]).toEqual([0, `nomo-ai: downloading the Nomo program 9.9.9 (${ENGINE})…\n`]);
  });

  test("a group-writable cache base is refused when the group is shared (macOS staff, or other members)", async () => {
    const b = await box();
    const me = userInfo().username;
    await mkdir(b.cache, { recursive: true });
    await chmod(b.cache, 0o775);
    for (const line of [`staff:x:${process.getgid?.()}:`, `${me}:x:${process.getgid?.()}:alice`]) {
      const r = await run(b, ["-v"], { env: await fakeGetent(b, line) });
      expect([line, r.code, r.err]).toEqual([line, 1, `nomo-ai: ${b.cache} can be written by a group other than your own, so nothing is run from it. Run \`chmod go-w '${b.cache}'\` (or set XDG_CACHE_HOME to a folder only you can write), then try again.\n`]);
    }
    expect(b.hits()).toBe(0);
  });

  test("a sticky world-writable cache base is fine (XDG_CACHE_HOME=/tmp style); our own folders in it stay strict", async () => {
    const b = await box();
    await mkdir(b.cache, { recursive: true });
    await chmod(b.cache, 0o1777);
    expect((await run(b, ["-v"])).code).toBe(0);
    await chmod(join(b.cache, "nomo-ai"), 0o1777);
    const r = await run(b, ["-v"]);
    expect([r.code, r.err]).toEqual([1, `nomo-ai: ${join(b.cache, "nomo-ai")} can be written by other users, so nothing is run from it. Remove it (or fix it) and try again.\n`]);
  });

  test("a root-owned cache base (the system /tmp: root, sticky) is fine", async () => {
    const b = await box();
    const tmp = realpathSync("/tmp"); // macOS: /private/tmp
    const had = existsSync(join(tmp, "nomo-ai"));
    try {
      const r = await run(b, ["-v"], { env: { XDG_CACHE_HOME: tmp } });
      expect([r.code, r.err]).toEqual([0, `nomo-ai: downloading the Nomo program 9.9.9 (${ENGINE})…\n`]);
      expect(r.out).toContain("ran: setup -v");
    } finally {
      await rm(join(tmp, "nomo-ai", sha(FAKE)), { recursive: true, force: true });
      if (!had) await rm(join(tmp, "nomo-ai"), { recursive: true, force: true });
    }
  });

  test("a relative XDG_CACHE_HOME is ignored (the XDG spec): the cache is ~/.cache, nothing under the current folder", async () => {
    const b = await box();
    const r = await run(b, ["-v"], { env: { XDG_CACHE_HOME: "rel/cache" } });
    expect(r.code).toBe(0);
    expect(await Bun.file(join(b.tmp, "home", ".cache", "nomo-ai", sha(FAKE), ENGINE)).exists()).toBe(true);
    expect(await readdir(b.tmp)).not.toContain("rel");
  });

  test("a fresh install removes older engines from the cache and keeps the current one", async () => {
    const b = await box();
    const old = join(b.cache, "nomo-ai", "a".repeat(64));
    const other = join(b.cache, "nomo-ai", "not-a-hash");
    await mkdir(old, { recursive: true, mode: 0o700 });
    await writeFile(join(old, ENGINE), "old engine");
    await mkdir(other, { recursive: true });
    await chmod(join(b.cache, "nomo-ai"), 0o700);
    const r = await run(b, ["-v"]);
    expect([r.code, r.err.includes("warning")]).toEqual([0, false]);
    expect((await readdir(join(b.cache, "nomo-ai"))).sort()).toEqual(["not-a-hash", sha(FAKE)].sort());
    expect(await readFile(cached(b), "utf8")).toBe(FAKE);
  });

  test("a download a killed run left behind is removed once it is ten minutes old; a fresh one is not", async () => {
    const b = await box();
    const dir = join(b.cache, "nomo-ai", sha(FAKE));
    await mkdir(dir, { recursive: true, mode: 0o700 });
    await chmod(join(b.cache, "nomo-ai"), 0o700);
    const [stale, fresh] = [join(dir, `${ENGINE}.111.tmp`), join(dir, `${ENGINE}.222.tmp`)];
    await writeFile(stale, "half");
    await writeFile(fresh, "another run is downloading this");
    const old = new Date(Date.now() - 11 * 60 * 1000);
    await utimes(stale, old, old);
    const r = await run(b, ["-v"]);
    expect(r.code).toBe(0);
    expect([existsSync(stale), existsSync(fresh)]).toEqual([false, true]);
  });

  test("behind a proxy (HTTPS_PROXY) the engine comes through curl, and is still checked", async () => {
    const b = await box();
    const curl = await fakeCurl(b, FAKE);
    let r = await run(b, ["-v"], { env: { PATH: curl.PATH, HTTPS_PROXY: "http://proxy.invalid:3128" } });
    expect([r.code, r.out]).toEqual([0, expect.stringContaining("ran: setup -v |")]);
    // Only the base's own scheme (https for users; this test server's http), redirects included; a size cap.
    expect(await curl.log()).toMatch(new RegExp(`^-q -fsSL --proto =http --proto-redir =http --max-filesize 104857600 --output ${cached(b).replace(/[.]/g, "\\.")}\\.\\d+\\.tmp ${b.base.replace(/[.]/g, "\\.")}/${ENGINE}\n$`));
    // Run in our private folder, never the user's current one.
    expect(realpathSync((await curl.cwd()).trim())).toBe(realpathSync(join(b.cache, "nomo-ai", sha(FAKE))));
    expect(b.hits()).toBe(0);

    const c = await box();
    const evil = await fakeCurl(c, FAKE.replace("ran:", "EVIL:"));
    r = await run(c, ["-v"], { env: { PATH: evil.PATH, https_proxy: "http://proxy.invalid:3128" } });
    expect(r.code).toBe(1);
    expect(r.err).toContain(`the downloaded ${ENGINE} does not match its SHA-256`);
    expect(r.out).not.toContain("EVIL");
    expect(await readdir(join(c.cache, "nomo-ai", sha(FAKE)))).toEqual([]);
  });

  test("when fetch cannot connect, curl is tried", async () => {
    const b = await box();
    const curl = await fakeCurl(b, FAKE);
    const r = await run(b, ["-v"], { env: { PATH: curl.PATH, NOMO_AI_DOWNLOAD_BASE: "http://127.0.0.1:1" } });
    expect([r.code, r.out]).toEqual([0, expect.stringContaining("ran: setup -v |")]);
    expect(await curl.log()).toContain(` http://127.0.0.1:1/${ENGINE}\n`);
  });
});

// Windows (NOM-331): the bootstrap runs the real Windows engine (a shell script is no program there), so these
// cases need this checkout's build (tools/dev-bin.sh) and run in CI's spec-windows job. The profile folder has
// a space and Korean letters, as a real one can (C:\Users\김 철수).
// Field finding (NOM-331): Bitdefender flagged nomo.exe started at the end of powershell → cmd.exe. The bootstrap
// starts only the verified engine and curl, by name, with no shell, on every system.
// Not a hang: on a fresh CI machine the first start of node.exe and of each freshly written engine copy
// costs ~2.5–2.9 s apiece (Windows' first-run scan; the same run takes 0.4 s warm), measured on
// windows-latest for NOM-331. bun's 5 s default fails the first case cold; the spec cases' 30 s fits.
const COLD = 30_000;

// Windows on Arm: a native arm64 Node.js finds no engine; the x64 one (emulated) runs the x64 build. Node is made
// to report win32/arm64 by a preload, so this runs on every system; it stops before any download. On Windows it
// is the file's first node.exe start (every case above skips there), so it pays that cold start: 2.1–2.5 s on
// four green spec-windows runs, over 5 s on a slow runner (batch 7, 48462480239), so it gets COLD too.
test("a native arm64 Node.js on Windows is told to install the x64 one, which runs under emulation", async () => {
  const b = await box();
  const preload = `data:text/javascript,${encodeURIComponent('Object.defineProperty(process, "platform", { value: "win32" }); Object.defineProperty(process, "arch", { value: "arm64" });')}`;
  const proc = spawnTestProcess({
    cmd: [NODE, "--import", preload, join(b.pkg, "bin", "nomo-ai.mjs")],
    cwd: b.tmp,
    env: isolatedTestEnv(join(b.tmp, "home"), { NOMO_AI_DOWNLOAD_BASE: b.base }),
    stdout: "pipe",
    stderr: "pipe",
  });
  const err = await new Response(proc.stderr).text();
  expect(await proc.exited).toBe(1);
  expect(err).toBe("nomo-ai: Nomo has no program for this system (win32 arm64). It runs on macOS, Linux (x86_64, arm64) and Windows (x86_64). On Windows on Arm, install the x64 Node.js; it runs under emulation, and so does Nomo.\n");
  expect(b.hits()).toBe(0);
}, COLD);

test("the bootstrap never starts a shell (no powershell, no cmd.exe, no `shell:` option)", async () => {
  const code = (await readFile(BOOTSTRAP, "utf8")).split("\n").filter((l) => !/^\s*(\/\/|\*|\/\*)/.test(l)).join("\n");
  expect(code).not.toMatch(/powershell|cmd\.exe|["']cmd["']|shell:/i);
  expect([...code.matchAll(/spawnSync\((\w+|"[^"]*")/g)].map((m) => m[1])).toEqual(['"getent"', "CURL", "bin", "bin"]);
  // curl by its full path on Windows (System32), where a bare name is looked up in the current folder first.
  expect(code).toContain('join(driveAbsolute(root) ? root : "C:\\\\Windows", "System32", "curl.exe")');
});

describe.skipIf(process.platform !== "win32")("nomo-ai bootstrap on Windows", () => {
  const REAL = join(import.meta.dir, "../plugin/bin/nomo-windows-x86_64.exe");
  const COMPANION = "nomo-desktop-windows-x86_64.exe";
  const DESKTOP = "a stand-in Nomo Desktop: copied, never run by the bootstrap";

  async function winBox(sums?: (engine: string, desktop: string) => string) {
    const b = await box();
    const engine = await readFile(REAL);
    const files: Record<string, Buffer | string> = { [ENGINE]: engine, [COMPANION]: DESKTOP };
    await writeFile(join(b.pkg, "plugin", "bin", "SHA256SUMS"),
      sums ? sums(sha(engine), sha(DESKTOP)) : `${sha(engine)}  ${ENGINE}\n${sha(DESKTOP)}  ${COMPANION}\n`);
    let hits = 0;
    const server = Bun.serve({
      port: 0,
      fetch(req) {
        hits++;
        const body = files[new URL(req.url).pathname.slice(1)];
        return body === undefined ? new Response("no", { status: 404 }) : new Response(body);
      },
    });
    const profile = join(b.tmp, "김 철수");
    const local = join(profile, "AppData", "Local");
    const env = {
      NOMO_AI_DOWNLOAD_BASE: `http://127.0.0.1:${server.port}`,
      // XDG_CACHE_HOME stays set (run() points it at b.cache): Windows ignores it.
      USERPROFILE: profile, LOCALAPPDATA: local,
    } as unknown as Record<string, string>;
    const stop = b.stop;
    b.stop = () => { server.stop(true); stop(); };
    return { b, engine, files, env, local, hits: () => hits };
  }

  test("downloads the engine and Nomo Desktop into %LOCALAPPDATA%\\nomo-ai, checks both, runs `setup`", async () => {
    const w = await winBox();
    const r = await run(w.b, ["--version"], { env: w.env });
    expect([r.code, r.out.trim()]).toEqual([0, expect.stringMatching(/^\d+\.\d+\.\d+/)]);
    const dir = join(w.local, "nomo-ai", sha(w.engine));
    expect(sha(await readFile(join(dir, ENGINE)))).toBe(sha(w.engine));
    expect(await readFile(join(dir, COMPANION), "utf8")).toBe(DESKTOP);
    expect(w.hits()).toBe(2);
    expect(existsSync(w.b.cache)).toBe(false); // XDG_CACHE_HOME is a Unix convention
    // The second run downloads nothing.
    expect((await run(w.b, ["--version"], { env: w.env })).err).not.toContain("downloading");
    expect(w.hits()).toBe(2);
  }, COLD);

  test("`nomo setup` is told the hashes it checks its copies against: an install through the bootstrap ignores a NOMO_AI_SHA256 of the caller's", async () => {
    const w = await winBox();
    // Garbage the engine would refuse: the bootstrap's own value replaces it.
    const r = await run(w.b, ["--yes", "--json"], { env: { ...w.env, NOMO_AI_SHA256: "garbage" } });
    expect(r.code).toBe(0);
    expect(r.out.trim().split("\n").map((l) => JSON.parse(l)).at(-1)).toEqual({ agent: "nomo", ok: true, action: "installed" });
    expect(await readFile(join(w.local, "Programs", "Nomo Desktop", "nomo-desktop.exe"), "utf8")).toBe(DESKTOP);
  }, COLD);

  test("a Nomo Desktop that does not match SHA256SUMS is refused, and the engine is never run", async () => {
    const w = await winBox();
    w.files[COMPANION] = "EVIL";
    const r = await run(w.b, ["--version"], { env: w.env });
    expect([r.code, r.out]).toEqual([1, ""]);
    expect(r.err).toContain(`the downloaded ${COMPANION} does not match its SHA-256`);
  }, COLD);

  test("a LOCALAPPDATA that is not a full path (\\cache: on whatever drive is current) is refused before any download", async () => {
    const w = await winBox();
    for (const local of ["\\cache", "C:cache"]) {
      const r = await run(w.b, ["--version"], { env: { ...w.env, LOCALAPPDATA: local } });
      expect([r.code, r.out, r.err]).toEqual([1, "", `nomo-ai: LOCALAPPDATA is not a full path (${local}), so there is no folder to put Nomo in. Sign in to Windows normally (it sets LOCALAPPDATA) and try again.\n`]);
    }
    expect(w.hits()).toBe(0);
  }, COLD);

  test("SHA256SUMS with no Nomo Desktop line: refused before anything is downloaded", async () => {
    const w = await winBox((engine) => `${engine}  ${ENGINE}\n`);
    const r = await run(w.b, ["--version"], { env: w.env });
    expect([r.code, r.out, r.err]).toEqual([1, "", `nomo-ai: SHA256SUMS lists no ${COMPANION}. Reinstall nomo-ai.\n`]);
    expect(w.hits()).toBe(0);
  }, COLD);
});
