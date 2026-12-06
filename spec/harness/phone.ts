// The fake phone (plan §6.2): opens what the engine seals, seals what the phone sends (decision answers,
// commands, LAN requests) and claims a pairing. Built on the harness's own crypto, never the engine's.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { b64url, fromB64url, lanKey, openText, phoneClaim, randomBytes, seal, type Bytes } from "./crypto";
import type { FakeRelay } from "./relay";

export interface LanReply {
  /** HTTP status: 200 with a sealed reply, 400 `{}` for a blanket rejection. */
  status: number;
  /** The opened reply `{v, reqNonce, ts, payload}`, or null when the listener rejected the request. */
  reply: { v: number; reqNonce: string; ts: number; payload: Record<string, any> } | null;
  /** The nonce the request carried. */
  nonce: string;
}

export class FakePhone {
  constructor(public key: Bytes, public pairingId: string, private relay: FakeRelay, private ccDir: string) {}

  /** Open a sealed blob to its exact JSON text (key order preserved). Strict like the phone. */
  openText(blob: string, key: Uint8Array = this.key): Promise<string> { return openText(key, blob); }
  /** Open a sealed blob and parse it. `Object.keys` of the result is the sealed key order. */
  async open(blob: string, key: Uint8Array = this.key): Promise<Record<string, any>> { return JSON.parse(await openText(key, blob)); }
  /** Seal a value (JSON.stringify) or a string under the pairing key, as the phone does. */
  seal(value: unknown, key: Uint8Array = this.key): Promise<string> { return seal(key, value); }

  /** A sealed decision answer. `ts` (epoch SECONDS) is added when absent. */
  answer(a: { requestId: string; decision: "allow" | "deny" | "allow_always" | "answer" | "allow_mode" | string; [k: string]: unknown }): Promise<string> {
    return this.seal({ ...a, ts: a.ts ?? Math.floor(Date.now() / 1000) });
  }
  /** A sealed command. `ts` (epoch MILLISECONDS) and a fresh 16-byte `nonce` are added when absent. */
  command(c: { kind: string; sessionId: string; [k: string]: unknown }): Promise<string> {
    return this.seal({ ...c, ts: c.ts ?? Date.now(), nonce: c.nonce ?? b64url(randomBytes(16)) });
  }

  /** Wait for the engine's next decision POST, then answer it through the relay. Returns the POST body. */
  async answerNextDecision(answer: { decision: string; [k: string]: unknown }, opts: { count?: number; timeoutMs?: number } = {}): Promise<any> {
    const post = await this.relay.waitFor("POST /v1/cc/decision", opts);
    this.relay.answer(post.json.requestId, await this.answer({ requestId: post.json.requestId, ...answer }));
    return post.json;
  }

  /** One LAN request to the helper's listener (port from `lan.json`), sealed under K_lan. */
  async lan(op: string, payload: Record<string, unknown> = {}, opts: { ts?: number; nonce?: string; key?: Uint8Array; port?: number } = {}): Promise<LanReply> {
    const port = opts.port ?? JSON.parse(readFileSync(join(this.ccDir, "lan.json"), "utf8")).port;
    const k = await lanKey(opts.key ?? this.key, this.pairingId);
    const nonce = opts.nonce ?? b64url(randomBytes(16));
    const p = await seal(k, { v: 1, op, ts: opts.ts ?? Date.now(), nonce, payload });
    const res = await fetch(`http://127.0.0.1:${port}/v1/lan`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ p }) });
    const body = (await res.json().catch(() => ({}))) as { p?: string };
    return { status: res.status, nonce, reply: res.status === 200 && body.p ? JSON.parse(await openText(k, body.p)) : null };
  }

  /** Claim the engine's pending pairing (QR path): the LATEST /pair/start and the pending config.json,
   *  the phone's side of the ratchet, and the relay's /pair/status then says `claimed`. From then on this
   *  phone holds the new key. `qrSecret`: the secret the phone read from the QR (default: the pending
   *  config's; another one makes a claim the engine must refuse as tampered). `swapEphemeralKey`: the relay
   *  hands over another phone ephemeral key than the one the claim was made with (also tampered). */
  async claim(opts: { deviceName?: string; suspended?: boolean; qrSecret?: Uint8Array; swapEphemeralKey?: boolean } = {}): Promise<void> {
    await this.relay.waitFor("POST /v1/cc/pair/start");
    const start = this.relay.find("POST /v1/cc/pair/start").at(-1)!;
    const pending = JSON.parse(readFileSync(join(this.ccDir, "config.json"), "utf8"));
    if (typeof pending.qrSecretB64 !== "string") throw new Error("phone.claim: config.json is not a pending (QR) config");
    const claim = () => phoneClaim({ pairingId: start.json.pairingId, pcEphPubB64url: start.json.pcEphPub, ikm: opts.qrSecret ?? fromB64url(pending.qrSecretB64), deviceName: opts.deviceName ?? "Test iPhone" });
    const c = await claim();
    const phoneEphPub = opts.swapEphemeralKey ? (await claim()).phoneEphPub : c.phoneEphPub;
    this.relay.setClaim(start.json.pairingId, { phoneNonce: c.phoneNonce, deviceNameEnc: c.deviceNameEnc, phoneEphPub, path: "qr" }, opts.suspended ?? false);
    this.key = c.k1;
    this.pairingId = start.json.pairingId;
  }
}
