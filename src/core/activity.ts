// activity — NOM-142 daily activity summary. Reads each agent's LOCAL history (Claude Code transcripts,
// Codex rollouts + its SQLite state, OpenCode's SQLite db), folds it into per-(local day, agent) rows
// of COUNTS ONLY, and uploads the rows E2E-sealed through the blind /v1/cc/full slot. Driven by the
// watchdog (startActivityLoop): once at start, then hourly; an upload needs changed rows AND ≥6 h since
// the last one — except the first upload to a NEW pairing (re-pair), which goes out within a minute,
// and the first changed rows after a plugin update (the last upload's version is kept), which skip the
// 6 h wait once. `reset` forces one upload on demand.
//
// PRIVACY: an event carries a timestamp, a session id, a kind, a model id and token counts — never
// prompt or reply text (a user line's text is looked at only to tell a real prompt from a tool echo).
// What leaves the Mac: per day+agent session/turn counts, a 5-minute activity bitmap and per-model
// token sums, sealed with the pairing's e2eKey. No project names or paths (`p` is reserved, unsent).
//
// IDEMPOTENCE: every event has a stable id (CC message.id+requestId, Codex turn_id / cumulative token
// total, OpenCode message id — the same `oc:` id in its old `message` and new `session_message` tables,
// so a message in both counts once). A forked Codex rollout starts with a copy of its parent's token
// events under its own session id: those are skipped by matching the parent (parseCodexLine). A HOT row (day within HOT_DAYS) keeps the short hashes of the ids and
// session ids it counted, so re-reading a line — a shrunk/replaced file, a crashed run, CC copying
// history into a resumed transcript — never counts twice. Older rows are FROZEN (hashes dropped) and
// accept no more events; a day with no row yet is accepted (nothing was counted for it), then frozen at
// the end of the run. The cursor only saves work; correctness never depends on it.
//
// DAYS: bucketed in the time zone pinned in the state on its first scan (State.tz), not the Mac's
// current zone, so travelling never moves an hour of tokens to another day. Rows a pre-pin plugin saved
// in another zone are not repaired.
//
// TOKENS: i = uncached input, cr = cache read, cw = cache write, o = output EXCLUDING reasoning,
// r = reasoning output (omitted when 0). o + r = all output tokens for every agent.
//
// FAILURE: every reader is wrapped — an unknown schema, a corrupt line or a missing runtime feature
// skips that line/agent, never the watchdog. PORTABLE: runs under node or bun (no Bun.* globals).

import { createHash, randomUUID } from "node:crypto";
import { copyFileSync, createReadStream, existsSync, mkdtempSync, rmSync } from "node:fs";
import type { Dirent } from "node:fs";
import { lstat, readdir, readFile, realpath, stat } from "node:fs/promises";
import { pipeline } from "node:stream";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import * as zlib from "node:zlib";
import { readAntigravity } from "./activity-antigravity";
import { readDevin } from "./activity-devin";
import { encryptBlob } from "./crypto";
import { scaled, timeScale } from "./test-seams";
import { atomicWrite, CC_DIR, codexHome, Config, loadConfig, PLUGIN_VERSION } from "./shared";

export type ActivityAgent = "claude" | "codex" | "opencode" | "devin" | "antigravity";
export interface Tokens { i: number; o: number; cw: number; cr: number; r?: number }
export interface ActivityEvent {
  ts: number; agent: ActivityAgent; sessionId: string; kind: "turn" | "assistant"; id: string;
  model?: string; tokens?: Tokens;
}

export const HOT_DAYS = 40; // > CC's 30-day transcript retention
export const MAX_DAYS = 400;
const HOUR_MS = 3_600_000;
export const UPLOAD_EVERY_MS = 6 * HOUR_MS;
/** Re-send unchanged rows this often: the relay drops the blob after 35 days (ACTIVITY_TTL_SECONDS). */
export const REFRESH_EVERY_MS = 7 * 24 * HOUR_MS;
const CHUNK = 2 * 1024 * 1024;
const SAVE_EVERY_BYTES = 256 * 1024 * 1024;
const MAX_PAYLOAD_CHARS = 900_000; // the relay refuses blobs over 1.4 M base64 chars

export const ACTIVITY_DAYS_PATH = `${CC_DIR}/activity-days.json`;
export const ACTIVITY_CURSOR_PATH = `${CC_DIR}/activity-cursor.json`;

// --- computer id -------------------------------------------------------------------------------

const UUID_SHAPE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

/** `mid`: a RANDOM v4 UUID minted once per computer and kept (0600) in the state dir, so the phone can
 *  tell two pairings of the same Mac apart from two Macs and not double-count it. Never derived from
 *  hardware, hostname or user; survives re-pairing (unpair leaves it), regenerated if the file is
 *  deleted or unreadable. Sealed inside the payload: the relay never sees it. */
export async function loadMachineId(path: string): Promise<string> {
  const have = (await readFile(path, "utf8").catch(() => "")).trim();
  if (UUID_SHAPE.test(have)) return have;
  const mid = randomUUID();
  await atomicWrite(path, mid, 0o600);
  return mid;
}

// --- day rows ----------------------------------------------------------------------------------

interface Row {
  d: string; a: ActivityAgent; s: number; t: number; bits: Uint8Array; u: Record<string, Tokens>;
  k?: Set<string>; ss?: Set<string>; // present ⇔ hot
  // hot only: [o, r] counted per CC assistant id hash (see grow). A bare number (2.4.x–2.5.1) is o alone.
  ko?: Record<string, number | [number, number]>;
}
/** lastPairing = the pairingId the last upload went to; the relay keeps the blob PER PAIRING.
 *  lastVersion = the PLUGIN_VERSION that made it ("" in older files = treated as a different version).
 *  tz = the IANA zone days are bucketed in: the Mac's zone when the state was made (a file from before
 *  2.5.4 has none and adopts the current zone on load, once — its rows stay where they are). */
