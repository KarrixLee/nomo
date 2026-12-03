//! ECDH P-256 pairing keys, the ratchet to the durable key, and the device-name tamper gate (`crypto.ts`
//! `generateEphemeralKeyPair`, `deriveRatchetKey`; `shared.ts` `decryptDeviceName`).
//!
//! The pending pairing stores our ephemeral private key on disk as WebCrypto PKCS#8 (`pcEphPrivB64`), and
//! a pairing started by one engine may be completed by the other (plan 5.5), so both the import and the
//! export are PKCS#8 DER with the public key embedded, byte-shaped as WebCrypto writes it.

use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use p256::{PublicKey, SecretKey};
use zeroize::Zeroizing;

use super::kdf::{RATCHET_INFO_PREFIX, RATCHET_V2_INFO_PREFIX, hkdf_sha256, sha256};
use super::{CryptoError, SymmetricKey, blob, kem, random_bytes};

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
    shared_x_with(&own, other_public_sec1)
}

/// [`shared_x`] for an already parsed key (parsing PKCS#8 checks the embedded public key, a scalar
/// multiplication, so the hybrid ratchet parses once).
fn shared_x_with(
    own: &SecretKey,
    other_public_sec1: &[u8],
) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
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

/// The hybrid ratchet (pairing v4, NOM-243): `K1 = HKDF(ikm = Z ‖ ss, salt = K0, info =
/// "nomo-cc-ratchet-v2|" + pairingId + "|" + hex(SHA-256(pcEphPub ‖ phoneEphPub ‖ ek ‖ ct)))`, with `Z`
/// the P-256 ECDH secret and `ss` the ML-KEM-768 secret decapsulated from the phone's ciphertext with our
/// stored key. K1 stays secret while EITHER Z or ss does (and K0 still authenticates both). Hashing the
/// four public values into `info` binds them, as NIST SP 800-227 4.6.2 asks of a hybrid KDF. All four are
/// fixed length, so no length prefixes.
///
/// A tampered ciphertext does not fail here (ML-KEM's implicit rejection): it gives another K1, which the
/// device-name gate then refuses.
///
/// # Errors
///
/// [`CryptoError::Key`] for a malformed private key, a phone key that is not an uncompressed point on the
/// curve, or a decapsulation key or ciphertext of the wrong size.
pub fn derive_ratchet_key_v2(
    own_private_pkcs8: &[u8],
    other_public_sec1: &[u8],
    own_kem_dk: &[u8],
    phone_kem_ct: &[u8],
    k0: &SymmetricKey,
    pairing_id: &str,
) -> Result<SymmetricKey, CryptoError> {
    let own = SecretKey::from_pkcs8_der(own_private_pkcs8).map_err(|_| CryptoError::Key)?;
    let z = shared_x_with(&own, other_public_sec1)?;
    let ss = kem::decapsulate(own_kem_dk, phone_kem_ct)?;
    let own_public = uncompressed(&own.public_key())?;
    let ek = kem::encapsulation_key(own_kem_dk)?;
    let mut transcript = Vec::with_capacity(2 * PUBLIC_KEY_LEN + kem::EK_LEN + kem::CT_LEN);
    for part in [&own_public[..], other_public_sec1, &ek, phone_kem_ct] {
        transcript.extend_from_slice(part);
    }
    let info = format!(
        "{RATCHET_V2_INFO_PREFIX}{pairing_id}|{}",
        super::hex(&sha256(&transcript))
    );
    let mut ikm = Zeroizing::new([0u8; 64]);
    let (z_half, ss_half) = ikm.split_at_mut(32);
    z_half.copy_from_slice(z.as_ref());
    ss_half.copy_from_slice(ss.as_ref());
    hkdf_sha256(ikm.as_ref(), k0.expose(), info.as_bytes())
}

