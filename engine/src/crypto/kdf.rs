//! HKDF-SHA256, PBKDF2-HMAC-SHA256 and SHA-256 (`crypto.ts` `deriveE2EKey`, `deriveLanKey`, `sha256Hex`;
//! `pair-code.ts` `deriveCodeIkm`). The info strings and salts are frozen cross-platform: the phone
//! derives the identical keys.

use hkdf::Hkdf;
use sha2::{Digest, Sha256};

use super::{CryptoError, SymmetricKey, hex};

/// K0's info string (`HKDF_INFO`).
const E2E_INFO: &[u8] = b"nomo-cc-e2e-v1";
/// The LAN outer-seal key's info prefix, followed by the pairing id.
const LAN_INFO_PREFIX: &str = "nomo-lan-v1|";
/// The ratchet's info prefix, followed by the pairing id.
pub(crate) const RATCHET_INFO_PREFIX: &str = "nomo-cc-ratchet-v1|";
/// The hybrid (P-256 + ML-KEM-768) ratchet's info prefix, followed by `<pairingId>|<hex transcript hash>`.
pub(crate) const RATCHET_V2_INFO_PREFIX: &str = "nomo-cc-ratchet-v2|";
/// The six-word code's PBKDF2 salt prefix, followed by the pairing id.
const CODE_SALT_PREFIX: &str = "nomo-pair-code-v2|";
/// PBKDF2 rounds for the six-word code: the brute-force cost against a relay holding the known-plaintext
/// `deviceNameEnc` oracle.
const CODE_ROUNDS: u32 = 600_000;

/// HKDF-SHA256 to 32 bytes. An empty `salt` is the zero block, as WebCrypto and CryptoKit treat it.
///
/// # Errors
///
/// Only for an output length HKDF cannot produce (never for 32 bytes).
pub fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[u8]) -> Result<SymmetricKey, CryptoError> {
    let mut okm = zeroize::Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, okm.as_mut())
        .map_err(|_| CryptoError::Length)?;
    Ok(SymmetricKey::from_array(*okm))
}

/// K0, the bootstrap key: HKDF(ikm = qrSecret (16 B) or codeIkm (32 B), salt = phoneNonce, info =
/// `nomo-cc-e2e-v1`). The nonce's length is not checked, as in TypeScript.
///
/// # Errors
///
/// As [`hkdf_sha256`].
pub fn derive_e2e_key(ikm: &[u8], phone_nonce: &[u8]) -> Result<SymmetricKey, CryptoError> {
    hkdf_sha256(ikm, phone_nonce, E2E_INFO)
}

/// `K_lan`: HKDF(ikm = e2eKey, salt = EMPTY, info = `nomo-lan-v1|<pairingId>`). A separate key so a
/// ciphertext lifted off one channel never opens on the other.
///
/// # Errors
///
/// As [`hkdf_sha256`].
pub fn derive_lan_key(
    e2e_key: &SymmetricKey,
    pairing_id: &str,
) -> Result<SymmetricKey, CryptoError> {
    hkdf_sha256(
        e2e_key.expose(),
        &[],
        format!("{LAN_INFO_PREFIX}{pairing_id}").as_bytes(),
    )
}

/// The six-word code's `codeIkm`: PBKDF2-HMAC-SHA256(password = the words joined by `-` (the channel is
/// never part of it), salt = `nomo-pair-code-v2|<pairingId>`, 600,000 rounds, 32 bytes).
///
/// # Errors
///
/// [`CryptoError::Length`] only if HMAC refused the password as a key, which it never does.
pub fn derive_code_ikm(words: &[&str], pairing_id: &str) -> Result<SymmetricKey, CryptoError> {
    let password = zeroize::Zeroizing::new(words.join("-"));
    let salt = format!("{CODE_SALT_PREFIX}{pairing_id}");
    let mut out = zeroize::Zeroizing::new([0u8; 32]);
    pbkdf2::pbkdf2::<hmac::Hmac<Sha256>>(
        password.as_bytes(),
        salt.as_bytes(),
        CODE_ROUNDS,
        out.as_mut(),
    )
    .map_err(|_| CryptoError::Length)?;
    Ok(SymmetricKey::from_array(*out))
}

/// SHA-256 of some bytes.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lowercase hex SHA-256 of a UTF-8 string (`sha256Hex`: the pairing's `pcAuthHash`).
pub fn sha256_hex(text: &str) -> String {
    hex(&sha256(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{bytes_at, rows, str_at};

    fn row(name: &str) -> serde_json::Value {
        rows("m2-crypto.json")
            .into_iter()
            .find(|r| str_at(r, "/name") == name)
            .unwrap_or_default()
    }

    #[test]
    fn hkdf_k0_known_answer() -> Result<(), CryptoError> {
        let r = row("hkdf K0");
        let key = derive_e2e_key(
            &bytes_at(&r, "/input/ikmHex"),
            &bytes_at(&r, "/input/phoneNonceHex"),
        )?;
        assert_eq!(hex(key.expose()), str_at(&r, "/expected/keyHex"));
        Ok(())
    }

    #[test]
    fn lan_key_known_answer() -> Result<(), CryptoError> {
        let r = row("lan key");
        let e2e = SymmetricKey::from_slice(&bytes_at(&r, "/input/e2eKeyHex"))?;
        let key = derive_lan_key(&e2e, str_at(&r, "/input/pairingId"))?;
        assert_eq!(hex(key.expose()), str_at(&r, "/expected/lanKeyHex"));
        Ok(())
    }

    #[test]
    fn code_ikm_and_k0_known_answers() -> Result<(), CryptoError> {
        let r = row("ratchet");
        let words: Vec<&str> = r
            .pointer("/input/words")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(words.len(), 6);
        let ikm = derive_code_ikm(&words, str_at(&r, "/input/pairingId"))?;
        assert_eq!(hex(ikm.expose()), str_at(&r, "/expected/codeIkmHex"));
        let k0 = derive_e2e_key(ikm.expose(), &bytes_at(&r, "/input/phoneNonceHex"))?;
        assert_eq!(hex(k0.expose()), str_at(&r, "/expected/k0Hex"));
        Ok(())
    }

    #[test]
    fn sha256_hex_rows() {
        for r in rows("m2-crypto.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("sha256Hex"))
        {
            assert_eq!(
                sha256_hex(str_at(r, "/input/text")),
                str_at(r, "/expected/hex")
            );
        }
    }
}
