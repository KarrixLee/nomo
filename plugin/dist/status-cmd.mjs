import { createRequire } from "node:module";
var __require = /* @__PURE__ */ createRequire(import.meta.url);

// src/entries/status-cmd.ts
import { readdir as readdir6, readFile as readFile6, stat as stat5 } from "node:fs/promises";
import { dirname as dirname2, join as join3 } from "node:path";

// src/core/adapter.ts
import { execFile as execFile2, execFileSync as execFileSync2 } from "node:child_process";
import { copyFileSync, existsSync as existsSync3, mkdtempSync, rmSync as rmSync2, statSync as statSync2 } from "node:fs";
import { readdir as readdir2, readFile as readFile2, stat as stat2 } from "node:fs/promises";
import { devNull, tmpdir } from "node:os";
import { promisify as promisify2 } from "node:util";
import { basename as basename2, isAbsolute as isAbsolute2, join as join2, resolve as resolve2 } from "node:path";

// src/core/shared.ts
import { access, chmod, link, open, readdir, readFile, rename, stat, mkdir, unlink, writeFile } from "node:fs/promises";
import { appendFileSync, existsSync as existsSync2, readFileSync, statSync, truncateSync } from "node:fs";
import { execFileSync, spawn } from "node:child_process";
import { basename, dirname, isAbsolute, join, resolve } from "node:path";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";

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
    const content = await readSuffix(join2(home, "session_index.jsonl"), INDEX_SCAN_BYTES);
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
    return codexConfigModel(await readFile2(join2(home, "config.toml"), "utf8"));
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
    return (await readdir2(path)).filter((n) => /^\d+$/.test(n)).sort((a, b) => b.localeCompare(a));
  } catch {
    return [];
  }
}
async function codexNewestRolloutForCwd(cwd, home = codexHome()) {
  const sessions = join2(home, "sessions");
  const candidates = [];
  let days = 0;
  outer:
    for (const y of await listNumericDirsDesc(sessions)) {
      for (const m of await listNumericDirsDesc(join2(sessions, y))) {
        for (const d of await listNumericDirsDesc(join2(sessions, y, m))) {
          const dir = join2(sessions, y, m, d);
          let names;
          try {
            names = await readdir2(dir);
          } catch {
            continue;
          }
          for (const n of names) {
            if (!n.startsWith("rollout-") || !n.endsWith(".jsonl"))
              continue;
            const path = join2(dir, n);
            try {
              candidates.push({ path, mtime: (await stat2(path)).mtimeMs });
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
    const mtime = await (deps.mtimeOf ?? (async (p) => (await stat2(p)).mtimeMs))(rollout);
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
  const sessions = join2(home, "sessions");
  let days = 0;
  for (const y of await listNumericDirsDesc(sessions)) {
    for (const m of await listNumericDirsDesc(join2(sessions, y))) {
      for (const d of await listNumericDirsDesc(join2(sessions, y, m))) {
        let names;
        try {
          names = await readdir2(join2(sessions, y, m, d));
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
      await (deps.statOf ?? stat2)(transcriptPath);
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
  if (!existsSync3(db))
    return;
  try {
    const bin = process.platform === "darwin" && existsSync3("/usr/bin/sqlite3") ? "/usr/bin/sqlite3" : "sqlite3";
    const run = (target, readonly = true) => execFileSync2(bin, ["-init", devNull, "-batch", "-noheader", "-list", ...readonly ? ["-readonly"] : [], target, sql], { timeout: CURSOR_TITLE_TIMEOUT_MS, encoding: "utf8", maxBuffer: 65536, stdio: ["ignore", "pipe", "ignore"], env });
    let out;
    try {
      out = run(db);
    } catch (e) {
      if (!copyFallback)
        throw e;
      const tmp = mkdtempSync(join2(tmpdir(), "nomo-sql-"));
      try {
        for (const ext of ["", "-wal"])
          if (existsSync3(db + ext))
            copyFileSync(db + ext, join2(tmp, `c.db${ext}`));
        out = run(join2(tmp, "c.db"), false);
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
  if (!transcriptPath || !isAbsolute2(transcriptPath))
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
    const wal = existsSync3(`${db}-wal`) ? statSync2(`${db}-wal`) : undefined;
    key = `${main.mtimeMs}:${main.size}|${wal?.mtimeMs ?? "-"}:${wal?.size ?? "-"}`;
  } catch {
    return;
  }
  const cached = runStateCache.get(db);
  if (cached && cached.key === key) {
    cached.readAt = now;
    return cached;
  }
  const tmp = mkdtempSync(join2(tmpdir(), "nomo-agy-"));
  try {
    for (const ext of ["", "-wal"])
      if (existsSync3(db + ext))
        copyFileSync(db + ext, join2(tmp, `c.db${ext}`));
    const bin = process.platform === "darwin" && existsSync3("/usr/bin/sqlite3") ? "/usr/bin/sqlite3" : "sqlite3";
    const ms = (col) => `coalesce(cast((julianday(${col}) - 2440587.5) * 86400000 as integer), '')`;
    const query = (cols) => execFileSync2(bin, [
      "-init",
      devNull,
      "-batch",
      "-noheader",
      "-list",
      "-separator",
      "\t",
      join2(tmp, "c.db"),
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

// src/core/devin.ts
import { existsSync as existsSync4, readFileSync as readFileSync2 } from "node:fs";
import { unlink as unlink5 } from "node:fs/promises";

// src/core/cursor.ts
import { realpathSync } from "node:fs";
import { readdir as readdir5, stat as stat4, unlink as unlink4 } from "node:fs/promises";

// src/core/hook.ts
import { readdir as readdir4, readFile as readFile5, unlink as unlink3 } from "node:fs/promises";
import { basename as basename3 } from "node:path";

// src/core/notify-wire.ts
import { readFile as readFile3, stat as stat3 } from "node:fs/promises";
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
      toml = await readFile3(tomlPath, "utf8");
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
    const mode = ((await stat3(tomlPath).catch(() => null))?.mode ?? 384) & 511;
    const bak = `${tomlPath}.bak-nomo`;
    try {
      await readFile3(bak);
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
import { lstat, mkdir as mkdir2, open as open2, readdir as readdir3, readFile as readFile4, unlink as unlink2 } from "node:fs/promises";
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
        return Number.parseInt((await readFile4(path, "utf8")).trim(), 10) || 0;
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
    names = await readdir3(paths.outboxDir);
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
    const marked = Number.parseInt((await readFile4(paths.stuckMarker, "utf8").catch(() => "")).trim(), 10);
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
    names = await readdir3(paths.outboxDir);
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
    names = await readdir3(paths.outboxDir);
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
      await unlink3(path).catch(() => {});
      await unlink3(`${sessionsDir}/${decisionHoldFileName(sessionId)}`).catch(() => {});
      await unlink3(`${sessionsDir}/${interruptFlagFileName(sessionId)}`).catch(() => {});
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
    const files = await readdir4(SESSIONS_DIR).catch(() => []);
    const provisionals = [];
    for (const f of files) {
      if (!f.endsWith(".json"))
        continue;
      let r;
      try {
        r = JSON.parse(await readFile5(`${SESSIONS_DIR}/${f}`, "utf8"));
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
      await unlink3(`${SESSIONS_DIR}/${sentinel}.json`).catch(() => {});
  } catch {}
}
async function readTrackedSessions() {
  const files = await readdir4(SESSIONS_DIR).catch(() => []);
  const out = [];
  for (const f of files) {
    if (!f.endsWith(".json"))
      continue;
    try {
      const r = JSON.parse(await readFile5(`${SESSIONS_DIR}/${f}`, "utf8"));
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
  await unlink3(`${SESSIONS_DIR}/${sessionId}.json`).catch(() => {});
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
  for (const name of await readdir5(dir).catch(() => [])) {
    const path = `${dir}/${name}`;
    const s = await stat4(path).catch(() => null);
    if (s && now - s.mtimeMs > IGNORED_TTL_MS)
      await unlink4(path).catch(() => {});
  }
}
async function isIgnored(dir, ids) {
  for (const id of ids)
    if (await stat4(`${dir}/${id}`).then(() => true, () => false))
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

// src/core/devin.ts
var EVENT_KINDS2 = {
  UserPromptSubmit: "prompt",
  PostToolUse: "tool",
  PermissionRequest: "permission",
  Stop: "stop",
  SessionEnd: "end"
};
var DEVIN_ASK_TOOL = "ask_user_question";
var str2 = (v) => typeof v === "string" && v.length > 0 ? v : undefined;
function devinEventKind(input) {
  const name = str2(input.hook_event_name);
  if (name === "PreToolUse")
    return input.tool_name === DEVIN_ASK_TOOL ? "ask" : undefined;
  return name ? EVENT_KINDS2[name] : undefined;
}
var SAFE_ID2 = /^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$/;
function planDevin(kind, input, record, now) {
  const promptId = str2(input.prompt_id);
  const nowSec = Math.floor(now / 1000);
  if (!record) {
    return kind === "prompt" ? { op: "start", prio: 0, status: "working", turnStartedAt: nowSec, promptId } : null;
  }
  const cachedTurn = typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? record.turnStartedAt : undefined;
  const turn = str2(record.turnId);
  const isDone = record.op === "done" || record.lastEvent === "done";
  const working = { op: "update", prio: 0, status: "working", turnStartedAt: cachedTurn, promptId: turn };
  switch (kind) {
    case "prompt":
      return { op: "update", prio: 0, status: "working", turnStartedAt: nowSec, promptId };
    case "tool":
      if (isDone)
        return promptId !== undefined && promptId === turn ? working : null;
      if (record.lastEvent === "needsAttention")
        return working;
      if (typeof record.ts === "number" && now - record.ts < CURSOR_KEEPALIVE_MS)
        return null;
      return working;
    case "ask":
    case "permission":
      if (isDone && !(promptId !== undefined && promptId === turn))
        return null;
      return { op: "update", prio: 1, status: "needsAttention", turnStartedAt: cachedTurn, promptId: turn };
    case "stop":
      if (isDone && record.donePending !== true)
        return null;
      return { op: "done", prio: 0, status: "done", turnStartedAt: cachedTurn, promptId: turn };
    case "end":
      return { op: "end", prio: 0, status: "done", turnStartedAt: cachedTurn, promptId: turn };
    default:
      return null;
  }
}
var DEVIN_INSTALLER_COMMAND = /^'([^']+\/)scripts\/run\.sh' '\1dist\/devin-(status|approve)\.mjs'(; exit 0)?$/;
var DEVIN_INSTALLER_COMMAND_DIRECT = /^if \[ -d \/System\/Library\/CoreServices \]; then NOMOB=nomo-darwin; else read -r NOMOB <\/proc\/sys\/kernel\/arch; NOMOB=nomo-linux-\$NOMOB; fi 2>\/dev\/null; \[ -x '([^']+\/)bin\/'"\$NOMOB" \] && (?:exec '\1bin\/'"\$NOMOB" devin-status; '\1scripts\/run\.sh' '\1dist\/devin-status\.mjs'|\{ '\1bin\/'"\$NOMOB" devin-approve; exit 0; \}; '\1scripts\/run\.sh' '\1dist\/devin-approve\.mjs'; exit 0)$/;
var DEVIN_PLUGIN_FLAG = "--via=devin-plugin";
function devinInstallerActive(configText, exists = existsSync4) {
  for (const m of configText.matchAll(/"((?:[^"\\]|\\.)*)"/g)) {
    let value;
    try {
      value = JSON.parse(`"${m[1]}"`);
    } catch {
      continue;
    }
    const owned = typeof value === "string" ? DEVIN_INSTALLER_COMMAND.exec(value) ?? DEVIN_INSTALLER_COMMAND_DIRECT.exec(value) : null;
    if (owned && exists(`${owned[1]}scripts/run.sh`))
      return true;
  }
  return false;
}
var devinPluginLockPath = () => `${process.env.HOME ?? ""}/.local/share/devin/cli/plugins/lock.json`;
function devinPluginInstalled(lockText) {
  try {
    const resolved = JSON.parse(lockText)?.resolved;
    return Array.isArray(resolved) && resolved.some((r) => typeof r === "object" && r !== null && r.name === "nomo");
  } catch {
    return false;
  }
}
function devinPluginStandsDown(argv = process.argv, configPath = process.env.NOMO_DEVIN_CONFIG ?? `${devinConfigDir()}/config.json`) {
  if (!argv.includes(DEVIN_PLUGIN_FLAG))
    return false;
  try {
    return devinInstallerActive(readFileSync2(configPath, "utf8"));
  } catch {
    return false;
  }
}
var argv02 = (command) => command.trimStart().split(/\s/, 1)[0] ?? "";
function devinOwnerPid(chain) {
  return chain.find((p) => p.command !== undefined && /(^|\/)devin$/.test(argv02(p.command)))?.pid;
}
function resolveOwnerPid2() {
  const pids = [process.ppid, ...pidAncestors(process.ppid)];
  return devinOwnerPid(pids.map((pid) => ({ pid, command: pidCommand(pid) })));
}
var DEVIN_INTERRUPT_LINE = JSON.stringify({ continue: false, stopReason: INTERRUPT_STOP_REASON });
function printLine(line) {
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
async function runDevinHook(raw, deps = {}) {
  try {
    const parsed = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed))
      return;
    const input = parsed;
    const env = deps.env ?? process.env;
    const projectDir = env.DEVIN_PROJECT_DIR;
    if (projectDir === undefined)
      return;
    const now = (deps.now ?? Date.now)();
    await atomicWrite(deps.stampPath ?? lastHookPath("devin"), String(now)).catch(() => {});
    const kind = devinEventKind(input);
    const sessionId = str2(input.session_id);
    if (!kind || !sessionId || !SAFE_ID2.test(sessionId))
      return;
    const sessionsDir = deps.sessionsDir ?? SESSIONS_DIR;
    let interrupted = false;
    if (kind === "prompt" || kind === "stop" || kind === "end") {
      await clearInterruptFlagAt(sessionsDir, sessionId);
      if (kind === "end")
        await unlink5(devinGrantsPath(sessionsDir, sessionId)).catch(() => {});
    } else if (kind === "tool" && await interruptFlagSetAt(sessionsDir, sessionId, now)) {
      interrupted = true;
      await (deps.print ?? printLine)(DEVIN_INTERRUPT_LINE);
      (deps.trace ?? traceSession)({ event: "interrupt", sessionId, agent: "devin", result: "stopped" });
    }
    const config = deps.config !== undefined ? deps.config : await loadConfig();
    if (!config)
      return;
    const record = await readRecord(sessionId, sessionsDir);
    if (record && record.agent !== "devin")
      return;
    const plan = planDevin(interrupted ? "stop" : kind, input, record, now);
    if (!plan)
      return;
    const meta = kind === "prompt" || kind === "end" ? {} : (deps.sessionMeta ?? devinSessionMeta)(sessionId);
    const machine = config.machineName ?? hostname().replace(/\.local$/, "");
    const cwd = str2(projectDir) ?? meta.cwd;
    const folder = folderIdentity(cwd, record);
    const title = meta.title ?? record?.title ?? await devinAdapter.title({ sessionId, prefix: "", input });
    const model = meta.model ?? record?.model;
    const startedAt = typeof record?.sessionStartedAt === "number" && Number.isFinite(record.sessionStartedAt) ? record.sessionStartedAt : now;
    let pid = record?.pid;
    if (typeof pid !== "number") {
      pid = (deps.ownerPid ?? resolveOwnerPid2)() ?? CURSOR_UNKNOWN_OWNER_PID;
      if (pid !== CURSOR_UNKNOWN_OWNER_PID && !pidAlive(pid))
        pid = CURSOR_UNKNOWN_OWNER_PID;
    }
    const hookEventName = interrupted ? "Stop" : str2(input.hook_event_name) ?? kind;
    const envelopeTs = nextEnvelopeTs(record, now);
    const envelope = await buildEnvelope({ session_id: sessionId, ...cwd ? { cwd } : {}, hook_event_name: hookEventName }, machine, envelopeTs, title, config.e2eKey, false, "devin", startedAt, plan.turnStartedAt, folder, model, { op: plan.op, prio: plan.prio, status: plan.status });
    if (!envelope)
      return;
    const origin = record?.origin ?? { hook_event_name: hookEventName, ...cwd ? { cwd } : {}, ppid: process.ppid };
    await trackSessionAt(sessionsDir, sessionId, plan.op, plan.prio, plan.status, envelope.blob, machine, folder, "", "devin", startedAt, plan.turnStartedAt, plan.promptId, title, config.pairingId, model, false, pid, origin, false, undefined, undefined, undefined, false, envelopeTs);
    const trace = deps.trace ?? traceSession;
    if (!record)
      trace({ event: "create", sessionId, agent: "devin", hook_event_name: hookEventName, origin });
    else if (plan.op === "end")
      trace({ event: "retire", sessionId, agent: "devin", reason: "hook op:end" });
    const helper = (deps.ensureWatchdog ?? ensureWatchdogStatus)() ?? undefined;
    const frameMeta = { agent: "devin", event: String(hookEventName ?? ""), ...helper ? { helper } : {} };
    await (deps.send ?? ((c, e, m) => sendHookFrame(c, e, m, { sessionsDir })))(config, envelope, frameMeta);
  } catch {}
}

// src/core/terminal-command.ts
import { readFileSync as readFileSync3 } from "node:fs";
var SHORT_COMMAND_PATH = `${CC_DIR}/short-command`;
function terminalCommand(cmd, recordPath = SHORT_COMMAND_PATH) {
  let rec = "";
  try {
    rec = readFileSync3(recordPath, "utf8").trim();
  } catch {}
  if (rec === "1")
    return `nomo ${cmd}`;
  if (rec === "0")
    return `bunx nomo-ai ${cmd}`;
  return `nomo ${cmd} (or bunx nomo-ai ${cmd})`;
}

// src/entries/status-cmd.ts
var CODEX_PLUGIN_HOOK_COUNT = 10;
var AGENT_UI = {
  claude: { name: "Claude Code", pair: "/nomo-cc:pair", approvalsOn: "/nomo-cc:approvals on", status: "/nomo-cc:status" },
  codex: { name: "Codex", pair: "$nomo-pair", approvalsOn: "$nomo-approvals on", status: "$nomo-status" },
  opencode: { name: "OpenCode", pair: "/nomo-pair", approvalsOn: "/nomo-approvals on", status: "/nomo-status" },
  cursor: { name: "Cursor", pair: "/nomo-pair", approvalsOn: "/nomo-cc:approvals on (in Claude Code — Cursor sessions are read-only)", status: "/nomo-status" },
  antigravity: { name: "Antigravity", pair: "/nomo-pair", approvalsOn: "/nomo-approvals on", status: "/nomo-status" },
  devin: { name: "Devin", pair: "/nomo-pair", approvalsOn: "/nomo-approvals on", status: "/nomo-status" }
};
var DEVIN_PLUGIN_UI = { name: "Devin", pair: "/nomo:pair", approvalsOn: "/nomo:approvals on", status: "/nomo:status" };
var AGENT_ORDER = ["claude", "codex", "opencode", "cursor", "antigravity", "devin"];
var VALUE_COL = 14;
var row = (label, value) => `${label.padEnd(VALUE_COL)}${value}`;
var subRow = (label, value) => `  ${label.padEnd(VALUE_COL - 2)}${value}`;
var cont = (text) => `${" ".repeat(VALUE_COL)}${text}`;
function renderOwn(r, heading, print) {
  print("");
  print(heading);
  print(subRow(r.hooksLabel, r.hooks));
  print(subRow("Sessions", r.sessions));
  for (const [label, value] of r.detail)
    print(subRow(label, value));
  for (const p of r.problems) {
    print(cont(`! ${p.what}`));
    if (p.fix)
      print(cont(`→ ${p.fix}`));
  }
}
function renderOther(r, print, statusCmd) {
  const ui = AGENT_UI[r.kind];
  print(subRow(ui.name, r.sessionCount > 0 ? `${r.hooks} · ${r.sessions}` : r.hooks));
  for (const p of r.problems) {
    print(cont(`! ${p.what}`));
    if (p.fix)
      print(cont(`→ ${p.fix}`));
  }
  if (r.problems.length > 0)
    print(cont(`→ full detail: run ${ui.status} inside ${ui.name}, or ${statusCmd}`));
}
function countCodexHookEvents(raw) {
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return 0;
  }
  const hooks = parsed?.hooks;
  if (typeof hooks !== "object" || hooks === null)
    return 0;
  let count = 0;
  for (const groups of Object.values(hooks)) {
    if (!Array.isArray(groups))
      continue;
    const has = groups.some((g) => {
      const handlers = g?.hooks;
      return Array.isArray(handlers) && handlers.some((h) => {
        const cmd = h?.command;
        return typeof cmd === "string" && cmd.includes(CODEX_HOOK_MARKER);
      });
    });
    if (has)
      count++;
  }
  return count;
}
function parseCodexPluginState(configToml) {
  let installed = false;
  let enabled = true;
  let trusted = 0;
  let ccTrusted = 0;
  let inPluginSection = false;
  for (const raw of configToml.split(`
`)) {
    const line = raw.trim();
    if (line.startsWith("[")) {
      inPluginSection = line.startsWith('[plugins."nomo@');
      if (inPluginSection)
        installed = true;
      if (line.startsWith('[hooks.state."nomo@'))
        trusted++;
      else if (line.startsWith('[hooks.state."nomo-cc@'))
        ccTrusted++;
      continue;
    }
    if (inPluginSection) {
      const m = line.match(/^enabled\s*=\s*(true|false)\b/);
      if (m)
        enabled = m[1] === "true";
    }
  }
  return { installed, enabled, trusted, ccTrusted };
}
function humanAge(ms) {
  if (ms < 0)
    ms = 0;
  const s = Math.floor(ms / 1000);
  if (s < 60)
    return `${s}s ago`;
  const m = Math.floor(s / 60);
  if (m < 60)
    return `${m}m ago`;
  const h = Math.floor(m / 60);
  if (h < 24)
    return `${h}h ago`;
  return `${Math.floor(h / 24)}d ago`;
}
var HOOK_STALE_MS = 10 * 60 * 1000;
var HOOK_ACTIVITY_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;
function parseLanTrace(raw) {
  const out = {};
  for (const line of raw.split(`
`)) {
    if (!line || !line.includes('"lan"'))
      continue;
    let e;
    try {
      e = JSON.parse(line);
    } catch {
      continue;
    }
    if (e.event !== "lan" || typeof e.ts !== "number")
      continue;
    const ts = e.ts;
    switch (e.result) {
      case "bound":
        if (typeof e.port === "number")
          out.bound = { ts, port: e.port, lid: String(e.lid ?? "") };
        break;
      case "hint":
        out.hint = { ts, hosts: typeof e.hosts === "number" ? e.hosts : 0 };
        break;
      case "ok":
        out.served = { ts, op: typeof e.op === "string" ? e.op : undefined };
        break;
      case "reject":
        out.reject = { ts, why: typeof e.why === "string" ? e.why : undefined };
        break;
      case "bind-failed":
        out.bindFailed = { ts, why: typeof e.why === "string" ? e.why : undefined };
        break;
    }
  }
  return out;
}
function renderLanTrace(s, now) {
  if (!s.bound && !s.hint && !s.served && !s.bindFailed)
    return [];
  const lines = [];
  if (s.bound) {
    lines.push(`listening on port ${s.bound.port} (id ${s.bound.lid.slice(0, 8)}) since ${humanAge(now - s.bound.ts)}`);
  } else if (s.bindFailed) {
    lines.push(`NOT listening — bind failed ${humanAge(now - s.bindFailed.ts)}${s.bindFailed.why ? ` (${s.bindFailed.why})` : ""}`);
  } else {
    lines.push("not listening");
  }
  if (s.served) {
    lines.push(`phone last reached this Mac ${humanAge(now - s.served.ts)}${s.served.op ? ` (${s.served.op})` : ""}`);
  } else if (s.hint) {
    lines.push("phone has NEVER reached this Mac — LAN has not worked yet on this machine");
  }
  if (s.hint) {
    lines.push(`address last advertised ${humanAge(now - s.hint.ts)} (${s.hint.hosts} interface${s.hint.hosts === 1 ? "" : "s"})`);
  } else {
    lines.push("address NEVER advertised — it rides on watchdog POSTs, so this needs an active session");
  }
  if (s.reject && (!s.served || s.reject.ts > s.served.ts)) {
    lines.push(`last request REFUSED ${humanAge(now - s.reject.ts)}${s.reject.why ? `: ${s.reject.why}` : ""}`);
  }
  return lines;
}
function hooksAppearStale(now, sessionMtime, hookStamp) {
  if (sessionMtime <= 0)
    return false;
  if (now - sessionMtime > HOOK_ACTIVITY_WINDOW_MS)
    return false;
  if (hookStamp <= 0)
    return true;
  return sessionMtime - hookStamp > HOOK_STALE_MS;
}
async function newestFileMtime(dir, match) {
  let entries;
  try {
    entries = await readdir6(dir, { withFileTypes: true });
  } catch {
    return 0;
  }
  let newest = 0;
  for (const e of entries) {
    const full = join3(dir, e.name);
    if (e.isDirectory()) {
      const m = await newestFileMtime(full, match);
      if (m > newest)
        newest = m;
    } else if (match(e.name)) {
      try {
        const m = (await stat5(full)).mtimeMs;
        if (m > newest)
          newest = m;
      } catch {}
    }
  }
  return newest;
}
async function readMsMarker(path) {
  try {
    const ts = Number.parseInt((await readFile6(path, "utf8")).trim(), 10);
    return Number.isFinite(ts) && ts > 0 ? ts : 0;
  } catch {
    return 0;
  }
}
function runtimeFloorWarning(name, version) {
  const v = version.replace(/^v/, "").split(/[.+-]/).slice(0, 3).map(Number);
  if (v.length < 3 || v.some((n) => !Number.isInteger(n)))
    return;
  const below = (f) => v[0] !== f[0] ? v[0] < f[0] : v[1] !== f[1] ? v[1] < f[1] : v[2] < f[2];
  const what = `${name} ${version} is affected by CVE-2026-111497 (brotli decompression)`;
  if (name === "bun" && below([1, 4, 4]))
    return { what, fix: "upgrade to bun 1.4.4 or newer: bun upgrade" };
  if (name === "node" && v[0] === 22 && below([22, 23, 4]))
    return { what, fix: "upgrade Node.js to 22.23.4 or newer" };
  return;
}
async function statusCmd(deps = {}) {
  const out = deps.print ?? ((line) => console.log(line));
  const print = deps.plain ? () => {} : out;
  const configPath = deps.configPath ?? `${CC_DIR}/config.json`;
  const lastSendPath = deps.lastSendPath ?? LAST_SEND_PATH;
  const sessionsDir = deps.sessionsDir ?? SESSIONS_DIR;
  const watchdogPidPath = deps.watchdogPidPath ?? WATCHDOG_PID_PATH;
  const sessionTracePath = deps.sessionTracePath ?? SESSION_TRACE_PATH;
  const codexHooksPath = deps.codexHooksPath ?? `${codexHome()}/hooks.json`;
  const codexConfigPath = deps.codexConfigPath ?? `${codexHome()}/config.toml`;
  const codexSessionsDir = deps.codexSessionsDir ?? codexAdapter.sessionsDir();
  const claudeProjectsDir = deps.claudeProjectsDir ?? claudeAdapter.sessionsDir();
  const lastHookCodexPath = deps.lastHookCodexPath ?? codexAdapter.hookStampPath();
  const lastHookClaudePath = deps.lastHookClaudePath ?? claudeAdapter.hookStampPath();
  const lastHookOpencodePath = deps.lastHookOpencodePath ?? opencodeAdapter.hookStampPath();
  const opencodeStubs = deps.opencodeStubPaths ?? opencodeStubPaths();
  const cursorHooksPath = deps.cursorHooksPath ?? `${cursorHome()}/hooks.json`;
  const cursorProjectsDir = deps.cursorProjectsDir ?? cursorAdapter.sessionsDir();
  const lastHookCursorPath = deps.lastHookCursorPath ?? cursorAdapter.hookStampPath();
  const antigravityHooksPath = deps.antigravityHooksPath ?? `${antigravityConfigDir()}/hooks.json`;
  const lastHookAntigravityPath = deps.lastHookAntigravityPath ?? antigravityAdapter.hookStampPath();
  const devinConfigPath = deps.devinConfigPath ?? `${devinConfigDir()}/config.json`;
  const devinConfigText = await readFile6(devinConfigPath, "utf8").catch(() => "");
  const devinViaHooks = devinInstallerActive(devinConfigText);
  const devinViaPlugin = devinPluginInstalled(await readFile6(deps.devinPluginLockPath ?? devinPluginLockPath(), "utf8").catch(() => ""));
  const lastHookDevinPath = deps.lastHookDevinPath ?? devinAdapter.hookStampPath();
  const noHoldPath = deps.noHoldPath ?? NO_HOLD_PATH;
  const isAlive = deps.isAlive ?? pidAlive;
  const now = deps.now ?? Date.now;
  const codexAppServerAvailable = deps.codexAppServerAvailable ?? (() => codexAppServerSocketAvailable());
  const audience = deps.audience;
  const ui = audience === "devin" && devinViaPlugin && !devinViaHooks ? DEVIN_PLUGIN_UI : AGENT_UI[audience ?? "claude"];
  const pairCmd = terminalCommand("pair", deps.shortCommandPath);
  const pairHint = audience ? `${ui.pair}, or ${pairCmd} in a terminal` : `${pairCmd}, or your agent's pair command`;
  print(audience ? `Nomo ${PLUGIN_VERSION} · ${AGENT_UI[audience].name}` : `Nomo ${PLUGIN_VERSION}`);
  let raw = null;
  try {
    raw = await readFile6(configPath, "utf8");
  } catch {}
  const config = raw !== null ? parseConfig(raw) : null;
  const pending = config === null && raw !== null && parsePendingConfig(raw);
  print("");
  if (config) {
    print(row("Phone", `paired · ${config.url} · pairing ${config.pairingId.slice(0, 8)}…`));
    if (await isFreeMode(now(), deps.freeModePath)) {
      print(row("Plan", "Nomo Free — your streak, coding time and live status sync."));
      print(cont("Live sessions, the Dynamic Island and approvals come with Nomo Pro."));
    } else if (!lanBlockedByFreeMode(deps.freeModePath) && await flagExists(lastSendPath)) {
      print(row("Plan", "Nomo Pro"));
    }
  } else if (pending) {
    print(row("Phone", "waiting for the QR scan — pairing was started but no phone has claimed it"));
    print(cont(`→ run ${pairHint} to finish or retry`));
  } else {
    print(row("Phone", "NOT PAIRED — nothing from this computer reaches the app"));
    print(cont(`→ run ${pairHint}`));
  }
  const [rtName, rtVersion] = deps.runtime ?? (process.versions.bun ? ["bun", process.versions.bun] : ["node", process.versions.node]);
  const floor = runtimeFloorWarning(rtName, rtVersion);
  if (floor) {
    print(row("Runtime", floor.what));
    print(cont(`→ ${floor.fix}`));
  }
  if (config) {
    let watchdog = "watchdog idle (the next turn starts it)";
    try {
      const pid = Number.parseInt((await readFile6(watchdogPidPath, "utf8")).trim(), 10);
      if (Number.isFinite(pid) && pid > 0 && isAlive(pid))
        watchdog = `watchdog running (pid ${pid})`;
    } catch {}
    let lastSend = "nothing sent yet";
    try {
      const ts = Number.parseInt((await readFile6(lastSendPath, "utf8")).trim(), 10);
      if (Number.isFinite(ts) && ts > 0)
        lastSend = `last event sent ${humanAge(now() - ts)}`;
    } catch {}
    print(row("Delivery", `${lastSend} · ${watchdog}`));
    const outbox = await outboxStatus({ dir: dirname2(configPath), now });
    if (!outbox.on) {
      print(row("Outbox", outbox.off === "env" ? "off (NOMO_OUTBOX=0) — hooks upload directly" : "off (no-outbox file) — hooks upload directly"));
    } else {
      const oldest = outbox.oldestMs !== undefined && outbox.waiting > 0 ? `, oldest ${Math.floor(outbox.oldestMs / 1000)} s` : "";
      print(row("Outbox", `on, ${outbox.waiting} waiting${oldest}`));
    }
    let lanTrace = "";
    try {
      lanTrace = await readFile6(sessionTracePath, "utf8");
    } catch {}
    const lanLines = renderLanTrace(parseLanTrace(lanTrace), now());
    if (lanLines.length > 0) {
      print(row("LAN", lanLines[0]));
      for (const l of lanLines.slice(1))
        print(cont(l));
    }
    const free = await isFreeMode(now(), deps.freeModePath);
    if (free) {
      print(row("Approvals", "off — free pairing, prompts stay in this terminal"));
    } else if (await localApprovalsState(noHoldPath) === "on") {
      print(row("Approvals", "on — permission prompts are held and sent to your phone"));
    } else {
      print(row("Approvals", "PAUSED — prompts stay in this terminal, your phone is never asked"));
      print(cont(audience ? `→ run ${ui.approvalsOn}` : `→ run your agent's approvals command, e.g. ${ui.approvalsOn}`));
    }
  }
  const perAgent = { claude: 0, codex: 0, opencode: 0, cursor: 0, antigravity: 0, devin: 0 };
  let totalSessions = 0;
  try {
    for (const name of await readdir6(sessionsDir)) {
      if (!name.endsWith(".json"))
        continue;
      totalSessions++;
      let kind = "claude";
      try {
        const parsed = JSON.parse(await readFile6(join3(sessionsDir, name), "utf8"));
        if (typeof parsed.agent === "string" && parsed.agent.length > 0)
          kind = parsed.agent;
      } catch {}
      if (kind in perAgent)
        perAgent[kind]++;
    }
  } catch {}
  let plugin = { installed: false, enabled: true, trusted: 0, ccTrusted: 0 };
  try {
    plugin = parseCodexPluginState(await readFile6(codexConfigPath, "utf8"));
  } catch {}
  let legacyEvents = 0;
  try {
    legacyEvents = countCodexHookEvents(await readFile6(codexHooksPath, "utf8"));
  } catch {}
  async function hooksRow(kind, opts) {
    const stamp = await readMsMarker(opts.stampPath);
    const own = audience === kind;
    if (!own && !opts.installed && stamp <= 0)
      return { value: "not set up here", stamp };
    const sessionMtime = config ? await newestFileMtime(opts.sessionsDir, opts.match) : 0;
    if (hooksAppearStale(now(), sessionMtime, stamp)) {
      const seen = stamp > 0 ? `the last one was ${humanAge(now() - stamp)}` : "none has ever run";
      return {
        value: "NOT FIRING",
        problem: {
          what: `${AGENT_UI[kind].name} was active ${humanAge(now() - sessionMtime)} but Nomo never heard about it (${seen}) — nothing new will reach your phone.`,
          fix: opts.hint.trim()
        },
        stamp
      };
    }
    if (stamp > 0)
      return { value: `firing · last ${humanAge(now() - stamp)}`, stamp };
    return { value: own ? "no activity yet — it stamps on your next turn" : "not set up here", stamp };
  }
  const sessionText = (n) => {
    if (n === 0)
      return "none yet";
    if (n === totalSessions)
      return `${n} tracked`;
    return `${n} of ${totalSessions} tracked here`;
  };
  const claudeHooks = await hooksRow("claude", {
    installed: audience === "claude",
    sessionsDir: claudeProjectsDir,
    match: claudeAdapter.sessionMatch,
    stampPath: lastHookClaudePath,
    hint: claudeAdapter.hooksNotFiringHint
  });
  const claudeReport = {
    kind: "claude",
    present: perAgent.claude > 0 || claudeHooks.stamp > 0,
    hooksLabel: "Hooks",
    hooks: claudeHooks.value,
    sessions: sessionText(perAgent.claude),
    sessionCount: perAgent.claude,
    detail: [],
    problems: claudeHooks.problem ? [claudeHooks.problem] : []
  };
  const codexHooks = await hooksRow("codex", {
    installed: plugin.installed,
    sessionsDir: codexSessionsDir,
    match: codexAdapter.sessionMatch,
    stampPath: lastHookCodexPath,
    hint: codexAdapter.hooksNotFiringHint
  });
  let pluginState;
  if (plugin.installed) {
    if (!plugin.enabled)
      pluginState = "installed, disabled";
    else if (plugin.trusted === 0)
      pluginState = "installed, hooks NOT trusted";
    else
      pluginState = `installed, trusted (${plugin.trusted}/${CODEX_PLUGIN_HOOK_COUNT})`;
  } else if (legacyEvents > 0) {
    pluginState = `legacy hooks.json (${legacyEvents} events)`;
  } else {
    pluginState = "not installed";
  }
  const codexProblems = [];
  if (codexHooks.problem)
    codexProblems.push(codexHooks.problem);
  if (plugin.installed && !plugin.enabled) {
    codexProblems.push({
      what: "The Nomo plugin is switched off in Codex — Codex sessions never reach your phone.",
      fix: "re-enable the nomo plugin in Codex"
    });
  }
  if (plugin.installed && plugin.enabled && plugin.trusted === 0) {
    codexProblems.push({
      what: "Codex has not trust-reviewed Nomo's hooks, so Codex sessions stay invisible.",
      fix: "in Codex run /hooks and trust the Nomo entries"
    });
  }
  if (plugin.installed && plugin.enabled && legacyEvents > 0) {
    codexProblems.push({
      what: `~/.codex/hooks.json still has ${legacyEvents} legacy Nomo event(s) — every Codex event is sent twice.`,
      fix: "delete the Nomo entries (command contains codex-status.mjs) from ~/.codex/hooks.json"
    });
  }
  if (plugin.trusted > 0 && plugin.ccTrusted > 0) {
    codexProblems.push({
      what: "Also runs the Claude Code plugin's hooks on every Codex event — double the work, no benefit.",
      fix: "in Codex run /hooks and untrust the `nomo-cc@nomo` entries"
    });
  }
  const codexDetail = [["Plugin", pluginState]];
  if (!plugin.installed && legacyEvents > 0) {
    codexDetail.push(["", "these still work, but the native Nomo plugin is the supported path now"]);
  }
  codexDetail.push(["Plan", await codexAppServerAvailable() ? "questions are answerable from your phone" : "questions can only be answered here — run `codex app-server daemon start` before launching Codex"]);
  const codexReport = {
    kind: "codex",
    present: plugin.installed || legacyEvents > 0 || perAgent.codex > 0 || codexHooks.stamp > 0,
    hooksLabel: "Hooks",
    hooks: codexHooks.value,
    sessions: sessionText(perAgent.codex),
    sessionCount: perAgent.codex,
    detail: codexDetail,
    problems: codexProblems
  };
  const opencodeStamp = await readMsMarker(lastHookOpencodePath);
  let opencodeStub;
  let opencodeTarget;
  for (const path of opencodeStubs) {
    const text = await readFile6(path, "utf8").catch(() => null);
    if (text === null)
      continue;
    opencodeStub = path;
    opencodeTarget = opencodeStubTarget(text);
    break;
  }
  const opencodeProblems = [];
  if (opencodeTarget !== undefined && !await flagExists(opencodeTarget)) {
    opencodeProblems.push({
      what: `The OpenCode plugin points at ${opencodeTarget}, which is gone — OpenCode loads nothing.`,
      fix: "re-run plugin/scripts/opencode-install.sh from your nomo checkout"
    });
  }
  const quiet = opencodeStamp <= 0 && opencodeStub !== undefined;
  const opencodeLiveness = opencodeStamp > 0 ? `loaded · last activity ${humanAge(now() - opencodeStamp)}` : quiet ? "installed · no activity yet" : audience === "opencode" ? "no activity yet — the plugin stamps on your next turn" : "not set up here";
  const opencodeReport = {
    kind: "opencode",
    present: opencodeStub !== undefined || perAgent.opencode > 0 || opencodeStamp > 0,
    hooksLabel: "Plugin",
    hooks: opencodeLiveness,
    sessions: sessionText(perAgent.opencode),
    sessionCount: perAgent.opencode,
    detail: quiet ? [["", "plugins load once at OpenCode start — restart it if sessions aren't reaching your phone"]] : [],
    problems: opencodeProblems
  };
  const cursorInstalled = (await readFile6(cursorHooksPath, "utf8").catch(() => "")).includes(CURSOR_HOOK_MARKER);
  const cursorHooks = await hooksRow("cursor", {
    installed: cursorInstalled,
    sessionsDir: cursorProjectsDir,
    match: cursorAdapter.sessionMatch,
    stampPath: lastHookCursorPath,
    hint: cursorAdapter.hooksNotFiringHint
  });
  const cursorReport = {
    kind: "cursor",
    present: cursorInstalled || perAgent.cursor > 0 || cursorHooks.stamp > 0,
    hooksLabel: "Hooks",
    hooks: cursorHooks.value,
    sessions: sessionText(perAgent.cursor),
    sessionCount: perAgent.cursor,
    detail: [["Mode", "read-only — sessions show on your phone; approvals stay in Cursor"]],
    problems: cursorHooks.problem ? [cursorHooks.problem] : []
  };
  const antigravityInstalled = (await readFile6(antigravityHooksPath, "utf8").catch(() => "")).includes(ANTIGRAVITY_HOOK_MARKER);
  const antigravityHooks = await hooksRow("antigravity", {
    installed: antigravityInstalled,
    sessionsDir: antigravityAdapter.sessionsDir(),
    match: antigravityAdapter.sessionMatch,
    stampPath: lastHookAntigravityPath,
    hint: antigravityAdapter.hooksNotFiringHint
  });
  const antigravityReport = {
    kind: "antigravity",
    present: antigravityInstalled || perAgent.antigravity > 0 || antigravityHooks.stamp > 0,
    hooksLabel: "Hooks",
    hooks: antigravityHooks.value,
    sessions: sessionText(perAgent.antigravity),
    sessionCount: perAgent.antigravity,
    detail: [["Mode", "sessions show on your phone; Allow/Deny for shell commands and file writes, and Interrupt"]],
    problems: antigravityHooks.problem ? [antigravityHooks.problem] : []
  };
  const devinInstalled = devinConfigText.includes(DEVIN_HOOK_MARKER) || devinViaPlugin;
  const devinInstall = devinViaPlugin && devinViaHooks ? "both installed — plugin idle (Nomo uses the nomo-ai hooks)" : devinViaPlugin ? "plugin" : devinConfigText.includes(DEVIN_HOOK_MARKER) ? "hooks (nomo-ai --devin)" : undefined;
  const devinHooks = await hooksRow("devin", {
    installed: devinInstalled,
    sessionsDir: devinAdapter.sessionsDir(),
    match: devinAdapter.sessionMatch,
    stampPath: lastHookDevinPath,
    hint: devinAdapter.hooksNotFiringHint
  });
  const devinReport = {
    kind: "devin",
    present: devinInstalled || perAgent.devin > 0 || devinHooks.stamp > 0,
    hooksLabel: "Hooks",
    hooks: devinHooks.value,
    sessions: sessionText(perAgent.devin),
    sessionCount: perAgent.devin,
    detail: [
      ...devinInstall ? [["Install", devinInstall]] : [],
      ["Mode", "sessions show on your phone; answer its prompts and questions, or interrupt it"]
    ],
    problems: devinHooks.problem ? [devinHooks.problem] : []
  };
  if (deps.plain) {
    const approvalsOn = await localApprovalsState(noHoldPath) === "on";
    const lastSendTs = await readMsMarker(lastSendPath);
    for (const line of plainStatusLines({
      paired: config !== null,
      pending: Boolean(pending),
      machine: config?.machineName,
      approvalsOn,
      lastActivityAgo: (antigravityHooks.stamp || lastSendTs) > 0 ? now() - (antigravityHooks.stamp || lastSendTs) : undefined,
      agentSetUp: antigravityInstalled,
      agentProblem: antigravityHooks.problem !== undefined
    }))
      out(line);
    return 0;
  }
  const reports = { claude: claudeReport, codex: codexReport, opencode: opencodeReport, cursor: cursorReport, antigravity: antigravityReport, devin: devinReport };
  if (audience) {
    renderOwn(reports[audience], `${AGENT_UI[audience].name} — you are here`, print);
    const others = AGENT_ORDER.filter((k) => k !== audience && reports[k].present);
    if (others.length > 0) {
      print("");
      print("Also on this computer");
      for (const k of others)
        renderOther(reports[k], print, terminalCommand("status", deps.shortCommandPath));
    }
  } else {
    for (const k of AGENT_ORDER)
      renderOwn(reports[k], AGENT_UI[k].name, print);
  }
  return 0;
}
function plainAge(ms) {
  const m = Math.floor(Math.max(0, ms) / 60000);
  if (m < 1)
    return "just now";
  if (m < 60)
    return `${m} min ago`;
  const h = Math.floor(m / 60);
  if (h < 24)
    return `${h} hour${h === 1 ? "" : "s"} ago`;
  const d = Math.floor(h / 24);
  return `${d} day${d === 1 ? "" : "s"} ago`;
}
function plainStatusLines(s) {
  const lines = [];
  if (!s.paired) {
    lines.push(s.pending ? "⏳ Pairing was started, but your phone hasn't scanned the code yet. Type /nomo-pair to try again." : "❌ This computer isn't connected to your phone yet. Type /nomo-pair to connect it.");
  } else {
    const who = s.machine ? ` as “${s.machine}”` : "";
    const last = s.lastActivityAgo === undefined ? "none yet" : plainAge(s.lastActivityAgo);
    lines.push(`✅ Connected to your phone${who} · Phone approvals: ${s.approvalsOn ? "on" : "paused"} · Last activity: ${last}`);
  }
  if (!s.agentSetUp) {
    lines.push("⚠️ Antigravity isn't set up to send sessions to Nomo yet. Run the Nomo installer (bunx nomo-ai --antigravity), then restart Antigravity.");
  } else if (s.agentProblem) {
    lines.push("⚠️ Nomo hasn't heard from Antigravity lately. Restart Antigravity — if that doesn't help, run the Nomo installer again (bunx nomo-ai --antigravity).");
  }
  if (s.paired && !s.approvalsOn)
    lines.push("⏸️ Phone approvals are paused. Type /nomo-approvals on to turn them back on.");
  return lines;
}
function parseAudience(argv) {
  for (const arg of argv) {
    if (arg === "claude" || arg === "codex" || arg === "opencode" || arg === "cursor" || arg === "antigravity" || arg === "devin")
      return arg;
  }
  return;
}
if (__require.main == __require.module) {
  if (process.argv.includes("--check")) {
    console.log("usage: status [claude|codex|opencode|cursor|antigravity|devin] [--plain] [--check]  — show pairing, delivery and per-agent health (--plain: a few lines in plain words)");
    process.exit(0);
  }
  process.exit(await statusCmd({ audience: parseAudience(process.argv.slice(2)), plain: process.argv.includes("--plain") }));
}
export {
  countCodexHookEvents,
  hooksAppearStale,
  humanAge,
  parseAudience,
  parseCodexPluginState,
  parseLanTrace,
  plainAge,
  plainStatusLines,
  renderLanTrace,
  runtimeFloorWarning,
  statusCmd
};
