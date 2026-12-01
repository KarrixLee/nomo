import { createRequire } from "node:module";
var __require = /* @__PURE__ */ createRequire(import.meta.url);

// src/entries/reset.ts
import { execFileSync as execFileSync2 } from "node:child_process";
import { readdir as readdir5, readFile as readFile4, unlink as unlink3 } from "node:fs/promises";
import { basename as basename2, dirname as dirname3 } from "node:path";

// src/core/activity.ts
import { createHash as createHash2, randomUUID } from "node:crypto";
import { copyFileSync, createReadStream, existsSync as existsSync3, mkdtempSync, rmSync as rmSync2 } from "node:fs";
import { lstat, readdir as readdir3, readFile as readFile2, realpath, stat as stat3 } from "node:fs/promises";
import { pipeline } from "node:stream";
import { tmpdir } from "node:os";
import { dirname as dirname2, join as join2 } from "node:path";
import * as zlib from "node:zlib";

// src/core/activity-antigravity.ts
import { readdir, stat } from "node:fs/promises";
function varint(b, p) {
  let v = 0;
  let m = 1;
  for (let i = 0;i < 10; i++) {
    if (p >= b.length)
      throw new Error("truncated varint");
    const x = b[p++];
    v += (x & 127) * m;
    if (!(x & 128))
      return [v, p];
    m *= 128;
  }
  throw new Error("varint too long");
}
function decode(b) {
  const out = [];
  let p = 0;
  while (p < b.length) {
    let tag;
    [tag, p] = varint(b, p);
    const n = Math.floor(tag / 8);
    const w = tag % 8;
    if (n === 0)
      throw new Error("field 0");
    if (w === 0) {
      let v;
      [v, p] = varint(b, p);
      out.push([n, v]);
    } else if (w === 2) {
      let len;
      [len, p] = varint(b, p);
      if (p + len > b.length)
        throw new Error("truncated bytes");
      out.push([n, b.subarray(p, p + len)]);
      p += len;
    } else if (w === 1 || w === 5) {
      p += w === 1 ? 8 : 4;
      if (p > b.length)
        throw new Error("truncated fixed");
    } else
      throw new Error(`wire type ${w}`);
  }
  return out;
}
var bytes = (f, n) => f.find((x) => x[0] === n && x[1] instanceof Uint8Array)?.[1];
var int = (f, n) => {
  for (let i = f.length - 1;i >= 0; i--)
    if (f[i][0] === n && typeof f[i][1] === "number")
      return f[i][1];
  return 0;
};
var text = (f, n) => {
  const b = bytes(f, n);
  return b ? new TextDecoder().decode(b).trim() || undefined : undefined;
};
var asBytes = (x) => x instanceof Uint8Array ? x : x ? new Uint8Array(x) : undefined;
function tsMs(b) {
  if (!b)
    return;
  const f = decode(b);
  const s = int(f, 1);
  return s > 0 ? s * 1000 + Math.floor(Math.min(int(f, 2), 999999999) / 1e6) : undefined;
}
var PLACEHOLDERS = {
  318: "gemini-3.8-flash-high",
  319: "gemini-3.8-flash-medium",
  320: "gemini-3.8-flash-low",
  298: "gemini-3.7-flash-high",
  299: "gemini-3.7-flash-medium",
  300: "gemini-3.7-flash-low",
  71: "gemini-3.6-flash-high",
  72: "gemini-3.6-flash-medium",
  73: "gemini-3.6-flash-low",
  16: "gemini-3.1-pro",
  36: "gemini-3.1-pro",
  37: "gemini-3.1-pro",
  35: "claude-sonnet-4-6",
  26: "claude-opus-4-6"
};
function agModel(label, enumId) {
  if (label)
    return label.toLowerCase().replace(/[()]/g, " ").trim().split(/\s+/).join("-");
  if (enumId >= 1000)
    return PLACEHOLDERS[enumId - 1000] ?? `model_placeholder_m${enumId - 1000}`;
  return enumId > 0 ? `antigravity-model-${enumId}` : undefined;
}
function readAntigravityDb(db, uuid, sink) {
  const stepTs = new Map;
  for (const r of db.all("select idx, step_type, metadata from steps")) {
    try {
      const t = tsMs(bytes(decode(asBytes(r.metadata) ?? new Uint8Array), 1));
      if (t === undefined)
        continue;
      stepTs.set(Number(r.idx), t);
      if (Number(r.step_type) === 14)
        sink({ ts: t, agent: "antigravity", sessionId: uuid, kind: "turn", id: `ag:t:${uuid}:${r.idx}` });
    } catch {}
  }
  let trajTs;
  try {
    for (const r of db.all("select data from trajectory_metadata_blob")) {
      trajTs ??= tsMs(bytes(decode(asBytes(r.data)), 2));
    }
  } catch {}
  for (const r of db.all("select idx, data from gen_metadata")) {
    try {
      const root = decode(asBytes(r.data));
      const cm = decode(bytes(root, 1));
      const usage = bytes(cm, 4);
      if (!usage)
        continue;
      const u = decode(usage);
      const r9 = int(u, 9);
      const has10 = u.some((x) => x[0] === 10);
      const tokens = { i: int(u, 2), o: has10 ? int(u, 10) : Math.max(0, int(u, 3) - r9), cw: int(u, 4), cr: int(u, 5), ...r9 ? { r: r9 } : {} };
      if (!tokens.i && !tokens.o && !tokens.cw && !tokens.cr && !r9)
        continue;
      let ts;
      const gi = bytes(cm, 9);
      if (gi)
        ts = tsMs(bytes(decode(gi), 4));
      if (ts === undefined) {
        for (const [n, v] of root) {
          if (n !== 2)
            continue;
          const idxs = [];
          if (typeof v === "number")
            idxs.push(v);
          else
            for (let p = 0, x;p < v.length; ) {
              [x, p] = varint(v, p);
              idxs.push(x);
            }
          for (const i of idxs) {
            const t = stepTs.get(i);
            if (t !== undefined && (ts === undefined || t < ts))
              ts = t;
          }
        }
      }
      ts ??= trajTs;
      if (ts === undefined)
        continue;
      sink({ ts, agent: "antigravity", sessionId: uuid, kind: "assistant", id: `ag:${uuid}:${r.idx}`, model: agModel(text(cm, 21), int(u, 1)), tokens });
    } catch {}
  }
}
var AG_APPS = ["antigravity", "antigravity-cli", "antigravity-ide"];
var UUID_DB = /^([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\.db$/;
async function readAntigravity(gemini, cursor, sink, seen, open) {
  for (const app of AG_APPS) {
    const dir = `${gemini}/${app}/conversations`;
    const names = await readdir(dir).catch(() => []);
    for (const name of names) {
      const uuid = name.match(UUID_DB)?.[1];
      if (!uuid)
        continue;
      const path = `${dir}/${name}`;
      seen.add(path);
      try {
        const st = await stat(path);
        const wal = await stat(`${path}-wal`).catch(() => null);
        const fp = `${st.size}:${st.mtimeMs}:${wal?.size ?? 0}:${wal?.mtimeMs ?? 0}`;
        const prev = cursor[path];
        if (prev?.fp === fp)
          continue;
        const db = await open(path);
        if (!db)
          continue;
        try {
          readAntigravityDb(db, uuid, sink);
        } finally {
          db.close();
        }
        cursor[path] = { ino: st.ino, offset: 0, fp };
      } catch {}
    }
  }
}

// src/core/activity-devin.ts
var num = (x) => typeof x === "number" && Number.isFinite(x) && x > 0 ? x : 0;
var j = (path) => `json_extract(n.chat_message, '$.${path}')`;
var SQL = `select n.row_id, n.session_id, n.created_at, s.model as sm,
  ${j("role")} as role, ${j("message_id")} as mid, ${j("metadata.is_user_input")} as inp,
  ${j("metadata.request_id")} as req, ${j("metadata.generation_model")} as gm,
  ${j("metadata.started_generation_at")} as sg, ${j("metadata.created_at")} as ca,
  ${j("metadata.metrics.input_tokens")} as i, ${j("metadata.metrics.output_tokens")} as o,
  ${j("metadata.metrics.cache_read_tokens")} as cr, ${j("metadata.metrics.cache_creation_tokens")} as cw
from message_nodes n join sessions s on s.id = n.session_id
where s.hidden = 0 and n.created_at >= ?
  and (case when json_valid(n.chat_message) then ${j("role")} end) in ('user', 'assistant')
order by n.row_id`;
async function readDevin(dbPath, sink, sinceMs) {
  const db = await openReadOnly(dbPath);
  if (!db)
    return;
  let rows;
  try {
    rows = db.all(SQL, Math.floor(sinceMs / 1000));
  } catch {
    return;
  } finally {
    db.close();
  }
  const seen = new Set;
  for (const r of rows) {
    const sessionId = String(r.session_id);
    if (r.role === "user") {
      if (r.inp !== 1)
        continue;
      const id = `dv:u:${r.mid ?? `${sessionId}:${r.row_id}`}`;
      if (seen.has(id))
        continue;
      seen.add(id);
      sink({ ts: Number(r.created_at) * 1000, agent: "devin", sessionId, kind: "turn", id });
      continue;
    }
    if (typeof r.req !== "string" || !r.req || r.i == null && r.o == null)
      continue;
    const id = `dv:${r.req}`;
    if (seen.has(id))
      continue;
    const ts = Date.parse(r.sg ?? "") || Date.parse(r.ca ?? "");
    if (!Number.isFinite(ts))
      continue;
    seen.add(id);
    const model = typeof r.gm === "string" && r.gm ? r.gm : typeof r.sm === "string" && r.sm && r.sm !== "adaptive" ? r.sm : undefined;
    sink({
      ts,
      agent: "devin",
      sessionId,
      kind: "assistant",
      id,
      model,
      tokens: { i: num(r.i), o: num(r.o), cw: num(r.cw), cr: num(r.cr) }
    });
  }
}

// src/core/crypto.ts
var textEncoder = new TextEncoder;
var textDecoder = new TextDecoder;
var HKDF_INFO = textEncoder.encode("nomo-cc-e2e-v1");
var RATCHET_INFO_PREFIX = "nomo-cc-ratchet-v1|";
var LAN_INFO_PREFIX = "nomo-lan-v1|";
var ECDH_P256 = { name: "ECDH", namedCurve: "P-256" };
function bytesToBase64(bytes) {
  let binary = "";
  for (const b of bytes)
    binary += String.fromCharCode(b);
  return btoa(binary);
}
function base64ToBytes(b64) {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0;i < binary.length; i++)
    bytes[i] = binary.charCodeAt(i);
  return bytes;
}
function b64url(bytes) {
  return bytesToBase64(bytes).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}
function fromB64url(s) {
  const standard = s.replace(/-/g, "+").replace(/_/g, "/");
  const padded = standard + "=".repeat((4 - standard.length % 4) % 4);
  return base64ToBytes(padded);
}
async function deriveE2EKey(qrSecret, phoneNonce) {
  const ikm = await crypto.subtle.importKey("raw", qrSecret, "HKDF", false, ["deriveBits"]);
  const bits = await crypto.subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt: phoneNonce, info: HKDF_INFO }, ikm, 256);
  return new Uint8Array(bits);
}
async function deriveLanKey(e2eKey, pairingId) {
  const ikm = await crypto.subtle.importKey("raw", e2eKey, "HKDF", false, ["deriveBits"]);
  const bits = await crypto.subtle.deriveBits({
    name: "HKDF",
    hash: "SHA-256",
    salt: new Uint8Array(0),
    info: textEncoder.encode(LAN_INFO_PREFIX + pairingId)
  }, ikm, 256);
  return new Uint8Array(bits);
}
async function generateEphemeralKeyPair() {
  const kp = await crypto.subtle.generateKey(ECDH_P256, true, ["deriveBits"]);
  const privPkcs8 = new Uint8Array(await crypto.subtle.exportKey("pkcs8", kp.privateKey));
  const pubRaw = new Uint8Array(await crypto.subtle.exportKey("raw", kp.publicKey));
  return { privPkcs8, pubRaw };
}
async function deriveRatchetKey(ownPrivPkcs8, otherPubRaw, k0, pairingId) {
  const priv = await crypto.subtle.importKey("pkcs8", ownPrivPkcs8, ECDH_P256, false, ["deriveBits"]);
  const pub = await crypto.subtle.importKey("raw", otherPubRaw, ECDH_P256, false, []);
  const z = new Uint8Array(await crypto.subtle.deriveBits({ name: "ECDH", public: pub }, priv, 256));
  const zKey = await crypto.subtle.importKey("raw", z, "HKDF", false, ["deriveBits"]);
  const info = textEncoder.encode(RATCHET_INFO_PREFIX + pairingId);
  const bits = await crypto.subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt: k0, info }, zKey, 256);
  return new Uint8Array(bits);
}
async function sealCombined(key, plaintext, iv) {
  const cryptoKey = await crypto.subtle.importKey("raw", key, "AES-GCM", false, ["encrypt"]);
  const data = textEncoder.encode(JSON.stringify(plaintext));
  const ciphertext = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, cryptoKey, data);
  const combined = new Uint8Array(iv.length + ciphertext.byteLength);
  combined.set(iv, 0);
  combined.set(new Uint8Array(ciphertext), iv.length);
  return combined;
}
async function encryptBlob(key, plaintext) {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  return bytesToBase64(await sealCombined(key, plaintext, iv));
}
async function decryptBlob(key, blob) {
  const combined = base64ToBytes(blob);
  const iv = combined.slice(0, 12);
  const ciphertext = combined.slice(12);
  const cryptoKey = await crypto.subtle.importKey("raw", key, "AES-GCM", false, ["decrypt"]);
  const plaintext = await crypto.subtle.decrypt({ name: "AES-GCM", iv }, cryptoKey, ciphertext);
  return JSON.parse(textDecoder.decode(plaintext));
}
async function sha256Hex(s) {
  const digest = await crypto.subtle.digest("SHA-256", textEncoder.encode(s));
  return Array.from(new Uint8Array(digest)).map((b) => b.toString(16).padStart(2, "0")).join("");
}

