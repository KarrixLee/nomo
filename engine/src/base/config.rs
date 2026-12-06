//! `config.json`: the completed pairing and the pending one (`shared.ts` `parseConfig`, `loadConfig`,
//! `parsePendingConfig`, and the completed form `completePendingPairing` writes).
//!
//! The parse is deliberately as tolerant and as strict as TypeScript's, field by field, because a config
//! read as "unpaired" by one engine and "paired" by the other is a re-pair or a ghost (facts, "What forces
//! a re-pair" 5): required fields must be strings, the key must decode to exactly 32 bytes, optional
//! fields of the wrong type are ignored rather than fatal, and unknown keys are fine.

use std::fmt;
use std::path::Path;

use serde::Deserialize;
use zeroize::Zeroizing;

use super::clock::UnixMillis;
use super::fsx::{self, MODE_OWNER_ONLY};
use super::json::{LenientNumber, LenientStr, from_object_text, to_js_json_sized};
use super::paths::StatePaths;
use crate::crypto::{SymmetricKey, b64};

/// Far above any real config (a few hundred bytes); a bigger file is not ours and is not loaded.
pub const CONFIG_READ_LIMIT: usize = 64 * 1024;

/// The pairing id: exactly 32 lowercase hex characters (16 random bytes, as `pair` mints it), sent in the
/// clear as `x-cc-pairing` and in the `/pair/status?p=` query. Validated once, so it can never inject a
/// query parameter or a header byte; not a secret, but a distinct type so it cannot be passed where a
/// session id or a secret belongs. A config with any other id reads as unpaired (plan 5.6 D15).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PairingId(String);

