// m2-cross-engine — the TypeScript half of the Rust M2 cross-engine check (plan M2, Linear NOM-227).
//
// Driven by engine/tests/cross_engine.rs: the Rust test writes one JSON request on stdin, this script
// answers one JSON object on stdout. Everything here goes through the REAL TypeScript engine functions
// (src/core/crypto.ts, src/core/shared.ts), so a pass means the two engines interoperate byte for byte:
//
//   - every blob Rust sealed opens in TypeScript to the exact plaintext text Rust sealed;
//   - TypeScript seals its own blobs (random IVs) for Rust to open;
//   - a pending pairing's PKCS#8 private key crosses both ways: TypeScript imports the key Rust generated
//     and Rust imports the key TypeScript generated, and both sides derive the same K1;
//   - the completed config.json Rust wrote parses in TypeScript to the same key.
//
//   echo '<request json>' | bun spec/m2-cross-engine.ts
//
// No network, no files outside the paths the request names.

import { b64url, decryptBlob, deriveRatchetKey, encryptBlob, fromB64url, generateEphemeralKeyPair } from "../src/core/crypto";
import { parseConfig } from "../src/core/shared";

type Bytes = Uint8Array<ArrayBuffer>;
const hex = (h: string) => Uint8Array.from(h.match(/../g) ?? [], (x) => parseInt(x, 16)) as Bytes;
const toHex = (b: Uint8Array) => Buffer.from(b).toString("hex");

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
    const text = JSON.stringify(await decryptBlob(key, blob));
    opened.push({ ok: text === plaintextText, text });
  } catch (e) {
    opened.push({ ok: false, error: String(e) });
  }
}

const tsBlobs = [];
for (const text of req.tsPlaintexts) tsBlobs.push({ plaintextText: JSON.stringify(JSON.parse(text)), blob: await encryptBlob(key, JSON.parse(text)) });

const r = req.ratchet;
const k0 = hex(r.k0Hex);
const ts = await generateEphemeralKeyPair();
// TypeScript's private key with Rust's public key, and Rust's PKCS#8 private key (imported by WebCrypto)
// with TypeScript's public key: both must give the K1 Rust derives on its side.
const k1FromTsPrivate = toHex(await deriveRatchetKey(ts.privPkcs8, hex(r.rustPubHex), k0, r.pairingId));
const k1FromRustPrivate = toHex(await deriveRatchetKey(fromB64url(r.rustPkcs8B64url), ts.pubRaw, k0, r.pairingId));

const config = parseConfig(req.rustConfigText);

console.log(JSON.stringify({
  opened,
  tsBlobs,
  ratchet: { tsPkcs8B64url: b64url(ts.privPkcs8), tsPubHex: toHex(ts.pubRaw), k1FromTsPrivate, k1FromRustPrivate },
  config: config && { url: config.url, pairingId: config.pairingId, e2eKeyHex: toHex(config.e2eKey), machineName: config.machineName ?? null },
}));