export interface State { lastUpload: number; lastHash: string; lastPairing: string; lastVersion: string; tz: string; rows: Map<string, Row> }

const macZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
export const emptyState = (): State => ({ lastUpload: 0, lastHash: "", lastPairing: "", lastVersion: "", tz: macZone(), rows: new Map() });

const h12 = (s: string) => createHash("sha1").update(s).digest("base64").slice(0, 12);

const fmts = new Map<string, Intl.DateTimeFormat>();
const zoneCache = new Map<string, [string, number]>();
/** [YYYY-MM-DD, minute of the day] of `ts` in zone `tz`. Every zone offset (and so every local midnight
 *  and DST jump) sits on a UTC quarter hour, so the day and hour are fixed within one: Intl runs once
 *  per quarter hour, the minute is added. Throws on an unknown zone (parseState filters those out). */
function zoned(ts: number, tz: string): [string, number] {
  const q = Math.floor(ts / 900_000) * 900_000;
  const key = `${tz}|${q}`;
  let hit = zoneCache.get(key);
  if (!hit) {
    let f = fmts.get(tz);
    if (!f) fmts.set(tz, f = new Intl.DateTimeFormat("en-US", { timeZone: tz, hourCycle: "h23", year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" }));
    const p: Record<string, string> = {};
    for (const x of f.formatToParts(q)) p[x.type] = x.value;
    hit = [`${p.year}-${p.month}-${p.day}`, Number(p.hour) * 60 + Number(p.minute)];
    if (zoneCache.size > 50_000) zoneCache.clear();
    zoneCache.set(key, hit);
  }
  return [hit[0], hit[1] + Math.floor((ts - q) / 60_000)];
}

/** YYYY-MM-DD of `ts` in zone `tz` (default: the Mac's current zone). */
export function localDate(ts: number, tz = macZone()): string { return zoned(ts, tz)[0]; }

/** The calendar day `step` days from YYYY-MM-DD `d` (zone-free date arithmetic). */
const addDays = (d: string, step: number) => new Date(Date.UTC(+d.slice(0, 4), +d.slice(5, 7) - 1, +d.slice(8, 10) + step)).toISOString().slice(0, 10);

/** Fold one event in. Returns whether it counted (false = duplicate, frozen day or bad ts).
 *  CC writes one line per content block of a message, repeating message.id+requestId; output (and its
 *  reasoning part) only GROWS on the later lines (the rest is identical). So a repeated CC id adds the
 *  growth, tracked in `ko` — idempotent across re-reads and lines split across scans. The lines of one
 *  message can straddle local midnight: the id is looked up on the neighbouring days too, so it counts
 *  once, on the day of the line seen first. */
export function addEvent(state: State, ev: ActivityEvent): boolean {
  // A finite ts can still be past Date's range (±8.64e15): localDate would then be "NaN-NaN-NaN" and the
  // row would be uploaded forever. Refused here for every agent.
  if (!Number.isFinite(ev.ts) || Number.isNaN(new Date(ev.ts).getTime())) return false;
  const [d, minute] = zoned(ev.ts, state.tz);
  const id = h12(ev.id);
  const key = `${d}|${ev.agent}`;
  let row = state.rows.get(key);
  if (row?.k?.has(id)) return grow(row, id, ev);
  for (const step of [-1, 1]) { // calendar neighbours
    const nb = state.rows.get(`${addDays(d, step)}|${ev.agent}`);
    if (nb?.k?.has(id)) return grow(nb, id, ev);
  }
  if (!row) {
    row = { d, a: ev.agent, s: 0, t: 0, bits: new Uint8Array(36), u: {}, k: new Set(), ss: new Set(), ko: {} };
    state.rows.set(key, row);
  }
  if (!row.k || !row.ss) return false; // frozen
  const model = ev.model || "unknown";
  row.k.add(id);
  if (ev.agent === "claude" && ev.tokens) (row.ko ??= {})[id] = [ev.tokens.o, ev.tokens.r ?? 0];
  if (ev.sessionId) { row.ss.add(h12(ev.sessionId)); row.s = row.ss.size; }
  if (ev.kind === "turn") row.t++;
  if (ev.tokens) {
    const m = (row.u[model] ??= { i: 0, o: 0, cw: 0, cr: 0 });
    m.i += ev.tokens.i; m.o += ev.tokens.o; m.cw += ev.tokens.cw; m.cr += ev.tokens.cr;
    if (ev.tokens.r) m.r = (m.r ?? 0) + ev.tokens.r;
  }
  const slot = Math.floor(minute / 5); // 0..287, MSB-first in each byte
  row.bits[slot >> 3] |= 0x80 >> (slot & 7);
  return true;
}

/** A repeated id on a hot row: only a CC assistant line can carry more (output, reasoning); any other
 *  repeat is a duplicate. With no baseline for a part — an id counted by 2.3.6 (no `ko`), or a bare
 *  number from 2.4.x–2.5.1 (no reasoning) — this line becomes it: a re-read starts at the top of the
 *  file, and the top line is what was counted then. */
function grow(row: Row, id: string, ev: ActivityEvent): boolean {
  if (ev.agent !== "claude" || !ev.tokens) return false;
  const o = ev.tokens.o, r = ev.tokens.r ?? 0;
  const prev = row.ko?.[id];
  const [po, pr] = Array.isArray(prev) ? prev : [prev ?? o, r];
  (row.ko ??= {})[id] = [Math.max(o, po), Math.max(r, pr)];
  if (o <= po && r <= pr) return false;
  const m = (row.u[ev.model || "unknown"] ??= { i: 0, o: 0, cw: 0, cr: 0 });
  if (o > po) m.o += o - po;
  if (r > pr) m.r = (m.r ?? 0) + r - pr;
  return true;
}

/** Drop dedupe state from rows older than HOT_DAYS (they accept nothing more) and rows past MAX_DAYS. */
export function freeze(state: State, now: number): void {
  const hot = localDate(now - HOT_DAYS * 86_400_000, state.tz);
  const keep = localDate(now - MAX_DAYS * 86_400_000, state.tz);
  for (const [key, row] of state.rows) {
    if (row.d < keep) state.rows.delete(key);
    else if (row.d < hot) { delete row.k; delete row.ss; delete row.ko; }
  }
}

export function serializeState(state: State): string {
  const days = [...state.rows.values()].map((r) => ({
    d: r.d, a: r.a, s: r.s, t: r.t, b: Buffer.from(r.bits).toString("base64"), u: r.u,
    ...(r.k ? { k: [...r.k], ss: [...r.ss!], ko: r.ko ?? {} } : {}),
  }));
  return JSON.stringify({ v: 1, lastUpload: state.lastUpload, lastHash: state.lastHash, lastPairing: state.lastPairing, lastVersion: state.lastVersion, tz: state.tz, days });
}

export function parseState(text: string): State {
  const st = emptyState();
  try {
    const o = JSON.parse(text);
    st.lastUpload = Number(o.lastUpload) || 0;
    st.lastHash = typeof o.lastHash === "string" ? o.lastHash : "";
    st.lastPairing = typeof o.lastPairing === "string" ? o.lastPairing : ""; // absent in older files
    st.lastVersion = typeof o.lastVersion === "string" ? o.lastVersion : ""; // absent before 2.4.2
    if (typeof o.tz === "string") try { zoned(0, o.tz); st.tz = o.tz; } catch { /* unknown zone: keep the Mac's */ } // absent before 2.5.4
    for (const r of o.days ?? []) {
      const bits = new Uint8Array(36);
      bits.set(Buffer.from(String(r.b ?? ""), "base64").subarray(0, 36));
      st.rows.set(`${r.d}|${r.a}`, {
        d: r.d, a: r.a, s: r.s | 0, t: r.t | 0, bits, u: r.u ?? {},
        ...(Array.isArray(r.k) ? { k: new Set<string>(r.k), ss: new Set<string>(r.ss ?? []), ko: r.ko && typeof r.ko === "object" ? r.ko : {} } : {}),
      });
    }
  } catch { return emptyState(); }
  return st;
}

/** The exact v1 wire payload (sorted, counts only). */
export function buildPayload(state: State, now: number, mid?: string) {
  const days = [...state.rows.values()]
    .sort((x, y) => (x.d === y.d ? x.a.localeCompare(y.a) : x.d.localeCompare(y.d)))
    .map((r) => ({
      d: r.d, a: r.a, s: r.s, t: r.t, b: Buffer.from(r.bits).toString("base64"),
      u: Object.entries(r.u).map(([m, k]) => ({ m, i: k.i, o: k.o, cw: k.cw, cr: k.cr, ...(k.r ? { r: k.r } : {}) })),
    }));
  while (days.length > 1 && JSON.stringify(days).length > MAX_PAYLOAD_CHARS) days.shift();
  // mid appended last: optional, old apps ignore it (v stays 1).
  return { v: 1 as const, gen: now, tz: state.tz, days, ...(mid ? { mid } : {}) };
}

// --- line parsers (pure) -----------------------------------------------------------------------

const num = (x: unknown) => (typeof x === "number" && Number.isFinite(x) && x > 0 ? x : 0);
/** User lines CC writes that are NOT a prompt the person typed (tool/notification echoes). */
const NON_PROMPT = ["<task-notification>", "<bash-stdout>", "<bash-stderr>", "<local-command-stdout>", "<local-command-stderr>", "<local-command-caveat>"];

export function parseClaudeLine(line: string): ActivityEvent | null {
  const isA = line.includes('"type":"assistant"');
  if (!isA && !(line.includes('"type":"user"') && line.includes('"userType":"external"'))) return null;
  let o: any;
  try { o = JSON.parse(line); } catch { return null; }
  const ts = Date.parse(o?.timestamp);
  const sid = typeof o?.sessionId === "string" ? o.sessionId : "";
  if (!Number.isFinite(ts)) return null;
  if (o.type === "assistant") {
    const u = o.message?.usage;
    const model = o.message?.model;
    if (!u || typeof u !== "object" || model === "<synthetic>") return null;
    const r = num(u.output_tokens_details?.thinking_tokens);
    return {
      ts, agent: "claude", sessionId: sid, kind: "assistant",
      id: o.message?.id && o.requestId ? `cc:${o.message.id}:${o.requestId}` : `cc:${sid}:${o.timestamp}`,
      model: typeof model === "string" ? model : undefined,
      tokens: {
        i: num(u.input_tokens), o: Math.max(0, num(u.output_tokens) - r),
        cw: num(u.cache_creation_input_tokens), cr: num(u.cache_read_input_tokens), ...(r ? { r } : {}),
      },
    };
  }
  if (o.type !== "user" || o.userType !== "external" || o.isMeta || o.isSidechain || o.isCompactSummary) return null;
  const c = o.message?.content;
  let text: string | undefined;
  if (typeof c === "string") text = c;
  else if (Array.isArray(c) && !c.some((x: any) => x?.type === "tool_result")) text = c.find((x: any) => x?.type === "text")?.text;
  if (typeof text !== "string" || NON_PROMPT.some((p) => text!.startsWith(p))) return null;
  return { ts, agent: "claude", sessionId: sid, kind: "turn", id: `cc:u:${o.uuid ?? `${sid}:${o.timestamp}`}` };
}

/** Per-rollout parse state, persisted in the cursor so an incremental read mid-file still knows the
 *  thread's model, whether it is a subagent (whose "turns" are not the person's), and — for a fork —
 *  the thread it was forked from and whether its copied head is still being skipped. All optional:
 *  an older cursor entry has none (a fork it was already part-way through then counts in full). */
export interface CodexFileState { sid: string; m?: string; sub?: 1; parent?: string; fork?: string; skip?: 1 }

/** A token_count event's identity for fork matching: cumulative total + this turn's in/cached/out. */
export const codexTokenKey = (info: any): string => {
  const l = info?.last_token_usage ?? {};
  return `${info?.total_token_usage?.total_tokens}|${l.input_tokens}|${l.cached_input_tokens}|${l.output_tokens}`;
};

/** `forkKeys(threadId)`: the codexTokenKey set of that thread's rollout, or null when it can't be read
 *  (then the fork counts in full). A forked rollout begins with a copy of its parent's token events;
 *  they are skipped while they match the parent, and the first non-zero event that doesn't ends the
 *  skip for good. Zero-usage events are skipped too while it lasts, never end it. */
export function parseCodexLine(line: string, st: CodexFileState, forkKeys: (id: string) => Set<string> | null = () => null): ActivityEvent | null {
  if (!line.includes('"session_meta"') && !line.includes('"turn_context"') && !line.includes('"task_started"') && !line.includes('"token_count"')) return null;
  let o: any;
  try { o = JSON.parse(line); } catch { return null; }
  const p = o?.payload;
  if (!p || typeof p !== "object") return null;
  if (o.type === "session_meta") {
    if (typeof p.forked_from_id === "string" && p.forked_from_id && !st.fork) { st.fork = p.forked_from_id; st.skip = 1; }
    const src = p.source;
    if (src && typeof src === "object" && src.subagent) {
      st.sub = 1;
      const parent = src.subagent?.thread_spawn?.parent_thread_id;
      if (typeof parent === "string") st.parent = parent;
    }
    return null;
  }
  if (o.type === "turn_context") { if (typeof p.model === "string") st.m = p.model; return null; }
  if (o.type !== "event_msg") return null;
  const ts = Date.parse(o.timestamp);
  if (!Number.isFinite(ts)) return null;
  const sessionId = st.sub ? (st.parent ?? "") : st.sid;
  if (p.type === "task_started" && !st.sub) {
    return { ts, agent: "codex", sessionId, kind: "turn", id: `cx:t:${p.turn_id ?? `${st.sid}:${o.timestamp}`}` };
  }
  if (p.type === "token_count") {
    const last = p.info?.last_token_usage;
    const total = p.info?.total_token_usage?.total_tokens;
    if (!last || typeof total !== "number") return null;
    if (st.skip) {
      const keys = st.fork ? forkKeys(st.fork) : null;
      if (keys && (keys.has(codexTokenKey(p.info)) || num(last.input_tokens) + num(last.output_tokens) === 0)) return null;
      delete st.skip;
    }
    const cached = num(last.cached_input_tokens);
    const r = num(last.reasoning_output_tokens);
    return {
      ts, agent: "codex", sessionId, kind: "assistant", id: `cx:u:${st.sid}:${total}`, model: st.m,
      tokens: {
        i: Math.max(0, num(last.input_tokens) - cached), o: Math.max(0, num(last.output_tokens) - r),
        cw: num(last.cache_write_input_tokens), cr: cached, ...(r ? { r } : {}),
      },
    };
  }
  return null;
}

// --- incremental file scanning -----------------------------------------------------------------

export interface CursorEntry { ino: number; offset: number; cx?: CodexFileState }
export type Cursor = Record<string, CursorEntry>;

const breathe = () => new Promise((r) => setTimeout(r, 5)); // low priority: let the 5 s poll run
const hasZstd = typeof (zlib as any).zstdDecompressSync === "function";

/** Read the unread tail of one JSONL (or a whole .jsonl.zst) and feed complete lines to `onLine`.
 *  Re-reads from 0 when the inode changed or the file shrank. Returns bytes read. A promise `onLine`
 *  returns is awaited before the next line (readCodex loads a fork's parent that way). */
export async function scanFile(path: string, cursor: Cursor, onLine: (line: string, e: CursorEntry) => void | Promise<void>): Promise<number> {
  const st = await stat(path);
  const prev = cursor[path];
  const same = prev && prev.ino === st.ino && st.size >= prev.offset;
  const entry: CursorEntry = same ? prev : { ino: st.ino, offset: 0, ...(prev?.cx ? { cx: { sid: prev.cx.sid } } : {}) };
  if (path.endsWith(".zst")) {
    if (same && prev.offset === st.size) return 0;
    const text = (zlib as any).zstdDecompressSync(await readFile(path)).toString("utf8") as string;
    entry.offset = 0;
    for (const line of text.split("\n")) if (line) { const wait = onLine(line, entry); if (wait) await wait; }
    entry.offset = st.size;
    cursor[path] = entry;
    return st.size;
  }
  if (entry.offset >= st.size) { cursor[path] = entry; return 0; }
  let carry: Buffer = Buffer.alloc(0);
  let consumed = entry.offset;
  const stream = createReadStream(path, { start: entry.offset, end: st.size - 1, highWaterMark: CHUNK });
  for await (const chunk of stream as AsyncIterable<Buffer>) {
    const buf: Buffer = carry.length ? Buffer.concat([carry, chunk]) : chunk;
    const nl = buf.lastIndexOf(10);
    if (nl < 0) { carry = buf; continue; }
    for (const line of buf.subarray(0, nl).toString("utf8").split("\n")) if (line) { const wait = onLine(line, entry); if (wait) await wait; }
    consumed += nl + 1;
    carry = buf.subarray(nl + 1);
    await breathe();
  }
  entry.offset = consumed; // a trailing partial line waits for the next scan
  cursor[path] = entry;
  return st.size - (prev && same ? prev.offset : 0);
}

async function listFiles(dir: string, match: (name: string) => boolean): Promise<string[]> {
  try {
    const names = (await readdir(dir, { recursive: true })) as string[];
    return names.filter(match).map((n) => `${dir}/${n}`);
  } catch { return []; }
}

// --- read-only SQLite (bun:sqlite or node:sqlite, whichever runtime we are) ----------------------

interface RoDb { all(sql: string, ...params: unknown[]): any[]; close(): void }

export async function openReadOnly(path: string): Promise<RoDb | null> {
  if (!existsSync(path)) return null;
  const isBun = typeof (globalThis as any).Bun !== "undefined";
  const spec = isBun ? "bun:sqlite" : "node:sqlite"; // computed: keep the bundler from resolving it
  let mod: any;
  try { mod = await import(spec); } catch { return null; }
  const wrap = (db: any, cleanup = () => {}): RoDb => {
    db.prepare("select 1").all();
    return { all: (sql, ...params) => db.prepare(sql).all(...params), close: () => { try { db.close(); } finally { cleanup(); } } };
  };
  // immutable=1 skips the WAL: with a `-wal` next to the db (the app is running) it reads a stale
  // snapshot as if complete, so it is only a fallback for a WAL-free db. Plain ro sees the WAL rows.
  const wal = existsSync(`${path}-wal`);
  for (const opt of wal ? ["mode=ro"] : ["mode=ro", "immutable=1"]) {
    try {
      return wrap(isBun
        ? new mod.Database(`file:${path}?${opt}`, { readonly: true })
        : new mod.DatabaseSync(new URL(`file://${path}?${opt}`), { readOnly: true }));
    } catch { /* try the next open mode */ }
  }
  if (!wal) return null;
  // ro cannot open a WAL db it cannot build a -shm for (no -shm, or a read-only dir — Antigravity's dbs
  // often sit like that). Read a private copy of db + -wal instead, deleted on close. No -shm is copied:
  // as the only connection, SQLite rebuilds the wal-index from the -wal anyway.
  let tmp = "";
  const drop = () => rmSync(tmp, { recursive: true, force: true });
  try {
    tmp = mkdtempSync(join(tmpdir(), "nomo-ro-"));
    const copy = join(tmp, "db.sqlite");
    copyFileSync(path, copy);
    copyFileSync(`${path}-wal`, `${copy}-wal`);
    return wrap(isBun ? new mod.Database(copy) : new mod.DatabaseSync(copy), drop);
  } catch { if (tmp) drop(); return null; }
}

// --- per-agent readers -------------------------------------------------------------------------

/** claude: every Claude Code projects dir (missing ones are skipped by the reader). */
export interface Roots { claude: string[]; codex: string; opencode: string; devin?: string; antigravity?: string /* ~/.gemini */ }

/** How far below local-agent-mode-sessions a transcript dir can sit: `<uuid>/<uuid>/local_*` holds the
 *  `.claude/projects`. Nothing deeper is listed. */
const AGENT_MODE_DEPTH = 3;

/** Claude Desktop's agent-mode transcript dirs (`.claude/projects`) under `root`. Walked async, through
 *  real directories only — a link is never followed — and at most AGENT_MODE_DEPTH levels down, so a
 *  planted link loop or a deep tree can neither stall the helper's event loop nor walk forever. */
async function agentModeRoots(root: string): Promise<string[]> {
  const found: string[] = [];
  const isDir = async (path: string): Promise<boolean> => (await lstat(path).catch(() => null))?.isDirectory() === true;
  const walk = async (dir: string, depth: number): Promise<void> => {
    if (depth > 0 && await isDir(`${dir}/.claude/projects`) && await isDir(`${dir}/.claude`)) { found.push(`${dir}/.claude/projects`); return; }
    if (depth === AGENT_MODE_DEPTH) return;
    let entries: Dirent[];
    try { entries = await readdir(dir, { withFileTypes: true }); } catch { return; }
    for (const e of entries) if (e.isDirectory() && e.name !== ".claude") await walk(`${dir}/${e.name}`, depth + 1);
  };
  await walk(root, 0);
  return found;
}

/** ~/.claude, ~/.config/claude, each CLAUDE_CONFIG_DIR entry (comma-separated, a second account) — all
 *  `<dir>/projects` — plus Claude Desktop's agent-mode transcripts (agentModeRoots). The same file reached
 *  twice (a symlink, a repeated dir) is read once. */
export async function claudeRoots(env = process.env): Promise<string[]> {
  const home = env.HOME;
  const dirs = [`${home}/.claude`, `${home}/.config/claude`, ...(env.CLAUDE_CONFIG_DIR ?? "").split(",").map((d) => d.trim()).filter(Boolean)]
    .map((d) => `${d.replace(/\/+$/, "")}/projects`);
  dirs.push(...await agentModeRoots(`${home}/Library/Application Support/Claude/local-agent-mode-sessions`));
  const unique = [...new Set(dirs)];
  const present = await Promise.all(unique.map((d) => stat(d).then(() => true, () => false)));
  return unique.filter((_, i) => present[i]);
}

export const defaultRoots = async (): Promise<Roots> => ({
  claude: await claudeRoots(),
  codex: codexHome(),
  opencode: `${process.env.XDG_DATA_HOME || `${process.env.HOME}/.local/share`}/opencode/opencode.db`,
  devin: `${process.env.XDG_DATA_HOME || `${process.env.HOME}/.local/share`}/devin/cli/sessions.db`,
  antigravity: `${process.env.HOME}/.gemini`,
});

type Sink = (ev: ActivityEvent) => void;
type Progress = (bytes: number) => Promise<void>;

async function readClaude(roots: string[], cursor: Cursor, sink: Sink, progress: Progress, seen: Set<string>): Promise<void> {
  const real = new Set<string>();
  for (const root of roots) {
    for (const f of await listFiles(root, (n) => n.endsWith(".jsonl"))) {
      try {
        const rp = await realpath(f);
        if (real.has(rp)) continue; // reached through another root
        real.add(rp);
        seen.add(f);
        await progress(await scanFile(f, cursor, (line) => { const ev = parseClaudeLine(line); if (ev) sink(ev); }));
      } catch { /* unreadable file: skip */ }
    }
  }
}

/** A fork's parent rollout is read at most this far (decompressed); past it the fork counts in full. Real
 *  rollouts are a few MB: this only bounds a corrupt or hostile `.zst`. */
export const FORK_PARENT_MAX_BYTES = 256 * 1024 * 1024;

/** The codexTokenKey set of one rollout (`.jsonl` or `.jsonl.zst`), STREAMED — never the whole file in
 *  memory, never more than `maxBytes` of (decompressed) text — or null when it can't be read in full. */
export async function readForkKeys(path: string, maxBytes = FORK_PARENT_MAX_BYTES): Promise<Set<string> | null> {
  const zst = path.endsWith(".zst");
  if (zst && typeof (zlib as any).createZstdDecompress !== "function") return null;
  const source = createReadStream(path);
  const stream: NodeJS.ReadableStream = zst ? pipeline(source, (zlib as any).createZstdDecompress(), () => {}) : source;
  const keys = new Set<string>();
  const take = (line: string): void => {
    if (!line.includes('"token_count"')) return;
    try { const o = JSON.parse(line); if (o?.payload?.type === "token_count" && o.payload.info) keys.add(codexTokenKey(o.payload.info)); } catch { /* skip */ }
  };
  let total = 0;
  let carry: Buffer = Buffer.alloc(0);
  try {
    for await (const chunk of stream as AsyncIterable<Buffer>) {
      total += chunk.length;
      if (total > maxBytes) return null; // leaving the loop destroys the stream (and the decompressor)
      const buf: Buffer = carry.length ? Buffer.concat([carry, chunk]) : chunk;
      const nl = buf.lastIndexOf(10);
      if (nl < 0) { carry = buf; continue; }
      for (const line of buf.subarray(0, nl).toString("utf8").split("\n")) take(line);
      carry = buf.subarray(nl + 1);
    }
    take(carry.toString("utf8"));
    return keys;
  } catch {
    return null;
  } finally {
    source.destroy();
  }
}

const UUID_RE = /([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\.jsonl(\.zst)?$/;

async function readCodex(home: string, cursor: Cursor, sink: Sink, progress: Progress, seen: Set<string>, sinceMs: number, days: State): Promise<void> {
  const readable = (n: string) => /rollout-.*\.jsonl$/.test(n) || (hasZstd && /rollout-.*\.jsonl\.zst$/.test(n));
  const files = [...await listFiles(`${home}/sessions`, readable), ...await listFiles(`${home}/archived_sessions`, readable)];
  const byId = new Map<string, string>();
  for (const f of files) { const id = f.match(UUID_RE)?.[1]; if (id) byId.set(id, f); }
  // Parent key sets, read only when a fork is met (rare) and once per scan, streamed (readForkKeys).
  // parseCodexLine asks synchronously, so a parent is loaded BEFORE the lines that need it: a fork names
  // its parent on its first line (session_meta), and a mid-file resume already knows it from the cursor.
  const parents = new Map<string, Set<string> | null>();
  const loadParent = async (id: string): Promise<void> => {
    if (parents.has(id)) return;
    const f = byId.get(id);
    parents.set(id, f ? await readForkKeys(f) : null);
  };
  const forkKeys = (id: string) => parents.get(id) ?? null;
  for (const f of files) {
    seen.add(f);
    const sid = f.match(UUID_RE)?.[1] ?? f;
    try {
      const known = cursor[f]?.cx?.fork;
      if (known) await loadParent(known);
      await progress(await scanFile(f, cursor, (line, e) => {
        e.cx ??= { sid };
        const ev = parseCodexLine(line, e.cx, forkKeys);
        if (ev) sink(ev);
        if (e.cx.fork && !parents.has(e.cx.fork)) return loadParent(e.cx.fork);
      }));
    } catch { /* skip */ }
  }
  // BACKFILL for threads whose rollout we cannot read (deleted, or .zst on a runtime without zstd):
  // one token event per thread (tokens_used is a lifetime total, filed under input — the only split
  // the table keeps) plus its turns (cx:t ids, shared with the rollout path, so dedupe covers them).
  // A rollout read EARLIER and unreadable now (Codex compresses it to .zst when the thread closes — a
  // runtime without zstd can't read that — or it was moved/deleted) already counted its tokens under
  // cx:u ids. tokens_used equals the rollout's last total_token_usage.total_tokens, so a hot row holding
  // `cx:u:<id>:<tokens_used>` means it is counted: skip the token event.
  // ponytail: a rollout read only PART-way before it became unreadable still double-counts that part;
  // fix by persisting the last cumulative total per thread if old-node users report inflated Codex tokens.
  const counted = (t: any) => {
    const u = h12(`cx:u:${t.id}:${t.tokens_used}`);
    for (const r of days.rows.values()) if (r.a === "codex" && r.k?.has(u)) return true;
    return false;
  };
  const state = await openReadOnly(`${home}/state_5.sqlite`);
  if (!state) return;
  try {
    const orphans = new Map<string, any>();
    for (const t of state.all("select id, rollout_path, created_at, tokens_used, model, source from threads where created_at >= ?", Math.floor(sinceMs / 1000))) {
      const p = String(t.rollout_path ?? "");
      const base = p.replace(/\.zst$/, "");
      if ((existsSync(base)) || (hasZstd && existsSync(`${base}.zst`))) continue;
      orphans.set(t.id, t);
      if (counted(t)) continue;
      const sub = String(t.source ?? "").includes("subagent");
      sink({
        ts: Number(t.created_at) * 1000, agent: "codex", sessionId: sub ? "" : t.id, kind: "assistant", id: `cx:th:${t.id}`,
        model: t.model ?? undefined, tokens: { i: num(t.tokens_used), o: 0, cw: 0, cr: 0 },
      });
    }
    if (orphans.size === 0) return;
    const hist = await openReadOnly(`${home}/thread_history_1.sqlite`);
    if (!hist) return;
    try {
      for (const r of hist.all("select thread_id, turn_id, started_at from thread_turns where started_at >= ?", Math.floor(sinceMs / 1000))) {
        const t = orphans.get(r.thread_id);
        if (!t || String(t.source ?? "").includes("subagent")) continue;
        sink({ ts: Number(r.started_at) * 1000, agent: "codex", sessionId: t.id, kind: "turn", id: `cx:t:${r.turn_id}` });
      }
    } finally { hist.close(); }
  } finally { state.close(); }
}

// ponytail: OpenCode's pre-SQLite storage/message/*.json history is skipped (migrated into the db).
// OpenCode 2.4+ writes messages to session_message (role in the `type` column, model at data.model.id;
// sessions in session_v2), older builds to message (data.role, data.modelID; sessions in session). A db
// can hold both, with many messages in both under the same id: same `oc:` id, so they count once.
async function readOpenCode(dbPath: string, sink: Sink, sinceMs: number): Promise<void> {
  const db = await openReadOnly(dbPath);
  if (!db) return;
  const fold = (rows: any[], v2: boolean) => {
    for (const r of rows) {
      let o: any;
      try { o = JSON.parse(r.data); } catch { continue; }
      const role = v2 ? r.type : o?.role;
      const sessionId = r.parent_id ?? r.session_id;
      const ts = Number(r.time_created);
      if (role === "user" && !r.parent_id) sink({ ts, agent: "opencode", sessionId, kind: "turn", id: `oc:${r.id}` });
      else if (role === "assistant" && o?.time?.completed && o.tokens) {
        const k = o.tokens;
        const model = v2 ? o.model?.id : o.modelID;
        sink({
          ts, agent: "opencode", sessionId, kind: "assistant", id: `oc:${r.id}`,
          model: typeof model === "string" ? model : undefined,
          tokens: { i: num(k.input), o: num(k.output), cw: num(k.cache?.write), cr: num(k.cache?.read), ...(num(k.reasoning) ? { r: num(k.reasoning) } : {}) },
        });
      }
    }
  };
  try {
    // Each table on its own: a build may lack either one.
    try { fold(db.all("select m.id, m.session_id, m.time_created, m.data, s.parent_id from message m left join session s on s.id = m.session_id where m.time_created >= ?", sinceMs), false); } catch { /* no legacy table */ }
    try { fold(db.all("select m.id, m.session_id, m.time_created, m.type, m.data, s.parent_id from session_message m left join session_v2 s on s.id = m.session_id where m.time_created >= ? and m.type in ('user', 'assistant')", sinceMs), true); } catch { /* before OpenCode 2.4 */ }
  } finally { db.close(); }
}

/** Scan every agent into `state`, updating `cursor`. `checkpoint` is awaited every SAVE_EVERY_BYTES so
 *  a long first backfill keeps its progress if the watchdog exits mid-way. */
export async function scanAll(state: State, cursor: Cursor, roots: Roots, now: number, checkpoint: () => Promise<void> = async () => {}): Promise<void> {
  const sink: Sink = (ev) => { addEvent(state, ev); };
  let sinceSave = 0;
  const progress: Progress = async (n) => {
    sinceSave += n;
    if (sinceSave >= SAVE_EVERY_BYTES) { sinceSave = 0; await checkpoint(); }
  };
  // SQLite readers re-query only the hot window once an agent has rows (frozen days ignore events anyway).
  const since = (a: ActivityAgent) => ([...state.rows.values()].some((r) => r.a === a) ? now - HOT_DAYS * 86_400_000 : 0);
  const seen = new Set<string>();
  try { await readClaude(roots.claude, cursor, sink, progress, seen); } catch { /* skip agent */ }
  try { await readCodex(roots.codex, cursor, sink, progress, seen, since("codex"), state); } catch { /* skip agent */ }
  try { await readOpenCode(roots.opencode, sink, since("opencode")); } catch { /* skip agent */ }
  if (roots.devin) try { await readDevin(roots.devin, sink, since("devin")); } catch { /* skip agent */ }
  if (roots.antigravity) try { await readAntigravity(roots.antigravity, cursor, sink, seen, openReadOnly); } catch { /* skip agent */ }
  for (const p of Object.keys(cursor)) if (!seen.has(p)) delete cursor[p];
}

// --- cycle + upload ----------------------------------------------------------------------------

export function payloadHash(payload: ReturnType<typeof buildPayload>): string {
  return createHash("sha1").update(JSON.stringify(payload.days)).digest("hex");
}

/** Seal + POST the payload when rows changed and the last upload is ≥6 h old — or right away when the
 *  last upload went to a different pairing (a re-pair: the new pairing has no blob yet). After a plugin
 *  update (last upload by another version) the 6 h wait is skipped once, so rows the new version just
 *  started counting go up now; unchanged rows still skip. Unchanged rows are re-sent every
 *  REFRESH_EVERY_MS so the relay copy never expires. `force` (reset only) skips both gates for this one
 *  call; no rows still sends nothing. Never throws. */
export async function maybeUpload(state: State, config: Config, now: number, fetchFn: typeof fetch = fetch, mid?: string, force = false): Promise<boolean> {
  const due = force || config.pairingId !== state.lastPairing;
  const timeDue = due || state.lastVersion !== PLUGIN_VERSION || now - state.lastUpload >= UPLOAD_EVERY_MS;
  if (state.rows.size === 0 || !timeDue) return false;
  const payload = buildPayload(state, now, mid);
  const hash = payloadHash(payload);
  if (!due && hash === state.lastHash && now - state.lastUpload < REFRESH_EVERY_MS) return false;
  try {
    const blob = await encryptBlob(config.e2eKey, payload);
    const res = await fetchFn(`${config.url}/v1/cc/full`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-cc-pairing": config.pairingId, "x-cc-auth": config.pcSecret, "x-cc-version": PLUGIN_VERSION,
      },
      body: JSON.stringify({ v: 2, sessionId: "activity", what: "activity", blob }),
      signal: AbortSignal.timeout(15_000),
    });
    if (!res.ok) return false;
    state.lastUpload = now;
    state.lastHash = hash;
    state.lastPairing = config.pairingId;
    state.lastVersion = PLUGIN_VERSION;
    return true;
  } catch { return false; }
}

export interface CycleDeps {
  config?: Config | null; roots?: Roots; daysPath?: string; cursorPath?: string; now?: () => number; fetchFn?: typeof fetch;
  /** false = upload the rows already on disk, no history scan (the re-pair fast path). */
  scan?: boolean;
  /** Defaults to `machine-id` next to daysPath. */
  midPath?: string;
  /** Upload even inside the 6 h gate / with unchanged rows (`reset`). The watchdog never sets it. */
  force?: boolean;
}

/** What one cycle did: sent, nothing to send (no rows), not sent (gated, or the POST failed), unpaired. */
export type ActivityOutcome = "sent" | "empty" | "not-sent" | "unpaired";

export async function runActivityCycle(deps: CycleDeps = {}): Promise<ActivityOutcome> {
  const config = deps.config !== undefined ? deps.config : await loadConfig();
  if (!config) return "unpaired"; // only when paired
  const daysPath = deps.daysPath ?? ACTIVITY_DAYS_PATH;
  const cursorPath = deps.cursorPath ?? ACTIVITY_CURSOR_PATH;
  const now = deps.now ?? Date.now;
  const state = parseState(await readFile(daysPath, "utf8").catch(() => ""));
  let cursor: Cursor = {};
  try { cursor = JSON.parse(await readFile(cursorPath, "utf8")) ?? {}; } catch { /* fresh */ }
  // Rows BEFORE cursor: a crash between the two leaves the cursor behind, and dedupe absorbs the re-read.
  const save = async () => {
    await atomicWrite(daysPath, serializeState(state), 0o600);
    await atomicWrite(cursorPath, JSON.stringify(cursor), 0o600);
  };
  const scan = deps.scan !== false;
  if (scan) {
    await scanAll(state, cursor, deps.roots ?? await defaultRoots(), now(), save);
    freeze(state, now());
  }
  const mid = await loadMachineId(deps.midPath ?? `${dirname(daysPath)}/machine-id`).catch(() => undefined);
  const sent = await maybeUpload(state, config, now(), deps.fetchFn, mid, deps.force);
  if (scan || sent) await save();
  return sent ? "sent" : state.rows.size === 0 ? "empty" : "not-sent";
}

/** Watchdog hook: run now, then hourly; overlapping runs are skipped. A once-a-minute tick reads only
 *  config.json and, when the pairing changed since the last run (a re-pair under a live watchdog —
 *  `pair` does not restart a same-build daemon), uploads the rows already on disk without rescanning.
 *  Returns the stopper. */
export function startActivityLoop(load = loadConfig, cycle: (deps: CycleDeps) => Promise<unknown> = runActivityCycle): () => void {
  let busy = false;
  let seen: string | undefined; // pairingId the last run saw ("" = unpaired); undefined until the first run
  const run = (deps: CycleDeps) => {
    if (busy) return;
    busy = true;
    // seen is set even when the run fails: the tick stays armed, and a failed pairing waits for the hourly kick.
    void cycle(deps).catch(() => {}).finally(() => { seen = deps.config?.pairingId ?? ""; busy = false; });
  };
  const kick = async () => { if (!busy) run({ config: await load() }); };
  const tick = async () => {
    if (busy || seen === undefined) return;
    const config = await load();
    // First pairing (seen "") needs the scan anyway; a re-pair just re-sends the rows on disk.
    if (config && config.pairingId !== seen) run({ config, scan: seen === "" });
  };
  // NOMO_TIME_SCALE (test seam) shortens both intervals; the 6 h / 7 d upload gates are not scaled.
  const timers = [setInterval(() => void kick(), scaled(HOUR_MS, timeScale())), setInterval(() => void tick(), scaled(60_000, timeScale()))];
  for (const t of timers) (t as unknown as { unref?: () => void }).unref?.();
  void kick();
  return () => timers.forEach(clearInterval);
}
