//! ECDH P-256 pairing keys, the ratchet to the durable key, and the device-name tamper gate (`crypto.ts`
//! `generateEphemeralKeyPair`, `deriveRatchetKey`; `shared.ts` `decryptDeviceName`).
//!
//! The pending pairing stores our ephemeral private key on disk as WebCrypto PKCS#8 (`pcEphPrivB64`), and
//! a pairing started by one engine may be completed by the other (plan 5.5), so both the import and the
//! export are PKCS#8 DER with the public key embedded, byte-shaped as WebCrypto writes it.

use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use p256::{PublicKey, SecretKey};
use zeroize::Zeroizing;

use super::kdf::{RATCHET_INFO_PREFIX, hkdf_sha256};
use super::{CryptoError, SymmetricKey, blob, random_bytes};

/// An uncompressed SEC1 P-256 public key: `0x04 ‖ X ‖ Y`, the shape the server checks and the phone sends.
pub const PUBLIC_KEY_LEN: usize = 65;

/// A freshly generated ephemeral key pair for one pairing attempt.
pub struct EphemeralKeyPair {
    /// PKCS#8 DER of the private key, to persist 0600 as `pcEphPrivB64`. Wiped on drop.
    pub private_pkcs8: Zeroizing<Vec<u8>>,
    /// The public half, published in the QR `e=` parameter and `/pair/start`.
    pub public_sec1: [u8; PUBLIC_KEY_LEN],
}

impl std::fmt::Debug for EphemeralKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EphemeralKeyPair")
            .field("private_pkcs8", &"<redacted>")
            .field("public_sec1", &super::hex(&self.public_sec1))
            .finish()
    }
}

impl EphemeralKeyPair {
    /// A uniform random P-256 key: 32 OS-random bytes, redrawn in the (astronomically rare) case they are
    /// zero or not below the curve order.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Random`] when the OS random source fails, [`CryptoError::Key`] if encoding fails.
    pub fn generate() -> Result<Self, CryptoError> {
        let secret = loop {
            let candidate = Zeroizing::new(random_bytes::<32>()?);
            if let Ok(secret) = SecretKey::from_slice(candidate.as_ref()) {
                break secret;
            }
        };
        let private_pkcs8 = Zeroizing::new(
            secret
                .to_pkcs8_der()
                .map_err(|_| CryptoError::Key)?
                .as_bytes()
                .to_vec(),
        );
        let public_sec1 = uncompressed(&secret.public_key())?;
        Ok(Self {
            private_pkcs8,
            public_sec1,
        })
    }
}

fn uncompressed(public: &PublicKey) -> Result<[u8; PUBLIC_KEY_LEN], CryptoError> {
    let bytes = public.to_sec1_bytes();
    bytes.as_ref().try_into().map_err(|_| CryptoError::Key)
}

/// The raw ECDH shared secret: the 32-byte X coordinate of `own · other` (WebCrypto `deriveBits(256)`).
/// `other` must be an uncompressed SEC1 point on the curve; anything else is a malformed (tampered) key.
fn shared_x(
    own_private_pkcs8: &[u8],
    other_public_sec1: &[u8],
) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let own = SecretKey::from_pkcs8_der(own_private_pkcs8).map_err(|_| CryptoError::Key)?;
    if other_public_sec1.len() != PUBLIC_KEY_LEN || other_public_sec1.first() != Some(&0x04) {
        return Err(CryptoError::Key);
    }
    let other = PublicKey::from_sec1_bytes(other_public_sec1).map_err(|_| CryptoError::Key)?;
    let shared = p256::ecdh::diffie_hellman(own.to_nonzero_scalar(), other.as_affine());
    let x: [u8; 32] = shared
        .raw_secret_bytes()
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::Key)?;
    Ok(Zeroizing::new(x))
}

/// The ratchet to the durable key: `K1 = HKDF(ikm = Z, salt = K0, info = "nomo-cc-ratchet-v1|" +
/// pairingId)` with `Z = ECDH(own, other)`. K0 as the salt is what stops a relay that swapped the public
/// keys: it cannot know K0, so its K1 opens nothing.
///
/// # Errors
///
/// [`CryptoError::Key`] for a malformed private key or a public key that is not an uncompressed point on the curve (treated as a tampered claim).
pub fn derive_ratchet_key(
    own_private_pkcs8: &[u8],
    other_public_sec1: &[u8],
    k0: &SymmetricKey,
    pairing_id: &str,
) -> Result<SymmetricKey, CryptoError> {
    let z = shared_x(own_private_pkcs8, other_public_sec1)?;
    hkdf_sha256(
        z.as_ref(),
        k0.expose(),
        format!("{RATCHET_INFO_PREFIX}{pairing_id}").as_bytes(),
    )
}

