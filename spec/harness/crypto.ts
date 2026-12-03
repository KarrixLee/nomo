// The harness's OWN crypto (plan §6.2): WebCrypto only, nothing imported from the engine, so it outlives
// src/core/crypto.ts. It does what the phone does, and opens blobs as strictly as the phone does
// (standard padded base64 only — CCEnvelopeCrypto.swift:571).

const subtle = globalThis.crypto.subtle;
const te = new TextEncoder();
const td = new TextDecoder("utf-8", { fatal: true });

export type Bytes = Uint8Array<ArrayBuffer>;

export const fromHex = (h: string): Bytes => Uint8Array.from(h.match(/../g) ?? [], (x) => parseInt(x, 16)) as Bytes;
export const toHex = (b: Uint8Array): string => Buffer.from(b).toString("hex");
export const b64 = (b: Uint8Array): string => Buffer.from(b).toString("base64");
export const b64url = (b: Uint8Array): string => Buffer.from(b).toString("base64url");
export const fromB64url = (s: string): Bytes => new Uint8Array(Buffer.from(s, "base64url")) as Bytes;
export const randomBytes = (n: number): Bytes => crypto.getRandomValues(new Uint8Array(n)) as Bytes;

/** Strict standard base64: the phone's `Data(base64Encoded:)` rejects url-safe chars, missing padding and whitespace. */
export function fromB64Strict(s: string): Bytes {
  if (s.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(s)) {
    throw new Error(`not standard padded base64 (the phone would reject it): ${s.slice(0, 40)}…`);
  }
  return new Uint8Array(Buffer.from(s, "base64")) as Bytes;
}

export async function hkdf(ikm: Uint8Array, salt: Uint8Array, info: string, length = 32): Promise<Bytes> {
  const key = await subtle.importKey("raw", ikm as Bytes, "HKDF", false, ["deriveBits"]);
  return new Uint8Array(await subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt: salt as Bytes, info: te.encode(info) }, key, length * 8)) as Bytes;
}

export const sha256Hex = async (s: string): Promise<string> => toHex(new Uint8Array(await subtle.digest("SHA-256", te.encode(s))));

/** K_lan = HKDF(ikm = e2eKey, salt = empty, info = "nomo-lan-v1|" + pairingId). */
export const lanKey = (e2eKey: Uint8Array, pairingId: string): Promise<Bytes> => hkdf(e2eKey, new Uint8Array(0), `nomo-lan-v1|${pairingId}`);

/** Seal UTF-8 text (or a value, as JSON.stringify of it) with AES-256-GCM, no AAD; std padded base64 of iv‖ct‖tag. */
export async function seal(key: Uint8Array, value: unknown, iv: Uint8Array = randomBytes(12)): Promise<string> {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  const k = await subtle.importKey("raw", key as Bytes, "AES-GCM", false, ["encrypt"]);
  const ct = new Uint8Array(await subtle.encrypt({ name: "AES-GCM", iv: iv as Bytes }, k, te.encode(text)));
  const out = new Uint8Array(12 + ct.length);
  out.set(iv);
  out.set(ct, 12);
  return b64(out);
}

/** Open a sealed blob to its exact plaintext text. Throws on bad base64, a wrong key, or invalid UTF-8. */
export async function openText(key: Uint8Array, blob: string): Promise<string> {
  const raw = fromB64Strict(blob);
  const k = await subtle.importKey("raw", key as Bytes, "AES-GCM", false, ["decrypt"]);
  try {
    return td.decode(await subtle.decrypt({ name: "AES-GCM", iv: raw.slice(0, 12) }, k, raw.slice(12)));
  } catch (e) {
    throw new Error(`blob does not open under this key (${(e as Error).name})`);
  }
}

/** Pairing: the phone's side of the ratchet. Returns what the phone POSTs at claim and the key it keeps.
 *  `capable`: an iOS 26+ phone (pairing v4, NOM-243): its nonce is 17 bytes, the last one 0x02. With a
 *  `pcKemEkB64url` too it encapsulates (ML-KEM-768, Bun's WebCrypto) and runs the hybrid KDF:
 *  K1 = HKDF(Z ‖ ss, salt K0, "nomo-cc-ratchet-v2|" + id + "|" + hex SHA-256(QPC ‖ QPh ‖ ek ‖ ct)). */
export async function phoneClaim(opts: {
  pairingId: string; pcEphPubB64url: string; ikm: Uint8Array; deviceName: string; capable?: boolean; pcKemEkB64url?: string;
}): Promise<{ phoneNonce: string; phoneEphPub: string; deviceNameEnc: string; phoneKemCt?: string; k1: Bytes }> {
  const nonce = opts.capable ? new Uint8Array([...randomBytes(16), 2]) : randomBytes(16);
  const k0 = await hkdf(opts.ikm, nonce, "nomo-cc-e2e-v1");
  const pair = await subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]) as CryptoKeyPair;
  const pcPubRaw = fromB64url(opts.pcEphPubB64url);
  const pcPub = await subtle.importKey("raw", pcPubRaw, { name: "ECDH", namedCurve: "P-256" }, false, []);
  const z = new Uint8Array(await subtle.deriveBits({ name: "ECDH", public: pcPub }, pair.privateKey, 256));
  const phonePub = new Uint8Array(await subtle.exportKey("raw", pair.publicKey));
  let k1: Bytes;
  let phoneKemCt: string | undefined;
  if (opts.capable && opts.pcKemEkB64url) {
    const ek = fromB64url(opts.pcKemEkB64url);
    const pub = await subtle.importKey("raw-public" as any, ek, { name: "ML-KEM-768" } as any, false, ["encapsulateBits" as any]);
    const { ciphertext, sharedKey } = await (subtle as any).encapsulateBits({ name: "ML-KEM-768" }, pub) as { ciphertext: ArrayBuffer; sharedKey: ArrayBuffer };
    const ct = new Uint8Array(ciphertext);
    const th = toHex(new Uint8Array(await subtle.digest("SHA-256", new Uint8Array([...pcPubRaw, ...phonePub, ...ek, ...ct]))));
    k1 = await hkdf(new Uint8Array([...z, ...new Uint8Array(sharedKey)]), k0, `nomo-cc-ratchet-v2|${opts.pairingId}|${th}`);
    phoneKemCt = b64url(ct);
  } else {
    k1 = await hkdf(z, k0, `nomo-cc-ratchet-v1|${opts.pairingId}`);
  }
  // The phone seals the device name as a JSON STRING with the default JSONEncoder (facts, Part 1).
  return { phoneNonce: b64url(nonce), phoneEphPub: b64url(phonePub), deviceNameEnc: await seal(k1, JSON.stringify(opts.deviceName)), ...(phoneKemCt ? { phoneKemCt } : {}), k1 };
}
