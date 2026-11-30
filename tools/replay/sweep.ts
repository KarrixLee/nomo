// Sweep differential (plan 6.5 step 4): `cc-watchdog --sweep-once` in BOTH engines over a snapshot of the
// real `sessions/` directory, each in its own temp state dir with the same test pairing key and a local
// recording relay; then a diff of every relay request (blobs opened, clocks and pids normalised, key order
// counted) and of the sessions directory each sweep left behind.
//
//   tools/dev-bin.sh                                  # the Rust binary the diff runs
//   bun tools/replay/sweep.ts [--sessions <dir>] [--keep]
//
// NOTHING real is touched: the snapshot is a COPY of `--sessions` (default ~/.config/cc-status/sessions),
// read once; HOME, NOMO_CC_DIR and CODEX_HOME are per-engine temp dirs (CODEX_HOME gets a copy of the real
// session_index.jsonl and config.toml only); the relay is local; LAN, the Codex bridge, presence and the
// activity scan are switched off (NOMO_NO_SERVICES); PATH is the system dirs only, so no agent binary
// (`agy`, `codex`) can be started. Records keep their real pids, so both engines judge liveness against the
// same live process table. The report names sessions by hash and differing key paths, never content; the
// temp dirs are deleted unless --keep.

import { createHash } from "node:crypto";
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";

const REPO = join(import.meta.dir, "../..");
const arg = (name: string) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const SOURCE = arg("--sessions") ?? join(homedir(), ".config", "cc-status", "sessions");
const KEEP = process.argv.includes("--keep");
const BIN = join(REPO, "plugin/bin", process.platform === "darwin" ? "nomo-darwin" : `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`);
if (!existsSync(BIN)) throw new Error(`sweep: ${BIN} is missing (run tools/dev-bin.sh)`);
if (!existsSync(SOURCE)) throw new Error(`sweep: ${SOURCE} does not exist`);

const ROOT = mkdtempSync(join(tmpdir(), "nomo-sweep-"));
// The snapshot: one read-only copy, taken once, so both engines start from identical files.
const SNAPSHOT = join(ROOT, "snapshot");
cpSync(SOURCE, SNAPSHOT, { recursive: true });

const KEY = crypto.getRandomValues(new Uint8Array(32));
const b64url = (b: Uint8Array) => Buffer.from(b).toString("base64url");
const PAIRING = Buffer.from(crypto.getRandomValues(new Uint8Array(16))).toString("hex");
type Req = { method: string; path: string; headers: Record<string, string>; body: string };
const requests: Record<string, Req[]> = { ts: [], rust: [] };
const server = Bun.serve({
  port: 0, hostname: "127.0.0.1",
  async fetch(req) {
    const url = new URL(req.url);
    const [, engine, ...rest] = url.pathname.split("/");
    const headers: Record<string, string> = {};
    req.headers.forEach((v, k) => { if (k.startsWith("x-cc-") || k === "content-type") headers[k] = k === "x-cc-auth" ? "<auth>" : v; });
    requests[engine!]?.push({ method: req.method, path: `/${rest.join("/")}${url.search}`, headers, body: await req.text() });
    return Response.json({ ok: true });
  },
});

const realCodex = process.env.CODEX_HOME || join(homedir(), ".codex");
function sandbox(engine: string) {
  const home = join(ROOT, engine, "home");
  const cc = join(home, ".config", "cc-status");
  const codex = join(ROOT, engine, "codex");
  mkdirSync(cc, { recursive: true, mode: 0o700 });
  cpSync(SNAPSHOT, join(cc, "sessions"), { recursive: true });
  mkdirSync(codex, { recursive: true });
  for (const f of ["session_index.jsonl", "config.toml"]) if (existsSync(join(realCodex, f))) copyFileSync(join(realCodex, f), join(codex, f));
  writeFileSync(join(cc, "config.json"), JSON.stringify({ url: `http://127.0.0.1:${server.port}/${engine}`, pairingId: PAIRING, pcSecret: "s".repeat(43), e2eKeyB64: b64url(KEY), machineName: "Replay Mac" }), { mode: 0o600 });
  return { engine, home, cc, codex };
}

async function sweepOnce(box: ReturnType<typeof sandbox>) {
  const cmd = box.engine === "ts"
    ? ["/bin/sh", join(REPO, "plugin/scripts/run.sh"), join(REPO, "plugin/dist", "cc-watchdog.mjs"), "--sweep-once"]
    : [BIN, "cc-watchdog", "--sweep-once"];
  // run.sh needs a JS runtime for the TypeScript engine; the Rust binary gets the bare system PATH.
  const bunDir = join(process.execPath, "..");
  const env = {
    PATH: box.engine === "ts" ? `${bunDir}:/usr/bin:/bin:/usr/sbin:/sbin` : "/usr/bin:/bin:/usr/sbin:/sbin",
    USER: process.env.USER ?? "", HOME: box.home, NOMO_CC_DIR: box.cc, CODEX_HOME: box.codex,
    NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_SKIP_WATCHDOG: "1", TZ: "UTC",
  };
  const p = Bun.spawn(cmd, { env, stdio: ["ignore", "pipe", "pipe"] });
  const timer = setTimeout(() => p.kill(), 60_000);
  const code = await p.exited;
  clearTimeout(timer);
  return { code, stdout: await new Response(p.stdout).text(), stderr: await new Response(p.stderr).text() };
}

