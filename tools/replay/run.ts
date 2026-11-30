// Replay differential (plan 6.5, steps 2-3): every recorded hook event, in order, through BOTH engines in
// two sandboxes that start identical (same test pairing key, same recording relay), then a diff of what
// came out: stdout, exit code, session records, the pending stash, and every relay request (blobs opened,
// clocks normalised). Any difference is reported with the event that caused it.
//
//   bun tools/replay/synth-day.ts --out /tmp/x/day.jsonl     # or a capture.sh day file
//   bun tools/replay/run.ts --input /tmp/x/day.jsonl [--entries cc-status,codex-status,codex-notify] [--keep]
//
// TypeScript runs as hooks run today (`plugin/scripts/run.sh plugin/dist/<entry>.mjs`), Rust as
// `plugin/bin/nomo-<platform> <entry>` (tools/dev-bin.sh). Each event runs under a parent process whose
// argv is the recorded one and whose own parent is launchd (as an agent's hook sees it; the developer's
// terminal and agent are never in the chain). NOTHING real is touched: HOME, NOMO_CC_DIR and CODEX_HOME are
// per-engine temp dirs (CODEX_HOME gets a copy of the real session_index.jsonl and config.toml, so the
// notify self-repair can only ever rewrite the copy), the relay is local, and no helper is spawned.
// The report names events, sessions (hashed) and differing key paths, never content; the temp dirs are
// deleted unless --keep.

import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";

const REPO = join(import.meta.dir, "../..");
const arg = (name: string) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const INPUT = arg("--input");
if (!INPUT) throw new Error("replay: --input <day.jsonl> is required");
const ENTRIES = new Set((arg("--entries") ?? "cc-status,codex-status,codex-notify").split(","));
const KEEP = process.argv.includes("--keep");
const BIN = join(REPO, "plugin/bin", process.platform === "darwin" ? "nomo-darwin" : `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`);
if (!existsSync(BIN)) throw new Error(`replay: ${BIN} is missing (run tools/dev-bin.sh)`);

type Event = { entry: string; args: string[]; stdin: string; env: Record<string, string>; parentArgv: string };
const events: Event[] = readFileSync(INPUT, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l))
  .filter((e: Event) => ENTRIES.has(e.entry));

// ---- the two sandboxes and the relay ------------------------------------------------------------------
const ROOT = mkdtempSync(join(tmpdir(), "nomo-replay-"));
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
    requests[engine!]?.push({ method: req.method, path: `/${rest.join("/")}`, headers, body: await req.text() });
    return Response.json({ ok: true });
  },
});
const realCodex = process.env.CODEX_HOME || join(homedir(), ".codex");
function sandbox(engine: string) {
  const home = join(ROOT, engine, "home");
  const cc = join(home, ".config", "cc-status");
  const codex = join(ROOT, engine, "codex");
  mkdirSync(join(cc, "sessions"), { recursive: true, mode: 0o700 });
  mkdirSync(codex, { recursive: true });
  for (const f of ["session_index.jsonl", "config.toml"]) if (existsSync(join(realCodex, f))) copyFileSync(join(realCodex, f), join(codex, f));
  writeFileSync(join(cc, "config.json"), JSON.stringify({ url: `http://127.0.0.1:${server.port}/${engine}`, pairingId: PAIRING, pcSecret: "s".repeat(43), e2eKeyB64: b64url(KEY), machineName: "Replay Mac" }), { mode: 0o600 });
  return { engine, home, cc, codex, work: join(ROOT, engine, "run") };
}
const boxes = [sandbox("ts"), sandbox("rust")];
for (const b of boxes) mkdirSync(b.work, { recursive: true });

// The parent: perl forks, the first process exits (so the child's parent is launchd), the child takes the
// recorded argv as its $0 and runs the hook with the event on stdin, writing stdout, stderr and the exit code.
const PARENT = `my ($argv0, $in, $out, $err, $code, @cmd) = @ARGV;
my $pid = fork(); exit 0 if $pid; exit 1 unless defined $pid;
$0 = $argv0;
open(STDIN, "<", $in); open(STDOUT, ">", $out); open(STDERR, ">", $err);
my $c = system(@cmd);
open(my $f, ">", "$code.tmp"); print $f ($c >> 8); close $f; rename("$code.tmp", $code);`;

