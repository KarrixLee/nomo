//! AES-256-GCM sealed blobs: 12-byte random IV, 16-byte tag, no AAD; wire form is standard padded base64
//! of `iv ‖ ciphertext ‖ tag` (`crypto.ts` `encryptBlob`, `decryptBlob`). One envelope for everything
//! the phone opens: session blobs, the LAN hint and outer seal, full text, the activity summary.

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};

use super::{CryptoError, SymmetricKey, b64, random_bytes};

const IV_LEN: usize = 12;
const TAG_LEN: usize = 16;

/// Seal `plaintext` (the exact UTF-8 JSON text) under `key` with a fresh random IV.
///
/// # Errors
///
/// [`CryptoError::Random`] when the OS random source fails (nothing is sealed with a guessable IV).
pub fn seal(key: &SymmetricKey, plaintext: &[u8]) -> Result<String, CryptoError> {
    seal_with_iv(key, plaintext, &random_bytes::<IV_LEN>()?)
}

/// The seal with a chosen IV. Private on purpose: reusing an IV under one key breaks GCM, so only the
/// random-IV [`seal`] and the known-answer tests may reach it.
fn seal_with_iv(
    key: &SymmetricKey,
    plaintext: &[u8],
    iv: &[u8; IV_LEN],
) -> Result<String, CryptoError> {
    let cipher = Aes256Gcm::new_from_slice(key.expose()).map_err(|_| CryptoError::Key)?;
    let sealed = cipher
        .encrypt(&Nonce::from(*iv), plaintext)
        .map_err(|_| CryptoError::Seal)?;
    let mut combined = Vec::with_capacity(IV_LEN + sealed.len());
    combined.extend_from_slice(iv);
    combined.extend_from_slice(&sealed);
    Ok(b64::encode_std(&combined))
}

/// Open a blob: forgiving base64 (as `atob`), IV = first 12 bytes, the rest is ciphertext ‖ tag. A wrong
/// key, a tampered byte or a short input all fail the same way. Returns the plaintext bytes; callers
/// decode them as UTF-8 with replacement characters, as `TextDecoder` did.
///
/// # Errors
///
/// [`CryptoError::Base64`] for bad base64, [`CryptoError::Open`] for a short, tampered or wrong-key blob.
pub fn open(key: &SymmetricKey, blob: &str) -> Result<Vec<u8>, CryptoError> {
    let combined = b64::decode_forgiving(blob)?;
    if combined.len() < IV_LEN + TAG_LEN {
        return Err(CryptoError::Open);
    }
    let (iv, sealed) = combined.split_at(IV_LEN);
    let iv: [u8; IV_LEN] = iv.try_into().map_err(|_| CryptoError::Open)?;
    let cipher = Aes256Gcm::new_from_slice(key.expose()).map_err(|_| CryptoError::Key)?;
    cipher
        .decrypt(&Nonce::from(iv), sealed)
        .map_err(|_| CryptoError::Open)
}

/// The exact base64 length of a sealed blob for a plaintext of `plaintext_bytes` UTF-8 bytes
/// (`sealedBlobChars`): what the fit-to-frame arithmetic measures against the worker's ceiling.
pub const fn sealed_blob_chars(plaintext_bytes: usize) -> usize {
    (IV_LEN + plaintext_bytes + TAG_LEN).div_ceil(3) * 4
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::to_js_json;
    use crate::crypto::vectors::{bytes_at, rows, str_at};

    fn key_of(row: &serde_json::Value, pointer: &str) -> SymmetricKey {
        SymmetricKey::from_slice(&bytes_at(row, pointer))
            .unwrap_or_else(|_| SymmetricKey::from_array([0; 32]))
    }

    /// spec/vectors/blob-seal.json: the TypeScript seal with a fixed IV, byte for byte, including the
    /// JSON text (key order, raw non-ASCII and `/`, integers without `.0`). The usage blob's shared vectors
    /// (spec/vectors/usage-blob.json, NOM-309: the app's tests read them too) are the same family.
    #[test]
    fn blob_seal_vectors() {
        for row in rows("blob-seal.json")
            .into_iter()
            .chain(rows("usage-blob.json"))
        {
            let name = str_at(&row, "/name");
            let key = key_of(&row, "/input/keyHex");
            let iv: [u8; 12] = bytes_at(&row, "/input/ivHex").try_into().unwrap_or([0; 12]);
            let text = to_js_json(
                row.pointer("/input/plaintext")
                    .unwrap_or(&serde_json::Value::Null),
            )
            .unwrap_or_default();
            assert_eq!(
                text,
                str_at(&row, "/expected/plaintextText"),
                "{name}: JSON text"
            );
            assert_eq!(
                seal_with_iv(&key, text.as_bytes(), &iv),
                Ok(str_at(&row, "/expected/blob").to_owned()),
                "{name}"
            );
            assert_eq!(
                open(&key, str_at(&row, "/expected/blob")),
                Ok(text.into_bytes()),
                "{name}: open"
            );
        }
    }

    /// The cross-platform GCM known answers (`cc-e2e-test-vectors.json`, carried in m2-crypto.json).
    #[test]
    fn gcm_known_answers_open() {
        for row in rows("m2-crypto.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("gcm "))
        {
            let key = key_of(row, "/input/keyHex");
            let opened = open(&key, str_at(row, "/input/blobB64")).unwrap_or_default();
            assert_eq!(
                String::from_utf8_lossy(&opened),
                str_at(row, "/expected/plaintextText"),
                "{}",
                str_at(row, "/name")
            );
        }
    }

    #[test]
    fn tamper_wrong_key_and_short_input_fail_alike() -> Result<(), CryptoError> {
        let key = SymmetricKey::from_array([9; 32]);
        let blob = seal(&key, b"{\"a\":1}")?;
        assert_eq!(open(&key, &blob)?, b"{\"a\":1}");
        let mut bytes = b64::decode_forgiving(&blob)?;
        if let Some(b) = bytes.get_mut(14) {
            *b ^= 1;
        }
        assert_eq!(open(&key, &b64::encode_std(&bytes)), Err(CryptoError::Open));
        assert_eq!(
            open(&SymmetricKey::from_array([8; 32]), &blob),
            Err(CryptoError::Open)
        );
        assert_eq!(open(&key, "AAAA"), Err(CryptoError::Open));
        assert_ne!(
            seal(&key, b"x")?,
            seal(&key, b"x")?,
            "every seal draws a fresh IV"
        );
        Ok(())
    }

    #[test]
    fn sealed_length_arithmetic() {
        assert_eq!(sealed_blob_chars(0), 40);
        assert_eq!(sealed_blob_chars(2), 40);
        assert_eq!(sealed_blob_chars(3), 44);
        let key = SymmetricKey::from_array([1; 32]);
        for n in [0usize, 1, 2, 3, 100, 2000] {
            assert_eq!(
                seal(&key, &vec![b'a'; n]).map(|b| b.len()),
                Ok(sealed_blob_chars(n))
            );
        }
    }
}
