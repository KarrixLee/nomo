// gen-vectors-m2 — the golden vectors Rust milestone M2 needs, generated FROM the TypeScript engine
// (plan §6.1, Linear NOM-227). Same file shape as spec/gen-vectors.ts, which another milestone owns:
//
//   bun spec/gen-vectors-m2.ts            write every spec/vectors/m2-<family>.json
//   bun spec/gen-vectors-m2.ts --check    exit 1 if any committed file differs from a fresh generation
//
// Each file: {family, source, note?, rows: [{name, input, expected}]}. `expected` is always what the TS
// function returned (or the exact file text it wrote), never a value typed in by hand. Strings that must
// match byte for byte are stored as strings. Inputs are deterministic: fixed keys and IVs, a pinned clock
// (`Date.now` is replaced while a row runs), temp directories whose path is replaced by "<root>".

import { mkdtempSync, readFileSync, rmSync, writeFileSync, mkdirSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  b64url, decryptBlob, deriveE2EKey, deriveLanKey, deriveRatchetKey, encryptBlobWithIVForVectors, fromB64url, sha256Hex,
} from "../src/core/crypto";
import { deriveCodeIkm } from "../src/core/pair-code";
import {
  appendCodexBridgeMarker, appendFittedPlan, appendFittedPlanAndDebug, branchFromHead, completePendingPairing, decryptDeviceName,
  folderIdentity, folderKeyFromCwd, formatDecisionHoldDebug, formatPlanPickerDebug, formatWatchdogPidfile, fullTextForRecord,
  parseConfig, parsePendingConfig, parseWatchdogPidfile, recordFullTextIsComplete, resolveGitDir, sealedBlobChars,
  settleDecisionHoldRecordAt, stampPermissionDetailFullAt, versionCore, watchdogBuildDiffers, watchdogBuildStamp,
  watchdogVersionOutranks, writeDecisionHoldAt, writeInterruptFlagAt,
} from "../src/core/shared";
import { buildEnvelope, computerUseAccessDetail, detailForHook, requestUserInputDetail, trackSessionAt } from "../src/core/hook";
import { markDoneDeliveredAt, markUpdatePendingAt } from "../src/core/outbox";
import { enqueueReply, writeReceipt } from "../src/core/antigravity-inbox";

const DIR = join(import.meta.dir, "vectors");
const E2E = JSON.parse(readFileSync(join(import.meta.dir, "../src/core/cc-e2e-test-vectors.json"), "utf8"));
const KEY_HEX = "256a40ccc3cbb4c7338d5fe2bfbf7ae2f021d46a71a99c0d9a935f48e9a6fe22";
const NOW = 1795960992221;
/** A pairing id of the real shape (32 lowercase hex, as `pair` mints it). */
const PID = "00112233445566778899aabbccddeeff";

type Bytes = Uint8Array<ArrayBuffer>;
const hex = (h: string) => Uint8Array.from(h.match(/../g) ?? [], (x) => parseInt(x, 16)) as Bytes;
const toHex = (b: Uint8Array) => Buffer.from(b).toString("hex");

interface Row { name: string; input: unknown; expected: unknown }
interface Family { source: string; note?: string; rows: () => Promise<Row[]> }

/** Run `fn` with Date.now pinned to `at`. */
async function atClock<T>(at: number, fn: () => Promise<T>): Promise<T> {
  const real = Date.now;
  Date.now = () => at;
  try { return await fn(); } finally { Date.now = real; }
}

/** A fresh temp dir; `rel()` turns an absolute path inside it into "<root>/…". */
function scratch() {
  const root = mkdtempSync(join(tmpdir(), "nomo-m2-vec-"));
  return { root, rel: (p: string | undefined) => (p === undefined ? null : p.split(root).join("<root>")), done: () => rmSync(root, { recursive: true, force: true }) };
}

/** Seal arbitrary UTF-8 text (not JSON) with a fixed IV, WebCrypto directly: the raw-text device names. */
async function sealText(keyHex: string, text: string, ivHex: string): Promise<string> {
  const k = await crypto.subtle.importKey("raw", hex(keyHex), "AES-GCM", false, ["encrypt"]);
  const ct = new Uint8Array(await crypto.subtle.encrypt({ name: "AES-GCM", iv: hex(ivHex) }, k, new TextEncoder().encode(text)));
  return Buffer.concat([Buffer.from(hex(ivHex)), Buffer.from(ct)]).toString("base64");
}

const orNull = <T>(f: () => T): T | null => { try { return f(); } catch { return null; } };