/// The PHONE's half of the hybrid ratchet, for tests only (the engine is never the phone): encapsulate to
/// the computer's `ek`, then the same KDF from the other side. Returns `(ciphertext, K1)`.
///
/// # Panics
///
/// On malformed keys (a test bug).
#[cfg(test)]
pub(crate) fn phone_side_v2(
    phone_private_pkcs8: &[u8],
    pc_public_sec1: &[u8],
    pc_kem_ek: &[u8],
    k0: &SymmetricKey,
    pairing_id: &str,
) -> (Vec<u8>, SymmetricKey) {
    let z = shared_x(phone_private_pkcs8, pc_public_sec1).expect("phone ECDH");
    let phone_public = uncompressed(
        &SecretKey::from_pkcs8_der(phone_private_pkcs8)
            .expect("phone key")
            .public_key(),
    )
    .expect("phone public");
    let (ct, ss) = kem::encapsulate(pc_kem_ek);
    let transcript = [pc_public_sec1, &phone_public[..], pc_kem_ek, &ct].concat();
    let info = format!(
        "nomo-cc-ratchet-v2|{pairing_id}|{}",
        super::hex(&sha256(&transcript))
    );
    let ikm = [&z[..], &ss].concat();
    (
        ct,
        hkdf_sha256(&ikm, k0.expose(), info.as_bytes()).expect("hkdf"),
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

    /// `ratchetV2` in the cross-platform vectors (what the phone asserts too): the hybrid K1, and the
    /// phone's device name opens under it and not under the same claim's v1 key.
    #[test]
    fn hybrid_ratchet_vector() -> Result<(), CryptoError> {
        let v = crate::crypto::vectors::cross_platform("ratchetV2");
        let pc_private = b64::decode_forgiving(str_at(&v, "/dPC_pkcs8"))?;
        let k0 = SymmetricKey::from_slice(&bytes_at(&v, "/k0Hex"))?;
        let k1 = derive_ratchet_key_v2(
            &pc_private,
            &bytes_at(&v, "/qphHex"),
            &bytes_at(&v, "/mlkemDkExpandedHex"),
            &bytes_at(&v, "/mlkemCtHex"),
            &k0,
            str_at(&v, "/pairingId"),
        )?;
        assert_eq!(hex(k1.expose()), str_at(&v, "/k1Hex"));
        assert_eq!(
            decrypt_device_name(&k1, str_at(&v, "/deviceNameEnc"))?,
            str_at(&v, "/deviceName")
        );
        let v1 = derive_ratchet_key(
            &pc_private,
            &bytes_at(&v, "/qphHex"),
            &k0,
            str_at(&v, "/pairingId"),
        )?;
        assert_eq!(hex(v1.expose()), str_at(&v, "/k1V1Hex"));
        assert_eq!(
            decrypt_device_name(&v1, str_at(&v, "/deviceNameEnc")),
            Err(CryptoError::Open)
        );
        Ok(())
    }

    #[test]
    fn hybrid_ratchet_round_trip_and_size_checks() -> Result<(), CryptoError> {
        let pc = EphemeralKeyPair::generate()?;
        let phone = EphemeralKeyPair::generate()?;
        let kem_pair = kem::KemKeyPair::generate()?;
        let k0 = SymmetricKey::from_array([5; 32]);
        let (ct, phone_k1) = phone_side_v2(
            &phone.private_pkcs8,
            &pc.public_sec1,
            &kem_pair.ek,
            &k0,
            "p",
        );
        let a = derive_ratchet_key_v2(
            &pc.private_pkcs8,
            &phone.public_sec1,
            &kem_pair.dk,
            &ct,
            &k0,
            "p",
        )?;
        assert_eq!(a.expose(), phone_k1.expose(), "both sides derive one K1");
        let v1 = derive_ratchet_key(&pc.private_pkcs8, &phone.public_sec1, &k0, "p")?;
        assert_ne!(a.expose(), v1.expose());
        assert_eq!(
            derive_ratchet_key_v2(
                &pc.private_pkcs8,
                &phone.public_sec1,
                &kem_pair.dk,
                &ct[1..],
                &k0,
                "p"
            )
            .map(|_| ()),
            Err(CryptoError::Key)
        );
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
