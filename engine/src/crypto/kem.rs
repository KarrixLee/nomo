//! ML-KEM-768 (FIPS 203) for the hybrid post-quantum pairing ratchet (pairing v4, NOM-243): the computer
//! makes a key pair at `/pair/start`, the phone encapsulates to the public half, and `pair wait` or the
//! helper decapsulates the phone's ciphertext later, possibly in another process. aws-lc-rs does the
//! maths (constant time, implicit rejection); this module only fixes the sizes and wipes the secrets.
//!
//! The persisted secret is the 2400-byte FIPS 203 decapsulation key (Algorithm 16: `dk_pke ‖ ek ‖ H(ek) ‖
//! z`), what aws-lc-rs serialises and restores; the encapsulation key is a slice of it, so nothing else
//! has to be stored.

use aws_lc_rs::kem::{Ciphertext, DecapsulationKey, ML_KEM_768};
use zeroize::Zeroizing;

use super::CryptoError;

/// The raw ML-KEM-768 encapsulation key, the `pcKemEk` the relay forwards to the phone.
pub const EK_LEN: usize = 1184;
/// The raw ML-KEM-768 ciphertext, the phone's `phoneKemCt`.
pub const CT_LEN: usize = 1088;
/// The FIPS 203 decapsulation key, persisted 0600 as `pcKemDkB64` while the pairing is pending.
pub const DK_LEN: usize = 2400;
/// Where the encapsulation key sits inside the decapsulation key (after `dk_pke`, 384 · k = 1152 bytes).
const EK_OFFSET: usize = 1152;

/// A fresh ML-KEM-768 key pair for one pairing attempt.
pub struct KemKeyPair {
    /// The decapsulation key, to persist 0600. Wiped on drop.
    pub dk: Zeroizing<Vec<u8>>,
    /// The encapsulation key, sent in `/pair/start`.
    pub ek: [u8; EK_LEN],
}

impl std::fmt::Debug for KemKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KemKeyPair")
            .field("dk", &"<redacted>")
            .field("ek_len", &self.ek.len())
            .finish()
    }
}

impl KemKeyPair {
    /// A key pair from the OS random source (inside AWS-LC).
    ///
    /// # Errors
    ///
    /// [`CryptoError::Key`] when AWS-LC fails to generate or serialise it.
    pub fn generate() -> Result<Self, CryptoError> {
        let key = DecapsulationKey::generate(&ML_KEM_768).map_err(|_| CryptoError::Key)?;
        let dk = Zeroizing::new(
            key.key_bytes()
                .map_err(|_| CryptoError::Key)?
                .as_ref()
                .to_vec(),
        );
        let ek = encapsulation_key(&dk)?;
        Ok(Self { dk, ek })
    }
}

/// The encapsulation key inside a stored decapsulation key. A key of the wrong size is refused.
///
/// # Errors
///
/// [`CryptoError::Key`] for anything but a 2400-byte key.
pub fn encapsulation_key(dk: &[u8]) -> Result<[u8; EK_LEN], CryptoError> {
    if dk.len() != DK_LEN {
        return Err(CryptoError::Key);
    }
    dk.get(EK_OFFSET..EK_OFFSET + EK_LEN)
        .and_then(|ek| ek.try_into().ok())
        .ok_or(CryptoError::Key)
}

/// The 32-byte shared secret for the phone's ciphertext. A tampered ciphertext of the right size does
/// NOT fail here (implicit rejection gives an unrelated secret): the key confirmation after the KDF is
/// what catches it.
///
/// # Errors
///
/// [`CryptoError::Key`] for a decapsulation key or ciphertext of the wrong size.
pub fn decapsulate(dk: &[u8], ct: &[u8]) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    if dk.len() != DK_LEN || ct.len() != CT_LEN {
        return Err(CryptoError::Key);
    }
    let key = DecapsulationKey::new(&ML_KEM_768, dk).map_err(|_| CryptoError::Key)?;
    let ss = key
        .decapsulate(Ciphertext::from(ct))
        .map_err(|_| CryptoError::Key)?;
    let out: [u8; 32] = ss.as_ref().try_into().map_err(|_| CryptoError::Key)?;
    Ok(Zeroizing::new(out))
}

/// The phone's half, for tests only (the engine never encapsulates): `(ciphertext, shared secret)`.
///
/// # Panics
///
/// On a malformed `ek` (a test bug).
#[cfg(test)]
pub fn encapsulate(ek: &[u8]) -> (Vec<u8>, [u8; 32]) {
    let key = aws_lc_rs::kem::EncapsulationKey::new(&ML_KEM_768, ek).expect("a valid ek");
    let (ct, ss) = key.encapsulate().expect("encapsulate");
    (
        ct.as_ref().to_vec(),
        ss.as_ref().try_into().expect("32 bytes"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::hex;

    #[test]
    fn a_stored_key_decapsulates_what_was_encapsulated_to_it() -> Result<(), CryptoError> {
        let pair = KemKeyPair::generate()?;
        assert_eq!(pair.dk.len(), DK_LEN);
        let (ct, ss) = encapsulate(&pair.ek);
        assert_eq!(ct.len(), CT_LEN);
        // Restored from its bytes, as a later process does.
        assert_eq!(decapsulate(&pair.dk, &ct)?.as_ref(), &ss);
        assert!(format!("{pair:?}").contains("<redacted>"));
        Ok(())
    }

    #[test]
    fn a_tampered_ciphertext_decapsulates_to_another_secret_without_an_error()
    -> Result<(), CryptoError> {
        let pair = KemKeyPair::generate()?;
        let (mut ct, ss) = encapsulate(&pair.ek);
        ct[0] ^= 1;
        assert_ne!(decapsulate(&pair.dk, &ct)?.as_ref(), &ss);
        Ok(())
    }

    #[test]
    fn wrong_sizes_are_refused() -> Result<(), CryptoError> {
        let pair = KemKeyPair::generate()?;
        let (ct, _) = encapsulate(&pair.ek);
        assert_eq!(
            decapsulate(&pair.dk, &ct[1..]).map(|_| ()),
            Err(CryptoError::Key)
        );
        assert_eq!(
            decapsulate(&pair.dk[1..], &ct).map(|_| ()),
            Err(CryptoError::Key)
        );
        assert_eq!(
            encapsulation_key(&pair.dk[..DK_LEN - 1]).map(|_| ()),
            Err(CryptoError::Key)
        );
        Ok(())
    }

    /// The `ratchetV2` vector's FIPS 203 decapsulation key (from the `RustCrypto` `ml-kem` crate, checked in
    /// CryptoKit and `BoringSSL`) holds its encapsulation key and decapsulates its ciphertext in AWS-LC.
    #[test]
    fn the_cross_platform_vector_decapsulates_in_aws_lc() -> Result<(), CryptoError> {
        let v = crate::crypto::vectors::cross_platform("ratchetV2");
        let dk = crate::crypto::from_hex(v["mlkemDkExpandedHex"].as_str().unwrap_or_default())
            .unwrap_or_default();
        let ct = crate::crypto::from_hex(v["mlkemCtHex"].as_str().unwrap_or_default())
            .unwrap_or_default();
        assert_eq!(
            hex(&encapsulation_key(&dk)?),
            v["mlkemEkHex"].as_str().unwrap_or_default()
        );
        assert_eq!(
            hex(decapsulate(&dk, &ct)?.as_ref()),
            v["mlkemSsHex"].as_str().unwrap_or_default()
        );
        Ok(())
    }
}