const FAMILIES: Record<string, Family> = {
  "m2-crypto": {
    source: "src/core/crypto.ts (deriveE2EKey, deriveLanKey, deriveRatchetKey, sha256Hex, b64url, fromB64url, decryptBlob), src/core/pair-code.ts deriveCodeIkm, src/core/shared.ts decryptDeviceName",
    note: "Carries src/core/cc-e2e-test-vectors.json (the cross-platform KATs the phone also asserts), each value re-derived here by the TS functions. zHex is the KAT file's (TS exposes only K1, which is checked).",
    rows: async () => {
      const rows: Row[] = [];
      const k0 = await deriveE2EKey(hex(E2E.hkdf.qrSecretHex), hex(E2E.hkdf.phoneNonceHex));
      if (toHex(k0) !== E2E.hkdf.expectedKeyHex) throw new Error("hkdf KAT drifted");
      rows.push({ name: "hkdf K0", input: { ikmHex: E2E.hkdf.qrSecretHex, phoneNonceHex: E2E.hkdf.phoneNonceHex }, expected: { keyHex: toHex(k0) } });
      const lan = await deriveLanKey(hex(E2E.lan.e2eKeyHex), E2E.lan.pairingId);
      rows.push({ name: "lan key", input: { e2eKeyHex: E2E.lan.e2eKeyHex, pairingId: E2E.lan.pairingId }, expected: { lanKeyHex: toHex(lan) } });
      const r = E2E.ratchet;
      const codeIkm = await deriveCodeIkm(r.words, r.pairingId);
      const rk0 = await deriveE2EKey(codeIkm, hex(r.phoneNonceHex));
      const k1 = await deriveRatchetKey(fromB64url(r.dPC_pkcs8), hex(r.qphHex), rk0, r.pairingId);
      if (toHex(k1) !== r.k1Hex) throw new Error("ratchet KAT drifted");
      rows.push({
        name: "ratchet",
        input: { pairingId: r.pairingId, words: r.words, phoneNonceHex: r.phoneNonceHex, dPC_pkcs8: r.dPC_pkcs8, dPh_pkcs8: r.dPh_pkcs8, qpcHex: r.qpcHex, qphHex: r.qphHex },
        expected: { codeIkmHex: toHex(codeIkm), k0Hex: toHex(rk0), zHex: r.zHex, k1Hex: toHex(k1) },
      });
      let i = 0;
      for (const g of E2E.gcm) {
        const opened = JSON.stringify(await decryptBlob(hex(g.keyHex), g.blobB64));
        if (opened !== JSON.stringify(g.plaintextJson)) throw new Error("gcm KAT drifted");
        rows.push({ name: `gcm ${i++}`, input: { keyHex: g.keyHex, blobB64: g.blobB64 }, expected: { plaintextText: opened } });
      }
      for (const req of [["request", E2E.lan.requestEnvelopeB64, E2E.lan.requestPlaintextJson], ["response", E2E.lan.responseEnvelopeB64, E2E.lan.responsePlaintextJson]] as const) {
        const opened = JSON.stringify(await decryptBlob(lan, req[1]));
        if (opened !== JSON.stringify(req[2])) throw new Error("lan envelope KAT drifted");
        rows.push({ name: `gcm lan ${req[0]}`, input: { keyHex: toHex(lan), blobB64: req[1] }, expected: { plaintextText: opened } });
      }
      for (const text of ["", "abc", "pc-secret-修正 🚀"]) rows.push({ name: `sha256Hex ${JSON.stringify(text)}`, input: { text }, expected: { hex: await sha256Hex(text) } });
      for (const text of ["-_8", "+/8=", "QQ=", "QQ", " Q Q ", "QR==", "Q", "@@", "AAECAw", "AAECAw==", "AA\nEC Aw", "QQ===", ""]) {
        rows.push({ name: `fromB64url ${JSON.stringify(text)}`, input: { text }, expected: { hex: orNull(() => toHex(fromB64url(text))) } });
      }
      for (const h of ["", "fb", "fbff", "fbffbf", "000102030405060708090a0b0c0d0e0f"]) {
        rows.push({ name: `b64url ${h}`, input: { hex: h }, expected: { url: b64url(hex(h)), std: Buffer.from(hex(h)).toString("base64") } });
      }
      const names: [string, string][] = [
        ["json string", JSON.stringify("Karrix's iPhone")], ["json string with slash", JSON.stringify("a/b 修正")], ["raw text trimmed", "  My Phone \n"],
        ["empty json string keeps its quotes", JSON.stringify("")], ["blank", " \t "], ["json number", "42"], ["bom-trimmed raw", "﻿Phone　"],
      ];
      let n = 0;
      for (const [label, text] of names) {
        const iv = (n++).toString(16).padStart(2, "0").repeat(12);
        const blob = await sealText(KEY_HEX, text, iv);
        rows.push({ name: `deviceName ${label}`, input: { keyHex: KEY_HEX, blob }, expected: { name: await decryptDeviceName(hex(KEY_HEX), blob) } });
      }
      return rows;
    },
  },

  "m2-fit": {
    source: "src/core/shared.ts sealedBlobChars, appendFittedPlan, appendFittedPlanAndDebug, fullTextForRecord, recordFullTextIsComplete, formatPlanPickerDebug, formatDecisionHoldDebug, appendCodexBridgeMarker",
    note: "Plans are built from {repeat,count} specs (fill = repeat repeated count times, then tail) so files stay small; expected texts are exact JSON.stringify output. Big full texts are pinned by sha256 + code-point length.",
    rows: async () => {
      const rows: Row[] = [];
      for (const n of [0, 1, 2, 3, 4, 100, 2965, 2966, 2967, 2968, 2969, 2970]) rows.push({ name: `sealedBlobChars ${n}`, input: { n }, expected: { chars: sealedBlobChars(n) } });
      type Spec = { repeat: string; count: number; tail?: string };
      const build = (s: Spec | string | null) => (s === null ? undefined : typeof s === "string" ? s : s.repeat.repeat(s.count) + (s.tail ?? ""));
      const base = { status: "working", title: "Plan", machine: "Mac", label: "proj", sid: "s1", pluginVersion: "0.0.0-dev" };
      const bigBase = { ...base, title: "T".repeat(2900) };
      const planCases: [string, object, Spec | string | null, Spec | string | null][] = [
        ["no plan", base, null, null],
        ["empty plan", base, "", null],
        ["short plan whole", base, "# Plan\n- step \"one\"\n- two/three", null],
        ["exactly 1800 code points", base, { repeat: "a", count: 1800 }, null],
        ["1801 code points is cut", base, { repeat: "a", count: 1801 }, null],
        ["long ascii", base, { repeat: "abc ", count: 1500 }, null],
        ["cjk eats bytes", base, { repeat: "修", count: 1700 }, null],
        ["emoji", base, { repeat: "🚀", count: 900 }, null],
        ["escapes expand", base, { repeat: "\"\\\n\t", count: 700 }, null],
        ["base too big for even the marker", bigBase, { repeat: "x", count: 50 }, null],
        ["base near the ceiling", { ...base, title: "T".repeat(2800) }, { repeat: "y", count: 400 }, null],
        ["dbg short", base, null, "0.0.0-dev ev:stop cls:done mk:0 dq:na(na) ttl:- by:h"],
        ["dbg capped at 200", base, null, { repeat: "d", count: 300 }],
        ["dbg dropped first when it overflows", { ...base, title: "T".repeat(2850) }, null, { repeat: "d", count: 150 }],
        ["plan fitted then dbg tried", base, { repeat: "p", count: 2600 }, "dbg-line"],
        ["plan and dbg both fit", base, "small plan", "small dbg"],
        ["cjk dbg", base, null, { repeat: "修", count: 250 }],
      ];
      for (const [name, b, plan, dbg] of planCases) {
        const p = build(plan), d = build(dbg);
        const fittedPlan = JSON.stringify(appendFittedPlan(b as Record<string, unknown>, p));
        const fittedBoth = JSON.stringify(appendFittedPlanAndDebug(b as Record<string, unknown>, p, d));
        rows.push({ name: `fit ${name}`, input: { base: b, plan, dbg }, expected: { appendFittedPlan: fittedPlan, appendFittedPlanAndDebug: fittedBoth } });
      }
      const fullCases: [string, Spec | string | null, Spec | string | null][] = [
        ["undefined", null, null], ["empty", "", "x"], ["unchanged", "same", "same"], ["dropped", "whole plan", null],
        ["cut", "a long plan", "a lo\n…"], ["at the cap", { repeat: "a", count: 262_144 }, null], ["over the cap", { repeat: "b", count: 262_145 }, null],
        ["emoji over the cap", { repeat: "🚀", count: 262_150 }, "x"],
      ];
      for (const [name, full, fitted] of fullCases) {
        const out = fullTextForRecord(build(full), build(fitted));
        rows.push({
          name: `fullTextForRecord ${name}`, input: { full, fitted },
          expected: out === undefined ? { text: null } : { sha256: await sha256Hex(out), codePoints: Array.from(out).length, complete: recordFullTextIsComplete(out) },
        });
      }
      type DbgIn = Parameters<typeof formatPlanPickerDebug>[0];
      const dbgCases: [string, DbgIn][] = [
        ["minimal", { event: "Stop", classifier: "done", by: "h" }],
        ["every field", { event: "PreToolUse", classifier: "attn", marker: "v", daemon: "wait", daemonDisposition: "keep", ttl: "12m", by: "wd", version: "2.5.4" }],
        ["tokens are sanitised", { event: "  Pre Tool/Use!! ", classifier: "--Work--", by: "n", version: "2.5.4+Codex.1", ttl: "-" }],
        ["empty token is na", { event: "!!!", classifier: "", by: "h", version: "" }],
        ["unicode is dashed", { event: "修正🚀ev", classifier: "ok", by: "h" }],
        ["capped at 200", { event: "e".repeat(250), classifier: "c", by: "h" }],
      ];
      for (const [name, input] of dbgCases) rows.push({ name: `formatPlanPickerDebug ${name}`, input, expected: { text: formatPlanPickerDebug(input) } });
      for (const [name, input] of [["plain", { requestId: "abcdef123456", pid: 42, version: "2.5.4" }], ["sanitised id", { requestId: "AB/cd:EF99", pid: 7 }]] as const) {
        rows.push({ name: `formatDecisionHoldDebug ${name}`, input, expected: { text: formatDecisionHoldDebug(input) } });
      }
      const markerCases: [string, string | null, boolean][] = [
        ["undefined passes", null, true], ["empty passes", "", true], ["appended once", "2.5.4 ev:x", true], ["re-appended at the end", "2.5.4 cxbridge:down ev:x cxbridge:down", true],
        ["stripped when up", "2.5.4 ev:x cxbridge:down", false], ["dropped whole when too long", "z".repeat(190), true],
      ];
      for (const [name, dbg, down] of markerCases) {
        rows.push({ name: `appendCodexBridgeMarker ${name}`, input: { dbg, down }, expected: { text: appendCodexBridgeMarker(dbg ?? undefined, down) ?? null } });
      }
      return rows;
    },
  },

  "m2-version": {
    source: "src/core/shared.ts versionCore, watchdogVersionOutranks, watchdogBuildDiffers, watchdogBuildStamp",
    note: "buildStamp rows: the FNV-1a stamp of a file holding contentHex (or contentSpec {byteFrom0To255Times}).",
    rows: async () => {
      const rows: Row[] = [];
      for (const v of ["2.5.4", "2.5.4+codex.1", "0.0.0-dev", " 2.10.0 ", "2.5", "v2.5", "2..5", "", "2.5.4-rc.1+x", "02.5", "2.5.", "1", "2.5.4\n", "9007199254740993.1"]) {
        rows.push({ name: `versionCore ${JSON.stringify(v)}`, input: { version: v }, expected: { core: versionCore(v) ?? null } });
      }
      const pairs: [string, string | null][] = [
        ["2.5.4", "2.5.3"], ["2.5.3", "2.5.4"], ["2.10.0", "2.9.0"], ["2.1.1", "2.0.2"], ["2.5.4", "2.5.4"], ["2.5.4", null], ["2.5.4", "garbage"],
        ["garbage", "2.5.4"], ["0.0.0-dev", "2.5.3"], ["2.5.4+rust.1", "2.5.4"], ["2.5", "2.5.0"], ["2.5.0.1", "2.5"], ["3", "2.99.99"],
      ];
      for (const [mine, incumbent] of pairs) {
        rows.push({ name: `outranks ${mine} over ${incumbent}`, input: { mine, incumbent }, expected: { outranks: watchdogVersionOutranks(mine, incumbent ?? undefined) } });
      }
      for (const [a, b] of [[null, "x"], ["x", null], ["x", "x"], ["x", "y"], [null, null]] as const) {
        rows.push({ name: `buildDiffers ${a} ${b}`, input: { incumbent: a, current: b }, expected: { differs: watchdogBuildDiffers(a ?? undefined, b ?? undefined) } });
      }
      const s = scratch();
      try {
        const contents: [string, Uint8Array][] = [
          ["empty", new Uint8Array(0)], ["a", new TextEncoder().encode("a")], ["utf8", new TextEncoder().encode("修正 🚀\n")],
          ["every byte", Uint8Array.from({ length: 256 }, (_, i) => i)],
        ];
        for (const [name, bytes] of contents) {
          const p = join(s.root, name);
          writeFileSync(p, bytes);
          rows.push({ name: `buildStamp ${name}`, input: { contentHex: toHex(bytes) }, expected: { stamp: watchdogBuildStamp(p) ?? null } });
        }
        rows.push({ name: "buildStamp unreadable", input: { contentHex: null }, expected: { stamp: watchdogBuildStamp(join(s.root, "absent")) ?? null } });
      } finally { s.done(); }
      return rows;
    },
  },

  "m2-pidfile": {
    source: "src/core/shared.ts formatWatchdogPidfile, parseWatchdogPidfile",
    rows: async () => {
      const rows: Row[] = [];
      for (const [pid, version, build] of [[123, "2.5.4", "abc12"], [123, "2.5.4", undefined], [7, "0.0.0-dev", ""]] as const) {
        rows.push({ name: `format ${pid} ${version} ${build}`, input: { pid, version, build: build ?? null }, expected: { text: formatWatchdogPidfile(pid, version, build) } });
      }
      for (const raw of ["123 2.5.4 abc", "123 2.5.4", "123", " 42\t2.5.4 \n", "12abc 2.5.4", "-5 x", "0 x", "", "abc", "123 2.5.4 b extra", "1e3 x", "0x10", "+7 v", "  ", "2147483647 v", "  9 v　b"]) {
        rows.push({ name: `parse ${JSON.stringify(raw)}`, input: { raw }, expected: { parsed: parseWatchdogPidfile(raw) } });
      }
      return rows;
    },
  },

  "m2-config": {
    source: "src/core/shared.ts parseConfig, parsePendingConfig, completePendingPairing (the completed config.json and free-mode it writes, driven by a fake relay)",
    note: "parsed keys are hex; absent optionals are omitted. Completion rows: the pending config is the ratchet KAT's pairing; the fake relay answers /pair/status with the phone's claim.",
    rows: async () => {
      const rows: Row[] = [];
      const key = b64url(hex(KEY_HEX));
      const configs: [string, string][] = [
        ["valid", JSON.stringify({ url: "https://api.nomo.gg", pairingId: PID, pcSecret: "s1", e2eKeyB64: key, machineName: "Test Mac" })],
        ["one trailing slash stripped", JSON.stringify({ url: "https://x.example//", pairingId: PID, pcSecret: "s1", e2eKeyB64: key })],
        ["std padded key still parses", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", e2eKeyB64: Buffer.from(hex(KEY_HEX)).toString("base64") })],
        ["empty machineName is absent", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", e2eKeyB64: key, machineName: "" })],
        ["non-string machineName is absent", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", e2eKeyB64: key, machineName: 5 })],
        ["short key", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", e2eKeyB64: "AAAA" })],
        ["bad base64 key", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", e2eKeyB64: "@@@" })],
        ["old {url,key}", JSON.stringify({ url: "u", key: "k" })],
        ["number pairingId", JSON.stringify({ url: "u", pairingId: 1, pcSecret: "s", e2eKeyB64: key })],
        ["array", JSON.stringify(["u", "p", "s", key])],
        ["not json", "{url:"],
        ["pending is not completed", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", qrSecretB64: b64url(new Uint8Array(16)) })],
        ["non-hex pairingId (TS accepts; Rust refuses, plan 5.6 D15)", JSON.stringify({ url: "u", pairingId: "p1", pcSecret: "s", e2eKeyB64: key })],
        ["unknown keys tolerated", JSON.stringify({ x: [1], url: "u", pairingId: PID, pcSecret: "s", e2eKeyB64: key, cloud: { a: 1 } })],
      ];
      const showConfig = (c: ReturnType<typeof parseConfig>) => c && ({ url: c.url, pairingId: c.pairingId, pcSecret: c.pcSecret, e2eKeyHex: toHex(c.e2eKey), ...(c.machineName ? { machineName: c.machineName } : {}) });
      for (const [name, raw] of configs) rows.push({ name: `parseConfig ${name}`, input: { raw }, expected: { config: showConfig(parseConfig(raw)) } });
      const qr = b64url(Uint8Array.from({ length: 16 }, (_, i) => i));
      const pendings: [string, string][] = [
        ["minimal", JSON.stringify({ url: "https://api.nomo.gg/", pairingId: PID, pcSecret: "s", qrSecretB64: qr })],
        ["full", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", qrSecretB64: qr, pcEphPrivB64: E2E.ratchet.dPC_pkcs8, codeIkmB64: b64url(hex(KEY_HEX)), machineName: "M", createdAt: NOW })],
        ["wrong-length codeIkm ignored", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", qrSecretB64: qr, codeIkmB64: "AAAA" })],
        ["corrupt pcEphPriv ignored", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", qrSecretB64: qr, pcEphPrivB64: "@@" })],
        ["string createdAt ignored", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", qrSecretB64: qr, createdAt: "1" })],
        ["completed is not pending", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", qrSecretB64: qr, e2eKeyB64: key })],
        ["non-hex pairingId (TS accepts; Rust refuses, plan 5.6 D15)", JSON.stringify({ url: "u", pairingId: "P", pcSecret: "s", qrSecretB64: qr })],
        ["15-byte qrSecret", JSON.stringify({ url: "u", pairingId: PID, pcSecret: "s", qrSecretB64: b64url(new Uint8Array(15)) })],
      ];
      for (const [name, raw] of pendings) {
        const p = parsePendingConfig(raw);
        rows.push({
          name: `parsePendingConfig ${name}`, input: { raw },
          expected: {
            pending: p && {
              url: p.url, pairingId: p.pairingId, pcSecret: p.pcSecret, qrSecretHex: toHex(p.qrSecret),
              ...(p.codeIkm ? { codeIkmHex: toHex(p.codeIkm) } : {}), ...(p.pcEphPriv ? { pcEphPrivHex: toHex(p.pcEphPriv) } : {}),
              ...(p.machineName ? { machineName: p.machineName } : {}), ...(p.createdAt !== undefined ? { createdAt: p.createdAt } : {}),
            },
          },
        });
      }
      // Completion: the phone's side of the ratchet KAT claims a pending pairing written by `pair`.
      const r = E2E.ratchet;
      const codeIkm = await deriveCodeIkm(r.words, r.pairingId);
      for (const [name, path, machineName, suspended] of [["qr path, named machine", undefined, "Test Mac", false], ["code path, free claim", "code", undefined, true]] as const) {
        const s = scratch();
        try {
          const qrSecret = hex(E2E.hkdf.qrSecretHex);
          const pending = { url: "https://relay.test", pairingId: r.pairingId, pcSecret: "pc-secret", qrSecret, codeIkm, pcEphPriv: fromB64url(r.dPC_pkcs8), ...(machineName ? { machineName } : {}), createdAt: NOW };
          const ikm = path === "code" ? codeIkm : qrSecret;
          const k0 = await deriveE2EKey(ikm, hex(r.phoneNonceHex));
          const k1 = await deriveRatchetKey(fromB64url(r.dPh_pkcs8), hex(r.qpcHex), k0, r.pairingId);
          const deviceNameEnc = await encryptBlobWithIVForVectors(k1, "Karrix's iPhone" as unknown as object, hex("0c".repeat(12)));
          const status = { state: "claimed", phoneNonce: b64url(hex(r.phoneNonceHex)), deviceNameEnc, phoneEphPub: b64url(hex(r.qphHex)), ...(path ? { path } : {}), suspended };
          const fetchFn = (async (url: string) => new Response(url.includes("/pair/status") ? JSON.stringify(status) : "{}", { status: 200 })) as unknown as typeof fetch;
          const configPath = join(s.root, "config.json");
          const result = await completePendingPairing(pending, configPath, { fetchFn, ackAttempts: 1, sleep: async () => {}, isAlive: () => false, ensureWatchdog: () => {}, sessionsDir: join(s.root, "sessions") });
          rows.push({
            name: `completed config ${name}`,
            input: { url: pending.url, pairingId: pending.pairingId, pcSecret: pending.pcSecret, machineName: machineName ?? null, e2eKeyHex: toHex(k1), suspended },
            expected: { result: result.state, configText: readFileSync(configPath, "utf8"), freeModeExists: existsSync(join(s.root, "free-mode")) },
          });
        } finally { s.done(); }
      }
      return rows;
    },
  },

  "m2-record": {
    source: "src/core/hook.ts trackSessionAt; src/core/outbox.ts markDoneDeliveredAt, markUpdatePendingAt; src/core/shared.ts stampPermissionDetailFullAt, settleDecisionHoldRecordAt; JSON.parse→JSON.stringify round trips",
    note: "Date.now is pinned to 1795960992221 and PLUGIN_VERSION is the unbundled 0.0.0-dev. `text` null = no file. Patch rows start from `before` (written verbatim) and show the file after the TS patch.",
    rows: async () => {
      const rows: Row[] = [];
      type Args = Parameters<typeof trackSessionAt>;
      const folder = { label: "proj", folderKey: "abc123def456", cwd: "/Users/x/proj", gitDir: "/Users/x/proj/.git" };
      const origin = { hook_event_name: "SessionStart", source: "startup", agent_id: "a1", agent_type: "main", cwd: "/Users/x/proj", ppid: 4242, ppid_command: "claude --resume" };
      const named: [string, Record<string, unknown>][] = [
        ["claude start", { sessionId: "s1", op: "start", prio: 0, status: "working", blob: "QkxPQg==", machine: "Test Mac", folder, transcript: "/t/s1.jsonl", agent: "claude", pid: 4242, awaitingPrompt: true }],
        ["codex done with every field", {
          sessionId: "c1", op: "done", prio: 0, status: "done", blob: "Q09ERVg=", machine: "Mac 修正", folder, transcript: "", agent: "codex", sessionStartedAt: 1795960000000,
          turnStartedAt: 1795960990, turnId: "t-9", title: "Fix 🚀 \"quotes\"", pairingId: "0123456789abcdef0123456789abcdef", model: "gpt-5-codex", pendingPlanPicker: true, pid: 77, origin,
          planPickerVerificationPending: true, dbg: "0.0.0-dev ev:stop cls:done mk:p dq:na(na) ttl:- by:h", attentionKind: "userInput", planFull: "# Plan\n…", awaitingPrompt: false, lastEnvTs: 1795960992220,
        }],
        ["needs attention, bare label folder", { sessionId: "s2", op: "update", prio: 1, status: "needsAttention", blob: undefined, machine: "M", folder: "session", transcript: "/t", agent: "cursor", pid: 1 }],
        ["update keeps the record's lastEnvTs", { sessionId: "s3", op: "update", prio: 0, status: "working", blob: "QQ==", machine: "M", folder, transcript: "/t", agent: "devin", pid: 2, seedLastEnvTs: 1795960992999 }],
        ["end deletes the record and its siblings", { sessionId: "s4", op: "end", prio: 0, status: "done", blob: "QQ==", machine: "M", folder, transcript: "/t", agent: "claude", pid: 3 }],
      ];
      for (const [name, a] of named) {
        const s = scratch();
        try {
          const dir = join(s.root, "sessions");
          mkdirSync(dir, { recursive: true });
          const file = join(dir, `${a.sessionId}.json`);
          if (a.seedLastEnvTs !== undefined) writeFileSync(file, JSON.stringify({ pid: 2, lastEnvTs: a.seedLastEnvTs }));
          if (a.op === "end") for (const ext of [".json", ".hold", ".interrupt", ".devin-allow"]) writeFileSync(join(dir, `${a.sessionId}${ext}`), "{}");
          const args = [dir, a.sessionId, a.op, a.prio, a.status, a.blob, a.machine, a.folder, a.transcript, a.agent, a.sessionStartedAt, a.turnStartedAt, a.turnId, a.title, a.pairingId, a.model,
            a.pendingPlanPicker ?? false, a.pid, a.origin, a.planPickerVerificationPending ?? false, a.dbg, a.attentionKind, a.planFull, a.awaitingPrompt ?? false, a.lastEnvTs] as unknown as Args;
          await atClock(NOW, () => trackSessionAt(...args));
          const left = ["json", "hold", "interrupt", "devin-allow"].filter((e) => existsSync(join(dir, `${a.sessionId}.${e}`)));
          rows.push({ name: `track ${name}`, input: { now: NOW, pluginVersion: "0.0.0-dev", ...a, blob: a.blob ?? null }, expected: { text: existsSync(file) ? readFileSync(file, "utf8") : null, left } });
        } finally { s.done(); }
      }
      const before = JSON.stringify({ pid: 9, machine: "M", label: "p", ts: 1, transcript: "", lastEvent: "done", sentDone: true, donePending: true, op: "done", prio: 0, blob: "B1", pluginVersion: "2.5.3", provisional: false, zz: { n: [1, 2.5] } });
      const attention = JSON.stringify({ pid: 9, machine: "M", label: "p", ts: 100, op: "update", prio: 1, lastEvent: "needsAttention", blob: "B2", permissionDetailFull: "old" });
      const promptOnly = JSON.stringify({ pid: 9, machine: "M", label: "p", ts: 100, op: "start", prio: 0, lastEvent: "working", blob: "B2", turnId: "p1" });
      const patches: [string, string, (dir: string) => Promise<void>][] = [
        ["markDoneDelivered clears donePending in place", before, (d) => markDoneDeliveredAt(d, "r", "B1")],
        ["markDoneDelivered for another blob changes nothing", before, (d) => markDoneDeliveredAt(d, "r", "other")],
        ["markDoneDelivered without a blob clears", before, (d) => markDoneDeliveredAt(d, "r")],
        ["markUpdatePending skips a done record", before, (d) => markUpdatePendingAt(d, "r", "B1")],
        ["markUpdatePending appends last", attention, (d) => markUpdatePendingAt(d, "r", "B2")],
        ["stampPermissionDetailFull replaces in its slot", attention, (d) => stampPermissionDetailFullAt(d, "r", "new full")],
        ["stampPermissionDetailFull undefined removes", attention, (d) => stampPermissionDetailFullAt(d, "r", undefined)],
        ["stampPermissionDetailFull appends when absent", before, (d) => stampPermissionDetailFullAt(d, "r", "x")],
        ["settle patches a prio-1 update", attention, (d) => settleDecisionHoldRecordAt(d, "r", { prio: 0, lastEvent: "working", blob: "B3", attentionStalledAt: 5 } as never)],
        ["settle leaves a done alone", before, (d) => settleDecisionHoldRecordAt(d, "r", { prio: 0 } as never)],
        ["settle with heldSince keeps an untouched prio-0 update ours", attention.replace('"prio":1', '"prio":0'), (d) => settleDecisionHoldRecordAt(d, "r", { lastEvent: "working" } as never, 100)],
        ["settle with heldSince skips a newer prio-0 update", attention.replace('"prio":1', '"prio":0'), (d) => settleDecisionHoldRecordAt(d, "r", { lastEvent: "working" } as never, 99)],
        // NOM-246 H8: a start-only row (its prompt is its only frame) is claimed only untouched, only by a working settle.
        ["settle with heldSince claims an untouched start", promptOnly, (d) => settleDecisionHoldRecordAt(d, "r", START_PATCH as never, 100)],
        ["settle with heldSince leaves a newer start alone", promptOnly, (d) => settleDecisionHoldRecordAt(d, "r", START_PATCH as never, 99)],
        ["settle without heldSince leaves a start alone", promptOnly, (d) => settleDecisionHoldRecordAt(d, "r", START_PATCH as never)],
      ];
      for (const [name, text, patch] of patches) {
        const s = scratch();
        try {
          const file = join(s.root, "r.json");
          writeFileSync(file, text);
          await patch(s.root);
          rows.push({ name: `patch ${name}`, input: { before: text, op: name.split(" ")[0], args: patchArgs(name) }, expected: { text: readFileSync(file, "utf8") } });
        } finally { s.done(); }
      }
      const roundTrips = [
        '{"pid":1,"a":[1,2,{"b":null}],"t":"修正 🚀 a/b","n":1.5,"z":-0,"big":12345678901234567890,"f":1.0,"e":1e21,"s":1e-7}',
        '{"t":"\\u00e9\\u2028\\u0007\\/","d":1,"d":2,"__proto__":{"x":1}}',
        '{ "spaced" : [ 1 , 2 ] ,\n "x":"y" }',
        '{}',
        '{"t":"a\\ud800b","u":"\\udc00","pair":"\\ud83d\\ude80","rev":"\\ude80\\ud83d","big":1e400,"neg":-1e999,"a":1,"a":{"k":1,"k":2},"z":[1e400]}',
      ];
      for (const text of roundTrips) rows.push({ name: `roundtrip ${text.slice(0, 24)}`, input: { text }, expected: { text: JSON.stringify(JSON.parse(text)) } });
      return rows;
    },
  },

  "m2-marker": {
    source: "src/core/shared.ts writeDecisionHoldAt, writeInterruptFlagAt; src/core/antigravity-inbox.ts enqueueReply, writeReceipt",
    rows: async () => {
      const rows: Row[] = [];
      const holds = [
        ["claude hold", { blob: "QkxPQg==", at: NOW, pid: 4242 }],
        ["opencode hold with holdId and requestId", { blob: "QkxPQg==", at: NOW, pid: 1, holdId: "h-1", requestId: "req-1" }],
        ["requestId only", { blob: "B", at: 5, pid: 2, requestId: "r" }],
      ] as const;
      for (const [name, hold] of holds) {
        const s = scratch();
        try {
          await writeDecisionHoldAt(s.root, "s1", hold);
          rows.push({ name: `hold ${name}`, input: { sessionId: "s1", hold }, expected: { file: "s1.hold", text: readFileSync(join(s.root, "s1.hold"), "utf8") } });
        } finally { s.done(); }
      }
      for (const suffix of [".interrupt", ".agy-interrupt", ".oc-interrupt"]) {
        const s = scratch();
        try {
          await writeInterruptFlagAt(s.root, "s1", NOW, suffix);
          rows.push({ name: `interrupt ${suffix}`, input: { sessionId: "s1", now: NOW, suffix }, expected: { file: `s1${suffix}`, text: readFileSync(join(s.root, `s1${suffix}`), "utf8") } });
        } finally { s.done(); }
      }
      const s = scratch();
      try {
        await enqueueReply(s.root, "conv-1", { mid: "mid_ABCdef12", text: "hello 修正\nnext", ts: NOW });
        rows.push({ name: "agy inbox and its q receipt", input: { conv: "conv-1", reply: { mid: "mid_ABCdef12", text: "hello 修正\nnext", ts: NOW } },
          expected: { inboxFile: "conv-1.mid_ABCdef12.agy-inbox", inboxText: readFileSync(join(s.root, "conv-1.mid_ABCdef12.agy-inbox"), "utf8"), receiptFile: "conv-1.mid_ABCdef12.agy-reply", receiptText: readFileSync(join(s.root, "conv-1.mid_ABCdef12.agy-reply"), "utf8") } });
        await writeReceipt(s.root, "conv-1", "mid_ABCdef12", "d");
        rows.push({ name: "agy receipt d", input: { conv: "conv-1", mid: "mid_ABCdef12", state: "d" }, expected: { receiptText: readFileSync(join(s.root, "conv-1.mid_ABCdef12.agy-reply"), "utf8") } });
      } finally { s.done(); }
      return rows;
    },
  },

  "m2-folder": {
    source: "src/core/shared.ts folderKeyFromCwd, branchFromHead, resolveGitDir, folderIdentity",
    note: "resolveGitDir rows build `layout` under a temp root and resolve from `cwd`; paths in expected are relative to that root as \"<root>/…\".",
    rows: async () => {
      const rows: Row[] = [];
      for (const cwd of ["/Users/x/proj", "/Users/x/proj/", "/tmp/修正 🚀", "", "relative/dir", "/"]) {
        rows.push({ name: `folderKey ${JSON.stringify(cwd)}`, input: { cwd }, expected: { folderKey: folderKeyFromCwd(cwd) ?? null } });
      }
      const heads = [
        "ref: refs/heads/main\n", "ref:refs/heads/feat/hybrid-lan\n", "ref: refs/heads/" + "b".repeat(80) + "\n", "ref: refs/heads/修正🚀" + "x".repeat(70),
        "0123456789abcdef0123456789abcdef01234567\n", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "0123456789ABCDEF0123456789abcdef01234567",
        "ref: refs/tags/v1\n", "", "\n\nref: refs/heads/x", "  ref: refs/heads/padded  \r\n", "ref: refs/heads/   \n", "ref: refs/heads/a b\n", "ref: refs/heads/a b\n",
      ];
      const s = scratch();
      try {
        for (const head of heads) {
          const gitDir = join(s.root, `g${rows.length}`);
          mkdirSync(gitDir);
          writeFileSync(join(gitDir, "HEAD"), head);
          rows.push({ name: `branchFromHead ${JSON.stringify(head).slice(0, 40)}`, input: { head }, expected: { branch: branchFromHead(gitDir) ?? null } });
        }
        rows.push({ name: "branchFromHead missing", input: { head: null }, expected: { branch: branchFromHead(join(s.root, "nope")) ?? null } });
      } finally { s.done(); }
      type Entry = { path: string; kind: "dir" | "file"; content?: string };
      const layouts: [string, Entry[], string][] = [
        ["repo root", [{ path: "r/.git", kind: "dir" }], "r"],
        ["deep subdirectory walks up", [{ path: "r/.git", kind: "dir" }, { path: "r/a/b/c", kind: "dir" }], "r/a/b/c"],
        ["worktree file, absolute pointer", [{ path: "w/.git", kind: "file", content: "gitdir: /abs/repo/.git/worktrees/w\n" }], "w"],
        ["submodule file, relative pointer", [{ path: "r/sub/.git", kind: "file", content: "gitdir: ../.git/modules/sub" }], "r/sub"],
        ["pointer with padding and CRLF", [{ path: "r/.git", kind: "file", content: "  gitdir:\t ../x/.git \t\r\n" }], "r"],
        ["unparsable file stops the walk", [{ path: "r/.git", kind: "dir" }, { path: "r/sub/.git", kind: "file", content: "nonsense" }], "r/sub"],
        ["whitespace-only pointer keeps one char", [{ path: "r/.git", kind: "file", content: "gitdir:   \n" }], "r"],
        ["pointer on a later line", [{ path: "r/.git", kind: "file", content: "gitdir:\nfoo\ngitdir: /later\n" }], "r"],
        ["no repo", [{ path: "plain/dir", kind: "dir" }], "plain/dir"],
        ["cwd with trailing slash", [{ path: "r/.git", kind: "dir" }], "r/"],
      ];
      for (const [name, layout, cwd] of layouts) {
        const t = scratch();
        try {
          for (const e of layout) {
            const p = join(t.root, e.path);
            if (e.kind === "dir") mkdirSync(p, { recursive: true });
            else { mkdirSync(join(p, ".."), { recursive: true }); writeFileSync(p, e.content ?? ""); }
          }
          const found = resolveGitDir(join(t.root, cwd) + (cwd.endsWith("/") ? "/" : ""));
          rows.push({ name: `resolveGitDir ${name}`, input: { layout, cwd }, expected: { gitDir: t.rel(found) } });
        } finally { t.done(); }
      }
      const pins: [string, string, unknown][] = [
        ["first event derives from cwd", "/nonexistent/proj", undefined],
        ["empty cwd is session", "", undefined],
        ["pinned label wins", "/nonexistent/other", { label: "proj", folderKey: "k", cwd: "/nonexistent/proj", gitDir: "/g" }],
        ["pinned string label carries nothing else", "/nonexistent/other", "proj"],
        ["empty pinned label falls back to cwd", "/nonexistent/x", { label: "", folderKey: "k" }],
        ["pin with empty optional keys drops them", "/nonexistent/x", { label: "L", folderKey: "", cwd: "" }],
        ["root cwd has an empty label", "/", undefined],
      ];
      for (const [name, cwd, pinned] of pins) {
        rows.push({ name: `folderIdentity ${name}`, input: { cwd, pinned: pinned ?? null }, expected: { identityText: JSON.stringify(folderIdentity(cwd, pinned as never)) } });
      }
      return rows;
    },
  },

  "m2-text": {
    source: "JS String#trim, String#replace(/\\s+/g,\" \"); src/core/adapter.ts requestUserInputDetail, computerUseAccessDetail; src/core/hook.ts detailForHook",
    rows: async () => {
      const rows: Row[] = [];
      const ws = ["﻿ a 　", "\u0085x\u0085", "\t\n\v\f\r         ", "a  b\t\tc", "plain"];
      for (const t of ws) rows.push({ name: `trim+collapse ${JSON.stringify(t)}`, input: { text: t }, expected: { trim: t.trim(), collapse: t.replace(/\s+/g, " ") } });
      const rui: [string, unknown][] = [
        ["header prefix", { questions: [{ header: "Scope", question: "Which  files?" }] }],
        ["question already starts with header", { questions: [{ header: "Scope", question: "scope: which files?" }] }],
        ["json string arguments", JSON.stringify({ questions: [{ question: "  Multi\nline  " }] })],
        ["bad json string", "{not json"],
        ["no questions", { questions: [] }],
        ["first is not an object", { questions: ["What?"] }],
        ["first is an array", { questions: [["What?"]] }],
        ["top-level array", [{ questions: [{ question: "x" }] }]],
        ["non-string question", { questions: [{ question: 5 }] }],
        ["long is clipped", { questions: [{ question: "q".repeat(300) }] }],
        ["cjk clipped by code point", { questions: [{ header: "修", question: "🚀".repeat(260) }] }],
        ["unicode lowercase header", { questions: [{ header: "ÉTAPE", question: "étape: deux" }] }],
      ];
      for (const [name, input] of rui) rows.push({ name: `requestUserInputDetail ${name}`, input: { toolInput: input }, expected: { detail: requestUserInputDetail(input) ?? null } });
      const cu: [string, unknown][] = [
        ["two apps", { apps: ["iPhone Mirroring", " Safari  Web "] }], ["mixed types", { apps: ["A", 5, null, "", "  "] }], ["no apps", { apps: [] }],
        ["not an array", { apps: "Safari" }], ["no input", null], ["string input", "apps"], ["long list", { apps: Array.from({ length: 40 }, (_, i) => `Application ${i}`) }],
      ];
      for (const [name, input] of cu) rows.push({ name: `computerUseAccessDetail ${name}`, input: { toolInput: input }, expected: { detail: computerUseAccessDetail(input) ?? null } });
      const dh: [string, string | null, unknown][] = [
        ["PreToolUse", "Bash", null], ["PreToolUse", "apply_patch", null], ["PreToolUse", "mcp__x__y", null], ["PreToolUse", null, null],
        ["PreToolUse", "request_user_input", { questions: [{ question: "Pick?" }] }], ["PreToolUse", "mcp__computer-use__request_access", { apps: ["Notes"] }],
        ["PostToolUse", "Bash", null], ["PostToolUseFailure", null, null], ["Stop", "Bash", null], ["UserPromptSubmit", null, null],
      ];
      for (const [hook, tool, input] of dh) rows.push({ name: `detailForHook ${hook} ${tool}`, input: { hookName: hook, toolName: tool, toolInput: input }, expected: { detail: detailForHook(hook, tool ?? undefined, input ?? undefined) ?? null } });
      return rows;
    },
  },

  "m2-hook-stdin": {
    source: "JSON.parse(stdin) → src/core/hook.ts buildEnvelope (the sealed blob plaintext it builds)",
    note: "Raw hook stdin that serde_json alone would refuse: duplicate keys (JS keeps the last value), unpaired surrogate escapes (TS keeps half a character; the Rust engine reads U+FFFD, plan 5.6 D1), a number overflowing a double. pluginVersion is the unbundled 0.0.0-dev.",
    rows: async () => {
      const cases: [string, string, "claude" | "codex"][] = [
        ["duplicate session_id keeps the last", '{"session_id":"x","hook_event_name":"Stop","cwd":"/nonexistent/p","session_id":"s2"}', "claude"],
        ["unpaired surrogate in cwd", '{"session_id":"s3","hook_event_name":"UserPromptSubmit","cwd":"/nonexistent/pro\\udc00j"}', "claude"],
        ["number overflowing a double", '{"session_id":"s4","hook_event_name":"Stop","cwd":"","n":1e400,"m":[-1e999]}', "claude"],
        ["duplicate key inside tool_input", '{"session_id":"s5","hook_event_name":"PreToolUse","tool_name":"request_user_input","tool_input":{"questions":[{"question":"A?"}],"questions":[{"question":"B?"}]},"cwd":""}', "codex"],
      ];
      const rows: Row[] = [];
      for (const [name, stdin, agent] of cases) {
        let plain: unknown;
        const env = await buildEnvelope(JSON.parse(stdin), "Test Mac", NOW, "T", hex(KEY_HEX), false, agent, undefined, undefined, undefined, undefined, undefined, undefined, undefined, undefined, (p) => { plain = p; });
        rows.push({ name, input: { stdin, agent, now: NOW, machine: "Test Mac", title: "T" }, expected: { blobPlaintextText: env ? JSON.stringify(plain) : null } });
      }
      return rows;
    },
  },

  "m2-json": {
    source: "JSON.stringify(JSON.parse(text)): the number and string formatting a port must reproduce",
    rows: async () => {
      const texts = [
        "[1.0, -0, -0.0, 1e21, 1e20, 1e-7, 1e-6, 0.1, 0.30000000000000004, 123456789012345680000, 5e-324, 1.7976931348623157e308, 12345678901234567890, -9007199254740993, 9007199254740991]",
        "[2.5e-8, 1.2345e25, 100, 1.5, -1.5, 3.14159, 1E3, 1e+2, 0.000001234]",
        "[\"\\u00e9\\u2028\\u2029\\u0007\\u001f\\u007f\\/\\\"\\\\\\b\\f\\n\\r\\t\", \"修正 🚀\"]",
        "{\"a\":1,\"b\":{\"a\":[true,false,null]},\"a\":2}",
      ];
      return texts.map((text) => ({ name: text.slice(0, 32), input: { text }, expected: { text: JSON.stringify(JSON.parse(text)) } }));
    },
  },
};

const START_PATCH = { ts: 200, op: "update", prio: 0, lastEvent: "working", blob: "B3" };

/** The patch arguments a Rust test replays, by row name (kept beside the rows so the vector is self-contained). */
function patchArgs(name: string): unknown {
  if (name.startsWith("markDoneDelivered")) return { blob: name.includes("another") ? "other" : name.includes("without") ? null : "B1" };
  if (name.startsWith("markUpdatePending")) return { blob: name.includes("appends") ? "B2" : "B1" };
  if (name.startsWith("stampPermissionDetailFull")) return { value: name.includes("undefined") ? null : name.includes("replaces") ? "new full" : "x" };
  if (name === "settle patches a prio-1 update") return { patch: { prio: 0, lastEvent: "working", blob: "B3", attentionStalledAt: 5 }, heldSince: null };
  if (name === "settle leaves a done alone") return { patch: { prio: 0 }, heldSince: null };
  if (name.includes(" start")) return { patch: START_PATCH, heldSince: name.includes("untouched") ? 100 : name.includes("newer") ? 99 : null };
  if (name.includes("heldSince keeps")) return { patch: { lastEvent: "working" }, heldSince: 100 };
  if (name.includes("heldSince skips")) return { patch: { lastEvent: "working" }, heldSince: 99 };
  return null;
}

export const families = Object.keys(FAMILIES);
export const vectorPath = (family: string) => join(DIR, `${family}.json`);

export async function generate(family: string): Promise<string> {
  const f = FAMILIES[family];
  if (!f) throw new Error(`unknown vector family ${family}`);
  return `${JSON.stringify({ family, source: f.source, ...(f.note ? { note: f.note } : {}), rows: await f.rows() }, null, 2)}\n`;
}

if (import.meta.main) {
  const check = process.argv.includes("--check");
  let stale = 0;
  for (const family of families) {
    const text = await generate(family);
    let old = "";
    try { old = readFileSync(vectorPath(family), "utf8"); } catch { /* new family */ }
    if (check) {
      if (old !== text) { stale++; console.error(`stale: spec/vectors/${family}.json (run bun spec/gen-vectors-m2.ts)`); }
    } else if (old !== text) {
      writeFileSync(vectorPath(family), text);
      console.log(`wrote spec/vectors/${family}.json`);
    }
  }
  process.exit(stale ? 1 : 0);
}
