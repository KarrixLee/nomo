// opencode-bridge — the engine half of the OpenCode plugin (plan 3.9), the TypeScript twin of the Rust
// `nomo opencode-bridge` (engine/src/opencode_bridge/). Deleted with the rest of the TypeScript engine in
// M13; until then it is what `NOMO_ENGINE=ts` runs, so the behaviour suite drives one plugin against both.
//
// The plugin (`dist/opencode.js`, resident inside OpenCode) starts ONE of these per OpenCode server through
// `scripts/run.sh` and talks JSON lines over its stdin/stdout. The plugin keeps what needs OpenCode's
// in-process objects (event translation, the session reducer, the send chain, the reply transport, the
// `lsof` window watcher); everything that touches the pairing, the state folder or the relay lives here.
// The protocol is documented once, in engine/src/opencode_bridge/proto.rs.
//
// FAIL-OPEN: nothing here may ever reach OpenCode as an error. A request that cannot be served answers its
// negative (`delivered:false`, `line:null`, `ok:false`); stdin EOF (the plugin or OpenCode went away) ends
// the process after the in-flight non-hold work, abandoning running holds without a word to the phone.
//
// PORTABILITY: bun AND node >= 18 (bundled by build.ts) — no Bun.* APIs.

import { readFile, unlink } from "node:fs/promises";
import { appendFileSync, readFileSync, statSync, truncateSync } from "node:fs";
import { readdir } from "node:fs/promises";
import { join } from "node:path";
import { readReceipts, takeReplies, writeReceipt, ANTIGRAVITY_INBOX_SUFFIX } from "../core/antigravity-inbox";
import { buildEnvelope, markDoneDelivered, trackSession } from "../core/hook";
import { defaultWriteHold, runPermissionHook, TRACE_PATH } from "../core/permission";
import {
  applyTierFromResponse, atomicWrite, Config, ensureWatchdog, folderIdentity, FolderIdentity, fullTextForRecord,
  isFreeMode, LAST_SEND_PATH, lastHookPath, loadConfig, localApprovalsState, parseWatchdogPidfile, pidAlive,
  PLUGIN_VERSION, postFullText, SESSIONS_DIR, watchdogVersionOutranks, WATCHDOG_PID_PATH,
} from "../core/shared";
import { hostname, scaled, timeScale } from "../core/test-seams";

/** The longest request line read; a longer one is drained and dropped (the plugin never sends one). */
const LINE_MAX = 1024 * 1024;
/** Sessions this bridge was told it owns, and folder identities it resolved: both capped. */
const OWNED_MAX = 4096;
const FOLDERS_MAX = 64;
/** Holds running at once; past this a hold answers fail-open at once. */
const HOLDS_MAX = 64;

const OC_INTERRUPT_SUFFIX = ".oc-interrupt";
const OC_INTERRUPT_MAX_AGE_MS = 120_000;
const WATCHDOG_TRUST_MS = scaled(60_000, timeScale());
const WATCHDOG_GUARD_MS = scaled(15_000, timeScale());
const REMOTE_TICK_MS = 1000;
const CHECK_LOG = process.env.NOMO_TEST_WATCHDOG_CHECK_LOG;

type Json = Record<string, unknown>;

interface Hello { config: Config; machine: string; pid: number; ppid: number; controls?: string[] }
let hello: Hello | undefined;
const owned = new Set<string>();
const folders = new Map<string, FolderIdentity>();
const holds = new Map<string, { abandoned: boolean }>();
let watchdogTrustedUntil = 0;
let inflight = 0;
let closing = false;
/** Settles once the hello is answered: every later request waits for it (they are answered in order). */
let ready: Promise<void> = Promise.resolve();
/** Sends and receipts run one after another, in arrival order: a receipt the plugin was answered for is on
 *  disk before the frame that republishes it is sealed (the Rust bridge does both on its one loop). */
let serial: Promise<void> = Promise.resolve();

function write(message: Json): void {
  try { process.stdout.write(`${JSON.stringify(message)}\n`); } catch { /* the plugin went away */ }
}

const str = (v: unknown): string | undefined => (typeof v === "string" ? v : undefined);
const num = (v: unknown): number | undefined => (typeof v === "number" && Number.isFinite(v) ? v : undefined);
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const SESSION = /^[A-Za-z0-9._-]{1,200}$/;