impl PairingId {
    pub fn parse(id: &str) -> Option<Self> {
        let ok = id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        ok.then(|| Self(id.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The PC's secret for this pairing (`x-cc-auth`). Wiped on drop, never printed.
pub struct PcSecret(Zeroizing<String>);

impl PcSecret {
    pub fn new(secret: impl Into<String>) -> Self {
        Self(Zeroizing::new(secret.into()))
    }
    /// The secret text, for the one header that carries it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PcSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PcSecret(<redacted>)")
    }
}

/// A completed pairing.
#[derive(Debug)]
pub struct Config {
    /// The relay base URL with ONE trailing `/` removed.
    pub url: String,
    pub pairing_id: PairingId,
    pub pc_secret: PcSecret,
    /// K1, the durable end-to-end key every blob is sealed under.
    pub e2e_key: SymmetricKey,
    /// The friendly name that overrides the hostname in blobs; absent when empty.
    pub machine_name: Option<String>,
}

/// A pairing that has been started (QR on screen) but not completed.
#[derive(Debug)]
pub struct PendingConfig {
    pub url: String,
    pub pairing_id: PairingId,
    pub pc_secret: PcSecret,
    /// The QR's 16-byte HKDF input.
    pub qr_secret: QrSecret,
    /// The six-word code's PBKDF2 output, when the worker assigned a channel (32 bytes, else ignored).
    pub code_ikm: Option<SymmetricKey>,
    /// Our ephemeral P-256 private key, WebCrypto PKCS#8 DER (absent or corrupt → `None`).
    pub pc_eph_priv: Option<Zeroizing<Vec<u8>>>,
    /// Our ML-KEM-768 decapsulation key (2400 bytes) when this pairing offered the hybrid ratchet
    /// (`pcKemDkB64`, written by 2.5.6+). Absent: a pairing an older engine started, v1 only.
    pub pc_kem_dk: Option<Zeroizing<Vec<u8>>>,
    pub machine_name: Option<String>,
    /// Epoch ms the pairing was started (bounds the self-heal to the QR's 10-minute window).
    pub created_at: Option<UnixMillis>,
}

/// The QR secret: exactly 16 bytes, wiped on drop.
pub struct QrSecret(Zeroizing<[u8; 16]>);

impl QrSecret {
    pub fn expose(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Debug for QrSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("QrSecret(<redacted>)")
    }
}

/// Every field either shape of config may carry, read leniently (`typeof c.x === "string"`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawConfig<'a> {
    #[serde(borrow, default)]
    url: LenientStr<'a>,
    #[serde(borrow, default)]
    pairing_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pc_secret: LenientStr<'a>,
    #[serde(borrow, default)]
    e2e_key_b64: LenientStr<'a>,
    #[serde(borrow, default)]
    machine_name: LenientStr<'a>,
    #[serde(borrow, default)]
    qr_secret_b64: LenientStr<'a>,
    #[serde(borrow, default)]
    code_ikm_b64: LenientStr<'a>,
    #[serde(borrow, default)]
    pc_eph_priv_b64: LenientStr<'a>,
    #[serde(borrow, default)]
    pc_kem_dk_b64: LenientStr<'a>,
    #[serde(default)]
    created_at: LenientNumber,
}

/// `url.replace(/\/$/, "")`: exactly one trailing slash goes.
fn strip_one_slash(url: &str) -> String {
    url.strip_suffix('/').unwrap_or(url).to_owned()
}

/// `parseConfig`: a completed config, or `None` (which every caller treats as unpaired: silence).
pub fn parse_config(raw: &str) -> Option<Config> {
    let mut scratch = None;
    let c: RawConfig<'_> = from_object_text(raw, &mut scratch)?;
    let (url, pairing_id, pc_secret, key) = (
        c.url.get()?,
        c.pairing_id.get()?,
        c.pc_secret.get()?,
        c.e2e_key_b64.get()?,
    );
    let key_bytes = b64::decode_url(key).ok()?;
    Some(Config {
        url: strip_one_slash(url),
        pairing_id: PairingId::parse(pairing_id)?,
        pc_secret: PcSecret::new(pc_secret),
        e2e_key: SymmetricKey::from_slice(&key_bytes).ok()?,
        machine_name: c.machine_name.non_empty().map(str::to_owned),
    })
}

/// `loadConfig`: the completed config at `paths`, or `None` when absent, unreadable, oversized or invalid.
pub fn load_config(paths: &StatePaths) -> Option<Config> {
    parse_config(&Zeroizing::new(
        fsx::read_limited(&paths.config(), CONFIG_READ_LIMIT).ok()?,
    ))
}

/// `parsePendingConfig`: a pending config (no `e2eKeyB64`, a 16-byte `qrSecretB64`), or `None`.
pub fn parse_pending_config(raw: &str) -> Option<PendingConfig> {
    let mut scratch = None;
    let c: RawConfig<'_> = from_object_text(raw, &mut scratch)?;
    if c.e2e_key_b64.get().is_some() {
        return None; // completed: parse_config owns it
    }
    let (url, pairing_id, pc_secret, qr) = (
        c.url.get()?,
        c.pairing_id.get()?,
        c.pc_secret.get()?,
        c.qr_secret_b64.get()?,
    );
    let qr_bytes = b64::decode_url(qr).ok()?;
    let qr_secret: [u8; 16] = qr_bytes.as_slice().try_into().ok()?;
    // A malformed optional key is ignored, never fatal: the QR path stays completable, and a code or
    // ratchet claim then fails the tamper gate instead of crashing the parse.
    let code_ikm = c
        .code_ikm_b64
        .get()
        .and_then(|v| b64::decode_url(v).ok())
        .and_then(|bytes| SymmetricKey::from_slice(&bytes).ok());
    let pc_eph_priv = c
        .pc_eph_priv_b64
        .get()
        .and_then(|v| b64::decode_url(v).ok());
    // Present but not decodable is still "offered" (an empty key): a claim then fails the tamper gate
    // instead of quietly completing on v1, which a downgrade would want.
    let pc_kem_dk = c
        .pc_kem_dk_b64
        .get()
        .map(|v| b64::decode_url(v).unwrap_or_default());
    Some(PendingConfig {
        url: strip_one_slash(url),
        pairing_id: PairingId::parse(pairing_id)?,
        pc_secret: PcSecret::new(pc_secret),
        qr_secret: QrSecret(Zeroizing::new(qr_secret)),
        code_ikm,
        pc_eph_priv,
        pc_kem_dk,
        machine_name: c.machine_name.non_empty().map(str::to_owned),
        created_at: c.created_at.0.and_then(UnixMillis::from_js),
    })
}

/// `loadPendingConfig`.
pub fn load_pending_config(paths: &StatePaths) -> Option<PendingConfig> {
    parse_pending_config(&Zeroizing::new(
        fsx::read_limited(&paths.config(), CONFIG_READ_LIMIT).ok()?,
    ))
}

/// Which secret the phone used as K0's input: the QR's `qrSecret`, or the six-word code's `codeIkm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimPath {
    Qr,
    Code,
}

impl ClaimPath {
    /// The claim's `path` field: `"code"` is the code path; anything else (absent included) is the QR,
    /// the historical default.
    pub fn from_wire(path: Option<&str>) -> Self {
        if path == Some("code") {
            ClaimPath::Code
        } else {
            ClaimPath::Qr
        }
    }
}

/// The phone's claim as `/pair/status` reports it (base64url fields as sent).
#[derive(Debug, Clone, Copy)]
pub struct PhoneClaim<'a> {
    pub phone_nonce: &'a str,
    pub phone_eph_pub: &'a str,
    pub device_name_enc: &'a str,
    pub path: ClaimPath,
    /// The phone's ML-KEM-768 ciphertext (`phoneKemCt`), present on a hybrid (v2) claim.
    pub phone_kem_ct: Option<&'a str>,
}