async function runEvent(box: ReturnType<typeof sandbox>, e: Event, i: number) {
  const cmd = box.engine === "ts"
    ? ["/bin/sh", join(REPO, "plugin/scripts/run.sh"), join(REPO, "plugin/dist", `${e.entry}.mjs`), ...e.args]
    : [BIN, e.entry, ...e.args];
  const f = (s: string) => join(box.work, `${i}.${s}`);
  writeFileSync(f("in"), e.stdin);
  const { CODEX_HOME: _ignored, ...captured } = e.env ?? {};
  const env = { PATH: process.env.PATH!, USER: process.env.USER ?? "", ...captured, HOME: box.home, NOMO_CC_DIR: box.cc, CODEX_HOME: box.codex, NOMO_SKIP_WATCHDOG: "1", NOMO_OUTBOX: "0", NOMO_NOTIFY_DEFER_MS: "0" };
  const p = Bun.spawn(["/usr/bin/perl", "-e", PARENT, e.parentArgv || "claude", f("in"), f("out"), f("err"), f("code"), ...cmd], { env, stdio: ["ignore", "ignore", "ignore"] });
  await p.exited;
  for (let t = 0; !existsSync(f("code")); t++) {
    if (t > 600) throw new Error(`replay: event ${i} did not finish under ${box.engine}`);
    await Bun.sleep(10);
  }
  return { code: readFileSync(f("code"), "utf8").trim(), stdout: readFileSync(f("out"), "utf8") };
}

// ---- normalising what came out ------------------------------------------------------------------------
async function open(blob: unknown): Promise<unknown> {
  if (typeof blob !== "string") return blob;
  try {
    const raw = Buffer.from(blob, "base64");
    const key = await crypto.subtle.importKey("raw", KEY, "AES-GCM", false, ["decrypt"]);
    const plain = await crypto.subtle.decrypt({ name: "AES-GCM", iv: raw.subarray(0, 12) }, key, raw.subarray(12));
    return JSON.parse(new TextDecoder().decode(plain));
  } catch { return "<unopenable blob>"; }
}
const CLOCK_KEYS = new Set(["ts", "lastEnvTs", "turnStartedAt", "planPickerPendingSince", "stashedAt", "at", "writtenAt"]);
const PID_KEYS = new Set(["pid", "ppid"]);
async function normalise(v: unknown): Promise<unknown> {
  if (Array.isArray(v)) return Promise.all(v.map(normalise));
  if (v === null || typeof v !== "object") return v;
  const out: Record<string, unknown> = {};
  for (const [k, x] of Object.entries(v as Record<string, unknown>)) {
    if (CLOCK_KEYS.has(k) && typeof x === "number") out[k] = "<clock>";
    else if (PID_KEYS.has(k) && typeof x === "number") out[k] = "<pid>";
    else if (k === "blob") out[k] = await normalise(await open(x));
    else out[k] = await normalise(x);
  }
  return out;
}
const parse = (text: string): unknown => { try { return JSON.parse(text); } catch { return `<not json: ${text.length} bytes>`; } };

async function snapshot(box: ReturnType<typeof sandbox>, from: number) {
  const sessions: Record<string, unknown> = {};
  for (const name of readdirSync(join(box.cc, "sessions")).sort()) {
    sessions[name] = name.endsWith(".json") ? await normalise(parse(readFileSync(join(box.cc, "sessions", name), "utf8"))) : "<marker>";
  }
  const stash = existsSync(join(box.cc, "pending-event.json")) ? await normalise(parse(readFileSync(join(box.cc, "pending-event.json"), "utf8"))) : null;
  const relay = await Promise.all(requests[box.engine]!.slice(from).map(async (r) => ({ ...r, body: await normalise(parse(r.body)) })));
  return { sessions, stash, relay };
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

// ---- the replay -----------------------------------------------------------------------------------------
const hash = (s: string) => createHash("sha256").update(s).digest("hex").slice(0, 8);
let failures = 0;
const seen = { ts: 0, rust: 0 };
for (const [i, e] of events.entries()) {
  const results = [];
  for (const box of boxes) {
    const before = seen[box.engine as "ts" | "rust"];
    const r = await runEvent(box, e, i);
    await Bun.sleep(5); // let the relay finish recording the request
    results.push({ ...r, ...(await snapshot(box, before)) });
    seen[box.engine as "ts" | "rust"] = requests[box.engine]!.length;
  }
  const paths: string[] = [];
  diff(results[0], results[1], "", paths);
  if (paths.length) {
    failures++;
    const input = parse(e.stdin) as Record<string, unknown>;
    const what = e.entry === "codex-notify" ? "notify" : String(input?.hook_event_name ?? "?");
    const sid = String(input?.session_id ?? (parse(e.args.at(-1) ?? "") as any)?.["thread-id"] ?? "");
    // Record file names are session ids: hashed in the report like the session itself.
    const shown = paths.map((p) => p.replace(/^\.sessions\.([^.]+)\./, (_, id: string) => `.sessions.#${hash(id)}.`));
    console.log(`DIFF event ${i} ${e.entry} ${what} session#${hash(sid)}: ${shown.slice(0, 12).join("  ")}${shown.length > 12 ? ` (+${shown.length - 12})` : ""}`);
  }
}
console.log(`replay: ${events.length} events, ${failures} with a difference; relay requests ts=${requests.ts.length} rust=${requests.rust.length}`);
server.stop(true);
if (KEEP) console.log(`kept: ${ROOT}`);
else rmSync(ROOT, { recursive: true, force: true });
process.exit(failures ? 1 : 0);