/// Open the phone's `deviceNameEnc` under K1. Doubles as the pairing's tamper gate: a wrong key fails
/// here and nothing is persisted. The plaintext should be a JSON string; if it is not (or is empty), the
/// trimmed raw text is the name, and an empty one reads as "your phone".
///
/// # Errors
///
/// As [`blob::open`]: a wrong key (a manipulated QR or nonce) fails here.
pub fn decrypt_device_name(
    key: &SymmetricKey,
    device_name_enc: &str,
) -> Result<String, CryptoError> {
    let plain = blob::open(key, device_name_enc)?;
    let text = String::from_utf8_lossy(&plain);
    if let Ok(name) = serde_json::from_str::<String>(&text)
        && !name.is_empty()
    {
        return Ok(name);
    }
    let raw = crate::base::jsstr::js_trim(&text);
    Ok(if raw.is_empty() {
        "your phone".to_owned()
    } else {
        raw.to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::b64;
    use crate::crypto::hex;
    use crate::crypto::vectors::{bytes_at, rows, str_at};

    fn ratchet() -> serde_json::Value {
        rows("m2-crypto.json")
            .into_iter()
            .find(|r| str_at(r, "/name") == "ratchet")
            .unwrap_or_default()
    }

    #[test]
    fn webcrypto_pkcs8_keys_import_and_both_sides_agree() -> Result<(), CryptoError> {
        let r = ratchet();
        let pc_private = b64::decode_forgiving(str_at(&r, "/input/dPC_pkcs8"))?;
        let phone_private = b64::decode_forgiving(str_at(&r, "/input/dPh_pkcs8"))?;
        let pc_public = bytes_at(&r, "/input/qpcHex");
        let phone_public = bytes_at(&r, "/input/qphHex");
        let z = shared_x(&pc_private, &phone_public)?;
        assert_eq!(hex(z.as_ref()), str_at(&r, "/expected/zHex"));
        assert_eq!(
            hex(shared_x(&phone_private, &pc_public)?.as_ref()),
            str_at(&r, "/expected/zHex"),
            "symmetric"
        );
        let k0 = SymmetricKey::from_slice(&bytes_at(&r, "/expected/k0Hex"))?;
        let k1 = derive_ratchet_key(
            &pc_private,
            &phone_public,
            &k0,
            str_at(&r, "/input/pairingId"),
        )?;
        assert_eq!(hex(k1.expose()), str_at(&r, "/expected/k1Hex"));
        // Our public key from the WebCrypto private key equals the vector's.
        let own = SecretKey::from_pkcs8_der(&pc_private).map_err(|_| CryptoError::Key)?;
        assert_eq!(uncompressed(&own.public_key())?.to_vec(), pc_public);
        Ok(())
    }

    /// A WebCrypto PKCS#8 key re-encodes to the exact same bytes: what Rust writes into a pending
    /// config is byte-for-byte what TypeScript would have written for that key.
    #[test]
    fn webcrypto_pkcs8_round_trips_exactly() -> Result<(), CryptoError> {
        let r = ratchet();
        for field in ["/input/dPC_pkcs8", "/input/dPh_pkcs8"] {
            let der = b64::decode_forgiving(str_at(&r, field))?;
            let key = SecretKey::from_pkcs8_der(&der).map_err(|_| CryptoError::Key)?;
            let again = key.to_pkcs8_der().map_err(|_| CryptoError::Key)?;
            assert_eq!(again.as_bytes(), &der[..], "{field}");
        }
        Ok(())
    }

    #[test]
    fn generated_keys_have_the_webcrypto_shape() -> Result<(), CryptoError> {
        let pair = EphemeralKeyPair::generate()?;
        assert_eq!(pair.public_sec1[0], 0x04);
        // WebCrypto's PKCS#8 for P-256: 138 bytes, no curve parameters inside the ECPrivateKey (they are
        // in the AlgorithmIdentifier), public key embedded. Base64 always starts "MIGHAgEAMBMG".
        assert_eq!(pair.private_pkcs8.len(), 138);
        assert!(
            b64::encode_std(&pair.private_pkcs8)
                .starts_with("MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg")
        );
        let r = ratchet();
        let pc_private = b64::decode_forgiving(str_at(&r, "/input/dPC_pkcs8"))?;
        assert_eq!(
            &pc_private[..36],
            &pair.private_pkcs8[..36],
            "same DER prefix as the WebCrypto vector"
        );
        let other = EphemeralKeyPair::generate()?;
        let k0 = SymmetricKey::from_array([5; 32]);
        let a = derive_ratchet_key(&pair.private_pkcs8, &other.public_sec1, &k0, "p")?;
        let b = derive_ratchet_key(&other.private_pkcs8, &pair.public_sec1, &k0, "p")?;
        assert_eq!(a.expose(), b.expose());
        assert!(format!("{pair:?}").contains("<redacted>"));
        Ok(())
    }

    #[test]
    fn malformed_public_keys_are_refused() -> Result<(), CryptoError> {
        let pair = EphemeralKeyPair::generate()?;
        let k0 = SymmetricKey::from_array([5; 32]);
        let mut off_curve = pair.public_sec1;
        off_curve[64] ^= 1;
        for bad in [&off_curve[..], &pair.public_sec1[..33], &[0u8; 65][..]] {
            assert_eq!(
                derive_ratchet_key(&pair.private_pkcs8, bad, &k0, "p").map(|_| ()),
                Err(CryptoError::Key)
            );
        }
        Ok(())
    }

    #[test]
    fn device_name_vectors() -> Result<(), CryptoError> {
        for r in rows("m2-crypto.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("deviceName"))
        {
            let key = SymmetricKey::from_slice(&bytes_at(r, "/input/keyHex"))?;
            assert_eq!(
                decrypt_device_name(&key, str_at(r, "/input/blob"))?,
                str_at(r, "/expected/name"),
                "{}",
                str_at(r, "/name")
            );
        }
        let wrong = SymmetricKey::from_array([0; 32]);
        let any = rows("m2-crypto.json")
            .into_iter()
            .find(|r| str_at(r, "/name").starts_with("deviceName"))
            .unwrap_or_default();
        assert_eq!(
            decrypt_device_name(&wrong, str_at(&any, "/input/blob")),
            Err(CryptoError::Open)
        );
        Ok(())
    }
}