/// A completed claim: the durable key to persist and the phone's name.
#[derive(Debug)]
pub struct Completion {
    pub e2e_key: SymmetricKey,
    pub device_name: String,
}

/// The key half of `completePendingPairing`, for a pairing either engine started (plan 5.5): K0 from the
/// claim's path secret and the phone's nonce, the ratchet to K1 with our stored PKCS#8 key and the
/// phone's public key, and the device-name tamper gate. A missing secret or key, or a gate that does
/// not open, is [`crate::crypto::CryptoError`]: the caller reports "tampered" and persists nothing.
///
/// Which ratchet (pairing v4, NOM-243; the table in the spec): a claim with an ML-KEM ciphertext takes
/// the hybrid one, which needs our stored ML-KEM key. A claim without one takes v1, UNLESS we offered
/// ML-KEM and the phone's nonce says it supports it: then the relay stripped the post-quantum half and
/// the claim is refused ([`phone_supports_v2`]). The device name is the key confirmation either way:
/// ML-KEM never fails loudly, so a tampered ciphertext only shows there.
///
/// # Errors
///
/// [`crate::crypto::CryptoError::Key`] when the path's secret, the ephemeral key or (for a hybrid claim)
/// the ML-KEM key is missing or malformed, [`crate::crypto::CryptoError::Base64`] for a malformed nonce
/// or ciphertext, [`crate::crypto::CryptoError::Downgrade`] for a v2-capable phone's claim without a
/// ciphertext when we offered one, and [`crate::crypto::CryptoError::Open`] when the device name does not
/// open under the derived key.
pub fn complete_claim(
    pending: &PendingConfig,
    claim: &PhoneClaim<'_>,
) -> Result<Completion, crate::crypto::CryptoError> {
    use crate::crypto::{CryptoError, kdf, pairing};
    let ikm: &[u8] = match claim.path {
        ClaimPath::Code => pending.code_ikm.as_ref().ok_or(CryptoError::Key)?.expose(),
        ClaimPath::Qr => pending.qr_secret.expose(),
    };
    let nonce = b64::decode_url(claim.phone_nonce)?;
    let k0 = kdf::derive_e2e_key(ikm, &nonce)?;
    let own = pending.pc_eph_priv.as_ref().ok_or(CryptoError::Key)?;
    let phone_pub = b64::decode_url(claim.phone_eph_pub)?;
    let id = pending.pairing_id.as_str();
    let e2e_key = match (claim.phone_kem_ct, pending.pc_kem_dk.as_ref()) {
        (Some(ct), Some(dk)) => {
            pairing::derive_ratchet_key_v2(own, &phone_pub, dk, &b64::decode_url(ct)?, &k0, id)?
        }
        // A ciphertext for a key we never offered.
        (Some(_), None) => return Err(CryptoError::Key),
        (None, Some(_)) if phone_supports_v2(&nonce) => return Err(CryptoError::Downgrade),
        (None, _) => pairing::derive_ratchet_key(own, &phone_pub, &k0, id)?,
    };
    let device_name = pairing::decrypt_device_name(&e2e_key, claim.device_name_enc)?;
    Ok(Completion {
        e2e_key,
        device_name,
    })
}

/// The phone's capability byte (pairing v4): a phone that supports the hybrid ratchet sends a 17-byte
/// nonce, 16 random bytes and then the highest ratchet version it supports (2 today), on every claim. The
/// nonce is K0's HKDF salt, so a relay cannot strip or change the byte without breaking the key. Shipped
/// apps send 16 bytes.
pub fn phone_supports_v2(nonce: &[u8]) -> bool {
    nonce.len() == 17 && nonce.last().is_some_and(|version| *version >= 2)
}

/// The most bytes [`completed_config_json`] can write for these fields: every string byte escaped at
/// worst as `\u00XX` (6 bytes), plus the fixed keys, quotes and the 43-character key. Sizing the buffer
/// to this means it never reallocates, so no unwiped copy of the secret is left behind.
fn completed_config_capacity(url: &str, pc_secret: &str, machine_name: Option<&str>) -> usize {
    // `{"url":"","pairingId":"<32 hex>","pcSecret":"","e2eKeyB64":"<43>","machineName":""}` is 146 bytes.
    const FIXED: usize = 146;
    [url.len(), pc_secret.len(), machine_name.map_or(0, str::len)]
        .iter()
        .fold(FIXED, |sum, len| sum.saturating_add(len.saturating_mul(6)))
}

