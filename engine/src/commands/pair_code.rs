//! The human-typeable one-time code (`core/pair-code.ts`): six crypto-random BIP39 words and the
//! `<channel>-w1-…-w6` string. The PBKDF2 that turns the words into `codeIkm` is `crypto::kdf::derive_code_ikm`.

use super::wordlist::BIP39_WORDLIST;
use crate::crypto::CryptoError;

/// How many words a code carries (`CODE_WORD_COUNT`). Six = ~66 bits.
pub const CODE_WORD_COUNT: usize = 6;

/// `uniformIndex`: one uniformly random index in `[0, max_exclusive)` from 2-byte big-endian draws,
/// rejection-sampled so there is no modulo bias (for 2048 = 2^11 nothing is ever rejected, but the guard
/// keeps it correct for any list size). `max_exclusive` must be in `1..=65536`.
///
/// # Errors
///
/// Whatever the random source returns.
pub fn uniform_index(
    max_exclusive: u32,
    random2: &mut dyn FnMut() -> Result<[u8; 2], CryptoError>,
) -> Result<u32, CryptoError> {
    const RANGE: u32 = 0x1_0000;
    let limit = RANGE - (RANGE % max_exclusive.max(1));
    loop {
        let [hi, lo] = random2()?;
        let v = (u32::from(hi) << 8) | u32::from(lo);
        if v < limit {
            return Ok(v % max_exclusive.max(1));
        }
    }
}

/// `randomCodeWords`: [`CODE_WORD_COUNT`] words drawn with replacement (the phone matches by position, so a
/// repeated word is fine).
///
/// # Errors
///
/// Whatever the random source returns.
pub fn random_code_words(
    random2: &mut dyn FnMut() -> Result<[u8; 2], CryptoError>,
) -> Result<[&'static str; CODE_WORD_COUNT], CryptoError> {
    let mut words = [""; CODE_WORD_COUNT];
    for word in &mut words {
        let i = uniform_index(2048, random2)?;
        *word = BIP39_WORDLIST
            .get(usize::try_from(i).unwrap_or(0))
            .copied()
            .unwrap_or(BIP39_WORDLIST[0]);
    }
    Ok(words)
}

/// `formatCodeString`: `<channel>-w1-w2-w3-w4-w5-w6`, lowercased.
pub fn format_code_string(channel: u64, words: &[&str]) -> String {
    format!("{channel}-{}", words.join("-")).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_are_the_low_11_bits_of_big_endian_draws() {
        let mut draws = [[0x00, 0x00], [0xff, 0xff], [0x08, 0x01], [0x12, 0x34]].into_iter();
        let mut next = || Ok(draws.next().unwrap());
        assert_eq!(uniform_index(2048, &mut next).unwrap(), 0);
        assert_eq!(uniform_index(2048, &mut next).unwrap(), 2047);
        assert_eq!(uniform_index(2048, &mut next).unwrap(), 1);
        assert_eq!(uniform_index(2048, &mut next).unwrap(), 0x1234 % 2048);
    }

    #[test]
    fn a_draw_in_the_biased_tail_is_redrawn() {
        // 65536 % 3000 = 2536 → limit 63000: 0xffff is refused, 0x0005 accepted.
        let mut draws = [[0xff, 0xff], [0x00, 0x05]].into_iter();
        let mut next = || Ok(draws.next().unwrap());
        assert_eq!(uniform_index(3000, &mut next).unwrap(), 5);
    }

    #[test]
    fn six_words_and_the_code_string() {
        let mut n = 0u8;
        let mut next = || {
            n += 1;
            Ok([0, n])
        };
        let words = random_code_words(&mut next).unwrap();
        assert_eq!(
            words,
            ["ability", "able", "about", "above", "absent", "absorb"]
        );
        assert_eq!(
            format_code_string(7, &words),
            "7-ability-able-about-above-absent-absorb"
        );
        assert_eq!(format_code_string(12, &["Zoo", "ABLE"]), "12-zoo-able");
    }
}
