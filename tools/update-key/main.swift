// update-key: the owner's signing tool for Nomo Desktop's self-update file (NOM-368).
//
// The main key lives in this Mac's Secure Enclave: it is made there and never leaves it, and every signature
// asks for Touch ID. The key file this tool writes is the Enclave's wrapped blob (CryptoKit's
// `dataRepresentation`): only this Mac's Secure Enclave can use it, so a copy of the file is useless anywhere
// else. Not a Keychain item: a persistent Keychain key needs an app signed with a keychain entitlement, and this
// is a tool the owner builds himself.
//
// The backup key is an ordinary P-256 key, encrypted by openssl and stored off this Mac (a 1Password Document,
// its passphrase on paper). `sign-backup` and
// `public-backup` read it, decrypted, on stdin (`openssl pkcs8 -in update-backup.p8 | update-key sign-backup …`),
// so the same envelope comes out of either key.
//
// Build (no Xcode project, no signing needed):
//   swiftc -O tools/update-key/main.swift -o ~/.nomo-release-keys/update-key
//
// Commands:
//   update-key create <key-file>                         make the Secure Enclave key; prints its public key
//   update-key public <key-file>                         print the public key again
//   update-key sign <key-file> <json> <envelope-out>     sign with Touch ID; writes the envelope
//   update-key public-backup                             backup key PEM on stdin; prints its public key
//   update-key sign-backup <json> <envelope-out>         backup key PEM on stdin; writes the envelope
//   update-key verify <envelope> <public-key-base64>     check an envelope against one public key
//
// The envelope is what the engine reads (engine/src/desktop/update_manifest.rs):
//   "nomo-update-v1 " + base64(64-byte P-256 ECDSA signature, r||s) + "\n" + the exact JSON bytes
// The signature covers "nomo-update-v1\n" + the JSON (not the JSON alone), so it can only ever mean format v1.
// Public keys print as base64 of the 65-byte uncompressed point (0x04 || X || Y), the form the engine compiles in.

import CryptoKit
import Foundation
import LocalAuthentication

let magic = "nomo-update-v1 "
let signedTag = Data("nomo-update-v1\n".utf8)

/// What a signature covers: the format tag, then the JSON.
func signed(_ json: Data) -> Data { signedTag + json }
let maxJSON = 16 * 1024 - 128

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("update-key: \(message)\n".utf8))
    exit(1)
}

func readFile(_ path: String) -> Data {
    guard let data = FileManager.default.contents(atPath: path) else { fail("cannot read \(path)") }
    return data
}

/// Write `data` to a NEW file only this user can read: an existing file is never overwritten.
func writeNew(_ path: String, _ data: Data) {
    guard !FileManager.default.fileExists(atPath: path) else { fail("\(path) already exists; nothing was written") }
    guard FileManager.default.createFile(atPath: path, contents: data, attributes: [.posixPermissions: 0o600]) else {
        fail("cannot write \(path)")
    }
}

/// The JSON to sign: UTF-8, small, a JSON object, no newline before it (the envelope's first line is the signature).
func jsonToSign(_ path: String) -> Data {
    let data = readFile(path)
    guard data.count <= maxJSON else { fail("\(path) is over \(maxJSON) bytes") }
    guard String(data: data, encoding: .utf8) != nil else { fail("\(path) is not UTF-8") }
    guard (try? JSONSerialization.jsonObject(with: data)) is [String: Any] else { fail("\(path) is not a JSON object") }
    return data
}

func envelope(_ signature: Data, _ json: Data) -> Data {
    var out = Data((magic + signature.base64EncodedString() + "\n").utf8)
    out.append(json)
    return out
}

func backupKey() -> P256.Signing.PrivateKey {
    let pem = String(decoding: FileHandle.standardInput.readDataToEndOfFile(), as: UTF8.self)
    guard let key = try? P256.Signing.PrivateKey(pemRepresentation: pem) else {
        fail("stdin is not an unencrypted P-256 private key (pipe it through `openssl pkcs8 -in update-backup.p8`)")
    }
    return key
}

func enclaveKey(_ path: String, reason: String) -> SecureEnclave.P256.Signing.PrivateKey {
    let context = LAContext()
    context.localizedReason = reason
    do {
        return try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: readFile(path), authenticationContext: context)
    } catch {
        fail("\(path) is not a Secure Enclave key of this Mac: \(error)")
    }
}

func printPublic(_ key: P256.Signing.PublicKey) {
    print("public key: \(key.x963Representation.base64EncodedString())")
}

let args = Array(CommandLine.arguments.dropFirst())
switch (args.first, args.count) {
case ("create", 2):
    guard SecureEnclave.isAvailable else { fail("this Mac has no Secure Enclave") }
    var error: Unmanaged<CFError>?
    // Touch ID for every use; `.biometryAny` so adding a fingerprint later does not wipe the key.
    guard let access = SecAccessControlCreateWithFlags(
        nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage, .biometryAny], &error)
    else { fail("cannot set Touch ID access: \(String(describing: error))") }
    do {
        let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
        writeNew(args[1], key.dataRepresentation)
        printPublic(key.publicKey)
    } catch {
        fail("the Secure Enclave did not make a key: \(error)")
    }
case ("public", 2):
    printPublic(enclaveKey(args[1], reason: "read the Nomo update key").publicKey)
case ("sign", 4):
    let json = jsonToSign(args[2])
    let key = enclaveKey(args[1], reason: "sign a Nomo update")
    do {
        writeNew(args[3], envelope(try key.signature(for: signed(json)).rawRepresentation, json))
    } catch {
        fail("signing failed (Touch ID cancelled?): \(error)")
    }
case ("public-backup", 1):
    printPublic(backupKey().publicKey)
case ("sign-backup", 3):
    let json = jsonToSign(args[1])
    do {
        writeNew(args[2], envelope(try backupKey().signature(for: signed(json)).rawRepresentation, json))
    } catch {
        fail("signing failed: \(error)")
    }
case ("verify", 3):
    let data = readFile(args[1])
    guard let newline = data.firstIndex(of: UInt8(ascii: "\n")),
          let line = String(data: data[..<newline], encoding: .utf8),
          line.hasPrefix(magic),
          let raw = Data(base64Encoded: line.dropFirst(magic.count).trimmingCharacters(in: .whitespacesAndNewlines)),
          let signature = try? P256.Signing.ECDSASignature(rawRepresentation: raw),
          let keyBytes = Data(base64Encoded: args[2]),
          let key = try? P256.Signing.PublicKey(x963Representation: keyBytes)
    else { fail("not an envelope, or not a public key") }
    let json = data[data.index(after: newline)...]
    guard key.isValidSignature(signature, for: signed(Data(json))) else { fail("signature does NOT verify") }
    print("ok: signature verifies")
default:
    fail("usage: update-key create|public <key-file> | sign <key-file> <json> <out> | public-backup | sign-backup <json> <out> | verify <envelope> <public-key-base64>")
}