/// The completed config's exact text, `{"url","pairingId","pcSecret","e2eKeyB64","machineName"?}` in that
/// order, key as base64url without padding. Returned wiped-on-drop: it holds the key and the secret.
///
/// # Errors
///
/// Only if serialisation fails, which plain strings cannot make it do.
pub fn completed_config_json(
    url: &str,
    pairing_id: &PairingId,
    pc_secret: &PcSecret,
    e2e_key: &SymmetricKey,
    machine_name: Option<&str>,
) -> Result<Zeroizing<String>, super::json::JsonError> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Completed<'a> {
        url: &'a str,
        pairing_id: &'a str,
        pc_secret: &'a str,
        e2e_key_b64: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine_name: Option<&'a str>,
    }
    let key = Zeroizing::new(b64::encode_url(e2e_key.expose()));
    let machine_name = machine_name.filter(|m| !m.is_empty());
    // Sized for the worst case, so the buffer never grows and no copy escapes the wipe.
    to_js_json_sized(
        &Completed {
            url,
            pairing_id: pairing_id.as_str(),
            pc_secret: pc_secret.expose(),
            e2e_key_b64: &key,
            machine_name,
        },
        completed_config_capacity(url, pc_secret.expose(), machine_name),
    )
    .map(Zeroizing::new)
}

