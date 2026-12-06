// m2-cross-engine — the JavaScript half of the Rust M2 cross-engine check (plan M2, Linear NOM-227).
//
// Driven by engine/tests/cross_engine.rs: the Rust test writes one JSON request on stdin, this script
// answers one JSON object on stdout. Until the M13 switch-over this half called the TypeScript engine's own
// functions; that engine is gone, so it is now plain WebCrypto (the harness's crypto, spec/harness/crypto.ts,
// plus the ECDH and PBKDF2 steps below), the same primitives the 2.5.4-and-older engine and the phone use.
// A pass means Rust interoperates with them byte for byte:
//
//   - every blob Rust sealed opens here to the exact plaintext text Rust sealed;
//   - this side seals its own blobs (random IVs) for Rust to open;
//   - a pending pairing's PKCS#8 private key crosses both ways: WebCrypto imports the key Rust generated
//     and Rust imports the key WebCrypto generated, and both sides derive the same K1;
//   - the completed config.json Rust wrote parses here to the same key (the rule every engine reads it by);
//   - a PENDING config.json written the way `pair` writes it (real WebCrypto PKCS#8 key, qrSecret, codeIkm)
//     is completed by Rust for a phone claim on either path (plan 5.5).
//
//   echo '<request json>' | bun spec/m2-cross-engine.ts
//
// No network, no files outside the paths the request names.

import { pbkdf2Sync } from "node:crypto";
import { b64url, fromB64url, hkdf, openText, seal } from "./harness/crypto";

type Bytes = Uint8Array<ArrayBuffer>;
const hex = (h: string) => Uint8Array.from(h.match(/../g) ?? [], (x) => parseInt(x, 16)) as Bytes;
const toHex = (b: Uint8Array) => Buffer.from(b).toString("hex");
const subtle = globalThis.crypto.subtle;
const ECDH = { name: "ECDH", namedCurve: "P-256" } as const;

/** A P-256 key pair as `pair` keeps it: PKCS#8 DER private key, 65-byte SEC1 public key. */
async function generateEphemeralKeyPair(): Promise<{ privPkcs8: Bytes; pubRaw: Bytes }> {
  const kp = (await subtle.generateKey(ECDH, true, ["deriveBits"])) as CryptoKeyPair;
  return {
    privPkcs8: new Uint8Array(await subtle.exportKey("pkcs8", kp.privateKey)) as Bytes,
    pubRaw: new Uint8Array(await subtle.exportKey("raw", kp.publicKey)) as Bytes,
  };
}
/** K0 = HKDF-SHA256(ikm = qrSecret or codeIkm, salt = phoneNonce, info = "nomo-cc-e2e-v1"). */
const deriveE2EKey = (ikm: Bytes, phoneNonce: Bytes) => hkdf(ikm, phoneNonce, "nomo-cc-e2e-v1");
/** K1 = HKDF-SHA256(ikm = ECDH-P256(own, other), salt = K0, info = "nomo-cc-ratchet-v1|" + pairingId). */
async function deriveRatchetKey(ownPrivPkcs8: Bytes, otherPubRaw: Bytes, k0: Bytes, pairingId: string): Promise<Bytes> {
  const priv = await subtle.importKey("pkcs8", ownPrivPkcs8, ECDH, false, ["deriveBits"]);
  const pub = await subtle.importKey("raw", otherPubRaw, ECDH, false, []);
  const z = new Uint8Array(await subtle.deriveBits({ name: "ECDH", public: pub }, priv, 256));
  return hkdf(z, k0, `nomo-cc-ratchet-v1|${pairingId}`);
}
/** codeIkm = PBKDF2-SHA256(words joined by "-", "nomo-pair-code-v2|" + pairingId, 600000, 32). */
const deriveCodeIkm = (words: string[], pairingId: string) =>
  new Uint8Array(pbkdf2Sync(words.join("-"), `nomo-pair-code-v2|${pairingId}`, 600_000, 32, "sha256")) as Bytes;
