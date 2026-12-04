//! AES-256-GCM blobs, HKDF, PBKDF2, ECDH P-256, base64 flavours (`core/crypto.ts`, `core/pair-code.ts`).
//!
//! Byte-compatible with the TypeScript engine and the phone: same algorithms, same layouts, proven by the
//! known-answer vectors in `spec/vectors/` (plan 5.3). Every key lives in a type that wipes itself on drop
//! and never prints its bytes (RUST-STYLE section 6).

pub mod b64;
pub mod blob;
pub mod kdf;
pub mod kem;
pub mod pairing;

use std::fmt;

use zeroize::Zeroizing;

/// Why a crypto operation failed. Deliberately coarse: a caller never learns more than "it did not open"
/// (no oracle), and nothing secret is ever carried in an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    #[error("crypto: the OS random source failed")]
    Random,
    #[error("crypto: not valid base64")]
    Base64,
    #[error("crypto: wrong length")]
    Length,
    #[error("crypto: authentication failed")]
    Open,
    /// Sealing itself failed (AES-GCM refuses only a plaintext beyond its 64 GiB limit); kept apart from
    /// `Open` so a trace never reads a sealing problem as a tampered blob.
    #[error("crypto: sealing failed")]
    Seal,
    #[error("crypto: malformed key")]
    Key,
    /// A phone that says it supports the post-quantum ratchet (its nonce's capability byte) sent a claim
    /// without the ciphertext the computer asked for: the relay stripped it. Refused, never paired on v1.
    #[error("crypto: a v2-capable claim without its post-quantum half")]
    Downgrade,
}

/// A 32-byte symmetric key: the pairing's durable `e2eKey` (K1), the bootstrap K0, the LAN key, a
/// `codeIkm`. Wiped on drop; `Debug` never shows the bytes; deliberately no `PartialEq` (a comparison of
/// secrets has to be written on purpose, in constant time).
pub struct SymmetricKey(Zeroizing<[u8; 32]>);

impl SymmetricKey {
    pub const LEN: usize = 32;

    /// A key from exactly 32 bytes; any other length is refused.
    ///
    /// # Errors
    ///
    /// [`CryptoError::Length`] for anything but 32 bytes.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, CryptoError> {
        let array: [u8; 32] = bytes.try_into().map_err(|_| CryptoError::Length)?;
        Ok(Self(Zeroizing::new(array)))
    }

    pub(crate) fn from_array(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// The raw bytes, for the one place that needs them (a cipher, a KDF, the config writer).
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for SymmetricKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SymmetricKey(<redacted>)")
    }
}

/// `N` bytes from the OS random source (`crypto.getRandomValues`).
///
/// # Errors
///
/// [`CryptoError::Random`] when the OS random source fails.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut out = [0u8; N];
    getrandom::getrandom(&mut out).map_err(|_| CryptoError::Random)?;
    Ok(out)
}

/// Lowercase hex, as the TypeScript engine prints digests and ids.
pub fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Hex text to bytes (either case); `None` for odd length or a non-hex character.
pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.as_bytes()
        .chunks(2)
        .map(|pair| {
            let digit = |c: u8| char::from(c).to_digit(16);
            let (hi, lo) = (digit(*pair.first()?)?, digit(*pair.get(1)?)?);
            u8::try_from(hi * 16 + lo).ok()
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod vectors {
    //! Loads the golden vector files the TypeScript engine generated (`spec/vectors/*.json`).
    use std::path::PathBuf;

    pub fn path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../spec/vectors")
            .join(name)
    }

    /// The parsed file. A missing or unparseable file is a test failure with the path in the message.
    pub fn load(name: &str) -> serde_json::Value {
        let p = path(name);
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    /// One entry of the cross-platform vectors the phone also asserts (`spec/fixtures/cc-e2e-test-vectors.json`).
    pub fn cross_platform(key: &str) -> serde_json::Value {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../spec/fixtures/cc-e2e-test-vectors.json");
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let all: serde_json::Value =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        all.get(key)
            .cloned()
            .unwrap_or_else(|| panic!("no {key} in {}", p.display()))
    }

    /// The `rows` array of a `{family, rows:[{name,input,expected}]}` file, never empty.
    pub fn rows(name: &str) -> Vec<serde_json::Value> {
        let rows = load(name)
            .get("rows")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(!rows.is_empty(), "no rows in spec/vectors/{name}");
        rows
    }

    pub fn str_at<'a>(v: &'a serde_json::Value, pointer: &str) -> &'a str {
        v.pointer(pointer)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_else(|| panic!("vector field {pointer} missing in {v}"))
    }

    pub fn bytes_at(v: &serde_json::Value, pointer: &str) -> Vec<u8> {
        super::from_hex(str_at(v, pointer))
            .unwrap_or_else(|| panic!("vector field {pointer} is not hex"))
    }

    /// The hold families' text specs (the generator's `expand`, removed with it in M13), anywhere in an input:
    /// `{"$rep":s,"n":k}` = s repeated k times; `{"$lines":p,"from":a,"to":b,"suffix"?:x}` = p+i+x+"\n"
    /// for i in a..b; `{"$cat":[…]}` = the parts joined.
    pub fn expand(v: &serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match v {
            Value::Array(items) => Value::Array(items.iter().map(expand).collect()),
            Value::Object(o) => {
                if let Some(s) = o.get("$rep") {
                    let n = usize::try_from(o["n"].as_u64().unwrap()).unwrap();
                    return Value::String(s.as_str().unwrap().repeat(n));
                }
                if let Some(p) = o.get("$lines") {
                    let p = p.as_str().unwrap();
                    let suffix = o.get("suffix").and_then(Value::as_str).unwrap_or("");
                    let text = (o["from"].as_u64().unwrap()..o["to"].as_u64().unwrap()).fold(
                        String::new(),
                        |mut s, i| {
                            use std::fmt::Write as _;
                            let _ = writeln!(s, "{p}{i}{suffix}");
                            s
                        },
                    );
                    return Value::String(text);
                }
                if let Some(parts) = o.get("$cat") {
                    let text: String = parts
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|p| expand(p).as_str().unwrap().to_owned())
                        .collect();
                    return Value::String(text);
                }
                Value::Object(o.iter().map(|(k, x)| (k.clone(), expand(x))).collect())
            }
            _ => v.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealing_failure_is_not_reported_as_tampering() {
        assert_ne!(CryptoError::Seal, CryptoError::Open);
        assert_ne!(CryptoError::Seal.to_string(), CryptoError::Open.to_string());
    }

    #[test]
    fn hex_round_trip_and_key_redaction() {
        assert_eq!(hex(&[0, 0xab, 0xff]), "00abff");
        assert_eq!(from_hex("00ABff"), Some(vec![0, 0xab, 0xff]));
        assert_eq!(from_hex("0g"), None);
        assert_eq!(from_hex("abc"), None);
        let key = SymmetricKey::from_array([7; 32]);
        assert_eq!(format!("{key:?}"), "SymmetricKey(<redacted>)");
        assert!(SymmetricKey::from_slice(&[1; 31]).is_err());
    }
}