// ---- the trace ------------------------------------------------------------------------------------

let rotated = false;
function ocTrace(event: object): void {
  try {
    if (!rotated) {
      rotated = true;
      try { if (statSync(TRACE_PATH).size > 256 * 1024) truncateSync(TRACE_PATH, 0); } catch { /* absent */ }
    }
    appendFileSync(TRACE_PATH, `${JSON.stringify({ ts: Date.now(), pid: process.pid, ...event, agent: "opencode" })}\n`, { mode: 0o600 });
  } catch { /* best-effort */ }
}

// ---- the helper -----------------------------------------------------------------------------------

/** The resident twin of a hook's `ensureWatchdog()`, trusted for a minute once confirmed. */
function ensureWatchdogCached(now: number): void {
  if (now < watchdogTrustedUntil) return;
  if (CHECK_LOG) try { appendFileSync(CHECK_LOG, "check\n"); } catch { /* test log only */ }
  watchdogTrustedUntil = ensureWatchdog() ? now + WATCHDOG_TRUST_MS : 0;
}

/** The cheap idle-guard test: a live helper of this version or newer serves OpenCode's phone commands. */
function watchdogServesUs(): boolean {
  let raw: string | undefined;
  try { raw = readFileSync(WATCHDOG_PID_PATH, "utf8"); } catch { /* no daemon */ }
  const holder = raw === undefined ? null : parseWatchdogPidfile(raw);
  return !!holder && pidAlive(holder.pid) && !watchdogVersionOutranks(PLUGIN_VERSION, holder.version);
}

let helperOk: boolean | undefined;
function guardTick(): void {
  if (!hello) return;
  let ok = watchdogServesUs();
  if (!ok) {
    if (CHECK_LOG) try { appendFileSync(CHECK_LOG, "check\n"); } catch { /* test log only */ }
    ok = ensureWatchdog();
    watchdogTrustedUntil = ok ? Date.now() + WATCHDOG_TRUST_MS : 0;
  }
  if (ok !== helperOk) { helperOk = ok; write({ type: "helper", ok }); }
}

// ---- requests -------------------------------------------------------------------------------------

/** The protocol versions this bridge serves (engine/src/opencode_bridge/proto.rs PROTOCOLS). */
const PROTOCOLS = [1];

function onHello(id: number, r: Json): Promise<void> {
  const proto = num(r.proto) ?? 0;
  const pid = num(r.pid);
  const ppid = num(r.ppid);
  if (!PROTOCOLS.includes(proto)) {
    // A plugin speaking a protocol this bridge does not: say which it does, and leave. The plugin stays
    // inert (fail-open) until OpenCode restarts.
    ocTrace({ event: "oc-proto", plugin: proto, supported: PROTOCOLS });
    process.stdout.write(`${JSON.stringify({ id, error: "proto", supported: PROTOCOLS })}\n`, () => process.exit(0));
    return new Promise(() => {});
  }
  if (pid === undefined || pid <= 0 || ppid === undefined) { write({ id, error: "bad-request" }); return Promise.resolve(); }
  return loadConfig().then((config) => {
    if (!config) {
      write({ id, proto, paired: false, version: PLUGIN_VERSION });
      return;
    }
    const controls = Array.isArray(r.controls) ? r.controls.filter((c): c is string => typeof c === "string") : undefined;
    const machine = config.machineName ?? hostname().replace(/\.local$/, "");
    hello = { config, machine, pid, ppid, ...(controls ? { controls } : {}) };
    write({ id, proto, paired: true, machine, version: PLUGIN_VERSION });
    if (controls) {
      setInterval(() => { try { guardTick(); } catch { /* never */ } }, WATCHDOG_GUARD_MS).unref();
      let ticking = false;
      setInterval(() => {
        if (ticking) return;
        ticking = true;
        void remoteTick().catch(() => {}).finally(() => { ticking = false; });
      }, REMOTE_TICK_MS).unref();
    }
  });
}

function folderOf(dir: string | undefined): FolderIdentity {
  const key = dir ?? "";
  const known = folders.get(key);
  if (known) return known;
  const identity = folderIdentity(dir);
  if (folders.size >= FOLDERS_MAX) folders.delete(folders.keys().next().value as string);
  folders.set(key, identity);
  return identity;
}