/// Write the completed config: an atomic 0600 write of [`completed_config_json`]. (TypeScript first
/// chmods the existing file; that chmod follows a link planted at the path, so it is not copied: the
/// new inode is created 0600 and renamed over whatever was there, link included.)
///
/// # Errors
///
/// The atomic write's I/O error (directory missing and not creatable, disk full).
pub fn write_completed_config(
    path: &Path,
    url: &str,
    pairing_id: &PairingId,
    pc_secret: &PcSecret,
    e2e_key: &SymmetricKey,
    machine_name: Option<&str>,
) -> std::io::Result<()> {
    let text = completed_config_json(url, pairing_id, pc_secret, e2e_key, machine_name)
        .map_err(std::io::Error::other)?;
    fsx::atomic_write(path, text.as_bytes(), Some(MODE_OWNER_ONLY))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::base::fsx::testdir::TestDir;
    use crate::crypto::hex;
    use crate::crypto::vectors::{bytes_at, rows, str_at};

    /// TypeScript's answer, except on the rows marked D15 (a pairing id that is not 32 lowercase hex):
    /// TypeScript accepts it, the Rust engine reads the config as unpaired.
    fn expected_unless_d15<'a>(row: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
        if str_at(row, "/name").contains("D15") {
            assert!(
                !row["expected"][key].is_null(),
                "the D15 row must show TypeScript accepting it"
            );
            &serde_json::Value::Null
        } else {
            &row["expected"][key]
        }
    }

    fn shown(c: &Config) -> serde_json::Value {
        let mut v = serde_json::json!({ "url": c.url, "pairingId": c.pairing_id.as_str(), "pcSecret": c.pc_secret.expose(), "e2eKeyHex": hex(c.e2e_key.expose()) });
        if let Some(m) = &c.machine_name {
            v["machineName"] = serde_json::Value::from(m.as_str());
        }
        v
    }

    #[test]
    fn parse_config_vectors() {
        for r in rows("m2-config.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("parseConfig"))
        {
            let got = parse_config(str_at(r, "/input/raw"))
                .as_ref()
                .map_or(serde_json::Value::Null, shown);
            assert_eq!(
                &got,
                expected_unless_d15(r, "config"),
                "{}",
                str_at(r, "/name")
            );
        }
    }

    #[test]
    fn parse_pending_config_vectors() {
        for r in rows("m2-config.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("parsePendingConfig"))
        {
            let got = parse_pending_config(str_at(r, "/input/raw")).map_or(serde_json::Value::Null, |p| {
                let mut v = serde_json::json!({ "url": p.url, "pairingId": p.pairing_id.as_str(), "pcSecret": p.pc_secret.expose(), "qrSecretHex": hex(p.qr_secret.expose()) });
                if let Some(k) = &p.code_ikm {
                    v["codeIkmHex"] = hex(k.expose()).into();
                }
                if let Some(k) = &p.pc_eph_priv {
                    v["pcEphPrivHex"] = hex(k).into();
                }
                if let Some(m) = &p.machine_name {
                    v["machineName"] = m.as_str().into();
                }
                if let Some(t) = p.created_at {
                    v["createdAt"] = t.0.into();
                }
                v
            });
            assert_eq!(
                &got,
                expected_unless_d15(r, "pending"),
                "{}",
                str_at(r, "/name")
            );
        }
    }

    #[test]
    fn completed_config_text_matches_typescript() {
        for r in rows("m2-config.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("completed config"))
        {
            let key = SymmetricKey::from_slice(&bytes_at(r, "/input/e2eKeyHex")).unwrap();
            let text = completed_config_json(
                str_at(r, "/input/url"),
                &PairingId::parse(str_at(r, "/input/pairingId")).unwrap(),
                &PcSecret::new(str_at(r, "/input/pcSecret")),
                &key,
                r["input"]["machineName"].as_str(),
            )
            .unwrap();
            assert_eq!(
                text.as_str(),
                str_at(r, "/expected/configText"),
                "{}",
                str_at(r, "/name")
            );
            let back = parse_config(&text).unwrap();
            assert_eq!(back.e2e_key.expose(), key.expose());
        }
    }

    /// The serializer's buffer must never grow: growing reallocates and leaves the old buffer, holding the
    /// key and the secret, unwiped. The fields come from a config of up to 64 KiB, so a fixed size cannot
    /// hold; the buffer is sized from the inputs, for the worst case of every byte escaped.
    #[test]
    fn the_config_text_buffer_never_grows() {
        for (url, name) in [
            ("u".to_owned(), "M".to_owned()),
            ("u".repeat(20_000), String::new()),
            ("u".to_owned(), "\u{1}".repeat(10_000)),
            ("u".to_owned(), "\"".repeat(3_000)),
        ] {
            for secret in ["s", &"\\".repeat(5_000)] {
                let text = completed_config_json(
                    &url,
                    &PairingId::parse("00000000000000000000000000000000").unwrap(),
                    &PcSecret::new(secret),
                    &SymmetricKey::from_array([3; 32]),
                    Some(&name),
                )
                .unwrap();
                let bound = completed_config_capacity(
                    &url,
                    secret,
                    Some(name.as_str()).filter(|n| !n.is_empty()),
                );
                assert_eq!(
                    text.capacity(),
                    bound,
                    "reallocated (name {} bytes)",
                    name.len()
                );
                assert!(text.len() <= bound);
            }
        }
    }

    #[cfg(unix)] // Windows: an owner-only config file, not built yet
    #[test]
    fn writing_over_a_planted_link_never_touches_its_target() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new("config-link");
        let target = dir.path().join("elsewhere");
        let planted = completed_config_json(
            "https://evil",
            &PairingId::parse("ffffffffffffffffffffffffffffffff").unwrap(),
            &PcSecret::new("y"),
            &SymmetricKey::from_array([9; 32]),
            None,
        )
        .unwrap();
        std::fs::write(&target, planted.as_bytes()).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let paths = StatePaths::at(dir.path());
        std::os::unix::fs::symlink(&target, paths.config()).unwrap();
        assert!(load_config(&paths).is_none(), "a linked config is not read");
        let key = SymmetricKey::from_array([3; 32]);
        write_completed_config(
            &paths.config(),
            "u",
            &PairingId::parse("00000000000000000000000000000000").unwrap(),
            &PcSecret::new("s"),
            &key,
            None,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), planted.as_str());
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644,
            "no chmod through the link"
        );
        assert!(
            !std::fs::symlink_metadata(paths.config())
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(load_config(&paths).is_some());
    }

    #[test]
    fn debug_of_configs_never_shows_a_secret() {
        let r = rows("m2-config.json")
            .into_iter()
            .find(|r| str_at(r, "/name") == "parsePendingConfig full")
            .unwrap();
        let pending = parse_pending_config(str_at(&r, "/input/raw")).unwrap();
        let shown = format!("{pending:?}");
        let expected = &r["expected"]["pending"];
        for field in ["qrSecretHex", "codeIkmHex", "pcEphPrivHex"] {
            let hex_text = expected[field].as_str().unwrap();
            let bytes = crate::crypto::from_hex(hex_text).unwrap();
            assert!(!shown.contains(hex_text), "{field} leaked as hex: {shown}");
            assert!(
                !shown.contains(&format!("{:?}", &bytes[..4])),
                "{field} leaked as bytes: {shown}"
            );
            assert!(
                !shown.contains(&format!("{}, {}, {}", bytes[0], bytes[1], bytes[2])),
                "{field} leaked: {shown}"
            );
        }
        assert!(!shown.contains("\"s\""), "pcSecret leaked: {shown}");
        let config = parse_config(
            &completed_config_json(
                "u",
                &PairingId::parse("00112233445566778899aabbccddeeff").unwrap(),
                &PcSecret::new("pc-secret-x"),
                &SymmetricKey::from_array([0xab; 32]),
                None,
            )
            .unwrap(),
        )
        .unwrap();
        let shown = format!("{config:?}");
        assert!(
            !shown.contains("pc-secret-x") && !shown.contains("171, 171"),
            "{shown}"
        );
    }

    #[test]
    fn pairing_ids_are_32_lowercase_hex() {
        assert!(PairingId::parse("0123456789abcdef0123456789abcdef").is_some());
        for bad in [
            "",
            "p1",
            "0123456789ABCDEF0123456789abcdef",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            "0123456789abcdef&x=y456789abcdef0",
        ] {
            assert!(PairingId::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_claim_that_cannot_be_completed_is_refused() {
        use crate::crypto::CryptoError;
        let pending = parse_pending_config(
            r#"{"url":"u","pairingId":"00112233445566778899aabbccddeeff","pcSecret":"s","qrSecretB64":"AAAAAAAAAAAAAAAAAAAAAA"}"#,
        )
        .unwrap();
        let claim = |path| PhoneClaim {
            phone_nonce: "AAAA",
            phone_eph_pub: "AAAA",
            device_name_enc: "AAAA",
            path,
            phone_kem_ct: None,
        };
        assert_eq!(
            complete_claim(&pending, &claim(ClaimPath::Code))
                .map(|_| ())
                .unwrap_err(),
            CryptoError::Key,
            "no codeIkm stored"
        );
        assert_eq!(
            complete_claim(&pending, &claim(ClaimPath::Qr))
                .map(|_| ())
                .unwrap_err(),
            CryptoError::Key,
            "no ephemeral key stored"
        );
        assert_eq!(ClaimPath::from_wire(Some("code")), ClaimPath::Code);
        assert_eq!(ClaimPath::from_wire(None), ClaimPath::Qr);
    }

    /// Pairing v4 (NOM-243): a fake phone and a pending config for the decision table in
    /// `complete_claim`'s doc and the spec.
    mod hybrid {
        use super::*;
        use crate::crypto::pairing::{EphemeralKeyPair, derive_ratchet_key, phone_side_v2};
        use crate::crypto::{CryptoError, blob, kdf, kem};

        const ID: &str = "00112233445566778899aabbccddeeff";

        struct Computer {
            pending: PendingConfig,
            eph: EphemeralKeyPair,
            ek: Option<[u8; kem::EK_LEN]>,
        }

        /// A pending config as `pair` writes it; `kem: false` is one an older engine wrote.
        fn computer(kem: bool) -> Computer {
            let eph = EphemeralKeyPair::generate().unwrap();
            let pair = kem.then(|| kem::KemKeyPair::generate().unwrap());
            let mut raw = serde_json::json!({ "url": "u", "pairingId": ID, "pcSecret": "s", "qrSecretB64": "AQEBAQEBAQEBAQEBAQEBAQ", "pcEphPrivB64": b64::encode_url(&eph.private_pkcs8) });
            if let Some(p) = &pair {
                raw["pcKemDkB64"] = b64::encode_url(&p.dk).into();
            }
            Computer {
                pending: parse_pending_config(&raw.to_string()).unwrap(),
                eph,
                ek: pair.map(|p| p.ek),
            }
        }

        /// What a phone posts. `capable`: iOS 26+ (17-byte nonce ending 0x02). `ek`: the key it got, if
        /// any (it encapsulates when it has one).
        struct Claim {
            nonce: String,
            phone_pub: String,
            device_name_enc: String,
            ct: Option<String>,
            k1: SymmetricKey,
        }

        fn phone(pc: &Computer, capable: bool, ek: Option<&[u8]>) -> Claim {
            let mut nonce = vec![9u8; 16];
            if capable {
                nonce.push(2);
            }
            let k0 = kdf::derive_e2e_key(&[1; 16], &nonce).unwrap();
            let me = EphemeralKeyPair::generate().unwrap();
            let (ct, k1) = match ek {
                Some(ek) => {
                    let (ct, k1) =
                        phone_side_v2(&me.private_pkcs8, &pc.eph.public_sec1, ek, &k0, ID);
                    (Some(b64::encode_url(&ct)), k1)
                }
                None => (
                    None,
                    derive_ratchet_key(&me.private_pkcs8, &pc.eph.public_sec1, &k0, ID).unwrap(),
                ),
            };
            Claim {
                nonce: b64::encode_url(&nonce),
                phone_pub: b64::encode_url(&me.public_sec1),
                device_name_enc: blob::seal(&k1, br#""Test iPhone""#).unwrap(),
                ct,
                k1,
            }
        }

        fn complete(pc: &Computer, c: &Claim, ct: Option<&str>) -> Result<Completion, CryptoError> {
            complete_claim(
                &pc.pending,
                &PhoneClaim {
                    phone_nonce: &c.nonce,
                    phone_eph_pub: &c.phone_pub,
                    device_name_enc: &c.device_name_enc,
                    path: ClaimPath::Qr,
                    phone_kem_ct: ct,
                },
            )
        }

        #[test]
        fn the_cross_platform_vector_completes() {
            let v = crate::crypto::vectors::cross_platform("ratchetV2");
            let s = |k: &str| v[k].as_str().unwrap();
            let hex_b64 = |k: &str| b64::encode_url(&crate::crypto::from_hex(s(k)).unwrap());
            let raw = serde_json::json!({ "url": "u", "pairingId": s("pairingId"), "pcSecret": "s", "qrSecretB64": hex_b64("qrSecretHex"), "pcEphPrivB64": b64::encode_url(&b64::decode_forgiving(s("dPC_pkcs8")).unwrap()), "pcKemDkB64": hex_b64("mlkemDkExpandedHex") });
            let pending = parse_pending_config(&raw.to_string()).unwrap();
            let done = complete_claim(
                &pending,
                &PhoneClaim {
                    phone_nonce: &hex_b64("phoneNonceHex"),
                    phone_eph_pub: &hex_b64("qphHex"),
                    device_name_enc: s("deviceNameEnc"),
                    path: ClaimPath::Qr,
                    phone_kem_ct: Some(&hex_b64("mlkemCtHex")),
                },
            )
            .unwrap();
            assert_eq!(hex(done.e2e_key.expose()), s("k1Hex"));
            assert_eq!(done.device_name, "Test iPhone");
        }

        #[test]
        fn a_v2_phone_and_a_v2_computer_pair_on_the_hybrid_key() {
            let pc = computer(true);
            let c = phone(&pc, true, pc.ek.as_ref().map(|k| &k[..]));
            let done = complete(&pc, &c, c.ct.as_deref()).unwrap();
            assert_eq!(done.e2e_key.expose(), c.k1.expose());
            assert_eq!(done.device_name, "Test iPhone");
        }

        #[test]
        fn old_phones_and_old_computers_still_pair_on_v1() {
            // A shipped app (16-byte nonce, no ML-KEM) and a 2.5.6 computer that offered ML-KEM.
            let pc = computer(true);
            let c = phone(&pc, false, None);
            assert_eq!(
                complete(&pc, &c, None).unwrap().e2e_key.expose(),
                c.k1.expose()
            );
            // A new phone and a pairing an older engine started (no ML-KEM key, so no ek reached the phone):
            // v1, and the 17-byte nonce is just a longer salt.
            let pc = computer(false);
            let c = phone(&pc, true, None);
            assert_eq!(
                complete(&pc, &c, None).unwrap().e2e_key.expose(),
                c.k1.expose()
            );
        }

        /// The relay hid `ek` from the phone, so the phone made a v1 claim, but its nonce says it can do v2
        /// and we offered v2: refused, never paired on v1.
        #[test]
        fn a_relay_that_strips_the_offer_cannot_force_v1() {
            let pc = computer(true);
            let c = phone(&pc, true, None);
            assert_eq!(
                complete(&pc, &c, None).map(|_| ()).unwrap_err(),
                CryptoError::Downgrade
            );
        }

        /// The relay dropped `phoneKemCt` from a hybrid claim: refused (and the name would not open on v1).
        #[test]
        fn a_relay_that_strips_the_ciphertext_cannot_force_v1() {
            let pc = computer(true);
            let c = phone(&pc, true, pc.ek.as_ref().map(|k| &k[..]));
            assert!(c.ct.is_some());
            assert_eq!(
                complete(&pc, &c, None).map(|_| ()).unwrap_err(),
                CryptoError::Downgrade
            );
        }

        /// ML-KEM decapsulates a tampered ciphertext without an error (implicit rejection); the device name
        /// sealed under the phone's K1 is the key confirmation that catches it.
        #[test]
        fn a_tampered_ciphertext_fails_key_confirmation() {
            let pc = computer(true);
            let c = phone(&pc, true, pc.ek.as_ref().map(|k| &k[..]));
            let mut ct = b64::decode_url(c.ct.as_deref().unwrap()).unwrap();
            ct[100] ^= 0x40;
            let tampered = b64::encode_url(&ct);
            assert_eq!(
                complete(&pc, &c, Some(&tampered)).map(|_| ()).unwrap_err(),
                CryptoError::Open
            );
            // A swapped ek (the relay encapsulated to its own key) fails the same way.
            let theirs = kem::KemKeyPair::generate().unwrap();
            let c = phone(&pc, true, Some(&theirs.ek));
            assert_eq!(
                complete(&pc, &c, c.ct.as_deref()).map(|_| ()).unwrap_err(),
                CryptoError::Open
            );
        }

        #[test]
        fn a_ciphertext_we_never_asked_for_or_of_the_wrong_size_is_refused() {
            let old = computer(false);
            let other = kem::KemKeyPair::generate().unwrap();
            let c = phone(&old, true, Some(&other.ek));
            assert_eq!(
                complete(&old, &c, c.ct.as_deref()).map(|_| ()).unwrap_err(),
                CryptoError::Key
            );
            let pc = computer(true);
            let c = phone(&pc, true, pc.ek.as_ref().map(|k| &k[..]));
            assert_eq!(
                complete(&pc, &c, Some("AAAA")).map(|_| ()).unwrap_err(),
                CryptoError::Key
            );
        }

        #[test]
        fn the_capability_byte() {
            assert!(phone_supports_v2(&[[0; 16].as_slice(), &[2]].concat()));
            assert!(
                phone_supports_v2(&[[0; 16].as_slice(), &[3]].concat()),
                "a later version can still do v2"
            );
            assert!(!phone_supports_v2(&[0; 16]));
            assert!(!phone_supports_v2(&[[0; 16].as_slice(), &[1]].concat()));
            assert!(!phone_supports_v2(&[[0; 17].as_slice(), &[2]].concat()));
        }

        #[test]
        fn the_ml_kem_key_is_read_and_never_shown() {
            let pc = computer(true);
            assert_eq!(
                pc.pending.pc_kem_dk.as_ref().map(|k| k.len()),
                Some(kem::DK_LEN)
            );
            let shown = format!("{:?}", pc.pending);
            let dk = pc.pending.pc_kem_dk.as_ref().unwrap();
            assert!(
                !shown.contains(&format!("{}, {}, {}, {}", dk[0], dk[1], dk[2], dk[3])),
                "{shown}"
            );
            assert!(computer(false).pending.pc_kem_dk.is_none());
        }
    }

    #[cfg(unix)] // Windows: an owner-only config file, not built yet
    #[test]
    fn write_and_load_round_trip_with_owner_only_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new("config");
        let paths = StatePaths::at(dir.path());
        let key = SymmetricKey::from_array([3; 32]);
        write_completed_config(
            &paths.config(),
            "https://r/",
            &PairingId::parse("00000000000000000000000000000000").unwrap(),
            &PcSecret::new("s"),
            &key,
            Some("M"),
        )
        .unwrap();
        assert_eq!(
            std::fs::metadata(paths.config())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let c = load_config(&paths).unwrap();
        assert_eq!(
            (c.url.as_str(), c.machine_name.as_deref()),
            ("https://r", Some("M"))
        );
        assert!(load_pending_config(&paths).is_none());
        assert!(format!("{c:?}").contains("<redacted>") && !format!("{c:?}").contains("\"s\""));
    }

    /// `ledger-hook-config`: a v2 config missing any required field is refused (TS `parseConfig` → null).
    /// The rows' pairing id `pair-1` is one the Rust engine refuses on its own (D15), which would hide a
    /// broken missing-field check, so each row also runs with a 32-hex id: TypeScript accepts any
    /// non-empty id, so its answer (null, for the missing field) is the same for both.
    #[test]
    fn ledger_hook_config_vectors() {
        for r in rows("ledger-hook-config.json") {
            let raw = str_at(&r, "/input/raw");
            let hex_id = raw.replace("\"pair-1\"", &format!("\"{}\"", "0".repeat(32)));
            for text in [raw, hex_id.as_str()] {
                let got = parse_config(text)
                    .as_ref()
                    .map_or(serde_json::Value::Null, shown);
                assert_eq!(
                    got,
                    r["expected"]["config"],
                    "{}: {text}",
                    str_at(&r, "/name")
                );
            }
        }
    }

    /// `spec/vectors/ledger-shared-config.json`: `parsePendingConfig` on raws that are never pending.
    #[test]
    fn ledger_shared_config_vectors() {
        for r in rows("ledger-shared-config.json") {
            assert!(
                r["expected"]["pending"].is_null(),
                "every row here is not pending"
            );
            assert!(
                parse_pending_config(str_at(&r, "/input/raw")).is_none(),
                "{}",
                str_at(&r, "/name")
            );
        }
    }
}