// src/core/test-seams.ts
import { existsSync, rmSync, writeFileSync } from "node:fs";
import { hostname as osHostname } from "node:os";
function envMs(name, fallback, env = process.env) {
  const raw = env[name];
  if (raw === undefined || raw.trim() === "")
    return fallback;
  const n = Number(raw);
  return Number.isFinite(n) && n >= 0 ? n : fallback;
}
function holdScale(env = process.env) {
  const ms = envMs("NOMO_HOLD_POLL_MS", 3000, env);
  return ms > 0 ? ms / 3000 : 1;
}
function timeScale(env = process.env) {
  const raw = env.NOMO_TIME_SCALE;
  const n = raw === undefined || raw.trim() === "" ? NaN : Number(raw);
  return n > 0 && n <= 1 ? n : 1;
}
function scaled(ms, factor) {
  return factor === 1 ? ms : Math.max(1, Math.round(ms * factor));
}
function lowerOnlyMs(name, fallback, env = process.env) {
  return Math.min(envMs(name, fallback, env), fallback);
}
function platform(env = process.env) {
  return env.NOMO_TEST_PLATFORM?.trim() || process.platform;
}
var HOSTNAME_OVERRIDE = process.env.NOMO_TEST_HOSTNAME?.trim();
function hostname() {
  return HOSTNAME_OVERRIDE || osHostname();
}
async function writeGate(file = process.env.NOMO_TEST_WRITE_GATE) {
  if (!file)
    return;
  try {
    writeFileSync(file, "");
  } catch {
    return;
  }
  for (const until = Date.now() + 1e4;existsSync(file) && Date.now() < until; )
    await new Promise((r) => setTimeout(r, 20));
}
async function courierGate(point, dir = process.env.NOMO_TEST_COURIER_GATES) {
  return pauseAtGate(dir, point);
}
async function lanGate(point, dir = process.env.NOMO_TEST_LAN_GATES) {
  return pauseAtGate(dir, point);
}
async function pauseAtGate(dir, point) {
  const none = () => {};
  if (!dir || !existsSync(`${dir}/${point}`))
    return none;
  const marker = `${dir}/${point}.waiting`;
  try {
    writeFileSync(marker, "");
  } catch {
    return none;
  }
  for (const until = Date.now() + 1e4;existsSync(`${dir}/${point}`) && Date.now() < until; )
    await new Promise((r) => setTimeout(r, 10));
  return () => {
    try {
      rmSync(marker, { force: true });
    } catch {}
  };
}
function disabledServices(env = process.env) {
  return new Set((env.NOMO_NO_SERVICES ?? "").split(",").map((s) => s.trim().toLowerCase()).filter(Boolean));
}
function procTag(env = process.env) {
  const t = env.NOMO_TEST_PROC_TAG?.trim();
  return t ? t : undefined;
}
function tagScopedTable(table, tag) {
  if (tag === undefined)
    return table;
  const out = [];
  for (const line of table.split(`
`)) {
    const m = /^(\s*\d+\s+\S+\s+)(.*)$/.exec(line);
    if (m && m[2].startsWith(`${tag} `))
      out.push(m[1] + m[2].slice(tag.length + 1));
  }
  return out.join(`
`);
}
function untagCommand(command, tag) {
  return tag !== undefined && command.startsWith(`${tag} `) ? command.slice(tag.length + 1) : command;
}
function installTestClock(env = process.env, clock = Date) {
  const raw = env.NOMO_TEST_NOW_MS;
  if (raw === undefined || raw.trim() === "")
    return false;
  const start = Number(raw);
  if (!Number.isFinite(start) || start <= 0)
    return false;
  const realNow = clock.now.bind(clock);
  const offset = start - realNow();
  clock.now = () => realNow() + offset;
  return true;
}
function testUid(env = process.env) {
  const raw = env.NOMO_TEST_UID?.trim();
  if (!raw || !/^\d+$/.test(raw))
    return;
  return Number(raw);
}