function own(sessionId: string): void {
  owned.delete(sessionId);
  owned.add(sessionId);
  if (owned.size > OWNED_MAX) owned.delete(owned.values().next().value as string);
}

async function postOcEvent(config: Config, envelope: Json): Promise<boolean> {
  if (await isFreeMode()) return true;
  try {
    const res = await fetch(`${config.url}/v1/cc/event`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-cc-pairing": config.pairingId,
        "x-cc-auth": config.pcSecret,
        "x-cc-version": PLUGIN_VERSION,
        "x-cc-approvals": await localApprovalsState(),
      },
      body: JSON.stringify(envelope),
      signal: AbortSignal.timeout(2000),
    });
    await applyTierFromResponse(res);
    if (!res.ok) return false;
    await atomicWrite(LAST_SEND_PATH, String(Date.now())).catch(() => {});
    return true;
  } catch {
    return false;
  }
}

const OPS = new Set(["start", "update", "done", "end"]);
const STATUSES = new Set(["working", "needsAttention", "done"]);

async function onSend(id: number, r: Json): Promise<void> {
  const h = hello;
  const f = (typeof r.frame === "object" && r.frame !== null ? r.frame : {}) as Json;
  const sessionId = str(f.sessionId);
  const op = str(f.op);
  const status = str(f.status);
  const startedAt = num(f.startedAt);
  if (!sessionId || !SESSION.test(sessionId) || !op || !OPS.has(op) || !status || !STATUSES.has(status) || startedAt === undefined || startedAt < 0) {
    write({ id, error: "bad-request" });
    return;
  }
  if (!h) { write({ id, delivered: false, sealed: false }); return; }
  const dir = str(r.dir);
  const folder = folderOf(dir);
  own(sessionId);
  const now = Date.now();
  const extra = typeof r.extra === "object" && r.extra !== null ? r.extra as Json : undefined;
  const replies = extra ? await readReceipts(SESSIONS_DIR, sessionId).catch(() => ({})) : {};
  const frame = {
    op: op as "start" | "update" | "done" | "end", prio: (f.prio === 1 ? 1 : 0) as 0 | 1,
    status: status as "working" | "needsAttention" | "done",
    title: str(f.title), model: str(f.model), plan: str(f.plan), detail: str(f.detail),
    turnStartedAt: num(f.turnStartedAt),
  };
  let fittedPlan: string | undefined;
  const envelope = await buildEnvelope(
    { session_id: sessionId, cwd: folder.cwd }, h.machine, now, frame.title, h.config.e2eKey, false, "opencode",
    startedAt, frame.turnStartedAt, folder, frame.model, { op: frame.op, prio: frame.prio, status: frame.status },
    undefined, frame.plan, undefined, (plain) => { fittedPlan = plain.plan; }, frame.detail,
    extra ? { ...extra, ...(Object.keys(replies).length > 0 ? { replies } : {}) } : undefined,
  ).catch(() => null);
  if (!envelope) { write({ id, delivered: false, sealed: false }); return; }
  const planFull = fullTextForRecord(frame.plan, undefined);
  const fullUpload = postFullText(h.config, sessionId, "plan", fullTextForRecord(frame.plan, fittedPlan));
  await trackSession(
    sessionId, frame.op, frame.prio, frame.status, envelope.blob as string | undefined, h.machine, folder, "", "opencode",
    startedAt, frame.turnStartedAt, undefined, frame.title, h.config.pairingId, frame.model, false, h.pid,
    { hook_event_name: "opencode", ...(dir ? { cwd: dir } : {}), ppid: h.ppid }, false, undefined, undefined, planFull,
  );
  ensureWatchdogCached(now);
  await atomicWrite(lastHookPath("opencode"), String(now)).catch(() => {});
  const delivered = await postOcEvent(h.config, envelope);
  if (delivered && frame.op === "done") await markDoneDelivered(sessionId);
  await fullUpload;
  write({ id, delivered, sealed: true });
}

