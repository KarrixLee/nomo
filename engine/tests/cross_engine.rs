//! Plan M2 cross-engine check: blobs sealed by Rust open in JavaScript's WebCrypto and the reverse, a pending
//! pairing's PKCS#8 key crosses both ways to the same K1, and Rust's completed config parses there too.
//! The JavaScript half is `spec/m2-cross-engine.ts`, run with `bun` (it called the TypeScript engine until
//! the M13 switch-over; since then plain WebCrypto, the primitives 2.5.4 and the phone use).
//! Set `NOMO_SKIP_CROSS_ENGINE=1` only on a machine without bun; it is not skipped by default.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use nomo::base::config::{
    ClaimPath, PairingId, PcSecret, PhoneClaim, complete_claim, completed_config_json,
    parse_pending_config,
};
use nomo::crypto::pairing::{EphemeralKeyPair, derive_ratchet_key};
use nomo::crypto::{SymmetricKey, b64, blob, from_hex, hex};
use serde_json::{Value, json};

const KEY_HEX: &str = "256a40ccc3cbb4c7338d5fe2bfbf7ae2f021d46a71a99c0d9a935f48e9a6fe22";
const PAIRING_ID: &str = "0123456789abcdef0123456789abcdef";
/// Plaintexts with every byte-level trap: raw non-ASCII and `/`, escapes, a control character, the plan
/// marker, JS number formatting, the empty object.
const PLAINTEXTS: [&str; 4] = [
    r#"{"status":"working","title":"修正 /parser 🚀","machine":"Test Mac","label":"p","at":1795960992,"sid":"s1","pluginVersion":"0.0.0-dev"}"#,
    r##"{"status":"needsAttention","title":"","machine":"M","label":"L","detail":"a \"quoted\" \\ line\nnext\u0007","plan":"# Plan\n…"}"##,
    r#"{"n":1.5,"big":1e+21,"neg":-2}"#,
    "{}",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// What the Rust side sends, and the secrets it keeps to check the answer.
struct Sent {
    request: Value,
    key: SymmetricKey,
    k0: SymmetricKey,
    pair: EphemeralKeyPair,
}

fn build_request() -> Sent {
    let key = SymmetricKey::from_slice(&from_hex(KEY_HEX).unwrap()).unwrap();
    let rust_blobs: Vec<Value> = PLAINTEXTS
        .iter()
        .map(|text| json!({ "plaintextText": text, "blob": blob::seal(&key, text.as_bytes()).unwrap() }))
        .collect();
    let k0 = SymmetricKey::from_slice(&[0x39; 32]).unwrap();
    let pair = EphemeralKeyPair::generate().unwrap();
    let config_text = completed_config_json(
        "https://relay.test",
        &PairingId::parse(PAIRING_ID).unwrap(),
        &PcSecret::new("pc-secret"),
        &key,
        Some("Mac 修正"),
    )
    .unwrap();
    let request = json!({
        "keyHex": KEY_HEX,
        "rustBlobs": rust_blobs,
        "tsPlaintexts": PLAINTEXTS,
        "ratchet": {
            "pairingId": PAIRING_ID,
            "k0Hex": hex(k0.expose()),
            "rustPkcs8B64url": b64::encode_url(&pair.private_pkcs8),
            "rustPubHex": hex(&pair.public_sec1),
        },
        "rustConfigText": config_text.as_str(),
    });
    Sent {
        request,
        key,
        k0,
        pair,
    }
}

fn run_typescript_half(request: &Value) -> Value {
    let mut child = Command::new("bun")
        .arg("spec/m2-cross-engine.ts")
        .current_dir(repo_root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("bun must be on PATH for the cross-engine check (or set NOMO_SKIP_CROSS_ENGINE=1)");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn rust_and_typescript_interoperate() {
    if nomo::base::paths::process_env("NOMO_SKIP_CROSS_ENGINE").as_deref() == Some("1") {
        return;
    }
    let sent = build_request();
    let answer = run_typescript_half(&sent.request);

    // Rust → TypeScript: every blob opens to the exact text Rust sealed.
    for (i, opened) in answer["opened"].as_array().unwrap().iter().enumerate() {
        assert_eq!(
            opened["ok"], true,
            "Rust blob {i} did not open identically in TypeScript: {opened}"
        );
    }
    // TypeScript → Rust: every TypeScript blob opens in Rust to the text TypeScript sealed.
    for ts_blob in answer["tsBlobs"].as_array().unwrap() {
        let plain = blob::open(&sent.key, ts_blob["blob"].as_str().unwrap()).unwrap();
        assert_eq!(
            String::from_utf8(plain).unwrap(),
            ts_blob["plaintextText"].as_str().unwrap()
        );
    }
    // The pairing key crosses both ways to one K1.
    let r = &answer["ratchet"];
    let ts_pkcs8 = b64::decode_url(r["tsPkcs8B64url"].as_str().unwrap()).unwrap();
    let ts_pub = from_hex(r["tsPubHex"].as_str().unwrap()).unwrap();
    let k1 = |own: &[u8], other: &[u8]| {
        hex(derive_ratchet_key(own, other, &sent.k0, PAIRING_ID)
            .unwrap()
            .expose())
    };
    let k1_rust = k1(&sent.pair.private_pkcs8, &ts_pub);
    assert_eq!(
        r["k1FromTsPrivate"].as_str().unwrap(),
        k1_rust,
        "TS private × Rust public"
    );
    assert_eq!(
        r["k1FromRustPrivate"].as_str().unwrap(),
        k1_rust,
        "Rust PKCS#8 imported by WebCrypto"
    );
    assert_eq!(
        k1(&ts_pkcs8, &sent.pair.public_sec1),
        k1_rust,
        "TypeScript PKCS#8 imported by Rust"
    );
    // Rust's completed config is a valid TypeScript config with the same key.
    assert_eq!(
        answer["config"],
        json!({ "url": "https://relay.test", "pairingId": PAIRING_ID, "e2eKeyHex": KEY_HEX, "machineName": "Mac 修正" })
    );
    // A pending config TypeScript's `pair` wrote, completed by Rust on both claim paths.
    let pending = parse_pending_config(answer["pending"]["text"].as_str().unwrap())
        .expect("TS pending config parses");
    for claim in answer["pending"]["claims"].as_array().unwrap() {
        let done = complete_claim(
            &pending,
            &PhoneClaim {
                phone_nonce: claim["phoneNonce"].as_str().unwrap(),
                phone_eph_pub: claim["phoneEphPub"].as_str().unwrap(),
                device_name_enc: claim["deviceNameEnc"].as_str().unwrap(),
                path: ClaimPath::from_wire(claim["path"].as_str()),
                phone_kem_ct: None,
            },
        )
        .unwrap();
        assert_eq!(
            hex(done.e2e_key.expose()),
            claim["k1Hex"].as_str().unwrap(),
            "K1 on the {} path",
            claim["path"]
        );
        assert_eq!(done.device_name, claim["deviceName"].as_str().unwrap());
    }
}
