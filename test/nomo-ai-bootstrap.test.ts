// Tests for bin/nomo-ai.mjs, the npm bootstrap of `nomo setup` (NOM-340): it gets the engine file for this
// computer, checks its SHA-256 against the SHA256SUMS shipped in the package, and runs `<engine> setup <args>`.
//
// THE PROPERTY UNDER TEST: nothing is ever run that does not match the hash the package carries. Driven as a
// subprocess against a throwaway package folder (a copy of the bootstrap + package.json + a SHA256SUMS naming a
// fake engine) and a local server standing in for raw.githubusercontent.com (NOMO_AI_DOWNLOAD_BASE).

import { createHash } from "node:crypto";
import { chmod, cp, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { createProcessHygiene, isolatedTestEnv } from "../src/test/process-hygiene";

const { spawnTestProcess } = createProcessHygiene();
const BOOTSTRAP = join(import.meta.dir, "../bin/nomo-ai.mjs");
const NODE = Bun.which("node") ?? "node";

const ENGINE = process.platform === "darwin" ? "nomo-darwin"
  : process.platform === "linux" ? (process.arch === "arm64" ? "nomo-linux-aarch64" : "nomo-linux-x86_64")
  : "nomo-windows-x86_64.exe";

/** A fake engine: records its arguments and the two env vars, then exits with $FAKE_EXIT (default 0). */
const FAKE = `#!/bin/sh\necho "ran: $* | invoked=$NOMO_AI_INVOKED runtime=$NOMO_AI_RUNTIME"\nexit "\${FAKE_EXIT:-0}"\n`;
const sha = (s: string | Buffer) => createHash("sha256").update(s).digest("hex");

type Box = { tmp: string; pkg: string; cache: string; base: string; hits: () => number; serve: (body: string) => void; stop: () => void };
let boxes: Box[] = [];

async function box(): Promise<Box> {
  const tmp = await mkdtemp(join(tmpdir(), "nomo-ai-boot-"));
  const pkg = join(tmp, "pkg");
  await mkdir(join(pkg, "bin"), { recursive: true });
  await mkdir(join(pkg, "plugin", "bin"), { recursive: true });
  await cp(BOOTSTRAP, join(pkg, "bin", "nomo-ai.mjs"));
  await writeFile(join(pkg, "package.json"), JSON.stringify({ name: "nomo-ai", version: "9.9.9", type: "module" }));
  await writeFile(join(pkg, "plugin", "bin", "SHA256SUMS"), `${"0".repeat(64)}  nomo-other\n${sha(FAKE)}  ${ENGINE}\n`);
  let body = FAKE;
  let hits = 0;
  const server = Bun.serve({
    port: 0,
    fetch(req) {
      hits++;
      return new URL(req.url).pathname === `/${ENGINE}` ? new Response(body) : new Response("no", { status: 404 });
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
      ...opts.env,
    }),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  return { code: await proc.exited, out, err };
}

const cached = (b: Box) => join(b.cache, "nomo-ai", sha(FAKE), ENGINE);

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

  test("`nomo setup <args>` is `nomo <args>`: the engine is not handed `setup` twice", async () => {
    const b = await box();
    const r = await run(b, ["setup", "cursor-install", "--uninstall"]);
    expect(r.out).toContain("ran: setup cursor-install --uninstall |");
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
});
