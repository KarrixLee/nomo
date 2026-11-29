//! Base64 flavours per field, and JavaScript's `atob` leniency (`crypto.ts` `bytesToBase64`, `b64url`,
//! `fromB64url`, `base64ToBytes`).
//!
//! Encoders differ by field and the difference is a contract (facts, "Byte-compat risk list" 2): sealed
//! blobs, hints and `deviceNameEnc` are STANDARD PADDED base64 (the phone's strict decoder refuses
//! anything else); everything in `config.json` and the QR is URL-safe UNPADDED. Decoding is lenient where
//! TypeScript's was (`atob` follows WHATWG "forgiving-base64"), so a file or blob TypeScript accepted is
//! accepted here too.

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

use zeroize::Zeroizing;

use super::CryptoError;

/// Standard alphabet, padded on encode.
const STANDARD: GeneralPurpose =
    GeneralPurpose::new(&alphabet::STANDARD, GeneralPurposeConfig::new());

/// URL-safe alphabet, no padding on encode.
const URL_SAFE_NO_PAD: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new().with_encode_padding(false),
);

/// The decoder behind the forgiving rules: input arrives already stripped of whitespace and `=`, and the
/// unused low bits of the last character are discarded, never checked (WHATWG step 6).
const FORGIVING_CORE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::RequireNone)
        .with_decode_allow_trailing_bits(true),
);

/// `btoa`: standard alphabet with `=` padding. Sealed blobs.
pub fn encode_std(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// `b64url`: URL-safe alphabet, no padding. Config fields and the QR.
pub fn encode_url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// `atob` (WHATWG forgiving-base64 decode): ASCII whitespace anywhere is ignored; one or two trailing `=`
/// are accepted only when they complete a multiple of four; a length of 1 mod 4 or any character outside
/// the standard alphabet fails.
///
/// # Errors
///
/// [`CryptoError::Base64`] for a character outside the alphabet or an impossible length.
pub fn decode_forgiving(text: &str) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    // Both the cleaned input and the output may be key material (config keys, sealed secrets): wiped on
    // drop, and sized up front so no growth leaves an unwiped copy behind in freed memory.
    let mut data = Zeroizing::new(Vec::with_capacity(text.len()));
    data.extend(
        text.bytes()
            .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')),
    );
    if data.len().is_multiple_of(4) {
        let len = data.len();
        if data.ends_with(b"==") {
            data.truncate(len - 2);
        } else if data.ends_with(b"=") {
            data.truncate(len - 1);
        }
    }
    if data.len() % 4 == 1
        || !data
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
    {
        return Err(CryptoError::Base64);
    }
    FORGIVING_CORE
        .decode(&*data)
        .map(Zeroizing::new)
        .map_err(|_| CryptoError::Base64)
}

/// `fromB64url`: map `-`→`+` and `_`→`/`, pad to a multiple of four with `=`, then [`decode_forgiving`].
/// So it also accepts the standard alphabet, existing padding and (as `atob` does) embedded whitespace.
///
/// # Errors
///
/// [`CryptoError::Base64`], as [`decode_forgiving`].
pub fn decode_url(text: &str) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let mut standard = Zeroizing::new(String::with_capacity(text.len() + 3));
    standard.extend(text.chars().map(|c| match c {
        '-' => '+',
        '_' => '/',
        other => other,
    }));
    // `s.length % 4` counts UTF-16 units; any non-ASCII character fails the alphabet check below anyway.
    let pad = (4 - crate::base::jsstr::utf16_len(&standard) % 4) % 4;
    standard.extend(std::iter::repeat_n('=', pad));
    decode_forgiving(&standard)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_forgiving_plain(text: &str) -> Result<Vec<u8>, CryptoError> {
        decode_forgiving(text).map(|v| v.to_vec())
    }

    fn decode_url_plain(text: &str) -> Result<Vec<u8>, CryptoError> {
        decode_url(text).map(|v| v.to_vec())
    }

    #[test]
    fn forgiving_decode_follows_whatwg() {
        assert_eq!(decode_forgiving_plain("QQ=="), Ok(b"A".to_vec()));
        assert_eq!(decode_forgiving_plain("QQ"), Ok(b"A".to_vec()));
        assert_eq!(decode_forgiving_plain(" Q Q =\n= "), Ok(b"A".to_vec()));
        assert_eq!(
            decode_forgiving_plain("QR=="),
            Ok(b"A".to_vec()),
            "trailing bits are discarded"
        );
        assert_eq!(
            decode_forgiving_plain("QQ="),
            Err(CryptoError::Base64),
            "3 chars with '=' is not a multiple of 4"
        );
        assert_eq!(decode_forgiving_plain("QUJD="), Err(CryptoError::Base64));
        assert_eq!(decode_forgiving_plain("Q"), Err(CryptoError::Base64));
        assert_eq!(decode_forgiving_plain("Q-=="), Err(CryptoError::Base64));
        assert_eq!(decode_forgiving_plain(""), Ok(vec![]));
    }

    /// m2-crypto.json `fromB64url` and `b64url` rows: TypeScript's leniency and encodings exactly.
    #[test]
    fn base64_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        let mut seen = 0;
        for r in rows("m2-crypto.json") {
            let name = str_at(&r, "/name");
            if name.starts_with("fromB64url") {
                let got = decode_url(str_at(&r, "/input/text"))
                    .ok()
                    .map(|b| crate::crypto::hex(&b));
                assert_eq!(got.as_deref(), r["expected"]["hex"].as_str(), "{name}");
                seen += 1;
            } else if name.starts_with("b64url") {
                let bytes = crate::crypto::from_hex(str_at(&r, "/input/hex")).unwrap();
                assert_eq!(encode_url(&bytes), str_at(&r, "/expected/url"), "{name}");
                assert_eq!(encode_std(&bytes), str_at(&r, "/expected/std"), "{name}");
                seen += 1;
            }
        }
        assert!(seen >= 18, "{seen}");
    }

    #[test]
    fn decoded_bytes_are_wiped_on_drop() {
        // The type is the guarantee: a decoded key never lives in a plain Vec.
        let key: Zeroizing<Vec<u8>> = decode_url("AAECAw").unwrap();
        assert_eq!(&key[..], &[0, 1, 2, 3]);
        let _: Zeroizing<Vec<u8>> = decode_forgiving("AAECAw==").unwrap();
    }

    #[test]
    fn url_decode_accepts_both_alphabets_and_padding() {
        assert_eq!(decode_url_plain("-_8"), Ok(vec![0xfb, 0xff]));
        assert_eq!(decode_url_plain("+/8="), Ok(vec![0xfb, 0xff]));
        assert_eq!(decode_url_plain("QQ="), Ok(b"A".to_vec()));
        assert_eq!(encode_url(&[0xfb, 0xff]), "-_8");
        assert_eq!(encode_std(&[0xfb, 0xff]), "+/8=");
    }
}
