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
pub fn decode_forgiving(text: &str) -> Result<Vec<u8>, CryptoError> {
    let mut data: Vec<u8> = text
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0C' | b'\r' | b' '))
        .collect();
    if data.len().is_multiple_of(4) {
        if data.ends_with(b"==") {
            data.truncate(data.len() - 2);
        } else if data.ends_with(b"=") {
            data.truncate(data.len() - 1);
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
        .decode(&data)
        .map_err(|_| CryptoError::Base64)
}

/// `fromB64url`: map `-`→`+` and `_`→`/`, pad to a multiple of four with `=`, then [`decode_forgiving`].
/// So it also accepts the standard alphabet, existing padding and (as `atob` does) embedded whitespace.
///
/// # Errors
///
/// [`CryptoError::Base64`], as [`decode_forgiving`].
pub fn decode_url(text: &str) -> Result<Vec<u8>, CryptoError> {
    let mut standard: String = text
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    // `s.length % 4` counts UTF-16 units; any non-ASCII character fails the alphabet check below anyway.
    let pad = (4 - crate::base::jsstr::utf16_len(&standard) % 4) % 4;
    standard.extend(std::iter::repeat_n('=', pad));
    decode_forgiving(&standard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgiving_decode_follows_whatwg() {
        assert_eq!(decode_forgiving("QQ=="), Ok(b"A".to_vec()));
        assert_eq!(decode_forgiving("QQ"), Ok(b"A".to_vec()));
        assert_eq!(decode_forgiving(" Q Q =\n= "), Ok(b"A".to_vec()));
        assert_eq!(
            decode_forgiving("QR=="),
            Ok(b"A".to_vec()),
            "trailing bits are discarded"
        );
        assert_eq!(
            decode_forgiving("QQ="),
            Err(CryptoError::Base64),
            "3 chars with '=' is not a multiple of 4"
        );
        assert_eq!(decode_forgiving("QUJD="), Err(CryptoError::Base64));
        assert_eq!(decode_forgiving("Q"), Err(CryptoError::Base64));
        assert_eq!(decode_forgiving("Q-=="), Err(CryptoError::Base64));
        assert_eq!(decode_forgiving(""), Ok(vec![]));
    }

    #[test]
    fn url_decode_accepts_both_alphabets_and_padding() {
        assert_eq!(decode_url("-_8"), Ok(vec![0xfb, 0xff]));
        assert_eq!(decode_url("+/8="), Ok(vec![0xfb, 0xff]));
        assert_eq!(decode_url("QQ="), Ok(b"A".to_vec()));
        assert_eq!(encode_url(&[0xfb, 0xff]), "-_8");
        assert_eq!(encode_std(&[0xfb, 0xff]), "+/8=");
    }
}