async function onHold(id: number, r: Json): Promise<void> {
  const h = hello;
  const requestId = str(r.requestId);
  const input = str(r.input);
  if (!requestId || !UUID.test(requestId) || input === undefined) { write({ id, error: "bad-request" }); return; }
  if (!h || holds.has(requestId) || holds.size >= HOLDS_MAX) {
    write({ id, line: null, granted: false, delegated: false });
    return;
  }
  const hold = { abandoned: false };
  holds.set(requestId, hold);
  let line: string | undefined;
  let granted = false;
  let delegated = false;
  try {
    await runPermissionHook({
      readInput: async () => input,
      loadConfigFn: async () => h.config,
      emit: (l) => { line = l; },
      randomUUID: () => requestId,
      holdId: requestId,
      writeHoldFn: async (sessionId, marker) => { granted = true; await defaultWriteHold()(sessionId, marker); },
      detail: str(r.detail),
      grant: str(r.grant),
      cardExtra: typeof r.cardExtra === "object" && r.cardExtra !== null ? r.cardExtra as Json : undefined,
      trace: ocTrace,
      delegate: async () => { delegated = true; },
      abandoned: () => hold.abandoned,
    }, "opencode");
  } catch (e) {
    ocTrace({ event: "oc-hold-threw", error: (e as { name?: string })?.name ?? "Error" });
  } finally {
    holds.delete(requestId);
  }
  if (!signalled) write({ id, line: line ?? null, granted, delegated });
}

async function onResolve(id: number, r: Json): Promise<void> {
  const requestId = str(r.requestId);
  const config = hello?.config;
  if (!requestId || !UUID.test(requestId)) { write({ id, error: "bad-request" }); return; }
  if (!config) { write({ id, ok: false }); return; }
  let ok = false;
  try {
    const res = await fetch(`${config.url}/v1/cc/decision/resolve`, {
      method: "POST",
      headers: {
        "content-type": "application/json", "x-cc-pairing": config.pairingId, "x-cc-auth": config.pcSecret, "x-cc-version": PLUGIN_VERSION,
      },
      body: JSON.stringify({ requestId }),
      signal: AbortSignal.timeout(2000),
    });
    ok = res.ok;
  } catch { /* fail open — the worker's liveness sweep expires the card */ }
  write({ id, ok });
}

async function onReceipt(id: number, r: Json): Promise<void> {
  const sessionId = str(r.sessionId);
  const mid = str(r.mid);
  const state = str(r.state);
  if (!sessionId || !SESSION.test(sessionId) || !mid || !/^[A-Za-z0-9_-]{8,64}$/.test(mid) || (state !== "d" && state !== "x")) {
    write({ id, error: "bad-request" });
    return;
  }
  await writeReceipt(SESSIONS_DIR, sessionId, mid, state);
  write({ id, ok: true });
}

// ---- the phone's Reply and Interrupt (2.x) ---------------------------------------------------------

async function remoteTick(): Promise<void> {
  const h = hello;
  if (!h?.controls) return;
  let names: string[];
  try { names = await readdir(SESSIONS_DIR); } catch { return; }
  const flags = new Set<string>();
  const inboxes = new Set<string>();
  for (const n of names) {
    if (n.endsWith(OC_INTERRUPT_SUFFIX)) flags.add(n.slice(0, -OC_INTERRUPT_SUFFIX.length));
    else if (n.endsWith(ANTIGRAVITY_INBOX_SUFFIX)) inboxes.add(n.slice(0, n.indexOf(".")));
  }
  const now = Date.now();
  const canInterrupt = h.controls.includes("interrupt");
  for (const sessionId of flags) {
    if (!sessionId.startsWith("ses") || !owned.has(sessionId)) continue;
    const path = join(SESSIONS_DIR, `${sessionId}${OC_INTERRUPT_SUFFIX}`);
    let at = 0;
    try { at = Number((JSON.parse(await readFile(path, "utf8")) as { at?: unknown }).at); } catch { /* unreadable → stale */ }
    try { await unlink(path); } catch { continue; } // another instance took it
    if (!(now - at <= OC_INTERRUPT_MAX_AGE_MS) || !canInterrupt) {
      ocTrace({ event: "oc-interrupt", sessionId, result: canInterrupt ? "stale" : "unsupported" });
      continue;
    }
    write({ type: "interrupt", sessionId });
  }
  for (const sessionId of inboxes) {
    if (!sessionId.startsWith("ses") || !owned.has(sessionId)) continue;
    for (const reply of await takeReplies(SESSIONS_DIR, sessionId)) write({ type: "reply", sessionId, mid: reply.mid, text: reply.text });
  }
}

// ---- the loop -------------------------------------------------------------------------------------