// src/core/shared.ts
import { access, chmod, link, open, readdir as readdir2, readFile, rename, stat as stat2, mkdir, unlink, writeFile } from "node:fs/promises";
import { appendFileSync, existsSync as existsSync2, readFileSync, statSync, truncateSync } from "node:fs";
import { execFileSync, spawn } from "node:child_process";
import { basename, dirname, isAbsolute, join, resolve } from "node:path";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";
installTestClock();
var PLUGIN_VERSION = "2.5.4";
var DBG_BLOB_TEXT_MAX_CHARS = 200;
function debugToken(value) {
  if (value === "-")
    return "-";
  return value.toLowerCase().replace(/[^a-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "") || "na";
}
function formatPlanPickerDebug(input) {
  const value = `${debugToken(input.version ?? PLUGIN_VERSION)} ev:${debugToken(input.event)} cls:${debugToken(input.classifier)} mk:${input.marker ?? "0"} dq:${input.daemon ?? "na"}(${input.daemonDisposition ?? "na"}) ttl:${debugToken(input.ttl ?? "-")} by:${input.by}`;
  return Array.from(value).slice(0, DBG_BLOB_TEXT_MAX_CHARS).join("");
}
function formatDecisionHoldDebug(input) {
  const value = `${debugToken(input.version ?? PLUGIN_VERSION)} ev:hold req:${debugToken(input.requestId.slice(0, 8))} pid:${input.pid}`;
  return Array.from(value).slice(0, DBG_BLOB_TEXT_MAX_CHARS).join("");
}
var CODEX_BRIDGE_DOWN_MARKER = "cxbridge:down";
function appendCodexBridgeMarker(dbg, down) {
  if (typeof dbg !== "string" || dbg.length === 0)
    return dbg;
  const bare = dbg.split(` ${CODEX_BRIDGE_DOWN_MARKER}`).join("");
  if (!down)
    return bare;
  const next = `${bare} ${CODEX_BRIDGE_DOWN_MARKER}`;
  return Array.from(next).length <= DBG_BLOB_TEXT_MAX_CHARS ? next : bare;
}
var CC_DIR = process.env.NOMO_CC_DIR || `${process.env.HOME}/.config/cc-status`;
function stateFilePaths(dir) {
  return {
    config: `${dir}/config.json`,
    sessionsDir: `${dir}/sessions`,
    trace: `${dir}/session-trace.log`,
    watchdogPid: `${dir}/watchdog.pid`,
    lastSend: `${dir}/last-send`,
    sendFail: `${dir}/last-send-fail`,
    goneStrikes: `${dir}/gone-strikes`,
    noHold: `${dir}/no-hold`,
    freeMode: `${dir}/free-mode`,
    outboxDir: `${dir}/outbox`,
    lockDir: `${dir}/outbox-locks`
  };
}
var LIVE_STATE = stateFilePaths(CC_DIR);
var SESSION_TRACE_PATH = LIVE_STATE.trace;
var SESSION_TRACE_MAX_BYTES = 256 * 1024;
var sessionTraceRotated = false;
function traceSession(event, path = SESSION_TRACE_PATH) {
  try {
    if (!sessionTraceRotated) {
      sessionTraceRotated = true;
      try {
        if (statSync(path).size > SESSION_TRACE_MAX_BYTES)
          truncateSync(path, 0);
      } catch {}
    }
    appendFileSync(path, `${JSON.stringify({ ts: Date.now(), pid: process.pid, ...event })}
`, { mode: 384 });
  } catch {}
}
async function scrubTraceCommandLines(path = SESSION_TRACE_PATH) {
  try {
    const text = await readFile(path, "utf8");
    if (!text.includes('"ppid_command"'))
      return;
    const next = text.split(`
`).map((line) => {
      if (!line.includes('"ppid_command"'))
        return line;
      try {
        const event = JSON.parse(line);
        if (typeof event?.origin === "object" && event.origin !== null)
          event.origin = redactOrigin(event.origin);
        return JSON.stringify(event);
      } catch {
        return "";
      }
    }).filter((line, i, all) => line.length > 0 || i === all.length - 1).join(`
`);
    if (next !== text)
      await atomicWrite(path, next, 384);
  } catch {}
}
function tracePlanPickerDecision(sessionId, decision, path) {
  traceSession({
    event: "plan-picker",
    sessionId,
    source: decision.source,
    classifier: decision.classifier,
    marker: decision.marker,
    daemonQuery: decision.daemonQuery ?? "not-queried",
    daemonIgnored: decision.daemonIgnored ?? false,
    ttlFired: decision.ttlFired ?? false,
    settle: decision.settle ?? "none",
    correctionPosted: decision.correctionPosted ?? false,
    doneBy: decision.doneBy ?? null
  }, path);
}
var SESSIONS_DIR = LIVE_STATE.sessionsDir;
var WATCHDOG_PID_PATH = LIVE_STATE.watchdogPid;
var LAST_SEND_PATH = LIVE_STATE.lastSend;
var SEND_FAIL_PATH = LIVE_STATE.sendFail;
var GONE_STRIKES_PATH = LIVE_STATE.goneStrikes;
var GONE_STRIKE_LIMIT = 2;
var NO_HOLD_PATH = LIVE_STATE.noHold;
var FREE_MODE_PATH = LIVE_STATE.freeMode;
var FREE_MODE_TTL_MS = 15 * 60000;
async function isFreeMode(now = Date.now(), path = FREE_MODE_PATH) {
  return isFreeModeSync(now, path);
}
function isFreeModeSync(now = Date.now(), path = FREE_MODE_PATH) {
  try {
    const at = Number(readFileSync(path, "utf8").trim());
    return Number.isFinite(at) && at > 0 && now - at >= 0 && now - at < FREE_MODE_TTL_MS;
  } catch {
    return false;
  }
}
function lanBlockedByFreeMode(path = FREE_MODE_PATH) {
  try {
    statSync(path);
    return true;
  } catch (e) {
    return e?.code !== "ENOENT";
  }
}
function freeModePathBeside(configPath) {
  return join(dirname(configPath), "free-mode");
}
async function markFreeMode(path = FREE_MODE_PATH, now = Date.now()) {
  await atomicWrite(path, String(now)).catch(() => {});
}
async function clearFreeMode(path = FREE_MODE_PATH) {
  await unlink(path).catch(() => {});
}
function isNotProResponse(status, body) {
  return status === 403 && body.includes("entitlement suspended");
}
async function applyTierFromResponse(res, path = FREE_MODE_PATH) {
  if (res.ok)
    return clearFreeMode(path);
  if (res.status !== 403)
    return;
  try {
    if (isNotProResponse(res.status, await res.text()))
      await markFreeMode(path);
  } catch {}
}
var BLOB_FIT_CHARS = 3008;
function sealedBlobChars(plaintextBytes) {
  return Math.ceil((12 + plaintextBytes + 16) / 3) * 4;
}
var PLAN_BLOB_TEXT_MAX_CHARS = 1800;
var PLAN_BLOB_TRUNCATION_MARKER = `
…`;
function appendFittedPlan(base, plan) {
  if (typeof plan !== "string" || plan.length === 0)
    return base;
  const chars = Array.from(plan);
  const marker = PLAN_BLOB_TRUNCATION_MARKER;
  const markerChars = Array.from(marker).length;
  const encoder = new TextEncoder;
  const fits = (value) => sealedBlobChars(encoder.encode(JSON.stringify({ ...base, plan: value })).length) <= BLOB_FIT_CHARS;
  if (chars.length <= PLAN_BLOB_TEXT_MAX_CHARS && fits(plan))
    return { ...base, plan };
  if (!fits(marker))
    return base;
  let lo = 0;
  let hi = Math.min(chars.length, PLAN_BLOB_TEXT_MAX_CHARS - markerChars);
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (fits(chars.slice(0, mid).join("") + marker))
      lo = mid;
    else
      hi = mid - 1;
  }
  return { ...base, plan: chars.slice(0, lo).join("") + marker };
}
function runtimeArgs(runtime, args) {
  return /^bun/.test(runtime.slice(runtime.lastIndexOf("/") + 1)) ? ["--config=/dev/null", "--env-file=/dev/null", ...args] : args;
}
function sidField(sessionId) {
  return typeof sessionId === "string" && sessionId.length > 0 ? { sid: sessionId } : {};
}
function pickCarriedKeys(carried, status) {
  const same = carried.status === status;
  const keep = (k, when = true) => when && carried[k] !== undefined ? { [k]: carried[k] } : {};
  return {
    ...keep("controls"),
    ...keep("phase", same && status === "working"),
    ...keep("retryAt", same && status === "working"),
    ...keep("retryReason", same && status === "working"),
    ...keep("outcome", same && status === "done"),
    ...keep("outcomeReason", same && status === "done"),
    ...keep("bgAgents", same && status === "done"),
    ...keep("replies")
  };
}
async function carriedSessionKeys(record, e2eKey, status) {
  if (record?.agent !== "opencode" || typeof record.blob !== "string" || record.blob.length === 0)
    return {};
  try {
    return pickCarriedKeys(await decryptBlob(e2eKey, record.blob), status);
  } catch {
    return {};
  }
}
function recordVersionField(record) {
  const v = record?.pluginVersion;
  return typeof v === "string" && v.length > 0 ? { pluginVersion: v } : {};
}
function appendFittedPlanAndDebug(base, plan, dbg) {
  const withPlan = appendFittedPlan(base, plan);
  if (typeof dbg !== "string" || dbg.length === 0)
    return withPlan;
  const capped = Array.from(dbg).slice(0, DBG_BLOB_TEXT_MAX_CHARS).join("");
  const encoder = new TextEncoder;
  const withDebug = { ...withPlan, dbg: capped };
  return sealedBlobChars(encoder.encode(JSON.stringify(withDebug)).length) <= BLOB_FIT_CHARS ? withDebug : withPlan;
}
var RECORD_FULL_TEXT_MAX_CHARS = 262144;
var RECORD_FULL_TEXT_TRUNCATION_MARKER = `
…[truncated]`;
function fullTextForRecord(full, fitted) {
  if (typeof full !== "string" || full.length === 0)
    return;
  if (full === fitted)
    return;
  const chars = Array.from(full);
  if (chars.length <= RECORD_FULL_TEXT_MAX_CHARS)
    return full;
  const markerChars = Array.from(RECORD_FULL_TEXT_TRUNCATION_MARKER).length;
  return chars.slice(0, RECORD_FULL_TEXT_MAX_CHARS - markerChars).join("") + RECORD_FULL_TEXT_TRUNCATION_MARKER;
}
function recordFullTextIsComplete(value) {
  return !value.endsWith(RECORD_FULL_TEXT_TRUNCATION_MARKER);
}
var FULL_TEXT_POST_TIMEOUT_MS = 5000;
async function postFullText(config, sessionId, what, content, fetchFn = fetch, trace, requestId) {
  if (content === undefined)
    return;
  if (isFreeModeSync())
    return;
  try {
    const blob = await encryptBlob(config.e2eKey, {
      sessionId,
      what,
      requestId,
      content,
      complete: recordFullTextIsComplete(content)
    });
    const res = await fetchFn(`${config.url}/v1/cc/full`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-cc-pairing": config.pairingId,
        "x-cc-auth": config.pcSecret,
        "x-cc-version": PLUGIN_VERSION
      },
      body: JSON.stringify({ v: 2, sessionId, what, blob }),
      signal: AbortSignal.timeout(FULL_TEXT_POST_TIMEOUT_MS)
    });
    trace?.({ event: "full-text", what, chars: content.length, status: res.status });
    await applyTierFromResponse(res);
  } catch (e) {
    trace?.({ event: "full-text", what, chars: content.length, status: 0, error: e?.name ?? "Error" });
  }
}
async function flagExists(path) {
  try {
    await access(path);
    return true;
  } catch {
    return false;
  }
}
async function localApprovalsState(noHoldPath = NO_HOLD_PATH) {
  return await flagExists(noHoldPath) ? "off" : "on";
}
var PENDING_STASH_FILE = "pending-event.json";
var PENDING_STASH_PATH = `${CC_DIR}/${PENDING_STASH_FILE}`;
var PAIR_HTML_FILE = "pair.html";
var PAIR_HTML_PATH = `${CC_DIR}/${PAIR_HTML_FILE}`;
var HERE = dirname(fileURLToPath(import.meta.url));
var WATCHDOG_PATH = existsSync2(`${HERE}/cc-watchdog.mjs`) ? `${HERE}/cc-watchdog.mjs` : `${HERE}/../entries/cc-watchdog.ts`;
function agentKindOf(agent) {
  return typeof agent === "string" && agent.length > 0 ? agent : "claude";
}
function codexHome() {
  const env = process.env.CODEX_HOME;
  return env && env.length > 0 ? env : `${process.env.HOME}/.codex`;
}
function cursorHome() {
  const env = process.env.CURSOR_CONFIG_DIR;
  return env && env.length > 0 ? env : `${process.env.HOME}/.cursor`;
}
var CURSOR_HOOK_MARKER = "cursor-status.mjs";
function antigravityConfigDir() {
  return `${process.env.HOME}/.gemini/config`;
}
var ANTIGRAVITY_HOOK_MARKER = "antigravity-hook.sh";
function devinConfigDir() {
  return `${process.env.HOME}/.config/devin`;
}
var DEVIN_HOOK_MARKER = "devin-status.mjs";
var CODEX_HOOK_MARKER = "codex-status.mjs";
function codexAppServerSocketPath() {
  return `${codexHome()}/app-server-control/app-server-control.sock`;
}
var CODEX_SOCKET_PROBE_TIMEOUT_MS = 200;
async function unixSocketAccepts(socketPath, timeoutMs) {
  let createConnection;
  try {
    ({ createConnection } = await import("node:net"));
  } catch {
    return false;
  }
  return await new Promise((resolve) => {
    let settled = false;
    let socket;
    const timer = setTimeout(() => done(false), timeoutMs);
    timer.unref?.();
    function done(accepted) {
      if (settled)
        return;
      settled = true;
      clearTimeout(timer);
      try {
        socket?.destroy();
      } catch {}
      resolve(accepted);
    }
    try {
      socket = createConnection({ path: socketPath });
    } catch {
      done(false);
      return;
    }
    socket.unref?.();
    socket.once("connect", () => done(true));
    socket.once("error", () => done(false));
    socket.once("close", () => done(false));
  });
}
async function codexAppServerSocketAvailable(socketPath = codexAppServerSocketPath()) {
  return await unixSocketAccepts(socketPath, CODEX_SOCKET_PROBE_TIMEOUT_MS);
}
async function codexAppServerSocketState(socketPath = codexAppServerSocketPath()) {
  if (await codexAppServerSocketAvailable(socketPath))
    return "live";
  try {
    return (await stat2(socketPath)).isSocket() ? "stale" : "absent";
  } catch {
    return "absent";
  }
}
var CODEX_DAEMON_START_ARGS = ["app-server", "daemon", "start"];
var CODEX_DAEMON_START_TIMEOUT_MS = 8000;
var CODEX_DAEMON_SOCKET_WAIT_MS = 4000;
var CODEX_DAEMON_SOCKET_POLL_MS = 250;
async function startCodexAppServerDaemon(deps = {}) {
  const trace = deps.trace ?? ((event) => traceSession(event));
  const probe = deps.probe ?? (() => codexAppServerSocketAvailable());
  const sleep = deps.sleep ?? ((ms) => new Promise((resolve) => setTimeout(resolve, ms)));
  const command = deps.codexPath ?? "codex";
  const timeoutMs = deps.timeoutMs ?? CODEX_DAEMON_START_TIMEOUT_MS;
  const socketWaitMs = deps.socketWaitMs ?? CODEX_DAEMON_SOCKET_WAIT_MS;
  const spawnFn = deps.spawnFn ?? ((cmd, args) => spawn(cmd, [...args], { stdio: "ignore" }));
  let exit;
  try {
    exit = await new Promise((resolve) => {
      let settled = false;
      const done = (value) => {
        if (settled)
          return;
        settled = true;
        resolve(value);
      };
      let child;
      try {
        child = spawnFn(command, CODEX_DAEMON_START_ARGS);
      } catch {
        done("error");
        return;
      }
      const timer = setTimeout(() => {
        try {
          child.kill("SIGTERM");
        } catch {}
        done("timeout");
      }, timeoutMs);
      timer.unref?.();
      child.on("error", () => {
        clearTimeout(timer);
        done("error");
      });
      child.on("exit", (code, signal) => {
        clearTimeout(timer);
        done({ code, signal });
      });
    });
  } catch {
    exit = "error";
  }
  if (exit === "error" || exit === "timeout" || exit.code !== 0) {
    trace({
      event: "codex-daemon-start",
      outcome: exit === "error" ? "spawn-failed" : exit === "timeout" ? "timeout" : "nonzero-exit",
      ...typeof exit === "object" ? { code: exit.code, signal: exit.signal } : {}
    });
    return false;
  }
  const deadline = socketWaitMs;
  for (let waited = 0;; waited += CODEX_DAEMON_SOCKET_POLL_MS) {
    let up = false;
    try {
      up = await probe();
    } catch {
      up = false;
    }
    if (up) {
      trace({ event: "codex-daemon-start", outcome: "started", waitedMs: waited });
      return true;
    }
    if (waited >= deadline)
      break;
    await sleep(CODEX_DAEMON_SOCKET_POLL_MS);
  }
  trace({ event: "codex-daemon-start", outcome: "no-socket", waitedMs: deadline });
  return false;
}
function lastHookPath(agent) {
  return `${CC_DIR}/last-hook-${agent}`;
}
function opencodeStubPaths() {
  const base = `${process.env.XDG_CONFIG_HOME || `${process.env.HOME}/.config`}/opencode`;
  return [`${base}/plugins/nomo.js`, `${base}/plugin/nomo.js`];
}
function opencodeStubTarget(text) {
  return /^export \{ default \} from "(.+)";$/m.exec(text)?.[1];
}
var REMOTE_IS_OURS = /^(https:\/\/github\.com\/|ssh:\/\/git@github\.com\/|git@github\.com:)KarrixLee\/nomo(\.git)?\/?$/i;
var FOLDER_KEY_HEX_CHARS = 12;
var BRANCH_MAX_CHARS = 60;
var GIT_DIR_WALK_MAX_DEPTH = 64;
function gitDirPointer(content, containingDir) {
  const match = /^[ \t]*gitdir:[ \t]*(.+?)[ \t\r]*$/m.exec(content);
  const target = match?.[1];
  if (typeof target !== "string" || target.length === 0)
    return;
  return isAbsolute(target) ? target : resolve(containingDir, target);
}
function resolveGitDir(cwd) {
  if (typeof cwd !== "string" || cwd.length === 0)
    return;
  let dir = cwd;
  for (let depth = 0;depth < GIT_DIR_WALK_MAX_DEPTH; depth++) {
    const candidate = join(dir, ".git");
    try {
      const st = statSync(candidate);
      if (st.isDirectory())
        return candidate;
      if (st.isFile())
        return gitDirPointer(readFileSync(candidate, "utf8"), dir);
    } catch {}
    const parent = dirname(dir);
    if (parent === dir)
      return;
    dir = parent;
  }
  return;
}
function branchFromHead(gitDir) {
  if (typeof gitDir !== "string" || gitDir.length === 0)
    return;
  let head;
  try {
    head = readFileSync(join(gitDir, "HEAD"), "utf8");
  } catch {
    return;
  }
  const first = (head.split(`
`, 1)[0] ?? "").trim();
  if (first.length === 0)
    return;
  const ref = /^ref:[ \t]*refs\/heads\/(.+)$/.exec(first);
  if (ref) {
    const name = ref[1].trim();
    return name.length > 0 ? name.slice(0, BRANCH_MAX_CHARS) : undefined;
  }
  if (/^[0-9a-f]{40}$/.test(first) || /^[0-9a-f]{64}$/.test(first))
    return first.slice(0, 7);
  return;
}
function sessionBranch(folder) {
  if (!folder)
    return;
  const cached = typeof folder.gitDir === "string" && folder.gitDir.length > 0 ? folder.gitDir : undefined;
  if (cached) {
    const branch = branchFromHead(cached);
    if (branch)
      return branch;
  }
  const fresh = resolveGitDir(folder.cwd);
  if (!fresh || fresh === cached)
    return;
  return branchFromHead(fresh);
}
function folderKeyFromCwd(cwd) {
  if (typeof cwd !== "string" || cwd.length === 0)
    return;
  return createHash("sha256").update(cwd, "utf8").digest("hex").slice(0, FOLDER_KEY_HEX_CHARS);
}
function folderIdentity(cwd, pinned) {
  const pin = typeof pinned === "string" ? { label: pinned, folderKey: undefined, cwd: undefined, gitDir: undefined } : pinned;
  if (typeof pin?.label === "string" && pin.label.length > 0) {
    return {
      label: pin.label,
      ...typeof pin.folderKey === "string" && pin.folderKey.length > 0 ? { folderKey: pin.folderKey } : {},
      ...typeof pin.cwd === "string" && pin.cwd.length > 0 ? { cwd: pin.cwd } : {},
      ...typeof pin.gitDir === "string" && pin.gitDir.length > 0 ? { gitDir: pin.gitDir } : {}
    };
  }
  const key = folderKeyFromCwd(cwd);
  const gitDir = typeof cwd === "string" && cwd.length > 0 ? resolveGitDir(cwd) : undefined;
  return {
    label: typeof cwd === "string" && cwd.length > 0 ? basename(cwd) : "session",
    ...key ? { folderKey: key } : {},
    ...typeof cwd === "string" && cwd.length > 0 ? { cwd } : {},
    ...gitDir ? { gitDir } : {}
  };
}
function parseConfig(raw) {
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof parsed !== "object" || parsed === null)
    return null;
  const c = parsed;
  if (typeof c.url !== "string" || typeof c.pairingId !== "string" || typeof c.pcSecret !== "string" || typeof c.e2eKeyB64 !== "string") {
    return null;
  }
  let e2eKey;
  try {
    e2eKey = fromB64url(c.e2eKeyB64);
  } catch {
    return null;
  }
  if (e2eKey.length !== 32)
    return null;
  return {
    url: c.url.replace(/\/$/, ""),
    pairingId: c.pairingId,
    pcSecret: c.pcSecret,
    e2eKey,
    machineName: typeof c.machineName === "string" && c.machineName.length > 0 ? c.machineName : undefined
  };
}
async function loadConfig() {
  try {
    return parseConfig(await readFile(LIVE_STATE.config, "utf8"));
  } catch {
    return null;
  }
}
function parsePendingConfig(raw) {
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof parsed !== "object" || parsed === null)
    return null;
  const c = parsed;
  if (typeof c.e2eKeyB64 === "string")
    return null;
  if (typeof c.url !== "string" || typeof c.pairingId !== "string" || typeof c.pcSecret !== "string" || typeof c.qrSecretB64 !== "string") {
    return null;
  }
  let qrSecret;
  try {
    qrSecret = fromB64url(c.qrSecretB64);
  } catch {
    return null;
  }
  if (qrSecret.length !== 16)
    return null;
  let codeIkm;
  if (typeof c.codeIkmB64 === "string") {
    try {
      const decoded = fromB64url(c.codeIkmB64);
      if (decoded.length === 32)
        codeIkm = decoded;
    } catch {}
  }
  let pcEphPriv;
  if (typeof c.pcEphPrivB64 === "string") {
    try {
      pcEphPriv = fromB64url(c.pcEphPrivB64);
    } catch {}
  }
  return {
    url: c.url.replace(/\/$/, ""),
    pairingId: c.pairingId,
    pcSecret: c.pcSecret,
    qrSecret,
    ...codeIkm ? { codeIkm } : {},
    ...pcEphPriv ? { pcEphPriv } : {},
    machineName: typeof c.machineName === "string" && c.machineName.length > 0 ? c.machineName : undefined,
    createdAt: typeof c.createdAt === "number" && Number.isFinite(c.createdAt) ? c.createdAt : undefined
  };
}
async function loadPendingConfig(configPath = LIVE_STATE.config) {
  try {
    return parsePendingConfig(await readFile(configPath, "utf8"));
  } catch {
    return null;
  }
}
var CONFIG_MODE = 384;
async function decryptDeviceName(key, blob) {
  const bin = atob(blob);
  const combined = new Uint8Array(bin.length);
  for (let i = 0;i < bin.length; i++)
    combined[i] = bin.charCodeAt(i);
  const cryptoKey = await crypto.subtle.importKey("raw", key, "AES-GCM", false, ["decrypt"]);
  const plain = await crypto.subtle.decrypt({ name: "AES-GCM", iv: combined.slice(0, 12) }, cryptoKey, combined.slice(12));
  const utf8 = new TextDecoder().decode(plain);
  try {
    const parsed = JSON.parse(utf8);
    if (typeof parsed === "string" && parsed.length > 0)
      return parsed;
  } catch {}
  const raw = utf8.trim();
  return raw.length > 0 ? raw : "your phone";
}
var PENDING_STASH_STALE_MS = 600000;
async function flushPendingStash(stashPath, url, pairingId, pcSecret, e2eKey, now, fetchFn, fetchTimeoutMs, attempts, retryDelayMs, sleep, isAlive, ensureWD, sessionsDir) {
  let stash;
  try {
    stash = JSON.parse(await readFile(stashPath, "utf8"));
  } catch {
    return;
  }
  if (typeof stash.stashedAt !== "number" || now - stash.stashedAt >= PENDING_STASH_STALE_MS) {
    await unlink(stashPath).catch(() => {});
    return;
  }
  if (typeof stash.pid === "number" && !isAlive(stash.pid)) {
    await unlink(stashPath).catch(() => {});
    return;
  }
  try {
    const blob = await encryptBlob(e2eKey, stash.blob);
    const envelope = { v: 2, sessionId: stash.sessionId, op: stash.op, prio: stash.prio, ts: now, blob };
    const free = await isFreeMode();
    for (let attempt = 0;attempt < attempts && !free; attempt++) {
      try {
        const res = await fetchFn(`${url}/v1/cc/event`, {
          method: "POST",
          headers: { "content-type": "application/json", "x-cc-pairing": pairingId, "x-cc-auth": pcSecret, "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": await localApprovalsState() },
          body: JSON.stringify(envelope),
          signal: AbortSignal.timeout(fetchTimeoutMs)
        });
        await applyTierFromResponse(res);
        if (res.ok)
          break;
        if (await isFreeMode())
          break;
      } catch {}
      if (attempt < attempts - 1)
        await sleep(retryDelayMs);
    }
    if (typeof stash.pid === "number") {
      try {
        const record = {
          pid: stash.pid,
          machine: stash.blob.machine,
          label: stash.blob.label,
          ts: Date.now(),
          lastEvent: stash.op === "start" ? "sessionStart" : stash.blob.status,
          sentDone: stash.op === "done",
          op: stash.op,
          prio: stash.prio,
          blob,
          ...stash.blob.agent && stash.blob.agent !== "claude" ? { agent: stash.blob.agent } : {},
          ...typeof stash.blob.title === "string" && stash.blob.title.length > 0 ? { title: stash.blob.title } : {},
          ...typeof stash.blob.model === "string" && stash.blob.model.length > 0 ? { model: stash.blob.model } : {},
          ...pairingId.length > 0 ? { pairingId } : {}
        };
        await atomicWrite(`${sessionsDir}/${stash.sessionId}.json`, JSON.stringify(record), 384);
        ensureWD();
      } catch {}
    }
  } finally {
    await unlink(stashPath).catch(() => {});
  }
}
async function completePendingPairing(pending, configPath, opts = {}) {
  const fetchFn = opts.fetchFn ?? fetch;
  const fetchTimeoutMs = opts.fetchTimeoutMs ?? 1e4;
  const ackAttempts = opts.ackAttempts ?? 3;
  const ackRetryDelayMs = opts.ackRetryDelayMs ?? 1000;
  const sleep = opts.sleep ?? ((ms) => new Promise((r) => setTimeout(r, ms)));
  let res;
  try {
    res = await fetchFn(`${pending.url}/v1/cc/pair/status?p=${pending.pairingId}`, {
      headers: { "x-cc-auth": pending.pcSecret },
      signal: AbortSignal.timeout(fetchTimeoutMs)
    });
  } catch {
    return { state: "network" };
  }
  if (res.status === 404)
    return { state: "gone" };
  if (!res.ok)
    return { state: "rejected", httpStatus: res.status };
  const body = await res.json();
  if (body.state === "claimed" && typeof body.phoneNonce !== "string") {
    return { state: "already-completed" };
  }
  if (body.state !== "claimed" || typeof body.phoneNonce !== "string" || typeof body.deviceNameEnc !== "string") {
    return { state: "pending" };
  }
  const ikm = body.path === "code" ? pending.codeIkm : pending.qrSecret;
  if (!ikm)
    return { state: "tampered" };
  const k0 = await deriveE2EKey(ikm, fromB64url(body.phoneNonce));
  if (!pending.pcEphPriv || typeof body.phoneEphPub !== "string")
    return { state: "tampered" };
  let e2eKey;
  let deviceName;
  try {
    e2eKey = await deriveRatchetKey(pending.pcEphPriv, fromB64url(body.phoneEphPub), k0, pending.pairingId);
    deviceName = await decryptDeviceName(e2eKey, body.deviceNameEnc);
  } catch {
    return { state: "tampered" };
  }
  const freeModePath = freeModePathBeside(configPath);
  if (body.suspended === true)
    await markFreeMode(freeModePath);
  else
    await clearFreeMode(freeModePath);
  await resetGoneStrikes(stateFilePaths(dirname(configPath)).goneStrikes);
  try {
    await chmod(configPath, CONFIG_MODE);
  } catch {}
  await atomicWrite(configPath, JSON.stringify({
    url: pending.url,
    pairingId: pending.pairingId,
    pcSecret: pending.pcSecret,
    e2eKeyB64: b64url(e2eKey),
    ...pending.machineName ? { machineName: pending.machineName } : {}
  }), CONFIG_MODE);
  await forgetAllDevinGrants(opts.sessionsDir ?? join(dirname(configPath), "sessions"));
  for (let attempt = 0;attempt < ackAttempts; attempt++) {
    try {
      await fetchFn(`${pending.url}/v1/cc/pair/ack`, {
        method: "POST",
        headers: { "x-cc-pairing": pending.pairingId, "x-cc-auth": pending.pcSecret, "x-cc-version": PLUGIN_VERSION },
        signal: AbortSignal.timeout(fetchTimeoutMs)
      });
      break;
    } catch {
      if (attempt < ackAttempts - 1)
        await sleep(ackRetryDelayMs);
    }
  }
  await flushPendingStash(join(dirname(configPath), PENDING_STASH_FILE), pending.url, pending.pairingId, pending.pcSecret, e2eKey, Date.now(), fetchFn, fetchTimeoutMs, ackAttempts, ackRetryDelayMs, sleep, opts.isAlive ?? pidAlive, opts.ensureWatchdog ?? ensureWatchdog, opts.sessionsDir ?? SESSIONS_DIR);
  await unlink(join(dirname(configPath), PAIR_HTML_FILE)).catch(() => {});
  return { state: "completed", deviceName };
}
function isWatchdogCommand(psCommand) {
  return psCommand.includes("cc-watchdog");
}
function watchdogBuildStamp(path = WATCHDOG_PATH) {
  try {
    const bytes = readFileSync(path);
    let hash = 2166136261;
    for (let i = 0;i < bytes.length; i++) {
      hash ^= bytes[i];
      hash = Math.imul(hash, 16777619);
    }
    return (hash >>> 0).toString(36);
  } catch {
    return;
  }
}
function watchdogBuildDiffers(incumbent, current) {
  if (incumbent === undefined || current === undefined)
    return false;
  return incumbent !== current;
}
function watchdogVersionOutranks(mine, incumbent) {
  if (incumbent === undefined)
    return true;
  const a = versionCore(mine), b = versionCore(incumbent);
  if (a === undefined || b === undefined)
    return false;
  for (let i = 0;i < Math.max(a.length, b.length); i++) {
    const x = a[i] ?? 0, y = b[i] ?? 0;
    if (x !== y)
      return x > y;
  }
  return false;
}
function versionCore(v) {
  const core = v.trim().split("+")[0].split("-")[0];
  if (core.length === 0)
    return;
  const parts = core.split(".").map((p) => /^\d+$/.test(p) ? Number(p) : Number.NaN);
  return parts.some((n) => !Number.isFinite(n)) ? undefined : parts;
}
function formatWatchdogPidfile(pid, version = PLUGIN_VERSION, build) {
  return `${pid} ${version}${typeof build === "string" && build.length > 0 ? ` ${build}` : ""}`;
}
function parseWatchdogPidfile(raw) {
  const [pidField, versionField, buildField] = raw.trim().split(/\s+/);
  const pid = Number.parseInt(pidField ?? "", 10);
  if (!Number.isFinite(pid) || pid <= 0)
    return null;
  return {
    pid,
    ...typeof versionField === "string" && versionField.length > 0 ? { version: versionField } : {},
    ...typeof buildField === "string" && buildField.length > 0 ? { build: buildField } : {}
  };
}
function readWatchdogPidfile(path = WATCHDOG_PID_PATH) {
  try {
    return parseWatchdogPidfile(readFileSync(path, "utf8"));
  } catch {
    return null;
  }
}
function watchdogHolderIsLive(pid, deps = {}) {
  const isAlive = deps.isAlive ?? pidAlive;
  const commandOf = deps.commandOf ?? pidCommand;
  if (!Number.isFinite(pid) || pid <= 0)
    return false;
  if (!isAlive(pid))
    return false;
  const cmd = commandOf(pid);
  if (cmd === undefined)
    return true;
  return isWatchdogCommand(cmd);
}
function ensureWatchdog(deps = {}) {
  return ensureWatchdogStatus(deps).confirmed;
}
function ensureWatchdogStatus(deps = {}) {
  try {
    if (process.env.NOMO_SKIP_WATCHDOG === "1")
      return { confirmed: false };
    const pidPath = deps.pidPath ?? WATCHDOG_PID_PATH;
    const version = deps.version ?? PLUGIN_VERSION;
    const build = "build" in deps ? deps.build : watchdogBuildStamp();
    const readPidfile = deps.readPidfile ?? (() => {
      try {
        return readFileSync(pidPath, "utf8");
      } catch {
        return;
      }
    });
    const killPid = deps.killPid ?? ((pid, signal) => process.kill(pid, signal));
    const spawnWatchdog = deps.spawnWatchdog ?? (() => {
      const runtime = process.env.NOMO_RUNTIME && process.env.NOMO_RUNTIME.length > 0 ? process.env.NOMO_RUNTIME : process.execPath;
      spawn(runtime, runtimeArgs(runtime, [WATCHDOG_PATH]), { detached: true, stdio: "ignore" }).unref();
    });
    const raw = readPidfile();
    const holder = typeof raw === "string" ? parseWatchdogPidfile(raw) : null;
    if (holder && watchdogHolderIsLive(holder.pid, deps)) {
      if (holder.version === version) {
        if (!watchdogBuildDiffers(holder.build, build))
          return { confirmed: true, version: holder.version, pid: holder.pid };
      } else if (!watchdogVersionOutranks(version, holder.version)) {
        return { confirmed: true, ...holder.version !== undefined ? { version: holder.version } : {}, pid: holder.pid };
      }
      try {
        killPid(holder.pid, "SIGTERM");
      } catch {}
    }
    spawnWatchdog();
    return { confirmed: false };
  } catch {
    return { confirmed: false };
  }
}
async function readRecord(sessionId, sessionsDir = SESSIONS_DIR) {
  try {
    return JSON.parse(await readFile(`${sessionsDir}/${sessionId}.json`, "utf8"));
  } catch {
    return null;
  }
}
async function stampPermissionDetailFullAt(sessionsDir, sessionId, permissionDetailFull, permissionQuestionsFull, requestId) {
  try {
    const record = await readRecord(sessionId, sessionsDir);
    if (!record)
      return;
    const patch = permissionFullPatch(permissionDetailFull, permissionQuestionsFull, requestId);
    if (!permissionFullChanged(record, patch))
      return;
    await atomicWrite(`${sessionsDir}/${sessionId}.json`, JSON.stringify({ ...record, ...patch }), 384);
  } catch {}
}
function permissionFullPatch(permissionDetailFull, permissionQuestionsFull, requestId) {
  const any = permissionDetailFull !== undefined || permissionQuestionsFull !== undefined;
  return { permissionDetailFull, permissionQuestionsFull, permissionFullRequestId: any ? requestId : undefined };
}
function permissionFullChanged(record, patch) {
  return record.permissionDetailFull !== patch.permissionDetailFull || record.permissionQuestionsFull !== patch.permissionQuestionsFull || record.permissionFullRequestId !== patch.permissionFullRequestId;
}
async function stampPermissionDetailFull(sessionId, permissionDetailFull, permissionQuestionsFull, requestId) {
  return stampPermissionDetailFullAt(SESSIONS_DIR, sessionId, permissionDetailFull, permissionQuestionsFull, requestId);
}
var DECISION_HOLD_SUFFIX = ".hold";
function decisionHoldFileName(sessionId) {
  return `${sessionId}${DECISION_HOLD_SUFFIX}`;
}
async function writeDecisionHoldAt(sessionsDir, sessionId, hold) {
  try {
    await atomicWrite(`${sessionsDir}/${decisionHoldFileName(sessionId)}`, JSON.stringify(hold), 384);
  } catch {}
}
async function clearDecisionHoldAt(sessionsDir, sessionId, pid, beforeUnlink, holdId) {
  const path = `${sessionsDir}/${decisionHoldFileName(sessionId)}`;
  try {
    const raw = await readFile(path, "utf8").catch(() => {
      return;
    });
    if (raw !== undefined) {
      let marker;
      try {
        marker = JSON.parse(raw);
      } catch {
        marker = undefined;
      }
      const owner = marker?.pid;
      if (typeof owner === "number" && owner !== pid)
        return false;
      if (holdId !== undefined && typeof marker?.holdId === "string" && marker.holdId !== holdId)
        return false;
    }
    if (beforeUnlink !== undefined) {
      try {
        await beforeUnlink();
      } catch {}
    }
    await unlink(path).catch(() => {});
    return true;
  } catch {
    return false;
  }
}
async function settleDecisionHoldRecordAt(sessionsDir, sessionId, patch, heldSince) {
  try {
    const record = await readRecord(sessionId, sessionsDir);
    if (!record)
      return;
    if (record.op !== "update" && record.op !== "start")
      return;
    const untouched = heldSince !== undefined && typeof record.ts === "number" && record.ts <= heldSince;
    if (!untouched && (record.op !== "update" || record.prio !== 1))
      return;
    await atomicWrite(`${sessionsDir}/${sessionId}.json`, JSON.stringify({ ...record, ...patch }), 384);
  } catch {}
}
async function readDecisionHoldAt(sessionsDir, sessionId) {
  try {
    return JSON.parse(await readFile(`${sessionsDir}/${decisionHoldFileName(sessionId)}`, "utf8"));
  } catch {
    return null;
  }
}
async function writeDecisionHold(sessionId, hold) {
  return writeDecisionHoldAt(SESSIONS_DIR, sessionId, hold);
}
async function clearDecisionHold(sessionId, pid, beforeUnlink, holdId) {
  return clearDecisionHoldAt(SESSIONS_DIR, sessionId, pid, beforeUnlink, holdId);
}
var INTERRUPT_FLAG_SUFFIX = ".interrupt";
var INTERRUPT_FLAG_MAX_AGE_MS = 3600000;
function interruptFlagFileName(sessionId, suffix = INTERRUPT_FLAG_SUFFIX) {
  return `${sessionId}${suffix}`;
}
async function writeInterruptFlagAt(sessionsDir, sessionId, now, suffix = INTERRUPT_FLAG_SUFFIX) {
  try {
    await atomicWrite(`${sessionsDir}/${interruptFlagFileName(sessionId, suffix)}`, JSON.stringify({ at: now }), 384);
  } catch {}
}
async function interruptFlagSetAt(sessionsDir, sessionId, now, maxAgeMs = INTERRUPT_FLAG_MAX_AGE_MS, suffix = INTERRUPT_FLAG_SUFFIX) {
  try {
    const flag = JSON.parse(await readFile(`${sessionsDir}/${interruptFlagFileName(sessionId, suffix)}`, "utf8"));
    return typeof flag.at === "number" && now - flag.at <= maxAgeMs;
  } catch {
    return false;
  }
}
async function clearInterruptFlagAt(sessionsDir, sessionId, suffix = INTERRUPT_FLAG_SUFFIX) {
  await unlink(`${sessionsDir}/${interruptFlagFileName(sessionId, suffix)}`).catch(() => {});
}
var DEVIN_GRANTS_SUFFIX = ".devin-allow";
function devinGrantsPath(sessionsDir, sessionId) {
  return `${sessionsDir}/${sessionId}${DEVIN_GRANTS_SUFFIX}`;
}
async function forgetDevinGrants(recordPath) {
  if (recordPath.endsWith(".json"))
    await unlink(`${recordPath.slice(0, -5)}${DEVIN_GRANTS_SUFFIX}`).catch(() => {});
}
async function forgetAllDevinGrants(sessionsDir = SESSIONS_DIR) {
  const files = await readdir2(sessionsDir).catch(() => []);
  await Promise.all(files.filter((f) => f.endsWith(DEVIN_GRANTS_SUFFIX)).map((f) => unlink(`${sessionsDir}/${f}`).catch(() => {})));
}
async function settleDecisionHoldRecord(sessionId, patch, heldSince) {
  return settleDecisionHoldRecordAt(SESSIONS_DIR, sessionId, patch, heldSince);
}
async function readPrefix(path, maxBytes) {
  const fh = await open(path, "r");
  try {
    const buf = Buffer.alloc(maxBytes);
    const { bytesRead } = await fh.read(buf, 0, maxBytes, 0);
    return buf.subarray(0, bytesRead).toString("utf8");
  } finally {
    await fh.close();
  }
}
async function readSuffix(path, maxBytes) {
  const { size } = await stat2(path);
  const start = Math.max(0, size - maxBytes);
  const len = Math.min(maxBytes, size);
  if (len === 0)
    return "";
  const fh = await open(path, "r");
  try {
    const buf = Buffer.alloc(len);
    const { bytesRead } = await fh.read(buf, 0, len, start);
    return buf.subarray(0, bytesRead).toString("utf8");
  } finally {
    await fh.close();
  }
}
var atomicWriteSeq = 0;
async function atomicWrite(path, data, mode) {
  await mkdir(dirname(path), { recursive: true });
  const tmp = `${path}.${process.pid}.${atomicWriteSeq++}.tmp`;
  try {
    await writeFile(tmp, data, mode !== undefined ? { mode } : undefined);
    await rename(tmp, path);
  } catch (e) {
    await unlink(tmp).catch(() => {});
    throw e;
  }
}
async function removeRevokedConfig(pairingId, configPath = LIVE_STATE.config, lastSendPath = LAST_SEND_PATH, goneStrikesPath = GONE_STRIKES_PATH, freeModePath = freeModePathBeside(configPath)) {
  const claimed = `${configPath}.${process.pid}.${atomicWriteSeq++}.tmp`;
  try {
    await rename(configPath, claimed);
  } catch {
    return false;
  }
  let owner;
  try {
    owner = JSON.parse(await readFile(claimed, "utf8"))?.pairingId;
  } catch {}
  if (owner !== pairingId) {
    await link(claimed, configPath).catch(() => {});
    await unlink(claimed).catch(() => {});
    return false;
  }
  await unlink(claimed).catch(() => {});
  await unlink(lastSendPath).catch(() => {});
  await unlink(goneStrikesPath).catch(() => {});
  await clearFreeMode(freeModePath);
  return true;
}
async function readGoneStrikes(pairingId, goneStrikesPath = GONE_STRIKES_PATH) {
  try {
    const f = JSON.parse(await readFile(goneStrikesPath, "utf8"));
    return f?.pairingId === pairingId && Number.isInteger(f.n) && f.n > 0 ? f.n : 0;
  } catch {
    return 0;
  }
}
async function resetGoneStrikes(goneStrikesPath = GONE_STRIKES_PATH) {
  await unlink(goneStrikesPath).catch(() => {});
}
function recordGoneStrike(pairingId, goneStrikesPath = GONE_STRIKES_PATH) {
  const strike = goneStrikeChain.then(() => recordGoneStrikeNow(pairingId, goneStrikesPath));
  goneStrikeChain = strike.catch(() => 0);
  return strike;
}
var goneStrikeChain = Promise.resolve();
async function recordGoneStrikeNow(pairingId, goneStrikesPath) {
  const configPath = join(dirname(goneStrikesPath), "config.json");
  if (!await configNamesPairing(configPath, pairingId))
    return 0;
  const n = await readGoneStrikes(pairingId, goneStrikesPath) + 1;
  await atomicWrite(goneStrikesPath, JSON.stringify({ pairingId, n }), 384);
  if (!await configNamesPairing(configPath, pairingId) && await readGoneStrikes(pairingId, goneStrikesPath) > 0) {
    await unlink(goneStrikesPath).catch(() => {});
  }
  return n;
}
async function configNamesPairing(configPath, pairingId) {
  try {
    const parsed = JSON.parse(await readFile(configPath, "utf8"));
    return parsed?.pairingId === pairingId;
  } catch {
    return false;
  }
}
function pidAlive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === "EPERM";
  }
}
function isRealTty(tty) {
  return tty.length > 0 && tty !== "??" && tty !== "?" && tty !== "-";
}
function pidAncestors(pid, maxDepth = 12) {
  const chain = [];
  let cur = pid;
  for (let i = 0;i < maxDepth; i++) {
    let ppid;
    try {
      const out = execFileSync("ps", ["-o", "ppid=", "-p", String(cur)], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
      ppid = Number.parseInt(out.trim(), 10);
    } catch {
      break;
    }
    if (!Number.isFinite(ppid) || ppid <= 1 || chain.includes(ppid))
      break;
    chain.push(ppid);
    cur = ppid;
  }
  return chain;
}
function testScopedProcessTable(table) {
  return tagScopedTable(table, procTag());
}
function pidCommand(pid) {
  try {
    const out = execFileSync("ps", ["-o", "args=", "-p", String(pid)], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
    const trimmed = untagCommand(out.trim(), procTag());
    return trimmed.length > 0 ? trimmed : undefined;
  } catch {
    return;
  }
}
var REDACTED = "‹…›";
var REDACTED_COMMAND_MAX_CHARS = 256;
var KEPT_COMMAND_WORDS = new Set([
  "-p",
  "--print",
  "--output-format",
  "--fork-session",
  "--reply-on-resume",
  "--resume",
  "--bg-spare",
  "--bg-pty-host",
  "--origin",
  "daemon",
  "run",
  "transient",
  "app-server",
  "exec",
  "server"
]);
var KEPT_BARE_EXECUTABLES = new Set([
  "claude",
  "codex",
  "node",
  "bun",
  "herdr",
  "cursor-agent",
  "agent",
  "cursor",
  "Cursor",
  "devin",
  "agy",
  "antigravity"
]);
function redactCommandLine(command) {
  const [exe = "", ...args] = command.trim().split(/\s+/);
  const out = [/^\/[^=]{0,199}$/.test(exe) || KEPT_BARE_EXECUTABLES.has(exe) ? exe : REDACTED];
  let length = out[0].length;
  for (const tok of args) {
    const eq = tok.startsWith("-") ? tok.indexOf("=") : -1;
    const word = eq > 0 ? tok.slice(0, eq) : tok;
    const kept = KEPT_COMMAND_WORDS.has(word) ? eq > 0 ? `${word}=${REDACTED}` : word : REDACTED;
    if (kept === REDACTED && out[out.length - 1] === REDACTED)
      continue;
    if (length + 1 + kept.length > REDACTED_COMMAND_MAX_CHARS - REDACTED.length - 1) {
      if (out[out.length - 1] !== REDACTED)
        out.push(REDACTED);
      break;
    }
    out.push(kept);
    length += 1 + kept.length;
  }
  return out.join(" ");
}
function redactOrigin(origin) {
  return typeof origin.ppid_command === "string" ? { ...origin, ppid_command: redactCommandLine(origin.ppid_command) } : origin;
}
function codexCompanionBrokerEvidence(pid, ancestorsOf = pidAncestors, commandOf = pidCommand) {
  const appServer = /(?:^|[\/\s"'])codex(?:\.exe)?(?:["']?)\s+app-server(?:$|\s)/;
  const brokerScript = /(?:^|[\/\s"'=])app-server-broker\.mjs(?:$|[\s"'])/;
  const brokerSocket = /unix:\/\/[^\s"'<>]*\/cxc-[^/\s"'<>]+\/broker\.sock(?:$|[\s"'])/;
  let ownerCommand;
  try {
    ownerCommand = commandOf(pid);
  } catch {
    return null;
  }
  if (typeof ownerCommand !== "string" || !appServer.test(ownerCommand))
    return null;
  let ancestors = [];
  try {
    ancestors = ancestorsOf(pid);
  } catch {}
  for (const candidate of [pid, ...ancestors]) {
    let command;
    try {
      command = candidate === pid ? ownerCommand : commandOf(candidate);
    } catch {
      continue;
    }
    if (typeof command !== "string" || command.length === 0)
      continue;
    if (brokerScript.test(command)) {
      return { pid: candidate, command, matchedBy: "app-server-broker.mjs" };
    }
    if (brokerSocket.test(command)) {
      return { pid: candidate, command, matchedBy: "cxc-broker-socket" };
    }
  }
  return null;
}

// src/core/activity.ts
var HOT_DAYS = 40;
var MAX_DAYS = 400;
var HOUR_MS = 3600000;
var UPLOAD_EVERY_MS = 6 * HOUR_MS;
var REFRESH_EVERY_MS = 7 * 24 * HOUR_MS;
var CHUNK = 2 * 1024 * 1024;
var SAVE_EVERY_BYTES = 256 * 1024 * 1024;
var MAX_PAYLOAD_CHARS = 900000;
var ACTIVITY_DAYS_PATH = `${CC_DIR}/activity-days.json`;
var ACTIVITY_CURSOR_PATH = `${CC_DIR}/activity-cursor.json`;
var UUID_SHAPE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
async function loadMachineId(path) {
  const have = (await readFile2(path, "utf8").catch(() => "")).trim();
  if (UUID_SHAPE.test(have))
    return have;
  const mid = randomUUID();
  await atomicWrite(path, mid, 384);
  return mid;
}
var macZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
var emptyState = () => ({ lastUpload: 0, lastHash: "", lastPairing: "", lastVersion: "", tz: macZone(), rows: new Map });
var h12 = (s) => createHash2("sha1").update(s).digest("base64").slice(0, 12);
var fmts = new Map;
var zoneCache = new Map;
function zoned(ts, tz) {
  const q = Math.floor(ts / 900000) * 900000;
  const key = `${tz}|${q}`;
  let hit = zoneCache.get(key);
  if (!hit) {
    let f = fmts.get(tz);
    if (!f)
      fmts.set(tz, f = new Intl.DateTimeFormat("en-US", { timeZone: tz, hourCycle: "h23", year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit" }));
    const p = {};
    for (const x of f.formatToParts(q))
      p[x.type] = x.value;
    hit = [`${p.year}-${p.month}-${p.day}`, Number(p.hour) * 60 + Number(p.minute)];
    if (zoneCache.size > 50000)
      zoneCache.clear();
    zoneCache.set(key, hit);
  }
  return [hit[0], hit[1] + Math.floor((ts - q) / 60000)];
}
function localDate(ts, tz = macZone()) {
  return zoned(ts, tz)[0];
}
var addDays = (d, step) => new Date(Date.UTC(+d.slice(0, 4), +d.slice(5, 7) - 1, +d.slice(8, 10) + step)).toISOString().slice(0, 10);
function addEvent(state, ev) {
  if (!Number.isFinite(ev.ts) || Number.isNaN(new Date(ev.ts).getTime()))
    return false;
  const [d, minute] = zoned(ev.ts, state.tz);
  const id = h12(ev.id);
  const key = `${d}|${ev.agent}`;
  let row = state.rows.get(key);
  if (row?.k?.has(id))
    return grow(row, id, ev);
  for (const step of [-1, 1]) {
    const nb = state.rows.get(`${addDays(d, step)}|${ev.agent}`);
    if (nb?.k?.has(id))
      return grow(nb, id, ev);
  }
  if (!row) {
    row = { d, a: ev.agent, s: 0, t: 0, bits: new Uint8Array(36), u: {}, k: new Set, ss: new Set, ko: {} };
    state.rows.set(key, row);
  }
  if (!row.k || !row.ss)
    return false;
  const model = ev.model || "unknown";
  row.k.add(id);
  if (ev.agent === "claude" && ev.tokens)
    (row.ko ??= {})[id] = [ev.tokens.o, ev.tokens.r ?? 0];
  if (ev.sessionId) {
    row.ss.add(h12(ev.sessionId));
    row.s = row.ss.size;
  }
  if (ev.kind === "turn")
    row.t++;
  if (ev.tokens) {
    const m = row.u[model] ??= { i: 0, o: 0, cw: 0, cr: 0 };
    m.i += ev.tokens.i;
    m.o += ev.tokens.o;
    m.cw += ev.tokens.cw;
    m.cr += ev.tokens.cr;
    if (ev.tokens.r)
      m.r = (m.r ?? 0) + ev.tokens.r;
  }
  const slot = Math.floor(minute / 5);
  row.bits[slot >> 3] |= 128 >> (slot & 7);
  return true;
}
function grow(row, id, ev) {
  if (ev.agent !== "claude" || !ev.tokens)
    return false;
  const o = ev.tokens.o, r = ev.tokens.r ?? 0;
  const prev = row.ko?.[id];
  const [po, pr] = Array.isArray(prev) ? prev : [prev ?? o, r];
  (row.ko ??= {})[id] = [Math.max(o, po), Math.max(r, pr)];
  if (o <= po && r <= pr)
    return false;
  const m = row.u[ev.model || "unknown"] ??= { i: 0, o: 0, cw: 0, cr: 0 };
  if (o > po)
    m.o += o - po;
  if (r > pr)
    m.r = (m.r ?? 0) + r - pr;
  return true;
}
function freeze(state, now) {
  const hot = localDate(now - HOT_DAYS * 86400000, state.tz);
  const keep = localDate(now - MAX_DAYS * 86400000, state.tz);
  for (const [key, row] of state.rows) {
    if (row.d < keep)
      state.rows.delete(key);
    else if (row.d < hot) {
      delete row.k;
      delete row.ss;
      delete row.ko;
    }
  }
}
function serializeState(state) {
  const days = [...state.rows.values()].map((r) => ({
    d: r.d,
    a: r.a,
    s: r.s,
    t: r.t,
    b: Buffer.from(r.bits).toString("base64"),
    u: r.u,
    ...r.k ? { k: [...r.k], ss: [...r.ss], ko: r.ko ?? {} } : {}
  }));
  return JSON.stringify({ v: 1, lastUpload: state.lastUpload, lastHash: state.lastHash, lastPairing: state.lastPairing, lastVersion: state.lastVersion, tz: state.tz, days });
}
function parseState(text) {
  const st = emptyState();
  try {
    const o = JSON.parse(text);
    st.lastUpload = Number(o.lastUpload) || 0;
    st.lastHash = typeof o.lastHash === "string" ? o.lastHash : "";
    st.lastPairing = typeof o.lastPairing === "string" ? o.lastPairing : "";
    st.lastVersion = typeof o.lastVersion === "string" ? o.lastVersion : "";
    if (typeof o.tz === "string")
      try {
        zoned(0, o.tz);
        st.tz = o.tz;
      } catch {}
    for (const r of o.days ?? []) {
      const bits = new Uint8Array(36);
      bits.set(Buffer.from(String(r.b ?? ""), "base64").subarray(0, 36));
      st.rows.set(`${r.d}|${r.a}`, {
        d: r.d,
        a: r.a,
        s: r.s | 0,
        t: r.t | 0,
        bits,
        u: r.u ?? {},
        ...Array.isArray(r.k) ? { k: new Set(r.k), ss: new Set(r.ss ?? []), ko: r.ko && typeof r.ko === "object" ? r.ko : {} } : {}
      });
    }
  } catch {
    return emptyState();
  }
  return st;
}
function buildPayload(state, now, mid) {
  const days = [...state.rows.values()].sort((x, y) => x.d === y.d ? x.a.localeCompare(y.a) : x.d.localeCompare(y.d)).map((r) => ({
    d: r.d,
    a: r.a,
    s: r.s,
    t: r.t,
    b: Buffer.from(r.bits).toString("base64"),
    u: Object.entries(r.u).map(([m, k]) => ({ m, i: k.i, o: k.o, cw: k.cw, cr: k.cr, ...k.r ? { r: k.r } : {} }))
  }));
  while (days.length > 1 && JSON.stringify(days).length > MAX_PAYLOAD_CHARS)
    days.shift();
  return { v: 1, gen: now, tz: state.tz, days, ...mid ? { mid } : {} };
}
var num2 = (x) => typeof x === "number" && Number.isFinite(x) && x > 0 ? x : 0;
var NON_PROMPT = ["<task-notification>", "<bash-stdout>", "<bash-stderr>", "<local-command-stdout>", "<local-command-stderr>", "<local-command-caveat>"];
function parseClaudeLine(line) {
  const isA = line.includes('"type":"assistant"');
  if (!isA && !(line.includes('"type":"user"') && line.includes('"userType":"external"')))
    return null;
  let o;
  try {
    o = JSON.parse(line);
  } catch {
    return null;
  }
  const ts = Date.parse(o?.timestamp);
  const sid = typeof o?.sessionId === "string" ? o.sessionId : "";
  if (!Number.isFinite(ts))
    return null;
  if (o.type === "assistant") {
    const u = o.message?.usage;
    const model = o.message?.model;
    if (!u || typeof u !== "object" || model === "<synthetic>")
      return null;
    const r = num2(u.output_tokens_details?.thinking_tokens);
    return {
      ts,
      agent: "claude",
      sessionId: sid,
      kind: "assistant",
      id: o.message?.id && o.requestId ? `cc:${o.message.id}:${o.requestId}` : `cc:${sid}:${o.timestamp}`,
      model: typeof model === "string" ? model : undefined,
      tokens: {
        i: num2(u.input_tokens),
        o: Math.max(0, num2(u.output_tokens) - r),
        cw: num2(u.cache_creation_input_tokens),
        cr: num2(u.cache_read_input_tokens),
        ...r ? { r } : {}
      }
    };
  }
  if (o.type !== "user" || o.userType !== "external" || o.isMeta || o.isSidechain || o.isCompactSummary)
    return null;
  const c = o.message?.content;
  let text;
  if (typeof c === "string")
    text = c;
  else if (Array.isArray(c) && !c.some((x) => x?.type === "tool_result"))
    text = c.find((x) => x?.type === "text")?.text;
  if (typeof text !== "string" || NON_PROMPT.some((p) => text.startsWith(p)))
    return null;
  return { ts, agent: "claude", sessionId: sid, kind: "turn", id: `cc:u:${o.uuid ?? `${sid}:${o.timestamp}`}` };
}
var codexTokenKey = (info) => {
  const l = info?.last_token_usage ?? {};
  return `${info?.total_token_usage?.total_tokens}|${l.input_tokens}|${l.cached_input_tokens}|${l.output_tokens}`;
};
function parseCodexLine(line, st, forkKeys = () => null) {
  if (!line.includes('"session_meta"') && !line.includes('"turn_context"') && !line.includes('"task_started"') && !line.includes('"token_count"'))
    return null;
  let o;
  try {
    o = JSON.parse(line);
  } catch {
    return null;
  }
  const p = o?.payload;
  if (!p || typeof p !== "object")
    return null;
  if (o.type === "session_meta") {
    if (typeof p.forked_from_id === "string" && p.forked_from_id && !st.fork) {
      st.fork = p.forked_from_id;
      st.skip = 1;
    }
    const src = p.source;
    if (src && typeof src === "object" && src.subagent) {
      st.sub = 1;
      const parent = src.subagent?.thread_spawn?.parent_thread_id;
      if (typeof parent === "string")
        st.parent = parent;
    }
    return null;
  }
  if (o.type === "turn_context") {
    if (typeof p.model === "string")
      st.m = p.model;
    return null;
  }
  if (o.type !== "event_msg")
    return null;
  const ts = Date.parse(o.timestamp);
  if (!Number.isFinite(ts))
    return null;
  const sessionId = st.sub ? st.parent ?? "" : st.sid;
  if (p.type === "task_started" && !st.sub) {
    return { ts, agent: "codex", sessionId, kind: "turn", id: `cx:t:${p.turn_id ?? `${st.sid}:${o.timestamp}`}` };
  }
  if (p.type === "token_count") {
    const last = p.info?.last_token_usage;
    const total = p.info?.total_token_usage?.total_tokens;
    if (!last || typeof total !== "number")
      return null;
    if (st.skip) {
      const keys = st.fork ? forkKeys(st.fork) : null;
      if (keys && (keys.has(codexTokenKey(p.info)) || num2(last.input_tokens) + num2(last.output_tokens) === 0))
        return null;
      delete st.skip;
    }
    const cached = num2(last.cached_input_tokens);
    const r = num2(last.reasoning_output_tokens);
    return {
      ts,
      agent: "codex",
      sessionId,
      kind: "assistant",
      id: `cx:u:${st.sid}:${total}`,
      model: st.m,
      tokens: {
        i: Math.max(0, num2(last.input_tokens) - cached),
        o: Math.max(0, num2(last.output_tokens) - r),
        cw: num2(last.cache_write_input_tokens),
        cr: cached,
        ...r ? { r } : {}
      }
    };
  }
  return null;
}
var breathe = () => new Promise((r) => setTimeout(r, 5));
var hasZstd = typeof zlib.zstdDecompressSync === "function";
async function scanFile(path, cursor, onLine) {
  const st = await stat3(path);
  const prev = cursor[path];
  const same = prev && prev.ino === st.ino && st.size >= prev.offset;
  const entry = same ? prev : { ino: st.ino, offset: 0, ...prev?.cx ? { cx: { sid: prev.cx.sid } } : {} };
  if (path.endsWith(".zst")) {
    if (same && prev.offset === st.size)
      return 0;
    const text = zlib.zstdDecompressSync(await readFile2(path)).toString("utf8");
    entry.offset = 0;
    for (const line of text.split(`
`))
      if (line) {
        const wait = onLine(line, entry);
        if (wait)
          await wait;
      }
    entry.offset = st.size;
    cursor[path] = entry;
    return st.size;
  }
  if (entry.offset >= st.size) {
    cursor[path] = entry;
    return 0;
  }
  let carry = Buffer.alloc(0);
  let consumed = entry.offset;
  const stream = createReadStream(path, { start: entry.offset, end: st.size - 1, highWaterMark: CHUNK });
  for await (const chunk of stream) {
    const buf = carry.length ? Buffer.concat([carry, chunk]) : chunk;
    const nl = buf.lastIndexOf(10);
    if (nl < 0) {
      carry = buf;
      continue;
    }
    for (const line of buf.subarray(0, nl).toString("utf8").split(`
`))
      if (line) {
        const wait = onLine(line, entry);
        if (wait)
          await wait;
      }
    consumed += nl + 1;
    carry = buf.subarray(nl + 1);
    await breathe();
  }
  entry.offset = consumed;
  cursor[path] = entry;
  return st.size - (prev && same ? prev.offset : 0);
}
async function listFiles(dir, match) {
  try {
    const names = await readdir3(dir, { recursive: true });
    return names.filter(match).map((n) => `${dir}/${n}`);
  } catch {
    return [];
  }
}
async function openReadOnly(path) {
  if (!existsSync3(path))
    return null;
  const isBun = typeof globalThis.Bun !== "undefined";
  const spec = isBun ? "bun:sqlite" : "node:sqlite";
  let mod;
  try {
    mod = await import(spec);
  } catch {
    return null;
  }
  const wrap = (db, cleanup = () => {}) => {
    db.prepare("select 1").all();
    return { all: (sql, ...params) => db.prepare(sql).all(...params), close: () => {
      try {
        db.close();
      } finally {
        cleanup();
      }
    } };
  };
  const wal = existsSync3(`${path}-wal`);
  for (const opt of wal ? ["mode=ro"] : ["mode=ro", "immutable=1"]) {
    try {
      return wrap(isBun ? new mod.Database(`file:${path}?${opt}`, { readonly: true }) : new mod.DatabaseSync(new URL(`file://${path}?${opt}`), { readOnly: true }));
    } catch {}
  }
  if (!wal)
    return null;
  let tmp = "";
  const drop = () => rmSync2(tmp, { recursive: true, force: true });
  try {
    tmp = mkdtempSync(join2(tmpdir(), "nomo-ro-"));
    const copy = join2(tmp, "db.sqlite");
    copyFileSync(path, copy);
    copyFileSync(`${path}-wal`, `${copy}-wal`);
    return wrap(isBun ? new mod.Database(copy) : new mod.DatabaseSync(copy), drop);
  } catch {
    if (tmp)
      drop();
    return null;
  }
}
var AGENT_MODE_DEPTH = 3;
async function agentModeRoots(root) {
  const found = [];
  const isDir = async (path) => (await lstat(path).catch(() => null))?.isDirectory() === true;
  const walk = async (dir, depth) => {
    if (depth > 0 && await isDir(`${dir}/.claude/projects`) && await isDir(`${dir}/.claude`)) {
      found.push(`${dir}/.claude/projects`);
      return;
    }
    if (depth === AGENT_MODE_DEPTH)
      return;
    let entries;
    try {
      entries = await readdir3(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries)
      if (e.isDirectory() && e.name !== ".claude")
        await walk(`${dir}/${e.name}`, depth + 1);
  };
  await walk(root, 0);
  return found;
}
async function claudeRoots(env = process.env) {
  const home = env.HOME;
  const dirs = [`${home}/.claude`, `${home}/.config/claude`, ...(env.CLAUDE_CONFIG_DIR ?? "").split(",").map((d) => d.trim()).filter(Boolean)].map((d) => `${d.replace(/\/+$/, "")}/projects`);
  dirs.push(...await agentModeRoots(`${home}/Library/Application Support/Claude/local-agent-mode-sessions`));
  const unique = [...new Set(dirs)];
  const present = await Promise.all(unique.map((d) => stat3(d).then(() => true, () => false)));
  return unique.filter((_, i) => present[i]);
}
var defaultRoots = async () => ({
  claude: await claudeRoots(),
  codex: codexHome(),
  opencode: `${process.env.XDG_DATA_HOME || `${process.env.HOME}/.local/share`}/opencode/opencode.db`,
  devin: `${process.env.XDG_DATA_HOME || `${process.env.HOME}/.local/share`}/devin/cli/sessions.db`,
  antigravity: `${process.env.HOME}/.gemini`
});
async function readClaude(roots, cursor, sink, progress, seen) {
  const real = new Set;
  for (const root of roots) {
    for (const f of await listFiles(root, (n) => n.endsWith(".jsonl"))) {
      try {
        const rp = await realpath(f);
        if (real.has(rp))
          continue;
        real.add(rp);
        seen.add(f);
        await progress(await scanFile(f, cursor, (line) => {
          const ev = parseClaudeLine(line);
          if (ev)
            sink(ev);
        }));
      } catch {}
    }
  }
}
var FORK_PARENT_MAX_BYTES = 268435456;
async function readForkKeys(path, maxBytes = FORK_PARENT_MAX_BYTES) {
  const zst = path.endsWith(".zst");
  if (zst && typeof zlib.createZstdDecompress !== "function")
    return null;
  const source = createReadStream(path);
  const stream = zst ? pipeline(source, zlib.createZstdDecompress(), () => {}) : source;
  const keys = new Set;
  const take = (line) => {
    if (!line.includes('"token_count"'))
      return;
    try {
      const o = JSON.parse(line);
      if (o?.payload?.type === "token_count" && o.payload.info)
        keys.add(codexTokenKey(o.payload.info));
    } catch {}
  };
  let total = 0;
  let carry = Buffer.alloc(0);
  try {
    for await (const chunk of stream) {
      total += chunk.length;
      if (total > maxBytes)
        return null;
      const buf = carry.length ? Buffer.concat([carry, chunk]) : chunk;
      const nl = buf.lastIndexOf(10);
      if (nl < 0) {
        carry = buf;
        continue;
      }
      for (const line of buf.subarray(0, nl).toString("utf8").split(`
`))
        take(line);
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
var UUID_RE = /([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\.jsonl(\.zst)?$/;
async function readCodex(home, cursor, sink, progress, seen, sinceMs, days) {
  const readable = (n) => /rollout-.*\.jsonl$/.test(n) || hasZstd && /rollout-.*\.jsonl\.zst$/.test(n);
  const files = [...await listFiles(`${home}/sessions`, readable), ...await listFiles(`${home}/archived_sessions`, readable)];
  const byId = new Map;
  for (const f of files) {
    const id = f.match(UUID_RE)?.[1];
    if (id)
      byId.set(id, f);
  }
  const parents = new Map;
  const loadParent = async (id) => {
    if (parents.has(id))
      return;
    const f = byId.get(id);
    parents.set(id, f ? await readForkKeys(f) : null);
  };
  const forkKeys = (id) => parents.get(id) ?? null;
  for (const f of files) {
    seen.add(f);
    const sid = f.match(UUID_RE)?.[1] ?? f;
    try {
      const known = cursor[f]?.cx?.fork;
      if (known)
        await loadParent(known);
      await progress(await scanFile(f, cursor, (line, e) => {
        e.cx ??= { sid };
        const ev = parseCodexLine(line, e.cx, forkKeys);
        if (ev)
          sink(ev);
        if (e.cx.fork && !parents.has(e.cx.fork))
          return loadParent(e.cx.fork);
      }));
    } catch {}
  }
  const counted = (t) => {
    const u = h12(`cx:u:${t.id}:${t.tokens_used}`);
    for (const r of days.rows.values())
      if (r.a === "codex" && r.k?.has(u))
        return true;
    return false;
  };
  const state = await openReadOnly(`${home}/state_5.sqlite`);
  if (!state)
    return;
  try {
    const orphans = new Map;
    for (const t of state.all("select id, rollout_path, created_at, tokens_used, model, source from threads where created_at >= ?", Math.floor(sinceMs / 1000))) {
      const p = String(t.rollout_path ?? "");
      const base = p.replace(/\.zst$/, "");
      if (existsSync3(base) || hasZstd && existsSync3(`${base}.zst`))
        continue;
      orphans.set(t.id, t);
      if (counted(t))
        continue;
      const sub = String(t.source ?? "").includes("subagent");
      sink({
        ts: Number(t.created_at) * 1000,
        agent: "codex",
        sessionId: sub ? "" : t.id,
        kind: "assistant",
        id: `cx:th:${t.id}`,
        model: t.model ?? undefined,
        tokens: { i: num2(t.tokens_used), o: 0, cw: 0, cr: 0 }
      });
    }
    if (orphans.size === 0)
      return;
    const hist = await openReadOnly(`${home}/thread_history_1.sqlite`);
    if (!hist)
      return;
    try {
      for (const r of hist.all("select thread_id, turn_id, started_at from thread_turns where started_at >= ?", Math.floor(sinceMs / 1000))) {
        const t = orphans.get(r.thread_id);
        if (!t || String(t.source ?? "").includes("subagent"))
          continue;
        sink({ ts: Number(r.started_at) * 1000, agent: "codex", sessionId: t.id, kind: "turn", id: `cx:t:${r.turn_id}` });
      }
    } finally {
      hist.close();
    }
  } finally {
    state.close();
  }
}
async function readOpenCode(dbPath, sink, sinceMs) {
  const db = await openReadOnly(dbPath);
  if (!db)
    return;
  const fold = (rows, v2) => {
    for (const r of rows) {
      let o;
      try {
        o = JSON.parse(r.data);
      } catch {
        continue;
      }
      const role = v2 ? r.type : o?.role;
      const sessionId = r.parent_id ?? r.session_id;
      const ts = Number(r.time_created);
      if (role === "user" && !r.parent_id)
        sink({ ts, agent: "opencode", sessionId, kind: "turn", id: `oc:${r.id}` });
      else if (role === "assistant" && o?.time?.completed && o.tokens) {
        const k = o.tokens;
        const model = v2 ? o.model?.id : o.modelID;
        sink({
          ts,
          agent: "opencode",
          sessionId,
          kind: "assistant",
          id: `oc:${r.id}`,
          model: typeof model === "string" ? model : undefined,
          tokens: { i: num2(k.input), o: num2(k.output), cw: num2(k.cache?.write), cr: num2(k.cache?.read), ...num2(k.reasoning) ? { r: num2(k.reasoning) } : {} }
        });
      }
    }
  };
  try {
    try {
      fold(db.all("select m.id, m.session_id, m.time_created, m.data, s.parent_id from message m left join session s on s.id = m.session_id where m.time_created >= ?", sinceMs), false);
    } catch {}
    try {
      fold(db.all("select m.id, m.session_id, m.time_created, m.type, m.data, s.parent_id from session_message m left join session_v2 s on s.id = m.session_id where m.time_created >= ? and m.type in ('user', 'assistant')", sinceMs), true);
    } catch {}
  } finally {
    db.close();
  }
}
async function scanAll(state, cursor, roots, now, checkpoint = async () => {}) {
  const sink = (ev) => {
    addEvent(state, ev);
  };
  let sinceSave = 0;
  const progress = async (n) => {
    sinceSave += n;
    if (sinceSave >= SAVE_EVERY_BYTES) {
      sinceSave = 0;
      await checkpoint();
    }
  };
  const since = (a) => [...state.rows.values()].some((r) => r.a === a) ? now - HOT_DAYS * 86400000 : 0;
  const seen = new Set;
  try {
    await readClaude(roots.claude, cursor, sink, progress, seen);
  } catch {}
  try {
    await readCodex(roots.codex, cursor, sink, progress, seen, since("codex"), state);
  } catch {}
  try {
    await readOpenCode(roots.opencode, sink, since("opencode"));
  } catch {}
  if (roots.devin)
    try {
      await readDevin(roots.devin, sink, since("devin"));
    } catch {}
  if (roots.antigravity)
    try {
      await readAntigravity(roots.antigravity, cursor, sink, seen, openReadOnly);
    } catch {}
  for (const p of Object.keys(cursor))
    if (!seen.has(p))
      delete cursor[p];
}
function payloadHash(payload) {
  return createHash2("sha1").update(JSON.stringify(payload.days)).digest("hex");
}
async function maybeUpload(state, config, now, fetchFn = fetch, mid, force = false) {
  const due = force || config.pairingId !== state.lastPairing;
  const timeDue = due || state.lastVersion !== PLUGIN_VERSION || now - state.lastUpload >= UPLOAD_EVERY_MS;
  if (state.rows.size === 0 || !timeDue)
    return false;
  const payload = buildPayload(state, now, mid);
  const hash = payloadHash(payload);
  if (!due && hash === state.lastHash && now - state.lastUpload < REFRESH_EVERY_MS)
    return false;
  try {
    const blob = await encryptBlob(config.e2eKey, payload);
    const res = await fetchFn(`${config.url}/v1/cc/full`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-cc-pairing": config.pairingId,
        "x-cc-auth": config.pcSecret,
        "x-cc-version": PLUGIN_VERSION
      },
      body: JSON.stringify({ v: 2, sessionId: "activity", what: "activity", blob }),
      signal: AbortSignal.timeout(15000)
    });
    if (!res.ok)
      return false;
    state.lastUpload = now;
    state.lastHash = hash;
    state.lastPairing = config.pairingId;
    state.lastVersion = PLUGIN_VERSION;
    return true;
  } catch {
    return false;
  }
}
async function runActivityCycle(deps = {}) {
  const config = deps.config !== undefined ? deps.config : await loadConfig();
  if (!config)
    return "unpaired";
  const daysPath = deps.daysPath ?? ACTIVITY_DAYS_PATH;
  const cursorPath = deps.cursorPath ?? ACTIVITY_CURSOR_PATH;
  const now = deps.now ?? Date.now;
  const state = parseState(await readFile2(daysPath, "utf8").catch(() => ""));
  let cursor = {};
  try {
    cursor = JSON.parse(await readFile2(cursorPath, "utf8")) ?? {};
  } catch {}
  const save = async () => {
    await atomicWrite(daysPath, serializeState(state), 384);
    await atomicWrite(cursorPath, JSON.stringify(cursor), 384);
  };
  const scan = deps.scan !== false;
  if (scan) {
    await scanAll(state, cursor, deps.roots ?? await defaultRoots(), now(), save);
    freeze(state, now());
  }
  const mid = await loadMachineId(deps.midPath ?? `${dirname2(daysPath)}/machine-id`).catch(() => {
    return;
  });
  const sent = await maybeUpload(state, config, now(), deps.fetchFn, mid, deps.force);
  if (scan || sent)
    await save();
  return sent ? "sent" : state.rows.size === 0 ? "empty" : "not-sent";
}
function startActivityLoop(load = loadConfig, cycle = runActivityCycle) {
  let busy = false;
  let seen;
  const run = (deps) => {
    if (busy)
      return;
    busy = true;
    cycle(deps).catch(() => {}).finally(() => {
      seen = deps.config?.pairingId ?? "";
      busy = false;
    });
  };
  const kick = async () => {
    if (!busy)
      run({ config: await load() });
  };
  const tick = async () => {
    if (busy || seen === undefined)
      return;
    const config = await load();
    if (config && config.pairingId !== seen)
      run({ config, scan: seen === "" });
  };
  const timers = [setInterval(() => void kick(), scaled(HOUR_MS, timeScale())), setInterval(() => void tick(), scaled(60000, timeScale()))];
  for (const t of timers)
    t.unref?.();
  kick();
  return () => timers.forEach(clearInterval);
}

// src/core/terminal-command.ts
import { readFileSync as readFileSync2 } from "node:fs";
var SHORT_COMMAND_PATH = `${CC_DIR}/short-command`;
function terminalCommand(cmd, recordPath = SHORT_COMMAND_PATH) {
  let rec = "";
  try {
    rec = readFileSync2(recordPath, "utf8").trim();
  } catch {}
  if (rec === "1")
    return `nomo ${cmd}`;
  if (rec === "0")
    return `bunx nomo-ai ${cmd}`;
  return `nomo ${cmd} (or bunx nomo-ai ${cmd})`;
}

// src/core/outbox.ts
import { closeSync, constants as fsConstants, fstatSync, openSync, writeSync } from "node:fs";
import { lstat as lstat2, mkdir as mkdir2, open as open2, readdir as readdir4, readFile as readFile3, unlink as unlink2 } from "node:fs/promises";
var WRITE_GATE = process.env.NOMO_TEST_WRITE_GATE;
var OUTBOX_FRAME_VERSION = 1;
var OUTBOX_MAX_FILES = 200;
var OUTBOX_MIN_HELPER_VERSION = "2.5.4";
var FALLBACK_LOG_MAX_BYTES = 16 * 1024;
var HOOK_POST_TIMEOUT_MS = 2000;
var COURIER_POST_TIMEOUT_MS = 5000;
var HELD_RETRY_GAP_MS = 5000;
var OUTBOX_STUCK_MS = 15000;
var LOCK_STALE_MS = 30000;
var OUTBOX_TMP_MAX_MS = 60000;
var OUTBOX_EXPIRE_MS = 10 * 60000;
var OUTBOX_STATS_EVERY_MS = 10 * 60000;
var OUTBOX_HELD_END_MAX_MS = 60 * 60000;
var OUTBOX_UNKNOWN_MAX_MS = 24 * 60 * 60000;
var OUTBOX_NAME = /^(\d{13})-(\d+)-(\d+)(\.held)?\.json$/;
var OUTBOX_TMP_NAME = /^(\d{13})-.*\.tmp$/;
var FALLBACK_REASONS = ["switch", "no-helper", "old-helper", "stuck", "full", "write-failed"];
function outboxPaths(env = {}) {
  const dir = env.dir ?? CC_DIR;
  const state = stateFilePaths(dir);
  return {
    ...state,
    dir,
    sessionsDir: env.sessionsDir ?? state.sessionsDir,
    killSwitch: `${dir}/no-outbox`,
    fallbacks: `${dir}/outbox-fallbacks`,
    stuckMarker: `${dir}/outbox-stuck`
  };
}
function traceFor(env, paths) {
  return env.trace ?? ((event) => traceSession(event, paths.trace));
}
var NO_FOLLOW = (fsConstants.O_NOFOLLOW ?? 0) | (fsConstants.O_NONBLOCK ?? 0);
async function readFileNoFollow(path, maxBytes) {
  const fh = await open2(path, fsConstants.O_RDONLY | NO_FOLLOW);
  try {
    const st = await fh.stat();
    if (!st.isFile())
      throw new Error("not a regular file");
    const buf = Buffer.alloc(Math.min(st.size, maxBytes));
    let n = 0;
    while (n < buf.length) {
      const { bytesRead } = await fh.read(buf, n, buf.length - n, n);
      if (bytesRead === 0)
        break;
      n += bytesRead;
    }
    return buf.toString("utf8", 0, n);
  } finally {
    await fh.close().catch(() => {});
  }
}
async function outboxDirProblem(env = {}) {
  const paths = outboxPaths(env);
  const uid = env.uid ?? testUid() ?? process.getuid?.();
  const check = async (name, path, mayBeAbsent) => {
    try {
      const st = await lstat2(path);
      if (st.isSymbolicLink())
        return `${name}:link`;
      if (!st.isDirectory())
        return `${name}:not-dir`;
      return uid !== undefined && st.uid !== uid ? `${name}:owner` : undefined;
    } catch (e) {
      return mayBeAbsent && e?.code === "ENOENT" ? undefined : `${name}:unreadable`;
    }
  };
  const found = await Promise.all([check("state", paths.dir, false), check("outbox", paths.outboxDir, true), check("locks", paths.lockDir, true)]);
  return found.find((p) => p !== undefined);
}
var OPS = new Set(["start", "update", "done", "end"]);
var OUTBOX_FRAME_MAX_BYTES = 64 * 1024;
var BODY_KEYS = new Set(["v", "sessionId", "op", "prio", "ts", "blob", "startedAt", "attentionKind"]);
var VERSION_RE = /^[\w.+-]{1,64}$/;
var finite = (x) => typeof x === "number" && Number.isFinite(x);
var shortString = (x) => typeof x === "string" && x.length > 0 && x.length <= 64;
function checkOutboxFrame(raw) {
  if (Buffer.byteLength(raw) > OUTBOX_FRAME_MAX_BYTES)
    return "malformed";
  let f;
  try {
    f = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof f !== "object" || f === null || f.v !== OUTBOX_FRAME_VERSION)
    return null;
  const body = f.body;
  if (typeof f.sessionId !== "string" || f.sessionId.length === 0)
    return "malformed";
  if (typeof f.op !== "string" || !OPS.has(f.op) || f.prio !== 0 && f.prio !== 1)
    return "malformed";
  if (typeof f.pairingId !== "string" || !finite(f.writtenAt))
    return "malformed";
  if (typeof f.version !== "string" || !VERSION_RE.test(f.version) || !shortString(f.agent) || typeof f.event !== "string" || f.event.length > 64)
    return "malformed";
  if (typeof body !== "object" || body === null || Array.isArray(body) || body.sessionId !== f.sessionId || body.op !== f.op)
    return "malformed";
  if (Object.keys(body).some((k) => !BODY_KEYS.has(k)) || !finite(body.v) || !finite(body.ts))
    return "malformed";
  if (body.prio !== undefined && body.prio !== 0 && body.prio !== 1 || body.blob !== undefined && typeof body.blob !== "string")
    return "malformed";
  if (body.startedAt !== undefined && !finite(body.startedAt) || body.attentionKind !== undefined && !shortString(body.attentionKind))
    return "malformed";
  return f;
}
function parseOutboxFrame(raw) {
  const checked = checkOutboxFrame(raw);
  return typeof checked === "object" ? checked : null;
}
var readOutboxFrameText = (path) => readFileNoFollow(path, OUTBOX_FRAME_MAX_BYTES + 1);
function parseOutboxName(name) {
  const m = OUTBOX_NAME.exec(name);
  return m ? { writtenAt: Number(m[1]), held: m[4] !== undefined } : null;
}
var heldName = (name) => name.replace(/\.json$/, ".held.json");
var plainName = (name) => name.replace(/\.held\.json$/, ".json");
var frameCounter = 0;
async function writeOutboxFrame(frame, env = {}) {
  const paths = outboxPaths(env);
  await mkdir2(paths.outboxDir, { recursive: true, mode: 448 });
  const name = `${String(Math.max(0, Math.floor(frame.writtenAt))).padStart(13, "0")}-${process.pid}-${frameCounter++}.json`;
  await atomicWrite(`${paths.outboxDir}/${name}`, JSON.stringify(frame), 384);
  return name;
}
function nextEnvelopeTs(record, now) {
  const last = record?.lastEnvTs;
  return typeof last === "number" && Number.isFinite(last) ? Math.max(now, Math.floor(last) + 1) : now;
}
async function markDoneDeliveredAt(sessionsDir, sessionId, blob) {
  try {
    const record = await readRecord(sessionId, sessionsDir);
    if (!record || record.donePending !== true)
      return;
    if (blob !== undefined && record.blob !== blob)
      return;
    await atomicWrite(`${sessionsDir}/${sessionId}.json`, JSON.stringify({ ...record, donePending: undefined }), 384);
  } catch {}
}
async function markDoneDelivered(sessionId) {
  return markDoneDeliveredAt(SESSIONS_DIR, sessionId);
}
async function markUpdatePendingAt(sessionsDir, sessionId, blob) {
  try {
    const record = await readRecord(sessionId, sessionsDir);
    if (!record || !blob || record.blob !== blob || record.op === "done" || record.updatePending === true)
      return;
    await atomicWrite(`${sessionsDir}/${sessionId}.json`, JSON.stringify({ ...record, updatePending: true }), 384);
  } catch {}
}
async function traceSendFailure(event, failPath = outboxPaths().sendFail, lastSendPath = outboxPaths().lastSend, trace = traceSession) {
  try {
    const stamp = async (path) => {
      try {
        return Number.parseInt((await readFile3(path, "utf8")).trim(), 10) || 0;
      } catch {
        return 0;
      }
    };
    const streakStart = await stamp(failPath);
    if (streakStart > 0 && streakStart > await stamp(lastSendPath))
      return false;
    await atomicWrite(failPath, String(Date.now()));
    trace({ event: "post-failed", ...event });
    return true;
  } catch {
    return false;
  }
}
function hookEventHeaders(config, approvals, version = PLUGIN_VERSION) {
  return {
    "content-type": "application/json",
    "x-cc-pairing": config.pairingId,
    "x-cc-auth": config.pcSecret,
    "x-cc-version": version,
    "x-cc-approvals": approvals
  };
}
function retryableStatus(status) {
  return status === 409 || status === 429 || status >= 500;
}
async function deliverHookFrame(config, frame, opts, env = {}) {
  const paths = outboxPaths(env);
  const clock = env.now ?? Date.now;
  const trace = traceFor(env, paths);
  const started = clock();
  const owesUpdate = frame.op !== "done" && frame.op !== "end";
  const blob = typeof frame.body.blob === "string" ? frame.body.blob : undefined;
  try {
    if (await isFreeMode(clock(), paths.freeMode)) {
      if (frame.op === "done")
        await markDoneDeliveredAt(paths.sessionsDir, frame.sessionId, blob);
      return { outcome: "free", ms: 0, retryable: false };
    }
    const failure = {
      sessionId: frame.sessionId,
      agent: frame.agent,
      hook_event_name: frame.event,
      op: frame.op,
      by: opts.by,
      ...typeof opts.queuedMs === "number" ? { queuedMs: opts.queuedMs } : {}
    };
    let res;
    try {
      res = await (env.fetch ?? fetch)(`${config.url}/v1/cc/event`, {
        method: "POST",
        headers: hookEventHeaders(config, await localApprovalsState(paths.noHold), frame.version ?? PLUGIN_VERSION),
        body: JSON.stringify(frame.body),
        signal: AbortSignal.timeout(opts.timeoutMs)
      });
    } catch (e) {
      const error = e?.name === "TimeoutError" ? "timeout" : "network";
      const ms = clock() - started;
      if (owesUpdate)
        await markUpdatePendingAt(paths.sessionsDir, frame.sessionId, blob);
      await traceSendFailure({ ...failure, ms, error }, paths.sendFail, paths.lastSend, trace);
      return { outcome: "failed", error, ms, retryable: true };
    }
    const ms = clock() - started;
    if (!res.ok)
      await traceSendFailure({ ...failure, status: res.status, ms }, paths.sendFail, paths.lastSend, trace);
    await applyTierFromResponse(res, paths.freeMode);
    await res.arrayBuffer().catch(() => {
      return;
    });
    if (res.ok) {
      await atomicWrite(paths.lastSend, String(Date.now())).catch(() => {});
      await resetGoneStrikes(paths.goneStrikes);
      if (frame.op === "done")
        await markDoneDeliveredAt(paths.sessionsDir, frame.sessionId, blob);
      return { outcome: "delivered", status: res.status, ms, retryable: false };
    }
    if (res.status === 404 || res.status === 410) {
      const strikes = await recordGoneStrike(config.pairingId, paths.goneStrikes);
      if (strikes >= GONE_STRIKE_LIMIT && await removeRevokedConfig(config.pairingId, paths.config, paths.lastSend, paths.goneStrikes, paths.freeMode)) {
        if (opts.stderr ?? opts.by === "hook") {
          process.stderr.write(`[nomo-cc] pairing gone server-side (HTTP ${res.status}) — removed local pairing; re-pair with \`nomo-cc pair\` to reconnect
`);
        }
        return { outcome: "teardown", status: res.status, ms, retryable: false };
      }
      return { outcome: "gone", status: res.status, ms, retryable: false };
    }
    await resetGoneStrikes(paths.goneStrikes);
    const retryable = retryableStatus(res.status);
    if (retryable && owesUpdate)
      await markUpdatePendingAt(paths.sessionsDir, frame.sessionId, blob);
    return { outcome: "failed", status: res.status, ms, retryable };
  } catch {
    return { outcome: "failed", ms: clock() - started, retryable: false };
  }
}
function helperCanDrain(version, mine = PLUGIN_VERSION) {
  if (version === undefined)
    return false;
  if (version === mine)
    return true;
  const a = versionCore(version), b = versionCore(OUTBOX_MIN_HELPER_VERSION);
  if (a === undefined || b === undefined)
    return false;
  for (let i = 0;i < Math.max(a.length, b.length); i++) {
    const x = a[i] ?? 0, y = b[i] ?? 0;
    if (x !== y)
      return x > y;
  }
  return true;
}
async function outboxRoute(helper, env = {}) {
  const paths = outboxPaths(env);
  const mode = env.mode ?? process.env.NOMO_OUTBOX ?? "";
  if (mode === "0")
    return { ok: false, reason: "switch" };
  if (await flagExists(paths.killSwitch))
    return { ok: false, reason: "switch" };
  if (mode !== "force") {
    if (!helper?.confirmed)
      return { ok: false, reason: "no-helper" };
    if (!helperCanDrain(helper.version))
      return { ok: false, reason: "old-helper" };
  }
  let names;
  try {
    names = await readdir4(paths.outboxDir);
  } catch {
    names = [];
  }
  const now = (env.now ?? Date.now)();
  let files = 0;
  let oldestStuck;
  let stuckCount = 0;
  for (const name of names) {
    const parsed = parseOutboxName(name);
    if (!parsed)
      continue;
    files++;
    if (!parsed.held && now - parsed.writtenAt > OUTBOX_STUCK_MS) {
      if (!parseOutboxFrame(await readOutboxFrameText(`${paths.outboxDir}/${name}`).catch(() => "")))
        continue;
      stuckCount++;
      if (oldestStuck === undefined || parsed.writtenAt < oldestStuck)
        oldestStuck = parsed.writtenAt;
    }
  }
  if (files >= OUTBOX_MAX_FILES)
    return { ok: false, reason: "full" };
  if (oldestStuck !== undefined) {
    await traceStuckOnce(oldestStuck, stuckCount, files, now, paths, traceFor(env, paths));
    return { ok: false, reason: "stuck" };
  }
  return { ok: true };
}
async function traceStuckOnce(oldest, stuck, files, now, paths, trace) {
  try {
    const marked = Number.parseInt((await readFile3(paths.stuckMarker, "utf8").catch(() => "")).trim(), 10);
    if (Number.isFinite(marked) && marked >= oldest)
      return;
    await atomicWrite(paths.stuckMarker, String(oldest), 384);
    trace({ event: "outbox-stuck", stuck, files, oldestMs: now - oldest });
  } catch {}
}
function noteFallback(reason, env = {}) {
  const paths = outboxPaths(env);
  let fd;
  try {
    fd = openSync(paths.fallbacks, fsConstants.O_WRONLY | fsConstants.O_APPEND | fsConstants.O_CREAT | NO_FOLLOW, 384);
    const st = fstatSync(fd);
    if (st.isFile() && st.size < FALLBACK_LOG_MAX_BYTES)
      writeSync(fd, `${reason}
`);
  } catch {} finally {
    if (fd !== undefined)
      try {
        closeSync(fd);
      } catch {}
  }
}
async function sessionFrameFiles(sessionId, env = {}) {
  const paths = outboxPaths(env);
  let names;
  try {
    names = await readdir4(paths.outboxDir);
  } catch {
    return [];
  }
  const mine = [];
  for (const name of names) {
    if (!parseOutboxName(name))
      continue;
    const frame = parseOutboxFrame(await readOutboxFrameText(`${paths.outboxDir}/${name}`).catch(() => ""));
    if (frame?.sessionId === sessionId)
      mine.push(name);
  }
  return mine;
}
async function dropSessionFrames(sessionId, env = {}) {
  const paths = outboxPaths(env);
  const names = await sessionFrameFiles(sessionId, env);
  for (const name of names)
    await unlink2(`${paths.outboxDir}/${name}`).catch(() => {});
  return names.length;
}
async function sendHookFrame(config, envelope, meta, env = {}) {
  try {
    const paths = outboxPaths(env);
    const clock = env.now ?? Date.now;
    const frame = {
      v: OUTBOX_FRAME_VERSION,
      sessionId: envelope.sessionId,
      op: envelope.op,
      prio: envelope.prio === 1 ? 1 : 0,
      pairingId: config.pairingId,
      agent: meta.agent,
      event: meta.event,
      version: PLUGIN_VERSION,
      writtenAt: clock(),
      body: envelope
    };
    if (!await isFreeMode(clock(), paths.freeMode) && await outboxDirProblem(env) === undefined) {
      let route = await outboxRoute(meta.helper, env);
      if (!route.ok && meta.queueBehindSession && (await sessionFrameFiles(frame.sessionId, env)).length > 0)
        route = { ok: true };
      if (route.ok) {
        try {
          await writeGate(WRITE_GATE);
          await writeOutboxFrame({ ...frame, writtenAt: clock() }, env);
          ensureDrainerAfterWrite(meta.helper, paths, env);
          return "queued";
        } catch {
          noteFallback("write-failed", env);
        }
      } else {
        noteFallback(route.reason, env);
      }
    }
    if (meta.beforeDirect)
      await meta.beforeDirect().catch(() => {});
    return (await deliverHookFrame(config, frame, {
      timeoutMs: HOOK_POST_TIMEOUT_MS,
      by: "hook",
      stderr: meta.agent === "claude" || meta.agent === "codex"
    }, env)).outcome;
  } catch {
    return "failed";
  }
}
function ensureDrainerAfterWrite(helper, paths, env) {
  if (!helper?.confirmed || typeof helper.pid !== "number")
    return;
  try {
    const holder = readWatchdogPidfile(paths.watchdogPid);
    const live = holder !== null && (holder.pid === helper.pid ? pidAlive(holder.pid) : watchdogHolderIsLive(holder.pid));
    if (!live)
      (env.ensureHelper ?? (() => {
        ensureWatchdog();
      }))();
  } catch {}
}
async function outboxStatus(env = {}) {
  const paths = outboxPaths(env);
  const now = (env.now ?? Date.now)();
  const mode = env.mode ?? process.env.NOMO_OUTBOX ?? "";
  const off = mode === "0" ? "env" : await flagExists(paths.killSwitch) ? "file" : undefined;
  let names = [];
  try {
    names = await readdir4(paths.outboxDir);
  } catch {}
  let waiting = 0;
  let oldest;
  for (const name of names) {
    const parsed = parseOutboxName(name);
    if (!parsed)
      continue;
    waiting++;
    if (oldest === undefined || parsed.writtenAt < oldest)
      oldest = parsed.writtenAt;
  }
  return { on: off === undefined, ...off ? { off } : {}, waiting, ...oldest !== undefined ? { oldestMs: Math.max(0, now - oldest) } : {} };
}

// src/entries/reset.ts
function classifyResetSession(record, isAlive) {
  if (!record || typeof record.pid !== "number" || !Number.isFinite(record.pid))
    return "clear";
  if (record.provisional === true)
    return "clear";
  return isAlive(record.pid) ? "keep" : "clear";
}
function psCommandOf(pid) {
  try {
    const out = execFileSync2("ps", ["-o", "command=", "-p", String(pid)], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
    const line = out.trim();
    return line.length > 0 ? line : undefined;
  } catch {
    return;
  }
}
async function stopWatchdog(deps) {
  const pidPath = deps.watchdogPidPath ?? WATCHDOG_PID_PATH;
  const commandOf = deps.commandOf ?? psCommandOf;
  const killPid = deps.killPid ?? ((pid) => process.kill(pid));
  let raw;
  try {
    raw = await readFile4(pidPath, "utf8");
  } catch {
    return "none";
  }
  const pid = Number.parseInt(raw.trim(), 10);
  let killed = false;
  if (Number.isFinite(pid) && pid > 1) {
    const cmd = commandOf(pid);
    if (cmd !== undefined && isWatchdogCommand(cmd)) {
      try {
        killPid(pid);
        killed = true;
      } catch {}
      const isAlive = deps.isAlive ?? pidAlive;
      for (let i = 0;killed && i < 20 && isAlive(pid); i++)
        await new Promise((r) => setTimeout(r, 50));
    }
  }
  await unlink3(pidPath).catch(() => {});
  return killed ? "killed" : "stale-pidfile";
}
async function postEnd(config, sessionId, fetchFn) {
  if (await isFreeMode())
    return true;
  try {
    const res = await fetchFn(`${config.url}/v1/cc/event`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-cc-pairing": config.pairingId, "x-cc-auth": config.pcSecret, "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": await localApprovalsState() },
      body: JSON.stringify({ v: 2, sessionId, op: "end", prio: 0, ts: Date.now() }),
      signal: AbortSignal.timeout(2000)
    });
    return res.ok;
  } catch {
    return false;
  }
}
async function reset(deps = {}) {
  const print = deps.print ?? ((line) => console.log(line));
  const fetchFn = deps.fetchFn ?? fetch;
  const sessionsDir = deps.sessionsDir ?? SESSIONS_DIR;
  const isAlive = deps.isAlive ?? pidAlive;
  const wd = await stopWatchdog(deps);
  if (wd === "killed")
    print("Stopped the watchdog (it restarts automatically on your next session).");
  else if (wd === "stale-pidfile")
    print("Removed a stale watchdog pidfile (no watchdog was running).");
  else
    print("No watchdog running.");
  const config = await (deps.loadConfigFn ?? loadConfig)();
  let files = [];
  try {
    files = (await readdir5(sessionsDir)).filter((f) => f.endsWith(".json"));
  } catch {
    files = [];
  }
  let cleared = 0;
  let ended = 0;
  let kept = 0;
  for (const f of files) {
    const path = `${sessionsDir}/${f}`;
    let record = null;
    try {
      record = JSON.parse(await readFile4(path, "utf8"));
    } catch {
      record = null;
    }
    if (classifyResetSession(record, isAlive) === "keep") {
      kept++;
      continue;
    }
    await dropSessionFrames(basename2(f, ".json"), { dir: dirname3(sessionsDir), sessionsDir });
    if (config && await postEnd(config, basename2(f, ".json"), fetchFn))
      ended++;
    await unlink3(path).catch(() => {});
    cleared++;
  }
  if (cleared > 0) {
    print(`Cleared ${cleared} stale session record${cleared === 1 ? "" : "s"}${config ? ` (${ended} end signal${ended === 1 ? "" : "s"} delivered to your phone)` : " (not paired — cleared locally only)"}.`);
  } else {
    print("No stale sessions to clear.");
  }
  if (kept > 0)
    print(`Left ${kept} live session${kept === 1 ? "" : "s"} untouched.`);
  await forgetAllDevinGrants(sessionsDir);
  if (config) {
    let outcome;
    try {
      outcome = await (deps.activityCycle ?? runActivityCycle)({ config, fetchFn, force: true });
    } catch {
      outcome = "error";
    }
    if (outcome === "sent")
      print("Sent your activity summary (heatmap and streak) to your phone.");
    else if (outcome === "empty")
      print("No activity to send yet.");
    else
      print("Could not send your activity summary right now — it will be sent again automatically later.");
  }
  print(`Pairing and keys were not touched — to disconnect this computer, run ${terminalCommand("unpair", deps.shortCommandPath)}, or your agent's unpair command.`);
  return 0;
}
if (__require.main == __require.module) {
  if (process.argv.includes("--check")) {
    console.log("usage: reset  — stop the watchdog, clear dead/phantom session rows and send the activity summary now (keeps the pairing; watchdog restarts on the next session)");
    process.exit(0);
  }
  process.exit(await reset());
}
export {
  classifyResetSession,
  isWatchdogCommand,
  reset
};