/** A completed config.json, read by the rule every engine uses: the four strings, a 32-byte url-safe key. */
function parseConfig(raw: string): { url: string; pairingId: string; e2eKey: Bytes; machineName?: string } | null {
  let c: Record<string, unknown>;
  try { c = JSON.parse(raw); } catch { return null; }
  if (typeof c !== "object" || c === null) return null;
  if (typeof c.url !== "string" || typeof c.pairingId !== "string" || typeof c.pcSecret !== "string" || typeof c.e2eKeyB64 !== "string") return null;
  const e2eKey = fromB64url(c.e2eKeyB64);
  if (e2eKey.length !== 32) return null;
  return { url: c.url.replace(/\/$/, ""), pairingId: c.pairingId, e2eKey, machineName: typeof c.machineName === "string" && c.machineName ? c.machineName : undefined };
}

interface Request {
  keyHex: string;
  rustBlobs: { plaintextText: string; blob: string }[];
  tsPlaintexts: string[];
  ratchet: { pairingId: string; k0Hex: string; rustPkcs8B64url: string; rustPubHex: string };
  rustConfigText: string;
}

const req = JSON.parse(await new Response(Bun.stdin.stream()).text()) as Request;
const key = hex(req.keyHex);

const opened = [];
for (const { plaintextText, blob } of req.rustBlobs) {
  try {
    const text = JSON.stringify(JSON.parse(await openText(key, blob)));
    opened.push({ ok: text === plaintextText, text });
  } catch (e) {
    opened.push({ ok: false, error: String(e) });
  }
}

const tsBlobs = [];
for (const text of req.tsPlaintexts) tsBlobs.push({ plaintextText: JSON.stringify(JSON.parse(text)), blob: await seal(key, JSON.stringify(JSON.parse(text))) });

const r = req.ratchet;
const k0 = hex(r.k0Hex);
const ts = await generateEphemeralKeyPair();
// This side's private key with Rust's public key, and Rust's PKCS#8 private key (imported by WebCrypto)
// with this side's public key: both must give the K1 Rust derives on its side.
const k1FromTsPrivate = toHex(await deriveRatchetKey(ts.privPkcs8, hex(r.rustPubHex), k0, r.pairingId));
const k1FromRustPrivate = toHex(await deriveRatchetKey(fromB64url(r.rustPkcs8B64url), ts.pubRaw, k0, r.pairingId));

const config = parseConfig(req.rustConfigText);

// A pending pairing as `pair` writes it (the same keys, in the same order),
// then the phone's claim on each path, computed on the phone's side of the ratchet.
const pairingId = "fedcba9876543210fedcba9876543210";
const pc = await generateEphemeralKeyPair();
const qrSecret = crypto.getRandomValues(new Uint8Array(16)) as Bytes;
const words = ["ocean", "sunset", "mango", "river", "atlas", "cabin"];
const codeIkm = deriveCodeIkm(words, pairingId);
const pendingText = JSON.stringify({
  url: "https://relay.test", pairingId, pcSecret: "pc-secret", qrSecretB64: b64url(qrSecret), pcEphPrivB64: b64url(pc.privPkcs8),
  codeIkmB64: b64url(codeIkm), createdAt: Date.now(),
});
const claims = [];
for (const path of ["qr", "code"] as const) {
  const phone = await generateEphemeralKeyPair();
  const phoneNonce = crypto.getRandomValues(new Uint8Array(16)) as Bytes;
  const k0 = await deriveE2EKey(path === "code" ? codeIkm : qrSecret, phoneNonce);
  const k1 = await deriveRatchetKey(phone.privPkcs8, pc.pubRaw, k0, pairingId);
  const deviceName = `Phone ${path} 修正`;
  claims.push({
    path, phoneNonce: b64url(phoneNonce), phoneEphPub: b64url(phone.pubRaw),
    deviceNameEnc: await seal(k1, JSON.stringify(deviceName)), k1Hex: toHex(k1), deviceName,
  });
}

console.log(JSON.stringify({
  opened,
  tsBlobs,
  ratchet: { tsPkcs8B64url: b64url(ts.privPkcs8), tsPubHex: toHex(ts.pubRaw), k1FromTsPrivate, k1FromRustPrivate },
  config: config && { url: config.url, pairingId: config.pairingId, e2eKeyHex: toHex(config.e2eKey), machineName: config.machineName ?? null },
  pending: { text: pendingText, claims },
}));