function dispatch(line: string): void {
  let r: Json;
  try {
    const parsed = JSON.parse(line) as unknown;
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return;
    r = parsed as Json;
  } catch { return; }
  const id = num(r.id);
  const run = (task: () => Promise<void>): void => {
    inflight += 1;
    const after = ready;
    void after.then(task).catch(() => { if (id !== undefined) write({ id, error: "failed" }); }).finally(() => { inflight -= 1; maybeExit(); });
  };
  switch (r.type) {
    case "trace": {
      // A flat object of scalars, bounded (engine/src/opencode_bridge/proto.rs validate_trace).
      const event = r.event;
      if (typeof event !== "object" || event === null || Array.isArray(event)) return;
      const entries = Object.entries(event);
      const flat = entries.length <= 32 && entries.every(([k, v]) => k.length <= 64
        && (v === null || typeof v === "boolean" || typeof v === "number" || (typeof v === "string" && v.length <= 1024)));
      if (flat) ocTrace(event);
      return;
    }
    case "cancel": {
      const requestId = str(r.requestId);
      const hold = requestId === undefined ? undefined : holds.get(requestId);
      if (hold) hold.abandoned = true;
      return;
    }
  }
  if (id === undefined) return;
  const inOrder = (task: () => Promise<void>): void => {
    const next = serial.then(() => ready).then(task);
    serial = next.catch(() => {});
    run(() => next);
  };
  if (r.type === "hold") {
    const requestId = str(r.requestId);
    if (!requestId || !UUID.test(requestId) || str(r.input) === undefined) return inOrder(async () => write({ id, error: "bad-request" }));
    // Not counted in-flight: a hold is unbounded, and EOF abandons it.
    void serial.then(() => ready).then(() => onHold(id, r)).catch(() => write({ id, line: null, granted: false, delegated: false }));
    return;
  }
  switch (r.type) {
    case "hello": {
      const answered = ready.then(() => onHello(id, r)).catch(() => write({ id, proto: 1, paired: false, version: PLUGIN_VERSION }));
      ready = answered;
      return run(() => answered);
    }
    case "send": return inOrder(() => onSend(id, r));
    case "resolve": return run(() => onResolve(id, r));
    case "receipt": return inOrder(() => onReceipt(id, r));
    default: return inOrder(async () => write({ id, error: "bad-request" }));
  }
}

function maybeExit(): void {
  if (closing && inflight === 0) process.exit(0);
}

let buffer = "";
let dropping = false;
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk: string) => {
  let rest = chunk;
  for (;;) {
    const nl = rest.indexOf("\n");
    if (nl < 0) {
      if (!dropping) buffer += rest;
      if (buffer.length > LINE_MAX) { buffer = ""; dropping = true; }
      return;
    }
    const line = buffer + rest.slice(0, nl);
    rest = rest.slice(nl + 1);
    buffer = "";
    if (dropping) { dropping = false; continue; }
    if (line.length > 0 && line.length <= LINE_MAX) dispatch(line);
  }
});
process.stdin.on("end", () => { closing = true; maybeExit(); });

// SIGTERM / SIGINT / SIGHUP (OpenCode going away, a shutdown, a user's kill): every running hold ends
// fail-open — no answer is written, so no reply is posted and OpenCode's own prompt stays — and its card is
// withdrawn (/v1/cc/decision/resolve, all at once, 3 s cap, as a signalled hook hold does: NOM-234). Then exit.
let signalled = false;
async function onSignal(signal: string): Promise<void> {
  if (signalled) return;
  signalled = true;
  ocTrace({ event: "signal", signal });
  for (const hold of holds.values()) hold.abandoned = true;
  const config = hello?.config;
  if (config) {
    await Promise.allSettled([...holds.keys()].map((requestId) => fetch(`${config.url}/v1/cc/decision/resolve`, {
      method: "POST",
      headers: {
        "content-type": "application/json", "x-cc-pairing": config.pairingId, "x-cc-auth": config.pcSecret, "x-cc-version": PLUGIN_VERSION,
      },
      body: JSON.stringify({ requestId }),
      signal: AbortSignal.timeout(3000),
    })));
  }
  process.exit(0);
}
for (const s of ["SIGTERM", "SIGINT", "SIGHUP"] as const) process.on(s, () => { void onSignal(s); });
process.stdin.on("error", () => { closing = true; maybeExit(); });
