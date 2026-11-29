// TR: E2E crypto primitives (checklist TR-103…TR-111).
import { expect } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { crypto, expectJson, REPO, spec, TEST_PAIRING } from "../../harness";

// The cross-platform vectors the phone is tested against too. Data, not engine code.
const VECTORS = JSON.parse(readFileSync(join(REPO, "spec", "fixtures", "cc-e2e-test-vectors.json"), "utf8")) as {
  gcm: { keyHex: string; blobB64: string; plaintextJson: unknown }[];
};

/** `blob` with one byte of its ciphertext flipped (still valid standard base64). */
function flipByte(blob: string, at: number): string {
  const raw = Buffer.from(blob, "base64");
  raw[at] = raw[at]! ^ 0x01;
  return raw.toString("base64");
}

spec("BS-TR-46", "AES-256-GCM blobs: the shared vectors open to their plaintexts, an engine blob opens under the key, a flipped byte fails", async (sb) => {
  for (const v of VECTORS.gcm) {
    expectJson(JSON.parse(await crypto.openText(crypto.fromHex(v.keyHex), v.blobB64)), v.plaintextJson);
    await expect(crypto.openText(crypto.fromHex(v.keyHex), flipByte(v.blobB64, 20))).rejects.toThrow();
  }
  // The engine holds the vectors' key: the test pairing's e2eKey is the hkdf vector's output.
  expect(VECTORS.gcm.every((v) => v.keyHex === TEST_PAIRING.e2eKeyHex)).toBe(true);

  await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });
  const { blob } = sb.relay.events()[0];
  const raw = crypto.fromB64Strict(blob); // standard padded base64 of iv(12)‖ct‖tag(16)
  expect(raw.length).toBeGreaterThan(12 + 16);
  expect(await sb.phone.open(blob)).toMatchObject({ status: "working", sid: "s1" });
  await expect(sb.phone.openText(flipByte(blob, 12))).rejects.toThrow();
  await expect(sb.phone.openText(blob, crypto.randomBytes(32))).rejects.toThrow();
  // A fresh IV per seal: the same plaintext never seals to the same blob twice.
  await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });
  const second = sb.relay.events()[1].blob;
  expect(second.slice(0, 16)).not.toBe(blob.slice(0, 16));
});