// ---- normalising what came out (same rules as run.ts) --------------------------------------------------
async function open(blob: unknown): Promise<unknown> {
  if (typeof blob !== "string") return blob;
  try {
    const raw = Buffer.from(blob, "base64");
    const key = await crypto.subtle.importKey("raw", KEY, "AES-GCM", false, ["decrypt"]);
    const plain = await crypto.subtle.decrypt({ name: "AES-GCM", iv: raw.subarray(0, 12) }, key, raw.subarray(12));
    return JSON.parse(new TextDecoder().decode(plain));
  } catch { return `<foreign blob ${createHash("sha256").update(blob).digest("hex").slice(0, 8)}>`; }
}
const CLOCK_KEYS = new Set(["ts", "lastEnvTs", "turnStartedAt", "planPickerPendingSince", "stashedAt", "at", "writtenAt", "retiredAt"]);
const PID_KEYS = new Set(["pid", "ppid"]);
async function normalise(v: unknown): Promise<unknown> {
  if (Array.isArray(v)) return Promise.all(v.map(normalise));
  if (v === null || typeof v !== "object") return v;
  const out: Record<string, unknown> = {};
  for (const [k, x] of Object.entries(v as Record<string, unknown>)) {
    if (CLOCK_KEYS.has(k) && typeof x === "number") out[k] = "<clock>";
    else if (PID_KEYS.has(k) && typeof x === "number") out[k] = "<pid>";
    else if (k === "blob") out[k] = await normalise(await open(x));
    else if (k === "dbg" && typeof x === "string") out[k] = x.replace(/^\S+ /, "<version> ");
    else out[k] = await normalise(x);
  }
  return out;
}
const parse = (text: string): unknown => { try { return JSON.parse(text); } catch { return `<not json: ${text.length} bytes>`; } };

async function snapshot(box: ReturnType<typeof sandbox>) {
  const sessions: Record<string, unknown> = {};
  for (const name of readdirSync(join(box.cc, "sessions")).sort()) {
    sessions[name] = name.endsWith(".json") ? await normalise(parse(readFileSync(join(box.cc, "sessions", name), "utf8"))) : "<marker>";
  }
  const relay = await Promise.all(requests[box.engine]!.map(async (r) => ({ ...r, body: await normalise(parse(r.body)) })));
  return { sessions, relay };
}

/** The key paths where two normalised values differ, ORDER INCLUDED (key order is a wire contract). */
function diff(a: unknown, b: unknown, path: string, out: string[]): void {
  if (JSON.stringify(a) === JSON.stringify(b)) return;
  if (a && b && typeof a === "object" && typeof b === "object" && !Array.isArray(a) && !Array.isArray(b)) {
    const ka = Object.keys(a), kb = Object.keys(b);
    if (ka.join(",") !== kb.join(",") && [...ka].sort().join(",") === [...kb].sort().join(",")) out.push(`${path} (key order)`);
    for (const k of new Set([...ka, ...kb])) diff((a as any)[k], (b as any)[k], `${path}.${k}`, out);
    return;
  }
  if (Array.isArray(a) && Array.isArray(b) && a.length === b.length) {
    a.forEach((x, i) => diff(x, b[i], `${path}[${i}]`, out));
    return;
  }
  out.push(path);
}

const hash = (s: string) => createHash("sha256").update(s).digest("hex").slice(0, 8);
const boxes = [sandbox("ts"), sandbox("rust")];
const results = [];
for (const box of boxes) {
  const r = await sweepOnce(box);
  await Bun.sleep(50); // let the relay finish recording
  results.push({ code: r.code, stdout: r.stdout, stderr: r.stderr, ...(await snapshot(box)) });
}
const paths: string[] = [];
diff(results[0], results[1], "", paths);
const shown = paths.map((p) => p.replace(/^\.sessions\.([^.]+(?:\.[^.]+)*?)\.(json|hold)/, (_, id: string, ext: string) => `.sessions.#${hash(id)}.${ext}`));
const files = readdirSync(SNAPSHOT).length;
for (const line of shown) console.log(`DIFF ${line}`);
console.log(`sweep: ${files} files in the snapshot; relay requests ts=${requests.ts.length} rust=${requests.rust.length}; ${shown.length} differing paths`);
server.stop(true);
if (KEEP) console.log(`kept: ${ROOT}`);
else rmSync(ROOT, { recursive: true, force: true });
process.exit(shown.length ? 1 : 0);
