import { createRequire } from "node:module";
var __require = /* @__PURE__ */ createRequire(import.meta.url);

// src/entries/cc-watchdog.ts
import { lstat as lstat4, readdir as readdir14, readFile as readFile14, unlink as unlink9 } from "node:fs/promises";
import { readFileSync as readFileSync3, statSync as statSync4, unlinkSync } from "node:fs";
import { basename as basename9 } from "node:path";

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

// src/core/antigravity-inbox.ts
import { spawn as spawn2 } from "node:child_process";
import { existsSync as existsSync3 } from "node:fs";
import { readdir as readdir2, readFile as readFile2, rename as rename2, stat as stat2, unlink as unlink2 } from "node:fs/promises";
import { delimiter, isAbsolute as isAbsolute2, join as join2 } from "node:path";

// src/core/shared.ts
import { access, chmod, link, open, readdir, readFile, rename, stat, mkdir, unlink, writeFile } from "node:fs/promises";
import { appendFileSync, existsSync as existsSync2, readFileSync, statSync, truncateSync } from "node:fs";
import { execFileSync, spawn } from "node:child_process";
import { basename, dirname, isAbsolute, join, resolve } from "node:path";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";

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
    return (await stat(socketPath)).isSocket() ? "stale" : "absent";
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
  const files = await readdir(sessionsDir).catch(() => []);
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
  const { size } = await stat(path);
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

// src/core/antigravity-inbox.ts
var ANTIGRAVITY_INBOX_SUFFIX = ".agy-inbox";
var ANTIGRAVITY_RECEIPT_SUFFIX = ".agy-reply";
var ANTIGRAVITY_NUDGE_SUFFIX = ".agy-nudge";
var REPLY_TEXT_MAX_CHARS = 4000;
var REPLY_RECEIPTS_MAX = 16;
var REPLY_PHONE_GIVE_UP_MS = 60 * 60000;
var REPLY_INBOX_MAX_AGE_MS = 24 * 60 * 60000;
var REPLY_NUDGE_WINDOW_MS = 60000;
var ANTIGRAVITY_REPLY_NUDGE = "The user just sent a new message from their phone. It follows as the next user message.";
var MID = /^[A-Za-z0-9_-]{8,64}$/;
function replyMessageId(v) {
  return typeof v === "string" && MID.test(v) ? v : undefined;
}
function replyText(v) {
  if (typeof v !== "string" || v.trim().length === 0 || v.length > REPLY_TEXT_MAX_CHARS)
    return;
  return /[\u0000-\u0009\u000B-\u001F\u007F]/.test(v) ? undefined : v;
}
var fileFor = (dir, conv, mid, suffix) => join2(dir, `${conv}.${mid}${suffix}`);
async function midsOf(dir, conv, suffix) {
  let names = [];
  try {
    names = await readdir2(dir);
  } catch {
    return [];
  }
  const out = [];
  for (const n of names) {
    if (!n.startsWith(`${conv}.`) || !n.endsWith(suffix))
      continue;
    const mid = n.slice(conv.length + 1, -suffix.length);
    if (MID.test(mid))
      out.push(mid);
  }
  return out;
}
async function writeReceipt(dir, conv, mid, state) {
  await atomicWrite(fileFor(dir, conv, mid, ANTIGRAVITY_RECEIPT_SUFFIX), state, 384).catch(() => {});
}
async function receiptOf(dir, conv, mid) {
  try {
    const s = (await readFile2(fileFor(dir, conv, mid, ANTIGRAVITY_RECEIPT_SUFFIX), "utf8")).trim();
    return /^[qwdrcx]$/.test(s) ? s : undefined;
  } catch {
    return;
  }
}
async function readReceipts(dir, conv, now = Date.now()) {
  const rows = [];
  for (const mid of await midsOf(dir, conv, ANTIGRAVITY_RECEIPT_SUFFIX)) {
    try {
      rows.push({ mid, at: (await stat2(fileFor(dir, conv, mid, ANTIGRAVITY_RECEIPT_SUFFIX))).mtimeMs });
    } catch {}
  }
  rows.sort((a, b) => a.at - b.at);
  const evictable = new Set;
  for (const old of rows.slice(0, Math.max(0, rows.length - REPLY_RECEIPTS_MAX))) {
    const s = await receiptOf(dir, conv, old.mid);
    if (s && s !== "q" && s !== "w" && now - old.at > REPLY_PHONE_GIVE_UP_MS) {
      await unlink2(fileFor(dir, conv, old.mid, ANTIGRAVITY_RECEIPT_SUFFIX)).catch(() => {});
      evictable.add(old.mid);
    }
  }
  const out = {};
  for (const r of rows) {
    if (evictable.has(r.mid))
      continue;
    const s = await receiptOf(dir, conv, r.mid);
    if (s)
      out[r.mid] = s;
  }
  return out;
}
async function enqueueReply(dir, conv, reply) {
  await writeReceipt(dir, conv, reply.mid, "q");
  await atomicWrite(fileFor(dir, conv, reply.mid, ANTIGRAVITY_INBOX_SUFFIX), JSON.stringify(reply), 384);
}
async function hasQueuedReplies(dir, conv) {
  return (await midsOf(dir, conv, ANTIGRAVITY_INBOX_SUFFIX)).length > 0;
}
async function takeReplies(dir, conv) {
  const out = [];
  for (const mid of await midsOf(dir, conv, ANTIGRAVITY_INBOX_SUFFIX)) {
    const path = fileFor(dir, conv, mid, ANTIGRAVITY_INBOX_SUFFIX);
    const claimed = `${path}.${process.pid}.take`;
    try {
      await rename2(path, claimed);
    } catch {
      continue;
    }
    try {
      const r = JSON.parse(await readFile2(claimed, "utf8"));
      const text = replyText(r.text);
      if (!text)
        throw new Error("bad message");
      out.push({ mid, text, ts: typeof r.ts === "number" ? r.ts : 0 });
    } catch {
      await writeReceipt(dir, conv, mid, "x");
    }
    await unlink2(claimed).catch(() => {});
  }
  return out.sort((a, b) => a.ts - b.ts || a.mid.localeCompare(b.mid));
}
async function cancelReply(dir, conv, mid) {
  const path = fileFor(dir, conv, mid, ANTIGRAVITY_INBOX_SUFFIX);
  const claimed = `${path}.${process.pid}.cancel`;
  try {
    await rename2(path, claimed);
  } catch {
    return false;
  }
  await unlink2(claimed).catch(() => {});
  await writeReceipt(dir, conv, mid, "c");
  return true;
}
async function pruneStaleReplies(dir, now = Date.now()) {
  let names = [];
  try {
    names = await readdir2(dir);
  } catch {
    return;
  }
  for (const n of names) {
    if (![ANTIGRAVITY_INBOX_SUFFIX, ANTIGRAVITY_RECEIPT_SUFFIX, ANTIGRAVITY_NUDGE_SUFFIX, ANTIGRAVITY_RESUME_SUFFIX].some((x) => n.endsWith(x)) && !/\.agy-inbox\.\d+\.(take|cancel)$/.test(n))
      continue;
    try {
      if (now - (await stat2(join2(dir, n))).mtimeMs > REPLY_INBOX_MAX_AGE_MS)
        await unlink2(join2(dir, n));
    } catch {}
  }
}
async function nudgedRecently(dir, conv, now) {
  try {
    return now - Number(await readFile2(join2(dir, `${conv}${ANTIGRAVITY_NUDGE_SUFFIX}`), "utf8")) < REPLY_NUDGE_WINDOW_MS;
  } catch {
    return false;
  }
}
var markNudged = (dir, conv, now) => atomicWrite(join2(dir, `${conv}${ANTIGRAVITY_NUDGE_SUFFIX}`), String(now), 384).catch(() => {});
var clearNudge = (dir, conv) => unlink2(join2(dir, `${conv}${ANTIGRAVITY_NUDGE_SUFFIX}`)).catch(() => {});
function antigravitySurface(path) {
  if (typeof path !== "string")
    return;
  if (path.includes("/.gemini/antigravity-cli/brain/"))
    return "cli";
  if (path.includes("/.gemini/antigravity/brain/"))
    return "app";
  return;
}
function replyRoute(record, resumeAlive, alive) {
  if (record.agent === "opencode")
    return typeof record.pid === "number" && record.pid > 1 && alive(record.pid) ? "queue" : "reject";
  const done = record.op === "done" || record.lastEvent === "done";
  if (!done || resumeAlive)
    return "queue";
  const surface = antigravitySurface(record.transcript);
  if (surface === "app")
    return "reject";
  const pid = record.pid;
  if (typeof pid === "number" && pid > 1 && alive(pid))
    return "queue";
  const cwd = record.cwd ?? record.origin?.cwd;
  return surface === "cli" && typeof cwd === "string" && cwd.startsWith("/") ? "resume" : "reject";
}
function agyBinary(env = process.env) {
  if (env.NOMO_AGY_BIN)
    return env.NOMO_AGY_BIN;
  for (const d of (env.PATH ?? "").split(delimiter))
    if (isAbsolute2(d) && existsSync3(join2(d, "agy")))
      return join2(d, "agy");
  return join2(env.HOME ?? "", ".local", "bin", "agy");
}
function spawnAgyResume(conv, cwd, text) {
  try {
    const child = spawn2(agyBinary(), ["--conversation", conv, `--print=${text}`], {
      cwd,
      detached: true,
      stdio: "ignore",
      env: process.env
    });
    child.on("error", () => {});
    child.unref();
    return child.pid;
  } catch {
    return;
  }
}
var ANTIGRAVITY_RESUME_SUFFIX = ".agy-resume";
var resumeFile = (dir, conv) => join2(dir, `${conv}${ANTIGRAVITY_RESUME_SUFFIX}`);
async function readResume(dir, conv) {
  try {
    const pid = Number((await readFile2(resumeFile(dir, conv), "utf8")).trim());
    return pid > 1 ? { pid } : undefined;
  } catch {
    return;
  }
}
async function moveReceipts(dir, conv, from, to) {
  const moved = [];
  for (const mid of await midsOf(dir, conv, ANTIGRAVITY_RECEIPT_SUFFIX)) {
    if (await receiptOf(dir, conv, mid) === from) {
      await writeReceipt(dir, conv, mid, to);
      moved.push(mid);
    }
  }
  return moved;
}
async function confirmResume(dir, conv) {
  return (await moveReceipts(dir, conv, "w", "r")).length > 0;
}
var resumingNow = new Set;
async function resumeWithQueued(dir, conv, record, extra, resume = spawnAgyResume) {
  if (resumingNow.has(conv)) {
    if (extra)
      await enqueueReply(dir, conv, extra).catch(() => {});
    return false;
  }
  resumingNow.add(conv);
  try {
    const all = [...await takeReplies(dir, conv), ...extra ? [extra] : []];
    if (all.length === 0)
      return false;
    for (const r of all)
      await writeReceipt(dir, conv, r.mid, "w");
    const pid = resume(conv, record.cwd ?? record.origin?.cwd, all.map((r) => r.text).join(`

`));
    if (pid !== undefined) {
      await atomicWrite(resumeFile(dir, conv), String(pid), 384).catch(() => {});
      return true;
    }
    for (const r of all)
      await enqueueReply(dir, conv, r).catch(() => {});
    return false;
  } catch {
    return false;
  } finally {
    resumingNow.delete(conv);
  }
}
async function sweepStrandedReplies(dir, conv, record, deps = {}) {
  const out = { refused: [], resumed: false };
  try {
    if (record.agent !== "antigravity")
      return out;
    const alive = deps.pidAlive ?? pidAlive;
    const r = await readResume(dir, conv);
    if (r && !alive(r.pid)) {
      out.refused = await moveReceipts(dir, conv, "w", "x");
      await unlink2(resumeFile(dir, conv)).catch(() => {});
    }
    if (replyRoute(record, r !== undefined && alive(r.pid), alive) !== "resume")
      return out;
    if (!await hasQueuedReplies(dir, conv))
      return out;
    out.resumed = await resumeWithQueued(dir, conv, record, undefined, deps.resume);
  } catch {}
  return out;
}
async function handleReplyCommand(kind, conv, record, payload, deps) {
  try {
    const dir = deps.sessionsDir;
    const mid = replyMessageId(payload.mid);
    if (!mid)
      return "malformed";
    if (kind === "cancel-message")
      return await cancelReply(dir, conv, mid) ? "reply-cancelled" : "reply-too-late";
    const text = replyText(payload.text);
    if (!text)
      return "malformed";
    if (await receiptOf(dir, conv, mid))
      return "reply-duplicate";
    const alive = deps.pidAlive ?? pidAlive;
    const resuming = (await readResume(dir, conv))?.pid;
    const route = replyRoute(record, resuming !== undefined && alive(resuming), alive);
    if (route === "reject") {
      await writeReceipt(dir, conv, mid, "x");
      return "reply-rejected";
    }
    if (route === "resume") {
      return await resumeWithQueued(dir, conv, record, { mid, text, ts: deps.now }, deps.resume) ? "reply-resumed" : "reply-queued";
    }
    await enqueueReply(dir, conv, { mid, text, ts: deps.now });
    return "reply-queued";
  } catch {
    return "malformed";
  }
}

// src/core/adapter.ts
import { execFile as execFile2, execFileSync as execFileSync2 } from "node:child_process";
import { copyFileSync, existsSync as existsSync4, mkdtempSync, rmSync as rmSync2, statSync as statSync2 } from "node:fs";
import { readdir as readdir3, readFile as readFile3, stat as stat3 } from "node:fs/promises";
import { devNull, tmpdir } from "node:os";
import { promisify as promisify2 } from "node:util";
import { basename as basename2, isAbsolute as isAbsolute3, join as join3, resolve as resolve2 } from "node:path";

// src/core/terminal-focus.ts
import { execFile } from "node:child_process";
import { promisify } from "node:util";
var PLATFORM = platform();
var execFileP = promisify(execFile);
var OSASCRIPT_TIMEOUT_MS = 4000;
var HERDR_TIMEOUT_MS = 4000;
var HERDR_TAB_ID = /^[A-Za-z0-9:]+$/;
function commandTokens(command) {
  return command.trim().split(/\s+/).filter(Boolean);
}
function isHerdrCommand(command) {
  if (typeof command !== "string")
    return false;
  const executable = commandTokens(command)[0]?.replace(/^['"]|['"]$/g, "");
  return typeof executable === "string" && /(?:^|\/)herdr$/.test(executable);
}
function isHerdrServer(command) {
  return typeof command === "string" && isHerdrCommand(command) && commandTokens(command).slice(1).includes("server");
}
function ancestryContainsHerdr(pid, ancestorsOf = pidAncestors, commandOf = pidCommand) {
  let ancestors;
  try {
    ancestors = ancestorsOf(pid);
  } catch {
    ancestors = [];
  }
  for (const candidate of [pid, ...ancestors]) {
    try {
      if (isHerdrCommand(commandOf(candidate)))
        return true;
    } catch {}
  }
  return false;
}
function recordTitleMatchesPane(recordTitle, paneTitle) {
  if (typeof recordTitle !== "string" || typeof paneTitle !== "string")
    return false;
  if (recordTitle === paneTitle)
    return true;
  const match = /^(.*?)(?:\u2026|\.{3})$/.exec(recordTitle);
  return !!match && match[1].length > 0 && paneTitle.startsWith(match[1]);
}
var HERDR_FUZZY_SIGNAL = {
  claude: (pane, context) => recordTitleMatchesPane(context.record.title, pane.terminal_title_stripped),
  codex: (pane, context) => typeof context.record.origin?.cwd === "string" && context.record.origin.cwd.length > 0 && pane.cwd === context.record.origin.cwd
};
function correlateHerdrPane(context, panes) {
  const byId = panes.filter((pane) => pane.agent === context.agent && pane.agent_session?.value === context.sessionId && (pane.agent_session?.agent ?? context.agent) === context.agent);
  if (byId.length > 0)
    return byId.length === 1 ? byId[0] : undefined;
  const fuzzy = HERDR_FUZZY_SIGNAL[context.agent];
  let candidates = fuzzy === undefined ? [] : panes.filter((pane) => pane.agent === context.agent && fuzzy(pane, context));
  if (candidates.length > 1) {
    const working = candidates.filter((pane) => pane.agent_status === "working");
    if (working.length > 0)
      candidates = working;
  }
  return candidates.length === 1 ? candidates[0] : undefined;
}
function parseHerdrPanes(stdout) {
  const parsed = JSON.parse(stdout);
  const panes = parsed?.result?.panes;
  if (!Array.isArray(panes))
    throw new Error("invalid herdr pane list");
  return panes.filter((value) => {
    if (!value || typeof value !== "object")
      return false;
    const pane = value;
    return typeof pane.agent === "string" && typeof pane.tab_id === "string";
  });
}
function parsePsProcesses(stdout) {
  const out = [];
  for (const line of stdout.split(/\r?\n/)) {
    const match = /^\s*(\d+)\s+(\S+)\s+(.+)$/.exec(line);
    if (!match)
      continue;
    const pid = Number.parseInt(match[1], 10);
    if (Number.isFinite(pid))
      out.push({ pid, tty: match[2], command: match[3] });
  }
  return out;
}
async function runExecFile(file, args, options, deps) {
  if (deps.execFile)
    return deps.execFile(file, args, options);
  const { stdout, stderr } = await execFileP(file, args, options);
  return { stdout: String(stdout), stderr: String(stderr) };
}
var TERMINAL_APPS = [
  { id: "terminal-app", bundleId: "com.apple.Terminal", match: /\/Terminal\.app\// },
  { id: "iterm2", bundleId: "com.googlecode.iterm2", match: /\/iTerm\.app\/|\/iTerm2\.app\// },
  { id: "ghostty", bundleId: "com.mitchellh.ghostty", match: /\/Ghostty\.app\/|(?:^|\/)ghostty(?:\s|$)/ },
  { id: "wezterm", bundleId: "com.github.wez.wezterm", match: /\/WezTerm\.app\/|(?:^|\/)wezterm(?:-gui)?(?:\s|$)/ },
  { id: "alacritty", bundleId: "org.alacritty", match: /\/Alacritty\.app\/|(?:^|\/)alacritty(?:\s|$)/ },
  { id: "kitty", bundleId: "net.kovidgoyal.kitty", match: /\/kitty\.app\/|(?:^|\/)kitty(?:\s|$)/ },
  { id: "hyper", bundleId: "co.zeit.hyper", match: /\/Hyper\.app\// },
  { id: "warp", bundleId: "dev.warp.Warp-Stable", match: /\/Warp\.app\// },
  { id: "vscode", bundleId: "com.microsoft.VSCode", match: /\/Visual Studio Code\.app\/|\/Code\.app\/|\/Code Helper/ },
  { id: "claude-desktop", bundleId: "com.anthropic.claudefordesktop", match: /\/Claude\.app\/Contents\//, ttyless: true },
  { id: "codex-desktop", bundleId: "com.openai.codex", match: /\/ChatGPT\.app\/Contents\//, ttyless: true },
  { id: "opencode-desktop", bundleId: "ai.opencode.desktop", match: /\/OpenCode\.app\/Contents\//, ttyless: true }
];
function owningTerminalApp(pid, ancestorsOf = pidAncestors, commandOf = pidCommand) {
  let chain = [];
  try {
    chain = ancestorsOf(pid);
  } catch {
    chain = [];
  }
  for (const candidate of [pid, ...chain]) {
    let command;
    try {
      command = commandOf(candidate);
    } catch {
      continue;
    }
    if (typeof command !== "string" || command.length === 0)
      continue;
    const app = TERMINAL_APPS.find((a) => a.match.test(command));
    if (app)
      return app;
  }
  return;
}
function ttyDevicePath(raw) {
  if (typeof raw !== "string")
    return;
  const trimmed = raw.trim();
  if (!isRealTty(trimmed))
    return;
  const bare = trimmed.startsWith("/dev/") ? trimmed.slice(5) : trimmed;
  const name = /^s[0-9]+$/.test(bare) ? `tty${bare}` : bare;
  const path = `/dev/${name}`;
  return isTtyDevicePath(path) ? path : undefined;
}
function isTtyDevicePath(path) {
  return /^\/dev\/tty[a-z0-9]+$/.test(path);
}
function terminalAppScript(devPath) {
  if (!isTtyDevicePath(devPath))
    throw new Error("unsafe tty path");
  return [
    `tell application "Terminal"`,
    `	repeat with w in windows`,
    `		repeat with t in tabs of w`,
    `			if tty of t is "${devPath}" then`,
    `				set selected of t to true`,
    `				set index of w to 1`,
    `				activate`,
    `				return "ok"`,
    `			end if`,
    `		end repeat`,
    `	end repeat`,
    `end tell`,
    `return "none"`
  ].join(`
`);
}
function iterm2Script(devPath) {
  if (!isTtyDevicePath(devPath))
    throw new Error("unsafe tty path");
  return [
    `tell application "iTerm"`,
    `	repeat with w in windows`,
    `		repeat with t in tabs of w`,
    `			repeat with s in sessions of t`,
    `				if tty of s is "${devPath}" then`,
    `					select s`,
    `					select t`,
    `					select w`,
    `					activate`,
    `					return "ok"`,
    `				end if`,
    `			end repeat`,
    `		end repeat`,
    `	end repeat`,
    `end tell`,
    `return "none"`
  ].join(`
`);
}
function activateScript(bundleId) {
  if (!/^[A-Za-z0-9.\-]+$/.test(bundleId))
    throw new Error("unsafe bundle id");
  return `tell application id "${bundleId}" to activate`;
}
async function runOsascript(script) {
  const { stdout } = await execFileP("osascript", ["-e", script], { timeout: OSASCRIPT_TIMEOUT_MS });
  return String(stdout).trim();
}
async function ttyViaPs(pid) {
  try {
    const { stdout } = await execFileP("ps", ["-o", "tty=", "-p", String(pid)]);
    const trimmed = stdout.trim();
    return trimmed.length > 0 ? trimmed : undefined;
  } catch {
    return;
  }
}
function note(deps, event) {
  try {
    deps.trace?.(event);
  } catch {}
}
async function focusHerdr(pid, deps, ancestorsOf, commandOf) {
  const context = deps.context;
  if (!context) {
    note(deps, { event: "terminal-focus", pid, result: "ambiguous", reason: "herdr-ambiguous" });
    return { ok: false, reason: "herdr-ambiguous" };
  }
  let pane;
  try {
    const listed = await runExecFile("herdr", ["pane", "list"], { timeout: HERDR_TIMEOUT_MS }, deps);
    if ((listed.exitCode ?? 0) !== 0)
      throw new Error("herdr pane list failed");
    pane = correlateHerdrPane(context, parseHerdrPanes(String(listed.stdout)));
  } catch {
    note(deps, { event: "terminal-focus", pid, result: "unsupported", reason: "herdr-cli-failed" });
    return { ok: false, reason: "herdr-cli-failed" };
  }
  if (!pane) {
    note(deps, { event: "terminal-focus", pid, result: "ambiguous", reason: "herdr-ambiguous" });
    return { ok: false, reason: "herdr-ambiguous" };
  }
  if (!HERDR_TAB_ID.test(pane.tab_id)) {
    note(deps, { event: "terminal-focus", pid, result: "unsupported", reason: "herdr-cli-failed" });
    return { ok: false, reason: "herdr-cli-failed" };
  }
  try {
    const focused = await runExecFile("herdr", ["tab", "focus", pane.tab_id], { timeout: HERDR_TIMEOUT_MS }, deps);
    if ((focused.exitCode ?? 0) !== 0)
      throw new Error("herdr tab focus failed");
  } catch {
    note(deps, { event: "terminal-focus", pid, result: "unsupported", reason: "herdr-cli-failed" });
    return { ok: false, reason: "herdr-cli-failed" };
  }
  let app;
  try {
    const scanned = await runExecFile("ps", ["-axo", "pid=,tty=,args="], { timeout: HERDR_TIMEOUT_MS }, deps);
    if ((scanned.exitCode ?? 0) === 0) {
      const apps = new Map;
      for (const process2 of parsePsProcesses(testScopedProcessTable(String(scanned.stdout)))) {
        if (!isRealTty(process2.tty) || !isHerdrCommand(process2.command) || isHerdrServer(process2.command))
          continue;
        const owner = owningTerminalApp(process2.pid, ancestorsOf, commandOf);
        if (owner)
          apps.set(owner.bundleId, owner);
      }
      if (apps.size === 1)
        app = apps.values().next().value;
    }
  } catch {}
  if (!app) {
    note(deps, { event: "terminal-focus", pid, result: "focused", via: "herdr", reason: "focused-detached" });
    return { ok: true, via: "herdr", reason: "focused-detached" };
  }
  try {
    await (deps.osascript ?? runOsascript)(activateScript(app.bundleId));
    note(deps, { event: "terminal-focus", pid, result: "focused", via: "herdr", app: app.id, reason: "herdr-focused" });
    return { ok: true, via: "herdr", reason: "herdr-focused" };
  } catch {
    note(deps, { event: "terminal-focus", pid, result: "osascript-failed", app: app.id });
    return { ok: false, reason: "osascript-failed" };
  }
}
async function focusTerminalForPid(pid, deps = {}) {
  try {
    if ((deps.platform ?? PLATFORM) !== "darwin") {
      note(deps, { event: "terminal-focus", pid, result: "unsupported", why: "not-darwin" });
      return { ok: false, reason: "unsupported" };
    }
    const ancestorsOf = deps.ancestorsOf ?? pidAncestors;
    const commandOf = deps.commandOf ?? pidCommand;
    if (ancestryContainsHerdr(pid, ancestorsOf, commandOf)) {
      return await focusHerdr(pid, deps, ancestorsOf, commandOf);
    }
    let rawTty;
    try {
      rawTty = await (deps.ttyOf ?? ttyViaPs)(pid);
    } catch {
      rawTty = undefined;
    }
    const devPath = ttyDevicePath(rawTty);
    const app = owningTerminalApp(pid, ancestorsOf, commandOf);
    if (devPath === undefined && app?.ttyless !== true) {
      note(deps, { event: "terminal-focus", pid, result: "no-tty", tty: rawTty ?? "" });
      return { ok: false, reason: "no-tty" };
    }
    if (!app) {
      note(deps, { event: "terminal-focus", pid, result: "unsupported", why: "no-owning-app" });
      return { ok: false, reason: "unsupported" };
    }
    const osascript = deps.osascript ?? runOsascript;
    try {
      if (devPath !== undefined && (app.id === "terminal-app" || app.id === "iterm2")) {
        const script = app.id === "terminal-app" ? terminalAppScript(devPath) : iterm2Script(devPath);
        const out = await osascript(script);
        if (String(out).trim() === "ok") {
          const via = app.id === "terminal-app" ? "terminal-app" : "iterm2";
          note(deps, { event: "terminal-focus", pid, result: "focused", via, app: app.id });
          return { ok: true, via };
        }
      }
      await osascript(activateScript(app.bundleId));
      note(deps, { event: "terminal-focus", pid, result: "focused", via: "app-activate", app: app.id });
      return { ok: true, via: "app-activate" };
    } catch {
      note(deps, { event: "terminal-focus", pid, result: "osascript-failed", app: app.id });
      return { ok: false, reason: "osascript-failed" };
    }
  } catch {
    return { ok: false, reason: "osascript-failed" };
  }
}

// src/core/adapter.ts
var execFileP2 = promisify2(execFile2);
var claudeToolDetail = {
  Bash: "running",
  Edit: "editing",
  Write: "editing",
  MultiEdit: "editing",
  NotebookEdit: "editing",
  Read: "reading",
  Grep: "searching",
  Glob: "searching",
  WebFetch: "web",
  WebSearch: "web",
  Task: "delegating",
  TodoWrite: "planning"
};
var codexToolDetail = {
  shell: "running",
  local_shell: "running",
  apply_patch: "editing",
  view_image: "reading",
  web_search: "web",
  spawn_agent: "delegating",
  update_plan: "planning"
};
var USER_INPUT_DETAIL_MAX = 240;
function requestUserInputDetail(toolInput) {
  let parsed = toolInput;
  if (typeof parsed === "string") {
    try {
      parsed = JSON.parse(parsed);
    } catch {
      return;
    }
  }
  if (typeof parsed !== "object" || parsed === null)
    return;
  const questions = parsed.questions;
  if (!Array.isArray(questions) || questions.length === 0)
    return;
  const first = questions[0];
  if (typeof first !== "object" || first === null)
    return;
  const q = first;
  const question = typeof q.question === "string" ? q.question.replace(/\s+/g, " ").trim() : "";
  if (!question)
    return;
  const header = typeof q.header === "string" ? q.header.replace(/\s+/g, " ").trim() : "";
  const text = header && !question.toLowerCase().startsWith(`${header.toLowerCase()}:`) ? `${header}: ${question}` : question;
  return clipDetail(text);
}
function clipDetail(text) {
  const characters = Array.from(text);
  return characters.length <= USER_INPUT_DETAIL_MAX ? text : `${characters.slice(0, USER_INPUT_DETAIL_MAX - 1).join("")}…`;
}
var COMPUTER_USE_ACCESS_TOOL = "mcp__computer-use__request_access";
function computerUseAccessDetail(toolInput) {
  const apps = toolInput?.apps;
  if (!Array.isArray(apps))
    return;
  const names = apps.filter((a) => typeof a === "string").map((a) => a.replace(/\s+/g, " ").trim()).filter((a) => a.length > 0);
  return names.length > 0 ? clipDetail(`Use ${names.join(", ")}`) : undefined;
}
function aiTitleFromLines(lines) {
  for (let i = lines.length - 1;i >= 0; i--) {
    const line = lines[i];
    if (!line.includes('"ai-title"'))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    if (r.type !== "ai-title" || typeof r.aiTitle !== "string")
      continue;
    const cleaned = r.aiTitle.replace(/\s+/g, " ").trim();
    if (cleaned)
      return cleaned.slice(0, 80);
  }
  return;
}
function aiTitle(transcript) {
  return aiTitleFromLines(transcript.split(`
`));
}
function sessionTitle(transcript) {
  const lines = transcript.split(`
`);
  return aiTitleFromLines(lines) ?? firstUserPromptFromLines(lines);
}
var TITLE_TAIL_BYTES = 128 * 1024;
async function claudeSessionTitle(prefix, transcriptPath) {
  if (transcriptPath.length > 0) {
    try {
      const t = aiTitle(await readSuffix(transcriptPath, TITLE_TAIL_BYTES));
      if (t)
        return t;
    } catch {}
  }
  return prefix.length > 0 ? sessionTitle(prefix) : undefined;
}
function codexThreadName(indexContent, sessionId) {
  let found;
  for (const line of indexContent.split(`
`)) {
    if (!line.includes(sessionId))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    if (r.id !== sessionId || typeof r.thread_name !== "string")
      continue;
    const cleaned = r.thread_name.replace(/\s+/g, " ").trim();
    if (cleaned)
      found = truncateOnWord(cleaned);
  }
  return found;
}
var INDEX_SCAN_BYTES = 128 * 1024;
async function codexIndexTitle(sessionId, home = codexHome()) {
  try {
    const content = await readSuffix(join3(home, "session_index.jsonl"), INDEX_SCAN_BYTES);
    return codexThreadName(content, sessionId);
  } catch {
    return;
  }
}
function codexSessionTitle(transcript) {
  const lines = transcript.split(`
`);
  for (const line of lines) {
    if (!line.trim())
      continue;
    if (!line.includes('"user_message"'))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    if (r.type !== "event_msg")
      continue;
    const payload = r.payload;
    if (!payload || payload.type !== "user_message")
      continue;
    const message = payload.message;
    if (typeof message !== "string")
      continue;
    const cleaned = message.replace(/\s+/g, " ").trim();
    if (!cleaned || cleaned.startsWith("<") || /^\[[$@]/.test(cleaned))
      continue;
    return cleanPromptTitle(cleaned);
  }
  return;
}
var TITLE_MAX = 80;
function truncateOnWord(s, max = TITLE_MAX) {
  if (s.length <= max)
    return s;
  const slice = s.slice(0, max);
  const lastSpace = slice.lastIndexOf(" ");
  const cut = lastSpace > 0 ? slice.slice(0, lastSpace) : slice;
  return `${cut.replace(/[\s,;:.!?-]+$/, "")}…`;
}
function cleanPromptTitle(text) {
  const stripped = text.replace(/`+/g, "").replace(/\*{1,3}([^*]+?)\*{1,3}/g, "$1").replace(/_{1,3}([^_]+?)_{1,3}/g, "$1").replace(/~~([^~]+?)~~/g, "$1").replace(/^\s*#{1,6}\s+/gm, "").replace(/\s+/g, " ").trim();
  return truncateOnWord(stripped);
}
function firstUserPromptFromLines(lines) {
  for (const line of lines) {
    if (!line.trim())
      continue;
    if (!line.includes('"user"'))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    if (r.type !== "user")
      continue;
    if (r.isMeta === true)
      continue;
    const msg = r.message;
    const content = msg?.content;
    let text;
    if (typeof content === "string") {
      text = content;
    } else if (Array.isArray(content)) {
      const part = content.find((p) => typeof p === "object" && p !== null && p.type === "text");
      const t = part?.text;
      if (typeof t === "string")
        text = t;
    }
    if (typeof text !== "string")
      continue;
    const title = displayTitleFromUserText(text);
    if (title === undefined)
      continue;
    return title;
  }
  return;
}
function displayTitleFromUserText(text) {
  const cleaned = text.replace(/<system-reminder>[\s\S]*?<\/system-reminder>/g, "").replace(/\s+/g, " ").trim();
  if (!cleaned || cleaned.startsWith("<"))
    return;
  if (cleaned.startsWith("Caveat:"))
    return;
  if (cleaned.includes("<command-name>") || cleaned.includes("<local-command-stdout>"))
    return;
  const title = cleanPromptTitle(cleaned);
  return title.length > 0 ? title : undefined;
}
function firstUserPrompt(transcript) {
  return firstUserPromptFromLines(transcript.split(`
`));
}
var MODEL_TAIL_BYTES = 64 * 1024;
function assistantModelFromLine(line) {
  if (!line.includes('"assistant"') || !line.includes('"model"'))
    return;
  let row;
  try {
    row = JSON.parse(line);
  } catch {
    return;
  }
  if (typeof row !== "object" || row === null)
    return;
  const r = row;
  if (r.type !== "assistant")
    return;
  if (r.isSidechain === true)
    return;
  const model = r.message?.model;
  if (typeof model !== "string")
    return;
  const cleaned = model.trim();
  if (!cleaned || cleaned.startsWith("<"))
    return;
  return cleaned;
}
function lastAssistantModel(text) {
  const lines = text.split(`
`);
  for (let i = lines.length - 1;i >= 0; i--) {
    const m = assistantModelFromLine(lines[i]);
    if (m)
      return m;
  }
  return;
}
function firstAssistantModel(text) {
  for (const line of text.split(`
`)) {
    const m = assistantModelFromLine(line);
    if (m)
      return m;
  }
  return;
}
async function claudeSessionModel(prefix, transcriptPath) {
  if (transcriptPath.length > 0) {
    try {
      const m = lastAssistantModel(await readSuffix(transcriptPath, MODEL_TAIL_BYTES));
      if (m)
        return m;
    } catch {}
  }
  return prefix.length > 0 ? firstAssistantModel(prefix) : undefined;
}
function codexModelFromRollout(text) {
  const lines = text.split(`
`);
  for (let i = lines.length - 1;i >= 0; i--) {
    const line = lines[i];
    if (!line.includes("turn_context"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    if (r.type !== "turn_context")
      continue;
    const model = r.payload?.model;
    if (typeof model !== "string")
      continue;
    const cleaned = model.trim();
    if (cleaned)
      return cleaned;
  }
  return;
}
function codexConfigModel(toml) {
  for (const line of toml.split(`
`)) {
    if (/^\s*\[/.test(line))
      break;
    const m = line.match(/^\s*model\s*=\s*(.*)$/);
    if (!m)
      continue;
    const rest = m[1].trim();
    const dq = rest.match(/^"((?:[^"\\]|\\.)*)"/);
    if (dq) {
      try {
        const v = JSON.parse(`"${dq[1]}"`);
        if (v.length > 0)
          return v;
      } catch {}
      return;
    }
    const sq = rest.match(/^'([^']*)'/);
    if (sq && sq[1].length > 0)
      return sq[1];
    return;
  }
  return;
}
async function codexSessionModel(input, prefix, transcriptPath, home = codexHome()) {
  if (typeof input.model === "string" && input.model.trim().length > 0)
    return input.model.trim();
  if (transcriptPath.length > 0) {
    try {
      const m = codexModelFromRollout(await readSuffix(transcriptPath, MODEL_TAIL_BYTES));
      if (m)
        return m;
    } catch {}
  }
  if (prefix.length > 0) {
    const m = codexModelFromRollout(prefix);
    if (m)
      return m;
  }
  try {
    return codexConfigModel(await readFile3(join3(home, "config.toml"), "utf8"));
  } catch {
    return;
  }
}
var INTERRUPT_MARKER = "[Request interrupted by user";
var CODEX_TURN_EVENTS = new Set(["task_started", "task_complete", "turn_aborted"]);
var CODEX_ABORT_EVENT = "turn_aborted";
function lastTurnLine(text) {
  const lines = text.split(`
`);
  for (let i = lines.length - 1;i >= 0; i--) {
    const line = lines[i];
    if (!line.trim())
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const t = row.type;
    if (t === "user" || t === "assistant")
      return line;
  }
  return null;
}
function hasInterruptMarker(line) {
  let row;
  try {
    row = JSON.parse(line);
  } catch {
    return false;
  }
  if (typeof row !== "object" || row === null)
    return false;
  if (row.type !== "user")
    return false;
  const message = row.message;
  const content = typeof message === "object" && message !== null ? message.content : message;
  const texts = Array.isArray(content) ? content.map((part) => {
    const p = part;
    return p !== null && typeof p === "object" && p.type === "text" ? p.text : undefined;
  }) : [content];
  return texts.some((t) => typeof t === "string" && t.trimStart().startsWith(INTERRUPT_MARKER));
}
function codexLastTurnEvent(text) {
  const lines = text.split(`
`);
  for (let i = lines.length - 1;i >= 0; i--) {
    const line = lines[i];
    if (!line.trim())
      continue;
    if (!line.includes("event_msg"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    if (r.type !== "event_msg")
      continue;
    const payload = r.payload;
    const t = payload?.type;
    if (typeof t === "string" && CODEX_TURN_EVENTS.has(t))
      return t;
  }
  return null;
}
var CODEX_APPROVAL_REQUEST_EVENTS = new Set(["exec_approval_request", "apply_patch_approval_request"]);
var CODEX_USER_INPUT_TOOL = "request_user_input";
var CODEX_APPROVAL_RESOLUTION_EVENTS = new Set(["exec_command_end", "patch_apply_end", "task_complete", "turn_aborted", "task_started", "user_message"]);
var CODEX_APPROVAL_RESOLUTION_ITEMS = new Set(["function_call_output", "custom_tool_call_output"]);
function codexTailPendingApproval(tail) {
  const lines = tail.split(`
`);
  for (let i = lines.length - 1;i >= 0; i--) {
    const line = lines[i];
    if (!line.trim())
      continue;
    if (!line.includes("event_msg") && !line.includes("response_item"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    const payload = r.payload;
    const ptype = typeof payload?.type === "string" ? payload.type : undefined;
    if (!ptype)
      continue;
    if (r.type === "event_msg") {
      if (CODEX_APPROVAL_REQUEST_EVENTS.has(ptype))
        return true;
      if (CODEX_APPROVAL_RESOLUTION_EVENTS.has(ptype))
        return false;
    } else if (r.type === "response_item") {
      if (ptype === "function_call" && payload?.name === CODEX_USER_INPUT_TOOL) {
        return true;
      }
      if (CODEX_APPROVAL_RESOLUTION_ITEMS.has(ptype)) {
        return false;
      }
    }
  }
  return false;
}
function codexProposedPlanText(text) {
  return codexProposedPlanMarkdown(text) !== undefined;
}
function codexProposedPlanMarkdown(text) {
  if (typeof text !== "string")
    return;
  const trimmed = text.trim();
  const open = "<proposed_plan>";
  const close = "</proposed_plan>";
  if (!trimmed.startsWith(open) || !trimmed.endsWith(close))
    return;
  return trimmed.slice(open.length, -close.length).trim();
}
function codexFinalProposedPlan(row) {
  const payload = row.payload;
  if (!payload || payload.phase !== "final_answer")
    return;
  let text = "";
  if (row.type === "response_item" && payload.type === "message" && payload.role === "assistant") {
    const content = payload.content;
    if (!Array.isArray(content))
      return;
    text = content.map((part) => {
      if (typeof part !== "object" || part === null)
        return "";
      const p = part;
      return p.type === "output_text" && typeof p.text === "string" ? p.text : "";
    }).join("");
  } else if (row.type === "event_msg" && payload.type === "agent_message") {
    text = typeof payload.message === "string" ? payload.message : "";
  } else {
    return;
  }
  return codexProposedPlanMarkdown(text);
}
function codexPlanPickerTailAnalysis(tail) {
  let state = "none";
  let plan;
  let finalPlanInTurn;
  for (const line of tail.split(`
`)) {
    if (!line.trim())
      continue;
    if (!line.includes("event_msg") && !line.includes("response_item"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    const finalPlan = codexFinalProposedPlan(r);
    if (finalPlan !== undefined) {
      finalPlanInTurn = finalPlan;
      continue;
    }
    if (r.type !== "event_msg")
      continue;
    const ptype = r.payload?.type;
    if (ptype === "task_complete") {
      if (finalPlanInTurn !== undefined) {
        state = "pending";
        plan = finalPlanInTurn;
      }
      finalPlanInTurn = undefined;
    } else if (ptype === "task_started" || ptype === "user_message") {
      if (state === "pending") {
        state = "resolved";
        plan = undefined;
      }
      finalPlanInTurn = undefined;
    } else if (ptype === "turn_aborted") {
      finalPlanInTurn = undefined;
    }
  }
  return { state, ...state === "pending" && plan !== undefined ? { plan } : {}, incompleteFinalPlan: finalPlanInTurn !== undefined };
}
function codexPlanPickerStateFromTail(tail) {
  return codexPlanPickerTailAnalysis(tail).state;
}
function codexTailPendingUserInput(tail) {
  const lines = tail.split(`
`);
  for (let i = lines.length - 1;i >= 0; i--) {
    const line = lines[i];
    if (!line.trim())
      continue;
    if (!line.includes("event_msg") && !line.includes("response_item"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    const payload = r.payload;
    const ptype = typeof payload?.type === "string" ? payload.type : undefined;
    if (!ptype)
      continue;
    if (r.type === "event_msg") {
      if (CODEX_APPROVAL_REQUEST_EVENTS.has(ptype))
        return;
      if (CODEX_APPROVAL_RESOLUTION_EVENTS.has(ptype))
        return;
    } else if (r.type === "response_item") {
      if (ptype === "function_call" && payload?.name === CODEX_USER_INPUT_TOOL) {
        const detail = requestUserInputDetail(payload.arguments);
        return { kind: "userInput", ...detail ? { detail } : {} };
      }
      if (CODEX_APPROVAL_RESOLUTION_ITEMS.has(ptype))
        return;
    }
  }
  return;
}
function codexTailPendingUserInputDetail(tail) {
  return codexTailPendingUserInput(tail)?.detail;
}
function codexTailPendingAttentionKind(tail) {
  return codexTailPendingUserInput(tail)?.kind;
}
var CLAUDE_USER_BLOCKING_TOOLS = new Set(["AskUserQuestion", "ExitPlanMode"]);
function blockingToolUseId(assistantRow) {
  const content = assistantRow.message?.content;
  if (!Array.isArray(content))
    return;
  for (const part of content) {
    if (typeof part !== "object" || part === null)
      continue;
    const p = part;
    if (p.type !== "tool_use" || typeof p.name !== "string" || !CLAUDE_USER_BLOCKING_TOOLS.has(p.name))
      continue;
    if (typeof p.id === "string" && p.id.length > 0)
      return p.id;
  }
  return;
}
function hasToolResultFor(row, id) {
  const content = row.message?.content;
  if (!Array.isArray(content))
    return false;
  for (const part of content) {
    if (typeof part !== "object" || part === null)
      continue;
    const p = part;
    if (p.type === "tool_result" && p.tool_use_id === id)
      return true;
  }
  return false;
}
function claudeTailPendingApproval(tail) {
  const rows = [];
  for (const line of tail.split(`
`)) {
    if (!line.trim())
      continue;
    if (!line.includes("tool_use") && !line.includes("tool_result"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    if (r.isSidechain === true)
      continue;
    rows.push(r);
  }
  for (let i = rows.length - 1;i >= 0; i--) {
    if (rows[i].type !== "assistant")
      continue;
    const id = blockingToolUseId(rows[i]);
    if (!id)
      return false;
    for (let j = i + 1;j < rows.length; j++)
      if (hasToolResultFor(rows[j], id))
        return false;
    return true;
  }
  return false;
}
var CLAUDE_HEADLESS_ARG_TOKENS = new Set(["-p", "--print", "--output-format"]);
var CLAUDE_SELF_DAEMON_MARKERS = [
  "daemon run --origin transient",
  "bg-pty-host",
  "bg-spare"
];
var CLAUDE_LAUNCHER_MARKERS = ["claude-mem", "worker-service"];
var CLAUDE_DESKTOP_ENTRYPOINT = "claude-desktop";
var CLAUDE_DESKTOP_BUNDLED_PATH_PARTS = [
  "/Library/Application Support/Claude/claude-code/",
  "/claude.app/Contents/MacOS/claude"
];
var CLAUDE_DESKTOP_LAUNCHER = "Claude.app/Contents/Helpers/disclaimer";
function cursorHostInvocation(input, env = process.env) {
  return env.CURSOR_VERSION !== undefined || typeof input === "object" && input !== null && "cursor_version" in input;
}
function devinHostInvocation(input, env = process.env) {
  return env.DEVIN_PROJECT_DIR !== undefined && typeof input === "object" && input !== null && !Array.isArray(input) && !("transcript_path" in input);
}
function claudeDesktopInvocation(selfArgs, ancestorArgs, entrypoint) {
  if (entrypoint === CLAUDE_DESKTOP_ENTRYPOINT)
    return true;
  if (typeof selfArgs !== "string" || selfArgs.length === 0)
    return false;
  if (!CLAUDE_DESKTOP_BUNDLED_PATH_PARTS.every((part) => selfArgs.includes(part)))
    return false;
  return ancestorArgs.some((a) => typeof a === "string" && a.includes(CLAUDE_DESKTOP_LAUNCHER));
}
function claudeForkResumePredecessor(command) {
  if (typeof command !== "string" || command.length === 0)
    return;
  const tokens = command.trim().split(/\s+/);
  if (!tokens.includes("--fork-session") || !tokens.includes("--reply-on-resume"))
    return;
  const match = /(?:^|\s)--resume(?:=|\s+)(?:"([^"]+)"|'([^']+)'|(\S+))/.exec(command);
  const resume = match?.[1] ?? match?.[2] ?? match?.[3];
  if (!resume || !resume.endsWith(".jsonl"))
    return;
  const id = basename2(resume, ".jsonl");
  return /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id) ? id : undefined;
}
function claudeHeadlessInvocation(selfArgs, ancestorArgs, entrypoint) {
  const chain = [selfArgs, ...ancestorArgs].filter((s) => typeof s === "string" && s.length > 0);
  const isRing = (args) => CLAUDE_SELF_DAEMON_MARKERS.some((m) => args.includes(m));
  const ringTop = chain.length - 1 - [...chain].reverse().findIndex(isRing);
  if (ringTop < chain.length) {
    const owner = chain[ringTop + 1]?.trim().split(/\s+/) ?? [];
    if (basename2(owner[0] ?? "") !== "claude" || owner.some((tok) => CLAUDE_HEADLESS_ARG_TOKENS.has(tok)))
      return true;
  }
  const tokens = typeof selfArgs === "string" ? selfArgs.trim().split(/\s+/) : [];
  if (tokens.includes("--fork-session") && tokens.includes("--reply-on-resume"))
    return true;
  if (claudeDesktopInvocation(selfArgs, ancestorArgs, entrypoint))
    return false;
  if (chain.some((args) => CLAUDE_LAUNCHER_MARKERS.some((m) => args.includes(m))))
    return true;
  return tokens.some((tok) => CLAUDE_HEADLESS_ARG_TOKENS.has(tok));
}
var CODEX_ROLLOUT_IDLE_SILENCE_MS = 30000;
var CODEX_TURN_OPEN_EVENT = "task_started";
function codexTurnActiveFromTail(tail, silentForMs) {
  const last = codexLastTurnEvent(tail);
  if (last === CODEX_TURN_OPEN_EVENT)
    return true;
  if (last !== null)
    return false;
  if (silentForMs >= CODEX_ROLLOUT_IDLE_SILENCE_MS)
    return false;
  return tail.includes('"response_item"') || tail.includes('"event_msg"');
}
var TURN_STATE_TAIL_BYTES = 8 * 1024;
var PLAN_PICKER_TAIL_BYTES = 64 * 1024;
function rolloutPathFromLsof(output) {
  for (const line of output.split(`
`)) {
    if (!line.startsWith("n"))
      continue;
    const path = line.slice(1);
    const name = basename2(path);
    if (name.startsWith("rollout-") && name.endsWith(".jsonl"))
      return path;
  }
  return;
}
async function rolloutViaLsof(pid) {
  try {
    const { stdout } = await execFileP2("lsof", ["-a", "-p", String(pid), "-Fn"]);
    return rolloutPathFromLsof(stdout);
  } catch {
    return;
  }
}
function rolloutMetaField(head, key) {
  for (const line of head.split(`
`)) {
    if (!line.includes("session_meta"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    if (r.type !== "session_meta")
      continue;
    const value = r.payload?.[key];
    if (typeof value === "string" && value.length > 0)
      return value;
  }
  return;
}
function rolloutMetaCwd(head) {
  return rolloutMetaField(head, "cwd");
}
function rolloutMetaOriginator(head) {
  return rolloutMetaField(head, "originator");
}
var ROLLOUT_SCAN_MAX_DAYS = 10;
var ROLLOUT_SCAN_MAX_HEADS = 40;
var ROLLOUT_META_HEAD_BYTES = 64 * 1024;
async function listNumericDirsDesc(path) {
  try {
    return (await readdir3(path)).filter((n) => /^\d+$/.test(n)).sort((a, b) => b.localeCompare(a));
  } catch {
    return [];
  }
}
async function codexNewestRolloutForCwd(cwd, home = codexHome()) {
  const sessions = join3(home, "sessions");
  const candidates = [];
  let days = 0;
  outer:
    for (const y of await listNumericDirsDesc(sessions)) {
      for (const m of await listNumericDirsDesc(join3(sessions, y))) {
        for (const d of await listNumericDirsDesc(join3(sessions, y, m))) {
          const dir = join3(sessions, y, m, d);
          let names;
          try {
            names = await readdir3(dir);
          } catch {
            continue;
          }
          for (const n of names) {
            if (!n.startsWith("rollout-") || !n.endsWith(".jsonl"))
              continue;
            const path = join3(dir, n);
            try {
              candidates.push({ path, mtime: (await stat3(path)).mtimeMs });
            } catch {}
          }
          if (++days >= ROLLOUT_SCAN_MAX_DAYS)
            break outer;
        }
      }
    }
  candidates.sort((a, b) => b.mtime - a.mtime);
  for (const c of candidates.slice(0, ROLLOUT_SCAN_MAX_HEADS)) {
    try {
      if (rolloutMetaCwd(await readPrefix(c.path, ROLLOUT_META_HEAD_BYTES)) === cwd)
        return c.path;
    } catch {}
  }
  return;
}
async function codexRolloutForPid(pid, deps) {
  let rollout = await (deps.rolloutOf ?? rolloutViaLsof)(pid);
  if (!rollout) {
    const cwd = await (deps.cwdOf ?? cwdViaLsof)(pid);
    if (cwd)
      rollout = await (deps.rolloutForCwd ?? codexNewestRolloutForCwd)(cwd);
  }
  return rollout;
}
async function codexPidTurnActive(pid, deps = {}) {
  try {
    const rollout = await codexRolloutForPid(pid, deps);
    if (!rollout)
      return false;
    const tail = await (deps.readTail ?? readSuffix)(rollout, TURN_STATE_TAIL_BYTES);
    const mtime = await (deps.mtimeOf ?? (async (p) => (await stat3(p)).mtimeMs))(rollout);
    return codexTurnActiveFromTail(tail, (deps.now ?? Date.now)() - mtime);
  } catch {
    return false;
  }
}
async function codexPidPlanPickerAnalysis(pid, deps) {
  try {
    if (!(deps.isAlive ?? pidAlive)(pid))
      return { state: "exited", incompleteFinalPlan: false };
    const rollout = await codexRolloutForPid(pid, deps);
    if (!rollout)
      return { state: "unknown", incompleteFinalPlan: false };
    const tail = await (deps.readTail ?? readSuffix)(rollout, PLAN_PICKER_TAIL_BYTES);
    const analysis = codexPlanPickerTailAnalysis(tail);
    return {
      state: analysis.incompleteFinalPlan ? "incomplete" : analysis.state,
      ...!analysis.incompleteFinalPlan && analysis.plan !== undefined ? { plan: analysis.plan } : {},
      incompleteFinalPlan: analysis.incompleteFinalPlan
    };
  } catch {
    return { state: "unknown", incompleteFinalPlan: false };
  }
}
async function codexPidPlanPickerState(pid, deps = {}) {
  return (await codexPidPlanPickerAnalysis(pid, deps)).state;
}
async function codexPidPlanPickerEvidence(pid, deps = {}) {
  const { state, plan } = await codexPidPlanPickerAnalysis(pid, deps);
  return { state, ...state === "pending" && plan !== undefined ? { plan } : {} };
}
function codexSentinelSessionId(pid) {
  return `codex-pid-${pid}`;
}
function parseCodexProcs(psOutput) {
  const rows = [];
  for (const line of psOutput.split(`
`)) {
    const m = line.match(/^\s*(\d+)\s+(\S+)\s+(.*)$/);
    if (!m)
      continue;
    const pid = Number.parseInt(m[1], 10);
    if (!Number.isFinite(pid))
      continue;
    rows.push({ pid, tty: m[2], args: m[3] });
  }
  return rows;
}
function codexTuiCandidates(rows, knownPids) {
  const out = [];
  for (const r of rows) {
    if (knownPids.has(r.pid))
      continue;
    const tokens = r.args.trim().split(/\s+/);
    if (basename2(tokens[0] ?? "") !== "codex")
      continue;
    if (!isRealTty(r.tty))
      continue;
    if (tokens.slice(1).includes("exec"))
      continue;
    out.push({ pid: r.pid, tty: r.tty });
  }
  return out;
}
function filterCodexTuis(rows, knownPids) {
  return codexTuiCandidates(rows, knownPids).map(({ pid }) => ({ pid }));
}
var CODEX_DESKTOP_ORIGINATORS = new Set(["Codex Desktop", "codex_work_desktop"]);
function codexDesktopOriginator(head) {
  const originator = rolloutMetaOriginator(head);
  return originator !== undefined && CODEX_DESKTOP_ORIGINATORS.has(originator);
}
function codexDesktopAppPid(rows) {
  const matched = rows.filter((r) => /\/ChatGPT\.app\/Contents\/MacOS\//.test(r.args));
  return matched.length === 1 ? matched[0].pid : undefined;
}
function labelFromCwd(cwd) {
  if (!cwd)
    return "session";
  const b = basename2(cwd);
  return b.length > 0 ? b : "session";
}
async function runPs() {
  const { stdout } = await execFileP2("ps", ["-axo", "pid=,tty=,args="]);
  return testScopedProcessTable(stdout);
}
async function cwdViaLsof(pid) {
  try {
    const { stdout } = await execFileP2("lsof", ["-a", "-p", String(pid), "-d", "cwd", "-Fn"]);
    for (const line of stdout.split(`
`))
      if (line.startsWith("n"))
        return line.slice(1);
    return;
  } catch {
    return;
  }
}
async function processStartedAtViaPs(pid) {
  try {
    const { stdout } = await execFileP2("ps", ["-p", String(pid), "-o", "lstart="]);
    const value = Date.parse(stdout.trim());
    return Number.isFinite(value) ? value : undefined;
  } catch {
    return;
  }
}
async function codexDiscoverLive(known, deps = {}) {
  const ps = deps.ps ?? runPs;
  const cwdOf = deps.cwdOf ?? cwdViaLsof;
  const startedAtOf = deps.startedAtOf ?? processStartedAtViaPs;
  const turnActive = deps.turnActive ?? codexPidTurnActive;
  let output;
  try {
    output = await ps();
  } catch {
    return [];
  }
  const retiredOwners = known.filter((r) => r.agent === "codex" && typeof r.retiredAt === "number" && Number.isFinite(r.retiredAt));
  const knownPids = new Set(known.filter((r) => !retiredOwners.includes(r)).flatMap((r) => [r.pid, r.tuiPid]).filter((p) => typeof p === "number" && Number.isFinite(p)));
  const tuis = filterCodexTuis(parseCodexProcs(output), knownPids);
  const out = [];
  for (const { pid } of tuis) {
    const cwd = await cwdOf(pid);
    const startedAt = await startedAtOf(pid);
    const retiredOwner = retiredOwners.find((r) => r.tuiPid === pid || r.pid === pid);
    if (retiredOwner && typeof startedAt === "number" && Number.isFinite(startedAt) && startedAt <= retiredOwner.retiredAt)
      continue;
    const label = labelFromCwd(cwd);
    const folderKey = folderKeyFromCwd(cwd);
    let active = false;
    try {
      active = await turnActive(pid);
    } catch {}
    out.push({
      pid,
      sessionId: codexSentinelSessionId(pid),
      title: label,
      label,
      idle: !active,
      ...folderKey ? { folderKey } : {},
      ...cwd ? { cwd } : {},
      ...typeof startedAt === "number" && Number.isFinite(startedAt) ? { startedAt } : {}
    });
  }
  return out;
}
async function ttyViaPs2(pid) {
  try {
    const { stdout } = await execFileP2("ps", ["-o", "tty=", "-p", String(pid)]);
    const trimmed = stdout.trim();
    return trimmed.length > 0 ? trimmed : undefined;
  } catch {
    return;
  }
}
async function startTimeViaPs(pid) {
  try {
    const { stdout } = await execFileP2("ps", ["-o", "lstart=", "-p", String(pid)]);
    const parsed = Date.parse(stdout.trim());
    return Number.isFinite(parsed) ? parsed : undefined;
  } catch {
    return;
  }
}
function noteLocate(deps, reason) {
  try {
    deps.note?.(reason);
  } catch {}
}
function sentinelPid(sessionId) {
  const m = /^codex-pid-(\d+)$/.exec(sessionId);
  if (!m)
    return;
  const pid = Number.parseInt(m[1], 10);
  return Number.isFinite(pid) ? pid : undefined;
}
async function codexSessionIsDesktop(record, deps) {
  const rollout = record.transcript;
  if (typeof rollout !== "string" || rollout.length === 0)
    return false;
  try {
    return codexDesktopOriginator(await (deps.readHead ?? readPrefix)(rollout, ROLLOUT_META_HEAD_BYTES));
  } catch {
    return false;
  }
}
async function codexLocateTuiPid(ctx, deps = {}) {
  try {
    let output;
    try {
      output = await (deps.ps ?? runPs)();
    } catch {
      noteLocate(deps, "error");
      return;
    }
    const rows = parseCodexProcs(output);
    const candidates = codexTuiCandidates(rows, new Set);
    const pids = new Set(candidates.map((c) => c.pid));
    if (typeof ctx.record.pid === "number" && Number.isFinite(ctx.record.pid) && pids.has(ctx.record.pid)) {
      noteLocate(deps, "record-pid");
      return ctx.record.pid;
    }
    const sentinel = sentinelPid(ctx.sessionId);
    if (sentinel !== undefined && pids.has(sentinel)) {
      noteLocate(deps, "sentinel-pid");
      return sentinel;
    }
    if (await codexSessionIsDesktop(ctx.record, deps)) {
      const appPid = codexDesktopAppPid(rows);
      if (appPid !== undefined) {
        noteLocate(deps, "desktop-app");
        return appPid;
      }
      noteLocate(deps, "no-candidate");
      return;
    }
    if (candidates.length === 0) {
      noteLocate(deps, "no-candidate");
      return;
    }
    let subset = candidates;
    const cwd = ctx.record.origin?.cwd;
    if (typeof cwd === "string" && cwd.length > 0) {
      const cwdOf = deps.cwdOf ?? cwdViaLsof;
      const matched = [];
      for (const c of candidates) {
        let candidateCwd;
        try {
          candidateCwd = await cwdOf(c.pid);
        } catch {
          candidateCwd = undefined;
        }
        if (candidateCwd === cwd)
          matched.push(c);
      }
      if (matched.length === 1) {
        noteLocate(deps, "cwd-unique");
        return matched[0].pid;
      }
      subset = matched;
    }
    const startedAt = ctx.record.sessionStartedAt;
    if (subset.length > 1 && typeof startedAt === "number" && Number.isFinite(startedAt)) {
      const startTimeOf = deps.startTimeOf ?? startTimeViaPs;
      let best;
      let tied = false;
      for (const c of subset) {
        let started;
        try {
          started = await startTimeOf(c.pid);
        } catch {
          started = undefined;
        }
        if (typeof started !== "number" || !Number.isFinite(started))
          continue;
        const delta = Math.abs(started - startedAt);
        if (best === undefined || delta < best.delta) {
          best = { pid: c.pid, delta };
          tied = false;
        } else if (delta === best.delta) {
          tied = true;
        }
      }
      if (best !== undefined && !tied) {
        noteLocate(deps, "start-time");
        return best.pid;
      }
      noteLocate(deps, "ambiguous");
      return;
    }
    if (subset.length > 1) {
      noteLocate(deps, "ambiguous");
      return;
    }
    if (candidates.length === 1) {
      noteLocate(deps, "only-candidate");
      return candidates[0].pid;
    }
    noteLocate(deps, "ambiguous");
    return;
  } catch {
    noteLocate(deps, "error");
    return;
  }
}
async function claudeLocateTuiPid(ctx, deps = {}) {
  try {
    const pid = ctx.record.pid;
    if (typeof pid !== "number" || !Number.isFinite(pid) || pid <= 0) {
      noteLocate(deps, "no-candidate");
      return;
    }
    const ancestorsOf = deps.ancestorsOf ?? pidAncestors;
    const commandOf = deps.commandOf ?? pidCommand;
    if (ancestryContainsHerdr(pid, ancestorsOf, commandOf)) {
      noteLocate(deps, "record-pid");
      return pid;
    }
    if (owningTerminalApp(pid, ancestorsOf, commandOf)?.ttyless === true) {
      noteLocate(deps, "record-pid");
      return pid;
    }
    let tty;
    try {
      tty = await (deps.ttyOf ?? ttyViaPs2)(pid);
    } catch {
      tty = undefined;
    }
    if (typeof tty !== "string" || !isRealTty(tty.trim())) {
      noteLocate(deps, "no-candidate");
      return;
    }
    noteLocate(deps, "record-pid");
    return pid;
  } catch {
    noteLocate(deps, "error");
    return;
  }
}
function claudeClearPredecessor(sessionId, hookPid, tracked) {
  return tracked.filter((t) => t.sessionId !== sessionId && t.provisional !== true && agentKindOf(t.agent) === "claude" && typeof t.pid === "number" && Number.isFinite(t.pid) && t.pid === hookPid).sort((a, b) => (b.ts ?? 0) - (a.ts ?? 0))[0]?.sessionId;
}
function codexChildSessionGhost(sessionId, transcriptPrefix, hookPid, tracked) {
  if (transcriptPrefix.trim().length > 0)
    return false;
  return tracked.some((t) => t.sessionId !== sessionId && t.provisional !== true && t.agent === "codex" && typeof t.pid === "number" && Number.isFinite(t.pid) && t.pid === hookPid);
}
async function codexRolloutExistsForSession(sessionId, home = codexHome()) {
  if (sessionId.length === 0)
    return false;
  const sessions = join3(home, "sessions");
  let days = 0;
  for (const y of await listNumericDirsDesc(sessions)) {
    for (const m of await listNumericDirsDesc(join3(sessions, y))) {
      for (const d of await listNumericDirsDesc(join3(sessions, y, m))) {
        let names;
        try {
          names = await readdir3(join3(sessions, y, m, d));
        } catch {
          names = [];
        }
        if (names.some((n) => n.startsWith("rollout-") && n.endsWith(".jsonl") && n.includes(sessionId)))
          return true;
        if (++days >= ROLLOUT_SCAN_MAX_DAYS)
          return false;
      }
    }
  }
  return false;
}
function codexSubagentSource(source) {
  return source === "subagent" || typeof source === "object" && source !== null && Object.prototype.hasOwnProperty.call(source, "subagent");
}
function codexRolloutCreationEvidence(prefix) {
  let subagent = false;
  let hasUserMessage = false;
  let headlessExec = false;
  for (const line of prefix.split(`
`)) {
    if (!line.trim())
      continue;
    if (!line.includes("session_meta") && !line.includes("user_message"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const r = row;
    const payload = r.payload;
    if (r.type === "session_meta") {
      if (codexSubagentSource(payload?.source ?? r.source))
        subagent = true;
      if (payload?.originator === "codex_exec" || payload?.source === "exec")
        headlessExec = true;
    }
    if (r.type === "event_msg" && payload?.type === "user_message")
      hasUserMessage = true;
  }
  return { subagent, hasUserMessage, headlessExec };
}
async function codexSessionCreationSuppression(sessionId, transcriptPrefix, transcriptPath, input = {}, deps = {}) {
  const evidence = codexRolloutCreationEvidence(transcriptPrefix);
  if (evidence.subagent) {
    return {
      guard: "codex-subagent-rollout",
      reason: "session_meta.source is a subagent variant"
    };
  }
  if (evidence.headlessExec) {
    return {
      guard: "codex-headless-exec",
      reason: "session_meta identifies a non-interactive codex exec run"
    };
  }
  const hookName = typeof input.hook_event_name === "string" ? input.hook_event_name : "";
  const hookPrompt = hookName === "UserPromptSubmit" && typeof input.prompt === "string" && input.prompt.trim().length > 0;
  if (!evidence.hasUserMessage && !hookPrompt) {
    return {
      guard: "codex-promptless-rollout",
      reason: "no rollout user_message or UserPromptSubmit prompt yet"
    };
  }
  if (transcriptPrefix.trim().length > 0)
    return null;
  if (transcriptPath.length > 0) {
    try {
      await (deps.statOf ?? stat3)(transcriptPath);
      return null;
    } catch {}
  }
  try {
    if (await (deps.rolloutExists ?? codexRolloutExistsForSession)(sessionId))
      return null;
  } catch {}
  return {
    guard: "codex-internal-no-rollout",
    reason: "hook prompt exists but no transcript file or rollout can be found"
  };
}
async function codexInternalSessionGhost(sessionId, transcriptPrefix, transcriptPath, deps = {}, input = {}) {
  return await codexSessionCreationSuppression(sessionId, transcriptPrefix, transcriptPath, input, deps) !== null;
}
function findProvisionalForPid(provisionals, hookPid, ancestorsOf) {
  for (const p of provisionals)
    if (p.pid === hookPid)
      return p.sessionId;
  const chain = new Set(ancestorsOf(hookPid));
  for (const p of provisionals)
    if (chain.has(p.pid))
      return p.sessionId;
  return null;
}
var claudeAdapter = {
  kind: "claude",
  allowMode: true,
  answerExtras: true,
  async title({ prefix, input, transcriptPath }) {
    const fromTranscript = await claudeSessionTitle(prefix, transcriptPath ?? "");
    if (fromTranscript)
      return fromTranscript;
    if (typeof input.prompt === "string" && input.prompt.length > 0) {
      const hookName = typeof input.hook_event_name === "string" ? input.hook_event_name : "";
      if (hookName === "UserPromptSubmit")
        return displayTitleFromUserText(input.prompt);
    }
    return;
  },
  model({ prefix, transcriptPath }) {
    return claudeSessionModel(prefix, transcriptPath);
  },
  detectInterrupt(tail) {
    const line = lastTurnLine(tail);
    return line !== null && hasInterruptMarker(line);
  },
  tailShowsPendingApproval(tail) {
    return claudeTailPendingApproval(tail);
  },
  isHeadlessInvocation({ pid, ancestorsOf, commandOf }) {
    return claudeHeadlessInvocation(commandOf(pid), ancestorsOf(pid).map((p) => commandOf(p)), process.env.CLAUDE_CODE_ENTRYPOINT);
  },
  isDesktopInvocation({ pid, ancestorsOf, commandOf }) {
    return claudeDesktopInvocation(commandOf(pid), ancestorsOf(pid).map((p) => commandOf(p)), process.env.CLAUDE_CODE_ENTRYPOINT);
  },
  forkResumePredecessor(command) {
    return claudeForkResumePredecessor(command);
  },
  clearPredecessor({ sessionId, hookPid, tracked }) {
    return claudeClearPredecessor(sessionId, hookPid, tracked);
  },
  sessionsDir: () => `${process.env.HOME}/.claude/projects`,
  sessionMatch: (name) => name.endsWith(".jsonl"),
  hookStampPath: () => lastHookPath("claude"),
  hooksNotFiringHint: "  run /plugin in Claude Code, check the nomo plugin is enabled, then restart Claude Code",
  toolDetail: claudeToolDetail,
  blobAgentFields: {},
  locateTuiPid: (ctx, deps) => claudeLocateTuiPid(ctx, deps),
  interrupt: "hook-flag"
};
var codexAdapter = {
  kind: "codex",
  answerExtras: "other",
  titleRepair: { due: (record) => typeof record.title !== "string" || record.title.length === 0 },
  async title({ sessionId, prefix, input }) {
    const indexTitle = await codexIndexTitle(sessionId);
    if (indexTitle)
      return indexTitle;
    let title;
    if (prefix.length > 0)
      title = codexSessionTitle(prefix);
    if (title === undefined && typeof input.prompt === "string" && input.prompt.length > 0) {
      const hookName = typeof input.hook_event_name === "string" ? input.hook_event_name : "";
      if (hookName === "UserPromptSubmit")
        title = cleanPromptTitle(input.prompt);
    }
    return title;
  },
  model({ input, prefix, transcriptPath }) {
    return codexSessionModel(input, prefix, transcriptPath);
  },
  detectInterrupt(tail) {
    return codexLastTurnEvent(tail) === CODEX_ABORT_EVENT;
  },
  tailShowsPendingApproval(tail) {
    return codexTailPendingApproval(tail);
  },
  tailPendingAttentionDetail(tail) {
    return codexTailPendingUserInputDetail(tail);
  },
  tailPendingAttentionKind(tail) {
    return codexTailPendingAttentionKind(tail);
  },
  completedTurnWaitState({ pid, transcriptPath }) {
    return codexPidPlanPickerState(pid, transcriptPath ? { rolloutOf: async () => transcriptPath } : {});
  },
  completedTurnWaitEvidence({ pid, transcriptPath }) {
    return codexPidPlanPickerEvidence(pid, transcriptPath ? { rolloutOf: async () => transcriptPath } : {});
  },
  isChildSessionGhost({ sessionId, prefix, hookPid, tracked }) {
    return codexChildSessionGhost(sessionId, prefix, hookPid, tracked);
  },
  isInternalSessionGhost({ sessionId, prefix, transcriptPath }) {
    return codexInternalSessionGhost(sessionId, prefix, transcriptPath);
  },
  sessionCreationSuppression({ sessionId, prefix, transcriptPath, input }) {
    return codexSessionCreationSuppression(sessionId, prefix, transcriptPath, input);
  },
  sessionsDir: () => `${codexHome()}/sessions`,
  sessionMatch: (name) => name.startsWith("rollout-") && name.endsWith(".jsonl"),
  hookStampPath: () => lastHookPath("codex"),
  hooksNotFiringHint: "  run /hooks in Codex to re-trust, or reinstall the plugin — known upstream bugs #16430/#30835",
  toolDetail: codexToolDetail,
  blobAgentFields: { agent: "codex" },
  discoverLive: (known) => codexDiscoverLive(known),
  pidTurnActive: (pid) => codexPidTurnActive(pid),
  locateTuiPid: (ctx, deps) => codexLocateTuiPid(ctx, deps),
  interrupt: "app-server"
};
async function opencodeLocateTuiPid(ctx, deps = {}) {
  try {
    const pid = ctx.record.pid;
    if (typeof pid !== "number" || !Number.isFinite(pid) || pid <= 0) {
      noteLocate(deps, "no-candidate");
      return;
    }
    const ancestorsOf = deps.ancestorsOf ?? pidAncestors;
    const commandOf = deps.commandOf ?? pidCommand;
    let chain = [];
    try {
      chain = ancestorsOf(pid);
    } catch {
      chain = [];
    }
    for (const candidate of [pid, ...chain]) {
      let command;
      try {
        command = commandOf(candidate);
      } catch {
        continue;
      }
      if (typeof command === "string" && /\/OpenCode\.app\/Contents\/MacOS\//.test(command)) {
        noteLocate(deps, "desktop-app");
        return candidate;
      }
    }
    noteLocate(deps, "no-candidate");
    return;
  } catch {
    noteLocate(deps, "error");
    return;
  }
}
var opencodeAdapter = {
  kind: "opencode",
  title: async () => {
    return;
  },
  detectInterrupt: () => false,
  sessionsDir: () => `${CC_DIR}/opencode-has-no-sessions-dir`,
  sessionMatch: () => false,
  hookStampPath: () => lastHookPath("opencode"),
  hooksNotFiringHint: "  restart OpenCode (it loads the plugin at server start), or check that ~/.config/opencode/plugins/nomo.js still points at this install",
  toolDetail: {},
  blobAgentFields: { agent: "opencode" },
  ambientPlan: true,
  locateTuiPid: (ctx, deps) => opencodeLocateTuiPid(ctx, deps),
  interrupt: "hook-flag",
  interruptFlagSuffix: ".oc-interrupt"
};
function cursorModel(input) {
  for (const key of ["model", "model_id"]) {
    const v = input[key];
    if (typeof v === "string" && v.trim().length > 0)
      return v.trim().slice(0, 80);
  }
  return;
}
function cursorStateDb() {
  const home = process.env.HOME ?? "";
  const data = process.platform === "darwin" ? `${home}/Library/Application Support` : process.platform === "win32" ? process.env.APPDATA ?? "" : process.env.XDG_CONFIG_HOME || `${home}/.config`;
  return `${data}/Cursor/User/globalStorage/state.vscdb`;
}
var CURSOR_TITLE_REPAIR_MS = 120000;
var CURSOR_TITLE_TIMEOUT_MS = 300;
function cursorChatTitle(sessionId, db = cursorStateDb(), env = process.env) {
  if (!/^[A-Za-z0-9_-]{1,128}$/.test(sessionId))
    return;
  return sqliteOneTitle(db, "select case when json_type(cast(value as text),'$.name')='text' then json_extract(cast(value as text),'$.name') end" + ` from cursorDiskKV where key='composerData:${sessionId}'`, env);
}
function sqliteOneTitle(db, sql, env = process.env, copyFallback = false) {
  const cleaned = sqliteOne(db, sql, env, copyFallback);
  return cleaned ? truncateOnWord(cleaned) : undefined;
}
function sqliteOne(db, sql, env = process.env, copyFallback = false) {
  if (!existsSync4(db))
    return;
  try {
    const bin = process.platform === "darwin" && existsSync4("/usr/bin/sqlite3") ? "/usr/bin/sqlite3" : "sqlite3";
    const run = (target, readonly = true) => execFileSync2(bin, ["-init", devNull, "-batch", "-noheader", "-list", ...readonly ? ["-readonly"] : [], target, sql], { timeout: CURSOR_TITLE_TIMEOUT_MS, encoding: "utf8", maxBuffer: 65536, stdio: ["ignore", "pipe", "ignore"], env });
    let out;
    try {
      out = run(db);
    } catch (e) {
      if (!copyFallback)
        throw e;
      const tmp = mkdtempSync(join3(tmpdir(), "nomo-sql-"));
      try {
        for (const ext of ["", "-wal"])
          if (existsSync4(db + ext))
            copyFileSync(db + ext, join3(tmp, `c.db${ext}`));
        out = run(join3(tmp, "c.db"), false);
      } catch {
        out = run(`file:${db.split("/").map(encodeURIComponent).join("/")}?immutable=1`);
      } finally {
        rmSync2(tmp, { recursive: true, force: true });
      }
    }
    const cleaned = out.replace(/\s+/g, " ").trim();
    return cleaned || undefined;
  } catch {
    return;
  }
}
var cursorAdapter = {
  kind: "cursor",
  title: async ({ input }) => typeof input.prompt === "string" ? displayTitleFromUserText(input.prompt) : undefined,
  model: async ({ input }) => cursorModel(input),
  detectInterrupt: () => false,
  sessionsDir: () => `${cursorHome()}/projects`,
  sessionMatch: (name) => name.endsWith(".jsonl"),
  hookStampPath: () => lastHookPath("cursor"),
  hooksNotFiringHint: "  run `bunx nomo-ai --cursor` again, then restart Cursor (Settings → Hooks shows what it loaded)",
  titleRepair: {
    due: (record, now) => record.lastEvent === "done" && typeof record.ts === "number" && now - record.ts < CURSOR_TITLE_REPAIR_MS,
    resolve: (sessionId) => cursorChatTitle(sessionId)
  },
  toolDetail: {},
  blobAgentFields: { agent: "cursor" }
};
function antigravityModel(input) {
  const v = input.modelName;
  return typeof v === "string" && v.trim().length > 0 ? v.trim().slice(0, 80) : undefined;
}
function antigravityDataDirs() {
  const home = process.env.HOME ?? "";
  return [`${home}/.gemini/antigravity`, `${home}/.gemini/antigravity-cli`];
}
function antigravityDataDirFor(transcriptPath) {
  if (!transcriptPath || !isAbsolute3(transcriptPath))
    return;
  const normalized = resolve2(transcriptPath);
  const i = normalized.indexOf("/brain/");
  const dir = i > 0 ? normalized.slice(0, i) : undefined;
  return dir !== undefined && antigravityDataDirs().includes(dir) ? dir : undefined;
}
var summariesDbs = (transcriptPath) => {
  const dir = antigravityDataDirFor(transcriptPath);
  return (dir ? [dir] : antigravityDataDirs()).map((d) => `${d}/conversation_summaries.db`);
};
var AG_SQL_SAFE_ID = /^[A-Za-z0-9-]{1,128}$/;
function antigravityChatTitle(sessionId, transcriptPath, env = process.env) {
  if (!AG_SQL_SAFE_ID.test(sessionId))
    return;
  for (const db of summariesDbs(transcriptPath)) {
    const t = sqliteOneTitle(db, `select title from conversation_summaries where conversation_id='${sessionId}'`, env, true);
    if (t)
      return t;
  }
  return;
}
var runStateCache = new Map;
function antigravityRunStates(db, now) {
  let key;
  try {
    const main = statSync2(db);
    const wal = existsSync4(`${db}-wal`) ? statSync2(`${db}-wal`) : undefined;
    key = `${main.mtimeMs}:${main.size}|${wal?.mtimeMs ?? "-"}:${wal?.size ?? "-"}`;
  } catch {
    return;
  }
  const cached = runStateCache.get(db);
  if (cached && cached.key === key) {
    cached.readAt = now;
    return cached;
  }
  const tmp = mkdtempSync(join3(tmpdir(), "nomo-agy-"));
  try {
    for (const ext of ["", "-wal"])
      if (existsSync4(db + ext))
        copyFileSync(db + ext, join3(tmp, `c.db${ext}`));
    const bin = process.platform === "darwin" && existsSync4("/usr/bin/sqlite3") ? "/usr/bin/sqlite3" : "sqlite3";
    const ms = (col) => `coalesce(cast((julianday(${col}) - 2440587.5) * 86400000 as integer), '')`;
    const query = (cols) => execFileSync2(bin, [
      "-init",
      devNull,
      "-batch",
      "-noheader",
      "-list",
      "-separator",
      "\t",
      join3(tmp, "c.db"),
      `select conversation_id, status, ${ms("last_modified_time")}, ${cols} from conversation_summaries`
    ], { timeout: CURSOR_TITLE_TIMEOUT_MS, encoding: "utf8", maxBuffer: 1048576, stdio: ["ignore", "pipe", "ignore"] });
    let out;
    try {
      out = query(`${ms("last_user_input_time")}, not_fully_idle`);
    } catch {
      out = query("'', ''");
    }
    const rows = new Map;
    for (const line of out.split(`
`)) {
      const [id, status, mod, input, nfi] = line.split("\t");
      if (!id)
        continue;
      const num = (v) => v ? Number(v) : NaN;
      rows.set(id, {
        status: status ?? "",
        ...Number.isFinite(num(mod)) ? { lastModifiedMs: num(mod) } : {},
        ...Number.isFinite(num(input)) ? { lastUserInputMs: num(input) } : {},
        ...nfi === "0" || nfi === "1" ? { notFullyIdle: nfi === "1" } : {}
      });
    }
    const entry = { key, readAt: now, rows };
    runStateCache.set(db, entry);
    return entry;
  } catch {
    return;
  } finally {
    rmSync2(tmp, { recursive: true, force: true });
  }
}
function antigravityRunStatus(sessionId, transcriptPath, now = Date.now()) {
  for (const db of summariesDbs(transcriptPath)) {
    const snap = antigravityRunStates(db, now);
    const row = snap?.rows.get(sessionId);
    if (row)
      return { ...row, readAt: snap.readAt };
  }
  return;
}
async function antigravityFirstPrompt(transcriptPath) {
  if (!antigravityDataDirFor(transcriptPath))
    return;
  try {
    const first = (await readPrefix(transcriptPath, 16384)).split(`
`, 1)[0] ?? "";
    const line = JSON.parse(first);
    if (line.type !== "USER_INPUT" || typeof line.content !== "string")
      return;
    const m = /<USER_REQUEST>([\s\S]*?)<\/USER_REQUEST>/.exec(line.content);
    return displayTitleFromUserText(m ? m[1] : line.content);
  } catch {
    return;
  }
}
var antigravityAdapter = {
  kind: "antigravity",
  title: async ({ sessionId, transcriptPath }) => antigravityChatTitle(sessionId, transcriptPath) ?? await antigravityFirstPrompt(transcriptPath),
  model: async ({ input }) => antigravityModel(input),
  detectInterrupt: () => false,
  sessionsDir: () => `${process.env.HOME ?? ""}/.gemini/antigravity/conversations`,
  sessionMatch: () => false,
  hookStampPath: () => lastHookPath("antigravity"),
  hooksNotFiringHint: "  run `bunx nomo-ai --antigravity` again, then restart Antigravity so it re-reads ~/.gemini/config/hooks.json",
  titleRepair: {
    due: (record, now) => record.lastEvent === "done" && typeof record.ts === "number" && now - record.ts < CURSOR_TITLE_REPAIR_MS,
    resolve: (sessionId) => antigravityChatTitle(sessionId)
  },
  toolDetail: {},
  blobAgentFields: { agent: "antigravity" },
  interrupt: "hook-flag",
  interruptFlagSuffix: ".agy-interrupt"
};
function devinSessionsDb() {
  return `${process.env.HOME ?? ""}/.local/share/devin/cli/sessions.db`;
}
function devinSessionMeta(sessionId, db = devinSessionsDb(), env = process.env) {
  if (!/^[A-Za-z0-9_-]{1,128}$/.test(sessionId))
    return {};
  const cell = sqliteOne(db, `select json_object('t',title,'m',model,'w',working_directory) from sessions where id='${sessionId}'`, env, true);
  if (!cell)
    return {};
  try {
    const row = JSON.parse(cell);
    const s = (v) => typeof v === "string" && v.trim().length > 0 ? v.trim() : undefined;
    const title = s(row.t)?.endsWith("...") ? undefined : s(row.t), model = s(row.m), cwd = s(row.w);
    return {
      ...title ? { title: truncateOnWord(title.replace(/\s+/g, " ")) } : {},
      ...model ? { model: model.slice(0, 80) } : {},
      ...cwd ? { cwd } : {}
    };
  } catch {
    return {};
  }
}
function devinRejectedAt(sessionId, db = devinSessionsDb(), env = process.env) {
  if (!/^[A-Za-z0-9_-]{1,128}$/.test(sessionId))
    return;
  const cell = sqliteOne(db, "select m.created_at from sessions s join message_nodes m on m.session_id=s.id and m.node_id=s.main_chain_id" + ` where s.id='${sessionId}' and json_extract(m.chat_message,'$.role')='tool'` + " and json_extract(m.chat_message,'$.content')='Tool execution was rejected by the user'" + ` and json_extract(m.chat_message,'$.metadata.extensions."chisel/tool_failure".reason.Rejected.interactive')=1`, env, true);
  const at = Number(cell);
  return cell && Number.isFinite(at) ? at : undefined;
}
var devinAdapter = {
  kind: "devin",
  title: async ({ input }) => typeof input.prompt === "string" ? displayTitleFromUserText(input.prompt) : undefined,
  model: async ({ sessionId }) => devinSessionMeta(sessionId).model,
  detectInterrupt: () => false,
  sessionsDir: () => `${process.env.HOME ?? ""}/.local/share/devin/cli`,
  sessionMatch: () => false,
  hookStampPath: () => lastHookPath("devin"),
  hooksNotFiringHint: "  run `bunx nomo-ai --devin` again, then restart devin (`/hooks` shows what it loaded)",
  titleRepair: {
    due: (record, now) => record.lastEvent === "done" && typeof record.ts === "number" && now - record.ts < CURSOR_TITLE_REPAIR_MS,
    resolve: (sessionId) => devinSessionMeta(sessionId).title
  },
  toolDetail: {},
  blobAgentFields: { agent: "devin" },
  interrupt: "hook-flag",
  answerExtras: true
};
function unknownAgentAdapter(kind) {
  return {
    kind,
    title: async () => {
      return;
    },
    detectInterrupt: () => false,
    sessionsDir: () => `${CC_DIR}/unknown-agent-has-no-sessions-dir`,
    sessionMatch: () => false,
    hookStampPath: () => `${CC_DIR}/last-hook-unknown-agent`,
    hooksNotFiringHint: "  This session was created by a newer nomo install — update this one.",
    toolDetail: {},
    blobAgentFields: { agent: kind }
  };
}
function adapterFor(agent) {
  const kind = agentKindOf(agent);
  switch (kind) {
    case "codex":
      return codexAdapter;
    case "opencode":
      return opencodeAdapter;
    case "cursor":
      return cursorAdapter;
    case "antigravity":
      return antigravityAdapter;
    case "devin":
      return devinAdapter;
    case "claude":
      return claudeAdapter;
    default:
      return unknownAgentAdapter(kind);
  }
}
var allAdapters = [claudeAdapter, codexAdapter];

// src/core/antigravity.ts
import { readdir as readdir7 } from "node:fs/promises";
import { basename as basename5 } from "node:path";

// src/core/cursor.ts
import { realpathSync } from "node:fs";
import { readdir as readdir6, stat as stat5, unlink as unlink5 } from "node:fs/promises";

// src/core/hook.ts
import { readdir as readdir5, readFile as readFile6, unlink as unlink4 } from "node:fs/promises";
import { basename as basename3 } from "node:path";

// src/core/notify-wire.ts
import { readFile as readFile4, stat as stat4 } from "node:fs/promises";
var NOMO_NOTIFY_ENTRY = "codex-notify";
function nomoNotifyProgram(home) {
  return `${home}/.config/cc-status/hook-shim.sh`;
}
function isNomoNotifyChain(arr) {
  const prog = arr[0] ?? "";
  if (/(^|\/)notify-chain\.sh$/.test(prog))
    return true;
  return /(^|\/)hook-shim\.sh$/.test(prog) && arr[1] === NOMO_NOTIFY_ENTRY;
}
function referencesNomoNotify(text) {
  if (text.includes("notify-chain.sh"))
    return true;
  return text.includes("hook-shim.sh") && text.includes(NOMO_NOTIFY_ENTRY);
}
function arrayReferencesNomoNotify(arr) {
  return isNomoNotifyChain(arr) || arr.some((s) => referencesNomoNotify(s));
}
function sameCommand(a, b) {
  return a.length === b.length && a.every((v, i) => v === b[i]);
}
function unwrapNotify(arr) {
  if (arr.length === 0)
    return null;
  if (isNomoNotifyChain(arr)) {
    const sep = arr.indexOf("--");
    if (sep === -1)
      return null;
    return unwrapNotify(arr.slice(sep + 1));
  }
  const i = arr.indexOf("--previous-notify");
  if (i !== -1 && i + 1 < arr.length && referencesNomoNotify(arr[i + 1] ?? "")) {
    const host = [...arr.slice(0, i), ...arr.slice(i + 2)];
    let embedded = null;
    try {
      embedded = JSON.parse(arr[i + 1]);
    } catch {}
    if (Array.isArray(embedded) && embedded.every((x) => typeof x === "string")) {
      const inner = unwrapNotify(embedded);
      if (inner !== null && inner.length > 0 && !sameCommand(inner, host)) {
        return [...arr.slice(0, i), "--previous-notify", JSON.stringify(inner), ...arr.slice(i + 2)];
      }
    }
    return host;
  }
  return [...arr];
}
function wireNotifyArray(existing, program) {
  const orig = existing && existing.length > 0 ? unwrapNotify(existing) : null;
  return orig && orig.length > 0 ? [program, NOMO_NOTIFY_ENTRY, "--", ...orig] : [program, NOMO_NOTIFY_ENTRY];
}
function parseNotifyFromToml(toml) {
  for (const line of toml.split(`
`)) {
    if (/^\s*\[/.test(line))
      break;
    const m = line.match(/^\s*notify\s*=\s*(.*)$/);
    if (!m)
      continue;
    try {
      const parsed = JSON.parse(m[1]);
      if (Array.isArray(parsed) && parsed.every((x) => typeof x === "string")) {
        return { present: true, value: parsed };
      }
    } catch {}
    return { present: true, value: null };
  }
  return { present: false, value: null };
}
function replaceNotifyInToml(toml, arr) {
  const line = `notify = ${JSON.stringify(arr)}`;
  const lines = toml.split(`
`);
  let firstTable = -1;
  for (let i = 0;i < lines.length; i++) {
    if (/^\s*\[/.test(lines[i])) {
      firstTable = i;
      break;
    }
    if (/^\s*notify\s*=/.test(lines[i])) {
      lines[i] = line;
      return lines.join(`
`);
    }
  }
  if (firstTable === -1) {
    const sep = toml.length === 0 || toml.endsWith(`
`) ? "" : `
`;
    return `${toml}${sep}${line}
`;
  }
  lines.splice(firstTable, 0, line, "");
  return lines.join(`
`);
}
function tomlMayNeedNotifyRepair(toml, program) {
  const flat = toml.includes("\\") ? toml.split("\\").join("") : toml;
  if (flat.includes("notify-chain.sh"))
    return true;
  if (!flat.includes("hook-shim.sh"))
    return false;
  return !flat.includes(program);
}
async function repairNotifyWiring(deps = {}) {
  try {
    const home = deps.home ?? process.env.HOME ?? "";
    if (home.length === 0)
      return "unchanged";
    const program = nomoNotifyProgram(home);
    const tomlPath = deps.tomlPath ?? `${codexHome()}/config.toml`;
    let toml;
    try {
      toml = await readFile4(tomlPath, "utf8");
    } catch {
      return "unchanged";
    }
    if (!tomlMayNeedNotifyRepair(toml, program))
      return "unchanged";
    const parsed = parseNotifyFromToml(toml);
    if (!parsed.present || parsed.value === null)
      return "refused";
    if (!arrayReferencesNomoNotify(parsed.value))
      return "refused";
    const next = wireNotifyArray(parsed.value, program);
    if (sameCommand(next, parsed.value))
      return "unchanged";
    const mode = ((await stat4(tomlPath).catch(() => null))?.mode ?? 384) & 511;
    const bak = `${tomlPath}.bak-nomo`;
    try {
      await readFile4(bak);
    } catch {
      await atomicWrite(bak, toml, mode);
    }
    await atomicWrite(tomlPath, replaceNotifyInToml(toml, next), mode);
    return "repaired";
  } catch {
    return "refused";
  }
}

// src/core/session-state.ts
var SESSION_STATE_STALE_MS = 86400000;
var STATE_HOLD_MAX_AGE_MS = 600000;
var CC_STATUS_MAX_AGE_MS = 600000;
var CC_STATUS_FUTURE_SKEW_MS = 5000;
var CC_PROC_START_TOLERANCE_MS = 5000;
var CC_IDLE_DONE_GRACE_MS = 3000;
var MONTHS = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
function parseCcProcStart(value) {
  if (typeof value !== "string")
    return;
  const m = /^\s*[A-Za-z]{3}\s+([A-Za-z]{3})\s+(\d{1,2})\s+(\d{2}):(\d{2}):(\d{2})\s+(\d{4})\s*$/.exec(value);
  if (!m)
    return;
  const month = MONTHS.indexOf(m[1].toLowerCase());
  if (month < 0)
    return;
  const day = Number(m[2]);
  const utc = Date.UTC(Number(m[6]), month, day, Number(m[3]), Number(m[4]), Number(m[5]));
  if (!Number.isFinite(utc))
    return;
  return new Date(utc).getUTCDate() === day ? utc : undefined;
}
function parseCcSessionFile(raw) {
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed))
    return null;
  const f = parsed;
  if (typeof f.pid !== "number" || !Number.isFinite(f.pid))
    return null;
  if (typeof f.sessionId !== "string" || f.sessionId.length === 0)
    return null;
  const str = (key) => typeof f[key] === "string" && f[key].length > 0 ? f[key] : undefined;
  const num = (key) => typeof f[key] === "number" && Number.isFinite(f[key]) ? f[key] : undefined;
  return {
    pid: f.pid,
    sessionId: f.sessionId,
    ...str("cwd") ? { cwd: str("cwd") } : {},
    ...num("startedAt") !== undefined ? { startedAt: num("startedAt") } : {},
    ...str("procStart") ? { procStart: str("procStart") } : {},
    ...str("version") ? { version: str("version") } : {},
    ...str("kind") ? { kind: str("kind") } : {},
    ...str("entrypoint") ? { entrypoint: str("entrypoint") } : {},
    ...str("name") ? { name: str("name") } : {},
    ...str("nameSource") ? { nameSource: str("nameSource") } : {},
    ...str("status") ? { status: str("status") } : {},
    ...num("updatedAt") !== undefined ? { updatedAt: num("updatedAt") } : {},
    ...num("statusUpdatedAt") !== undefined ? { statusUpdatedAt: num("statusUpdatedAt") } : {}
  };
}
function ccOpinion(file, join, now) {
  if (!file)
    return null;
  if (typeof join.pid !== "number" || !Number.isFinite(join.pid) || file.pid !== join.pid)
    return null;
  if (file.sessionId !== join.sessionId)
    return null;
  const probed = join.procStartedAt;
  if (typeof probed !== "number" || !Number.isFinite(probed))
    return null;
  const claimed = typeof file.startedAt === "number" && Number.isFinite(file.startedAt) ? file.startedAt : parseCcProcStart(file.procStart);
  if (typeof claimed !== "number")
    return null;
  if (Math.abs(claimed - probed) > CC_PROC_START_TOLERANCE_MS)
    return null;
  if (file.status !== "busy" && file.status !== "idle")
    return null;
  const at = file.statusUpdatedAt;
  if (typeof at !== "number" || !Number.isFinite(at))
    return null;
  if (now - at >= CC_STATUS_MAX_AGE_MS)
    return null;
  if (at - now > CC_STATUS_FUTURE_SKEW_MS)
    return null;
  return {
    status: file.status,
    statusUpdatedAt: at,
    ...file.name && file.nameSource === "derived" ? { name: file.name } : {}
  };
}
var finite = (value) => typeof value === "number" && Number.isFinite(value);
var filled = (value) => typeof value === "string" && value.length > 0;
function buildStatePlaintext(record, status, at, titleFallback, sessionId) {
  const agent = agentKindOf(record.agent);
  const branch = sessionBranch(record);
  const base = {
    status,
    title: filled(record.title) ? record.title : filled(titleFallback) ? titleFallback : "",
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    ...adapterFor(agent).blobAgentFields,
    ...finite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {},
    ...filled(record.model) ? { model: record.model } : {},
    at: Math.floor(at / 1000),
    ...filled(record.folderKey) ? { folderKey: record.folderKey } : {},
    ...branch ? { branch } : {},
    ...sidField(sessionId),
    ...recordVersionField(record)
  };
  const dbg = agent === "codex" ? formatPlanPickerDebug({
    event: status === "done" ? "done" : "working",
    classifier: status === "done" ? "done" : "resolved",
    marker: "0",
    by: "wd"
  }) : undefined;
  return appendFittedPlanAndDebug(base, adapterFor(agent).ambientPlan ? record.planFull : undefined, dbg);
}
function stateHoldLive(hold, holdPidAlive, now) {
  if (!hold || !filled(hold.blob))
    return false;
  if (!finite(hold.at))
    return false;
  if (now - hold.at > STATE_HOLD_MAX_AGE_MS)
    return false;
  if (!finite(hold.pid) || holdPidAlive !== true)
    return false;
  return true;
}
function computeSessionState(input) {
  const { sessionId, record, pairingId, hold, pidAlive, holdPidAlive, cc, ccProcStartedAt, correctives, now } = input;
  if (record === null) {
    return { state: "ended", terminal: true, ts: now, why: "reap", blob: { kind: "last" }, agent: "claude" };
  }
  if (!filled(record.blob))
    return null;
  if (pairingId === undefined || record.pairingId !== pairingId)
    return null;
  const agent = agentKindOf(record.agent);
  const ts = finite(record.ts) ? record.ts : now;
  const startedAt = finite(record.sessionStartedAt) ? { startedAt: record.sessionStartedAt } : {};
  const sealed = { kind: "sealed", value: record.blob };
  const asking = record.attentionKind === "userInput" ? { attentionKind: "userInput" } : {};
  const authored = (value) => ({ kind: "plain", value, ...agent === "antigravity" || agent === "opencode" ? { carry: record.blob } : {} });
  const of = (state, why, blob, at, terminal = false) => ({ state, terminal, ts: at, why, blob, agent, ...startedAt });
  if (correctives?.ended === true)
    return of("ended", "end", sealed, ts, true);
  if (record.op === "end")
    return of("ended", "end", sealed, ts, true);
  if (finite(record.ts) && now - record.ts > SESSION_STATE_STALE_MS)
    return of("ended", "stale", sealed, ts, true);
  if (!pidAlive)
    return of("ended", "reap", sealed, ts, true);
  const ccUsable = agent === "claude" && record.provisional !== true;
  const opinion = ccUsable ? ccOpinion(cc, { pid: record.pid, sessionId, procStartedAt: ccProcStartedAt }, now) : null;
  const suffix = (base) => agent === "codex" ? `${base}/cx` : base;
  const recordDone = correctives?.done === true || record.op === "done" || record.lastEvent === "done";
  if (recordDone) {
    const heldBack = opinion?.status === "busy" && opinion.statusUpdatedAt > ts;
    if (!heldBack) {
      return of("done", opinion?.status === "idle" ? "done+cc" : suffix("done"), authored(buildStatePlaintext(record, "done", ts, opinion?.name, sessionId)), ts, false);
    }
  }
  if (stateHoldLive(hold, holdPidAlive, now)) {
    return {
      state: "decisionPending",
      terminal: false,
      ts,
      why: "hold",
      blob: { kind: "sealed", value: hold.blob },
      agent,
      ...startedAt,
      ...asking
    };
  }
  if (!recordDone && opinion?.status === "idle" && record.prio !== 1 && record.lastEvent !== "needsAttention" && opinion.statusUpdatedAt > ts + CC_IDLE_DONE_GRACE_MS) {
    return of("done", "done+cc", authored(buildStatePlaintext(record, "done", opinion.statusUpdatedAt, opinion.name, sessionId)), ts, false);
  }
  if (record.prio === 1) {
    const why = finite(record.attentionStalledAt) ? "attn/net" : "attn";
    return { ...of("needsAttention", why, sealed, ts, false), ...asking };
  }
  const busy = opinion?.status === "busy" && opinion.statusUpdatedAt > ts;
  return of("working", busy ? "work+cc" : suffix("work"), recordDone ? authored(buildStatePlaintext(record, "working", opinion?.statusUpdatedAt ?? ts, opinion?.name, sessionId)) : sealed, ts, false);
}

// src/core/outbox.ts
import { closeSync, constants as fsConstants, fstatSync, openSync, writeSync } from "node:fs";
import { lstat, mkdir as mkdir2, open as open2, readdir as readdir4, readFile as readFile5, unlink as unlink3 } from "node:fs/promises";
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
      const st = await lstat(path);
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
var finite2 = (x) => typeof x === "number" && Number.isFinite(x);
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
  if (typeof f.pairingId !== "string" || !finite2(f.writtenAt))
    return "malformed";
  if (typeof f.version !== "string" || !VERSION_RE.test(f.version) || !shortString(f.agent) || typeof f.event !== "string" || f.event.length > 64)
    return "malformed";
  if (typeof body !== "object" || body === null || Array.isArray(body) || body.sessionId !== f.sessionId || body.op !== f.op)
    return "malformed";
  if (Object.keys(body).some((k) => !BODY_KEYS.has(k)) || !finite2(body.v) || !finite2(body.ts))
    return "malformed";
  if (body.prio !== undefined && body.prio !== 0 && body.prio !== 1 || body.blob !== undefined && typeof body.blob !== "string")
    return "malformed";
  if (body.startedAt !== undefined && !finite2(body.startedAt) || body.attentionKind !== undefined && !shortString(body.attentionKind))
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
        return Number.parseInt((await readFile5(path, "utf8")).trim(), 10) || 0;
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
    const marked = Number.parseInt((await readFile5(paths.stuckMarker, "utf8").catch(() => "")).trim(), 10);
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
    await unlink3(`${paths.outboxDir}/${name}`).catch(() => {});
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

// src/core/hook.ts
var TOOL_DETAIL = { ...claudeToolDetail, ...codexToolDetail };
function sessionOrigin(input, ppid = process.ppid, command = pidCommand(ppid)) {
  const stringField = (key) => typeof input[key] === "string" && input[key].length > 0 ? input[key] : undefined;
  return {
    hook_event_name: stringField("hook_event_name") ?? "",
    ...stringField("source") ? { source: stringField("source") } : {},
    ...stringField("agent_id") ? { agent_id: stringField("agent_id") } : {},
    ...stringField("agent_type") ? { agent_type: stringField("agent_type") } : {},
    ...stringField("cwd") ? { cwd: stringField("cwd") } : {},
    ppid,
    ...typeof command === "string" && command.length > 0 ? { ppid_command: redactCommandLine(command) } : {}
  };
}
function detailForHook(hookName, toolName, toolInput) {
  if (hookName === "PreToolUse" && toolName === "request_user_input") {
    return requestUserInputDetail(toolInput);
  }
  if (hookName === "PreToolUse" && toolName === COMPUTER_USE_ACCESS_TOOL) {
    return computerUseAccessDetail(toolInput);
  }
  if (hookName === "PreToolUse")
    return toolName ? TOOL_DETAIL[toolName] : undefined;
  if (hookName === "PostToolUse" || hookName === "PostToolUseFailure")
    return "thinking";
  return;
}
function isPermissionNotification(i) {
  const type = typeof i.notification_type === "string" ? i.notification_type : "";
  if (type.length > 0)
    return type === "permission_prompt" || type === "worker_permission_prompt";
  const msg = (typeof i.message === "string" ? i.message : "").toLowerCase();
  return msg.includes("permission") || msg.includes("approve") || msg.includes("allow");
}
var ATTENTION_NOTIFICATIONS = new Set(["elicitation_dialog", "elicitation_url_dialog", "agent_needs_input"]);
function hasRunningBackgroundAgent(input) {
  const tasks = input.background_tasks;
  return Array.isArray(tasks) && tasks.some((t) => {
    const task = t;
    return typeof task === "object" && task !== null && task.type === "subagent" && (task.status === "running" || task.status === "pending");
  });
}
var HOLD_YIELDING_EVENTS = new Set([
  "PostToolUseFailure",
  "PreCompact",
  "PostCompact",
  "Elicitation",
  "ElicitationResult"
]);
function yieldsToLiveHold(hookName, input) {
  if (HOLD_YIELDING_EVENTS.has(hookName))
    return true;
  if (hookName === "Stop")
    return hasRunningBackgroundAgent(input);
  if (hookName === "Notification")
    return !isPermissionNotification(input);
  return false;
}
async function sessionHoldIsLive(sessionsDir, sessionId, now = Date.now(), alive = pidAlive) {
  const hold = await readDecisionHoldAt(sessionsDir, sessionId);
  return stateHoldLive(hold, hold !== null && typeof hold.pid === "number" ? alive(hold.pid) : false, now);
}
var USER_BLOCKING_TOOLS = new Set(["AskUserQuestion", "ExitPlanMode", "request_user_input", COMPUTER_USE_ACCESS_TOOL]);
var INTERRUPT_STOP_REASON = "Interrupted from Nomo";
function interruptHookOutput(hookName) {
  if (hookName === "PreToolUse") {
    return JSON.stringify({
      continue: false,
      stopReason: INTERRUPT_STOP_REASON,
      hookSpecificOutput: {
        hookEventName: "PreToolUse",
        permissionDecision: "deny",
        permissionDecisionReason: INTERRUPT_STOP_REASON
      }
    });
  }
  if (hookName === "PostToolUse" || hookName === "PostToolUseFailure") {
    return JSON.stringify({ continue: false, stopReason: INTERRUPT_STOP_REASON });
  }
  return null;
}
function clearsInterruptFlag(hookName, input = {}) {
  if (hookName === "Stop")
    return !hasRunningBackgroundAgent(input);
  return hookName === "UserPromptSubmit" || hookName === "StopFailure" || hookName === "SessionEnd";
}
function interruptedEventInput(input) {
  return { ...input, hook_event_name: "Stop" };
}
function planOp(hookName, input, sentDone) {
  switch (hookName) {
    case "SessionStart":
      if (sentDone && input.source === "compact")
        return null;
      return sentDone ? { op: "update", prio: 0, status: "working" } : { op: "start", prio: 0, status: "working" };
    case "PreToolUse": {
      const tool = typeof input.tool_name === "string" ? input.tool_name : "";
      return USER_BLOCKING_TOOLS.has(tool) ? { op: "update", prio: 1, status: "needsAttention" } : { op: "update", prio: 0, status: "working" };
    }
    case "UserPromptSubmit":
    case "PostToolUse":
      return { op: "update", prio: 0, status: "working" };
    case "PostToolUseFailure":
      return input.is_interrupt === true ? null : { op: "update", prio: 0, status: "working" };
    case "Notification":
      if (!isPermissionNotification(input) && !(typeof input.notification_type === "string" && ATTENTION_NOTIFICATIONS.has(input.notification_type)))
        return null;
      return { op: "update", prio: 1, status: "needsAttention" };
    case "PermissionRequest":
    case "Elicitation":
      return { op: "update", prio: 1, status: "needsAttention" };
    case "ElicitationResult":
      return { op: "update", prio: 0, status: "working" };
    case "PreCompact":
    case "PostCompact":
      return input.trigger === "manual" || sentDone ? null : { op: "update", prio: 0, status: "working" };
    case "Stop":
      return hasRunningBackgroundAgent(input) ? { op: "update", prio: 0, status: "working" } : { op: "done", prio: 0, status: "done" };
    case "StopFailure":
    case "Interrupt":
      return { op: "done", prio: 0, status: "done" };
    case "SessionEnd":
      return { op: "end", prio: 0, status: "done" };
    default:
      return null;
  }
}
var TITLE_SCAN_BYTES = 128 * 1024;
function transcriptStartMs(prefix) {
  for (const line of prefix.split(`
`)) {
    if (!line.includes('"timestamp"'))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const ts = row.timestamp;
    if (typeof ts !== "string")
      continue;
    const ms = Date.parse(ts);
    if (Number.isFinite(ms))
      return ms;
  }
  return;
}
function buildBlob(input, machine, title, plan, agent = "claude", turnStartedAt, pinnedFolder, model, at, proposedPlan, dbgOverride, detailOverride, extra) {
  const folder = folderIdentity(input.cwd, pinnedFolder);
  const { label, folderKey } = folder;
  const branch = sessionBranch(folder);
  const hookName = typeof input.hook_event_name === "string" ? input.hook_event_name : "";
  const detail = detailOverride ?? (hookName === "Stop" && hasRunningBackgroundAgent(input) ? TOOL_DETAIL.Task : detailForHook(hookName, typeof input.tool_name === "string" ? input.tool_name : undefined, input.tool_input));
  const base = {
    status: plan.status,
    title: title ?? "",
    machine,
    label,
    ...detail ? { detail } : {},
    ...agent === "claude" ? {} : { agent },
    ...typeof turnStartedAt === "number" && Number.isFinite(turnStartedAt) ? { turnStartedAt } : {},
    ...typeof model === "string" && model.length > 0 ? { model } : {},
    ...typeof at === "number" && Number.isFinite(at) ? { at } : {},
    ...folderKey ? { folderKey } : {},
    ...branch ? { branch } : {},
    ...sidField(input.session_id),
    pluginVersion: PLUGIN_VERSION
  };
  const dbg = agent === "codex" ? dbgOverride ?? formatPlanPickerDebug({
    event: hookName || "event",
    classifier: plan.status === "needsAttention" ? "attn" : plan.status === "working" ? "work" : "done",
    by: "h"
  }) : undefined;
  return appendFittedPlanAndDebug(extra ? { ...base, ...extra } : base, proposedPlan, dbg);
}
async function buildEnvelope(input, machine, now, title, e2eKey, sentDone, agent = "claude", startedAt, turnStartedAt, pinnedFolder, model, planOverride, attentionKindOverride, proposedPlan, dbg, onBlobPlaintext, detailOverride, extraFields) {
  if (typeof input !== "object" || input === null)
    return null;
  const i = input;
  if (typeof i.session_id !== "string" || i.session_id.length === 0)
    return null;
  const hookName = typeof i.hook_event_name === "string" ? i.hook_event_name : "";
  const plan = planOverride ?? planOp(hookName, i, sentDone);
  if (!plan)
    return null;
  const base = { v: 2, sessionId: i.session_id, op: plan.op, prio: plan.prio, ts: now };
  if (typeof startedAt === "number" && Number.isFinite(startedAt))
    base.startedAt = startedAt;
  const at = Math.floor(now / 1000);
  const plaintext = buildBlob(i, machine, title, plan, agent, turnStartedAt, pinnedFolder, model, at, proposedPlan, dbg, detailOverride, extraFields);
  try {
    onBlobPlaintext?.(plaintext);
  } catch {}
  const blob = await encryptBlob(e2eKey, plaintext);
  const attentionKind = attentionKindOverride ?? (agent === "codex" && hookName === "PreToolUse" && i.tool_name === "request_user_input" ? "userInput" : undefined);
  return { ...base, ...attentionKind ? { attentionKind } : {}, blob };
}
async function attentionDetailOf(record, e2eKey) {
  if (record?.lastEvent !== "needsAttention" || typeof record.blob !== "string")
    return;
  try {
    const detail = (await decryptBlob(e2eKey, record.blob)).detail;
    return typeof detail === "string" && detail.length > 0 ? detail : undefined;
  } catch {
    return;
  }
}
function buildPendingStash(input, machine, title, now, pid = process.ppid, agent = "claude", model) {
  if (typeof input.session_id !== "string" || input.session_id.length === 0)
    return null;
  const hookName = typeof input.hook_event_name === "string" ? input.hook_event_name : "";
  const plan = planOp(hookName, input, false);
  if (!plan || plan.op === "end")
    return null;
  const turnStartedAt = hookName === "UserPromptSubmit" ? Math.floor(now / 1000) : undefined;
  const at = Math.floor(now / 1000);
  return { sessionId: input.session_id, op: plan.op, prio: plan.prio, blob: buildBlob(input, machine, title, plan, agent, turnStartedAt, undefined, model, at), stashedAt: now, pid };
}
async function stashPendingEvent(input, machine, title, now, stashPath = PENDING_STASH_PATH, pid = process.ppid, agent = "claude", model) {
  try {
    const stash = buildPendingStash(input, machine, title, now, pid, agent, model);
    if (!stash)
      return;
    await atomicWrite(stashPath, JSON.stringify(stash), 384);
  } catch {}
}
async function trackSessionAt(sessionsDir, sessionId, op, prio, status, blob, machine, folder, transcript, agent = "claude", sessionStartedAt, turnStartedAt, turnId, title, pairingId, model, pendingPlanPicker = false, pid = process.ppid, origin, planPickerVerificationPending = false, dbg, attentionKind, planFull, awaitingPrompt = false, lastEnvTs) {
  try {
    const path = `${sessionsDir}/${sessionId}.json`;
    if (lastEnvTs === undefined && op !== "end")
      lastEnvTs = (await readRecord(sessionId, sessionsDir))?.lastEnvTs;
    if (op === "end") {
      await unlink4(path).catch(() => {});
      await unlink4(`${sessionsDir}/${decisionHoldFileName(sessionId)}`).catch(() => {});
      await unlink4(`${sessionsDir}/${interruptFlagFileName(sessionId)}`).catch(() => {});
      return;
    }
    const recordedAt = Date.now();
    const { label, folderKey, cwd, gitDir } = typeof folder === "string" ? { label: folder, folderKey: undefined, cwd: undefined, gitDir: undefined } : folder;
    const record = {
      pid,
      machine,
      label,
      ...folderKey ? { folderKey } : {},
      ...cwd ? { cwd } : {},
      ...gitDir ? { gitDir } : {},
      ts: recordedAt,
      transcript,
      lastEvent: op === "start" ? "sessionStart" : status,
      sentDone: op === "done",
      ...op === "done" ? { donePending: true } : {},
      op,
      prio,
      ...blob ? { blob } : {},
      ...agent === "claude" ? {} : { agent },
      pluginVersion: PLUGIN_VERSION,
      ...typeof sessionStartedAt === "number" && Number.isFinite(sessionStartedAt) ? { sessionStartedAt } : {},
      ...typeof turnStartedAt === "number" && Number.isFinite(turnStartedAt) ? { turnStartedAt } : {},
      ...typeof turnId === "string" && turnId.length > 0 ? { turnId } : {},
      ...typeof title === "string" && title.length > 0 ? { title } : {},
      ...typeof model === "string" && model.length > 0 ? { model } : {},
      ...typeof pairingId === "string" && pairingId.length > 0 ? { pairingId } : {},
      ...pendingPlanPicker ? { pendingPlanPicker: true } : {},
      ...planPickerVerificationPending ? { planPickerVerificationPending: true } : {},
      ...pendingPlanPicker || planPickerVerificationPending ? { planPickerPendingSince: recordedAt } : {},
      ...typeof dbg === "string" && dbg.length > 0 ? { dbg } : {},
      ...origin ? { origin: redactOrigin(origin) } : {},
      ...attentionKind ? { attentionKind } : {},
      ...typeof planFull === "string" && planFull.length > 0 ? { planFull } : {},
      ...awaitingPrompt ? { awaitingPrompt: true } : {},
      ...typeof lastEnvTs === "number" && Number.isFinite(lastEnvTs) ? { lastEnvTs } : {}
    };
    await atomicWrite(path, JSON.stringify(record), 384);
  } catch {}
}
async function trackSession(sessionId, op, prio, status, blob, machine, folder, transcript, agent = "claude", sessionStartedAt, turnStartedAt, turnId, title, pairingId, model, pendingPlanPicker = false, pid = process.ppid, origin, planPickerVerificationPending = false, dbg, attentionKind, planFull, awaitingPrompt = false, lastEnvTs) {
  return trackSessionAt(SESSIONS_DIR, sessionId, op, prio, status, blob, machine, folder, transcript, agent, sessionStartedAt, turnStartedAt, turnId, title, pairingId, model, pendingPlanPicker, pid, origin, planPickerVerificationPending, dbg, attentionKind, planFull, awaitingPrompt, lastEnvTs);
}
async function reconcileProvisional(config, hookPid) {
  try {
    const files = await readdir5(SESSIONS_DIR).catch(() => []);
    const provisionals = [];
    for (const f of files) {
      if (!f.endsWith(".json"))
        continue;
      let r;
      try {
        r = JSON.parse(await readFile6(`${SESSIONS_DIR}/${f}`, "utf8"));
      } catch {
        continue;
      }
      if (r.provisional === true && typeof r.pid === "number")
        provisionals.push({ sessionId: basename3(f, ".json"), pid: r.pid });
    }
    if (provisionals.length === 0)
      return;
    const sentinel = findProvisionalForPid(provisionals, hookPid, pidAncestors);
    if (!sentinel) {
      traceSession({ event: "provisional-miss", hookPid, provisionals: provisionals.map((p) => `${p.sessionId}@${p.pid}`) });
      return;
    }
    let delivered = await isFreeMode();
    const started = Date.now();
    let status;
    let error;
    if (!delivered)
      try {
        const res = await fetch(`${config.url}/v1/cc/event`, {
          method: "POST",
          headers: { "content-type": "application/json", "x-cc-pairing": config.pairingId, "x-cc-auth": config.pcSecret, "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": await localApprovalsState() },
          body: JSON.stringify({ v: 2, sessionId: sentinel, op: "end", prio: 0, ts: Date.now() }),
          signal: AbortSignal.timeout(2000)
        });
        status = res.status;
        delivered = res.ok;
      } catch (e) {
        error = e?.name === "TimeoutError" ? "timeout" : "network";
      }
    traceSession({ event: "provisional-end", sessionId: sentinel, by: "hook", hookPid, delivered, status, error, ms: Date.now() - started });
    if (delivered)
      await unlink4(`${SESSIONS_DIR}/${sentinel}.json`).catch(() => {});
  } catch {}
}
async function readTrackedSessions() {
  const files = await readdir5(SESSIONS_DIR).catch(() => []);
  const out = [];
  for (const f of files) {
    if (!f.endsWith(".json"))
      continue;
    try {
      const r = JSON.parse(await readFile6(`${SESSIONS_DIR}/${f}`, "utf8"));
      out.push({ sessionId: basename3(f, ".json"), pid: r.pid, provisional: r.provisional, agent: r.agent, ts: r.ts });
    } catch {}
  }
  return out;
}
async function retireLineageSession(config, sessionId, agent, input, reason, helper) {
  const result = await sendHookFrame(config, { v: 2, sessionId, op: "end", prio: 0, ts: Date.now() }, {
    agent,
    event: typeof input.hook_event_name === "string" ? input.hook_event_name : "",
    helper: helper(),
    queueBehindSession: true
  });
  await unlink4(`${SESSIONS_DIR}/${sessionId}.json`).catch(() => {});
  traceSession({
    event: "retire",
    sessionId,
    agent,
    hook_event_name: input.hook_event_name,
    source: input.source,
    reason,
    delivered: result === "delivered" || result === "free",
    ...result === "queued" ? { queued: true } : {}
  });
}
async function readStdin() {
  const chunks = [];
  for await (const chunk of process.stdin)
    chunks.push(chunk);
  return Buffer.concat(chunks).toString("utf8");
}
async function runHook(agent) {
  let fullUpload;
  try {
    const [config, raw] = await Promise.all([loadConfig(), readStdin()]);
    const input = JSON.parse(raw);
    if (agent === "claude" && cursorHostInvocation(input))
      return;
    if (agent === "claude" && devinHostInvocation(input))
      return;
    if (typeof input.session_id !== "string" || input.session_id.length === 0)
      return;
    if (agent === "claude" && (typeof input.turn_id === "string" && input.turn_id.length > 0 || typeof input.transcript_path === "string" && input.transcript_path.includes("/.codex/"))) {
      agent = "codex";
    }
    const adapter2 = adapterFor(agent);
    await atomicWrite(lastHookPath(agent), String(Date.now())).catch(() => {});
    if (agent === "codex" && input.hook_event_name === "SessionStart") {
      await repairNotifyWiring().catch(() => {});
    }
    const transcriptPath = typeof input.transcript_path === "string" ? input.transcript_path : "";
    let prefixCache;
    const getPrefix = async () => {
      if (prefixCache !== undefined)
        return prefixCache;
      prefixCache = "";
      if (transcriptPath.length > 0) {
        try {
          prefixCache = await readPrefix(transcriptPath, TITLE_SCAN_BYTES);
        } catch {}
      }
      return prefixCache;
    };
    const readTitle = async () => adapter2.title({ sessionId: input.session_id, prefix: await getPrefix(), input, transcriptPath });
    const readModel = async () => adapter2.model?.({ sessionId: input.session_id, prefix: await getPrefix(), input, transcriptPath });
    if (!config) {
      const pending = await loadPendingConfig();
      if (pending) {
        const machine = pending.machineName ?? hostname().replace(/\.local$/, "");
        await stashPendingEvent(input, machine, await readTitle(), Date.now(), PENDING_STASH_PATH, process.ppid, agent, await readModel());
      }
      return;
    }
    const machine = config.machineName ?? hostname().replace(/\.local$/, "");
    const reportedSessionId = input.session_id;
    let helperStatus;
    const helper = () => helperStatus ??= ensureWatchdogStatus();
    const hookName = typeof input.hook_event_name === "string" ? input.hook_event_name : "";
    let interrupted = false;
    if (adapter2.interrupt === "hook-flag") {
      if (clearsInterruptFlag(hookName, input)) {
        await clearInterruptFlagAt(SESSIONS_DIR, reportedSessionId);
      } else {
        const line = interruptHookOutput(hookName);
        if (line !== null && await interruptFlagSetAt(SESSIONS_DIR, reportedSessionId, Date.now())) {
          interrupted = true;
          await new Promise((resolve) => {
            process.stdout.on("error", () => resolve());
            try {
              process.stdout.write(`${line}
`, () => resolve());
            } catch {
              resolve();
            }
          });
        }
      }
    }
    const sessionStartSource = typeof input.source === "string" ? input.source : "";
    const hookPid = process.ppid;
    const hookCommand = pidCommand(hookPid);
    let sessionId = reportedSessionId;
    let eventInput = input;
    let reusedForkPredecessor = false;
    let existingRecord = await readRecord(reportedSessionId);
    if (existingRecord?.agent === "codex" && typeof existingRecord.retiredAt === "number" && Number.isFinite(existingRecord.retiredAt))
      existingRecord = null;
    let trackedCache;
    const trackedSessions = async () => {
      if (trackedCache === undefined)
        trackedCache = await readTrackedSessions();
      return trackedCache;
    };
    const suppress = (suppression, extra = {}) => traceSession({
      event: "suppress",
      sessionId: reportedSessionId,
      agent,
      hook_event_name: hookName,
      ...sessionStartSource ? { source: sessionStartSource } : {},
      ...suppression,
      ...extra
    });
    const companionBroker = agent === "codex" ? codexCompanionBrokerEvidence(hookPid, pidAncestors, pidCommand) : null;
    if (companionBroker) {
      const reason = `broker ancestry proven by ${companionBroker.matchedBy}`;
      if (existingRecord) {
        await retireLineageSession(config, reportedSessionId, agent, input, `codex companion ${reason}`, helper);
      }
      suppress({
        guard: "codex-companion-broker",
        reason
      }, {
        brokerPid: companionBroker.pid,
        brokerMatch: companionBroker.matchedBy
      });
      return;
    }
    const clearLineage = !existingRecord && hookName === "SessionStart" && sessionStartSource === "clear" && adapter2.clearPredecessor;
    if (clearLineage && adapter2.clearPredecessor) {
      const predecessor = adapter2.clearPredecessor({
        sessionId: reportedSessionId,
        hookPid,
        tracked: await trackedSessions()
      });
      if (predecessor) {
        await retireLineageSession(config, predecessor, agent, input, "claude SessionStart source:clear", helper);
        trackedCache = trackedCache?.filter((t) => t.sessionId !== predecessor);
      }
    }
    if (!existingRecord && hookName === "SessionStart" && adapter2.forkResumePredecessor) {
      const predecessor = adapter2.forkResumePredecessor(hookCommand);
      const predecessorRecord = predecessor ? await readRecord(predecessor) : null;
      if (predecessor && predecessorRecord) {
        sessionId = predecessor;
        eventInput = { ...input, session_id: predecessor };
        existingRecord = predecessorRecord;
        reusedForkPredecessor = true;
        suppress({
          guard: "claude-fork-reemission",
          reason: "daemon fork/resume SessionStart reused the already-tracked predecessor row"
        }, { predecessorSessionId: predecessor, effectiveSessionId: predecessor });
      }
    }
    if (!existingRecord && adapter2.isChildSessionGhost) {
      const tracked = await trackedSessions();
      if (tracked.length > 0 && adapter2.isChildSessionGhost({
        sessionId: reportedSessionId,
        prefix: await getPrefix(),
        hookPid,
        tracked
      })) {
        suppress({
          guard: "codex-child-session",
          reason: "never-tracked empty child id shares a pid with a tracked Codex session"
        });
        return;
      }
    }
    if (!existingRecord && adapter2.sessionCreationSuppression) {
      const suppression = await adapter2.sessionCreationSuppression({
        sessionId: reportedSessionId,
        prefix: await getPrefix(),
        transcriptPath,
        input
      });
      if (suppression) {
        suppress(suppression);
        return;
      }
    }
    const promptBearingHook = hookName === "UserPromptSubmit" && typeof input.prompt === "string" && input.prompt.trim().length > 0;
    const continuedForkPrompt = promptBearingHook && !!adapter2.forkResumePredecessor?.(hookCommand);
    if (!existingRecord && !continuedForkPrompt && adapter2.isHeadlessInvocation && adapter2.isHeadlessInvocation({
      pid: hookPid,
      ancestorsOf: pidAncestors,
      commandOf: pidCommand
    })) {
      suppress({
        guard: "claude-headless-invocation",
        reason: "invoking process or ancestor matches a non-interactive/daemon discriminator"
      });
      return;
    }
    if (!existingRecord && !promptBearingHook && adapter2.isDesktopInvocation?.({
      pid: hookPid,
      ancestorsOf: pidAncestors,
      commandOf: pidCommand
    })) {
      suppress({
        guard: "claude-desktop-no-prompt",
        reason: "never-tracked desktop-app session id has not carried a user prompt yet"
      });
      return;
    }
    const title = await readTitle() ?? existingRecord?.title;
    if (!existingRecord && clearLineage && !title) {
      suppress({
        guard: "claude-clear-untitled",
        reason: "clear-lineage SessionStart has no prompt/title yet"
      });
      return;
    }
    const model = await readModel() ?? existingRecord?.model;
    const sentDone = existingRecord?.sentDone === true;
    const cachedStart = typeof existingRecord?.sessionStartedAt === "number" && Number.isFinite(existingRecord.sessionStartedAt) ? existingRecord.sessionStartedAt : undefined;
    const startedAt = cachedStart ?? transcriptStartMs(await getPrefix());
    const cachedTurn = typeof existingRecord?.turnStartedAt === "number" && Number.isFinite(existingRecord.turnStartedAt) ? existingRecord.turnStartedAt : undefined;
    const isTurnOpener = hookName === "UserPromptSubmit" || hookName === "SessionStart" && sessionStartSource !== "compact";
    const turnStartedAt = isTurnOpener ? Math.floor(Date.now() / 1000) : cachedTurn;
    const awaitingPrompt = hookName === "SessionStart" && !reusedForkPredecessor && (existingRecord ? sentDone || existingRecord.awaitingPrompt === true : sessionStartSource !== "compact");
    const turnId = typeof input.turn_id === "string" && input.turn_id.length > 0 ? input.turn_id : undefined;
    if (interrupted)
      eventInput = interruptedEventInput(eventInput);
    let plan = planOp(interrupted ? "Stop" : hookName, input, sentDone);
    if (!plan)
      return;
    if (!interrupted && yieldsToLiveHold(hookName, input) && await sessionHoldIsLive(SESSIONS_DIR, sessionId)) {
      traceSession({ event: "hold-yield", sessionId, agent, hook_event_name: hookName });
      return;
    }
    let pendingPlanPicker = false;
    let planPickerVerificationPending = false;
    let attentionKind;
    let proposedPlan;
    let pickerClassifier = plan.op === "done" ? "none" : plan.status;
    if (hookName === "Stop" && plan.op === "done" && adapter2.completedTurnWaitState) {
      const evidence = adapter2.completedTurnWaitEvidence ? await adapter2.completedTurnWaitEvidence({ pid: hookPid, transcriptPath }) : { state: await adapter2.completedTurnWaitState({ pid: hookPid, transcriptPath }) };
      const wait = evidence.state;
      pickerClassifier = wait;
      if (wait === "pending") {
        plan = { op: "update", prio: 1, status: "needsAttention" };
        attentionKind = "userInput";
        pendingPlanPicker = true;
        proposedPlan = evidence.plan;
      } else if (wait === "incomplete") {
        plan = { op: "update", prio: 0, status: "working" };
        planPickerVerificationPending = true;
      }
    }
    const folder = folderIdentity(input.cwd, existingRecord);
    const dbg = agent === "codex" ? formatPlanPickerDebug({
      event: hookName || "event",
      classifier: pickerClassifier,
      marker: pendingPlanPicker ? "p" : planPickerVerificationPending ? "v" : "0",
      ttl: pendingPlanPicker || planPickerVerificationPending ? "0m" : "-",
      by: "h"
    }) : undefined;
    let planFull;
    const keptDetail = hookName === "Notification" && plan.status === "needsAttention" ? await attentionDetailOf(existingRecord, config.e2eKey) : undefined;
    const envelopeTs = nextEnvelopeTs(existingRecord, Date.now());
    const envelope = await buildEnvelope(eventInput, machine, envelopeTs, title, config.e2eKey, sentDone, agent, startedAt, turnStartedAt, folder, model, plan, attentionKind, proposedPlan, dbg, (plaintext) => {
      planFull = fullTextForRecord(proposedPlan, plaintext.plan);
    }, keptDetail);
    if (!envelope)
      return;
    fullUpload = postFullText(config, sessionId, "plan", planFull);
    const createsRecord = !existingRecord && plan.op !== "end";
    const retiresRecord = !!existingRecord && plan.op === "end";
    const origin = existingRecord?.origin ?? sessionOrigin(input, hookPid, hookCommand);
    const recordPid = reusedForkPredecessor ? existingRecord.pid : hookPid;
    const recordTranscript = reusedForkPredecessor ? existingRecord.transcript ?? transcriptPath : transcriptPath;
    await trackSession(sessionId, plan.op, plan.prio, plan.status, envelope.blob, machine, folder, recordTranscript, agent, startedAt, turnStartedAt, turnId, title, config.pairingId, model, pendingPlanPicker, recordPid, origin, planPickerVerificationPending, dbg, envelope.attentionKind, planFull, awaitingPrompt, envelopeTs);
    const clearedPickerMarker = pendingPlanPicker === false && planPickerVerificationPending === false && (existingRecord?.pendingPlanPicker === true || existingRecord?.planPickerVerificationPending === true || existingRecord?.planPickerSettled === true);
    if (agent === "codex" && (hookName === "Stop" || pendingPlanPicker || planPickerVerificationPending || clearedPickerMarker)) {
      tracePlanPickerDecision(sessionId, {
        source: "hook",
        classifier: pickerClassifier,
        marker: pendingPlanPicker ? "set-pending" : planPickerVerificationPending ? "set-verification" : clearedPickerMarker ? "cleared" : "none",
        correctionPosted: false,
        ...plan.op === "done" ? { doneBy: "hook" } : {}
      });
    }
    if (createsRecord) {
      traceSession({
        event: "create",
        sessionId,
        agent,
        hook_event_name: hookName,
        ...sessionStartSource ? { source: sessionStartSource } : {},
        origin
      });
    } else if (retiresRecord) {
      traceSession({
        event: "retire",
        sessionId,
        agent,
        hook_event_name: hookName,
        ...sessionStartSource ? { source: sessionStartSource } : {},
        reason: "hook op:end"
      });
    }
    await sendHookFrame(config, envelope, {
      agent,
      event: hookName,
      helper: helper(),
      ...agent === "codex" ? { beforeDirect: () => reconcileProvisional(config, hookPid) } : {}
    });
  } catch {} finally {
    await fullUpload;
  }
}

// src/core/cursor.ts
var EVENT_KINDS = {
  sessionStart: "start",
  beforeSubmitPrompt: "prompt",
  postToolUse: "tool",
  postToolUseFailure: "tool",
  afterShellExecution: "tool",
  afterFileEdit: "tool",
  afterMCPExecution: "tool",
  afterAgentThought: "tool",
  afterAgentResponse: "tool",
  stop: "stop",
  sessionEnd: "end"
};
var str = (v) => typeof v === "string" && v.length > 0 ? v : undefined;
function cursorEventKind(input) {
  const name = str(input.hook_event_name) ?? str(input.hookEventName);
  if (name)
    return EVENT_KINDS[name];
  if (typeof input.prompt === "string")
    return "prompt";
  if (typeof input.reason === "string")
    return "end";
  if (typeof input.tool_name === "string")
    return "tool";
  if (typeof input.status === "string")
    return "stop";
  return;
}
var SAFE_ID = /^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$/;
function cursorSessionIds(input) {
  const out = [];
  for (const key of ["conversation_id", "conversationId", "session_id", "sessionId"]) {
    const v = input[key];
    if (typeof v === "string" && SAFE_ID.test(v) && !out.includes(v))
      out.push(v);
  }
  return out;
}
function isCursorInvocation(input, env = process.env) {
  return cursorHostInvocation(input, env);
}
var CURSOR_UNKNOWN_OWNER_PID = 1;
var CURSOR_OWNER_RETRY_MS = 600000;
var APP_BUNDLE = /^\/(?:(?! \/).)*\/Cursor\.app\/Contents\/MacOS\/Cursor(?:\s|$)/;
var CLI_BUNDLED = /\/cursor-agent\/versions\/[^/]+\/[^/]+$/;
var argv0 = (command) => command.trimStart().split(/\s/, 1)[0] ?? "";
var basename4 = (path) => path.slice(path.lastIndexOf("/") + 1);
function isCliProcess(command, resolve) {
  const exe = argv0(command);
  const name = basename4(exe);
  if (name === "cursor-agent" || CLI_BUNDLED.test(exe))
    return true;
  return name === "agent" && /\/cursor-agent\//.test(resolve(exe) ?? "");
}
function isAppProcess(command) {
  return APP_BUNDLE.test(command) || /^[Cc]ursor$/.test(basename4(argv0(command)));
}
function cursorOwnerPid(chain, resolve = () => {
  return;
}) {
  const cli = chain.find((p) => p.command !== undefined && isCliProcess(p.command, resolve));
  if (cli)
    return cli.pid;
  for (let i = chain.length - 1;i >= 0; i--) {
    const command = chain[i].command;
    if (command !== undefined && isAppProcess(command))
      return chain[i].pid;
  }
  return;
}
function resolveOwnerPid() {
  const pids = [process.ppid, ...pidAncestors(process.ppid)];
  return cursorOwnerPid(pids.map((pid) => ({ pid, command: pidCommand(pid) })), (path) => {
    try {
      return path.startsWith("/") ? realpathSync(path) : undefined;
    } catch {
      return;
    }
  });
}
var CURSOR_KEEPALIVE_MS = 15000;
function planCursor(kind, input, record, now) {
  const generation = str(input.generation_id) ?? str(input.generationId);
  const nowSec = Math.floor(now / 1000);
  if (!record) {
    return kind === "prompt" ? { op: "start", prio: 0, status: "working", turnStartedAt: nowSec, generation } : null;
  }
  const cachedTurn = typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? record.turnStartedAt : undefined;
  const isDone = record.op === "done" || record.lastEvent === "done";
  const turn = str(record.turnId);
  const stopSeen = typeof record.stoppedGeneration === "string";
  const foreign = generation !== undefined && turn !== undefined && generation !== turn;
  switch (kind) {
    case "prompt":
      return { op: "update", prio: 0, status: "working", turnStartedAt: nowSec, generation };
    case "tool":
      if (isDone) {
        if (stopSeen || foreign)
          return null;
        return { op: "update", prio: 0, status: "working", turnStartedAt: cachedTurn, generation: turn };
      }
      if (typeof record.ts === "number" && now - record.ts < CURSOR_KEEPALIVE_MS)
        return null;
      return { op: "update", prio: 0, status: "working", turnStartedAt: cachedTurn, generation: turn };
    case "stop":
      if (foreign)
        return null;
      if (isDone && stopSeen && record.donePending !== true)
        return null;
      return { op: "done", prio: 0, status: "done", turnStartedAt: cachedTurn, generation: turn, stoppedGeneration: generation ?? turn ?? "" };
    case "end":
      return { op: "end", prio: 0, status: "done", turnStartedAt: cachedTurn, generation: turn };
    default:
      return null;
  }
}
var CURSOR_IGNORED_DIR = `${CC_DIR}/cursor-ignored`;
var IGNORED_TTL_MS = 86400000;
async function markIgnored(dir, ids, now) {
  for (const id of ids)
    await atomicWrite(`${dir}/${id}`, "", 384);
  for (const name of await readdir6(dir).catch(() => [])) {
    const path = `${dir}/${name}`;
    const s = await stat5(path).catch(() => null);
    if (s && now - s.mtimeMs > IGNORED_TTL_MS)
      await unlink5(path).catch(() => {});
  }
}
async function isIgnored(dir, ids) {
  for (const id of ids)
    if (await stat5(`${dir}/${id}`).then(() => true, () => false))
      return true;
  return false;
}
async function runCursorHook(raw, deps = {}) {
  try {
    const parsed = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed))
      return;
    const input = parsed;
    if (!isCursorInvocation(input, deps.env ?? process.env))
      return;
    const now = (deps.now ?? Date.now)();
    await atomicWrite(deps.stampPath ?? lastHookPath("cursor"), String(now)).catch(() => {});
    const kind = cursorEventKind(input);
    const ids = cursorSessionIds(input);
    if (!kind || ids.length === 0)
      return;
    const ignoredDir = deps.ignoredDir ?? CURSOR_IGNORED_DIR;
    if (input.is_background_agent === true) {
      await markIgnored(ignoredDir, ids, now).catch(() => {});
      return;
    }
    if (kind === "start")
      return;
    const config = deps.config !== undefined ? deps.config : await loadConfig();
    if (!config)
      return;
    const sessionsDir = deps.sessionsDir ?? SESSIONS_DIR;
    let sessionId = ids[0];
    let record = null;
    for (const id of ids) {
      const found = await readRecord(id, sessionsDir);
      if (found) {
        sessionId = id;
        record = found;
        break;
      }
    }
    if (record && record.agent !== "cursor")
      return;
    const plan = planCursor(kind, input, record, now);
    if (!plan)
      return;
    if (!record && await isIgnored(ignoredDir, ids))
      return;
    const machine = config.machineName ?? hostname().replace(/\.local$/, "");
    const roots = Array.isArray(input.workspace_roots) ? input.workspace_roots : [];
    const cwd = str(roots[0]) ?? str(input.cwd);
    const folder = folderIdentity(cwd, record);
    const title = (kind === "tool" || kind === "stop" ? (deps.chatTitle ?? cursorChatTitle)(sessionId) : undefined) ?? record?.title ?? await cursorAdapter.title({ sessionId, prefix: "", input });
    const model = cursorModel(input) ?? record?.model;
    const startedAt = typeof record?.sessionStartedAt === "number" && Number.isFinite(record.sessionStartedAt) ? record.sessionStartedAt : now;
    const transcript = str(input.transcript_path) ?? record?.transcript ?? "";
    let pid = record?.pid;
    let ownerCheckedAt = typeof record?.ownerCheckedAt === "number" ? record.ownerCheckedAt : undefined;
    const retryDue = pid === CURSOR_UNKNOWN_OWNER_PID && kind === "prompt" && (ownerCheckedAt === undefined || now - ownerCheckedAt >= CURSOR_OWNER_RETRY_MS);
    if (typeof pid !== "number" || retryDue) {
      pid = (deps.ownerPid ?? resolveOwnerPid)() ?? CURSOR_UNKNOWN_OWNER_PID;
      if (pid !== CURSOR_UNKNOWN_OWNER_PID && !pidAlive(pid))
        pid = CURSOR_UNKNOWN_OWNER_PID;
      ownerCheckedAt = now;
    }
    if (pid !== CURSOR_UNKNOWN_OWNER_PID)
      ownerCheckedAt = undefined;
    const envelopeTs = nextEnvelopeTs(record, now);
    const envelope = await buildEnvelope({ session_id: sessionId, ...cwd ? { cwd } : {} }, machine, envelopeTs, title, config.e2eKey, false, "cursor", startedAt, plan.turnStartedAt, folder, model, { op: plan.op, prio: plan.prio, status: plan.status });
    if (!envelope)
      return;
    const origin = record?.origin ?? {
      hook_event_name: str(input.hook_event_name) ?? kind,
      ...cwd ? { cwd } : {},
      ppid: process.ppid
    };
    await trackSessionAt(sessionsDir, sessionId, plan.op, plan.prio, plan.status, envelope.blob, machine, folder, transcript, "cursor", startedAt, plan.turnStartedAt, plan.generation, title, config.pairingId, model, false, pid, origin, false, undefined, undefined, undefined, false, envelopeTs);
    const stoppedGeneration = plan.stoppedGeneration ?? (kind === "prompt" ? undefined : record?.stoppedGeneration);
    if (plan.op !== "end" && (stoppedGeneration !== undefined || ownerCheckedAt !== undefined)) {
      const written = await readRecord(sessionId, sessionsDir);
      if (written) {
        await atomicWrite(`${sessionsDir}/${sessionId}.json`, JSON.stringify({ ...written, stoppedGeneration, ownerCheckedAt }), 384);
      }
    }
    const trace = deps.trace ?? traceSession;
    if (!record)
      trace({ event: "create", sessionId, agent: "cursor", hook_event_name: origin.hook_event_name, origin });
    else if (plan.op === "end")
      trace({ event: "retire", sessionId, agent: "cursor", reason: "hook op:end" });
    const helper = (deps.ensureWatchdog ?? ensureWatchdogStatus)() ?? undefined;
    const frameMeta = { agent: "cursor", event: String(origin.hook_event_name ?? ""), ...helper ? { helper } : {} };
    await (deps.send ?? ((c, e, m) => sendHookFrame(c, e, m, { sessionsDir })))(config, envelope, frameMeta);
  } catch {}
}

// src/core/antigravity.ts
var EVENT_KINDS2 = {
  SessionStart: "start",
  PreInvocation: "turn",
  PostInvocation: "beat",
  PostToolUse: "beat",
  Stop: "stop"
};
var ANTIGRAVITY_EVENTS = Object.keys(EVENT_KINDS2);
var str2 = (v) => typeof v === "string" && v.length > 0 ? v : undefined;
function antigravityEventKind(argName, input) {
  if (argName)
    return EVENT_KINDS2[argName];
  if ("terminationReason" in input || "executionNum" in input || "fullyIdle" in input)
    return "stop";
  if ("toolCall" in input || "invocationNum" in input)
    return "beat";
  return;
}
var SAFE_ID2 = /^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$/;
function antigravitySessionId(input) {
  const v = input.conversationId;
  return typeof v === "string" && SAFE_ID2.test(v) ? v : undefined;
}
function antigravityCwd(input) {
  const first = Array.isArray(input.workspacePaths) ? str2(input.workspacePaths[0]) : undefined;
  if (!first)
    return;
  if (first.startsWith("file://")) {
    try {
      return decodeURIComponent(new URL(first).pathname);
    } catch {
      return;
    }
  }
  return first.startsWith("/") ? first : undefined;
}
function antigravityOwnerPid(chain) {
  const exe = (c) => c.trimStart().split(/\s/, 1)[0] ?? "";
  const base = (p) => p.slice(p.lastIndexOf("/") + 1);
  const cli = chain.find((p) => p.command !== undefined && base(exe(p.command)) === "agy");
  if (cli)
    return cli.pid;
  for (let i = chain.length - 1;i >= 0; i--) {
    const c = chain[i].command;
    if (c !== undefined && (/^\/(?:(?! \/).)*\/Antigravity\.app\/Contents\/MacOS\/Antigravity(?:\s|$)/.test(c) || base(exe(c)) === "antigravity"))
      return chain[i].pid;
  }
  return;
}
function antigravityHookParent(env, alive = pidAlive) {
  const raw = env.NOMO_HOOK_PPID;
  if (!raw || !/^[0-9]{1,10}$/.test(raw))
    return;
  const pid = Number(raw);
  return pid > 1 && alive(pid) ? pid : undefined;
}
function resolveOwnerPid2() {
  const parent = antigravityHookParent(process.env);
  if (parent !== undefined)
    return parent;
  const pids = [process.ppid, ...pidAncestors(process.ppid)];
  return antigravityOwnerPid(pids.map((pid) => ({ pid, command: pidCommand(pid) })));
}
var ANTIGRAVITY_TERMINATE = '{"terminationBehavior":"terminate"}';
var ANTIGRAVITY_STOP_REASON = "Stopped from phone";
var ANTIGRAVITY_INTERRUPT_MAX_AGE_MS = 60 * 60000;
var ANTIGRAVITY_INTERRUPT_SUFFIX = ".agy-interrupt";
function antigravityStopRequested(sessionsDir, sessionId, now) {
  return interruptFlagSetAt(sessionsDir, sessionId, now, ANTIGRAVITY_INTERRUPT_MAX_AGE_MS, ANTIGRAVITY_INTERRUPT_SUFFIX);
}
var clearStop = (sessionsDir, sessionId) => clearInterruptFlagAt(sessionsDir, sessionId, ANTIGRAVITY_INTERRUPT_SUFFIX);
async function pruneStaleAntigravityStops(sessionsDir, now) {
  let names = [];
  try {
    names = await readdir7(sessionsDir);
  } catch {
    return;
  }
  for (const name of names) {
    if (!name.endsWith(ANTIGRAVITY_INTERRUPT_SUFFIX))
      continue;
    const id = name.slice(0, -ANTIGRAVITY_INTERRUPT_SUFFIX.length);
    if (!await antigravityStopRequested(sessionsDir, id, now))
      await clearStop(sessionsDir, id);
  }
}
var ANTIGRAVITY_KEEPALIVE_MS = 15000;
function planAntigravity(kind, record, now) {
  const nowSec = Math.floor(now / 1000);
  if (!record)
    return kind === "turn" ? { op: "start", prio: 0, status: "working", turnStartedAt: nowSec } : null;
  const cachedTurn = typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? record.turnStartedAt : undefined;
  const isDone = record.op === "done" || record.lastEvent === "done";
  switch (kind) {
    case "turn":
    case "beat":
      if (isDone)
        return kind === "turn" ? { op: "update", prio: 0, status: "working", turnStartedAt: nowSec } : null;
      if (typeof record.ts === "number" && now - record.ts < ANTIGRAVITY_KEEPALIVE_MS)
        return null;
      return { op: "update", prio: 0, status: "working", turnStartedAt: cachedTurn };
    case "stop":
      if (isDone && record.donePending !== true)
        return null;
      return { op: "done", prio: 0, status: "done", turnStartedAt: cachedTurn };
    default:
      return null;
  }
}
function emitStdout(line) {
  return new Promise((resolve) => {
    process.stdout.on("error", () => resolve());
    try {
      process.stdout.write(`${line}
`, () => resolve());
    } catch {
      resolve();
    }
  });
}
async function runAntigravityHook(raw, eventName, deps = {}) {
  try {
    const parsed = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed))
      return;
    const input = parsed;
    const sessionId = antigravitySessionId(input);
    if (!sessionId)
      return;
    const now = (deps.now ?? Date.now)();
    await atomicWrite(deps.stampPath ?? lastHookPath("antigravity"), String(now)).catch(() => {});
    let kind = antigravityEventKind(eventName, input);
    if (!kind || kind === "start")
      return;
    const sessionsDir = deps.sessionsDir ?? SESSIONS_DIR;
    const sync = deps.canTerminate !== false;
    let answered = false;
    const answer = async (line) => {
      answered = true;
      await (deps.emit ?? emitStdout)(line);
    };
    const release = async () => {
      if (sync && !answered) {
        answered = true;
        if (!deps.emit)
          await emitStdout("");
      }
    };
    if (eventName === "PostInvocation" && sync)
      await pruneStaleAntigravityStops(sessionsDir, now);
    const stopPendingAtStop = sync && kind === "stop" && await antigravityStopRequested(sessionsDir, sessionId, now);
    if (eventName === "PostInvocation" && deps.canTerminate !== false && await antigravityStopRequested(sessionsDir, sessionId, now)) {
      await clearStop(sessionsDir, sessionId);
      await answer(ANTIGRAVITY_TERMINATE);
      (deps.trace ?? traceSession)({ event: "interrupt", sessionId, agent: "antigravity", result: "terminated" });
      kind = "stop";
    } else if (kind === "stop") {
      await clearStop(sessionsDir, sessionId);
    }
    const config = deps.config !== undefined ? deps.config : await loadConfig();
    if (!config)
      return;
    const record = await readRecord(sessionId, sessionsDir);
    if (record && record.agent !== "antigravity")
      return;
    if (kind === "turn" && record && (record.op === "done" || record.lastEvent === "done")) {
      await clearStop(sessionsDir, sessionId);
    }
    let repliesChanged = false;
    if (sync && eventName === "PreInvocation") {
      await pruneStaleReplies(sessionsDir);
      if (!await antigravityStopRequested(sessionsDir, sessionId, now)) {
        const replies = await takeReplies(sessionsDir, sessionId);
        if (replies.length > 0) {
          await answer(JSON.stringify({ injectSteps: replies.map((r) => ({ userMessage: r.text })) }));
          for (const r of replies)
            await writeReceipt(sessionsDir, sessionId, r.mid, "d");
          await clearNudge(sessionsDir, sessionId);
          (deps.trace ?? traceSession)({ event: "reply", sessionId, agent: "antigravity", result: "injected", count: replies.length });
          repliesChanged = true;
        }
      }
    } else if (sync && eventName === "Stop" && kind === "stop" && !stopPendingAtStop && !(record && (record.op === "done" || record.lastEvent === "done")) && await hasQueuedReplies(sessionsDir, sessionId) && !await nudgedRecently(sessionsDir, sessionId, now)) {
      await markNudged(sessionsDir, sessionId, now);
      await answer(JSON.stringify({ decision: "continue", reason: ANTIGRAVITY_REPLY_NUDGE }));
      (deps.trace ?? traceSession)({ event: "reply", sessionId, agent: "antigravity", result: "continued" });
      kind = "beat";
    }
    await release();
    if (eventName === "PreInvocation" && await confirmResume(sessionsDir, sessionId))
      repliesChanged = true;
    const plan = planAntigravity(kind, record, now) ?? (repliesChanged ? { op: "update", prio: 0, status: "working", turnStartedAt: record?.turnStartedAt } : null);
    if (!plan)
      return;
    const machine = config.machineName ?? hostname().replace(/\.local$/, "");
    const cwd = antigravityCwd(input);
    const folder = folderIdentity(cwd, record);
    const transcript = str2(input.transcriptPath) ?? record?.transcript ?? "";
    const folderName = cwd ? basename5(cwd) || undefined : undefined;
    const kept = record?.title && record.title !== folderName ? record.title : undefined;
    const title = (deps.chatTitle ?? antigravityChatTitle)(sessionId, transcript || undefined) ?? kept ?? await (deps.firstPrompt ?? antigravityFirstPrompt)(transcript || undefined) ?? record?.title ?? folderName;
    const model = antigravityModel(input) ?? record?.model;
    const startedAt = typeof record?.sessionStartedAt === "number" && Number.isFinite(record.sessionStartedAt) ? record.sessionStartedAt : now;
    let pid = record?.pid;
    if (typeof pid === "number" && pid !== CURSOR_UNKNOWN_OWNER_PID && !pidAlive(pid)) {
      const parent = antigravityHookParent(process.env);
      if (parent !== undefined)
        pid = parent;
    }
    if (typeof pid !== "number") {
      pid = (deps.ownerPid ?? resolveOwnerPid2)() ?? CURSOR_UNKNOWN_OWNER_PID;
      if (pid !== CURSOR_UNKNOWN_OWNER_PID && !pidAlive(pid))
        pid = CURSOR_UNKNOWN_OWNER_PID;
    }
    const surface = antigravitySurface(transcript) ?? antigravitySurface(input.artifactDirectoryPath);
    const replies = await readReceipts(sessionsDir, sessionId);
    const envelopeTs = nextEnvelopeTs(record, now);
    const envelope = await buildEnvelope({ session_id: sessionId, ...cwd ? { cwd } : {} }, machine, envelopeTs, title, config.e2eKey, false, "antigravity", startedAt, plan.turnStartedAt, folder, model, { op: plan.op, prio: plan.prio, status: plan.status }, undefined, undefined, undefined, undefined, undefined, { ...surface ? { surface } : {}, ...Object.keys(replies).length > 0 ? { replies } : {} });
    if (!envelope)
      return;
    const origin = record?.origin ?? { hook_event_name: eventName ?? kind, ...cwd ? { cwd } : {}, ppid: process.ppid };
    await trackSessionAt(sessionsDir, sessionId, plan.op, plan.prio, plan.status, envelope.blob, machine, folder, transcript, "antigravity", startedAt, plan.turnStartedAt, undefined, title, config.pairingId, model, false, pid, origin, false, undefined, undefined, undefined, false, envelopeTs);
    if (!record)
      (deps.trace ?? traceSession)({ event: "create", sessionId, agent: "antigravity", hook_event_name: origin.hook_event_name, origin });
    const helper = (deps.ensureWatchdog ?? ensureWatchdogStatus)() ?? undefined;
    const frameMeta = { agent: "antigravity", event: String(origin.hook_event_name ?? ""), ...helper ? { helper } : {} };
    await (deps.send ?? ((c, e, m) => sendHookFrame(c, e, m, { sessionsDir })))(config, envelope, frameMeta);
  } catch {}
}

// src/core/codex-app-server-client.ts
var DEFAULT_RECONNECT_DELAY_MS = scaled(1000, timeScale());
var DEFAULT_MAX_RECONNECT_DELAY_MS = scaled(300000, timeScale());
var DEFAULT_MAX_RECONNECT_ATTEMPTS = 10;
var DEFAULT_REQUEST_TIMEOUT_MS = 1e4;
var defaultSetTimer = (callback, delayMs) => {
  const token = setTimeout(callback, delayMs);
  if (typeof token === "object" && token !== null && "unref" in token) {
    token.unref();
  }
  return token;
};
var defaultClearTimer = (token) => clearTimeout(token);
function rpcIdKey(id) {
  return `${typeof id}:${String(id)}`;
}
function asRecord(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? value : undefined;
}
function parseRequestId(value) {
  return typeof value === "string" || typeof value === "number" && Number.isFinite(value) ? value : undefined;
}
function parseThreadStatus(value) {
  const status = asRecord(value);
  if (!status || typeof status.type !== "string")
    return;
  if (status.type === "notLoaded" || status.type === "idle" || status.type === "systemError") {
    return { type: status.type };
  }
  if (status.type !== "active" || !Array.isArray(status.activeFlags))
    return;
  const activeFlags = [];
  for (const flag of status.activeFlags) {
    if (flag !== "waitingOnApproval" && flag !== "waitingOnUserInput")
      return;
    activeFlags.push(flag);
  }
  return { type: "active", activeFlags };
}
function parseQuestion(value) {
  const q = asRecord(value);
  if (!q || typeof q.id !== "string" || q.id.length === 0 || typeof q.header !== "string" || typeof q.question !== "string" || q.question.length === 0 || typeof q.isOther !== "boolean" || typeof q.isSecret !== "boolean")
    return;
  let options = null;
  if (q.options !== null && q.options !== undefined) {
    if (!Array.isArray(q.options))
      return;
    options = [];
    for (const raw of q.options) {
      const option = asRecord(raw);
      if (!option || typeof option.label !== "string" || option.label.length === 0 || typeof option.description !== "string")
        return;
      options.push({ label: option.label, description: option.description });
    }
    if (options.length === 0)
      return;
  }
  return {
    id: q.id,
    header: q.header,
    question: q.question,
    isOther: q.isOther,
    isSecret: q.isSecret,
    options
  };
}
function parseUserInputParams(value) {
  const params = asRecord(value);
  if (!params || typeof params.threadId !== "string" || params.threadId.length === 0 || typeof params.turnId !== "string" || params.turnId.length === 0 || typeof params.itemId !== "string" || params.itemId.length === 0 || !Array.isArray(params.questions) || params.questions.length === 0)
    return;
  const questions = [];
  const ids = new Set;
  for (const raw of params.questions) {
    const question = parseQuestion(raw);
    if (!question || ids.has(question.id))
      return;
    ids.add(question.id);
    questions.push(question);
  }
  const autoResolutionMs = params.autoResolutionMs === null || params.autoResolutionMs === undefined ? null : typeof params.autoResolutionMs === "number" && Number.isFinite(params.autoResolutionMs) && params.autoResolutionMs >= 0 ? params.autoResolutionMs : undefined;
  if (autoResolutionMs === undefined)
    return;
  return {
    threadId: params.threadId,
    turnId: params.turnId,
    itemId: params.itemId,
    questions,
    autoResolutionMs
  };
}
function identitiesEqual(a, b) {
  return a.connectionEpoch === b.connectionEpoch && a.requestId === b.requestId && a.threadId === b.threadId && a.turnId === b.turnId && a.itemId === b.itemId;
}
function validAnswers(request, answers) {
  const keys = Object.keys(answers);
  if (keys.length !== request.questions.length)
    return false;
  const known = new Set(request.questions.map((q) => q.id));
  if (keys.some((key) => !known.has(key)))
    return false;
  for (const question of request.questions) {
    const selected = answers[question.id];
    if (!Array.isArray(selected) || selected.length === 0 || selected.some((answer) => typeof answer !== "string" || answer.trim().length === 0))
      return false;
    if (question.options !== null && !question.isOther) {
      const labels = new Set(question.options.map((option) => option.label));
      if (selected.some((answer) => !labels.has(answer)))
        return false;
    }
  }
  return true;
}

class CodexAppServerClient {
  options;
  stateValue = "stopped";
  shouldRun = false;
  connectionEpoch = 0;
  transport;
  reconnectTimer;
  reconnectAttempts = 0;
  nextRpcId = 1;
  pendingRpc = new Map;
  pendingUserInput = new Map;
  connectPromise;
  constructor(options) {
    this.options = {
      ...options,
      clientName: options.clientName ?? "nomo",
      clientTitle: options.clientTitle ?? "Nomo Remote Input",
      reconnectDelayMs: options.reconnectDelayMs ?? DEFAULT_RECONNECT_DELAY_MS,
      maxReconnectDelayMs: options.maxReconnectDelayMs ?? DEFAULT_MAX_RECONNECT_DELAY_MS,
      maxReconnectAttempts: options.maxReconnectAttempts ?? DEFAULT_MAX_RECONNECT_ATTEMPTS,
      requestTimeoutMs: options.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS,
      now: options.now ?? Date.now,
      setTimer: options.setTimer ?? defaultSetTimer,
      clearTimer: options.clearTimer ?? defaultClearTimer
    };
  }
  get state() {
    return this.stateValue;
  }
  async start() {
    this.shouldRun = true;
    this.reconnectAttempts = 0;
    return this.connect();
  }
  async stop() {
    this.shouldRun = false;
    this.reconnectAttempts = 0;
    if (this.reconnectTimer !== undefined) {
      this.options.clearTimer(this.reconnectTimer);
      this.reconnectTimer = undefined;
    }
    const transport = this.transport;
    this.disconnect(this.connectionEpoch, "connection-lost", false);
    this.connectionEpoch += 1;
    this.connectPromise = undefined;
    try {
      await transport?.close();
    } catch {}
    this.setState("stopped");
  }
  async listThreads(params = {}) {
    const result = asRecord(await this.request("thread/list", params));
    if (!result || !Array.isArray(result.data))
      throw new Error("Invalid thread/list response");
    const data = [];
    for (const value of result.data) {
      const thread = asRecord(value);
      if (!thread || typeof thread.id !== "string" || thread.id.length === 0) {
        throw new Error("Invalid thread/list thread");
      }
      data.push(thread);
    }
    return { ...result, data };
  }
  async listLoadedThreads(params = {}) {
    const result = asRecord(await this.request("thread/loaded/list", params));
    if (!result || !Array.isArray(result.data) || result.data.some((id) => typeof id !== "string" || id.length === 0) || !(result.nextCursor === null || typeof result.nextCursor === "string")) {
      throw new Error("Invalid thread/loaded/list response");
    }
    return { data: [...result.data], nextCursor: result.nextCursor };
  }
  async resumeThread(threadId, params = {}) {
    if (threadId.length === 0)
      throw new Error("threadId is required");
    const result = asRecord(await this.request("thread/resume", { ...params, threadId }));
    const thread = asRecord(result?.thread);
    if (!result || !thread || thread.id !== threadId)
      throw new Error("Invalid thread/resume response");
    return { ...result, thread };
  }
  async readThreadStatus(threadId) {
    if (threadId.length === 0)
      throw new Error("threadId is required");
    const result = asRecord(await this.request("thread/read", { threadId, includeTurns: false }));
    const thread = asRecord(result?.thread);
    const status = parseThreadStatus(thread?.status);
    if (!result || !thread || thread.id !== threadId || !status) {
      throw new Error("Invalid thread/read response");
    }
    return status;
  }
  async answerUserInput(identity, answers) {
    const key = rpcIdKey(identity.requestId);
    const pending = this.pendingUserInput.get(key);
    if (!pending || !identitiesEqual(pending.request.identity, identity))
      return "stale";
    if (pending.responseSent || pending.interruptConfirmed || pending.interruptInFlight)
      return "already-sent";
    if (!validAnswers(pending.request, answers))
      return "invalid";
    if (this.stateValue !== "ready" || identity.connectionEpoch !== this.connectionEpoch || !this.transport)
      return "stale";
    pending.responseSent = true;
    const wireAnswers = {};
    for (const question of pending.request.questions) {
      wireAnswers[question.id] = { answers: [...answers[question.id]] };
    }
    try {
      await this.transport.send({ id: identity.requestId, result: { answers: wireAnswers } });
      return "sent";
    } catch (error) {
      this.reportError(error, "Failed to answer Codex user input");
      this.disconnect(this.connectionEpoch, "connection-lost", true);
      return "transport-error";
    }
  }
  async interruptUserInput(identity) {
    const key = rpcIdKey(identity.requestId);
    const pending = this.pendingUserInput.get(key);
    if (!pending || !identitiesEqual(pending.request.identity, identity))
      return "stale";
    if (pending.responseSent || pending.interruptConfirmed || pending.interruptInFlight)
      return "already-sent";
    if (this.stateValue !== "ready" || identity.connectionEpoch !== this.connectionEpoch || !this.transport) {
      return "stale";
    }
    pending.interruptAttempted = true;
    pending.interruptInFlight = true;
    try {
      await this.request("turn/interrupt", {
        threadId: identity.threadId,
        turnId: identity.turnId
      });
      pending.interruptInFlight = false;
      pending.interruptConfirmed = true;
      return "sent";
    } catch (error) {
      pending.interruptInFlight = false;
      this.reportError(error, "Failed to interrupt Codex user input");
      return "transport-error";
    }
  }
  async interruptTurn(threadId, turnId) {
    if (this.stateValue !== "ready" || !this.transport)
      return "unavailable";
    try {
      await this.request("turn/interrupt", { threadId, turnId });
      return "sent";
    } catch (error) {
      this.reportError(error, "Failed to interrupt Codex turn");
      return "failed";
    }
  }
  connect() {
    if (!this.shouldRun)
      return Promise.resolve(false);
    if (this.stateValue === "ready")
      return Promise.resolve(true);
    if (this.connectPromise)
      return this.connectPromise;
    const attempt = this.connectOnce().finally(() => {
      if (this.connectPromise === attempt)
        this.connectPromise = undefined;
    });
    this.connectPromise = attempt;
    return attempt;
  }
  async connectOnce() {
    this.setState("connecting");
    const epoch = ++this.connectionEpoch;
    const transport = this.options.transportFactory();
    this.transport = transport;
    try {
      await transport.open({
        onMessage: (message) => this.onMessage(epoch, message),
        onClose: (error) => {
          if (error !== undefined)
            this.reportError(error, "Codex app-server transport closed");
          this.disconnect(epoch, "connection-lost", true);
        }
      });
      if (epoch !== this.connectionEpoch || this.transport !== transport || !this.shouldRun) {
        await this.abandon(transport);
        return false;
      }
      await this.request("initialize", {
        clientInfo: {
          name: this.options.clientName,
          title: this.options.clientTitle,
          version: this.options.clientVersion
        },
        capabilities: { experimentalApi: true, requestAttestation: false }
      }, true);
      if (epoch !== this.connectionEpoch || this.transport !== transport || !this.shouldRun) {
        await this.abandon(transport);
        return false;
      }
      await transport.send({ method: "initialized" });
      this.reconnectAttempts = 0;
      this.setState("ready");
      return true;
    } catch (error) {
      this.reportError(error, "Failed to initialize Codex app-server");
      this.disconnect(epoch, "connection-lost", true);
      try {
        await transport.close();
      } catch {}
      return false;
    }
  }
  request(method, params, duringInitialize = false) {
    if (!this.transport || !duringInitialize && this.stateValue !== "ready") {
      return Promise.reject(new Error("Codex app-server is not ready"));
    }
    const id = this.nextRpcId++;
    const key = rpcIdKey(id);
    return new Promise((resolve, reject) => {
      const timer = this.options.setTimer(() => {
        this.pendingRpc.delete(key);
        reject(new Error(`${method} timed out`));
      }, this.options.requestTimeoutMs);
      this.pendingRpc.set(key, { resolve, reject, timer });
      this.transport.send({ method, id, params }).catch((error) => {
        const pending = this.pendingRpc.get(key);
        if (!pending)
          return;
        this.pendingRpc.delete(key);
        this.options.clearTimer(pending.timer);
        pending.reject(error instanceof Error ? error : new Error(String(error)));
      });
    });
  }
  onMessage(epoch, message) {
    if (epoch !== this.connectionEpoch)
      return;
    const envelope = asRecord(message);
    if (!envelope) {
      this.reportError(new Error("Non-object JSON-RPC message"));
      return;
    }
    const id = parseRequestId(envelope.id);
    if (typeof envelope.method === "string") {
      if (envelope.method === "item/tool/requestUserInput" && id !== undefined) {
        this.onUserInputRequest(epoch, id, envelope.params);
      } else if (envelope.method === "serverRequest/resolved" && id === undefined) {
        this.onServerRequestResolved(envelope.params);
      }
      return;
    }
    if (id === undefined)
      return;
    const key = rpcIdKey(id);
    const pending = this.pendingRpc.get(key);
    if (!pending)
      return;
    this.pendingRpc.delete(key);
    this.options.clearTimer(pending.timer);
    const error = asRecord(envelope.error);
    if (error && typeof error.code === "number" && typeof error.message === "string") {
      const rpcError = error;
      pending.reject(new Error(`Codex RPC ${rpcError.code}: ${rpcError.message}`));
    } else if ("result" in envelope) {
      pending.resolve(envelope.result);
    } else {
      pending.reject(new Error("Malformed Codex RPC response"));
    }
  }
  onUserInputRequest(epoch, id, rawParams) {
    if (this.stateValue !== "ready") {
      this.reportError(new Error("Dropped item/tool/requestUserInput before the connection was ready"));
      return;
    }
    const parsed = parseUserInputParams(rawParams);
    if (!parsed) {
      this.reportError(new Error("Invalid item/tool/requestUserInput payload"));
      return;
    }
    const key = rpcIdKey(id);
    const existing = this.pendingUserInput.get(key);
    if (existing) {
      if (existing.responseSent || existing.interruptAttempted) {
        this.resolvePending(key, existing, existing.responseSent ? "response-sent" : "interrupt-sent");
      } else {
        this.reportError(new Error("Duplicate app-server request id"));
        return;
      }
    }
    const request = {
      identity: {
        connectionEpoch: epoch,
        requestId: id,
        threadId: parsed.threadId,
        turnId: parsed.turnId,
        itemId: parsed.itemId
      },
      questions: parsed.questions,
      autoResolutionMs: parsed.autoResolutionMs,
      receivedAtMs: this.options.now()
    };
    const entry = {
      request,
      responseSent: false,
      interruptAttempted: false,
      interruptConfirmed: false,
      interruptInFlight: false,
      expiryTimer: undefined
    };
    this.pendingUserInput.set(key, entry);
    this.armAutoResolution(key, entry);
    this.options.onUserInputRequest?.(request);
  }
  armAutoResolution(key, entry) {
    const timeoutMs = entry.request.autoResolutionMs;
    if (timeoutMs === null)
      return;
    entry.expiryTimer = this.options.setTimer(() => {
      entry.expiryTimer = undefined;
      if (this.pendingUserInput.get(key) !== entry)
        return;
      this.resolvePending(key, entry, this.attributionOf(entry));
    }, timeoutMs);
  }
  attributionOf(pending) {
    return pending.responseSent ? "response-sent" : pending.interruptAttempted ? "interrupt-sent" : "server-cleared";
  }
  resolvePending(key, pending, resolution) {
    this.pendingUserInput.delete(key);
    if (pending.expiryTimer !== undefined) {
      this.options.clearTimer(pending.expiryTimer);
      pending.expiryTimer = undefined;
    }
    this.options.onUserInputResolved?.(pending.request, resolution);
  }
  onServerRequestResolved(rawParams) {
    const params = asRecord(rawParams);
    const id = parseRequestId(params?.requestId);
    if (!params || id === undefined || typeof params.threadId !== "string")
      return;
    const key = rpcIdKey(id);
    const pending = this.pendingUserInput.get(key);
    if (!pending)
      return;
    if (pending.request.identity.threadId !== params.threadId) {
      this.reportError(new Error("serverRequest/resolved identity mismatch"));
      return;
    }
    this.resolvePending(key, pending, this.attributionOf(pending));
  }
  async abandon(transport) {
    if (this.transport === transport)
      this.transport = undefined;
    try {
      await transport.close();
    } catch {}
  }
  disconnect(epoch, resolution, reconnect) {
    if (epoch !== this.connectionEpoch)
      return;
    this.transport = undefined;
    for (const pending of this.pendingRpc.values()) {
      this.options.clearTimer(pending.timer);
      pending.reject(new Error("Codex app-server disconnected"));
    }
    this.pendingRpc.clear();
    const pendingInput = [...this.pendingUserInput.entries()];
    this.pendingUserInput.clear();
    for (const [, pending] of pendingInput) {
      if (pending.expiryTimer !== undefined) {
        this.options.clearTimer(pending.expiryTimer);
        pending.expiryTimer = undefined;
      }
      this.options.onUserInputResolved?.(pending.request, resolution);
    }
    if (this.shouldRun) {
      this.setState("disconnected");
      if (reconnect)
        this.scheduleReconnect();
    }
  }
  scheduleReconnect() {
    if (this.reconnectTimer !== undefined)
      return;
    if (this.reconnectAttempts >= this.options.maxReconnectAttempts) {
      this.shouldRun = false;
      this.reportError(new Error(`Codex app-server reconnect gave up after ${this.reconnectAttempts} consecutive failures`));
      this.setState("stopped");
      return;
    }
    const delayMs = Math.min(this.options.reconnectDelayMs * 2 ** this.reconnectAttempts, this.options.maxReconnectDelayMs);
    this.reconnectAttempts += 1;
    this.reconnectTimer = this.options.setTimer(() => {
      this.reconnectTimer = undefined;
      this.connect().catch((error) => this.reportError(error, "Codex app-server reconnect failed"));
    }, delayMs);
  }
  setState(state) {
    if (this.stateValue === state)
      return;
    this.stateValue = state;
    this.options.onStateChange?.(state);
  }
  reportError(error, fallback = "Codex app-server client error") {
    this.options.onError?.(error instanceof Error ? error : new Error(`${fallback}: ${String(error)}`));
  }
}

// src/core/codex-proxy-transport.ts
import { spawn as spawn3 } from "node:child_process";
import { createHash as createHash2, randomBytes } from "node:crypto";
var WEBSOCKET_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
var DEFAULT_MAX_BUFFER_BYTES = 1 << 20;
var DEFAULT_MAX_HANDSHAKE_BYTES = 16 << 10;
var MAX_FRAME_HEADER_BYTES = 10;
var CODEX_PROXY_STDOUT_ENDED = "Codex app-server proxy stdout ended";
function defaultSpawnProxy(command, args) {
  return spawn3(command, [...args], { stdio: ["pipe", "pipe", "pipe"] });
}
function asError(value, fallback) {
  return value instanceof Error ? value : new Error(value === undefined ? fallback : String(value));
}
function websocketAccept(key) {
  return createHash2("sha1").update(key + WEBSOCKET_GUID).digest("base64");
}
function parseUpgradeResponse(raw, key) {
  const text = raw.toString("latin1");
  const lines = text.split(`\r
`);
  if (!/^HTTP\/1\.[01] 101(?:\s|$)/i.test(lines[0] ?? "")) {
    throw new Error(`Codex app-server websocket upgrade failed: ${lines[0] || "empty response"}`);
  }
  const headers = new Map;
  for (const line of lines.slice(1)) {
    const colon = line.indexOf(":");
    if (colon <= 0)
      continue;
    const name = line.slice(0, colon).trim().toLowerCase();
    const value = line.slice(colon + 1).trim();
    const values = headers.get(name) ?? [];
    values.push(value);
    headers.set(name, values);
  }
  const tokens = (name) => (headers.get(name) ?? []).flatMap((value) => value.split(",")).map((value) => value.trim().toLowerCase());
  if (!tokens("upgrade").includes("websocket") || !tokens("connection").includes("upgrade")) {
    throw new Error("Codex app-server returned an invalid websocket upgrade response");
  }
  if ((headers.get("sec-websocket-accept") ?? [])[0] !== websocketAccept(key)) {
    throw new Error("Codex app-server returned an invalid Sec-WebSocket-Accept header");
  }
}
function encodeClientFrame(opcode, payload, random) {
  if (payload.byteLength > Number.MAX_SAFE_INTEGER)
    throw new Error("Websocket payload is too large");
  const extended = payload.byteLength < 126 ? 0 : payload.byteLength <= 65535 ? 2 : 8;
  const frame = Buffer.allocUnsafe(2 + extended + 4 + payload.byteLength);
  frame[0] = 128 | opcode;
  if (extended === 0)
    frame[1] = 128 | payload.byteLength;
  else if (extended === 2) {
    frame[1] = 128 | 126;
    frame.writeUInt16BE(payload.byteLength, 2);
  } else {
    frame[1] = 128 | 127;
    frame.writeBigUInt64BE(BigInt(payload.byteLength), 2);
  }
  const maskOffset = 2 + extended;
  const mask = Buffer.from(random(4));
  if (mask.byteLength !== 4)
    throw new Error("randomBytes must return the requested byte count");
  mask.copy(frame, maskOffset);
  const payloadOffset = maskOffset + 4;
  for (let index = 0;index < payload.byteLength; index++) {
    frame[payloadOffset + index] = payload[index] ^ mask[index % 4];
  }
  return frame;
}

class CodexProxyTransport {
  options;
  child;
  handlers;
  buffer = Buffer.alloc(0);
  handshakeKey = "";
  upgraded = false;
  closing = false;
  ended = false;
  fragmented;
  fragmentedBytes = 0;
  openResolve;
  openReject;
  stderrTail = "";
  constructor(options = {}) {
    const maxBufferBytes = options.maxBufferBytes ?? DEFAULT_MAX_BUFFER_BYTES;
    const maxHandshakeBytes = options.maxHandshakeBytes ?? DEFAULT_MAX_HANDSHAKE_BYTES;
    if (!Number.isSafeInteger(maxBufferBytes) || maxBufferBytes < 1)
      throw new Error("maxBufferBytes must be positive");
    if (!Number.isSafeInteger(maxHandshakeBytes) || maxHandshakeBytes < 1)
      throw new Error("maxHandshakeBytes must be positive");
    this.options = {
      codexPath: options.codexPath ?? "codex",
      socketPath: options.socketPath,
      maxBufferBytes,
      maxHandshakeBytes,
      spawnProxy: options.spawnProxy ?? defaultSpawnProxy,
      randomBytes: options.randomBytes ?? randomBytes
    };
  }
  open(handlers) {
    if (this.child || this.openResolve || this.upgraded || this.ended) {
      return Promise.reject(new Error("Codex proxy transport has already been opened"));
    }
    this.handlers = handlers;
    const args = ["app-server", "proxy"];
    if (this.options.socketPath)
      args.push("--sock", this.options.socketPath);
    try {
      this.child = this.options.spawnProxy(this.options.codexPath, args);
    } catch (error) {
      return Promise.reject(asError(error, "Failed to spawn Codex app-server proxy"));
    }
    const child = this.child;
    child.stdout.on("data", this.onStdoutData);
    child.stdout.on("end", this.onStdoutEnd);
    child.stdout.on("error", this.onStreamError);
    child.stdin.on("error", this.onStreamError);
    child.stderr?.on("data", this.onStderrData);
    child.stderr?.on("error", this.onStderrError);
    child.on("error", this.onChildError);
    child.on("exit", this.onChildExit);
    let keyBytes;
    try {
      keyBytes = this.options.randomBytes(16);
      if (keyBytes.byteLength !== 16)
        throw new Error("randomBytes must return the requested byte count");
    } catch (error) {
      this.finish(asError(error, "Could not create websocket key"));
      return Promise.reject(asError(error, "Could not create websocket key"));
    }
    this.handshakeKey = Buffer.from(keyBytes).toString("base64");
    const request = [
      "GET / HTTP/1.1",
      "Host: localhost",
      "Connection: Upgrade",
      "Upgrade: websocket",
      "Sec-WebSocket-Version: 13",
      `Sec-WebSocket-Key: ${this.handshakeKey}`,
      "",
      ""
    ].join(`\r
`);
    return new Promise((resolve, reject) => {
      this.openResolve = resolve;
      this.openReject = reject;
      this.writeRaw(request).catch((error) => this.finish(error));
    });
  }
  async send(message) {
    if (!this.upgraded || this.closing || this.ended)
      throw new Error("Codex proxy transport is not open");
    let encoded;
    try {
      encoded = Buffer.from(JSON.stringify(message), "utf8");
    } catch (error) {
      throw asError(error, "Could not encode Codex RPC message");
    }
    if (encoded.byteLength > this.options.maxBufferBytes)
      throw new Error("Codex RPC message exceeds transport limit");
    await this.writeFrame(1, encoded);
  }
  async close() {
    if (this.ended || this.closing)
      return;
    this.closing = true;
    if (this.upgraded) {
      try {
        await this.writeFrame(8, Buffer.alloc(0));
      } catch {}
    }
    this.finish();
  }
  onStdoutData = (chunk) => {
    if (this.ended || this.closing)
      return;
    const incoming = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    const receiveLimit = this.upgraded ? this.options.maxBufferBytes + MAX_FRAME_HEADER_BYTES : this.options.maxHandshakeBytes + this.options.maxBufferBytes + MAX_FRAME_HEADER_BYTES;
    if (this.buffer.byteLength + incoming.byteLength > receiveLimit) {
      this.finish(new Error("Codex proxy transport receive buffer exceeded its limit"));
      return;
    }
    this.buffer = this.buffer.byteLength === 0 ? Buffer.from(incoming) : Buffer.concat([this.buffer, incoming]);
    try {
      if (!this.upgraded && !this.consumeHandshake())
        return;
      this.consumeFrames();
    } catch (error) {
      this.finish(asError(error, "Invalid Codex app-server websocket data"));
    }
  };
  onStdoutEnd = () => this.finish(new Error(CODEX_PROXY_STDOUT_ENDED));
  onStreamError = (error) => this.finish(asError(error, "Codex app-server proxy stream failed"));
  onStderrError = () => {};
  onStderrData = (chunk) => {
    this.stderrTail = (this.stderrTail + Buffer.from(chunk).toString("utf8")).slice(-4096);
  };
  onChildError = (error) => this.finish(asError(error, "Codex app-server proxy failed"));
  onChildExit = (code, signal) => {
    const suffix = this.stderrTail.trim();
    const detail = signal ? `signal ${signal}` : `code ${code ?? "unknown"}`;
    this.finish(new Error(`Codex app-server proxy exited with ${detail}${suffix ? `: ${suffix}` : ""}`));
  };
  consumeHandshake() {
    const boundary = this.buffer.indexOf(`\r
\r
`);
    if (boundary < 0) {
      if (this.buffer.byteLength > this.options.maxHandshakeBytes)
        throw new Error("Codex websocket handshake exceeded its limit");
      return false;
    }
    const end = boundary + 4;
    if (end > this.options.maxHandshakeBytes)
      throw new Error("Codex websocket handshake exceeded its limit");
    parseUpgradeResponse(this.buffer.subarray(0, end), this.handshakeKey);
    this.buffer = this.buffer.subarray(end);
    this.upgraded = true;
    const resolve = this.openResolve;
    this.openResolve = undefined;
    this.openReject = undefined;
    resolve?.();
    return true;
  }
  consumeFrames() {
    while (this.buffer.byteLength >= 2) {
      const first = this.buffer[0];
      const second = this.buffer[1];
      const fin = (first & 128) !== 0;
      const opcode = first & 15;
      if ((first & 112) !== 0)
        throw new Error("Unsupported websocket extension bits");
      if ((second & 128) !== 0)
        throw new Error("Codex app-server sent a masked websocket frame");
      let offset = 2;
      let length = second & 127;
      if (length === 126) {
        if (this.buffer.byteLength < 4)
          return;
        length = this.buffer.readUInt16BE(2);
        offset = 4;
      } else if (length === 127) {
        if (this.buffer.byteLength < 10)
          return;
        const longLength = this.buffer.readBigUInt64BE(2);
        if (longLength > BigInt(this.options.maxBufferBytes))
          throw new Error("Websocket frame exceeds transport limit");
        length = Number(longLength);
        offset = 10;
      }
      if (length > this.options.maxBufferBytes)
        throw new Error("Websocket frame exceeds transport limit");
      const control = opcode >= 8;
      if (control && (!fin || length > 125))
        throw new Error("Invalid websocket control frame");
      if (this.buffer.byteLength < offset + length)
        return;
      const payload = Buffer.from(this.buffer.subarray(offset, offset + length));
      this.buffer = this.buffer.subarray(offset + length);
      this.onFrame(fin, opcode, payload);
      if (this.ended)
        return;
    }
  }
  onFrame(fin, opcode, payload) {
    switch (opcode) {
      case 0:
        if (!this.fragmented)
          throw new Error("Unexpected websocket continuation frame");
        this.appendFragment(payload);
        if (fin)
          this.finishTextMessage();
        return;
      case 1:
        if (this.fragmented)
          throw new Error("New websocket data frame before fragmented message finished");
        if (fin)
          this.deliverText(payload);
        else {
          this.fragmented = [];
          this.fragmentedBytes = 0;
          this.appendFragment(payload);
        }
        return;
      case 2:
        throw new Error("Codex app-server sent an unsupported binary websocket frame");
      case 8:
        if (payload.byteLength === 1)
          throw new Error("Invalid websocket close payload");
        this.closing = true;
        this.writeFrame(8, payload).catch(() => {
          return;
        }).finally(() => this.finish()).catch(() => {
          return;
        });
        return;
      case 9:
        this.writeFrame(10, payload).catch((error) => this.finish(error)).catch(() => {
          return;
        });
        return;
      case 10:
        return;
      default:
        throw new Error(`Unsupported websocket opcode ${opcode}`);
    }
  }
  appendFragment(payload) {
    this.fragmentedBytes += payload.byteLength;
    if (this.fragmentedBytes > this.options.maxBufferBytes)
      throw new Error("Websocket message exceeds transport limit");
    this.fragmented.push(payload);
  }
  finishTextMessage() {
    const payload = Buffer.concat(this.fragmented ?? [], this.fragmentedBytes);
    this.fragmented = undefined;
    this.fragmentedBytes = 0;
    this.deliverText(payload);
  }
  deliverText(payload) {
    if (payload.byteLength > this.options.maxBufferBytes)
      throw new Error("Websocket message exceeds transport limit");
    let text;
    try {
      text = new TextDecoder("utf-8", { fatal: true }).decode(payload);
    } catch {
      throw new Error("Codex app-server sent invalid UTF-8");
    }
    let message;
    try {
      message = JSON.parse(text);
    } catch {
      throw new Error("Codex app-server sent invalid JSON");
    }
    this.handlers?.onMessage(message);
  }
  writeFrame(opcode, payload) {
    return this.writeRaw(encodeClientFrame(opcode, payload, this.options.randomBytes));
  }
  writeRaw(chunk) {
    const child = this.child;
    if (!child || this.ended)
      return Promise.reject(new Error("Codex proxy transport is closed"));
    return new Promise((resolve, reject) => {
      try {
        child.stdin.write(chunk, (error) => error ? reject(error) : resolve());
      } catch (error) {
        reject(asError(error, "Could not write to Codex app-server proxy"));
      }
    });
  }
  finish(error) {
    if (this.ended)
      return;
    this.ended = true;
    this.closing = false;
    const child = this.child;
    this.child = undefined;
    if (child) {
      child.stdout.removeListener("data", this.onStdoutData);
      child.stdout.removeListener("end", this.onStdoutEnd);
      child.stdout.removeListener("error", this.onStreamError);
      child.stdin.removeListener("error", this.onStreamError);
      child.stderr?.removeListener("data", this.onStderrData);
      child.stderr?.removeListener("error", this.onStderrError);
      child.removeListener("error", this.onChildError);
      child.removeListener("exit", this.onChildExit);
      try {
        child.stdin.end();
      } catch {}
      try {
        child.kill();
      } catch {}
    }
    const reject = this.openReject;
    const wasOpening = reject !== undefined;
    this.openResolve = undefined;
    this.openReject = undefined;
    if (wasOpening)
      reject(error ?? new Error("Codex proxy transport closed during websocket upgrade"));
    else if (this.upgraded)
      this.handlers?.onClose(error);
    this.upgraded = false;
    this.buffer = Buffer.alloc(0);
    this.fragmented = undefined;
    this.fragmentedBytes = 0;
  }
}

// src/core/lan-listener.ts
import { createServer } from "node:http";
import { readFile as readFile8 } from "node:fs/promises";
import { networkInterfaces } from "node:os";

// src/core/lan-frames.ts
import { execFile as execFile3 } from "node:child_process";
import { watch } from "node:fs";
import { readdir as readdir8, readFile as readFile7 } from "node:fs/promises";
import { basename as basename6 } from "node:path";
import { promisify as promisify3 } from "node:util";

// src/core/lan-wire.ts
var LAN_PATH = "/v1/lan";
var LAN_ENVELOPE_VERSION = 1;
var LAN_TTL_MS = 120000;
var LAN_FUTURE_SKEW_MS = 30000;
var LAN_NONCE_MAX_CHARS = 64;
var LAN_REQUEST_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
var LAN_ANSWER_BLOB_MAX_CHARS = 3072;
var LAN_COMMAND_BLOB_MAX_CHARS = 20480;
var LAN_FRAMES_WAIT_MAX_MS = 25000;
function parseLanFramesRequest(payload) {
  const sinceSeq = payload.sinceSeq;
  const waitMs = payload.waitMs;
  if (typeof sinceSeq !== "number" || !Number.isInteger(sinceSeq))
    return null;
  if (sinceSeq < 0 || sinceSeq > Number.MAX_SAFE_INTEGER)
    return null;
  if (typeof waitMs !== "number" || !Number.isInteger(waitMs))
    return null;
  if (waitMs < 0 || waitMs > LAN_FRAMES_WAIT_MAX_MS)
    return null;
  return { sinceSeq, waitMs };
}
var LAN_SESSION_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
function parseLanReadRequest(payload) {
  const what = payload.what;
  const sessionId = payload.sessionId;
  if (what !== "plan" && what !== "permission-detail" && what !== "permission-questions")
    return null;
  if (typeof sessionId !== "string" || !LAN_SESSION_ID_RE.test(sessionId))
    return null;
  return { what, sessionId };
}
var LAN_STATE_PATH = `${CC_DIR}/lan.json`;
function parseLanState(raw) {
  try {
    const parsed = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null)
      return null;
    const s = parsed;
    if (typeof s.port !== "number" || !Number.isInteger(s.port) || s.port < 1 || s.port > 65535)
      return null;
    if (typeof s.lid !== "string" || s.lid.length === 0 || s.lid.length > 128)
      return null;
    const createdAt = typeof s.createdAt === "number" && Number.isFinite(s.createdAt) ? s.createdAt : 0;
    return { port: s.port, lid: s.lid, createdAt };
  } catch {
    return null;
  }
}
function parseLanEnvelope(plain) {
  if (typeof plain !== "object" || plain === null)
    return null;
  const e = plain;
  if (e.v !== LAN_ENVELOPE_VERSION)
    return null;
  if (typeof e.op !== "string" || e.op.length === 0 || e.op.length > 32)
    return null;
  if (typeof e.ts !== "number" || !Number.isFinite(e.ts))
    return null;
  if (typeof e.nonce !== "string" || e.nonce.length === 0 || e.nonce.length > LAN_NONCE_MAX_CHARS)
    return null;
  if (typeof e.payload !== "object" || e.payload === null || Array.isArray(e.payload))
    return null;
  return { v: e.v, op: e.op, ts: e.ts, nonce: e.nonce, payload: e.payload };
}
function lanEnvelopeIsFresh(ts, now) {
  if (ts > now + LAN_FUTURE_SKEW_MS)
    return false;
  return now - ts <= LAN_TTL_MS;
}
function isLoopbackAddress(address) {
  if (typeof address !== "string" || address.length === 0)
    return false;
  const bare = address.startsWith("::ffff:") ? address.slice(7) : address;
  return bare === "::1" || bare === "127.0.0.1" || bare.startsWith("127.");
}
function lanRunningUnderTest() {
  return process.argv.some((arg) => arg === "test" || arg.endsWith(".test.ts"));
}

// src/core/lan-frames.ts
var execFileP3 = promisify3(execFile3);
var LAN_FRAME_RETIRE_GRACE_MS = scaled(60000, timeScale());
var LAN_FRAMES_WATCH_DEBOUNCE_MS = 100;
var LAN_FRAMES_WAITERS_MAX = 4;
var LAN_FRAME_SESSION_STALE_MS = 86400000;
var LAN_HOLD_MAX_AGE_MS = 600000;
var LAN_STATE_SESSIONS_MAX = 20;
var CC_SESSIONS_DIR = `${process.env.HOME}/.claude/sessions`;
var CC_CAPABILITY_LATCH_SWEEPS = 5;
function lanFrameSessionLive(record, now, isAlive) {
  if (typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt))
    return false;
  if (typeof record.pid !== "number" || !Number.isFinite(record.pid))
    return false;
  if (typeof record.ts !== "number" || !Number.isFinite(record.ts))
    return false;
  if (now - record.ts > LAN_FRAME_SESSION_STALE_MS)
    return false;
  return isAlive(record.pid);
}
function lanFrameContent(record, pairingId, hold = null, now = Date.now(), isAlive = pidAlive) {
  if (typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt))
    return null;
  if (typeof record.blob !== "string" || record.blob.length === 0)
    return null;
  if (pairingId === undefined || record.pairingId !== pairingId)
    return null;
  if (typeof record.ts !== "number" || !Number.isFinite(record.ts))
    return null;
  if (lanHoldLive(hold, record, now, isAlive)) {
    return {
      op: "update",
      prio: 1,
      ts: Math.max(record.ts, hold.at),
      blob: hold.blob,
      ...record.agent && record.agent !== "claude" ? { agent: record.agent } : {},
      ...record.attentionKind === "userInput" ? { attentionKind: "userInput" } : {}
    };
  }
  const prio = record.prio === 1 ? 1 : 0;
  return {
    op: record.op ?? "update",
    prio,
    ts: record.ts,
    blob: record.blob,
    ...record.agent && record.agent !== "claude" ? { agent: record.agent } : {},
    ...prio === 1 && record.attentionKind === "userInput" ? { attentionKind: "userInput" } : {}
  };
}
function lanHoldLive(hold, record, now, isAlive) {
  if (!hold || typeof hold.blob !== "string" || hold.blob.length === 0)
    return false;
  if (typeof hold.at !== "number" || !Number.isFinite(hold.at))
    return false;
  if (now - hold.at > LAN_HOLD_MAX_AGE_MS)
    return false;
  if (typeof hold.pid !== "number" || !Number.isFinite(hold.pid) || !isAlive(hold.pid))
    return false;
  const suppressible = (record.op ?? "update") === "update" && record.prio === 1;
  return record.ts <= hold.at || suppressible;
}
function sameKey(a, b) {
  if (a === b)
    return true;
  if (!a || !b || a.length !== b.length)
    return false;
  for (let i = 0;i < a.length; i += 1) {
    if (a[i] !== b[i])
      return false;
  }
  return true;
}
async function defaultProcStartedAt(pid) {
  try {
    const { stdout } = await execFileP3("ps", ["-o", "lstart=", "-p", String(pid)]);
    const parsed = Date.parse(String(stdout).trim());
    return Number.isFinite(parsed) ? parsed : undefined;
  } catch {
    return;
  }
}
function defaultWatchDir(dir, onChange) {
  try {
    const watcher = watch(dir, { persistent: false }, () => onChange());
    try {
      watcher.on?.("error", () => {});
    } catch {}
    try {
      watcher.unref?.();
    } catch {}
    return watcher;
  } catch {
    return null;
  }
}
function createLanFrameStore(deps = {}) {
  const sessionsDir = deps.sessionsDir ?? (lanRunningUnderTest() ? undefined : SESSIONS_DIR);
  const isAlive = deps.isAlive ?? pidAlive;
  const now = deps.now ?? Date.now;
  const retireGraceMs = deps.retireGraceMs ?? LAN_FRAME_RETIRE_GRACE_MS;
  const debounceMs = deps.debounceMs ?? LAN_FRAMES_WATCH_DEBOUNCE_MS;
  const maxWaiters = deps.maxWaiters ?? LAN_FRAMES_WAITERS_MAX;
  const watchDir = deps.watchDir ?? defaultWatchDir;
  const ccSessionsDir = deps.ccSessionsDir ?? (lanRunningUnderTest() ? undefined : CC_SESSIONS_DIR);
  const procStartedAt = deps.procStartedAt ?? defaultProcStartedAt;
  const entries = new Map;
  const stateEntries = new Map;
  const waiters = new Set;
  const stateWaiters = new Set;
  let counter = 0;
  let stateCounter = 0;
  let completeFromSeq = 0;
  let pairingId;
  let e2eKey;
  let stopped = false;
  let watcher = null;
  let ccWatcher = null;
  let debounce;
  const procStartCache = new Map;
  const ccSeenPids = new Set;
  let ccMissStreak = 0;
  let ccLatchedOff = false;
  let chain = Promise.resolve();
  const drop = (waiter) => {
    if (waiter.timer !== undefined) {
      clearTimeout(waiter.timer);
      waiter.timer = undefined;
    }
    waiters.delete(waiter);
    stateWaiters.delete(waiter);
    try {
      waiter.resolve();
    } catch {}
  };
  const wake = (set) => {
    for (const waiter of [...set])
      drop(waiter);
  };
  const park = async (set, waitMs) => {
    let settle;
    const promise = new Promise((resolve) => {
      settle = resolve;
    });
    const waiter = { resolve: settle };
    set.add(waiter);
    while (set.size > maxWaiters) {
      const oldest = set.values().next();
      if (oldest.done || oldest.value === waiter)
        break;
      drop(oldest.value);
    }
    const timer = setTimeout(() => drop(waiter), waitMs);
    timer.unref?.();
    waiter.timer = timer;
    await promise;
  };
  const stamp = (sessionId, content, retiredAt) => {
    const sig = `${retiredAt === undefined ? "live" : "term"}|${JSON.stringify(content)}`;
    const prev = entries.get(sessionId);
    if (prev && prev.sig === sig && prev.retiredAt === undefined === (retiredAt === undefined))
      return false;
    counter += 1;
    const ts = prev && content.ts <= prev.frame.ts ? prev.frame.ts + 1 : content.ts;
    entries.set(sessionId, {
      frame: { seq: counter, sessionId, ...content, ts },
      sig,
      ...retiredAt === undefined ? {} : { retiredAt }
    });
    return true;
  };
  const terminalContent = (frame, at) => ({
    op: "end",
    prio: 0,
    ts: at,
    blob: frame.blob,
    ...frame.agent ? { agent: frame.agent } : {}
  });
  const startOf = async (pid) => {
    if (typeof pid !== "number" || !Number.isFinite(pid))
      return;
    if (procStartCache.has(pid))
      return procStartCache.get(pid);
    let value;
    try {
      value = await procStartedAt(pid);
    } catch {
      value = undefined;
    }
    procStartCache.set(pid, value);
    return value;
  };
  const ccFileOf = async (pid) => {
    if (!ccSessionsDir || ccLatchedOff)
      return null;
    if (typeof pid !== "number" || !Number.isFinite(pid))
      return null;
    try {
      return parseCcSessionFile(await readFile7(`${ccSessionsDir}/${pid}.json`, "utf8"));
    } catch {
      return null;
    }
  };
  const commitState = async (sessionId, computed, at) => {
    const prev = stateEntries.get(sessionId);
    const blob = computed.blob;
    if (blob.kind === "last" && !prev)
      return false;
    const blobSig = blob.kind === "sealed" ? `s:${blob.value}` : blob.kind === "plain" ? `p:${JSON.stringify(blob.value)}${blob.carry ? `|c:${blob.carry}` : ""}` : `l:${prev.state.blob}`;
    const agent = blob.kind === "last" ? prev.state.agent : computed.agent === "claude" ? undefined : computed.agent;
    const startedAt = blob.kind === "last" ? prev.state.startedAt : computed.startedAt;
    const asking = blob.kind === "last" ? undefined : computed.attentionKind;
    const sig = `${computed.terminal ? "term" : "live"}|${computed.ts}|${computed.why}|${agent ?? ""}` + `|${startedAt ?? ""}|${asking ?? ""}|${blobSig}`;
    if (prev && prev.sig === sig)
      return false;
    let sealed;
    if (blob.kind === "sealed") {
      sealed = blob.value;
    } else if (blob.kind === "last") {
      sealed = prev.state.blob;
    } else {
      if (!e2eKey)
        return false;
      let value = blob.value;
      if (blob.carry) {
        try {
          const c = await decryptBlob(e2eKey, blob.carry);
          value = { ...value, ...c.surface !== undefined ? { surface: c.surface } : {}, ...pickCarriedKeys(c, value.status) };
        } catch {}
      }
      try {
        sealed = await encryptBlob(e2eKey, value);
      } catch {
        return false;
      }
    }
    stateCounter += 1;
    stateEntries.set(sessionId, {
      seq: stateCounter,
      state: {
        sessionId,
        ts: computed.ts,
        terminal: computed.terminal,
        blob: sealed,
        ...agent ? { agent } : {},
        ...startedAt !== undefined ? { startedAt } : {},
        ...asking ? { attentionKind: asking } : {},
        why: computed.why.slice(0, 16)
      },
      sig,
      ...computed.terminal ? { retiredAt: at } : {}
    });
    return true;
  };
  const reconcileOnce = async () => {
    if (!sessionsDir)
      return;
    const at = now();
    let files = [];
    try {
      files = await readdir8(sessionsDir);
    } catch {
      files = [];
    }
    const gateDone = await lanGate("pass");
    let changed = false;
    let stateChanged = false;
    const seen = new Set;
    const aliveCache = new Map;
    const alive = (pid) => {
      const memo = aliveCache.get(pid);
      if (memo !== undefined)
        return memo;
      const value = isAlive(pid);
      aliveCache.set(pid, value);
      return value;
    };
    const held = new Set;
    for (const file of files) {
      if (file.endsWith(DECISION_HOLD_SUFFIX))
        held.add(file.slice(0, -DECISION_HOLD_SUFFIX.length));
    }
    let ccConsulted = false;
    let ccAnswered = false;
    let freshPid = false;
    const livePids = new Set;
    for (const file of files) {
      if (!file.endsWith(".json"))
        continue;
      const sessionId = basename6(file, ".json");
      seen.add(sessionId);
      const v1Retired = entries.get(sessionId)?.retiredAt !== undefined;
      const v2Retired = stateEntries.get(sessionId)?.retiredAt !== undefined;
      let record = null;
      try {
        record = JSON.parse(await readFile7(`${sessionsDir}/${file}`, "utf8"));
      } catch {
        continue;
      }
      if (record.agent === "codex" && typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt)) {
        seen.delete(sessionId);
        continue;
      }
      let hold = null;
      if (held.has(sessionId)) {
        try {
          hold = JSON.parse(await readFile7(`${sessionsDir}/${decisionHoldFileName(sessionId)}`, "utf8"));
        } catch {
          hold = null;
        }
      }
      if (typeof record.pid === "number" && Number.isFinite(record.pid))
        livePids.add(record.pid);
      const v1LiveNow = lanFrameSessionLive(record, at, alive);
      if (!v1Retired || v1LiveNow) {
        const content = lanFrameContent(record, pairingId, hold, at, alive);
        if (content) {
          changed = v1LiveNow ? stamp(sessionId, content) || changed : stamp(sessionId, terminalContent({ seq: 0, sessionId, ...content }, at), at) || changed;
        }
      }
      {
        const askCc = agentKindOf(record.agent) === "claude" && record.provisional !== true;
        let cc = null;
        let ccProcStartedAt;
        if (askCc && ccSessionsDir) {
          if (typeof record.pid === "number" && Number.isFinite(record.pid) && !ccSeenPids.has(record.pid)) {
            freshPid = true;
            ccSeenPids.add(record.pid);
          }
          if (!ccLatchedOff) {
            ccConsulted = true;
            cc = await ccFileOf(record.pid);
            if (cc?.status === "busy" || cc?.status === "idle")
              ccAnswered = true;
            ccProcStartedAt = await startOf(record.pid);
          }
        }
        const statePid = record.agent === "codex" && typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid) ? record.tuiPid : record.pid;
        const computed = computeSessionState({
          sessionId,
          record,
          pairingId,
          hold,
          pidAlive: typeof statePid === "number" && Number.isFinite(statePid) ? alive(statePid) : false,
          holdPidAlive: hold && typeof hold.pid === "number" && Number.isFinite(hold.pid) ? alive(hold.pid) : false,
          cc,
          ccProcStartedAt,
          now: at
        });
        if (computed && (!v2Retired || !computed.terminal)) {
          stateChanged = await commitState(sessionId, computed, at) || stateChanged;
        }
      }
    }
    for (const [sessionId, entry] of [...entries]) {
      if (entry.retiredAt === undefined && !seen.has(sessionId)) {
        changed = stamp(sessionId, terminalContent(entry.frame, at), at) || changed;
        continue;
      }
      if (entry.retiredAt !== undefined && at - entry.retiredAt > retireGraceMs && !seen.has(sessionId)) {
        entries.delete(sessionId);
      }
    }
    for (const [sessionId, entry] of [...stateEntries]) {
      if (entry.retiredAt === undefined && !seen.has(sessionId)) {
        const gone = computeSessionState({ sessionId, record: null, pairingId, pidAlive: false, now: at });
        if (gone)
          stateChanged = await commitState(sessionId, gone, at) || stateChanged;
        continue;
      }
      if (entry.retiredAt !== undefined && at - entry.retiredAt > retireGraceMs && !seen.has(sessionId)) {
        stateEntries.delete(sessionId);
      }
    }
    if (freshPid) {
      ccMissStreak = 0;
      ccLatchedOff = false;
    } else if (ccConsulted) {
      ccMissStreak = ccAnswered ? 0 : ccMissStreak + 1;
      if (ccMissStreak >= CC_CAPABILITY_LATCH_SWEEPS)
        ccLatchedOff = true;
    }
    for (const pid of [...procStartCache.keys()]) {
      if (!livePids.has(pid))
        procStartCache.delete(pid);
    }
    for (const pid of [...ccSeenPids]) {
      if (!livePids.has(pid))
        ccSeenPids.delete(pid);
    }
    if (changed)
      wake(waiters);
    if (stateChanged)
      wake(stateWaiters);
    gateDone();
  };
  const store = {
    seq() {
      return counter;
    },
    since(sinceSeq) {
      const from = !Number.isFinite(sinceSeq) || sinceSeq < 0 || sinceSeq > counter ? 0 : sinceSeq;
      const frames = [];
      const at = now();
      for (const entry of entries.values()) {
        if (entry.retiredAt !== undefined && at - entry.retiredAt > retireGraceMs)
          continue;
        if (entry.frame.seq > from)
          frames.push(entry.frame);
      }
      frames.sort((a, b) => a.seq - b.seq);
      return { seq: counter, frames };
    },
    async wait(sinceSeq, waitMs) {
      const immediate = store.since(sinceSeq);
      if (stopped || waitMs <= 0 || immediate.frames.length > 0)
        return immediate;
      await park(waiters, waitMs);
      return store.since(sinceSeq);
    },
    states(sinceSeq) {
      const from = !Number.isFinite(sinceSeq) || sinceSeq < 0 || sinceSeq > stateCounter ? 0 : sinceSeq;
      const complete = from === 0 || from <= completeFromSeq;
      const picked = [];
      const instant = now();
      for (const entry of stateEntries.values()) {
        if (entry.retiredAt !== undefined && instant - entry.retiredAt > retireGraceMs)
          continue;
        if (complete || entry.seq > from)
          picked.push(entry);
      }
      picked.sort((a, b) => a.seq - b.seq);
      const capped = picked.length <= LAN_STATE_SESSIONS_MAX ? picked : [...picked].sort((a, b) => b.state.ts - a.state.ts).slice(0, LAN_STATE_SESSIONS_MAX).sort((a, b) => a.seq - b.seq);
      return { seq: stateCounter, at: now(), complete, sessions: capped.map((entry) => entry.state) };
    },
    async waitStates(sinceSeq, waitMs) {
      const immediate = store.states(sinceSeq);
      if (stopped || waitMs <= 0 || immediate.sessions.length > 0 || immediate.complete && stateCounter > 0) {
        return immediate;
      }
      await park(stateWaiters, waitMs);
      return store.states(sinceSeq);
    },
    setPairing(next, key) {
      const rotated = next !== pairingId || e2eKey !== undefined && key !== undefined && !sameKey(e2eKey, key);
      pairingId = next;
      e2eKey = key;
      if (!rotated)
        return;
      entries.clear();
      stateEntries.clear();
      completeFromSeq = stateCounter;
      store.reconcile();
    },
    async readFull(sessionId, what) {
      try {
        if (!sessionsDir)
          return null;
        if (!LAN_SESSION_ID_RE.test(sessionId))
          return null;
        let record;
        try {
          record = JSON.parse(await readFile7(`${sessionsDir}/${sessionId}.json`, "utf8"));
        } catch {
          return null;
        }
        if (pairingId === undefined || record.pairingId !== pairingId)
          return null;
        if (typeof record.ts !== "number" || !Number.isFinite(record.ts))
          return null;
        if (now() - record.ts > LAN_FRAME_SESSION_STALE_MS)
          return null;
        const content = what === "plan" ? record.planFull : what === "permission-detail" ? record.permissionDetailFull : record.permissionQuestionsFull;
        if (typeof content !== "string" || content.length === 0)
          return null;
        if (what === "plan")
          return { content, complete: recordFullTextIsComplete(content) };
        const requestId = record.permissionFullRequestId;
        if (typeof requestId !== "string" || requestId.length === 0)
          return null;
        return { content, complete: recordFullTextIsComplete(content), requestId };
      } catch {
        return null;
      }
    },
    reconcile() {
      if (stopped)
        return Promise.resolve();
      chain = chain.then(async () => {
        if (stopped)
          return;
        try {
          await reconcileOnce();
        } catch {}
        if (!stopped && !watcher)
          store.start();
      }).catch(() => {});
      return chain;
    },
    start() {
      if (stopped)
        return;
      const bump = () => {
        if (stopped)
          return;
        if (debounce !== undefined)
          clearTimeout(debounce);
        debounce = setTimeout(() => {
          debounce = undefined;
          store.reconcile();
        }, debounceMs);
        debounce.unref?.();
      };
      if (!watcher && sessionsDir)
        watcher = watchDir(sessionsDir, bump);
      if (!ccWatcher && ccSessionsDir)
        ccWatcher = watchDir(ccSessionsDir, bump);
    },
    stop() {
      stopped = true;
      if (debounce !== undefined) {
        clearTimeout(debounce);
        debounce = undefined;
      }
      const dying = watcher;
      watcher = null;
      try {
        dying?.close();
      } catch {}
      const dyingCc = ccWatcher;
      ccWatcher = null;
      try {
        dyingCc?.close();
      } catch {}
      wake(waiters);
      wake(stateWaiters);
    },
    size() {
      const at = now();
      let visible = 0;
      for (const entry of entries.values()) {
        if (entry.retiredAt === undefined || at - entry.retiredAt <= retireGraceMs)
          visible += 1;
      }
      return visible;
    }
  };
  return store;
}

// src/core/bounded-set.ts
function rememberBounded(set, value, max) {
  set.add(value);
  while (set.size > max) {
    const oldest = set.values().next();
    if (oldest.done)
      break;
    set.delete(oldest.value);
  }
}

// src/core/lan-listener.ts
var LAN_BODY_MAX_BYTES = 65536;
var LAN_SEEN_NONCES_MAX = 512;
var LAN_KEEPALIVE_MS = 5000;
var LAN_REQUEST_TIMEOUT_MS = 1e4;
var LAN_ANSWER_TTL_MS = scaled(120000, timeScale());
var LAN_ANSWER_STORE_MAX = 64;
function createLanAnswerStore(options = {}) {
  const ttl = options.ttlMs ?? LAN_ANSWER_TTL_MS;
  const max = options.max ?? LAN_ANSWER_STORE_MAX;
  const entries = new Map;
  const waiters = new Map;
  const live = (entry, now) => entry && now - entry.at <= ttl && entry.at - now <= ttl ? entry : undefined;
  return {
    put(requestId, answerBlob, at) {
      const existing = entries.get(requestId);
      if (live(existing, at))
        return "duplicate";
      entries.delete(requestId);
      entries.set(requestId, { answerBlob, at });
      while (entries.size > max) {
        const oldest = entries.keys().next();
        if (oldest.done)
          break;
        entries.delete(oldest.value);
      }
      for (const notify of waiters.get(requestId) ?? []) {
        try {
          notify();
        } catch {}
      }
      return "stored";
    },
    peek(requestId, now) {
      const entry = entries.get(requestId);
      const fresh = live(entry, now);
      if (entry && !fresh)
        entries.delete(requestId);
      return fresh;
    },
    waiter(requestId, now) {
      if (this.peek(requestId, now))
        return { promise: Promise.resolve(), cancel: () => {} };
      let settle;
      const promise = new Promise((resolve) => {
        settle = resolve;
      });
      const set = waiters.get(requestId) ?? new Set;
      set.add(settle);
      waiters.set(requestId, set);
      return {
        promise,
        cancel() {
          const current = waiters.get(requestId);
          if (current) {
            current.delete(settle);
            if (current.size === 0)
              waiters.delete(requestId);
          }
          settle();
        }
      };
    },
    size() {
      return entries.size;
    }
  };
}
var lanAnswerStore = createLanAnswerStore();
var textDecoder2 = new TextDecoder;
function traceLan(deps, event) {
  if (deps.trace) {
    try {
      deps.trace(event);
    } catch {}
    return;
  }
  if (lanRunningUnderTest())
    return;
  traceSession({ event: "lan", ...event });
}
function defaultListenerId() {
  const c = globalThis.crypto;
  try {
    if (typeof c?.randomUUID === "function")
      return c.randomUUID();
  } catch {}
  return b64url(crypto.getRandomValues(new Uint8Array(16)));
}
function requestIdOf(payload) {
  const requestId = payload.requestId;
  return typeof requestId === "string" && LAN_REQUEST_ID_RE.test(requestId) ? requestId : null;
}
function readBody(req, max) {
  return new Promise((resolve) => {
    const declared = Number(req.headers["content-length"]);
    if (Number.isFinite(declared) && declared > max) {
      try {
        req.pause();
      } catch {}
      resolve(null);
      return;
    }
    const chunks = [];
    let total = 0;
    let settled = false;
    const done = (value) => {
      if (settled)
        return;
      settled = true;
      resolve(value);
    };
    req.on("data", (chunk) => {
      const bytes = chunk;
      total += bytes.length;
      if (total > max) {
        try {
          req.pause();
        } catch {}
        done(null);
        return;
      }
      chunks.push(bytes);
    });
    req.on("end", () => {
      const merged = new Uint8Array(total);
      let offset = 0;
      for (const c of chunks) {
        merged.set(c, offset);
        offset += c.length;
      }
      done(textDecoder2.decode(merged));
    });
    req.on("error", () => done(null));
    req.on("aborted", () => done(null));
  });
}
function createLanListener(deps = {}) {
  const host = deps.host ?? "0.0.0.0";
  const statePath = deps.statePath ?? LAN_STATE_PATH;
  const now = deps.now ?? Date.now;
  const newListenerId = deps.newListenerId ?? defaultListenerId;
  let server;
  let address = null;
  let stopped = false;
  const sockets = new Set;
  const seenNonces = new Set;
  const answers = deps.answers ?? lanAnswerStore;
  const frames = deps.frames ?? createLanFrameStore();
  const peerAddress = deps.remoteAddress ?? ((req) => req?.socket?.remoteAddress);
  let config = null;
  let keyPromise = Promise.resolve(null);
  let keyMemo;
  const send = (res, status, body) => {
    try {
      res.writeHead(status, { "content-type": "application/json", "cache-control": "no-store" });
      res.end(JSON.stringify(body));
    } catch {}
  };
  const reject = (res, why) => {
    traceLan(deps, { result: "reject", why });
    send(res, 400, {});
  };
  const handle = async (req, res) => {
    try {
      if ((req.method ?? "").toUpperCase() !== "POST")
        return reject(res, "method");
      if ((req.url ?? "").split("?")[0] !== LAN_PATH)
        return reject(res, "path");
      const raw = await readBody(req, LAN_BODY_MAX_BYTES);
      if (raw === null)
        return reject(res, "body-size");
      let outer;
      try {
        outer = JSON.parse(raw);
      } catch {
        return reject(res, "json");
      }
      if (typeof outer !== "object" || outer === null)
        return reject(res, "shape");
      const p = outer.p;
      if (typeof p !== "string" || p.length === 0)
        return reject(res, "shape");
      const key = await keyPromise;
      const pairing = config;
      if (!key || !pairing)
        return reject(res, "unpaired");
      let plain;
      try {
        plain = await decryptBlob(key, p);
      } catch {
        return reject(res, "decrypt");
      }
      const envelope = parseLanEnvelope(plain);
      if (!envelope)
        return reject(res, "envelope");
      if (!lanEnvelopeIsFresh(envelope.ts, now()))
        return reject(res, "stale");
      if (seenNonces.has(envelope.nonce))
        return reject(res, "replay");
      rememberBounded(seenNonces, envelope.nonce, LAN_SEEN_NONCES_MAX);
      let payload;
      if (envelope.op === "ping") {
        payload = { ok: true };
      } else if (envelope.op === "command") {
        const blob = envelope.payload.blob;
        if (typeof blob !== "string" || blob.length === 0 || blob.length > LAN_COMMAND_BLOB_MAX_CHARS) {
          return reject(res, "command-payload");
        }
        try {
          deps.onCommand?.({ nonce: envelope.nonce, blob, config: pairing });
        } catch {}
        payload = { ok: true };
      } else if (envelope.op === "answer") {
        const requestId = requestIdOf(envelope.payload);
        const answerBlob = envelope.payload.answerBlob;
        if (requestId === null)
          return reject(res, "answer-request-id");
        if (typeof answerBlob !== "string" || answerBlob.length === 0 || answerBlob.length > LAN_ANSWER_BLOB_MAX_CHARS) {
          return reject(res, "answer-blob");
        }
        const stored = answers.put(requestId, answerBlob, now());
        if (stored === "stored") {
          try {
            deps.onAnswer?.({ requestId, answerBlob, config: pairing });
          } catch {}
        }
        payload = { ok: true };
      } else if (envelope.op === "frames") {
        const request = parseLanFramesRequest(envelope.payload);
        if (!request)
          return reject(res, "frames-payload");
        const lid = address?.lid ?? "";
        const slice = await frames.wait(request.sinceSeq, request.waitMs);
        payload = { ok: true, seq: slice.seq, lid, frames: slice.frames };
      } else if (envelope.op === "state") {
        const request = parseLanFramesRequest(envelope.payload);
        if (!request)
          return reject(res, "state-payload");
        const lid = address?.lid ?? "";
        const slice = await frames.waitStates(request.sinceSeq, request.waitMs);
        payload = {
          ok: true,
          seq: slice.seq,
          lid,
          at: slice.at,
          complete: slice.complete,
          sessions: slice.sessions
        };
      } else if (envelope.op === "read") {
        const request = parseLanReadRequest(envelope.payload);
        if (!request)
          return reject(res, "read-payload");
        const hit = await frames.readFull(request.sessionId, request.what);
        payload = hit ? { ok: true, content: hit.content, complete: hit.complete, ...hit.requestId ? { requestId: hit.requestId } : {} } : { ok: false, err: "not-found" };
      } else if (envelope.op === "answer-poll" && isLoopbackAddress(peerAddress(req))) {
        const requestId = requestIdOf(envelope.payload);
        if (requestId === null)
          return reject(res, "answer-poll-request-id");
        const hit = answers.peek(requestId, now());
        payload = hit ? { status: "answered", answerBlob: hit.answerBlob } : { status: "pending" };
      } else {
        payload = { ok: false, err: "bad-op" };
      }
      const sealed = await encryptBlob(key, {
        v: LAN_ENVELOPE_VERSION,
        reqNonce: envelope.nonce,
        ts: now(),
        payload
      });
      traceLan(deps, { result: "ok", op: envelope.op });
      send(res, 200, { p: sealed });
    } catch {
      try {
        send(res, 400, {});
      } catch {}
    }
  };
  const tryListen = (port) => new Promise((resolve) => {
    let settled = false;
    let candidate;
    try {
      candidate = createServer((req, res) => {
        handle(req, res);
      });
    } catch {
      resolve(null);
      return;
    }
    const finish = (value) => {
      if (settled)
        return;
      settled = true;
      resolve(value);
    };
    try {
      candidate.keepAliveTimeout = LAN_KEEPALIVE_MS;
      candidate.requestTimeout = LAN_REQUEST_TIMEOUT_MS;
      candidate.timeout = 0;
      candidate.on("error", () => {
        try {
          candidate.close();
        } catch {}
        finish(null);
      });
      candidate.on("connection", (socket) => {
        const s = socket;
        sockets.add(s);
        try {
          s.on("close", () => {
            sockets.delete(s);
          });
        } catch {}
      });
      candidate.once("listening", () => finish(candidate));
      candidate.listen(port, host);
    } catch {
      finish(null);
    }
  });
  const bind = async () => {
    let persisted = null;
    try {
      persisted = parseLanState(await readFile8(statePath, "utf8"));
    } catch {
      persisted = null;
    }
    if (persisted) {
      const bound = await tryListen(persisted.port);
      if (stopped) {
        try {
          bound?.close();
        } catch {}
        return null;
      }
      if (bound) {
        server = bound;
        try {
          bound.unref?.();
        } catch {}
        address = { port: persisted.port, lid: newListenerId() };
        const rotated = { port: address.port, lid: address.lid, createdAt: now() };
        try {
          await atomicWrite(statePath, JSON.stringify(rotated), 384);
        } catch {
          traceLan(deps, { result: "state-write-failed" });
        }
        traceLan(deps, { result: "bound", port: address.port, lid: address.lid, reused: true });
        return address;
      }
    }
    const fresh = await tryListen(0);
    if (stopped) {
      try {
        fresh?.close();
      } catch {}
      return null;
    }
    if (!fresh) {
      traceLan(deps, { result: "bind-failed" });
      return null;
    }
    server = fresh;
    try {
      fresh.unref?.();
    } catch {}
    const info = fresh.address();
    const port = typeof info?.port === "number" ? info.port : 0;
    if (port === 0) {
      traceLan(deps, { result: "bind-failed", why: "no-port" });
      return null;
    }
    address = { port, lid: newListenerId() };
    const state = { port, lid: address.lid, createdAt: now() };
    try {
      await atomicWrite(statePath, JSON.stringify(state), 384);
    } catch {
      traceLan(deps, { result: "state-write-failed" });
    }
    traceLan(deps, { result: "bound", port, lid: address.lid, reused: false });
    return address;
  };
  const ready = bind().catch(() => null);
  frames.start();
  return {
    ready,
    sync(next) {
      try {
        config = next;
        frames.setPairing(next?.pairingId, next?.e2eKey);
        frames.reconcile();
        const memo = next ? `${next.pairingId}|${b64url(next.e2eKey)}` : "";
        if (memo === keyMemo)
          return;
        keyMemo = memo;
        keyPromise = next ? deriveLanKey(next.e2eKey, next.pairingId).catch(() => null) : Promise.resolve(null);
        seenNonces.clear();
      } catch {}
    },
    address() {
      return address;
    },
    stop() {
      stopped = true;
      address = null;
      try {
        frames.stop();
      } catch {}
      const dying = server;
      server = undefined;
      for (const s of sockets) {
        try {
          s.destroy();
        } catch {}
      }
      sockets.clear();
      if (!dying)
        return;
      try {
        dying.removeAllListeners("error");
      } catch {}
      try {
        dying.on("error", () => {});
      } catch {}
      try {
        dying.close();
      } catch {}
    }
  };
}
var LAN_HINT_REFRESH_MS = scaled(300000, timeScale());
var LAN_HINT_MAX_CHARS = 2048;
var LAN_HOSTS_CACHE_MS = 5000;
function lanHostAddresses(interfaces = networkInterfaces()) {
  const v4 = [];
  const v6 = [];
  try {
    for (const entries of Object.values(interfaces)) {
      if (!entries)
        continue;
      for (const entry of entries) {
        const address = entry?.address;
        if (typeof address !== "string" || address.length === 0)
          continue;
        if (entry.internal)
          continue;
        const isV6 = entry.family === "IPv6" || entry.family === 6;
        if (isV6) {
          const lower = address.toLowerCase();
          if (lower.startsWith("fe80:") || lower.startsWith("::"))
            continue;
          if (!v6.includes(address))
            v6.push(address);
          continue;
        }
        if (address.startsWith("169.254."))
          continue;
        if (!v4.includes(address))
          v4.push(address);
      }
    }
  } catch {
    return [];
  }
  return [...v4, ...v6];
}
async function sealHint(key, hosts, port, lid, ts) {
  let list = hosts;
  for (;; ) {
    const sealed = await encryptBlob(key, { v: LAN_ENVELOPE_VERSION, hosts: list, port, lid, ts });
    if (sealed.length <= LAN_HINT_MAX_CHARS)
      return sealed;
    if (list.length <= 1)
      return;
    list = list.slice(0, list.length - 1);
  }
}
function createLanHintPublisher(deps) {
  const hostsOf = deps.hosts ?? (() => lanHostAddresses());
  const now = deps.now ?? Date.now;
  let lastState;
  let lastSentAt = 0;
  let lastSealed;
  let cachedHosts = [];
  let cachedAt = 0;
  let pending = null;
  let unsealable;
  const hosts = (t) => {
    if (t - cachedAt < LAN_HOSTS_CACHE_MS && cachedAt !== 0)
      return cachedHosts;
    cachedAt = t;
    try {
      cachedHosts = hostsOf();
    } catch {
      cachedHosts = [];
    }
    return cachedHosts;
  };
  return {
    async take(config) {
      let state;
      try {
        if (!config)
          return;
        const addr = deps.address();
        if (!addr)
          return;
        const t = now();
        const list = hosts(t);
        if (list.length === 0)
          return;
        state = `${config.pairingId}|${addr.port}|${addr.lid}|${list.join(",")}`;
        if (state === lastState) {
          if (t - lastSentAt < LAN_HINT_REFRESH_MS)
            return;
          if (lastSealed) {
            pending = { at: t, state, sealed: lastSealed, trace: { result: "hint", why: "refresh", port: addr.port, lid: addr.lid, hosts: list.length } };
            return lastSealed;
          }
        }
        const sealed = await sealHint(config.e2eKey, list, addr.port, addr.lid, t);
        if (!sealed) {
          unsealable = state;
          return;
        }
        pending = { at: t, state, sealed, trace: { result: "hint", why: "changed", port: addr.port, lid: addr.lid, hosts: list.length } };
        return sealed;
      } catch {
        pending = null;
        unsealable = state;
        return;
      }
    },
    due(config) {
      try {
        if (!config)
          return false;
        const addr = deps.address();
        if (!addr || hosts(now()).length === 0)
          return false;
        const key = `${config.pairingId}|${addr.port}|${addr.lid}|`;
        return !lastState?.startsWith(key) && !unsealable?.startsWith(key);
      } catch {
        return false;
      }
    },
    settle(delivered) {
      const p = pending;
      pending = null;
      if (!p || !delivered)
        return;
      lastState = p.state;
      lastSealed = p.sealed;
      lastSentAt = p.at;
      traceLan(deps, p.trace);
    }
  };
}

// src/core/decision-poll.ts
var POLL_INTERVAL_MS = scaled(3000, holdScale());
var POLL_JITTER_MAX_MS = scaled(500, holdScale());
var POLL_TIMEOUT_MS = 2000;
var POLL_TIMEOUT_CEILING_MS = 8000;
var POLL_BUDGET_LATENCY_FACTOR = 3;
var POLL_LATENCY_SAMPLES = 5;
var POLL_FIRST_CONTACT_TIMEOUT_MS = 4000;
function createPollBudget() {
  const window = [];
  return {
    next(seq) {
      const floorMs = seq <= 1 ? POLL_FIRST_CONTACT_TIMEOUT_MS : POLL_TIMEOUT_MS;
      if (window.length === 0)
        return floorMs;
      const sorted = [...window].sort((a, b) => a - b);
      const typical = sorted[Math.floor(sorted.length / 2)];
      return Math.min(POLL_TIMEOUT_CEILING_MS, Math.max(floorMs, Math.ceil(typical * POLL_BUDGET_LATENCY_FACTOR)));
    },
    observe(roundTripMs) {
      if (!Number.isFinite(roundTripMs) || roundTripMs < 0)
        return;
      window.push(roundTripMs);
      if (window.length > POLL_LATENCY_SAMPLES)
        window.shift();
    }
  };
}
var POST_MAX_ATTEMPTS = 2;
var POST_RETRY_PAUSE_MS = scaled(1000, holdScale());
var MAX_CONSECUTIVE_MISSES = 100;
var DEFINITIVE_POLL_STATUSES = new Set([401, 403, 404, 410]);
var MAX_DEFINITIVE_POLL_FAILURES = 2;

// src/core/permission.ts
import { readFile as readFile9, realpath, unlink as unlink6 } from "node:fs/promises";
import { appendFileSync as appendFileSync2, closeSync as closeSync2, constants as fsConstants2, fstatSync as fstatSync2, openSync as openSync2, readFileSync as readFileSync2, statSync as statSync3, truncateSync as truncateSync2 } from "node:fs";
import { homedir } from "node:os";
import { basename as basename7, isAbsolute as isAbsolute4, relative, resolve as resolve3 } from "node:path";
var POST_FIRST_CONTACT_TIMEOUT_MS = 6000;
var HOLD_BLOCKS_DIALOG = {
  claude: true,
  codex: true,
  opencode: false,
  cursor: false,
  antigravity: true,
  devin: true
};
var LOCAL_ANSWER_TOOLS = new Set(["AskUserQuestion", "ExitPlanMode"]);
var LOCAL_ANSWER_TAIL_BYTES = 64000;
function localAnswerProbe(agent, toolName, transcriptPath, readTail) {
  if (agent !== "claude" || !LOCAL_ANSWER_TOOLS.has(toolName) || transcriptPath.length === 0) {
    return async () => false;
  }
  let sawPending = false;
  return async () => {
    let pending;
    try {
      pending = claudeTailPendingApproval(await readTail(transcriptPath, LOCAL_ANSWER_TAIL_BYTES));
    } catch {
      return false;
    }
    if (pending) {
      sawPending = true;
      return false;
    }
    return sawPending;
  };
}
var HOLD_RETRY_DELAY_MS = scaled(4000, holdScale());
var HOLD_GATE = process.env.NOMO_TEST_HOLD_GATE;
var FRESH_SESSION_MS = 60000;
var MAX_UNKNOWN_ANSWER_READS = 3;
var CODEX_POLICY_TAIL_BYTES = 8 * 1024 * 1024;
var CODEX_ROLLOUT_HEAD_BYTES = 1024 * 1024;
function codexTurnPolicyFromRollout(text, turnId) {
  if (turnId.length === 0)
    return null;
  const lines = text.split(`
`);
  for (let i = lines.length - 1;i >= 0; i -= 1) {
    const line = lines[i];
    if (!line.includes("turn_context") || !line.includes(turnId))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const record = row;
    if (record.type !== "turn_context")
      continue;
    const payload = record.payload;
    if (typeof payload !== "object" || payload === null)
      continue;
    const context = payload;
    if (context.turn_id !== turnId)
      continue;
    const sandbox = typeof context.sandbox_policy === "object" && context.sandbox_policy !== null ? context.sandbox_policy : undefined;
    const profile = typeof context.permission_profile === "object" && context.permission_profile !== null ? context.permission_profile : undefined;
    return {
      approvalPolicy: context.approval_policy,
      approvalsReviewer: typeof context.approvals_reviewer === "string" ? context.approvals_reviewer : undefined,
      sandboxType: typeof sandbox?.type === "string" ? sandbox.type : undefined,
      permissionProfileType: typeof profile?.type === "string" ? profile.type : undefined
    };
  }
  return null;
}
function codexRolloutSessionId(text) {
  for (const line of text.split(`
`)) {
    if (!line.includes("session_meta"))
      continue;
    let row;
    try {
      row = JSON.parse(line);
    } catch {
      continue;
    }
    if (typeof row !== "object" || row === null)
      continue;
    const record = row;
    if (record.type !== "session_meta")
      continue;
    const id = record.payload?.id;
    return typeof id === "string" && id.length > 0 ? id : undefined;
  }
  return;
}
async function loadCodexTurnPolicy(transcriptPath, turnId, sessionId, home = codexHome()) {
  if (!transcriptPath || !turnId || !sessionId || !basename7(transcriptPath).match(/^rollout-.*\.jsonl$/))
    return null;
  try {
    const sessionsRoot = await realpath(resolve3(home, "sessions"));
    const rollout = await realpath(transcriptPath);
    const rel = relative(sessionsRoot, rollout);
    if (rel === "" || rel.startsWith("..") || isAbsolute4(rel))
      return null;
    const head = await readPrefix(rollout, CODEX_ROLLOUT_HEAD_BYTES);
    if (codexRolloutSessionId(head) !== sessionId)
      return null;
    return codexTurnPolicyFromRollout(await readSuffix(rollout, CODEX_POLICY_TAIL_BYTES), turnId);
  } catch {
    return null;
  }
}
function codexPassThroughReason(policy) {
  if (!policy)
    return "codex-context-unknown";
  if (policy.approvalPolicy === "never")
    return "codex-full-access";
  const guardianReviewer = policy.approvalsReviewer === "auto_review" || policy.approvalsReviewer === "guardian_subagent";
  const reviewablePolicy = policy.approvalPolicy === "on-request" || policy.approvalPolicy === "granular" || typeof policy.approvalPolicy === "object" && policy.approvalPolicy !== null;
  if (guardianReviewer && reviewablePolicy)
    return "codex-auto-review";
  if (policy.approvalPolicy === "untrusted" || policy.approvalsReviewer === "user")
    return;
  return "codex-context-unknown";
}
var CODEX_REQUIREMENTS_PATH = process.env.NOMO_CODEX_REQUIREMENTS_PATH || "/etc/codex/requirements.toml";
async function codexPromptUserRuleMatches(command, path = CODEX_REQUIREMENTS_PATH) {
  let text;
  try {
    text = await readFile9(path, "utf8");
  } catch {
    return false;
  }
  try {
    const words = command.split(/[\s'"`;&|()]+/).filter((w) => w.length > 0);
    for (const table of text.split(/^\s*\[/m)) {
      if (!/^\[\s*rules\.prefix_rules\s*\]\]/.test(table))
        continue;
      if (!/^\s*decision\s*=\s*["']prompt-user["']/m.test(table))
        continue;
      const at = table.search(/^\s*pattern\s*=\s*\[/m);
      if (at < 0)
        continue;
      const open = table.indexOf("[", table.indexOf("=", at));
      let depth = 0, end = -1;
      for (let i = open;i < table.length && end < 0; i++) {
        if (table[i] === "[")
          depth++;
        else if (table[i] === "]" && --depth === 0)
          end = i;
      }
      if (end < 0)
        continue;
      const tokens = (table.slice(open + 1, end).match(/\{[^}]*\}/g) ?? []).map((element) => {
        const quoted = (s) => [...s.matchAll(/["']([^"']*)["']/g)].map((m) => m[1]);
        const anyOf = /any_of\s*=\s*\[([^\]]*)\]/.exec(element);
        return anyOf ? quoted(anyOf[1]) : quoted(/token\s*=\s*(["'][^"']*["'])/.exec(element)?.[1] ?? "");
      });
      if (tokens.length === 0 || tokens.some((alts) => alts.length === 0))
        continue;
      const hit = (word, alts) => alts.includes(word) || alts.includes(basename7(word));
      for (let i = 0;i + tokens.length <= words.length; i++) {
        if (tokens.every((alts, j) => hit(words[i + j], alts)))
          return true;
      }
    }
  } catch {}
  return false;
}
function decisionLine(agent, hookSpecificOutput) {
  return JSON.stringify(agent === "codex" ? { continue: true, hookSpecificOutput } : { hookSpecificOutput });
}
var ALLOW_HSO = { hookEventName: "PermissionRequest", decision: { behavior: "allow" } };
var DENY_HSO = { hookEventName: "PermissionRequest", decision: { behavior: "deny", message: "Denied from phone" } };
var DENY_MESSAGE_MAX = 500;
var ANSWER_MAX = 500;
function allowLine(agent, toolName, toolInput) {
  if (toolName === "ExitPlanMode") {
    return decisionLine(agent, { hookEventName: "PermissionRequest", decision: { behavior: "allow", updatedInput: toolInput } });
  }
  return decisionLine(agent, ALLOW_HSO);
}
function denyLine(agent, message) {
  const m = typeof message === "string" ? message.trim().slice(0, DENY_MESSAGE_MAX) : "";
  if (m.length === 0)
    return decisionLine(agent, DENY_HSO);
  return decisionLine(agent, { hookEventName: "PermissionRequest", decision: { behavior: "deny", message: m } });
}
function allowAlwaysLine(agent, toolName, toolInput, suggestions) {
  if (agent === "codex")
    return allowLine(agent, toolName, toolInput);
  if (!Array.isArray(suggestions) || suggestions.length === 0) {
    return allowWithPermissionsLine(agent, toolName, toolInput, [{ type: "addRules", rules: [{ toolName }], behavior: "allow", destination: "session" }]);
  }
  const scoped = sessionScopedSuggestions(suggestions);
  return scoped.length > 0 ? allowWithPermissionsLine(agent, toolName, toolInput, scoped) : allowLine(agent, toolName, toolInput);
}
function sessionScopedSuggestions(suggestions) {
  if (!Array.isArray(suggestions))
    return [];
  const nonEmpty = (v) => Array.isArray(v) && v.length > 0;
  return suggestions.filter((s) => {
    if (!s || typeof s !== "object")
      return false;
    if (s.type === "addRules")
      return s.behavior === "allow" && nonEmpty(s.rules);
    if (s.type === "addDirectories")
      return nonEmpty(s.directories);
    if (s.type === "setMode")
      return typeof s.mode === "string" && s.mode !== "bypassPermissions" && s.mode !== "dontAsk";
    return false;
  }).map((s) => ({ ...s, destination: "session" }));
}
var GRANT_LITERAL_MAX = 80;
var GRANT_MAX = 240;
function grantEntry(kind, literal) {
  if (literal === undefined)
    return kind;
  const clean = literal.replace(/[\u0000-\u001f\u007f]/g, " ");
  if (clean.length === 0)
    return "similar";
  return `${kind}:${clean.length <= GRANT_LITERAL_MAX ? clean : `${clean.slice(0, GRANT_LITERAL_MAX - 1)}…`}`;
}
function joinGrant(entries) {
  const uniq = [...new Set(entries.filter((e) => e.length > 0))];
  if (uniq.includes("similar"))
    return "similar";
  const out = uniq.join(`
`);
  return out.length <= GRANT_MAX ? out : "similar";
}
function tildePath(path, home = homedir()) {
  return home && (path === home || path.startsWith(`${home}/`)) ? `~${path.slice(home.length)}` : path;
}
function foldersGrant(dirs, home) {
  if (dirs.length === 0)
    return "";
  return dirs.length === 1 ? grantEntry("dir", tildePath(dirs[0], home)) : grantEntry("dirs", String(dirs.length));
}
var SHELL_TOOLS = new Set(["Bash", "shell", "local_shell"]);
var EDIT_TOOLS = new Set(["Edit", "Write", "MultiEdit", "NotebookEdit"]);
function ruleGrant(rule) {
  const tool = typeof rule.toolName === "string" ? rule.toolName : "";
  const content = typeof rule.ruleContent === "string" ? rule.ruleContent : "";
  if (!content)
    return tool === "ExitPlanMode" ? "plans" : grantEntry("tool", tool);
  if (SHELL_TOOLS.has(tool)) {
    if (content.endsWith(":*"))
      return grantEntry("cmd", content.slice(0, -2));
    return content.includes("*") ? grantEntry("cmd", content) : "exact";
  }
  if (tool === "WebFetch" && content.startsWith("domain:"))
    return grantEntry("domain", content.slice("domain:".length));
  if (EDIT_TOOLS.has(tool))
    return grantEntry("edit", content);
  return "similar";
}
var MODE_GRANT = { acceptEdits: "edits", plan: "planmode", auto: "automode" };
function claudeGrantText(toolName, suggestions, home) {
  if (!Array.isArray(suggestions) || suggestions.length === 0) {
    return toolName === "ExitPlanMode" ? "plans" : grantEntry("tool", toolName);
  }
  return joinGrant(sessionScopedSuggestions(suggestions).flatMap((s) => {
    if (s.type === "addRules")
      return s.rules.filter((r) => !!r && typeof r === "object").map(ruleGrant);
    if (s.type === "addDirectories")
      return [foldersGrant(s.directories.filter((d) => typeof d === "string"), home)];
    return [MODE_GRANT[s.mode] ?? "similar"];
  }));
}
function allowWithPermissionsLine(agent, toolName, toolInput, updatedPermissions) {
  const decision = toolName === "ExitPlanMode" ? { behavior: "allow", updatedInput: toolInput, updatedPermissions } : { behavior: "allow", updatedPermissions };
  return decisionLine(agent, { hookEventName: "PermissionRequest", decision });
}
var ALLOW_MODES = new Set(["acceptEdits", "auto"]);
function allowModeLine(agent, toolName, toolInput, mode) {
  if (!adapterFor(agent).allowMode)
    return allowLine(agent, toolName, toolInput);
  return allowWithPermissionsLine(agent, toolName, toolInput, [{ type: "setMode", mode, destination: "session" }]);
}
function answerLine(agent, toolName, toolInput, answers, other, notes) {
  if (!isAnswerTool(toolName, agent) || !Array.isArray(answers))
    return;
  const questions = usableQuestions(toolInput);
  if (questions.length === 0)
    return;
  if (new Set(questions.map((q) => q.text)).size !== questions.length)
    return;
  const otherTexts = extrasArray(other, questions.length);
  const noteTexts = extrasArray(notes, questions.length);
  if (otherTexts === undefined || noteTexts === undefined)
    return;
  if (!answerExtrasAccepted(adapterFor(agent).answerExtras, otherTexts, noteTexts))
    return;
  const map = {};
  const annotations = {};
  for (let i = 0;i < questions.length; i += 1) {
    const a = answers[i];
    if (typeof a !== "string")
      return;
    const raw = a.trim();
    const typed = otherTexts[i];
    if (noteTexts[i].length > 0)
      annotations[questions[i].text] = { notes: noteTexts[i] };
    if (raw.length === 0) {
      if (typed.length === 0)
        return;
      map[questions[i].text] = typed;
      continue;
    }
    if (raw.length > ANSWER_MAX)
      return;
    const resolved = resolveAnswer(raw, questions[i].labels);
    if (resolved === undefined)
      return;
    map[questions[i].text] = typed.length > 0 ? `${resolved}, ${typed}` : resolved;
    const preview = questions[i].raw?.multiSelect === true || typed.length > 0 ? "" : questions[i].previews[questions[i].labels.indexOf(resolved)] ?? "";
    if (preview.length > 0)
      annotations[questions[i].text] = { ...annotations[questions[i].text], preview };
  }
  if (Object.keys(map).length !== questions.length)
    return;
  return decisionLine(agent, {
    hookEventName: "PermissionRequest",
    decision: {
      behavior: "allow",
      updatedInput: Object.keys(annotations).length > 0 ? { ...toolInput, answers: map, annotations: { ...toolInput.annotations, ...annotations } } : { ...toolInput, answers: map }
    }
  });
}
function answerExtrasAccepted(cap, other, notes) {
  if (cap === true)
    return true;
  if (notes.some((t) => t.length > 0))
    return false;
  return cap === "other" || other.every((t) => t.length === 0);
}
function extrasArray(value, length) {
  if (value === undefined || value === null)
    return Array.from({ length }, () => "");
  if (!Array.isArray(value) || value.length !== length)
    return;
  const out = [];
  for (const entry of value) {
    if (entry === null || entry === undefined) {
      out.push("");
      continue;
    }
    if (typeof entry !== "string")
      return;
    const t = entry.trim();
    if (t.length > ANSWER_MAX)
      return;
    out.push(t);
  }
  return out;
}
function resolveAnswer(answer, labels) {
  const matchOne = (piece) => {
    const hits = Array.from(new Set(labels.filter((l) => l === piece || capPermissionWireText(l, PERMISSION_QUESTION_LABEL_MAX) === piece)));
    return hits.length === 1 ? hits[0] : undefined;
  };
  const whole = matchOne(answer);
  if (whole !== undefined)
    return whole;
  const pieces = answer.split(",").map((p) => p.trim()).filter((p) => p.length > 0);
  if (pieces.length === 0)
    return;
  const mapped = [];
  for (const piece of pieces) {
    const hit = matchOne(piece);
    if (hit === undefined)
      return;
    mapped.push(hit);
  }
  return mapped.join(", ");
}
var TRACE_PATH = `${CC_DIR}/permission-trace.log`;
var TRACE_MAX_BYTES = 256 * 1024;
function errorTag(e) {
  const name = typeof e?.name === "string" ? e.name : typeof e;
  const code = e?.code;
  return { error: name, ...typeof code === "string" ? { code } : {} };
}
function parseErrorPosition(e) {
  const m = typeof e?.message === "string" ? /position (\d+)/.exec(e.message) : null;
  return m ? Number(m[1]) : undefined;
}
function appendTrace(path, event) {
  try {
    appendFileSync2(path, `${JSON.stringify({ ts: Date.now(), pid: process.pid, ...event })}
`, { mode: 384 });
  } catch {}
}
var traceRotated = false;
function rotateTraceOnce(path) {
  if (traceRotated)
    return;
  traceRotated = true;
  try {
    if (statSync3(path).size > TRACE_MAX_BYTES)
      truncateSync2(path, 0);
  } catch {}
}
var signalHandlersInstalled = false;
var signalled = false;
var wakeHold = () => {};
var SIGNAL_EXIT_GRACE_MS = 1e4;
function defaultTrace() {
  rotateTraceOnce(TRACE_PATH);
  const trace = (event) => appendTrace(TRACE_PATH, event);
  if (!signalHandlersInstalled) {
    signalHandlersInstalled = true;
    for (const sig of ["SIGTERM", "SIGINT", "SIGHUP"]) {
      process.on(sig, () => {
        trace({ event: "signal", signal: sig });
        signalled = true;
        wakeHold();
        setTimeout(() => process.exit(0), SIGNAL_EXIT_GRACE_MS).unref();
      });
    }
    process.on("uncaughtException", (e) => {
      trace({ event: "uncaughtException", ...errorTag(e) });
      process.exit(0);
    });
    process.on("unhandledRejection", (e) => {
      trace({ event: "unhandledRejection", ...errorTag(e) });
      process.exit(0);
    });
    process.on("exit", (code) => appendTrace(TRACE_PATH, { event: "exit-event", code }));
  }
  return trace;
}
function isQuestionTool(toolName) {
  return toolName === "AskUserQuestion" || toolName === "request_user_input" || toolName === OPENCODE_QUESTION_TOOL;
}
var OPENCODE_QUESTION_TOOL = "question";
function isAnswerTool(toolName, agent) {
  return toolName === "AskUserQuestion" || agent === "opencode" && toolName === OPENCODE_QUESTION_TOOL;
}
function buildPermissionSummary(toolName, toolInput) {
  const str = (v) => typeof v === "string" && v.length > 0 ? v : undefined;
  const truncate = (s, n = 80) => s.length <= n ? s : `${s.slice(0, n - 1)}…`;
  switch (toolName) {
    case "Bash":
    case "shell":
    case "local_shell": {
      const desc = str(toolInput.description);
      if (desc)
        return capPermissionWireText(desc, 80);
      const cmd = str(toolInput.command);
      return cmd ? truncate(cmd.split(`
`)[0]) : toolName;
    }
    case "apply_patch": {
      const desc = str(toolInput.description);
      if (desc)
        return truncate(desc);
      const files = parseV4APatch(str(toolInput.command) ?? "");
      if (files.length > 1)
        return `Edit ${files.length} files`;
      if (files.length === 0)
        return toolName;
      const verb = files[0].kind === "added" ? "Add" : files[0].kind === "deleted" ? "Delete" : "Edit";
      return truncate(`${verb} ${basename7(files[0].path)}`);
    }
    case "Edit":
    case "MultiEdit":
    case "Write":
    case "Read":
    case "NotebookEdit": {
      const fp = str(toolInput.file_path);
      return fp ? basename7(fp) : toolName;
    }
    case "WebFetch":
    case "WebSearch": {
      const url = str(toolInput.url);
      if (url) {
        try {
          return new URL(url).host;
        } catch {}
      }
      const query = str(toolInput.query);
      return query ? truncate(query) : toolName;
    }
    case "ExitPlanMode":
      return "Approve Claude's plan";
    case "AskUserQuestion":
    case OPENCODE_QUESTION_TOOL: {
      const q = str(firstQuestionText(toolInput));
      return q ? truncate(q) : toolName;
    }
    case "request_user_input": {
      const questions = Array.isArray(toolInput.questions) ? toolInput.questions : [];
      const q = questions.find((raw) => {
        const question = raw?.question;
        return typeof question === "string" && question.length > 0;
      });
      return typeof q?.question === "string" ? truncate(q.question) : toolName;
    }
    default: {
      const mcp = /^mcp__(.+?)__(.+)$/.exec(toolName);
      if (mcp) {
        const words = (s) => s.replace(/[_-]+/g, " ").trim();
        const server = words(mcp[1].replace(/^claude_ai_/, ""));
        const tool = words(mcp[2]);
        return server && tool ? truncate(`${server} · ${tool}`) : toolName;
      }
      return toolName;
    }
  }
}
function parseV4APatch(text) {
  const files = [];
  let file;
  let hunk;
  for (const line of text.split(`
`)) {
    const head = /^\*\*\* (Update|Add|Delete) File: (.+)$/.exec(line);
    if (head) {
      const kind = head[1] === "Add" ? "added" : head[1] === "Delete" ? "deleted" : "modified";
      file = { path: head[2].trim(), kind, added: 0, removed: kind === "deleted" ? null : 0, hunks: [] };
      files.push(file);
      hunk = undefined;
      continue;
    }
    if (!file)
      continue;
    const move = /^\*\*\* Move to: (.+)$/.exec(line);
    if (move) {
      file.from = file.path;
      file.path = move[1].trim();
      file.kind = "renamed";
      continue;
    }
    if (line.startsWith("***"))
      continue;
    if (line.startsWith("@@")) {
      const header = line.slice(2).trim();
      hunk = { ...header ? { header } : {}, lines: [] };
      file.hunks.push(hunk);
      continue;
    }
    const t = line[0] === "+" ? "add" : line[0] === "-" ? "del" : line[0] === " " ? "ctx" : undefined;
    if (!t)
      continue;
    if (!hunk) {
      hunk = { lines: [] };
      file.hunks.push(hunk);
    }
    hunk.lines.push({ t, s: line.slice(1) });
    if (t === "add")
      file.added += 1;
    else if (t === "del" && file.removed !== null)
      file.removed += 1;
  }
  return files;
}
var DIFF_CONTEXT_LINES = 3;
var DIFF_MAX_EDITS = 2000;
var DIFF_MAX_WORK = 4000000;
function myers(a, b) {
  const n = a.length, m = b.length, off = n + m + 1;
  const v = new Int32Array(2 * off + 1);
  const trace = [];
  let work = 0;
  for (let d = 0;d <= n + m; d++) {
    if (d > DIFF_MAX_EDITS)
      return;
    for (let k = -d;k <= d; k += 2) {
      let x = k === -d || k !== d && v[off + k - 1] < v[off + k + 1] ? v[off + k + 1] : v[off + k - 1] + 1;
      let y = x - k;
      const x0 = x;
      while (x < n && y < m && a[x] === b[y]) {
        x++;
        y++;
      }
      work += x - x0 + 1;
      v[off + k] = x;
      if (x >= n && y >= m) {
        trace.push(v.slice(off - d, off + d + 1));
        return backtrack(trace, n, m);
      }
    }
    if (work > DIFF_MAX_WORK)
      return;
    trace.push(v.slice(off - d, off + d + 1));
  }
  return;
}
function backtrack(trace, n, m) {
  const ops = [];
  let x = n, y = m;
  for (let d = trace.length - 1;d > 0; d--) {
    const prev = trace[d - 1];
    const at = (k) => prev[k + d - 1];
    const k = x - y;
    const down = k === -d || k !== d && at(k - 1) < at(k + 1);
    const px = at(down ? k + 1 : k - 1);
    const mx = down ? px : px + 1;
    const my = mx - k;
    while (x > mx && y > my) {
      ops.push("ctx");
      x--;
      y--;
    }
    if (down) {
      ops.push("add");
      y--;
    } else {
      ops.push("del");
      x--;
    }
  }
  while (x > 0 && y > 0) {
    ops.push("ctx");
    x--;
    y--;
  }
  return ops.reverse();
}
function diffHunks(oldText, newText) {
  const split = (s) => s.length === 0 ? [] : s.replace(/\n$/, "").split(`
`);
  const a = split(oldText);
  const b = split(newText);
  let pre = 0;
  while (pre < a.length && pre < b.length && a[pre] === b[pre])
    pre += 1;
  let suf = 0;
  while (suf < a.length - pre && suf < b.length - pre && a[a.length - 1 - suf] === b[b.length - 1 - suf])
    suf += 1;
  const am = a.slice(pre, a.length - suf), bm = b.slice(pre, b.length - suf);
  const ids = new Map;
  const id = (s) => {
    let i = ids.get(s);
    if (i === undefined)
      ids.set(s, i = ids.size);
    return i;
  };
  const ops = am.length > 0 && bm.length > 0 ? myers(Int32Array.from(am, id), Int32Array.from(bm, id)) : undefined;
  const lines = a.slice(0, pre).map((s) => ({ t: "ctx", s }));
  if (ops) {
    let i = 0, j = 0;
    let run = { del: [], add: [] };
    const flush = () => {
      lines.push(...run.del, ...run.add);
      run = { del: [], add: [] };
    };
    for (const op of ops) {
      if (op === "ctx") {
        flush();
        lines.push({ t: "ctx", s: am[i++] });
        j++;
      } else if (op === "del")
        run.del.push({ t: "del", s: am[i++] });
      else
        run.add.push({ t: "add", s: bm[j++] });
    }
    flush();
  } else {
    for (const s of am)
      lines.push({ t: "del", s });
    for (const s of bm)
      lines.push({ t: "add", s });
  }
  for (const s of a.slice(a.length - suf))
    lines.push({ t: "ctx", s });
  const hunks = [];
  let cur;
  let last = -1;
  const close = () => {
    if (cur) {
      cur.push(...lines.slice(last + 1, last + 1 + DIFF_CONTEXT_LINES));
      hunks.push({ lines: cur });
    }
  };
  lines.forEach((l, c) => {
    if (l.t === "ctx")
      return;
    if (cur && c - last - 1 <= 2 * DIFF_CONTEXT_LINES)
      cur.push(...lines.slice(last + 1, c + 1));
    else {
      close();
      cur = lines.slice(Math.max(0, c - DIFF_CONTEXT_LINES), c + 1);
    }
    last = c;
  });
  close();
  return hunks;
}
var count = (hunks, t) => hunks.reduce((n, h) => n + h.lines.filter((l) => l.t === t).length, 0);
var OVERWRITE_DIFF_MAX_BYTES = 2 << 20;
function readOverwrittenText(path) {
  let fd;
  try {
    const st = statSync3(path);
    if (!st.isFile() || st.size > OVERWRITE_DIFF_MAX_BYTES)
      return;
    fd = openSync2(path, fsConstants2.O_RDONLY | fsConstants2.O_NONBLOCK);
    const fst = fstatSync2(fd);
    if (!fst.isFile() || fst.size > OVERWRITE_DIFF_MAX_BYTES)
      return;
    const bytes = readFileSync2(fd);
    if (bytes.length > OVERWRITE_DIFF_MAX_BYTES || bytes.includes(0))
      return;
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch (e) {
    const code = e.code;
    return code === "ENOENT" || code === "ENOTDIR" ? null : undefined;
  } finally {
    if (fd !== undefined)
      try {
        closeSync2(fd);
      } catch {}
  }
}
function buildPermissionDiff(toolName, toolInput) {
  const str = (v) => typeof v === "string" ? v : undefined;
  const path = str(toolInput.file_path);
  const files = (hunks, kind = "modified", removedUnknown = false) => [{ path, kind, added: count(hunks, "add"), removed: removedUnknown ? null : count(hunks, "del"), hunks }];
  switch (toolName) {
    case "apply_patch": {
      const parsed = parseV4APatch(str(toolInput.command) ?? "");
      return parsed.length > 0 ? parsed : undefined;
    }
    case "Edit": {
      const o = str(toolInput.old_string), n = str(toolInput.new_string);
      return path && o !== undefined && n !== undefined ? files(diffHunks(o, n)) : undefined;
    }
    case "MultiEdit": {
      const edits = Array.isArray(toolInput.edits) ? toolInput.edits : [];
      const hunks = edits.flatMap((e) => typeof e?.old_string === "string" && typeof e.new_string === "string" ? diffHunks(e.old_string, e.new_string) : []);
      return path && hunks.length > 0 ? files(hunks) : undefined;
    }
    case "Write": {
      const content = str(toolInput.content);
      if (!path || content === undefined)
        return;
      const old = readOverwrittenText(path);
      if (old === null)
        return files(diffHunks("", content), "added");
      if (old === undefined)
        return;
      return files(diffHunks(old, content));
    }
    default:
      return;
  }
}
function renderV4A(files) {
  const out = [];
  for (const f of files) {
    out.push(`*** ${f.kind === "added" ? "Add" : f.kind === "deleted" ? "Delete" : "Update"} File: ${f.path}`);
    for (const h of f.hunks) {
      if (f.kind !== "added")
        out.push(h.header ? `@@ ${h.header}` : "@@");
      for (const l of h.lines)
        out.push(`${l.t === "add" ? "+" : l.t === "del" ? "-" : " "}${l.s}`);
    }
  }
  return out.join(`
`);
}
var DIFF_LINE_MAX = 240;
var DIFF_PREVIEW_MAX_CHARS = 1400;
function previewDiff(files, k) {
  let left = k;
  let truncated = false;
  const out = [];
  for (const f of files) {
    const total = f.hunks.reduce((n, h) => n + h.lines.length, 0);
    if (left <= 0 && (total > 0 || truncated)) {
      truncated = true;
      break;
    }
    const hunks = [];
    for (const h of f.hunks) {
      if (left <= 0) {
        truncated = true;
        break;
      }
      const lines = h.lines.slice(0, left).map((l) => {
        const s = capPermissionWireText(l.s, DIFF_LINE_MAX);
        if (s !== l.s)
          truncated = true;
        return { t: l.t, s };
      });
      if (lines.length < h.lines.length)
        truncated = true;
      left -= lines.length;
      hunks.push({ ...h.header ? { header: h.header } : {}, lines });
    }
    out.push({ ...f, hunks });
  }
  return { files: out, ...truncated ? { truncated: true } : {} };
}
function fitPermissionDiff(frame, files, maxChars = BLOB_FIT_CHARS) {
  if (!files || files.length === 0)
    return {};
  const encoder = new TextEncoder;
  const fits = (tail) => sealedBlobChars(encoder.encode(JSON.stringify({ ...frame, ...tail })).length) <= maxChars;
  const unknown = files.some((f) => f.removed === null);
  const diffSummary = {
    files: files.length,
    added: files.reduce((n, f) => n + f.added, 0),
    removed: files.reduce((n, f) => n + (f.removed ?? 0), 0),
    ...unknown ? { removedUnknown: true } : {}
  };
  if (!fits({ diffSummary }))
    return {};
  const ok = (k) => {
    const diff = previewDiff(files, k);
    return JSON.stringify(diff).length <= DIFF_PREVIEW_MAX_CHARS && fits({ diffSummary, diff });
  };
  if (!ok(0))
    return { diffSummary };
  let lo = 0;
  let hi = files.reduce((n, f) => n + f.hunks.reduce((m, h) => m + h.lines.length, 0), 0);
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (ok(mid))
      lo = mid;
    else
      hi = mid - 1;
  }
  const diff = previewDiff(files, lo);
  return diff.files.length > 0 ? { diffSummary, diff } : { diffSummary };
}
function buildPermissionDetail(toolName, toolInput, precomputedDiff) {
  const str = (v) => typeof v === "string" && v.length > 0 ? v : undefined;
  switch (toolName) {
    case "Bash":
    case "shell":
    case "local_shell": {
      const c = str(toolInput.command);
      return c ?? "";
    }
    case "apply_patch":
      return str(toolInput.command) ?? str(toolInput.description) ?? "";
    case "Edit":
    case "MultiEdit":
    case "Write": {
      const diff = precomputedDiff ?? buildPermissionDiff(toolName, toolInput);
      return diff ? renderV4A(diff) : str(toolInput.file_path) ?? "";
    }
    case "Read":
    case "NotebookEdit": {
      const fp = str(toolInput.file_path);
      return fp ?? "";
    }
    case "WebFetch": {
      const u = str(toolInput.url);
      return u ?? "";
    }
    case "WebSearch": {
      const q = str(toolInput.query);
      return q ?? "";
    }
    case "ExitPlanMode": {
      const p = str(toolInput.plan);
      return p ?? "";
    }
    case "AskUserQuestion":
    case OPENCODE_QUESTION_TOOL:
      return "";
    default:
      return "";
  }
}
var QUESTION_TEXT_MAX = 240;
var PERMISSION_QUESTION_LABEL_MAX = 60;
var QUESTION_DESCRIPTION_MAX = 600;
var QUESTION_DESCRIPTION_LADDER = [400, 280, 200, 160, 120, 80];
var QUESTION_PREVIEW_MAX = 600;
function withDescriptionCap(questions, max) {
  return questions.map((question) => question.d === undefined ? question : { ...question, d: question.d.map((description) => capPermissionWireText(description, max)) });
}
function capPermissionWireText(value, max) {
  const characters = Array.from(value);
  return characters.length <= max ? value : `${characters.slice(0, max - 1).join("")}…`;
}
function usableQuestions(toolInput) {
  const qs = toolInput.questions;
  if (!Array.isArray(qs))
    return [];
  if (qs.some((q) => q?.kind !== undefined && q.kind !== "choice"))
    return [];
  const out = [];
  for (const raw of qs) {
    const text = typeof raw?.question === "string" ? raw.question : "";
    if (text.length === 0)
      continue;
    const labels = [];
    const descriptions = [];
    const previews = [];
    if (Array.isArray(raw?.options)) {
      for (const opt of raw.options) {
        const label = opt?.label;
        if (typeof label === "string" && label.length > 0) {
          labels.push(label);
          const description = opt?.description;
          descriptions.push(typeof description === "string" ? description : "");
          const preview = opt?.preview;
          previews.push(typeof preview === "string" ? preview : "");
        }
      }
    }
    if (labels.length === 0)
      continue;
    out.push({ text, raw, labels, descriptions, previews });
  }
  return out;
}
function firstQuestionText(toolInput) {
  return usableQuestions(toolInput)[0]?.text ?? "";
}
function buildPermissionQuestions(toolInput, capped = true) {
  const cap = (value, max) => capped ? capPermissionWireText(value, max) : value;
  return usableQuestions(toolInput).map(({ text, raw, labels, descriptions, previews }) => {
    const wireDescriptions = descriptions.map((description) => cap(description, QUESTION_DESCRIPTION_MAX));
    return {
      q: cap(text, QUESTION_TEXT_MAX),
      ...typeof raw?.header === "string" && raw.header.length > 0 ? { h: raw.header } : {},
      ...raw?.multiSelect === true ? { m: true } : {},
      o: labels.map((l) => cap(l, PERMISSION_QUESTION_LABEL_MAX)),
      ...wireDescriptions.some((description) => description.length > 0) ? { d: wireDescriptions } : {},
      ...raw?.multiSelect !== true && previews.some((pv) => pv.length > 0) ? { p: previews.map((pv) => pv.length > 0 ? cap(pv, QUESTION_PREVIEW_MAX) : null) } : {},
      ...raw?.isOther === true ? { x: true } : {}
    };
  });
}
function questionsFullText(full, truncated) {
  if (!truncated || full.length === 0)
    return;
  const json = JSON.stringify(full);
  if (json.length <= RECORD_FULL_TEXT_MAX_CHARS)
    return json;
  return Array.from(json).length <= RECORD_FULL_TEXT_MAX_CHARS ? json : undefined;
}
var MAX_DETAIL_CHARS = 20000;
function fitPermissionDetail(base, detail, maxChars = BLOB_FIT_CHARS, questions = [], diffTail = {}, fullQuestions) {
  const all = Array.from(detail);
  const hardLoss = Math.max(0, all.length - MAX_DETAIL_CHARS);
  const chars = hardLoss > 0 ? all.slice(0, MAX_DETAIL_CHARS) : all;
  const encoder = new TextEncoder;
  const fullJson = fullQuestions && fullQuestions.length > 0 ? JSON.stringify(fullQuestions) : undefined;
  const cut = (qs) => fullJson !== undefined && JSON.stringify(qs) !== fullJson;
  const measure = (d, omitted, qs) => sealedBlobChars(encoder.encode(JSON.stringify(permissionFrame(base, d, omitted, qs, diffTail, cut(qs)))).length);
  const worstCase = all.length;
  const noPreviews = questions.map(({ p: _previews, ...question }) => question);
  const bareQuestions = noPreviews.map(({ d: _descriptions, ...question }) => question);
  const candidates = questions.length === 0 ? [] : [
    questions,
    noPreviews,
    ...QUESTION_DESCRIPTION_LADDER.map((max) => withDescriptionCap(noPreviews, max)),
    bareQuestions
  ];
  const kept = candidates.find((candidate) => measure("", worstCase, candidate) <= maxChars) ?? [];
  const tail = {
    ...kept.length > 0 ? { questions: kept } : {},
    ...cut(kept) ? { questionsTruncated: true } : {}
  };
  const frameChars = (d, omitted) => measure(d, omitted, kept);
  if (chars.length === 0)
    return { detail: "", omitted: 0, ...tail };
  if (hardLoss === 0 && frameChars(detail, 0) <= maxChars)
    return { detail, omitted: 0, ...tail };
  let lo = 0;
  let hi = chars.length - 1;
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (frameChars(`${chars.slice(0, mid).join("")}…`, worstCase) <= maxChars)
      lo = mid;
    else
      hi = mid - 1;
  }
  const shortest = `${chars.slice(0, lo).join("")}…`;
  if (lo === 0 && frameChars(shortest, worstCase) > maxChars) {
    if (frameChars("", all.length) <= maxChars)
      return { detail: "", omitted: all.length, ...tail };
    return { detail: "", omitted: 0, ...tail };
  }
  return { detail: shortest, omitted: all.length - lo, ...tail };
}
function permissionFrame(base, detail, omitted, questions = [], tail = {}, questionsTruncated = false) {
  const { permissionGrant, cardTail, ...rest } = base;
  return {
    ...rest,
    ...detail.length > 0 ? { permissionDetail: detail } : {},
    ...omitted > 0 ? { permissionDetailOmitted: omitted } : {},
    ...questions.length > 0 ? { permissionQuestions: questions } : {},
    ...tail,
    ...typeof permissionGrant === "string" ? { permissionGrant } : {},
    ...typeof cardTail === "object" && cardTail !== null ? cardTail : {},
    ...questionsTruncated ? { permissionQuestionsTruncated: true } : {}
  };
}
function emitDecision(agent, answer, toolName, toolInput, suggestions, emit, trace) {
  const isQuestion = isAnswerTool(toolName, agent);
  switch (answer.decision) {
    case "allow":
      if (isQuestion) {
        trace({ event: "release", reason: "bare-allow-on-question" });
        return "released";
      }
      emit(allowLine(agent, toolName, toolInput));
      trace({ event: "emit", decision: "allow" });
      return "emitted";
    case "allow_always":
      if (isQuestion) {
        trace({ event: "release", reason: "bare-allow-on-question" });
        return "released";
      }
      emit(allowAlwaysLine(agent, toolName, toolInput, suggestions));
      trace({ event: "emit", decision: agent === "codex" ? "allow_always_degraded_to_allow" : "allow_always" });
      return "emitted";
    case "allow_mode":
      if (typeof answer.mode !== "string" || !ALLOW_MODES.has(answer.mode)) {
        trace({ event: "answer-unknown-decision" });
        return "keep-polling";
      }
      if (isQuestion) {
        trace({ event: "release", reason: "bare-allow-on-question" });
        return "released";
      }
      emit(allowModeLine(agent, toolName, toolInput, answer.mode));
      trace({ event: "emit", decision: adapterFor(agent).allowMode ? "allow_mode" : "allow_mode_degraded_to_allow", mode: answer.mode });
      return "emitted";
    case "deny":
      emit(denyLine(agent, answer.message));
      trace({ event: "emit", decision: "deny", hasMessage: typeof answer.message === "string" && answer.message.trim().length > 0 });
      return "emitted";
    case "answer": {
      const line = answerLine(agent, toolName, toolInput, answer.answers, answer.other, answer.notes);
      if (line === undefined) {
        trace({ event: "release", reason: "answer-unmappable", tool_name: toolName });
        return "released";
      }
      emit(line);
      trace({ event: "emit", decision: "answer" });
      return "emitted";
    }
    default:
      trace({ event: "answer-unknown-decision" });
      return "keep-polling";
  }
}
var LOOPBACK_POLL_INTERVAL_MS = 300;
var LOOPBACK_FETCH_TIMEOUT_MS = 250;
var LOOPBACK_MAX_CONSECUTIVE_ERRORS = 5;
function createLoopbackAnswerPoller(config, requestId, deps) {
  const interval = deps.intervalMs ?? LOOPBACK_POLL_INTERVAL_MS;
  const discoverInterval = deps.discoverIntervalMs ?? POLL_INTERVAL_MS;
  const tick = deps.sleep ?? ((ms) => new Promise((resolve) => {
    const timer = setTimeout(resolve, ms);
    timer.unref?.();
  }));
  let live = deps.statePath !== undefined;
  let started = false;
  let port;
  let lastDiscoverAt = 0;
  let errors = 0;
  let traced = false;
  let pending;
  let wakeResolve = () => {};
  let wake = new Promise((resolve) => {
    wakeResolve = resolve;
  });
  let keyPromise;
  const note = (result) => {
    if (traced)
      return;
    traced = true;
    try {
      deps.trace({ event: "lan-poll", result });
    } catch {}
  };
  const key = () => keyPromise ??= deriveLanKey(config.e2eKey, config.pairingId);
  const readPort = async () => {
    if (deps.statePath === undefined)
      return;
    try {
      return parseLanState(await readFile9(deps.statePath, "utf8"))?.port;
    } catch {
      return;
    }
  };
  const attempt = async () => {
    try {
      const k = await key();
      const nonce = b64url(crypto.getRandomValues(new Uint8Array(16)));
      const body = JSON.stringify({
        p: await encryptBlob(k, {
          v: LAN_ENVELOPE_VERSION,
          op: "answer-poll",
          ts: deps.now(),
          nonce,
          payload: { requestId }
        })
      });
      const res = await deps.fetchFn(`http://127.0.0.1:${port}${LAN_PATH}`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body,
        signal: AbortSignal.timeout(LOOPBACK_FETCH_TIMEOUT_MS)
      });
      if (!res.ok) {
        errors += 1;
        return;
      }
      const outer = await res.json();
      if (typeof outer?.p !== "string") {
        errors += 1;
        return;
      }
      const opened = await decryptBlob(k, outer.p);
      if (opened.reqNonce !== nonce) {
        errors += 1;
        return;
      }
      errors = 0;
      const payload = opened.payload;
      if (payload?.status === "answered" && typeof payload.answerBlob === "string" && payload.answerBlob.length > 0) {
        return payload.answerBlob;
      }
      return;
    } catch {
      errors += 1;
      return;
    }
  };
  const ticker = async () => {
    while (live) {
      await tick(interval);
      if (!live)
        return;
      if (port === undefined) {
        const t = deps.now();
        if (lastDiscoverAt !== 0 && t - lastDiscoverAt < discoverInterval)
          continue;
        lastDiscoverAt = t;
        port = await readPort();
        if (port === undefined)
          continue;
      }
      const blob = await attempt();
      if (!live)
        return;
      if (blob !== undefined) {
        pending = blob;
        wakeResolve();
        return;
      }
      if (errors >= LOOPBACK_MAX_CONSECUTIVE_ERRORS) {
        note("give-up");
        live = false;
        return;
      }
    }
  };
  return {
    async wait(sleeping) {
      if (!live) {
        await sleeping;
        return;
      }
      if (!started) {
        started = true;
        ticker().catch(() => {
          live = false;
          note("error");
        });
      }
      await Promise.race([sleeping, wake]);
      if (pending === undefined)
        return;
      const blob = pending;
      pending = undefined;
      live = false;
      return blob;
    },
    async settle() {
      if (pending !== undefined) {
        const blob = pending;
        pending = undefined;
        live = false;
        return blob;
      }
      if (!live)
        return;
      live = false;
      if (port === undefined)
        port = await readPort();
      if (port === undefined)
        return;
      return await attempt();
    },
    stop() {
      live = false;
      wakeResolve();
    }
  };
}
function defaultLanStatePath() {
  return lanRunningUnderTest() ? undefined : LAN_STATE_PATH;
}
function defaultStampDetailFull() {
  return lanRunningUnderTest() ? async () => {} : stampPermissionDetailFull;
}
function defaultWriteHold() {
  return lanRunningUnderTest() ? async () => {} : writeDecisionHold;
}
function defaultClearHold() {
  return lanRunningUnderTest() ? async (_sessionId, _pid, beforeUnlink) => {
    await beforeUnlink?.();
    return true;
  } : clearDecisionHold;
}
function defaultSettleHoldRecord() {
  return lanRunningUnderTest() ? async () => {} : settleDecisionHoldRecord;
}
async function readStdin2() {
  const chunks = [];
  for await (const chunk of process.stdin)
    chunks.push(chunk);
  return Buffer.concat(chunks).toString("utf8");
}
async function runPermissionHook(deps = {}, agent = "claude") {
  const noHoldPath = deps.noHoldPath ?? NO_HOLD_PATH;
  const trace = deps.trace ?? defaultTrace();
  const signalledNow = deps.signalled ?? (() => signalled);
  let loopback;
  let heldSessionId;
  let settleAsWorking = false;
  let settleHeldRecord;
  try {
    if (agent === "claude" && cursorHostInvocation(undefined))
      return;
    if (await flagExists(noHoldPath) || await isFreeMode(Date.now(), deps.freeModePath)) {
      await (deps.delegate ?? (() => runHook(agent)))();
      return;
    }
    const [config, raw] = await Promise.all([
      (deps.loadConfigFn ?? loadConfig)(),
      (deps.readInput ?? readStdin2)()
    ]);
    trace({ event: "stdin-read", bytes: raw.length });
    if (!config) {
      trace({ event: "exit", reason: "unpaired" });
      return;
    }
    let input;
    try {
      input = JSON.parse(raw);
    } catch (e) {
      trace({ event: "exit", reason: "bad-stdin", ...errorTag(e), pos: parseErrorPosition(e) });
      return;
    }
    if (agent === "claude" && cursorHostInvocation(input))
      return;
    if (agent === "claude" && devinHostInvocation(input))
      return;
    const sessionId = typeof input.session_id === "string" ? input.session_id : "";
    if (sessionId.length === 0) {
      trace({ event: "exit", reason: "no-session-id" });
      return;
    }
    const toolName = typeof input.tool_name === "string" ? input.tool_name : "";
    const agentId = typeof input.agent_id === "string" ? input.agent_id : "";
    const transcriptPath = typeof input.transcript_path === "string" ? input.transcript_path : "";
    const permissionMode = typeof input.permission_mode === "string" ? input.permission_mode : undefined;
    trace({ event: "start", session_id: sessionId, tool_name: toolName, permission_mode: permissionMode, hasAgentId: agentId.length > 0 });
    if (agentId.length > 0) {
      const agentType = typeof input.agent_type === "string" ? input.agent_type : undefined;
      trace({ event: "exit", reason: "subagent", agent_type: agentType });
      return;
    }
    const interactiveMode = permissionMode === undefined || permissionMode === "default" || agent === "claude" && (permissionMode === "acceptEdits" || permissionMode === "plan");
    const codexDialogMode = agent === "codex" && (permissionMode === "acceptEdits" || permissionMode === "plan");
    const questionExempt = !interactiveMode && !codexDialogMode && isQuestionTool(toolName);
    if (!interactiveMode && !questionExempt) {
      trace({ event: "exit", reason: "mode", mode: permissionMode, ...codexDialogMode ? { codex_dialog_mode: true } : {} });
      return;
    }
    if (questionExempt)
      trace({ event: "mode-gate-bypass", reason: "question", mode: permissionMode, tool_name: toolName });
    if (agent === "codex" && !toolName.startsWith("mcp__")) {
      const turnId = typeof input.turn_id === "string" ? input.turn_id : "";
      const policy = await (deps.loadCodexTurnPolicyFn ?? loadCodexTurnPolicy)(transcriptPath, turnId, sessionId);
      const reason = codexPassThroughReason(policy);
      if (reason) {
        trace({ event: "exit", reason });
        return;
      }
      trace({ event: "codex-reviewer", disposition: "hold", reason: "manual" });
    } else if (agent === "codex") {
      trace({ event: "codex-reviewer", disposition: "hold", reason: "mcp-reviewer-unknown" });
    }
    const toolInput = typeof input.tool_input === "object" && input.tool_input !== null ? input.tool_input : {};
    if (agent === "codex" && typeof toolInput.command === "string" && await codexPromptUserRuleMatches(toolInput.command, deps.codexRequirementsPath)) {
      trace({ event: "exit", reason: "codex-prompt-user" });
      return;
    }
    const suggestions = input.permission_suggestions;
    const grant = isAnswerTool(toolName, agent) ? undefined : deps.grant !== undefined ? deps.grant : agent === "claude" ? claudeGrantText(toolName, suggestions) : undefined;
    const requestId = (deps.randomUUID ?? (() => crypto.randomUUID()))();
    const summary = buildPermissionSummary(toolName, toolInput);
    const now = (deps.now ?? Date.now)();
    const fetchFn = deps.fetchFn ?? fetch;
    const record = await (deps.readRecordFn ?? readRecord)(sessionId);
    const machine = config.machineName ?? hostname().replace(/\.local$/, "");
    const plan = { op: "update", prio: 1, status: "needsAttention" };
    const at = Math.floor(now / 1000);
    const base = buildBlob(input, machine, record?.title, plan, agent, record?.turnStartedAt, record, record?.model, at);
    const permissionBase = {
      ...base,
      status: "decisionPending",
      permissionSummary: summary,
      permissionRequestId: requestId,
      permissionToolName: toolName,
      ...grant !== undefined ? { permissionGrant: grant } : {},
      ...deps.cardExtra && Object.keys(deps.cardExtra).length > 0 ? { cardTail: deps.cardExtra } : {}
    };
    const diffFiles = buildPermissionDiff(toolName, toolInput);
    const rawDetail = deps.detail ?? buildPermissionDetail(toolName, toolInput, diffFiles);
    const diffTail = fitPermissionDiff({ ...permissionBase, permissionDetailOmitted: Array.from(rawDetail).length }, diffFiles);
    const questionsFull = buildPermissionQuestions(toolInput, false);
    let fitted = fitPermissionDetail(permissionBase, rawDetail, BLOB_FIT_CHARS, buildPermissionQuestions(toolInput), diffTail, questionsFull);
    if (fitted.detail === "" && rawDetail !== "" && summary !== toolName && (toolName === "Bash" || toolName === "shell" || toolName === "local_shell")) {
      permissionBase.permissionSummary = toolName;
      fitted = fitPermissionDetail(permissionBase, rawDetail);
    }
    const detailFull = fullTextForRecord(rawDetail, fitted.detail);
    const questionsFullTextValue = questionsFullText(questionsFull, fitted.questionsTruncated);
    if (record && permissionFullChanged(record, permissionFullPatch(detailFull, questionsFullTextValue, requestId))) {
      await (deps.stampDetailFullFn ?? defaultStampDetailFull())(sessionId, detailFull, questionsFullTextValue, requestId);
    }
    const fullUpload = Promise.all([
      postFullText(config, sessionId, "permission-detail", detailFull, fetchFn, trace, requestId),
      postFullText(config, sessionId, "permission-questions", questionsFullTextValue, fetchFn, trace, requestId)
    ]);
    const cardFrame = permissionFrame(permissionBase, fitted.detail, fitted.omitted, fitted.questions, diffTail, fitted.questionsTruncated === true);
    const blob = await encryptBlob(config.e2eKey, cardFrame);
    const plainBase = Array.isArray(deps.cardExtra?.controls) ? { ...base, controls: deps.cardExtra.controls } : base;
    const fallbackBlob = await encryptBlob(config.e2eKey, plainBase);
    const pcHeaders = { "x-cc-pairing": config.pairingId, "x-cc-auth": config.pcSecret, "x-cc-version": PLUGIN_VERSION };
    const sleep = deps.sleep ?? ((ms) => new Promise((r) => setTimeout(r, ms)));
    let lastPostTs = 0;
    const withdrawCard = async (tag) => {
      const outcome = await fetchFn(`${config.url}/v1/cc/decision/resolve`, {
        method: "POST",
        headers: { ...pcHeaders, "content-type": "application/json" },
        body: JSON.stringify({ requestId }),
        signal: AbortSignal.timeout(3000)
      }).then((res) => ({ resolveSent: res?.ok === true, status: res?.status }), (e) => ({ resolveSent: false, error: e?.name === "TimeoutError" ? "timeout" : "network" }));
      trace({ event: "withdraw", ...tag, ...outcome });
    };
    const postDecision = async (round, maxAttempts) => {
      let hold = false;
      let posted = false;
      let reason;
      for (let attempt = 1;attempt <= maxAttempts; attempt += 1) {
        if (signalledNow())
          return { posted, hold, reason, signalled: true };
        const ts = Math.max((deps.now ?? Date.now)(), lastPostTs + 1);
        lastPostTs = ts;
        try {
          const res = await fetchFn(`${config.url}/v1/cc/decision`, {
            method: "POST",
            headers: { "content-type": "application/json", ...pcHeaders },
            body: JSON.stringify({
              v: 2,
              sessionId,
              requestId,
              op: "update",
              prio: 1,
              ts,
              blob,
              fallbackBlob
            }),
            signal: AbortSignal.timeout(POST_FIRST_CONTACT_TIMEOUT_MS)
          });
          if (res.ok) {
            const body = await res.json().catch(() => ({}));
            hold = body.hold === true;
            if (typeof body.reason === "string")
              reason = body.reason;
          }
          await applyTierFromResponse(res);
          trace({
            event: "posted",
            requestId,
            round,
            attempt,
            status: res.status,
            ts,
            ...res.ok ? { hold } : {},
            ...reason !== undefined ? { reason } : {}
          });
          posted = true;
          break;
        } catch (e) {
          const name = e?.name ?? "Error";
          trace({ event: "posted", requestId, round, attempt, status: 0, ts, error: name });
          if (name === "TimeoutError" && HOLD_BLOCKS_DIALOG[agent])
            break;
          if (attempt < maxAttempts) {
            await sleep(POST_RETRY_PAUSE_MS);
            continue;
          }
        }
      }
      return { posted, hold, reason };
    };
    const exitOnSignal = async () => {
      trace({ event: "exit", reason: "abandoned", seq: 0 });
      if (lastPostTs > 0)
        await withdrawCard({ reason: "abandoned", seq: 0 });
      else
        trace({ event: "withdraw", reason: "abandoned", seq: 0, resolveSent: false, skipped: "no-card" });
    };
    const clock = deps.now ?? Date.now;
    const pollBudget = createPollBudget();
    const pollDecision = async (seq) => {
      const budgetMs = pollBudget.next(seq);
      trace({ event: "poll-begin", seq, budgetMs });
      const startedAt = clock();
      const measure = () => {
        const ms = clock() - startedAt;
        pollBudget.observe(ms);
        return ms;
      };
      try {
        const res = await fetchFn(`${config.url}/v1/cc/decision/${requestId}`, {
          headers: pcHeaders,
          signal: AbortSignal.timeout(budgetMs)
        });
        if (!res.ok) {
          trace({ event: "poll-end", seq, outcome: "status", status: res.status, ms: measure() });
          return { status: res.status };
        }
        const data = await res.json();
        trace({ event: "poll-end", seq, outcome: "ok", ms: measure() });
        return { data, status: res.status };
      } catch (e) {
        trace({ event: "poll-end", seq, outcome: "error", ...errorTag(e) });
        return { status: 0 };
      }
    };
    let attentionStalled = false;
    const stalledPatch = async (at) => {
      let stalledBlob = fallbackBlob;
      try {
        stalledBlob = await encryptBlob(config.e2eKey, { ...plainBase, reconnecting: Math.floor(at / 1000) });
      } catch {}
      return { ts: at, blob: stalledBlob, attentionStalledAt: at };
    };
    const markAttentionStalled = async () => {
      const at = (deps.now ?? Date.now)();
      try {
        await (deps.settleHoldRecordFn ?? defaultSettleHoldRecord())(sessionId, await stalledPatch(at));
      } catch {}
    };
    await writeGate(HOLD_GATE);
    const first = await postDecision(1, POST_MAX_ATTEMPTS);
    let { posted, hold } = first;
    let holdReason = first.reason;
    await fullUpload;
    if (first.signalled) {
      await exitOnSignal();
      return;
    }
    if (!posted) {
      const probe = await pollDecision(0);
      const live = probe.data?.status === "pending" || probe.data?.status === "answered";
      if (!live) {
        if (probe.status === 0)
          await markAttentionStalled();
        trace({ event: "exit", reason: "post-error", ...probe.status === 0 ? { stalled: true } : {} });
        return;
      }
      trace({ event: "post-timeout-landed", status: probe.data?.status });
      hold = true;
      holdReason = undefined;
    }
    trace({ event: "hold", hold, ...holdReason !== undefined ? { reason: holdReason } : {} });
    if (!hold) {
      const fresh = !record || now - record.ts < FRESH_SESSION_MS;
      if (!fresh) {
        trace({ event: "exit", reason: "hold-false" });
        return;
      }
      trace({ event: "hold-retry-wait", delayMs: HOLD_RETRY_DELAY_MS });
      await sleep(HOLD_RETRY_DELAY_MS);
      const retry = await postDecision(2, 1);
      if (retry.signalled) {
        await exitOnSignal();
        return;
      }
      if (!retry.posted) {
        await markAttentionStalled();
        trace({ event: "exit", reason: "hold-false", stalled: true });
        return;
      }
      hold = retry.hold;
      holdReason = retry.reason;
      trace({ event: "hold", hold, ...holdReason !== undefined ? { reason: holdReason } : {} });
      if (!hold) {
        trace({ event: "exit", reason: "hold-false" });
        return;
      }
    }
    const holdAt = (deps.now ?? Date.now)();
    const holdPid = deps.holdPid ?? process.pid;
    let holdBlob = blob;
    try {
      holdBlob = await encryptBlob(config.e2eKey, appendFittedPlanAndDebug(cardFrame, undefined, formatDecisionHoldDebug({ requestId, pid: holdPid })));
    } catch {}
    await (deps.writeHoldFn ?? defaultWriteHold())(sessionId, { blob: holdBlob, at: holdAt, pid: holdPid, ...deps.holdId ? { holdId: deps.holdId } : {}, requestId });
    heldSessionId = sessionId;
    settleHeldRecord = async () => {
      const settledAt = (deps.now ?? Date.now)();
      const patch = settleAsWorking ? {
        ts: settledAt,
        lastEvent: "working",
        op: "update",
        prio: 0,
        sentDone: false,
        attentionKind: undefined,
        attentionStalledAt: undefined,
        blob: await encryptBlob(config.e2eKey, { ...base, status: "working", at: Math.floor(settledAt / 1000) }),
        updatePending: true
      } : attentionStalled ? await stalledPatch(settledAt) : { ts: settledAt, blob: fallbackBlob, attentionStalledAt: undefined };
      const claims = agent === "antigravity" || agent === "devin" || agent === "codex";
      await (deps.settleHoldRecordFn ?? defaultSettleHoldRecord())(sessionId, patch, settleAsWorking && claims ? holdAt : undefined);
    };
    const jitter = deps.jitter ?? (() => Math.floor(Math.random() * POLL_JITTER_MAX_MS));
    const interval = deps.pollIntervalMs ?? POLL_INTERVAL_MS;
    const writeLine = deps.emit ?? ((line) => process.stdout.write(`${line}
`));
    const emit = (line) => {
      if (!signalledNow())
        writeLine(line);
    };
    const answeredAtTheMac = localAnswerProbe(agent, toolName, transcriptPath, deps.readTailFn ?? readSuffix);
    const applyAnswerBlob = async (answerBlob, src) => {
      const answer = await decryptBlob(config.e2eKey, answerBlob);
      if (signalledNow()) {
        settleAsWorking = true;
        trace({ event: "exit", reason: "abandoned", src });
        await withdrawCard({ reason: "abandoned", src });
        return "done";
      }
      const match = answer.requestId === requestId;
      const outcome = match ? emitDecision(agent, answer, toolName, toolInput, suggestions, emit, trace) : "released";
      if (outcome === "emitted")
        settleAsWorking = true;
      if (outcome !== "keep-polling") {
        trace({ event: "answered", match, outcome, src });
        trace({ event: "exit", reason: "answered" });
        return "done";
      }
      return "keep-polling";
    };
    loopback = createLoopbackAnswerPoller(config, requestId, {
      fetchFn: deps.lanFetchFn ?? fetchFn,
      now: deps.now ?? Date.now,
      trace,
      statePath: deps.lanStatePath ?? defaultLanStatePath(),
      sleep: deps.lanSleep,
      intervalMs: deps.lanIntervalMs,
      discoverIntervalMs: interval
    });
    let misses = 0;
    let definitiveFailures = 0;
    let unknownBlob;
    let unknownReads = 0;
    let seq = 0;
    for (;; ) {
      seq += 1;
      if (deps.deadlineAt !== undefined && clock() >= deps.deadlineAt) {
        trace({ event: "exit", reason: "deadline" });
        return;
      }
      if (await answeredAtTheMac()) {
        settleAsWorking = true;
        trace({ event: "local-answer", seq });
        trace({ event: "exit", reason: "local-answer" });
        await withdrawCard({ reason: "local-answer" });
        return;
      }
      if (signalledNow() || deps.abandoned?.()) {
        settleAsWorking = true;
        trace({ event: "exit", reason: "abandoned", seq });
        await withdrawCard({ reason: "abandoned", seq });
        return;
      }
      if (deps.stopRequested && await deps.stopRequested().catch(() => false)) {
        emit(denyLine(agent, deps.stopReason));
        settleAsWorking = true;
        trace({ event: "exit", reason: "stopped", seq });
        await withdrawCard({ reason: "stopped", seq });
        return;
      }
      const { data, status: httpStatus } = await pollDecision(seq);
      if (data) {
        misses = 0;
        definitiveFailures = 0;
        if (data.status === "answered" && typeof data.answerBlob === "string") {
          if (await applyAnswerBlob(data.answerBlob, "worker") === "done") {
            return;
          }
          unknownReads = data.answerBlob === unknownBlob ? unknownReads + 1 : 1;
          unknownBlob = data.answerBlob;
          if (unknownReads >= MAX_UNKNOWN_ANSWER_READS) {
            trace({ event: "release", reason: "unknown-decision-terminal", reads: unknownReads });
            trace({ event: "exit", reason: "unknown-decision" });
            return;
          }
        } else if (typeof data.status === "string" && data.status !== "pending") {
          const settled = loopback === undefined ? undefined : await loopback.settle();
          if (settled !== undefined && await applyAnswerBlob(settled, "lan") === "done")
            return;
          trace({ event: data.status === "expired" ? "expired" : "superseded", status: data.status });
          trace({ event: "exit", reason: data.status });
          return;
        }
      } else {
        if (DEFINITIVE_POLL_STATUSES.has(httpStatus)) {
          definitiveFailures += 1;
          if (definitiveFailures >= MAX_DEFINITIVE_POLL_FAILURES) {
            trace({ event: "giveup", reason: "definitive", status: httpStatus, strikes: definitiveFailures });
            trace({ event: "exit", reason: "definitive" });
            return;
          }
        } else {
          definitiveFailures = 0;
        }
        if (++misses >= MAX_CONSECUTIVE_MISSES) {
          attentionStalled = true;
          trace({ event: "giveup", misses, stalled: true });
          trace({ event: "exit", reason: "giveup" });
          return;
        }
      }
      const lanBlob = await loopback.wait(Promise.race([sleep(interval + jitter()), new Promise((r) => {
        wakeHold = r;
        if (signalledNow())
          r();
      })]));
      if (lanBlob !== undefined) {
        if (await applyAnswerBlob(lanBlob, "lan") === "done")
          return;
      }
    }
  } catch (e) {
    trace({ event: "exit", reason: "exception", ...errorTag(e) });
  } finally {
    try {
      loopback?.stop();
    } catch {}
    if (heldSessionId !== undefined) {
      try {
        await (deps.clearHoldFn ?? defaultClearHold())(heldSessionId, deps.holdPid ?? process.pid, settleHeldRecord, deps.holdId);
      } catch {}
    }
  }
}
async function approvalsCommand(sub, deps = {}) {
  const path = deps.noHoldPath ?? NO_HOLD_PATH;
  const print = deps.print ?? ((line) => console.log(line));
  if (sub === "off") {
    await atomicWrite(path, "", 384);
    print("Remote approvals are OFF for this computer — Claude Code permission prompts will appear in the terminal as usual (your phone is not asked).");
    return 0;
  }
  if (sub === "on") {
    await unlink6(path).catch(() => {});
    print("Remote approvals are ON for this computer — when a session is on your phone's Live Activity, its permission prompts are sent to the phone to Allow or Deny.");
    return 0;
  }
  print(await flagExists(path) ? "Remote approvals: OFF (paused locally) — permission prompts appear in the terminal. Run `on` to resume." : "Remote approvals: ON — permission prompts for phone-attached sessions are sent to your phone. Run `off` to pause them here.");
  return 0;
}

// src/core/codex-user-input-shape.ts
var ANSWER_MAX2 = 500;
var OPTION_LABEL_WIRE_MAX = 60;
function capLabel(value) {
  const characters = Array.from(value);
  return characters.length <= OPTION_LABEL_WIRE_MAX ? value : `${characters.slice(0, OPTION_LABEL_WIRE_MAX - 1).join("")}…`;
}
function renderableCodexUserInput(toolInput) {
  const rawQuestions = toolInput.questions;
  if (!Array.isArray(rawQuestions) || rawQuestions.length < 1 || rawQuestions.length > 3)
    return;
  const questions = [];
  const ids = [];
  for (const raw of rawQuestions) {
    if (!raw || raw.isSecret === true || typeof raw.question !== "string" || raw.question.length === 0) {
      return;
    }
    if (typeof raw.id !== "string" || raw.id.length === 0)
      return;
    ids.push(raw.id);
    if (!Array.isArray(raw.options) || raw.options.length === 0)
      return;
    const options = [];
    const labels = [];
    for (const candidate of raw.options) {
      const option = candidate;
      if (!option || typeof option.label !== "string" || option.label.length === 0)
        return;
      const label = option.label;
      if (label !== label.trim() || label.length > ANSWER_MAX2)
        return;
      labels.push(label);
      options.push({
        label,
        description: typeof option.description === "string" ? option.description : ""
      });
    }
    if (new Set(labels).size !== labels.length)
      return;
    if (new Set(labels.map(capLabel)).size !== labels.length)
      return;
    questions.push({
      question: raw.question,
      ...typeof raw.header === "string" ? { header: raw.header } : {},
      multiSelect: false,
      options,
      ...raw.isOther === true ? { isOther: true } : {}
    });
  }
  if (new Set(ids).size !== ids.length)
    return;
  return { questions };
}

// src/core/codex-remote-input.ts
var POST_TIMEOUT_MS = 15000;
var ANSWER_MAX3 = 500;
var CODEX_OTHER_LABEL = "None of the above";
var CODEX_NOTE_PREFIX = "user_note: ";
function defaultWriteHold2() {
  return lanRunningUnderTest() ? async () => {} : writeDecisionHold;
}
function defaultClearHold2() {
  return lanRunningUnderTest() ? async (_sessionId, _pid, beforeUnlink) => {
    await beforeUnlink?.();
    return true;
  } : clearDecisionHold;
}
function defaultStampFull() {
  return lanRunningUnderTest() ? async () => {} : stampPermissionDetailFull;
}
function defaultSettleHoldRecord2() {
  return lanRunningUnderTest() ? async () => {} : settleDecisionHoldRecord;
}
function codexAnswersFromPhone(request, positional, other, notes) {
  if (!Array.isArray(positional) || positional.length !== request.questions.length)
    return;
  const otherTexts = extrasArray(other, request.questions.length);
  const noteTexts = extrasArray(notes, request.questions.length);
  if (!otherTexts || !noteTexts || !answerExtrasAccepted(codexAdapter.answerExtras, otherTexts, noteTexts))
    return;
  const mapped = {};
  for (let index = 0;index < request.questions.length; index += 1) {
    const question = request.questions[index];
    if (typeof question?.id !== "string" || question.id.length === 0)
      return;
    const raw = positional[index];
    if (typeof raw !== "string")
      return;
    const answer = raw.trim();
    const typed = otherTexts[index];
    if (typed.length > 0 && !question.isOther)
      return;
    if (!question.options?.length)
      return;
    const note = typed.length > 0 ? [`${CODEX_NOTE_PREFIX}${typed}`] : [];
    if (answer.length === 0 && note.length > 0) {
      mapped[question.id] = [CODEX_OTHER_LABEL, ...note];
      continue;
    }
    if (answer.length === 0 || answer.length > ANSWER_MAX3)
      return;
    const hits = question.options.map((option) => option.label).filter((label) => label === answer || capPermissionWireText(label, PERMISSION_QUESTION_LABEL_MAX) === answer);
    const unique = Array.from(new Set(hits));
    if (unique.length !== 1)
      return;
    mapped[question.id] = [unique[0], ...note];
  }
  if (Object.keys(mapped).length !== request.questions.length)
    return;
  return mapped;
}
function baseBlob(request, record, config, now) {
  const preview = requestUserInputDetail({ questions: request.questions });
  const branch = sessionBranch(record);
  return {
    status: "needsAttention",
    title: typeof record.title === "string" ? record.title : "",
    machine: config.machineName ?? (typeof record.machine === "string" && record.machine.length > 0 ? record.machine : hostname().replace(/\.local$/, "")),
    label: typeof record.label === "string" && record.label.length > 0 ? record.label : "session",
    ...preview ? { detail: preview } : {},
    agent: "codex",
    ...typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {},
    ...typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {},
    at: Math.floor(now / 1000),
    ...typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {},
    ...branch ? { branch } : {},
    ...sidField(request.identity.threadId)
  };
}
function requestSignal(ms, signal) {
  const deadline = AbortSignal.timeout(ms);
  const any = AbortSignal.any;
  if (typeof any === "function")
    return any.call(AbortSignal, [signal, deadline]);
  const controller = new AbortController;
  const abort = () => controller.abort();
  if (signal.aborted || deadline.aborted)
    controller.abort();
  else {
    signal.addEventListener("abort", abort, { once: true });
    deadline.addEventListener("abort", abort, { once: true });
  }
  return controller.signal;
}
function abortableSleep(ms, signal, sleep) {
  if (signal.aborted)
    return Promise.resolve();
  return new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (done)
        return;
      done = true;
      signal.removeEventListener("abort", finish);
      resolve();
    };
    signal.addEventListener("abort", finish, { once: true });
    sleep(ms).then(finish, finish);
  });
}
function report(deps, error, fallback) {
  try {
    deps.onError?.(error instanceof Error ? error : new Error(`${fallback}: ${String(error)}`));
  } catch {}
}
async function parseJson(response) {
  try {
    return await response.json();
  } catch {
    return;
  }
}
async function resolveOnRelay(config, requestId, fetchFn = fetch) {
  try {
    await fetchFn(`${config.url}/v1/cc/decision/resolve`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-cc-pairing": config.pairingId,
        "x-cc-auth": config.pcSecret,
        "x-cc-version": PLUGIN_VERSION
      },
      body: JSON.stringify({ requestId }),
      signal: AbortSignal.timeout(POST_TIMEOUT_MS)
    });
  } catch {}
}
async function runRemoteInput(request, requestId, signal, deps, onHoldCreated) {
  let holdCreated = false;
  let heldSessionId;
  let resumed = false;
  let settleHeldRecord;
  try {
    const toolInput = renderableCodexUserInput({ questions: request.questions });
    if (!toolInput)
      return "unsupported";
    const record = await (deps.readRecordFn ?? readRecord)(request.identity.threadId);
    if (!record || agentKindOf(record.agent) !== "codex")
      return "unsupported";
    if (signal.aborted)
      return "resolved-elsewhere";
    const questions = buildPermissionQuestions(toolInput);
    if (questions.length !== request.questions.length)
      return "unsupported";
    const now = (deps.now ?? Date.now)();
    const fallback = baseBlob(request, record, deps.config, now);
    const { detail: _fallbackDetail, ...promptBase } = fallback;
    const permissionBase = {
      ...promptBase,
      status: "decisionPending",
      permissionSummary: buildPermissionSummary("AskUserQuestion", toolInput),
      permissionRequestId: requestId,
      permissionToolName: "request_user_input"
    };
    const questionsFull = buildPermissionQuestions(toolInput, false);
    const fitted = fitPermissionDetail(permissionBase, "", BLOB_FIT_CHARS, questions, {}, questionsFull);
    if (!fitted.questions || fitted.questions.length !== request.questions.length)
      return "unsupported";
    const promptFrame = permissionFrame(permissionBase, "", 0, fitted.questions, {}, fitted.questionsTruncated === true);
    const questionsFullTextValue = questionsFullText(questionsFull, fitted.questionsTruncated);
    const [blob, fallbackBlob, approvals] = await Promise.all([
      encryptBlob(deps.config.e2eKey, promptFrame),
      encryptBlob(deps.config.e2eKey, fallback),
      (deps.localApprovalsStateFn ?? localApprovalsState)()
    ]);
    if (approvals === "off" || await isFreeMode())
      return "unsupported";
    if (signal.aborted)
      return "resolved-elsewhere";
    const fetchFn = deps.fetchFn ?? fetch;
    const threadId = request.identity.threadId;
    if (permissionFullChanged(record, permissionFullPatch(undefined, questionsFullTextValue, requestId))) {
      try {
        await (deps.stampFullFn ?? defaultStampFull())(threadId, undefined, questionsFullTextValue, requestId);
      } catch {}
    }
    postFullText(deps.config, threadId, "permission-questions", questionsFullTextValue, fetchFn, undefined, requestId);
    const headers = {
      "x-cc-pairing": deps.config.pairingId,
      "x-cc-auth": deps.config.pcSecret,
      "x-cc-version": PLUGIN_VERSION
    };
    const sleep = deps.sleep ?? ((ms) => new Promise((resolve) => {
      const timer = setTimeout(resolve, ms);
      timer.unref?.();
    }));
    let attentionStalled = false;
    const stalledPatch = async (at) => {
      let stalledBlob = fallbackBlob;
      try {
        stalledBlob = await encryptBlob(deps.config.e2eKey, { ...fallback, reconnecting: Math.floor(at / 1000) });
      } catch {}
      return { ts: at, blob: stalledBlob, attentionStalledAt: at };
    };
    const markAttentionStalled = async () => {
      const at = (deps.now ?? Date.now)();
      try {
        await (deps.settleHoldRecordFn ?? defaultSettleHoldRecord2())(request.identity.threadId, await stalledPatch(at));
      } catch {}
    };
    let response;
    for (let attempt = 1;attempt <= POST_MAX_ATTEMPTS && !signal.aborted; attempt += 1) {
      try {
        response = await fetchFn(`${deps.config.url}/v1/cc/decision`, {
          method: "POST",
          headers: { "content-type": "application/json", ...headers, "x-cc-approvals": approvals },
          body: JSON.stringify({
            v: 2,
            sessionId: request.identity.threadId,
            requestId,
            op: "update",
            prio: 1,
            ts: now,
            attentionKind: "userInput",
            blob,
            fallbackBlob,
            ...typeof record.sessionStartedAt === "number" && Number.isFinite(record.sessionStartedAt) ? { startedAt: record.sessionStartedAt } : {}
          }),
          signal: requestSignal(POST_TIMEOUT_MS, signal)
        });
        break;
      } catch {
        if (attempt < POST_MAX_ATTEMPTS && !signal.aborted) {
          await abortableSleep(POST_RETRY_PAUSE_MS, signal, sleep);
        }
      }
    }
    if (!response) {
      await resolveOnRelay(deps.config, requestId, fetchFn);
      if (!signal.aborted)
        await markAttentionStalled();
      return signal.aborted ? "resolved-elsewhere" : "transport-error";
    }
    await applyTierFromResponse(response);
    if (!response.ok) {
      return signal.aborted ? "resolved-elsewhere" : "transport-error";
    }
    const created = await parseJson(response);
    if (!created) {
      report(deps, new Error("Unparseable relay response to the decision hold POST"), "Relay POST");
      await resolveOnRelay(deps.config, requestId, fetchFn);
      return signal.aborted ? "resolved-elsewhere" : "transport-error";
    }
    if (created.hold !== true)
      return signal.aborted ? "resolved-elsewhere" : "not-held";
    holdCreated = true;
    const holdPid = deps.holdPid ?? process.pid;
    await (deps.writeHoldFn ?? defaultWriteHold2())(request.identity.threadId, { blob, at: now, pid: holdPid });
    heldSessionId = request.identity.threadId;
    settleHeldRecord = async () => {
      const settledAt = (deps.now ?? Date.now)();
      const unblocked = resumed || signal.aborted;
      const patch = unblocked ? {
        ts: settledAt,
        lastEvent: "working",
        op: "update",
        prio: 0,
        sentDone: false,
        attentionKind: undefined,
        attentionStalledAt: undefined,
        blob: await encryptBlob(deps.config.e2eKey, {
          ...promptBase,
          status: "working",
          at: Math.floor(settledAt / 1000)
        }),
        updatePending: true
      } : attentionStalled ? await stalledPatch(settledAt) : { ts: settledAt, blob: fallbackBlob, attentionStalledAt: undefined };
      await (deps.settleHoldRecordFn ?? defaultSettleHoldRecord2())(request.identity.threadId, patch, unblocked ? now : undefined);
    };
    onHoldCreated(true);
    if (signal.aborted)
      return "resolved-elsewhere";
    const reportUndelivered = async (action, outcome) => {
      report(deps, new Error(`Codex ${action} was not delivered to app-server (${outcome})`), "Codex remote input delivery");
      await resolveOnRelay(deps.config, requestId, fetchFn);
    };
    const applyAnswerBlob = async (answerBlob) => {
      const reject = (why, result) => {
        report(deps, new Error(`Codex phone answer rejected (${why})`), "Codex remote input answer");
        return result;
      };
      let answer;
      try {
        answer = await decryptBlob(deps.config.e2eKey, answerBlob);
      } catch {
        return reject("undecryptable", "transport-error");
      }
      if (answer.requestId !== requestId)
        return reject("request-id mismatch", "unsupported");
      if (answer.decision === "deny") {
        const result = await deps.interruptAppServer();
        if (result === "sent" || result === "already-sent") {
          resumed = true;
          return "denied";
        }
        await reportUndelivered("deny", result);
        return "transport-error";
      }
      if (answer.decision !== "answer")
        return reject("unknown decision", "unsupported");
      const mapped = codexAnswersFromPhone(request, answer.answers, answer.other, answer.notes);
      if (!mapped)
        return reject("unmappable to the app-server questions", "unsupported");
      const result = await deps.answerAppServer(mapped);
      if (result === "sent" || result === "already-sent") {
        resumed = true;
        return "answered";
      }
      await reportUndelivered("answer", result);
      return "transport-error";
    };
    const answers = deps.answerStore ?? lanAnswerStore;
    const clock = deps.now ?? Date.now;
    const localAnswer = () => answers.peek(requestId, clock())?.answerBlob;
    let misses = 0;
    let definitiveFailures = 0;
    let polls = 0;
    const pollBudget = deps.pollBudget ?? createPollBudget();
    while (!signal.aborted) {
      const local = localAnswer();
      if (local)
        return await applyAnswerBlob(local);
      polls += 1;
      const budgetMs = pollBudget.next(polls);
      const startedAt = clock();
      try {
        const response = await fetchFn(`${deps.config.url}/v1/cc/decision/${requestId}`, {
          headers,
          signal: requestSignal(budgetMs, signal)
        });
        const data = response.ok ? await parseJson(response) : undefined;
        pollBudget.observe(clock() - startedAt);
        if (!data) {
          misses += 1;
          if (response.ok)
            report(deps, new Error("Unparseable relay poll response"), "Relay poll");
          if (!response.ok && DEFINITIVE_POLL_STATUSES.has(response.status)) {
            definitiveFailures += 1;
            if (definitiveFailures >= MAX_DEFINITIVE_POLL_FAILURES)
              return "transport-error";
          } else {
            definitiveFailures = 0;
          }
        } else {
          misses = 0;
          definitiveFailures = 0;
          if (data.status === "answered" && typeof data.answerBlob === "string") {
            return await applyAnswerBlob(data.answerBlob);
          } else if (data.status === "expired" || data.status === "superseded") {
            const raced = localAnswer();
            if (raced)
              return await applyAnswerBlob(raced);
            return data.status === "expired" ? "expired" : "superseded";
          }
        }
      } catch {
        misses += 1;
        definitiveFailures = 0;
      }
      if (misses >= MAX_CONSECUTIVE_MISSES) {
        attentionStalled = true;
        return "transport-error";
      }
      const waiter = answers.waiter(requestId, clock());
      try {
        await Promise.race([abortableSleep(deps.pollIntervalMs ?? POLL_INTERVAL_MS, signal, sleep), waiter.promise]);
      } finally {
        waiter.cancel();
      }
    }
    return "resolved-elsewhere";
  } catch (error) {
    report(deps, error, "Codex remote input failed");
    if (holdCreated)
      await resolveOnRelay(deps.config, requestId, deps.fetchFn ?? fetch);
    return signal.aborted ? "resolved-elsewhere" : "transport-error";
  } finally {
    if (heldSessionId !== undefined) {
      try {
        await (deps.clearHoldFn ?? defaultClearHold2())(heldSessionId, deps.holdPid ?? process.pid, settleHeldRecord);
      } catch {}
    }
    if (!holdCreated)
      onHoldCreated(false);
  }
}
function startCodexRemoteInput(request, deps) {
  const requestId = (deps.randomUUID ?? (() => crypto.randomUUID()))();
  const controller = new AbortController;
  const fetchFn = deps.fetchFn ?? fetch;
  let settleHold;
  const holdCreated = new Promise((resolve) => {
    settleHold = resolve;
  });
  let resolvePromise;
  const completion = runRemoteInput(request, requestId, controller.signal, deps, settleHold).catch((error) => {
    report(deps, error, "Codex remote input failed");
    return "transport-error";
  });
  return {
    requestId,
    completion,
    async resolvedElsewhere() {
      if (resolvePromise)
        return resolvePromise;
      controller.abort();
      resolvePromise = (async () => {
        if (await holdCreated)
          await resolveOnRelay(deps.config, requestId, fetchFn);
      })();
      await resolvePromise;
    }
  };
}

// src/core/codex-remote-input-bridge.ts
var LOADED_PAGE_SIZE = 100;
var RECONNECT_DELAY_MS = scaled(5000, timeScale());
function requestKey(request) {
  const identity = request.identity;
  return JSON.stringify([
    identity.connectionEpoch,
    typeof identity.requestId,
    identity.requestId,
    identity.threadId,
    identity.turnId,
    identity.itemId
  ]);
}

class CodexRemoteInputBridge {
  config;
  client;
  startRemoteInputFn;
  onError;
  subscribedThreads = new Set;
  pendingRequests = new Set;
  resolvedWhilePending = new Set;
  handles = new Map;
  pendingRetirements = new Set;
  refreshPromise;
  stopping = false;
  constructor(config, options = {}) {
    this.config = config;
    this.startRemoteInputFn = options.startRemoteInputFn ?? startCodexRemoteInput;
    this.onError = options.onError;
    const callbacks = {
      onUserInputRequest: (request) => this.onRequest(request),
      onUserInputResolved: (request, resolution) => this.onResolved(request, resolution),
      onStateChange: (state) => this.onStateChange(state)
    };
    this.client = options.createClient?.(callbacks) ?? new CodexAppServerClient({
      transportFactory: () => new CodexProxyTransport,
      clientVersion: PLUGIN_VERSION,
      reconnectDelayMs: RECONNECT_DELAY_MS,
      ...callbacks,
      onError: (error) => this.reportError(error)
    });
  }
  reportError(error, fallback = "Codex remote input bridge error") {
    try {
      this.onError?.(error instanceof Error ? error : new Error(`${fallback}: ${String(error)}`));
    } catch {}
  }
  async start() {
    this.stopping = false;
    const connected = await this.client.start();
    if (connected)
      await this.refreshSubscriptions();
    return connected;
  }
  refreshSubscriptions() {
    if (this.client.state !== "ready" || this.stopping)
      return Promise.resolve();
    if (this.refreshPromise)
      return this.refreshPromise;
    this.refreshPromise = this.refreshLoadedThreads().finally(() => {
      this.refreshPromise = undefined;
    });
    return this.refreshPromise;
  }
  async readThreadWaitState(threadId) {
    if (this.client.state !== "ready" || this.stopping)
      return "unavailable";
    try {
      const status = await this.client.readThreadStatus(threadId);
      if (status.type === "idle")
        return "notWaitingOnUserInput";
      if (status.type === "active") {
        return status.activeFlags.includes("waitingOnUserInput") ? "waitingOnUserInput" : "notWaitingOnUserInput";
      }
      return "unavailable";
    } catch {
      return "unavailable";
    }
  }
  async interruptTurn(threadId, turnId) {
    if (this.client.state !== "ready" || this.stopping)
      return "unavailable";
    return this.client.interruptTurn(threadId, turnId);
  }
  retire(handle, fallback) {
    const retirement = handle.resolvedElsewhere().catch((error) => this.reportError(error, fallback));
    this.pendingRetirements.add(retirement);
    retirement.then(() => {
      this.pendingRetirements.delete(retirement);
    }).catch(() => {
      return;
    });
  }
  async stop() {
    if (this.stopping)
      return;
    this.stopping = true;
    const handles = [...this.handles.values()];
    await this.client.stop();
    for (const handle of this.handles.values())
      handles.push(handle);
    this.handles.clear();
    for (const handle of new Set(handles))
      this.retire(handle, "Failed to retire a Codex phone card");
    await Promise.allSettled([...this.pendingRetirements]);
    this.subscribedThreads.clear();
  }
  async refreshLoadedThreads() {
    let cursor = null;
    do {
      if (this.client.state !== "ready" || this.stopping)
        return;
      let page;
      try {
        page = await this.client.listLoadedThreads({ cursor, limit: LOADED_PAGE_SIZE });
      } catch {
        return;
      }
      for (const threadId of page.data) {
        if (this.client.state !== "ready" || this.stopping)
          return;
        if (this.subscribedThreads.has(threadId))
          continue;
        try {
          await this.client.resumeThread(threadId);
          this.subscribedThreads.add(threadId);
        } catch {}
      }
      cursor = page.nextCursor;
    } while (cursor !== null);
  }
  onRequest(request) {
    if (this.stopping)
      return;
    const key = requestKey(request);
    if (this.handles.has(key) || this.pendingRequests.has(key))
      return;
    this.pendingRequests.add(key);
    this.routeRequest(request, key);
  }
  async routeRequest(request, key) {
    try {
      if (this.stopping || this.handles.has(key) || this.resolvedWhilePending.delete(key))
        return;
      const handle = this.startRemoteInputFn(request, {
        config: this.config,
        answerAppServer: (answers) => this.client.answerUserInput(request.identity, answers),
        interruptAppServer: () => this.client.interruptUserInput(request.identity),
        onError: (error) => this.reportError(error)
      });
      this.handles.set(key, handle);
      handle.completion.then(() => {
        return;
      }, (error) => this.reportError(error, "Codex remote input failed")).then(() => {
        if (this.handles.get(key) === handle)
          this.handles.delete(key);
      }).catch(() => {
        return;
      });
    } catch (error) {
      this.reportError(error, "Failed to arbitrate Codex remote input");
    } finally {
      this.pendingRequests.delete(key);
      this.resolvedWhilePending.delete(key);
    }
  }
  onResolved(request, resolution) {
    const key = requestKey(request);
    const handle = this.handles.get(key);
    if (!handle) {
      if (this.pendingRequests.has(key))
        this.resolvedWhilePending.add(key);
      return;
    }
    this.handles.delete(key);
    if (resolution !== "response-sent" && resolution !== "interrupt-sent") {
      this.retire(handle, "Failed to retire a Codex phone card");
    }
  }
  onStateChange(state) {
    if (state === "ready") {
      this.subscribedThreads.clear();
      this.refreshSubscriptions().catch((error) => this.reportError(error, "Failed to refresh Codex thread subscriptions"));
    } else if (state === "disconnected" || state === "stopped") {
      this.subscribedThreads.clear();
    }
  }
}

// src/core/activity.ts
import { createHash as createHash3, randomUUID } from "node:crypto";
import { copyFileSync as copyFileSync2, createReadStream, existsSync as existsSync6, mkdtempSync as mkdtempSync2, rmSync as rmSync3 } from "node:fs";
import { lstat as lstat2, readdir as readdir10, readFile as readFile10, realpath as realpath2, stat as stat7 } from "node:fs/promises";
import { pipeline } from "node:stream";
import { tmpdir as tmpdir2 } from "node:os";
import { dirname as dirname2, join as join4 } from "node:path";
import * as zlib from "node:zlib";

// src/core/activity-antigravity.ts
import { readdir as readdir9, stat as stat6 } from "node:fs/promises";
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
    const names = await readdir9(dir).catch(() => []);
    for (const name of names) {
      const uuid = name.match(UUID_DB)?.[1];
      if (!uuid)
        continue;
      const path = `${dir}/${name}`;
      seen.add(path);
      try {
        const st = await stat6(path);
        const wal = await stat6(`${path}-wal`).catch(() => null);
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
  const have = (await readFile10(path, "utf8").catch(() => "")).trim();
  if (UUID_SHAPE.test(have))
    return have;
  const mid = randomUUID();
  await atomicWrite(path, mid, 384);
  return mid;
}
var macZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
var emptyState = () => ({ lastUpload: 0, lastHash: "", lastPairing: "", lastVersion: "", tz: macZone(), rows: new Map });
var h12 = (s) => createHash3("sha1").update(s).digest("base64").slice(0, 12);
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
  const st = await stat7(path);
  const prev = cursor[path];
  const same = prev && prev.ino === st.ino && st.size >= prev.offset;
  const entry = same ? prev : { ino: st.ino, offset: 0, ...prev?.cx ? { cx: { sid: prev.cx.sid } } : {} };
  if (path.endsWith(".zst")) {
    if (same && prev.offset === st.size)
      return 0;
    const text = zlib.zstdDecompressSync(await readFile10(path)).toString("utf8");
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
    const names = await readdir10(dir, { recursive: true });
    return names.filter(match).map((n) => `${dir}/${n}`);
  } catch {
    return [];
  }
}
async function openReadOnly(path) {
  if (!existsSync6(path))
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
  const wal = existsSync6(`${path}-wal`);
  for (const opt of wal ? ["mode=ro"] : ["mode=ro", "immutable=1"]) {
    try {
      return wrap(isBun ? new mod.Database(`file:${path}?${opt}`, { readonly: true }) : new mod.DatabaseSync(new URL(`file://${path}?${opt}`), { readOnly: true }));
    } catch {}
  }
  if (!wal)
    return null;
  let tmp = "";
  const drop = () => rmSync3(tmp, { recursive: true, force: true });
  try {
    tmp = mkdtempSync2(join4(tmpdir2(), "nomo-ro-"));
    const copy = join4(tmp, "db.sqlite");
    copyFileSync2(path, copy);
    copyFileSync2(`${path}-wal`, `${copy}-wal`);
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
  const isDir = async (path) => (await lstat2(path).catch(() => null))?.isDirectory() === true;
  const walk = async (dir, depth) => {
    if (depth > 0 && await isDir(`${dir}/.claude/projects`) && await isDir(`${dir}/.claude`)) {
      found.push(`${dir}/.claude/projects`);
      return;
    }
    if (depth === AGENT_MODE_DEPTH)
      return;
    let entries;
    try {
      entries = await readdir10(dir, { withFileTypes: true });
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
  const present = await Promise.all(unique.map((d) => stat7(d).then(() => true, () => false)));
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
        const rp = await realpath2(f);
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
      if (existsSync6(base) || hasZstd && existsSync6(`${base}.zst`))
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
  return createHash3("sha1").update(JSON.stringify(payload.days)).digest("hex");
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
  const state = parseState(await readFile10(daysPath, "utf8").catch(() => ""));
  let cursor = {};
  try {
    cursor = JSON.parse(await readFile10(cursorPath, "utf8")) ?? {};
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

// src/core/presence.ts
import { readdir as readdir11, readFile as readFile11 } from "node:fs/promises";
var PRESENCE_EVERY_MS = scaled(60000, timeScale());
var PRESENCE_CHECK_MS = scaled(5000, timeScale());
var PRESENCE_MIN_GAP_MS = scaled(27000, timeScale());
var MAX_CODING = 8;
function buildPresence(records) {
  const coding = new Set;
  let waiting = false;
  for (const r of records) {
    if (r.op === "done" || r.op === "end")
      continue;
    if (r.lastEvent !== "working" && r.lastEvent !== "needsAttention")
      continue;
    coding.add(agentKindOf(r.agent));
    if (r.lastEvent === "needsAttention")
      waiting = true;
  }
  return { coding: [...coding].slice(0, MAX_CODING), waiting };
}
function presenceVersion(records, now) {
  const best = new Map;
  for (const r of records) {
    const v = r.pluginVersion;
    if (typeof v !== "string" || v.length === 0)
      continue;
    const agent = agentKindOf(r.agent);
    const held = best.get(agent);
    if (held === undefined || watchdogVersionOutranks(v, held))
      best.set(agent, v);
  }
  const agents = [...best.keys()].sort();
  if (agents.length === 0)
    return;
  const agent = agents[Math.floor(now / PRESENCE_EVERY_MS) % agents.length];
  return { agent, pluginVersion: best.get(agent) };
}
var versionKeysRefusedUntil = 0;
var PRESENCE_VERSION_REPROBE_MS = 6 * 60 * 60000;
async function readRecords(dir) {
  const files = await readdir11(dir).catch(() => []);
  const out = [];
  for (const f of files) {
    if (!f.endsWith(".json"))
      continue;
    try {
      out.push(JSON.parse(await readFile11(`${dir}/${f}`, "utf8")));
    } catch {}
  }
  return out;
}
function isGoneResponse(status, text) {
  if (status === 410)
    return true;
  if (status !== 404)
    return false;
  try {
    return JSON.parse(text).error === "not found";
  } catch {
    return false;
  }
}
async function sendPresence(config, fetchFn = fetch, paths = {}, presence, version, now = Date.now) {
  const freeModePath = paths.freeModePath ?? FREE_MODE_PATH;
  try {
    const p = presence ?? buildPresence(await readRecords(paths.sessionsDir ?? SESSIONS_DIR));
    const post = (withVersion) => fetchFn(`${config.url}/v1/cc/presence`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-cc-pairing": config.pairingId,
        "x-cc-auth": config.pcSecret,
        "x-cc-version": PLUGIN_VERSION
      },
      body: JSON.stringify({
        coding: p.coding,
        waiting: p.waiting,
        ...withVersion && version ? { agent: version.agent, pluginVersion: version.pluginVersion } : {}
      }),
      signal: AbortSignal.timeout(5000)
    });
    const tryVersion = version !== undefined && now() >= versionKeysRefusedUntil;
    let res = await post(tryVersion);
    if (tryVersion && res.status === 400) {
      versionKeysRefusedUntil = now() + PRESENCE_VERSION_REPROBE_MS;
      res = await post(false);
    }
    const text = await res.text().catch(() => "");
    let tier;
    if (res.ok) {
      try {
        tier = JSON.parse(text).tier;
      } catch {}
    } else if (isNotProResponse(res.status, text)) {
      tier = "free";
    } else if (isGoneResponse(res.status, text)) {
      return "gone";
    }
    if (tier === "free") {
      await markFreeMode(freeModePath);
      return "free";
    }
    if (tier === "pro") {
      await clearFreeMode(freeModePath);
      return "pro";
    }
    return null;
  } catch {
    return null;
  }
}
function presenceDue(key, sentKey, lastAttemptAt, now) {
  return now - lastAttemptAt >= (key === sentKey ? PRESENCE_EVERY_MS : PRESENCE_MIN_GAP_MS);
}
var EMPTY_KEY = JSON.stringify({ coding: [], waiting: false });
function startPresenceLoop(deps = {}) {
  const load = deps.load ?? loadConfig;
  const read = deps.read ?? (() => readRecords(SESSIONS_DIR));
  const send = deps.send ?? ((config, p, v) => sendPresence(config, fetch, {}, p, v));
  const now = deps.now ?? Date.now;
  let sentKey = null;
  let lastAttemptAt = -Infinity;
  let busy = null;
  const attempt = async (config, p, key, v) => {
    lastAttemptAt = now();
    const result = await send(config, p, v);
    if (result === "pro" || result === "free")
      sentKey = key;
    else if (result === "gone")
      sentKey = null;
    await deps.onResult?.(result, config.pairingId);
  };
  const tick = () => {
    if (busy)
      return;
    busy = (async () => {
      const records = await read();
      const p = buildPresence(records);
      const key = JSON.stringify(p);
      if (!presenceDue(key, sentKey, lastAttemptAt, now()))
        return;
      const config = await load();
      if (config)
        await attempt(config, p, key, presenceVersion(records, now()));
    })().catch(() => {}).finally(() => {
      busy = null;
    });
  };
  const unschedule = deps.schedule?.(tick) ?? (() => {
    const timer = setInterval(tick, PRESENCE_CHECK_MS);
    timer.unref?.();
    return () => clearInterval(timer);
  })();
  tick();
  return async (shouldClear = () => false) => {
    unschedule();
    await busy;
    if (sentKey === null || sentKey === EMPTY_KEY)
      return;
    try {
      const config = await load();
      if (config && shouldClear())
        await attempt(config, { coding: [], waiting: false }, EMPTY_KEY);
    } catch {}
  };
}

// src/core/courier.ts
import { watch as watch2 } from "node:fs";
import { mkdir as mkdir4, readdir as readdir13, readFile as readFile13, rename as rename4, stat as stat8, unlink as unlink8 } from "node:fs/promises";
import { basename as basename8, dirname as dirname3, join as join5 } from "node:path";

// src/core/session-lock.ts
import { createHash as createHash4, randomBytes as randomBytes2 } from "node:crypto";
import { constants as fsConstants3 } from "node:fs";
import { link as link2, lstat as lstat3, mkdir as mkdir3, open as open3, readdir as readdir12, readFile as readFile12, rename as rename3, unlink as unlink7, writeFile as writeFile2 } from "node:fs/promises";
var LOCK_NAME = /^[0-9a-f]{24}\.lock$/;
var LEFTOVER_NAME = /^[0-9a-f]{24}\.lock\.\d+\.[0-9a-f]{16}(?:\.tmp|\.\d+\.broken)$/;
var READ_NO_FOLLOW = fsConstants3.O_RDONLY | (fsConstants3.O_NOFOLLOW ?? 0) | (fsConstants3.O_NONBLOCK ?? 0);
function sessionLockPath(lockDir, sessionId) {
  return `${lockDir}/${createHash4("sha1").update(sessionId).digest("hex").slice(0, 24)}.lock`;
}
async function readLock(path) {
  let fh;
  try {
    fh = await open3(path, READ_NO_FOLLOW);
    const st = await fh.stat();
    if (!st.isFile() || st.size > 256)
      return;
    const text = await fh.readFile("utf8");
    const { mtimeMs } = st;
    const [pid, token] = text.trim().split(/\s+/);
    return { text, pid: Number(pid), token: token ?? "", ageMs: Date.now() - mtimeMs };
  } catch {
    return;
  } finally {
    await fh?.close().catch(() => {});
  }
}
async function breakLock(path, judged, breaker) {
  const moved = `${path}.${process.pid}.${breaker}.broken`;
  try {
    await rename3(path, moved);
  } catch {
    return;
  }
  if (await readFile12(moved, "utf8").catch(() => judged) !== judged)
    await link2(moved, path).catch(() => {});
  await unlink7(moved).catch(() => {});
}
function createSessionLocks(lockDir, deps) {
  const token = randomBytes2(8).toString("hex");
  const held = new Set;
  let unavailableTraced = false;
  let foreign = new Set;
  let breaks = 0;
  const queues = new Map;
  function oneAtATime(sessionId, job) {
    const run = (queues.get(sessionId) ?? Promise.resolve()).then(job, job);
    const tail = run.catch(() => {});
    queues.set(sessionId, tail);
    tail.then(() => {
      if (queues.get(sessionId) === tail)
        queues.delete(sessionId);
    });
    return run;
  }
  const lockLive = (l) => Number.isFinite(l.pid) && l.pid > 0 && pidAlive(l.pid) && l.ageMs < LOCK_STALE_MS;
  async function refresh(path) {
    let fh;
    try {
      fh = await open3(path, READ_NO_FOLLOW);
      if ((await fh.readFile("utf8")).trim().split(/\s+/)[1] !== token)
        return false;
      const now = new Date;
      await fh.utimes(now, now);
      return true;
    } catch {
      return false;
    } finally {
      await fh?.close().catch(() => {});
    }
  }
  async function acquireNow(sessionId) {
    const path = sessionLockPath(lockDir, sessionId);
    if (held.has(sessionId)) {
      if (await refresh(path))
        return true;
      held.delete(sessionId);
    }
    await mkdir3(lockDir, { recursive: true, mode: 448 }).catch(() => {});
    for (let attempt = 0;attempt < 3; attempt++) {
      const tmp = `${path}.${process.pid}.${token}.tmp`;
      try {
        await writeFile2(tmp, `${process.pid} ${token}`, { mode: 384 });
        await link2(tmp, path);
        held.add(sessionId);
        foreign.delete(path);
        return true;
      } catch (e) {
        const code = e?.code;
        if (code !== "EEXIST") {
          if (!unavailableTraced) {
            unavailableTraced = true;
            deps.trace({ event: "outbox-lock-unavailable", code });
          }
          return true;
        }
        const lock = await readLock(path);
        if (lock?.token === token && await refresh(path)) {
          held.add(sessionId);
          return true;
        }
        if (lock && lockLive(lock)) {
          foreign.add(path);
          return false;
        }
        if (lock)
          await breakLock(path, lock.text, `${token}.${breaks++}`);
      } finally {
        await unlink7(tmp).catch(() => {});
      }
    }
    return false;
  }
  async function releaseNow(sessionId) {
    if (!held.delete(sessionId))
      return;
    const path = sessionLockPath(lockDir, sessionId);
    if ((await readLock(path))?.token === token)
      await unlink7(path).catch(() => {});
  }
  async function survey() {
    let names;
    try {
      names = await readdir12(lockDir);
    } catch {
      foreign = new Set;
      return;
    }
    const live = new Set;
    for (const name of names) {
      const path = `${lockDir}/${name}`;
      if (LOCK_NAME.test(name)) {
        const lock = await readLock(path);
        if (!lock || lock.token === token)
          continue;
        if (lockLive(lock))
          live.add(path);
        else
          await breakLock(path, lock.text, `${token}.${breaks++}`);
      } else if (LEFTOVER_NAME.test(name)) {
        const st = await lstat3(path).catch(() => {
          return;
        });
        if (st && Date.now() - st.mtimeMs > OUTBOX_TMP_MAX_MS)
          await unlink7(path).catch(() => {});
      }
    }
    foreign = live;
  }
  return {
    survey,
    acquire: (sessionId) => oneAtATime(sessionId, () => acquireNow(sessionId)),
    release: (sessionId) => oneAtATime(sessionId, () => releaseNow(sessionId)),
    heldByOther: (sessionId) => !held.has(sessionId) && foreign.has(sessionLockPath(lockDir, sessionId))
  };
}

// src/core/courier.ts
var KNOWN_FALLBACKS = new Set(FALLBACK_REASONS);
function isImportant(f) {
  return f.op !== "update" || f.prio === 1;
}
var tsOf = (e) => e.frame.body.ts;
function compareKey(a, b) {
  return a.ts - b.ts || a.writtenAt - b.writtenAt || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
}
var keyOf = (e) => ({ ts: tsOf(e), writtenAt: e.writtenAt, name: e.name });
function mayStart(next, flying, retryAllowed) {
  if (next.held && !retryAllowed)
    return false;
  if (flying.length === 0)
    return true;
  const hardEnd = next.frame.op === "end" && typeof next.frame.body.blob !== "string";
  return isImportant(next.frame) && !hardEnd && !flying.some((f) => f.important);
}
function planOutbox(input) {
  const { now } = input;
  const drop = [];
  const bySession = new Map;
  for (const entry of input.entries) {
    const age = now - entry.writtenAt;
    if (!entry.frame) {
      if (entry.malformed)
        drop.push({ entry, reason: "malformed" });
      else if (age > OUTBOX_UNKNOWN_MAX_MS)
        drop.push({ entry, reason: "unknown" });
      continue;
    }
    if (input.pairingId === null) {
      drop.push({ entry, reason: "unpaired" });
      continue;
    }
    if (entry.frame.pairingId !== input.pairingId) {
      drop.push({ entry, reason: "pairing" });
      continue;
    }
    if (age > (entry.held ? OUTBOX_HELD_END_MAX_MS : OUTBOX_EXPIRE_MS)) {
      drop.push({ entry, reason: "expired" });
      continue;
    }
    const list = bySession.get(entry.frame.sessionId) ?? [];
    list.push(entry);
    bySession.set(entry.frame.sessionId, list);
  }
  const flightBySession = new Map;
  for (const f of input.inFlight) {
    const list = flightBySession.get(f.sessionId) ?? [];
    list.push(f);
    flightBySession.set(f.sessionId, list);
  }
  const send = [];
  const waiting = new Map;
  for (const [sessionId, list] of bySession) {
    list.sort((a, b) => compareKey(keyOf(a), keyOf(b)));
    const flying = flightBySession.get(sessionId) ?? [];
    const keys = [...list.map(keyOf), ...flying];
    const newerExists = (e) => {
      const k = keyOf(e);
      return keys.some((o) => compareKey(o, k) > 0);
    };
    const kept = [];
    for (const e of list) {
      if (e.held && newerExists(e)) {
        drop.push({ entry: e, reason: "superseded" });
        continue;
      }
      if (!isImportant(e.frame) && newerExists(e)) {
        drop.push({ entry: e, reason: "merged" });
        continue;
      }
      kept.push(e);
    }
    const plain = kept.filter((e) => !e.held).length;
    const next = kept[0];
    const go = next !== undefined && mayStart(next, flying, input.retryAllowed);
    if (go)
      send.push(next);
    const left = plain - (go && !next.held ? 1 : 0);
    if (left > 0)
      waiting.set(sessionId, left);
  }
  send.sort((a, b) => Number(isImportant(b.frame)) - Number(isImportant(a.frame)) || a.writtenAt - b.writtenAt);
  return { send, drop, waiting };
}
var SAMPLE_CAP = 2000;
function freshStats() {
  return { seen: 0, sent: 0, failed: 0, merged: 0, dropped: {}, waits: [], uploads: [] };
}
function pct(xs, p) {
  if (xs.length === 0)
    return;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(p * (s.length - 1) + 0.5))];
}
function createCourier(deps = {}) {
  const paths = outboxPaths(deps);
  const clock = deps.now ?? Date.now;
  const loadConfig = deps.loadConfig ?? (async () => {
    let raw;
    try {
      raw = await readFile13(paths.config, "utf8");
    } catch (e) {
      return e?.code === "ENOENT" ? null : "unknown";
    }
    return parseConfig(raw) ?? "unknown";
  });
  const heldRetryGapMs = deps.heldRetryGapMs ?? HELD_RETRY_GAP_MS;
  const heldAttemptAt = new Map;
  const retryAllowed = deps.retryAllowed ?? (() => true);
  const noteRetry = deps.noteRetry ?? (() => {});
  const timeoutMs = deps.timeoutMs ?? COURIER_POST_TIMEOUT_MS;
  const statsEveryMs = deps.statsEveryMs ?? OUTBOX_STATS_EVERY_MS;
  const trace = deps.trace ?? ((event) => traceSession(event, paths.trace));
  const locks = createSessionLocks(paths.lockDir, { trace });
  const cache = new Map;
  const inFlight = new Map;
  let waiting = new Map;
  let heldCount = 0;
  const work = new Set;
  let scanning = null;
  let rescan = false;
  let scheduled = false;
  let stopped = false;
  let stopping = null;
  let fallbackReads = 0;
  let watcher = null;
  let stats = freshStats();
  let statsSince = clock();
  const track = (p) => {
    work.add(p);
    p.finally(() => work.delete(p)).catch(() => {});
    return p;
  };
  const schedule = () => {
    if (scheduled || stopped)
      return;
    scheduled = true;
    setImmediate(() => {
      scheduled = false;
      scan();
    });
  };
  const ensureWatching = () => {
    if (stopped || deps.watch === false || watcher)
      return;
    try {
      watcher = watch2(paths.outboxDir, () => schedule());
      const drop = () => {
        try {
          watcher?.close();
        } catch {}
        watcher = null;
      };
      watcher.on("error", drop);
      watcher.on("close", () => {
        watcher = null;
      });
    } catch {
      watcher = null;
    }
  };
  const unlinkQuiet = (name) => unlink8(`${paths.outboxDir}/${name}`).catch(() => {});
  let untrustedTraced = false;
  let malformedTraced = false;
  const dirTrusted = async () => {
    const problem = await outboxDirProblem(deps);
    if (problem !== undefined && !untrustedTraced) {
      untrustedTraced = true;
      trace({ event: "outbox-untrusted", problem });
    }
    return problem === undefined;
  };
  async function scanOnce() {
    if (!await dirTrusted()) {
      waiting = new Map;
      heldCount = 0;
      return;
    }
    await locks.survey();
    let names;
    try {
      names = await readdir13(paths.outboxDir);
    } catch {
      waiting = new Map;
      heldCount = 0;
      await mkdir4(paths.outboxDir, { recursive: true, mode: 448 }).catch(() => {});
      ensureWatching();
      return;
    }
    const now = clock();
    const present = new Set(names);
    const flying = [...inFlight.values()];
    const flyingNames = new Set(flying.map((f) => f.name));
    for (const name of [...cache.keys()])
      if (!present.has(name))
        cache.delete(name);
    const entries = [];
    for (const name of names) {
      const tmp = OUTBOX_TMP_NAME.exec(name);
      if (tmp) {
        if (now - Number(tmp[1]) > OUTBOX_TMP_MAX_MS)
          await unlinkQuiet(name);
        continue;
      }
      if (flyingNames.has(name))
        continue;
      let entry = cache.get(name);
      if (!entry) {
        const parsed = parseOutboxName(name);
        if (!parsed)
          continue;
        let checked;
        try {
          checked = checkOutboxFrame(await readOutboxFrameText(`${paths.outboxDir}/${name}`));
        } catch {
          continue;
        }
        const frame = typeof checked === "object" ? checked : null;
        entry = { name, writtenAt: parsed.writtenAt, held: parsed.held, frame, ...checked === "malformed" ? { malformed: true } : {} };
        if (frame)
          cache.set(name, entry);
        if (frame && !parsed.held)
          stats.seen++;
      }
      entries.push(entry);
    }
    const loaded = await loadConfig();
    if (loaded === "unknown")
      return;
    const config = loaded;
    const plannable = entries.filter((e) => !e.held || now - (heldAttemptAt.get(plainName(e.name)) ?? -Infinity) >= heldRetryGapMs);
    const gateDone = await courierGate("plan");
    const plan = planOutbox({
      entries: plannable,
      inFlight: flying,
      pairingId: config?.pairingId ?? null,
      now,
      retryAllowed: retryAllowed(now)
    });
    for (const { entry, reason } of plan.drop) {
      await unlinkQuiet(entry.name);
      cache.delete(entry.name);
      if (reason === "merged")
        stats.merged++;
      else
        stats.dropped[reason] = (stats.dropped[reason] ?? 0) + 1;
      if (reason === "malformed" && !malformedTraced) {
        malformedTraced = true;
        trace({ event: "outbox-malformed", name: entry.name });
      }
      const f = entry.frame;
      if (f && f.op !== "done" && f.op !== "end" && (reason === "expired" || reason === "pairing")) {
        await markUpdatePendingAt(paths.sessionsDir, f.sessionId, typeof f.body.blob === "string" ? f.body.blob : undefined);
      }
    }
    waiting = plan.waiting;
    const dropped = new Set(plan.drop.map((d) => d.entry.name));
    heldCount = entries.filter((e) => e.held && e.frame && !dropped.has(e.name)).length;
    for (const key of [...heldAttemptAt.keys()])
      if (!present.has(key) && !present.has(heldName(key)))
        heldAttemptAt.delete(key);
    if (config && !stopped)
      for (const entry of plan.send)
        startSend(entry, config);
    gateDone();
    maybeEmitStats(now);
  }
  function startSend(entry, config) {
    const frame = entry.frame;
    inFlight.set(entry.name, {
      name: entry.name,
      sessionId: frame.sessionId,
      ts: frame.body.ts,
      writtenAt: entry.writtenAt,
      important: isImportant(frame)
    });
    const sessionDone = async () => {
      inFlight.delete(entry.name);
      for (const f of inFlight.values())
        if (f.sessionId === frame.sessionId)
          return;
      await locks.release(frame.sessionId);
    };
    track((async () => {
      const lockGateDone = await courierGate("lock");
      const acquired = await locks.acquire(frame.sessionId);
      lockGateDone();
      if (!acquired) {
        inFlight.delete(entry.name);
        return;
      }
      try {
        await stat8(`${paths.outboxDir}/${entry.name}`);
      } catch {
        cache.delete(entry.name);
        await sessionDone();
        return;
      }
      const startedAt = clock();
      const queuedMs = Math.max(0, startedAt - entry.writtenAt);
      const result = await deliverHookFrame(config, frame, { timeoutMs, by: "courier", queuedMs }, deps);
      const delivered = result.outcome === "delivered" || result.outcome === "free";
      if (entry.held)
        noteRetry(delivered, clock());
      else if (result.outcome === "delivered")
        noteRetry(true, clock());
      if (stats.waits.length < SAMPLE_CAP && !entry.held)
        stats.waits.push(queuedMs);
      if (stats.uploads.length < SAMPLE_CAP && result.outcome !== "free")
        stats.uploads.push(result.ms);
      if (delivered)
        stats.sent++;
      else
        stats.failed++;
      if (result.outcome === "teardown") {
        await dropAll();
      } else if (frame.op === "end" && !delivered && result.retryable) {
        heldAttemptAt.set(plainName(entry.name), clock());
        if (!entry.held) {
          await rename4(`${paths.outboxDir}/${entry.name}`, `${paths.outboxDir}/${heldName(entry.name)}`).catch(() => unlinkQuiet(entry.name));
        }
      } else {
        await unlinkQuiet(entry.name);
      }
      cache.delete(entry.name);
      await sessionDone();
      schedule();
    })().catch(async () => {
      await sessionDone().catch(() => {});
    }));
  }
  async function readFallbacks() {
    const counts = {};
    if (!await dirTrusted())
      return counts;
    const take = () => `${paths.fallbacks}.${process.pid}.reading.${fallbackReads++}`;
    const taken = [];
    const mine = take();
    if (await rename4(paths.fallbacks, mine).then(() => true, () => false))
      taken.push(mine);
    const dir = dirname3(paths.fallbacks);
    const stale = new RegExp(`^${basename8(paths.fallbacks)}\\.(\\d+)\\.reading`);
    for (const name of await readdir13(dir).catch(() => [])) {
      const pid = Number(stale.exec(name)?.[1] ?? 0);
      if (pid <= 0 || pid === process.pid || pidAlive(pid))
        continue;
      const claimed = take();
      if (await rename4(join5(dir, name), claimed).then(() => true, () => false))
        taken.push(claimed);
    }
    for (const path of taken) {
      const raw = await readFileNoFollow(path, FALLBACK_LOG_MAX_BYTES).catch(() => "");
      await unlink8(path).catch(() => {});
      for (const line of raw.split(`
`)) {
        const reason = line.trim();
        if (KNOWN_FALLBACKS.has(reason))
          counts[reason] = (counts[reason] ?? 0) + 1;
      }
    }
    return counts;
  }
  function maybeEmitStats(now, force = false) {
    if (!force && now - statsSince < statsEveryMs)
      return Promise.resolve();
    const s = stats;
    const since = statsSince;
    stats = freshStats();
    statsSince = now;
    return track((async () => {
      const fallbacks = await readFallbacks();
      const traffic = s.seen + s.sent + s.failed + s.merged + Object.keys(s.dropped).length + Object.keys(fallbacks).length;
      if (traffic === 0)
        return;
      trace({
        event: "outbox-stats",
        windowMs: now - since,
        written: s.seen,
        sent: s.sent,
        merged: s.merged,
        failed: s.failed,
        dropped: s.dropped,
        waitP50: pct(s.waits, 0.5),
        waitP90: pct(s.waits, 0.9),
        waitMax: s.waits.length > 0 ? Math.max(...s.waits) : undefined,
        uploadP50: pct(s.uploads, 0.5),
        uploadP90: pct(s.uploads, 0.9),
        fallbacks
      });
    })());
  }
  async function scan() {
    if (stopped)
      return;
    if (scanning) {
      rescan = true;
      return scanning;
    }
    scanning = track((async () => {
      try {
        do {
          rescan = false;
          await scanOnce().catch(() => {});
        } while (rescan && !stopped);
      } finally {
        scanning = null;
      }
    })());
    return scanning;
  }
  async function dropAll() {
    if (!await dirTrusted())
      return;
    let names = [];
    try {
      names = await readdir13(paths.outboxDir);
    } catch {
      return;
    }
    for (const name of names) {
      if (!parseOutboxName(name))
        continue;
      await unlinkQuiet(name);
      cache.delete(name);
    }
    waiting = new Map;
    heldCount = 0;
  }
  return {
    async start() {
      if (await dirTrusted())
        await mkdir4(paths.outboxDir, { recursive: true, mode: 448 }).catch(() => {});
      ensureWatching();
      await scan();
    },
    scan,
    ensureWatching,
    owns(sessionId) {
      if ((waiting.get(sessionId) ?? 0) > 0)
        return true;
      for (const f of inFlight.values())
        if (f.sessionId === sessionId)
          return true;
      return locks.heldByOther(sessionId);
    },
    async drainForExit() {
      await scan();
      await this.idle();
    },
    pending() {
      let n = inFlight.size + heldCount;
      for (const c of waiting.values())
        n += c;
      return n;
    },
    dropAll,
    async idle() {
      while (work.size > 0 || scheduled) {
        await Promise.allSettled([...work]);
        if (scheduled)
          await new Promise((r) => setImmediate(r));
      }
    },
    stop() {
      if (stopping)
        return stopping;
      stopping = maybeEmitStats(clock(), true).catch(() => {});
      stopped = true;
      try {
        watcher?.close();
      } catch {}
      watcher = null;
      return stopping;
    }
  };
}
// src/entries/cc-watchdog.ts
var POLL_MS = envMs("NOMO_POLL_MS", 5000);
var PAIRING_TTL_MS = 600000;
var SESSION_STALE_MS = 86400000;
var IDLE_GRACE_MS = envMs("NOMO_IDLE_GRACE_MS", 1800000);
var SWEEP_ONCE = process.argv.includes("--sweep-once");
var HEARTBEAT_AFTER_MS = 300000;
var heartbeatAt = new Map;
var doneAttemptsMem = new Map;
function effectiveDoneAttempts(record, sessionId) {
  const persisted = typeof record.doneAttempts === "number" && Number.isFinite(record.doneAttempts) ? record.doneAttempts : 0;
  return Math.max(persisted, doneAttemptsMem.get(sessionId) ?? 0);
}
function noteDoneAttempt(sessionId, attempts) {
  doneAttemptsMem.set(sessionId, attempts);
}
function clearDoneAttempts(sessionId) {
  doneAttemptsMem.delete(sessionId);
}
function resetDoneAttemptMemory() {
  doneAttemptsMem.clear();
}
async function readRecordAt(path) {
  try {
    return JSON.parse(await readFile14(path, "utf8"));
  } catch {
    return null;
  }
}
function recordMovedSince(snapshot, fresh) {
  return fresh.ts !== snapshot.ts || fresh.lastEvent !== snapshot.lastEvent || fresh.op !== snapshot.op;
}
function isDoneState(record) {
  return record.op === "done" || record.lastEvent === "done";
}
function pendingDoneSettleWrite(snapshot, fresh, settled) {
  if (fresh === null)
    return settled;
  if (!recordMovedSince(snapshot, fresh))
    return settled;
  if (!isDoneState(fresh))
    return null;
  if (fresh.donePending !== true)
    return null;
  return { ...fresh, donePending: undefined, doneAttempts: undefined };
}
function pendingDoneRetryWrite(snapshot, fresh, attempts) {
  if (fresh === null)
    return { ...snapshot, doneAttempts: attempts };
  if (!recordMovedSince(snapshot, fresh))
    return { ...fresh, doneAttempts: attempts };
  if (!isDoneState(fresh))
    return null;
  return { ...fresh, doneAttempts: attempts };
}
function classifySession(record, now, isAlive) {
  if (!record || typeof record.pid !== "number" || !Number.isFinite(record.pid))
    return "delete";
  if (typeof record.ts !== "number")
    return "delete";
  if (record.agent === "codex" && typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt)) {
    if (typeof record.tuiPid !== "number" || !Number.isFinite(record.tuiPid))
      return "delete";
    return isAlive(record.tuiPid) ? "keep" : "delete";
  }
  if (now - record.ts > SESSION_STALE_MS)
    return "stale";
  if (record.agent === "antigravity" && antigravitySurface(record.transcript) === "cli")
    return "keep";
  const ownerPid = record.agent === "codex" && typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid) ? record.tuiPid : record.pid;
  return isAlive(ownerPid) ? "keep" : "end";
}
async function locateCodexOwnedTui(sessionId, record) {
  const resolved = resolveCodexTuiOwner(record, await readAllRecords(), pidAlive);
  if (resolved !== undefined)
    return resolved;
  const locate = adapterFor("codex").locateTuiPid;
  if (!locate)
    return;
  let reason;
  const pid = await locate({ sessionId, record }, { note: (value) => {
    reason = value;
  } });
  return reason === "record-pid" || reason === "sentinel-pid" ? pid : undefined;
}
function startedAtField(record) {
  return typeof record.sessionStartedAt === "number" && Number.isFinite(record.sessionStartedAt) ? { startedAt: record.sessionStartedAt } : {};
}
function attentionKindField(record, held = false) {
  return !held && (record.op ?? "update") === "update" && record.prio === 1 && record.attentionKind === "userInput" ? { attentionKind: "userInput" } : {};
}
function buildEndEnvelope(sessionId, now, record, at) {
  return {
    v: 2,
    sessionId,
    op: "end",
    prio: 0,
    ts: now,
    ...record ? startedAtField(record) : {},
    ...typeof at === "number" && Number.isFinite(at) ? { at } : {}
  };
}
function ambientPlan(agent, record) {
  return adapterFor(agent).ambientPlan ? record.planFull : undefined;
}
async function buildDoneEnvelope(sessionId, record, now, e2eKey, agent = "claude", at, dbg) {
  const branch = sessionBranch(record);
  const base = {
    status: "done",
    title: typeof record.title === "string" ? record.title : "",
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    ...adapterFor(agent).blobAgentFields,
    ...typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {},
    ...typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {},
    ...typeof at === "number" && Number.isFinite(at) ? { at } : {},
    ...typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {},
    ...branch ? { branch } : {},
    ...sidField(sessionId),
    ...recordVersionField(record),
    ...await carriedSessionKeys(record, e2eKey, "done"),
    ...antigravitySurface(record.transcript) ? { surface: antigravitySurface(record.transcript) } : {}
  };
  const debug = appendCodexBridgeMarker(agent === "codex" ? dbg ?? formatPlanPickerDebug({ event: "done", classifier: "done", marker: "0", by: "wd" }) : undefined, codexBridgeIsDown());
  const blob = await encryptBlob(e2eKey, appendFittedPlanAndDebug(base, ambientPlan(agent, record), debug));
  return { v: 2, sessionId, op: "done", prio: 0, ts: now, blob, ...startedAtField(record) };
}
async function buildNeedsAttentionEnvelope(sessionId, record, now, e2eKey, agent = "claude", at, detail, attentionKind, proposedPlan, dbg) {
  const branch = sessionBranch(record);
  const base = {
    status: "needsAttention",
    title: typeof record.title === "string" ? record.title : "",
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    ...typeof detail === "string" && detail.length > 0 ? { detail } : {},
    ...adapterFor(agent).blobAgentFields,
    ...typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {},
    ...typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {},
    ...typeof at === "number" && Number.isFinite(at) ? { at } : {},
    ...typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {},
    ...branch ? { branch } : {},
    ...sidField(sessionId),
    ...recordVersionField(record),
    ...await carriedSessionKeys(record, e2eKey, "needsAttention"),
    ...antigravitySurface(record.transcript) ? { surface: antigravitySurface(record.transcript) } : {}
  };
  const debug = appendCodexBridgeMarker(agent === "codex" ? dbg ?? formatPlanPickerDebug({ event: "attention", classifier: "pending", marker: "0", by: "wd" }) : undefined, codexBridgeIsDown());
  const blob = await encryptBlob(e2eKey, appendFittedPlanAndDebug(base, proposedPlan, debug));
  return {
    v: 2,
    sessionId,
    op: "update",
    prio: 1,
    ts: now,
    ...agent === "codex" && attentionKind === "userInput" ? { attentionKind } : {},
    blob,
    ...startedAtField(record)
  };
}
async function buildWorkingEnvelope(sessionId, record, now, e2eKey, agent = "claude", dbg) {
  const branch = sessionBranch(record);
  const base = {
    status: "working",
    title: typeof record.title === "string" ? record.title : "",
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    ...adapterFor(agent).blobAgentFields,
    ...typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {},
    ...typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {},
    at: Math.floor(now / 1000),
    ...typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {},
    ...branch ? { branch } : {},
    ...sidField(sessionId),
    ...recordVersionField(record),
    ...await carriedSessionKeys(record, e2eKey, "working"),
    ...antigravitySurface(record.transcript) ? { surface: antigravitySurface(record.transcript) } : {}
  };
  const debug = appendCodexBridgeMarker(agent === "codex" ? dbg ?? formatPlanPickerDebug({ event: "working", classifier: "resolved", marker: "0", by: "wd" }) : undefined, codexBridgeIsDown());
  const blob = await encryptBlob(e2eKey, appendFittedPlanAndDebug(base, ambientPlan(agent, record), debug));
  return { v: 2, sessionId, op: "update", prio: 0, ts: now, blob, ...startedAtField(record) };
}
function markerAge(record, now) {
  const since = typeof record.planPickerPendingSince === "number" && Number.isFinite(record.planPickerPendingSince) ? record.planPickerPendingSince : record.ts;
  return typeof since === "number" && Number.isFinite(since) ? `${Math.max(0, Math.floor((now - since) / 60000))}m` : "-";
}
function tracePicker(sessionId, deps, decision) {
  if (deps.trace) {
    deps.trace(decision);
    return;
  }
  if (process.argv.some((arg) => arg === "test" || arg.endsWith(".test.ts")))
    return;
  tracePlanPickerDecision(sessionId, decision);
}
async function settlePendingPlanPickerDone(config, path, sessionId, snapshot, now, deps, cause = "settle") {
  const readCurrent = deps.readRecord ?? readRecordAt;
  const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
  const fresh = await readCurrent(path);
  if (!fresh || recordMovedSince(snapshot, fresh) || fresh.turnId !== snapshot.turnId || fresh.pendingPlanPicker !== snapshot.pendingPlanPicker || fresh.planPickerVerificationPending !== snapshot.planPickerVerificationPending) {
    tracePicker(sessionId, deps, {
      source: "watchdog",
      classifier: "settle-stale",
      marker: "kept",
      settle: "blocked"
    });
    return "uncorrected";
  }
  const at = typeof snapshot.ts === "number" && Number.isFinite(snapshot.ts) ? Math.floor(snapshot.ts / 1000) : undefined;
  const ttlFired = planPickerPendingExpired(snapshot, now);
  const dbg = formatPlanPickerDebug({
    event: cause === "exit" ? "exit" : ttlFired ? "ttl" : "settle",
    classifier: "done",
    marker: "s",
    ttl: ttlFired ? "fire" : markerAge(snapshot, now),
    by: "wd"
  });
  const envelope = await buildDoneEnvelope(sessionId, snapshot, now, config.e2eKey, "codex", at, dbg);
  const next = {
    ...fresh,
    ts: now,
    lastEvent: "done",
    sentDone: true,
    donePending: true,
    op: "done",
    prio: 0,
    blob: envelope.blob,
    pairingId: config.pairingId,
    pendingPlanPicker: undefined,
    planPickerVerificationPending: undefined,
    planPickerPendingSince: undefined,
    planPickerSettled: true,
    doneAttempts: undefined,
    dbg
  };
  await writeRecord(path, next);
  let outcome;
  try {
    outcome = await postWatchdogDone(config, sessionId, snapshot, envelope, deps.post ?? ((body, detail) => postEvent(config, body, { detail })));
  } catch {
    tracePicker(sessionId, deps, {
      source: "watchdog",
      classifier: cause === "exit" ? "tui-exit" : "done",
      marker: "settled",
      ttlFired,
      settle: "done",
      correctionPosted: false,
      doneBy: "watchdog"
    });
    return "pending";
  }
  tracePicker(sessionId, deps, {
    source: "watchdog",
    classifier: cause === "exit" ? "tui-exit" : "done",
    marker: "settled",
    ttlFired,
    settle: "done",
    correctionPosted: outcome === "delivered",
    doneBy: "watchdog"
  });
  if (outcome === "revoked")
    return "revoked";
  if (outcome !== "delivered")
    return "pending";
  try {
    const after = await readCurrent(path);
    if (after?.donePending === true && after.blob === next.blob && after.op === "done") {
      await writeRecord(path, { ...after, donePending: undefined });
    }
  } catch {}
  return "corrected";
}
var CODEX_TUI_SESSION_START_SKEW_MS = 30000;
var CODEX_TUI_SESSION_START_FUTURE_SLOP_MS = 2000;
function correlateCodexTuiPid(record, candidates, alive = pidAlive) {
  if (record.agent !== "codex" || record.provisional === true)
    return;
  const cwd = record.origin?.cwd;
  const owner = record.origin?.ppid_command;
  const startedAt = record.sessionStartedAt;
  if (typeof cwd !== "string" || cwd.length === 0 || typeof owner !== "string" || !owner.includes("/standalone/") || !/(?:^|\/)codex app-server(?:\s|$)/.test(owner) || typeof startedAt !== "number" || !Number.isFinite(startedAt))
    return;
  const matches = candidates.filter((candidate) => candidate.provisional === true && candidate.agent === "codex" && candidate.tuiCwd === cwd && typeof candidate.pid === "number" && Number.isFinite(candidate.pid) && typeof candidate.tuiStartedAt === "number" && Number.isFinite(candidate.tuiStartedAt) && startedAt - candidate.tuiStartedAt >= -CODEX_TUI_SESSION_START_FUTURE_SLOP_MS && startedAt - candidate.tuiStartedAt <= CODEX_TUI_SESSION_START_SKEW_MS && alive(candidate.pid));
  return matches.length === 1 ? matches[0].pid : undefined;
}
function resolveCodexTuiOwner(record, candidates, alive = pidAlive) {
  if (record.agent !== "codex")
    return;
  if (typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid) && alive(record.tuiPid)) {
    return record.tuiPid;
  }
  if (record.provisional === true && typeof record.pid === "number" && Number.isFinite(record.pid) && alive(record.pid)) {
    return record.pid;
  }
  const command = record.origin?.ppid_command;
  if (typeof command === "string") {
    const tokens = command.trim().split(/\s+/);
    if (basename9(tokens[0] ?? "") === "codex" && tokens[1] !== "app-server" && !tokens.slice(1).includes("exec") && typeof record.pid === "number" && alive(record.pid)) {
      return record.pid;
    }
  }
  return correlateCodexTuiPid(record, candidates, alive);
}
async function correctResolvedPlanPicker(config, path, sessionId, record, deps = {}) {
  try {
    if (record.pendingPlanPicker !== true)
      return "uncorrected";
    const now = (deps.now ?? Date.now)();
    if (planPickerPendingExpired(record, now)) {
      return await settlePendingPlanPickerDone(config, path, sessionId, record, now, deps);
    }
    let snapshot = record;
    let tuiPid = typeof snapshot.tuiPid === "number" && Number.isFinite(snapshot.tuiPid) ? snapshot.tuiPid : undefined;
    if (tuiPid === undefined && deps.tuiCandidates) {
      const correlated = correlateCodexTuiPid(snapshot, await deps.tuiCandidates(), deps.pidAlive ?? pidAlive);
      if (correlated !== undefined) {
        const readCurrent = deps.readRecord ?? readRecordAt;
        const fresh = await readCurrent(path);
        if (fresh && !recordMovedSince(snapshot, fresh) && fresh.turnId === snapshot.turnId && fresh.pendingPlanPicker === true) {
          snapshot = { ...fresh, tuiPid: correlated };
          await (deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384)))(path, snapshot);
          tuiPid = correlated;
        }
      }
    }
    if (tuiPid !== undefined && !(deps.pidAlive ?? pidAlive)(tuiPid)) {
      return await settlePendingPlanPickerDone(config, path, sessionId, snapshot, now, deps, "exit");
    }
    const agent = recordAgent(snapshot);
    const adapter = adapterFor(agent);
    if (!adapter.completedTurnWaitState)
      return "uncorrected";
    const state = await (deps.state ?? (() => adapter.completedTurnWaitState({
      pid: snapshot.pid,
      transcriptPath: typeof snapshot.transcript === "string" ? snapshot.transcript : undefined
    })))();
    if (state === "pending") {
      const threadState = deps.threadWaitState ? await deps.threadWaitState() : "unavailable";
      const daemonIdle = threadState === "notWaitingOnUserInput";
      tracePicker(sessionId, deps, {
        source: "watchdog",
        classifier: state,
        marker: "kept",
        daemonQuery: threadState,
        daemonIgnored: threadState !== "waitingOnUserInput",
        settle: daemonIdle ? "blocked" : "none"
      });
      return "uncorrected";
    }
    if (state !== "resolved") {
      tracePicker(sessionId, deps, { source: "watchdog", classifier: state, marker: "kept" });
      return "uncorrected";
    }
    const dbg = formatPlanPickerDebug({
      event: "resolve",
      classifier: state,
      marker: "0",
      ttl: markerAge(record, now),
      by: "wd"
    });
    const envelope = await buildWorkingEnvelope(sessionId, snapshot, now, config.e2eKey, agent, dbg);
    const next = {
      ...snapshot,
      ts: now,
      lastEvent: "working",
      sentDone: false,
      op: "update",
      prio: 0,
      blob: envelope.blob,
      pairingId: config.pairingId,
      pendingPlanPicker: undefined,
      planPickerPendingSince: undefined,
      planPickerSettled: undefined,
      dbg
    };
    await (deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384)))(path, next);
    let outcome;
    try {
      outcome = await (deps.post ?? ((body) => postEvent(config, body)))(envelope);
    } catch {
      tracePicker(sessionId, deps, {
        source: "watchdog",
        classifier: state,
        marker: "cleared",
        correctionPosted: false
      });
      return "pending";
    }
    tracePicker(sessionId, deps, {
      source: "watchdog",
      classifier: state,
      marker: "cleared",
      correctionPosted: outcome === "delivered"
    });
    if (outcome === "revoked")
      return "revoked";
    if (outcome !== "delivered")
      return "pending";
    return "corrected";
  } catch {
    return "uncorrected";
  }
}
var PLAN_PICKER_VERIFY_MAX_MS = 30000;
var PLAN_PICKER_PENDING_MAX_MS = 60 * 60000;
var PLAN_PICKER_RECENT_DONE_MS = 30 * 60000;
function shouldPlanPickerVerificationCheck(record, now) {
  if (record.agent !== "codex" || record.provisional === true)
    return false;
  if (typeof record.transcript !== "string" || record.transcript.length === 0)
    return false;
  if (record.planPickerVerificationPending === true)
    return true;
  if (record.planPickerSettled === true)
    return false;
  if (record.op !== "done" || record.lastEvent !== "done" || record.sentDone !== true)
    return false;
  if (typeof record.ts !== "number" || !Number.isFinite(record.ts))
    return false;
  const age = now - record.ts;
  return age >= 0 && age <= PLAN_PICKER_RECENT_DONE_MS;
}
function planPickerPendingExpired(record, now) {
  if (record.planPickerVerificationPending !== true && record.pendingPlanPicker !== true)
    return false;
  const since = typeof record.planPickerPendingSince === "number" && Number.isFinite(record.planPickerPendingSince) ? record.planPickerPendingSince : typeof record.ts === "number" && Number.isFinite(record.ts) ? record.ts : -Infinity;
  return now - since >= PLAN_PICKER_PENDING_MAX_MS;
}
async function correctPlanPickerVerification(config, path, sessionId, record, deps = {}) {
  try {
    const now = (deps.now ?? Date.now)();
    if (!shouldPlanPickerVerificationCheck(record, now))
      return "uncorrected";
    const recentDoneBackstop = record.planPickerVerificationPending !== true;
    const ownerPid = typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid) ? record.tuiPid : record.pid;
    if (recentDoneBackstop && !(deps.pidAlive ?? pidAlive)(ownerPid)) {
      tracePicker(sessionId, deps, {
        source: "watchdog",
        classifier: "dead-pid",
        marker: record.planPickerSettled === true ? "settled" : "none"
      });
      return "uncorrected";
    }
    const readCurrent = deps.readRecord ?? readRecordAt;
    const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
    const post = deps.post ?? ((body) => postEvent(config, body));
    const freshUnchanged = async () => {
      const fresh = await readCurrent(path);
      if (!fresh || recordMovedSince(record, fresh))
        return null;
      if (fresh.turnId !== record.turnId)
        return null;
      if (fresh.planPickerVerificationPending !== record.planPickerVerificationPending)
        return null;
      if (fresh.planPickerSettled !== record.planPickerSettled)
        return null;
      return fresh;
    };
    if (record.planPickerVerificationPending === true && planPickerPendingExpired(record, now)) {
      return await settlePendingPlanPickerDone(config, path, sessionId, record, now, deps);
    }
    const evidence = deps.evidence ? await deps.evidence() : deps.state ? { state: await deps.state() } : await codexAdapter.completedTurnWaitEvidence({
      pid: record.pid,
      transcriptPath: record.transcript
    });
    const state = evidence.state;
    if (state === "exited") {
      tracePicker(sessionId, deps, {
        source: "watchdog",
        classifier: state,
        marker: record.planPickerSettled === true ? "settled" : "kept"
      });
      return "uncorrected";
    }
    if (state === "resolved") {
      if (record.planPickerVerificationPending !== true) {
        tracePicker(sessionId, deps, {
          source: "watchdog",
          classifier: state,
          marker: record.planPickerSettled === true ? "settled" : "none"
        });
        return "uncorrected";
      }
      const fresh = await freshUnchanged();
      if (!fresh) {
        tracePicker(sessionId, deps, {
          source: "watchdog",
          classifier: "resolved-stale",
          marker: "kept",
          settle: "blocked"
        });
        return "uncorrected";
      }
      await writeRecord(path, {
        ...fresh,
        planPickerVerificationPending: undefined,
        planPickerPendingSince: undefined
      });
      tracePicker(sessionId, deps, {
        source: "watchdog",
        classifier: state,
        marker: "cleared"
      });
      return "pending";
    }
    if (state === "pending") {
      const threadState = deps.threadWaitState ? await deps.threadWaitState() : "unavailable";
      const daemonIgnored = threadState !== "waitingOnUserInput";
      const fresh = await freshUnchanged();
      if (!fresh) {
        tracePicker(sessionId, deps, {
          source: "watchdog",
          classifier: "pending-stale",
          marker: "kept",
          daemonQuery: threadState,
          daemonIgnored,
          settle: "blocked"
        });
        return "uncorrected";
      }
      const dbg = formatPlanPickerDebug({
        event: recentDoneBackstop ? "recorrect" : "verify",
        classifier: state,
        marker: "p",
        daemon: threadState === "waitingOnUserInput" ? "wait" : threadState === "notWaitingOnUserInput" ? "idle" : "na",
        daemonDisposition: daemonIgnored ? "ign" : "keep",
        ttl: markerAge(record, now),
        by: "wd"
      });
      const envelope = await buildNeedsAttentionEnvelope(sessionId, record, now, config.e2eKey, "codex", Math.floor(now / 1000), undefined, "userInput", evidence.plan, dbg);
      await writeRecord(path, {
        ...fresh,
        ts: now,
        lastEvent: "needsAttention",
        sentDone: false,
        op: "update",
        prio: 1,
        blob: envelope.blob,
        pairingId: config.pairingId,
        pendingPlanPicker: true,
        planPickerVerificationPending: undefined,
        planPickerPendingSince: now,
        planPickerSettled: undefined,
        donePending: undefined,
        doneAttempts: undefined,
        dbg
      });
      let outcome;
      try {
        outcome = await post(envelope);
      } catch {
        tracePicker(sessionId, deps, {
          source: "watchdog",
          classifier: state,
          marker: "set-pending",
          daemonQuery: threadState,
          daemonIgnored,
          settle: threadState === "notWaitingOnUserInput" ? "blocked" : "none",
          correctionPosted: false
        });
        return "pending";
      }
      tracePicker(sessionId, deps, {
        source: "watchdog",
        classifier: state,
        marker: "set-pending",
        daemonQuery: threadState,
        daemonIgnored,
        settle: threadState === "notWaitingOnUserInput" ? "blocked" : "none",
        correctionPosted: outcome === "delivered"
      });
      if (outcome === "revoked")
        return "revoked";
      if (outcome !== "delivered")
        return "pending";
      return "corrected";
    }
    if (record.planPickerVerificationPending !== true) {
      tracePicker(sessionId, deps, {
        source: "watchdog",
        classifier: state,
        marker: record.planPickerSettled === true ? "settled" : "none"
      });
      return "uncorrected";
    }
    const age = typeof record.ts === "number" && Number.isFinite(record.ts) ? now - record.ts : Infinity;
    if (age < PLAN_PICKER_VERIFY_MAX_MS) {
      tracePicker(sessionId, deps, { source: "watchdog", classifier: state, marker: "kept" });
      return "pending";
    }
    return await settlePendingPlanPickerDone(config, path, sessionId, record, now, deps);
  } catch {
    return "uncorrected";
  }
}
function buildHeartbeatEnvelope(sessionId, record, now, currentPairingId, held = false) {
  if (typeof record.blob !== "string" || record.blob.length === 0)
    return null;
  if (currentPairingId !== undefined && record.pairingId !== currentPairingId)
    return null;
  return {
    v: 2,
    sessionId,
    op: record.op ?? "update",
    prio: record.prio ?? 0,
    ts: now,
    blob: record.blob,
    ...startedAtField(record),
    ...attentionKindField(record, held)
  };
}
function postOutcomeForStatus(status) {
  if (status >= 200 && status < 300)
    return "delivered";
  if (status === 404 || status === 410)
    return "revoked";
  return "failed";
}
function watchdogEventHeaders(config, approvals) {
  return {
    "content-type": "application/json",
    "x-cc-pairing": config.pairingId,
    "x-cc-auth": config.pcSecret,
    "x-cc-version": PLUGIN_VERSION,
    "x-cc-approvals": approvals,
    "x-cc-role": "watchdog"
  };
}
var activeLanListener;
var lanHintPublisher = createLanHintPublisher({ address: () => activeLanListener?.address() ?? null });
function lanConfigFor(config, freeModePath) {
  return config && !lanBlockedByFreeMode(freeModePath) ? config : null;
}
var POST_TIMEOUT_MS2 = 2000;
var RESTATEMENT_DROP = "watchdog-restatement";
async function postWatchdogDone(config, sessionId, record, envelope, post, detail = {}, deps = {}) {
  const clock = deps.now ?? Date.now;
  let outcome = await post(envelope, detail);
  if (outcome !== "delivered" || !detail.restated)
    return outcome;
  const startTs = clock();
  const start = { ...await buildWorkingEnvelope(sessionId, record, startTs, config.e2eKey, recordAgent(record)), op: "start" };
  let last = {};
  outcome = await post(start, last);
  if (outcome === "delivered") {
    last = {};
    outcome = await post({ ...envelope, ts: Math.max(clock(), startTs + 1) }, last);
  }
  for (const k of Object.keys(detail))
    delete detail[k];
  Object.assign(detail, last);
  traceFocus(deps, {
    event: "reintroduce",
    sessionId,
    outcome,
    delivered: outcome === "delivered",
    status: last.status,
    error: last.error,
    ms: last.ms
  });
  return outcome;
}
async function postEvent(config, body, opts = {}) {
  if (await isFreeMode(Date.now(), opts.freeModePath))
    return "delivered";
  const started = Date.now();
  const detail = opts.detail;
  const lanHint = await lanHintPublisher.take(lanConfigFor(config, opts.freeModePath));
  try {
    const payload = lanHint ? { ...body, lanHint } : body;
    const res = await fetch(`${config.url}/v1/cc/event`, {
      method: "POST",
      headers: watchdogEventHeaders(config, await localApprovalsState()),
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(opts.timeoutMs ?? POST_TIMEOUT_MS2)
    });
    if (detail) {
      detail.status = res.status;
      detail.ms = Date.now() - started;
    }
    const outcome = postOutcomeForStatus(res.status);
    await applyTierFromResponse(res, opts.freeModePath);
    if (lanHint)
      lanHintPublisher.settle(outcome === "delivered");
    if (outcome === "delivered") {
      try {
        const reply = await res.json();
        if (detail && typeof reply === "object" && reply !== null && reply.dropped === RESTATEMENT_DROP) {
          detail.restated = true;
        }
        bufferCommands(extractCommands(reply));
      } catch {}
    }
    return outcome;
  } catch (e) {
    if (detail) {
      detail.error = e?.name === "TimeoutError" ? "timeout" : "network";
      detail.ms = Date.now() - started;
    }
    if (lanHint)
      lanHintPublisher.settle(false);
    return "failed";
  }
}
var INTERRUPT_COMMAND_KIND = "interrupt-session";
var REPLY_COMMAND_KINDS = new Set(["send-message", "cancel-message"]);
var COMMAND_KINDS_ALLOWED = new Set(["focus-terminal", INTERRUPT_COMMAND_KIND, ...REPLY_COMMAND_KINDS]);
var COMMANDS_PER_RESPONSE_MAX = 8;
var COMMAND_BUFFER_MAX = 32;
var EXECUTED_COMMAND_IDS_MAX = 64;
var SEEN_NONCES_MAX = 512;
var COMMAND_TTL_MS = 120000;
var COMMAND_FUTURE_SKEW_MS = 30000;
var commandBuffer = [];
var executedCommandIds = new Set;
var seenCommandNonces = new Set;
function extractCommands(body) {
  try {
    if (typeof body !== "object" || body === null)
      return [];
    const raw = body.commands;
    if (!Array.isArray(raw))
      return [];
    const out = [];
    for (const entry of raw) {
      if (out.length >= COMMANDS_PER_RESPONSE_MAX)
        break;
      if (typeof entry !== "object" || entry === null)
        continue;
      const e = entry;
      if (typeof e.id !== "string" || e.id.length === 0)
        continue;
      if (typeof e.blob !== "string" || e.blob.length === 0)
        continue;
      out.push({ id: e.id, blob: e.blob });
    }
    return out;
  } catch {
    return [];
  }
}
function parseCommandPayload(plain) {
  if (typeof plain !== "object" || plain === null)
    return;
  const p = plain;
  if (typeof p.kind !== "string" || p.kind.length === 0)
    return;
  if (typeof p.sessionId !== "string" || p.sessionId.length === 0)
    return;
  if (typeof p.ts !== "number" || !Number.isFinite(p.ts))
    return;
  if (typeof p.nonce !== "string" || p.nonce.length === 0)
    return;
  return {
    kind: p.kind,
    sessionId: p.sessionId,
    ts: p.ts,
    nonce: p.nonce,
    ...p.mid !== undefined ? { mid: p.mid } : {},
    ...p.text !== undefined ? { text: p.text } : {}
  };
}
function commandIsFresh(ts, now) {
  if (ts > now + COMMAND_FUTURE_SKEW_MS)
    return false;
  return now - ts <= COMMAND_TTL_MS;
}
function bufferCommands(commands) {
  for (const c of commands) {
    if (commandBuffer.length >= COMMAND_BUFFER_MAX)
      return;
    commandBuffer.push(c);
  }
}
function resetCommandState() {
  commandBuffer.length = 0;
  executedCommandIds.clear();
  seenCommandNonces.clear();
}
function traceFocus(deps, event) {
  if (deps.trace) {
    try {
      deps.trace(event);
    } catch {}
    return;
  }
  if (process.argv.some((arg) => arg === "test" || arg.endsWith(".test.ts")))
    return;
  traceSession(event);
}
async function releaseFocusedTuiUserInputHold(config, sessionId, now, deps) {
  const readHold = deps.readDecisionHoldFn ?? (lanRunningUnderTest() ? async () => null : (id) => readDecisionHoldAt(SESSIONS_DIR, id));
  const hold = await readHold(sessionId);
  const alive = hold && typeof hold.pid === "number" ? (deps.holdPidAliveFn ?? pidAlive)(hold.pid) : false;
  if (!stateHoldLive(hold, alive, now))
    return false;
  let card;
  try {
    const plain = await decryptBlob(config.e2eKey, hold.blob);
    if (typeof plain !== "object" || plain === null)
      return false;
    card = plain;
  } catch {
    return false;
  }
  const requestId = card.permissionRequestId;
  if (card.status !== "decisionPending" || card.agent !== "codex" || card.permissionToolName !== "request_user_input" || typeof requestId !== "string" || requestId.length === 0 || Object.prototype.hasOwnProperty.call(card, "permissionQuestions"))
    return false;
  const answerBlob = await encryptBlob(config.e2eKey, {
    requestId,
    decision: "allow",
    ts: Math.floor(now / 1000)
  });
  const stored = (deps.answerStore ?? lanAnswerStore).put(requestId, answerBlob, now);
  if (stored !== "stored")
    return false;
  try {
    Promise.resolve((deps.resolveDecisionFn ?? resolveOnRelay)(config, requestId)).catch(() => {});
  } catch {}
  return true;
}
async function interruptSession(adapter, sessionId, record, now, deps) {
  if (isDoneState(record))
    return "not-running";
  if (adapter.interrupt === "hook-flag") {
    const write = deps.writeInterruptFlagFn ?? (lanRunningUnderTest() ? async () => {} : (id, at) => writeInterruptFlagAt(SESSIONS_DIR, id, at, adapter.interruptFlagSuffix));
    await write(sessionId, now);
    return "interrupt-flagged";
  }
  if (adapter.interrupt === "app-server") {
    const turnId = typeof record.turnId === "string" ? record.turnId : "";
    if (turnId.length === 0)
      return "no-turn";
    const interrupt = deps.interruptCodexTurnFn ?? activeCodexInterrupt;
    if (!interrupt)
      return "bridge-unavailable";
    const result = await interrupt(sessionId, turnId).catch(() => "failed");
    return result === "sent" ? "interrupt-sent" : result === "unavailable" ? "bridge-unavailable" : "interrupt-failed";
  }
  return "unsupported";
}
async function publishReplyReceipts(config, sessionId, dir, deps = {}) {
  const path = `${dir}/${sessionId}.json`;
  const record = await readRecordAt(path);
  const replies = await (deps.receipts ?? readReceipts)(dir, sessionId);
  const hold = await readDecisionHoldAt(dir, sessionId);
  const held = !!hold && stateHoldLive(hold, typeof hold.pid === "number" && pidAlive(hold.pid), (deps.now ?? Date.now)());
  if (held) {
    try {
      const card = await decryptBlob(config.e2eKey, hold.blob);
      const blob = await encryptBlob(config.e2eKey, { ...card, replies });
      const latest = await readDecisionHoldAt(dir, sessionId);
      if (latest && latest.blob === hold.blob && latest.at === hold.at && latest.pid === hold.pid) {
        await atomicWrite(`${dir}/${decisionHoldFileName(sessionId)}`, JSON.stringify({ ...latest, blob }), 384);
      }
    } catch {}
  }
  if (!record || typeof record.blob !== "string" || record.blob.length === 0)
    return;
  const plain = await decryptBlob(config.e2eKey, record.blob);
  const blob = await encryptBlob(config.e2eKey, { ...plain, replies });
  const latest = await readRecordAt(path);
  if (!latest || latest.ts !== record.ts || latest.blob !== record.blob)
    return;
  const next = { ...record, blob };
  await atomicWrite(path, JSON.stringify(next), 384);
  if (held)
    return;
  const envelope = buildHeartbeatEnvelope(sessionId, next, Date.now(), config.pairingId);
  if (envelope)
    await (deps.post ?? postEvent)(config, envelope);
}
async function drainCommands(config, deps = {}) {
  try {
    const pending = (deps.take ?? (() => commandBuffer.splice(0, commandBuffer.length)))();
    if (pending.length === 0)
      return 0;
    const readRecords = deps.readRecords ?? readAllRecordEntries;
    const focus = deps.focus ?? ((pid, context) => focusTerminalForPid(pid, { context }));
    const now = (deps.now ?? Date.now)();
    let entries = null;
    let focused = 0;
    const batchTargets = new Set;
    for (const cmd of pending) {
      const base = { event: "focus-terminal", id: cmd.id };
      try {
        if (executedCommandIds.has(cmd.id)) {
          traceFocus(deps, { ...base, result: "duplicate", why: "id" });
          continue;
        }
        rememberBounded(executedCommandIds, cmd.id, EXECUTED_COMMAND_IDS_MAX);
        let plain;
        try {
          plain = await decryptBlob(config.e2eKey, cmd.blob);
        } catch {
          traceFocus(deps, { ...base, result: "decrypt-failed" });
          continue;
        }
        const payload = parseCommandPayload(plain);
        if (!payload) {
          traceFocus(deps, { ...base, result: "malformed" });
          continue;
        }
        base.sessionId = payload.sessionId;
        base.kind = payload.kind;
        if (!COMMAND_KINDS_ALLOWED.has(payload.kind)) {
          traceFocus(deps, { ...base, result: "bad-kind" });
          continue;
        }
        if (!commandIsFresh(payload.ts, now)) {
          traceFocus(deps, { ...base, result: "stale", age: now - payload.ts });
          continue;
        }
        if (seenCommandNonces.has(payload.nonce)) {
          traceFocus(deps, { ...base, result: "replay" });
          continue;
        }
        rememberBounded(seenCommandNonces, payload.nonce, SEEN_NONCES_MAX);
        if (entries === null)
          entries = await readRecords();
        const entry = entries.find((e) => e.sessionId === payload.sessionId);
        if (!entry) {
          traceFocus(deps, { ...base, result: "unknown-session" });
          continue;
        }
        const target = `${payload.kind}|${payload.sessionId}${REPLY_COMMAND_KINDS.has(payload.kind) ? `|${String(payload.mid)}` : ""}`;
        if (batchTargets.has(target)) {
          traceFocus(deps, { ...base, result: "duplicate", why: "batch" });
          continue;
        }
        batchTargets.add(target);
        const agent = recordAgent(entry.rec);
        const adapter = deps.adapters ? deps.adapters.find((a) => a.kind === agent) ?? adapterFor(agent) : adapterFor(agent);
        if (payload.kind === INTERRUPT_COMMAND_KIND) {
          const result = await interruptSession(adapter, payload.sessionId, entry.rec, now, deps);
          traceFocus(deps, { ...base, agent, result });
          continue;
        }
        if (REPLY_COMMAND_KINDS.has(payload.kind)) {
          const dir = deps.replySessionsDir ?? (lanRunningUnderTest() ? undefined : SESSIONS_DIR);
          if (agent !== "antigravity" && agent !== "opencode" || !dir) {
            const mid = replyMessageId(payload.mid);
            if (dir && mid && payload.kind === "send-message" && !await receiptOf(dir, payload.sessionId, mid)) {
              await writeReceipt(dir, payload.sessionId, mid, "x");
              await (deps.publishRepliesFn ?? ((id, d) => publishReplyReceipts(config, id, d)))(payload.sessionId, dir).catch(() => {});
            }
            traceFocus(deps, { ...base, agent, result: "unsupported" });
            continue;
          }
          const result = await handleReplyCommand(payload.kind, payload.sessionId, entry.rec, payload, { sessionsDir: dir, now, ...deps.replyDeps });
          if (result !== "malformed") {
            await (deps.publishRepliesFn ?? ((id, d) => publishReplyReceipts(config, id, d)))(payload.sessionId, dir).catch(() => {});
          }
          traceFocus(deps, { ...base, agent, result, mid: payload.mid });
          continue;
        }
        if (!adapter.locateTuiPid) {
          traceFocus(deps, { ...base, agent, result: "unsupported" });
          continue;
        }
        let reason;
        const pid = await adapter.locateTuiPid({ sessionId: payload.sessionId, record: entry.rec }, { note: (r) => {
          reason = r;
        } });
        if (typeof pid !== "number" || !Number.isFinite(pid)) {
          const result = reason === "ambiguous" ? "ambiguous" : "no-candidate";
          traceFocus(deps, { ...base, agent, result, reason: reason ?? "no-candidate" });
          continue;
        }
        const outcome = await focus(pid, { agent, record: entry.rec, sessionId: payload.sessionId });
        if (outcome.ok) {
          focused += 1;
          const releasedTuiInput = await releaseFocusedTuiUserInputHold(config, payload.sessionId, now, deps).catch(() => false);
          traceFocus(deps, {
            ...base,
            agent,
            pid,
            result: "focused",
            via: outcome.via,
            reason: outcome.reason ?? reason,
            ...releasedTuiInput ? { releasedTuiInput: true } : {}
          });
          continue;
        }
        const result = outcome.reason === "herdr-ambiguous" ? "ambiguous" : outcome.reason === "osascript-failed" ? "osascript-failed" : outcome.reason === "unsupported" ? "unsupported" : "no-candidate";
        const focusReason = outcome.reason === "herdr-cli-failed" || outcome.reason === "herdr-ambiguous" ? outcome.reason : reason;
        traceFocus(deps, { ...base, agent, pid, result, why: outcome.reason, reason: focusReason });
      } catch {
        traceFocus(deps, { ...base, result: "no-candidate", why: "error" });
      }
    }
    return focused;
  } catch {
    return 0;
  }
}
var drainChain = Promise.resolve();
function enqueueDrainCommands(config, deps = {}) {
  const run = () => drainCommands(config, deps);
  const next = drainChain.then(run, run);
  drainChain = next.catch(() => {});
  return next;
}
var LAN_COMMAND_ID_PREFIX = "lan:";
function acceptLanCommand(command, deps = {}) {
  try {
    if (commandBuffer.length >= COMMAND_BUFFER_MAX)
      return Promise.resolve(0);
    commandBuffer.push({ id: `${LAN_COMMAND_ID_PREFIX}${command.nonce}`, blob: command.blob });
    return enqueueDrainCommands(command.config, deps).catch(() => 0);
  } catch {
    return Promise.resolve(0);
  }
}
var LAN_ANSWER_ECHO_DELAY_MS = scaled(5000, timeScale());
function acceptLanAnswer(answer, deps = {}) {
  try {
    const resolve = deps.resolveFn ?? ((config, requestId) => resolveOnRelay(config, requestId, fetch));
    const delayMs = deps.delayMs ?? LAN_ANSWER_ECHO_DELAY_MS;
    const sleep = deps.sleep ?? ((ms) => new Promise((done) => {
      const timer = setTimeout(done, ms);
      timer.unref?.();
    }));
    return (delayMs > 0 ? sleep(delayMs) : Promise.resolve()).then(() => resolve(answer.config, answer.requestId)).catch(() => {
      traceFocus(deps, { event: "lan", result: "echo-failed", requestId: answer.requestId });
    });
  } catch {
    return Promise.resolve();
  }
}
function machineName(config) {
  return config.machineName ?? hostname().replace(/\.local$/, "");
}
async function readAllRecordEntries() {
  try {
    const files = await readdir14(SESSIONS_DIR);
    const out = [];
    for (const f of files) {
      if (!f.endsWith(".json"))
        continue;
      try {
        out.push({ sessionId: basename9(f, ".json"), rec: JSON.parse(await readFile14(`${SESSIONS_DIR}/${f}`, "utf8")) });
      } catch {}
    }
    return out;
  } catch {
    return [];
  }
}
async function readAllRecords() {
  return (await readAllRecordEntries()).map((e) => e.rec);
}
async function buildProvisionalBlob(d, machine, blobAgentFields, e2eKey, at) {
  const branch = sessionBranch({ cwd: d.cwd });
  const base = {
    status: d.idle === true ? "done" : "working",
    title: d.title ?? "",
    machine,
    label: d.label,
    ...blobAgentFields,
    ...typeof at === "number" && Number.isFinite(at) ? { at } : {},
    ...typeof d.folderKey === "string" && d.folderKey.length > 0 ? { folderKey: d.folderKey } : {},
    ...branch ? { branch } : {},
    ...sidField(d.sessionId)
  };
  const dbg = appendCodexBridgeMarker(blobAgentFields.agent === "codex" ? formatPlanPickerDebug({
    event: "discover",
    classifier: d.idle === true ? "done" : "work",
    marker: "0",
    by: "wd"
  }) : undefined, codexBridgeIsDown());
  return encryptBlob(e2eKey, appendFittedPlanAndDebug(base, undefined, dbg));
}
function buildProvisionalEnvelope(sessionId, blob, now, idle) {
  return { v: 2, sessionId, op: idle ? "done" : "start", prio: 0, ts: now, blob };
}
function buildStartEnvelope(sessionId, blob, now) {
  return buildProvisionalEnvelope(sessionId, blob, now, false);
}
function buildProvisionalRecord(d, machine, blob, blobAgentFields, now, pairingId, idle = false) {
  const gitDir = resolveGitDir(d.cwd);
  return {
    pid: d.pid,
    machine,
    label: d.label,
    ...typeof d.folderKey === "string" && d.folderKey.length > 0 ? { folderKey: d.folderKey } : {},
    ...typeof d.cwd === "string" && d.cwd.length > 0 ? { cwd: d.cwd } : {},
    ...gitDir ? { gitDir } : {},
    ts: now,
    lastEvent: idle ? "done" : "sessionStart",
    op: idle ? "done" : "start",
    ...idle ? { sentDone: true } : {},
    prio: 0,
    blob,
    provisional: true,
    ...typeof d.cwd === "string" && d.cwd.length > 0 ? { tuiCwd: d.cwd } : {},
    ...typeof d.startedAt === "number" && Number.isFinite(d.startedAt) ? { tuiStartedAt: d.startedAt } : {},
    ...typeof d.title === "string" && d.title.length > 0 ? { title: d.title } : {},
    ...blobAgentFields,
    ...blobAgentFields.agent === "codex" ? { dbg: appendCodexBridgeMarker(formatPlanPickerDebug({
      event: "discover",
      classifier: idle ? "done" : "work",
      marker: "0",
      by: "wd"
    }), codexBridgeIsDown()) } : {},
    ...typeof pairingId === "string" && pairingId.length > 0 ? { pairingId } : {}
  };
}
async function discoverLiveSessions(config, deps = {}) {
  const adapters = deps.adapters ?? allAdapters;
  const post = deps.post ?? ((body, detail) => postEvent(config, body, { detail }));
  const readRecords = deps.readRecords ?? readAllRecords;
  const writeRecord = deps.writeRecord ?? ((sessionId, rec) => atomicWrite(`${SESSIONS_DIR}/${sessionId}.json`, JSON.stringify(rec), 384));
  const now = deps.now ?? Date.now;
  const machine = machineName(config);
  const known = await readRecords();
  for (const adapter of adapters) {
    if (!adapter.discoverLive)
      continue;
    let discovered;
    try {
      discovered = await adapter.discoverLive(known);
    } catch {
      continue;
    }
    for (const d of discovered) {
      const ts = now();
      const idle = d.idle === true;
      const blob = await buildProvisionalBlob(d, machine, adapter.blobAgentFields, config.e2eKey, Math.floor(ts / 1000));
      const detail = {};
      const outcome = await post(buildProvisionalEnvelope(d.sessionId, blob, ts, idle), detail);
      traceFocus(deps, {
        event: "provisional-create",
        sessionId: d.sessionId,
        op: idle ? "done" : "start",
        outcome,
        status: detail.status,
        error: detail.error,
        ms: detail.ms
      });
      if (outcome === "revoked")
        continue;
      await writeRecord(d.sessionId, buildProvisionalRecord(d, machine, blob, adapter.blobAgentFields, ts, config.pairingId, idle));
    }
  }
}
function recordAgent(record) {
  return agentKindOf(record.agent);
}
function provisionalsCoveredByReal(entries, adapters = allAdapters) {
  const discoveryCapable = new Set(adapters.filter((a) => typeof a.discoverLive === "function").map((a) => a.kind));
  const realPids = new Set(entries.filter((e) => e.rec.provisional !== true && discoveryCapable.has(recordAgent(e.rec)) && typeof e.rec.pid === "number").map((e) => e.rec.pid));
  return entries.filter((e) => e.rec.provisional === true && typeof e.rec.pid === "number" && realPids.has(e.rec.pid)).map((e) => e.sessionId);
}
async function reconcileProvisionalsSweep(config, deps = {}) {
  const post = deps.post ?? ((body, detail) => postEvent(config, body, { detail }));
  const readEntries = deps.readEntries ?? readAllRecordEntries;
  const deleteRecord = deps.deleteRecord ?? ((sessionId) => unlink9(`${SESSIONS_DIR}/${sessionId}.json`).catch(() => {}));
  const now = deps.now ?? Date.now;
  const entries = await readEntries();
  for (const sessionId of provisionalsCoveredByReal(entries, deps.adapters ?? allAdapters)) {
    const detail = {};
    const outcome = await post(buildEndEnvelope(sessionId, now()), detail);
    traceFocus(deps, { event: "provisional-end", sessionId, by: "sweep", outcome, status: detail.status, error: detail.error, ms: detail.ms });
    if (outcome === "delivered")
      await deleteRecord(sessionId);
  }
}
async function decisionHoldIsLive(sessionId, now, deps = {}) {
  try {
    const readHold = deps.readDecisionHoldFn ?? (lanRunningUnderTest() ? async () => null : (id) => readDecisionHoldAt(SESSIONS_DIR, id));
    const hold = await readHold(sessionId);
    const alive = hold && typeof hold.pid === "number" ? (deps.holdPidAliveFn ?? pidAlive)(hold.pid) : false;
    return stateHoldLive(hold, alive, now);
  } catch {
    return false;
  }
}
var INTERRUPT_TAIL_BYTES = 8 * 1024;
var WORKING_STALE_MS = 20000;
var INTERRUPT_DONE_MAX_ATTEMPTS = 5;
function tailShowsInterrupt(tail, agent) {
  return adapterFor(agent).detectInterrupt(tail);
}
function shouldInterruptCheck(record, now) {
  if (typeof record.transcript !== "string" || record.transcript.length === 0)
    return false;
  if (record.lastEvent === "needsAttention")
    return true;
  if (record.lastEvent === "working") {
    return typeof record.ts === "number" && now - record.ts > WORKING_STALE_MS;
  }
  return false;
}
function devinDbMtimeMs() {
  const db = devinSessionsDb();
  let m = 0;
  for (const p of [db, `${db}-wal`]) {
    try {
      m = Math.max(m, statSync4(p).mtimeMs);
    } catch {}
  }
  return m;
}
var DEVIN_REJECT_SETTLE_S = 3;
function devinTurnRejected(sessionId, record, now, rejectedAt = devinRejectedAt, dbMtimeMs = devinDbMtimeMs) {
  if (record.lastEvent !== "needsAttention" && record.lastEvent !== "working")
    return false;
  if (typeof record.ts !== "number" || dbMtimeMs() < record.ts)
    return false;
  const at = rejectedAt(sessionId);
  return at !== undefined && at >= Math.floor(record.ts / 1000) && Math.floor(now / 1000) - at >= DEVIN_REJECT_SETTLE_S;
}
function doneSettledRecord(record) {
  return { ...record, lastEvent: "done", sentDone: true, op: "done", prio: 0, doneAttempts: undefined };
}
async function correctInterrupt(config, path, sessionId, record, now, deps = {}) {
  const post = deps.post ?? ((body, detail) => postEvent(config, body, { detail }));
  const readTail = deps.readTail ?? ((p, bytes) => readSuffix(p, bytes));
  const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
  const clock = deps.now ?? Date.now;
  try {
    const agent = recordAgent(record);
    if (agent === "devin") {
      if (!devinTurnRejected(sessionId, record, now, deps.devinRejectedAt, deps.devinDbMtimeMs))
        return "uncorrected";
    } else {
      if (!shouldInterruptCheck(record, now))
        return "uncorrected";
      let tail;
      try {
        tail = await readTail(record.transcript, INTERRUPT_TAIL_BYTES);
      } catch {
        return "uncorrected";
      }
      if (!tailShowsInterrupt(tail, agent))
        return "uncorrected";
    }
    if (await decisionHoldIsLive(sessionId, now, deps)) {
      traceFocus(deps, { event: "interrupt", sessionId, outcome: "held", delivered: false, held: true });
      return "uncorrected";
    }
    const attempts = effectiveDoneAttempts(record, sessionId);
    if (attempts >= INTERRUPT_DONE_MAX_ATTEMPTS) {
      try {
        await writeRecord(path, doneSettledRecord(record));
        clearDoneAttempts(sessionId);
      } catch {}
      traceFocus(deps, { event: "interrupt", sessionId, outcome: "capped", attempts, delivered: false, held: false });
      return "pending";
    }
    const doneNow = clock();
    const outcome = await postWatchdogDone(config, sessionId, record, await buildDoneEnvelope(sessionId, record, doneNow, config.e2eKey, agent, Math.floor(doneNow / 1000)), post, {}, deps);
    traceFocus(deps, {
      event: "interrupt",
      sessionId,
      outcome,
      attempts,
      delivered: outcome === "delivered",
      held: false
    });
    if (outcome === "revoked")
      return "revoked";
    if (outcome === "delivered") {
      try {
        await writeRecord(path, doneSettledRecord(record));
      } catch {}
      clearDoneAttempts(sessionId);
      return "corrected";
    }
    noteDoneAttempt(sessionId, attempts + 1);
    try {
      await writeRecord(path, { ...record, doneAttempts: attempts + 1 });
    } catch {}
    return "pending";
  } catch {
    return "uncorrected";
  }
}
function shouldPendingApprovalCheck(record, adapter) {
  if (!adapter.tailShowsPendingApproval)
    return false;
  if (typeof record.transcript !== "string" || record.transcript.length === 0)
    return false;
  if (record.lastEvent === "needsAttention")
    return false;
  if (record.lastEvent === "done" || record.op === "done")
    return false;
  return true;
}
async function correctPendingApproval(config, path, sessionId, record, now, deps = {}) {
  const post = deps.post ?? ((body) => postEvent(config, body));
  const readTail = deps.readTail ?? ((p, bytes) => readSuffix(p, bytes));
  const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
  const clock = deps.now ?? Date.now;
  try {
    const agent = recordAgent(record);
    const adapter = adapterFor(agent);
    if (!shouldPendingApprovalCheck(record, adapter))
      return "uncorrected";
    let tail;
    try {
      tail = await readTail(record.transcript, INTERRUPT_TAIL_BYTES);
    } catch {
      return "uncorrected";
    }
    if (!adapter.tailShowsPendingApproval(tail))
      return "uncorrected";
    const detail = adapter.tailPendingAttentionDetail?.(tail);
    const attentionKind = adapter.tailPendingAttentionKind?.(tail);
    const attnNow = clock();
    const envelope = await buildNeedsAttentionEnvelope(sessionId, record, attnNow, config.e2eKey, agent, Math.floor(attnNow / 1000), detail, attentionKind);
    const outcome = await post(envelope);
    if (outcome === "revoked")
      return "revoked";
    if (outcome !== "delivered")
      return "uncorrected";
    try {
      const next = {
        ...record,
        lastEvent: "needsAttention",
        op: "update",
        prio: 1,
        sentDone: false,
        ...typeof envelope.blob === "string" ? { blob: envelope.blob } : {},
        attentionKind
      };
      await writeRecord(path, next);
    } catch {}
    return "corrected";
  } catch {
    return "uncorrected";
  }
}
function shouldIdleProvisionalCheck(record, adapter) {
  if (!adapter.pidTurnActive)
    return false;
  if (record.provisional !== true)
    return false;
  if (record.op === "done" || record.lastEvent === "done")
    return false;
  if (typeof record.pid !== "number" || !Number.isFinite(record.pid))
    return false;
  return true;
}
async function correctIdleProvisional(config, path, sessionId, record) {
  try {
    const agent = recordAgent(record);
    const adapter = adapterFor(agent);
    if (!shouldIdleProvisionalCheck(record, adapter))
      return "uncorrected";
    let active = false;
    try {
      active = await adapter.pidTurnActive(record.pid);
    } catch {}
    if (active)
      return "uncorrected";
    const idleNow = Date.now();
    const outcome = await postWatchdogDone(config, sessionId, record, await buildDoneEnvelope(sessionId, record, idleNow, config.e2eKey, agent, Math.floor(idleNow / 1000)), (body, detail) => postEvent(config, body, { detail }));
    if (outcome === "revoked")
      return "revoked";
    if (outcome !== "delivered")
      return "uncorrected";
    try {
      const next = { ...record, lastEvent: "done", sentDone: true, op: "done" };
      await atomicWrite(path, JSON.stringify(next), 384);
    } catch {}
    return "corrected";
  } catch {
    return "uncorrected";
  }
}
var CLAUDE_IDLE_REAP_MS = 1800000;
var CLAUDE_AWAITING_PROMPT_REAP_MS = 20000;
var CLAUDE_IDLE_REAP_MAX_ATTEMPTS = 5;
function transcriptMtimeMsDefault(path) {
  try {
    return statSync4(path).mtimeMs;
  } catch {
    return;
  }
}
function isClaudeIdleReapEligible(record, now, transcriptMtimeMs = transcriptMtimeMsDefault) {
  const agent = recordAgent(record);
  if (agent !== "claude" && agent !== "cursor" && agent !== "antigravity" && agent !== "devin")
    return false;
  if (record.provisional === true)
    return false;
  return idleReapAgeEligible(record, now, transcriptMtimeMs, record.awaitingPrompt === true ? CLAUDE_AWAITING_PROMPT_REAP_MS : CLAUDE_IDLE_REAP_MS);
}
var ANTIGRAVITY_SETTLE_GRACE_MS = 1e4;
function antigravityRunSettled(sessionId, record, now, probe = antigravityRunStatus) {
  if (recordAgent(record) !== "antigravity")
    return false;
  if (record.lastEvent !== "working" && record.lastEvent !== "sessionStart")
    return false;
  if (typeof record.ts !== "number" || now - record.ts < ANTIGRAVITY_SETTLE_GRACE_MS)
    return false;
  const run = probe(sessionId, typeof record.transcript === "string" && record.transcript ? record.transcript : undefined);
  if (run?.status !== "CASCADE_RUN_STATUS_IDLE" || run.notFullyIdle === true)
    return false;
  if (!(run.readAt > record.ts))
    return false;
  const thisTurnInput = typeof run.lastUserInputMs === "number" && typeof record.turnStartedAt === "number" && run.lastUserInputMs >= record.turnStartedAt * 1000 - ANTIGRAVITY_TURN_INPUT_SLACK_MS;
  if (typeof run.lastUserInputMs === "number" && typeof record.turnStartedAt === "number" && !thisTurnInput)
    return false;
  return typeof run.lastModifiedMs === "number" && run.lastModifiedMs >= record.ts || thisTurnInput;
}
var ANTIGRAVITY_TURN_INPUT_SLACK_MS = 5000;
async function antigravityTurnContinuing(sessionId, now, dir = SESSIONS_DIR) {
  if (dir === SESSIONS_DIR && lanRunningUnderTest())
    return false;
  try {
    if (await antigravityStopRequested(dir, sessionId, now))
      return true;
    if (await nudgedRecently(dir, sessionId, now))
      return true;
    return Object.values(await readReceipts(dir, sessionId)).includes("w");
  } catch {
    return true;
  }
}
var ANTIGRAVITY_SETTLE_TICK_MS = scaled(1e4, timeScale());
async function antigravitySettleTick(config, deps = {}) {
  const dir = deps.dir ?? SESSIONS_DIR;
  let files = [];
  try {
    files = await readdir14(dir);
  } catch {
    return 0;
  }
  let active = 0;
  for (const file of files) {
    if (!file.endsWith(".json"))
      continue;
    const path = `${dir}/${file}`;
    const record = await readRecordAt(path);
    if (!record || recordAgent(record) !== "antigravity" || isDoneState(record))
      continue;
    if (record.lastEvent !== "working" && record.lastEvent !== "sessionStart")
      continue;
    active++;
    await (deps.reap ?? correctIdleClaude)(config, path, basename9(file, ".json"), record, (deps.now ?? Date.now)()).catch(() => "uncorrected");
  }
  return active;
}
function antigravityOwnerGone(record, alive = pidAlive) {
  return recordAgent(record) === "antigravity" && !isDoneState(record) && antigravitySurface(record.transcript) === "cli" && typeof record.pid === "number" && !alive(record.pid);
}
function idleReapAgeEligible(record, now, transcriptMtimeMs = transcriptMtimeMsDefault, idleMs = CLAUDE_IDLE_REAP_MS) {
  if (record.lastEvent !== "working" && record.lastEvent !== "sessionStart")
    return false;
  if (typeof record.ts !== "number")
    return false;
  if (now - record.ts < idleMs)
    return false;
  if (typeof record.transcript === "string" && record.transcript.length > 0) {
    try {
      const m = transcriptMtimeMs(record.transcript);
      if (typeof m === "number" && Number.isFinite(m) && now - m < idleMs)
        return false;
    } catch {}
  }
  return true;
}
async function correctIdleClaude(config, path, sessionId, record, now, deps = {}) {
  if (idleReapInFlight.has(sessionId))
    return "uncorrected";
  idleReapInFlight.add(sessionId);
  try {
    return await correctIdleOnce(config, path, sessionId, record, now, deps);
  } finally {
    idleReapInFlight.delete(sessionId);
  }
}
var idleReapInFlight = new Set;
async function correctIdleOnce(config, path, sessionId, record, now, deps) {
  const post = deps.post ?? ((body, detail) => postEvent(config, body, { detail }));
  const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
  const clock = deps.now ?? Date.now;
  const reread = deps.readRecord ?? readRecordAt;
  const snapshot = record;
  const unmoved = async () => {
    try {
      const fresh = await reread(path);
      return fresh !== null && !recordMovedSince(snapshot, fresh);
    } catch {
      return false;
    }
  };
  try {
    const agent = recordAgent(record);
    if (agent === "codex") {
      if (record.provisional === true || !idleReapAgeEligible(record, now) || typeof record.transcript !== "string" || record.transcript.length === 0)
        return "uncorrected";
      let tuiPid = typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid) ? record.tuiPid : undefined;
      if (tuiPid === undefined) {
        const locate = deps.locateTuiPid ?? locateCodexOwnedTui;
        try {
          tuiPid = await locate(sessionId, record);
        } catch {
          return "uncorrected";
        }
      }
      if (typeof tuiPid !== "number" || !Number.isFinite(tuiPid) || !(deps.pidAlive ?? pidAlive)(tuiPid)) {
        return "uncorrected";
      }
      const transcript = record.transcript;
      const active = deps.codexTurnActive ?? (async (_pid, path) => {
        const tail = await readSuffix(path, 8 * 1024);
        return codexTurnActiveFromTail(tail, Date.now() - statSync4(path).mtimeMs);
      });
      try {
        if (await active(tuiPid, transcript))
          return "uncorrected";
      } catch {
        return "uncorrected";
      }
      record = { ...record, tuiPid };
    } else if (agent === "antigravity") {
      if (!isClaudeIdleReapEligible(record, now) && !antigravityOwnerGone(record, deps.pidAlive)) {
        if (!antigravityRunSettled(sessionId, record, now, deps.antigravityRunStatus))
          return "uncorrected";
        if (await (deps.antigravityTurnContinuing ?? antigravityTurnContinuing)(sessionId, now))
          return "uncorrected";
      }
    } else if (!isClaudeIdleReapEligible(record, now)) {
      return "uncorrected";
    }
    if (await decisionHoldIsLive(sessionId, now, deps))
      return "uncorrected";
    const attempts = effectiveDoneAttempts(record, sessionId);
    if (attempts >= CLAUDE_IDLE_REAP_MAX_ATTEMPTS) {
      if (!await unmoved())
        return "uncorrected";
      try {
        await writeRecord(path, { ...record, lastEvent: "done", sentDone: true, op: "done", doneAttempts: undefined, awaitingPrompt: undefined });
        clearDoneAttempts(sessionId);
      } catch {}
      return "pending";
    }
    if (!await unmoved())
      return "uncorrected";
    const doneNow = clock();
    const envelope = await buildDoneEnvelope(sessionId, record, doneNow, config.e2eKey, agent, Math.floor(record.ts / 1000));
    const outcome = await postWatchdogDone(config, sessionId, record, envelope, post, {}, deps);
    if (outcome === "revoked")
      return "revoked";
    if (!await unmoved()) {
      clearDoneAttempts(sessionId);
      return "uncorrected";
    }
    if (outcome === "delivered") {
      const blob = agent === "antigravity" ? { blob: envelope.blob } : {};
      try {
        await writeRecord(path, { ...record, ...blob, lastEvent: "done", sentDone: true, op: "done", doneAttempts: undefined, awaitingPrompt: undefined });
      } catch {}
      clearDoneAttempts(sessionId);
      return "corrected";
    }
    noteDoneAttempt(sessionId, attempts + 1);
    try {
      await writeRecord(path, { ...record, doneAttempts: attempts + 1 });
    } catch {}
    return "pending";
  } catch {
    return "uncorrected";
  }
}
var PENDING_DONE_FAST_ATTEMPTS = 5;
var PENDING_DONE_GRACE_MS = 4000;
var PENDING_DONE_POST_TIMEOUT_MS = 5000;
function shouldPendingDoneCheck(record) {
  if (record.donePending !== true)
    return false;
  if (record.provisional === true)
    return false;
  return true;
}
var activeCourier;
function courierOwns(sessionId) {
  return activeCourier?.owns(sessionId) ?? false;
}
async function courierOwnsNow(sessionId) {
  return courierOwns(sessionId) || (await sessionFrameFiles(sessionId)).length > 0;
}
async function recordWrittenRecently(path) {
  let mtimeMs;
  try {
    mtimeMs = (await lstat4(path)).mtimeMs;
  } catch {
    return true;
  }
  return Math.abs(Date.now() - mtimeMs) < PENDING_DONE_GRACE_MS;
}
var COURIER_STOP_CAP_MS = 1000;
async function shutdownCourier(courier = activeCourier) {
  if (!courier)
    return;
  let cap;
  await Promise.race([courier.stop(), new Promise((r) => {
    cap = setTimeout(r, COURIER_STOP_CAP_MS);
  })]);
  clearTimeout(cap);
}
async function correctPendingDone(config, path, sessionId, record, now, deps = {}) {
  const post = deps.post ?? ((body, detail) => postEvent(config, body, { timeoutMs: PENDING_DONE_POST_TIMEOUT_MS, detail }));
  const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
  const reread = deps.readRecord ?? readRecordAt;
  const freshRecord = async () => {
    try {
      return await reread(path);
    } catch {
      return null;
    }
  };
  const clock = deps.now ?? Date.now;
  try {
    if (!shouldPendingDoneCheck(record))
      return "uncorrected";
    if (deps.courierOwns ? deps.courierOwns(sessionId) : await courierOwnsNow(sessionId))
      return "pending";
    const age = now - record.ts;
    if (age >= 0 && age < PENDING_DONE_GRACE_MS)
      return "pending";
    if (await decisionHoldIsLive(sessionId, now, deps)) {
      traceFocus(deps, { event: "pending-done", sessionId, outcome: "held", delivered: false, held: true });
      return "pending";
    }
    const agent = recordAgent(record);
    const settled = {
      ...record,
      lastEvent: "done",
      sentDone: true,
      op: "done",
      donePending: undefined,
      doneAttempts: undefined
    };
    const attempts = effectiveDoneAttempts(record, sessionId);
    const slow = attempts >= PENDING_DONE_FAST_ATTEMPTS;
    if (slow && !resendAllowed(now))
      return "pending";
    const at = typeof record.ts === "number" && Number.isFinite(record.ts) ? Math.floor(record.ts / 1000) : undefined;
    const detail = {};
    const outcome = await postWatchdogDone(config, sessionId, record, await buildDoneEnvelope(sessionId, record, clock(), config.e2eKey, agent, at), post, detail, deps);
    const backoffMs = slow && outcome !== "revoked" ? noteResend(outcome === "delivered", now) : undefined;
    traceFocus(deps, {
      event: "pending-done",
      sessionId,
      outcome,
      attempts,
      delivered: outcome === "delivered",
      at,
      status: detail.status,
      error: detail.error,
      ms: detail.ms,
      ...backoffMs === undefined ? {} : { backoffMs }
    });
    if (outcome === "revoked")
      return "revoked";
    if (outcome === "delivered") {
      const write = pendingDoneSettleWrite(record, await freshRecord(), settled);
      if (write) {
        try {
          await writeRecord(path, write);
        } catch {}
      }
      clearDoneAttempts(sessionId);
      return "corrected";
    }
    const retry = pendingDoneRetryWrite(record, await freshRecord(), attempts + 1);
    noteDoneAttempt(sessionId, attempts + 1);
    if (retry) {
      try {
        await writeRecord(path, retry);
      } catch {}
    }
    return "pending";
  } catch {
    return "uncorrected";
  }
}
var PENDING_UPDATE_POST_TIMEOUT_MS = PENDING_DONE_POST_TIMEOUT_MS;
var RESEND_BACKOFF_MAX_MS = scaled(60000, timeScale());
function resendBackoffMs(failures) {
  return failures <= 0 ? 0 : Math.min(POLL_MS * 2 ** (failures - 1), RESEND_BACKOFF_MAX_MS);
}
var resendBackoff = { failures: 0, nextAt: 0 };
function resendAllowed(now) {
  return now >= resendBackoff.nextAt;
}
function noteResend(delivered, now) {
  resendBackoff.failures = delivered ? 0 : resendBackoff.failures + 1;
  const wait = resendBackoffMs(resendBackoff.failures);
  resendBackoff.nextAt = delivered ? 0 : now + wait;
  return wait;
}
function resetResendBackoff() {
  resendBackoff.failures = 0;
  resendBackoff.nextAt = 0;
}
function shouldPendingUpdateCheck(record) {
  return record.updatePending === true && record.op !== "done" && record.lastEvent !== "done" && typeof record.ts === "number" && Number.isFinite(record.ts);
}
async function correctPendingUpdate(config, path, sessionId, record, now, deps = {}) {
  const post = deps.post ?? ((body, detail) => postEvent(config, body, { timeoutMs: PENDING_UPDATE_POST_TIMEOUT_MS, detail }));
  const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
  const reread = deps.readRecord ?? readRecordAt;
  try {
    if (!shouldPendingUpdateCheck(record) || !resendAllowed(now))
      return "uncorrected";
    if ((deps.courierOwns ?? courierOwns)(sessionId))
      return "uncorrected";
    if (await decisionHoldIsLive(sessionId, now, deps))
      return "uncorrected";
    const fresh = await reread(path);
    if (!fresh || recordMovedSince(record, fresh) || !shouldPendingUpdateCheck(fresh))
      return "uncorrected";
    const envelope = buildHeartbeatEnvelope(sessionId, fresh, (deps.now ?? Date.now)(), config.pairingId);
    if (!envelope) {
      await writeRecord(path, { ...fresh, updatePending: undefined });
      return "uncorrected";
    }
    const detail = {};
    const outcome = await post(envelope, detail);
    const delivered = outcome === "delivered";
    const backoffMs = outcome === "revoked" ? undefined : noteResend(delivered, now);
    traceFocus(deps, {
      event: "pending-update",
      sessionId,
      outcome,
      delivered,
      op: fresh.op,
      lastEvent: fresh.lastEvent,
      status: detail.status,
      error: detail.error,
      ms: detail.ms,
      backoffMs
    });
    if (outcome === "revoked")
      return "revoked";
    if (!delivered)
      return "pending";
    const after = await reread(path);
    if (after && !recordMovedSince(fresh, after) && after.updatePending === true) {
      try {
        await writeRecord(path, { ...after, updatePending: undefined });
      } catch {}
    }
    return "corrected";
  } catch {
    return "uncorrected";
  }
}
function shouldReseal(record, pairingId) {
  return typeof record.pairingId === "string" && record.pairingId.length > 0 && record.pairingId !== pairingId && typeof record.ts === "number" && Number.isFinite(record.ts);
}
async function resealForPairing(config, path, sessionId, record, now, deps = {}) {
  const post = deps.post ?? ((body, detail) => postEvent(config, body, { timeoutMs: PENDING_UPDATE_POST_TIMEOUT_MS, detail }));
  const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
  const reread = deps.readRecord ?? readRecordAt;
  try {
    if (!shouldReseal(record, config.pairingId) || !resendAllowed(now))
      return "uncorrected";
    if (await decisionHoldIsLive(sessionId, now, deps))
      return "uncorrected";
    const fresh = await reread(path);
    if (!fresh || recordMovedSince(record, fresh) || !shouldReseal(fresh, config.pairingId))
      return "uncorrected";
    const envelope = await buildTitleRepairEnvelope(sessionId, fresh, typeof fresh.title === "string" ? fresh.title : "", (deps.now ?? Date.now)(), config.e2eKey, recordAgent(fresh), Math.floor(fresh.ts / 1000));
    const detail = {};
    const outcome = await post(envelope, detail);
    const delivered = outcome === "delivered";
    const backoffMs = outcome === "revoked" ? undefined : noteResend(delivered, now);
    traceFocus(deps, {
      event: "reseal",
      sessionId,
      outcome,
      delivered,
      op: fresh.op,
      lastEvent: fresh.lastEvent,
      status: detail.status,
      error: detail.error,
      ms: detail.ms,
      backoffMs
    });
    if (outcome === "revoked")
      return "revoked";
    if (!delivered)
      return "pending";
    const after = await reread(path);
    if (after && !recordMovedSince(fresh, after) && shouldReseal(after, config.pairingId)) {
      try {
        await writeRecord(path, { ...after, blob: envelope.blob, pairingId: config.pairingId, updatePending: undefined });
      } catch {}
    }
    return "corrected";
  } catch {
    return "uncorrected";
  }
}
var RETIRE_AFTER_MS = PLAN_PICKER_PENDING_MAX_MS + 15 * 60000;
function isRetireEligible(record, now) {
  if (typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt))
    return false;
  if (record.provisional === true && record.agent !== "codex")
    return false;
  if (record.op !== "done" && record.lastEvent !== "done")
    return false;
  if (typeof record.ts !== "number")
    return false;
  return now - record.ts >= RETIRE_AFTER_MS;
}
async function retireDoneStale(config, path, sessionId, record, now, deps = {}) {
  const post = deps.post ?? ((body) => postEvent(config, body));
  const deleteRecord = deps.deleteRecord ?? ((p) => unlink9(p).catch(() => {}));
  const writeRecord = deps.writeRecord ?? ((p, rec) => atomicWrite(p, JSON.stringify(rec), 384));
  const alive = deps.pidAlive ?? pidAlive;
  const locateTuiPid = deps.locateTuiPid ?? locateCodexOwnedTui;
  const reread = deps.readRecord ?? readRecordAt;
  const freshRecord = async () => {
    try {
      return await reread(path);
    } catch {
      return null;
    }
  };
  const breadcrumb = (outcome, tuiPid) => traceFocus(deps, {
    event: "retire",
    reason: "idle-done",
    sessionId,
    recordTs: record.ts,
    ageMs: typeof record.ts === "number" ? now - record.ts : undefined,
    tuiPid,
    outcome
  });
  try {
    if (!isRetireEligible(record, now))
      return "skip";
    let tuiPid;
    if (record.agent === "codex") {
      const cached = typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid) ? record.tuiPid : undefined;
      if (cached !== undefined && alive(cached))
        tuiPid = cached;
      if (tuiPid === undefined) {
        try {
          const located = await locateTuiPid(sessionId, record);
          if (typeof located === "number" && Number.isFinite(located) && alive(located))
            tuiPid = located;
        } catch {}
      }
    }
    const before = await freshRecord();
    if (before && (recordMovedSince(record, before) || !isRetireEligible(before, now))) {
      breadcrumb("skip-woken", tuiPid);
      return "skip";
    }
    const outcome = await post(buildEndEnvelope(sessionId, now, record, Math.floor(record.ts / 1000)));
    if (outcome === "revoked") {
      breadcrumb("revoked", tuiPid);
      return "revoked";
    }
    const after = await freshRecord();
    if (after && recordMovedSince(record, after)) {
      breadcrumb("skip-woken-post", tuiPid);
      return "skip";
    }
    heartbeatAt.delete(sessionId);
    clearDoneAttempts(sessionId);
    if (record.agent === "codex" && tuiPid !== undefined) {
      await writeRecord(path, {
        pid: tuiPid,
        machine: record.machine,
        label: record.label,
        ts: record.ts,
        agent: "codex",
        tuiPid,
        retiredAt: now
      });
    } else {
      await deleteRecord(path);
      await forgetDevinGrants(path);
    }
    const verdict = outcome === "delivered" ? "retired" : "retired-offline";
    breadcrumb(verdict, tuiPid);
    return verdict;
  } catch {
    return "skip";
  }
}
var TITLE_REPAIR_HEAD_BYTES = 128 * 1024;
function statusFromRecord(record) {
  if (record.lastEvent === "needsAttention")
    return "needsAttention";
  if (record.lastEvent === "done")
    return "done";
  return "working";
}
async function buildTitleRepairEnvelope(sessionId, record, title, now, e2eKey, agent = "codex", at, held = false) {
  const branch = sessionBranch(record);
  const base = {
    status: statusFromRecord(record),
    title,
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    ...adapterFor(agent).blobAgentFields,
    ...typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {},
    ...typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {},
    ...typeof at === "number" && Number.isFinite(at) ? { at } : {},
    ...typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {},
    ...branch ? { branch } : {},
    ...sidField(sessionId),
    ...recordVersionField(record),
    ...await carriedSessionKeys(record, e2eKey, statusFromRecord(record))
  };
  const dbg = appendCodexBridgeMarker(agent === "codex" ? record.dbg ?? formatPlanPickerDebug({
    event: "title",
    classifier: statusFromRecord(record),
    marker: record.pendingPlanPicker ? "p" : record.planPickerVerificationPending ? "v" : record.planPickerSettled ? "s" : "0",
    by: "wd"
  }) : undefined, codexBridgeIsDown());
  const blob = await encryptBlob(e2eKey, appendFittedPlanAndDebug(base, undefined, dbg));
  return { v: 2, sessionId, op: record.op ?? "update", prio: record.prio ?? 0, ts: now, blob, ...startedAtField(record), ...attentionKindField(record, held) };
}
function shouldRepairTitle(record, now = Date.now()) {
  if (record.provisional === true)
    return false;
  return adapterFor(recordAgent(record)).titleRepair?.due(record, now) === true;
}
function titleRepairedRecord(record, title, blob, pairingId) {
  return { ...record, title, blob, ...pairingId.length > 0 ? { pairingId } : {} };
}
async function repairTitle(config, path, sessionId, record, deps = {}) {
  try {
    if (!shouldRepairTitle(record))
      return "uncorrected";
    const adapter = adapterFor(recordAgent(record));
    const resolve = deps.resolve ?? adapter.titleRepair?.resolve;
    let title;
    if (resolve) {
      title = resolve(sessionId);
    } else {
      let prefix = "";
      if (typeof record.transcript === "string" && record.transcript.length > 0) {
        try {
          prefix = await readPrefix(record.transcript, TITLE_REPAIR_HEAD_BYTES);
        } catch {}
      }
      title = await adapter.title({ sessionId, prefix, input: {}, transcriptPath: record.transcript });
    }
    if (!title || title === record.title)
      return "uncorrected";
    const unmoved = async () => {
      try {
        const fresh = await readRecordAt(path);
        return fresh !== null && !recordMovedSince(record, fresh);
      } catch {
        return false;
      }
    };
    if (!await unmoved())
      return "uncorrected";
    const repairNow = Date.now();
    const held = record.attentionKind === "userInput" && await decisionHoldIsLive(sessionId, repairNow, deps);
    const envelope = await buildTitleRepairEnvelope(sessionId, record, title, repairNow, config.e2eKey, adapter.kind, Math.floor(repairNow / 1000), held);
    const outcome = await (deps.post ?? ((body) => postEvent(config, body)))(envelope);
    if (outcome === "revoked")
      return "revoked";
    if (outcome !== "delivered")
      return "uncorrected";
    try {
      if (await unmoved())
        await atomicWrite(path, JSON.stringify(titleRepairedRecord(record, title, envelope.blob, config.pairingId)), 384);
    } catch {}
    return "corrected";
  } catch {
    return "uncorrected";
  }
}
function shouldHeartbeat(record, now, lastHeartbeat, correctedThisSweep) {
  if (record.op === "done")
    return false;
  if (typeof record.doneAttempts === "number" && record.doneAttempts > 0)
    return false;
  if (isClaudeIdleReapEligible(record, now))
    return false;
  if (correctedThisSweep)
    return false;
  if (typeof record.ts !== "number")
    return false;
  if (now - record.ts < HEARTBEAT_AFTER_MS)
    return false;
  if (lastHeartbeat !== undefined && now - lastHeartbeat < HEARTBEAT_AFTER_MS)
    return false;
  return true;
}
var WAITING_HEARTBEAT_AFTER_MS = scaled(5000, timeScale());
function isWaitingSession(record) {
  if (record.op === "done" || record.lastEvent === "done")
    return false;
  return record.lastEvent === "needsAttention" || record.pendingPlanPicker === true || record.prio === 1;
}
function shouldWaitingHeartbeat(record, now, lastWaitingBeat, correctedThisSweep) {
  if (!isWaitingSession(record))
    return false;
  if (typeof record.doneAttempts === "number" && record.doneAttempts > 0)
    return false;
  if (isClaudeIdleReapEligible(record, now))
    return false;
  if (correctedThisSweep)
    return false;
  if (typeof record.ts !== "number")
    return false;
  if (now - record.ts < WAITING_HEARTBEAT_AFTER_MS)
    return false;
  if (lastWaitingBeat !== undefined && now - lastWaitingBeat < WAITING_HEARTBEAT_AFTER_MS)
    return false;
  return true;
}
var greetedPairingId;
function shouldGreetHeartbeat(record, now, pairingIsNew, correctedThisSweep) {
  if (!pairingIsNew)
    return false;
  if (record.op === "done")
    return false;
  if (typeof record.doneAttempts === "number" && record.doneAttempts > 0)
    return false;
  if (isClaudeIdleReapEligible(record, now))
    return false;
  if (correctedThisSweep)
    return false;
  if (typeof record.ts !== "number")
    return false;
  return true;
}
function heartbeatKind(record, now, lastHeartbeat, lastWaitingBeat, correctedThisSweep, pairingIsNew = false) {
  if (shouldHeartbeat(record, now, lastHeartbeat, correctedThisSweep))
    return "stale";
  if (shouldWaitingHeartbeat(record, now, lastWaitingBeat, correctedThisSweep))
    return "waiting";
  if (shouldGreetHeartbeat(record, now, pairingIsNew, correctedThisSweep))
    return "greet";
  return "none";
}
async function pruneStaleDecisionHolds(files, deps = {}) {
  const inert = lanRunningUnderTest();
  if (inert && deps.readHold === undefined && deps.removeHold === undefined)
    return 0;
  const readHold = deps.readHold ?? (inert ? async () => null : (id) => readDecisionHoldAt(SESSIONS_DIR, id));
  const removeHold = deps.removeHold ?? (inert ? async () => {} : async (id) => {
    await unlink9(`${SESSIONS_DIR}/${decisionHoldFileName(id)}`).catch(() => {});
  });
  const isAlive = deps.isAlive ?? pidAlive;
  let removed = 0;
  for (const file of files) {
    if (!file.endsWith(DECISION_HOLD_SUFFIX))
      continue;
    const sessionId = basename9(file, DECISION_HOLD_SUFFIX);
    if (sessionId.length === 0)
      continue;
    let hold = null;
    try {
      hold = await readHold(sessionId);
    } catch {
      hold = null;
    }
    if (hold && typeof hold.pid === "number" && Number.isFinite(hold.pid)) {
      let alive = true;
      try {
        alive = isAlive(hold.pid);
      } catch {
        alive = true;
      }
      if (alive)
        continue;
    }
    if (typeof hold?.requestId === "string" && deps.resolveCard) {
      Promise.resolve(deps.resolveCard(hold.requestId)).catch(() => {});
    }
    try {
      await removeHold(sessionId);
      removed++;
    } catch {}
  }
  if (removed > 0)
    traceFocus(deps, { event: "hold-prune", removed });
  return removed;
}
var waitingBeatAt;
async function sweep(config, deps = {}) {
  let files;
  try {
    files = await readdir14(SESSIONS_DIR);
  } catch {
    return { revoked: false, remaining: 0, delivered: false };
  }
  const now = Date.now();
  await pruneStaleDecisionHolds(files, config ? { resolveCard: (id) => resolveOnRelay(config, id) } : {});
  let remaining = 0;
  let delivered = false;
  const pairingIsNew = config !== null && config.pairingId !== greetedPairingId;
  let greetDelivered = false;
  const lanConfig = lanConfigFor(config);
  for (const file of files) {
    if (!file.endsWith(".json"))
      continue;
    const path = `${SESSIONS_DIR}/${file}`;
    const sessionId = basename9(file, ".json");
    let record = null;
    try {
      record = JSON.parse(await readFile14(path, "utf8"));
    } catch {
      record = null;
    }
    const verdict = classifySession(record, now, pidAlive);
    if (verdict === "keep" && record?.agent === "codex" && typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt)) {
      remaining++;
      continue;
    }
    if (verdict === "keep" && record?.agent === "antigravity" && !lanRunningUnderTest()) {
      const stranded = await sweepStrandedReplies(SESSIONS_DIR, sessionId, record);
      if (stranded.resumed)
        traceFocus({}, { event: "reply", sessionId, agent: "antigravity", result: "resumed-stranded" });
      if (stranded.refused.length > 0) {
        traceFocus({}, { event: "reply", sessionId, agent: "antigravity", result: "resume-died", reason: "agy exited before its first step", mids: stranded.refused });
      }
      if (config && (stranded.resumed || stranded.refused.length > 0)) {
        await publishReplyReceipts(config, sessionId, SESSIONS_DIR).catch(() => {});
      }
    }
    if (verdict === "keep") {
      let planVerificationHandled = false;
      if (config && record) {
        const verification = await correctPlanPickerVerification(config, path, sessionId, record, {
          ...deps.threadWaitState ? { threadWaitState: () => deps.threadWaitState(sessionId) } : {}
        });
        if (verification === "revoked")
          return { revoked: true };
        if (verification === "corrected")
          delivered = true;
        planVerificationHandled = verification === "corrected" || verification === "pending";
      }
      if (planVerificationHandled) {
        remaining++;
        continue;
      }
      let pendingDoneHandled = false;
      if (config && record) {
        const pendingDone = await correctPendingDone(config, path, sessionId, record, now);
        if (pendingDone === "revoked")
          return { revoked: true };
        if (pendingDone === "corrected")
          delivered = true;
        pendingDoneHandled = pendingDone === "corrected" || pendingDone === "pending";
      }
      if (config && record && !pendingDoneHandled && !courierOwns(sessionId)) {
        const retire = await retireDoneStale(config, path, sessionId, record, now);
        if (retire === "revoked")
          return { revoked: true };
        if (retire !== "skip") {
          if (retire === "retired")
            delivered = true;
          continue;
        }
      }
      remaining++;
      if (config && record && !pendingDoneHandled) {
        const idleFix = await correctIdleProvisional(config, path, sessionId, record);
        if (idleFix === "revoked")
          return { revoked: true };
        if (idleFix === "corrected")
          delivered = true;
        const planResolution = await correctResolvedPlanPicker(config, path, sessionId, record, {
          ...deps.threadWaitState ? { threadWaitState: () => deps.threadWaitState(sessionId) } : {},
          tuiCandidates: readAllRecords
        });
        if (planResolution === "revoked")
          return { revoked: true };
        const resolvedPlan = planResolution === "corrected";
        const planResolutionHandled = resolvedPlan || planResolution === "pending";
        if (resolvedPlan)
          delivered = true;
        const corrected = planResolutionHandled ? "uncorrected" : await correctInterrupt(config, path, sessionId, record, now);
        if (corrected === "revoked")
          return { revoked: true };
        if (corrected === "corrected")
          delivered = true;
        const interruptHandled = corrected === "corrected" || corrected === "pending";
        let flaggedAttention = false;
        if (!planResolutionHandled && !interruptHandled) {
          const attn = await correctPendingApproval(config, path, sessionId, record, now);
          if (attn === "revoked")
            return { revoked: true };
          if (attn === "corrected") {
            delivered = true;
            flaggedAttention = true;
          }
        }
        let reapedIdle = false;
        if (idleFix !== "corrected" && !planResolutionHandled && !interruptHandled && !flaggedAttention) {
          const idleClaude = await correctIdleClaude(config, path, sessionId, record, now);
          if (idleClaude === "revoked")
            return { revoked: true };
          if (idleClaude === "corrected" || idleClaude === "pending")
            reapedIdle = true;
          if (idleClaude === "corrected")
            delivered = true;
        }
        let repairedTitle = false;
        if (idleFix !== "corrected" && !planResolutionHandled && !interruptHandled && !flaggedAttention && !reapedIdle) {
          const titleFix = await repairTitle(config, path, sessionId, record);
          if (titleFix === "revoked")
            return { revoked: true };
          if (titleFix === "corrected") {
            delivered = true;
            repairedTitle = true;
          }
        }
        const netOwned = idleFix === "corrected" || planResolutionHandled || interruptHandled || flaggedAttention || reapedIdle || repairedTitle;
        let resent = false;
        if (!netOwned) {
          const reseal = await resealForPairing(config, path, sessionId, record, now);
          if (reseal === "revoked")
            return { revoked: true };
          if (reseal === "corrected")
            delivered = true;
          resent = reseal === "corrected" || reseal === "pending";
        }
        if (!netOwned && !resent) {
          const pendingUpdate = await correctPendingUpdate(config, path, sessionId, record, now);
          if (pendingUpdate === "revoked")
            return { revoked: true };
          if (pendingUpdate === "corrected")
            delivered = true;
          resent = pendingUpdate === "corrected" || pendingUpdate === "pending";
        }
        const greet = (pairingIsNew || lanHintPublisher.due(lanConfig)) && !await recordWrittenRecently(path) && !await courierOwnsNow(sessionId);
        const beatKind = heartbeatKind(record, now, heartbeatAt.get(sessionId), waitingBeatAt, netOwned || resent, greet);
        const slow = beatKind === "stale";
        if (beatKind !== "none" && !(slow && !resendAllowed(now))) {
          const held = record.attentionKind === "userInput" && await decisionHoldIsLive(sessionId, now);
          const beat = buildHeartbeatEnvelope(sessionId, record, Date.now(), config.pairingId, held);
          if (beat) {
            const detail = {};
            const outcome = await postEvent(config, beat, slow ? { timeoutMs: PENDING_UPDATE_POST_TIMEOUT_MS, detail } : {});
            if (slow && outcome !== "revoked") {
              const backoffMs = noteResend(outcome === "delivered", now);
              if (outcome !== "delivered") {
                traceFocus({}, { event: "heartbeat", sessionId, outcome, status: detail.status, error: detail.error, ms: detail.ms, backoffMs });
              }
            }
            if (outcome === "revoked")
              return { revoked: true };
            if (outcome === "delivered") {
              heartbeatAt.set(sessionId, now);
              if (beatKind === "waiting")
                waitingBeatAt = now;
              if (beatKind === "greet")
                greetDelivered = true;
              delivered = true;
            }
          }
        }
      }
      continue;
    }
    if ((verdict === "end" || verdict === "stale") && config && record && courierOwns(sessionId)) {
      remaining++;
      continue;
    }
    if (verdict === "end" && config && record) {
      const detail = {};
      const outcome = await postEvent(config, buildEndEnvelope(sessionId, now, record), { detail });
      if (record.provisional === true) {
        traceFocus({}, { event: "provisional-end", sessionId, by: "reap", outcome, status: detail.status, error: detail.error, ms: detail.ms });
      }
      if (outcome === "revoked")
        return { revoked: true };
      if (outcome !== "delivered") {
        remaining++;
        continue;
      }
      delivered = true;
    }
    if (verdict === "stale" && config && record) {
      const outcome = await postEvent(config, buildEndEnvelope(sessionId, now, record));
      if (outcome === "revoked")
        return { revoked: true };
      if (outcome === "delivered")
        delivered = true;
    }
    heartbeatAt.delete(sessionId);
    clearDoneAttempts(sessionId);
    try {
      await unlink9(path);
    } catch {}
    await forgetDevinGrants(path);
  }
  if (config !== null && greetDelivered)
    greetedPairingId = config.pairingId;
  return { revoked: false, remaining, delivered };
}
async function goneStrikeShouldTeardown(pairingId, goneStrikesPath) {
  return await recordGoneStrike(pairingId, goneStrikesPath) >= GONE_STRIKE_LIMIT;
}
async function settleGoneStrikes(goneFor, delivered, paths = {}) {
  if (goneFor !== null)
    return await goneStrikeShouldTeardown(goneFor, paths.goneStrikesPath) ? "teardown" : "retry";
  if (delivered && !await isFreeMode(Date.now(), paths.freeModePath))
    await resetGoneStrikes(paths.goneStrikesPath);
  return "ok";
}
var activeBridgeShutdown;
var activeCodexInterrupt;
var activeLanShutdown;
var BRIDGE_OP_DEADLINE_MS = 15000;
var PLAN_PICKER_STATUS_QUERY_DEADLINE_MS = 2000;
function withDeadline(work, ms) {
  let timer;
  const deadline = new Promise((resolve) => {
    timer = setTimeout(() => resolve(undefined), ms);
    timer.unref?.();
  });
  return Promise.race([work, deadline]).finally(() => {
    if (timer)
      clearTimeout(timer);
  });
}
var BRIDGE_REARM_MS = 600000;
var GIVE_UP_PATTERN = /gave up/i;
function isDaemonDownError(error) {
  try {
    return String(error.message ?? "").includes(CODEX_PROXY_STDOUT_ENDED);
  } catch {
    return false;
  }
}
var BRIDGE_DAEMON_START_COOLDOWN_MS = scaled(300000, timeScale());
var codexBridgeDown = false;
function setCodexBridgeDown(down) {
  codexBridgeDown = down;
}
function codexBridgeIsDown() {
  return codexBridgeDown;
}
function createBridgeSupervisor(deps = {}) {
  const probe = deps.probe ?? (() => codexAppServerSocketAvailable());
  const diagnose = deps.diagnose ?? (() => codexAppServerSocketState());
  const create = deps.create ?? ((config, options) => new CodexRemoteInputBridge(config, options));
  const detach = deps.detach ?? ((work) => {
    withDeadline(Promise.resolve().then(work), BRIDGE_OP_DEADLINE_MS).catch(() => {});
  });
  const now = deps.now ?? Date.now;
  const startDaemon = deps.startDaemon ?? (lanRunningUnderTest() ? async () => false : () => startCodexAppServerDaemon());
  const trace = deps.trace ?? ((event) => traceSession(event));
  let bridge;
  let pairingId;
  let lastStartAt = 0;
  let parked = false;
  let daemonDown = false;
  let lastDaemonStartAt = 0;
  let reportedDownCause;
  const reportDown = (cause) => {
    if (reportedDownCause === cause)
      return;
    reportedDownCause = cause;
    detach(async () => {
      let socket = "absent";
      try {
        socket = await diagnose();
      } catch {}
      trace({
        event: "codex-bridge-down",
        cause,
        socket,
        impact: "codex request_user_input cannot be answered from the phone",
        recovery: `codex app-server daemon start, at most once per ${BRIDGE_DAEMON_START_COOLDOWN_MS / 60000}min; helps the NEXT codex session, never a running TUI`
      });
    });
  };
  const onError = (error) => {
    try {
      if (GIVE_UP_PATTERN.test(error.message))
        parked = true;
    } catch {}
    if (isDaemonDownError(error)) {
      daemonDown = true;
      reportDown("proxy-stdout-ended");
      tryStartDaemon();
    }
    try {
      deps.onError?.(error);
    } catch {}
  };
  const teardown = () => {
    const dying = bridge;
    bridge = undefined;
    pairingId = undefined;
    parked = false;
    if (dying)
      detach(() => dying.stop());
  };
  const arm = (target) => {
    lastStartAt = now();
    parked = false;
    detach(() => target.start());
  };
  const tryStartDaemon = () => {
    const at = now();
    if (lastDaemonStartAt !== 0 && at - lastDaemonStartAt < BRIDGE_DAEMON_START_COOLDOWN_MS)
      return;
    lastDaemonStartAt = at;
    try {
      trace({ event: "codex-daemon-start", outcome: "attempt" });
    } catch {}
    detach(async () => {
      await startDaemon().catch(() => false);
    });
  };
  return {
    async sync(config) {
      if (!config) {
        teardown();
        daemonDown = false;
        reportedDownCause = undefined;
        return;
      }
      let available = false;
      try {
        available = await probe();
      } catch {
        available = false;
      }
      if (!available) {
        teardown();
        daemonDown = true;
        reportDown("socket-unavailable");
        tryStartDaemon();
        return;
      }
      daemonDown = false;
      reportedDownCause = undefined;
      if (!bridge || pairingId !== config.pairingId) {
        teardown();
        const next = create(config, { onError });
        bridge = next;
        pairingId = config.pairingId;
        arm(next);
        return;
      }
      const current = bridge;
      if (parked || now() - lastStartAt >= BRIDGE_REARM_MS) {
        arm(current);
        return;
      }
      detach(() => current.refreshSubscriptions());
    },
    shutdown() {
      teardown();
    },
    async threadWaitState(threadId) {
      if (!bridge?.readThreadWaitState)
        return "unavailable";
      let available = false;
      try {
        available = await probe();
      } catch {
        return "unavailable";
      }
      if (!available)
        return "unavailable";
      try {
        return await withDeadline(bridge.readThreadWaitState(threadId), PLAN_PICKER_STATUS_QUERY_DEADLINE_MS) ?? "unavailable";
      } catch {
        return "unavailable";
      }
    },
    async interruptTurn(threadId, turnId) {
      if (!bridge?.interruptTurn)
        return "unavailable";
      try {
        return await withDeadline(bridge.interruptTurn(threadId, turnId), BRIDGE_OP_DEADLINE_MS) ?? "failed";
      } catch {
        return "failed";
      }
    },
    get active() {
      return bridge !== undefined;
    },
    get daemonDown() {
      return daemonDown;
    }
  };
}
async function claimSingleInstance() {
  const build = watchdogBuildStamp();
  try {
    const holder = parseWatchdogPidfile(readFileSync3(WATCHDOG_PID_PATH, "utf8"));
    if (holder && holder.pid !== process.pid && watchdogHolderIsLive(holder.pid) && (holder.version === PLUGIN_VERSION && !watchdogBuildDiffers(holder.build, build) || holder.version !== undefined && watchdogVersionOutranks(holder.version, PLUGIN_VERSION))) {
      return false;
    }
  } catch {}
  await atomicWrite(WATCHDOG_PID_PATH, formatWatchdogPidfile(process.pid, PLUGIN_VERSION, build));
  return true;
}
function isRightfulWatchdogOwner(deps = {}) {
  try {
    const pidPath = deps.pidPath ?? WATCHDOG_PID_PATH;
    const holder = parseWatchdogPidfile((deps.readPidfile ?? (() => readFileSync3(pidPath, "utf8")))());
    return holder?.pid === (deps.pid ?? process.pid) && holder.version === (deps.version ?? PLUGIN_VERSION);
  } catch {
    return false;
  }
}
function enforceWatchdogOwnership(shutdown, deps = {}) {
  if (isRightfulWatchdogOwner(deps))
    return true;
  try {
    shutdown();
  } catch {}
  return false;
}
function successorHoldsPidfile(deps = {}) {
  const holder = readWatchdogPidfile(deps.pidPath);
  return holder !== null && holder.pid !== process.pid && watchdogHolderIsLive(holder.pid, deps);
}
function releaseSingleInstance() {
  try {
    const holder = parseWatchdogPidfile(readFileSync3(WATCHDOG_PID_PATH, "utf8"));
    if (holder && holder.pid === process.pid)
      unlinkSync(WATCHDOG_PID_PATH);
  } catch {}
}
function pendingPairingExpired(pending, now, fallbackDeadline) {
  const deadline = typeof pending.createdAt === "number" ? pending.createdAt + PAIRING_TTL_MS : fallbackDeadline;
  return now >= deadline;
}
async function removePendingConfig() {
  try {
    await unlink9(`${CC_DIR}/config.json`);
  } catch {}
  await unlink9(`${CC_DIR}/${PAIR_HTML_FILE}`).catch(() => {});
}
async function selfHealPairing(pending) {
  let result;
  try {
    result = await completePendingPairing(pending, `${CC_DIR}/config.json`, { fetchTimeoutMs: 2000, ackAttempts: 1 });
  } catch {
    return "continue";
  }
  if (result.state === "gone" || result.state === "already-completed") {
    return await loadConfig() ? "stop" : "cleanup";
  }
  if (result.state === "rejected" || result.state === "tampered")
    return "stop";
  return "continue";
}
async function run() {
  if (!await claimSingleInstance())
    return;
  await scrubTraceCommandLines();
  const fallbackDeadline = Date.now() + PAIRING_TTL_MS;
  let lastActiveMs = Date.now();
  const off = disabledServices();
  const onBridgeError = (error) => traceSession({
    event: "bridge",
    error: error.name,
    msg: String(error.message ?? "").slice(0, 200)
  });
  const bridges = createBridgeSupervisor(off.has("bridge") ? { onError: onBridgeError, probe: async () => false, startDaemon: async () => false, trace: () => {} } : { onError: onBridgeError });
  activeBridgeShutdown = () => bridges.shutdown();
  activeCodexInterrupt = (threadId, turnId) => bridges.interruptTurn(threadId, turnId);
  const lan = off.has("lan") ? { sync() {}, address: () => null, stop() {}, ready: Promise.resolve(null) } : createLanListener({
    onCommand: acceptLanCommand,
    onAnswer: (answer) => {
      acceptLanAnswer(answer);
    }
  });
  activeLanListener = lan;
  const courier = createCourier({ retryAllowed: resendAllowed, noteRetry: (delivered, now) => {
    noteResend(delivered, now);
  } });
  activeCourier = courier;
  await courier.start();
  const stopLan = () => {
    try {
      lan.stop();
    } catch {}
  };
  const shutdown = () => {
    bridges.shutdown();
    stopLan();
    courier.stop();
  };
  activeLanShutdown = stopLan;
  let tickConfig = null;
  let ticking = false;
  const settleTimer = setInterval(() => {
    if (ticking || !tickConfig)
      return;
    ticking = true;
    antigravitySettleTick(tickConfig).catch(() => 0).finally(() => {
      ticking = false;
    });
  }, ANTIGRAVITY_SETTLE_TICK_MS);
  settleTimer.unref?.();
  const stopActivity = off.has("activity") ? () => {} : startActivityLoop();
  let presenceGoneFor = null;
  const stopPresence = off.has("presence") ? async () => {} : startPresenceLoop({
    onResult: async (r, pairingId) => {
      if (r === "gone")
        presenceGoneFor = pairingId;
      else if (r !== null)
        await resetGoneStrikes();
    }
  });
  const pauseOrStop = async () => {
    if (SWEEP_ONCE) {
      await courier.drainForExit();
      return false;
    }
    await new Promise((r) => setTimeout(r, POLL_MS));
    return true;
  };
  let idleExit = false;
  try {
    while (true) {
      if (!enforceWatchdogOwnership(shutdown))
        return;
      const config = await loadConfig();
      tickConfig = config;
      courier.ensureWatching();
      await courier.scan();
      await bridges.sync(config);
      setCodexBridgeDown(bridges.daemonDown);
      lan.sync(lanConfigFor(config));
      if (config) {
        await reconcileProvisionalsSweep(config);
        await discoverLiveSessions(config);
      }
      const sweepGateDone = await courierGate("sweep");
      const result = await sweep(config, {
        threadWaitState: (threadId) => bridges.threadWaitState(threadId)
      });
      sweepGateDone();
      if (config)
        await enqueueDrainCommands(config);
      const goneFor = result.revoked && config ? config.pairingId : presenceGoneFor;
      const strikes = await settleGoneStrikes(goneFor, !result.revoked && result.delivered);
      presenceGoneFor = null;
      if (strikes === "teardown" && goneFor !== null && await removeRevokedConfig(goneFor)) {
        await courier.dropAll();
        return;
      }
      if (strikes !== "ok" || result.revoked) {
        if (!await pauseOrStop())
          return;
        continue;
      }
      const remaining = result.remaining;
      if (!config) {
        const pending = await loadPendingConfig();
        if (!pending) {
          return;
        }
        if (pendingPairingExpired(pending, Date.now(), fallbackDeadline)) {
          await removePendingConfig();
          return;
        }
        const verdict = await selfHealPairing(pending);
        if (verdict === "stop")
          return;
        if (verdict === "cleanup") {
          await removePendingConfig();
          return;
        }
        if (!await pauseOrStop())
          return;
        continue;
      }
      const nowMs = Date.now();
      const outboxPending = courier.pending();
      if (remaining > 0 || outboxPending > 0)
        lastActiveMs = nowMs;
      if (remaining === 0 && outboxPending === 0) {
        if (!config)
          return;
        if (nowMs - lastActiveMs >= IDLE_GRACE_MS) {
          releaseSingleInstance();
          await courier.drainForExit();
          idleExit = true;
          return;
        }
      }
      if (!await pauseOrStop())
        return;
    }
  } finally {
    clearInterval(settleTimer);
    stopActivity();
    const presenceStopped = stopPresence(() => idleExit && !successorHoldsPidfile());
    shutdown();
    const courierStopped = shutdownCourier(courier);
    activeBridgeShutdown = undefined;
    activeCodexInterrupt = undefined;
    activeLanShutdown = undefined;
    activeLanListener = undefined;
    activeCourier = undefined;
    releaseSingleInstance();
    await Promise.all([presenceStopped, courierStopped]);
  }
}
if (__require.main == __require.module) {
  process.on("unhandledRejection", () => {});
  const onTerminate = () => {
    try {
      releaseSingleInstance();
    } catch {}
    try {
      activeBridgeShutdown?.();
    } catch {}
    try {
      activeLanShutdown?.();
    } catch {}
    Promise.all([shutdownCourier(), new Promise((r) => setTimeout(r, 250))]).then(() => process.exit(0));
  };
  process.on("SIGTERM", onTerminate);
  process.on("SIGINT", onTerminate);
  try {
    await run();
  } catch {}
  process.exit(0);
}
export {
  ANTIGRAVITY_SETTLE_GRACE_MS,
  ANTIGRAVITY_SETTLE_TICK_MS,
  CLAUDE_AWAITING_PROMPT_REAP_MS,
  CLAUDE_IDLE_REAP_MAX_ATTEMPTS,
  CODEX_TUI_SESSION_START_SKEW_MS,
  COMMAND_FUTURE_SKEW_MS,
  COMMAND_TTL_MS,
  COURIER_STOP_CAP_MS,
  DEVIN_REJECT_SETTLE_S,
  IDLE_GRACE_MS,
  LAN_ANSWER_ECHO_DELAY_MS,
  LAN_COMMAND_ID_PREFIX,
  PAIRING_TTL_MS,
  PENDING_DONE_FAST_ATTEMPTS,
  PENDING_DONE_GRACE_MS,
  PENDING_DONE_POST_TIMEOUT_MS,
  PENDING_UPDATE_POST_TIMEOUT_MS,
  PLAN_PICKER_PENDING_MAX_MS,
  PLAN_PICKER_RECENT_DONE_MS,
  PLAN_PICKER_VERIFY_MAX_MS,
  POLL_MS,
  RESEND_BACKOFF_MAX_MS,
  RESTATEMENT_DROP,
  RETIRE_AFTER_MS,
  WAITING_HEARTBEAT_AFTER_MS,
  acceptLanAnswer,
  acceptLanCommand,
  antigravityOwnerGone,
  antigravityRunSettled,
  antigravitySettleTick,
  antigravityTurnContinuing,
  buildDoneEnvelope,
  buildEndEnvelope,
  buildHeartbeatEnvelope,
  buildNeedsAttentionEnvelope,
  buildProvisionalBlob,
  buildProvisionalEnvelope,
  buildProvisionalRecord,
  buildStartEnvelope,
  buildTitleRepairEnvelope,
  buildWorkingEnvelope,
  classifySession,
  claudeTailPendingApproval,
  clearDoneAttempts,
  codexBridgeIsDown,
  codexLastTurnEvent,
  codexTailPendingApproval,
  commandIsFresh,
  correctIdleClaude,
  correctInterrupt,
  correctPendingApproval,
  correctPendingDone,
  correctPendingUpdate,
  correctPlanPickerVerification,
  correctResolvedPlanPicker,
  correlateCodexTuiPid,
  courierOwns,
  courierOwnsNow,
  createBridgeSupervisor,
  decisionHoldIsLive,
  devinTurnRejected,
  discoverLiveSessions,
  drainCommands,
  effectiveDoneAttempts,
  enforceWatchdogOwnership,
  enqueueDrainCommands,
  extractCommands,
  goneStrikeShouldTeardown,
  hasInterruptMarker,
  heartbeatKind,
  isClaudeIdleReapEligible,
  isRetireEligible,
  isRightfulWatchdogOwner,
  isWaitingSession,
  lanConfigFor,
  lastTurnLine,
  noteDoneAttempt,
  noteResend,
  parseCommandPayload,
  pendingDoneRetryWrite,
  pendingDoneSettleWrite,
  pendingPairingExpired,
  planPickerPendingExpired,
  postEvent,
  postOutcomeForStatus,
  postWatchdogDone,
  provisionalsCoveredByReal,
  pruneStaleDecisionHolds,
  publishReplyReceipts,
  reconcileProvisionalsSweep,
  recordMovedSince,
  recordWrittenRecently,
  repairTitle,
  resealForPairing,
  resendAllowed,
  resendBackoffMs,
  resetCommandState,
  resetDoneAttemptMemory,
  resetResendBackoff,
  resolveCodexTuiOwner,
  retireDoneStale,
  setCodexBridgeDown,
  settleGoneStrikes,
  shouldGreetHeartbeat,
  shouldHeartbeat,
  shouldIdleProvisionalCheck,
  shouldInterruptCheck,
  shouldPendingApprovalCheck,
  shouldPendingDoneCheck,
  shouldPendingUpdateCheck,
  shouldPlanPickerVerificationCheck,
  shouldRepairTitle,
  shouldReseal,
  shouldWaitingHeartbeat,
  shutdownCourier,
  successorHoldsPidfile,
  tailShowsInterrupt,
  titleRepairedRecord,
  watchdogEventHeaders,
  withDeadline
};
