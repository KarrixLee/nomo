//! The update file's checks, adversarial cases first: every way a file can be wrong must be refused.

use super::*;
use crate::desktop::update_keys::BACKUP_KEY;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

const W: Platform = Platform::Windows;

/// The fixture's private key (a developer-only test key; its public half is [`DEV_TEST_KEY`]).
fn test_signer() -> EcdsaKeyPair {
    let pem = include_str!("../../../tests/fixtures/update-test-key.pem");
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body)
        .unwrap();
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der).unwrap()
}

fn other_signer() -> EcdsaKeyPair {
    EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap()
}

fn key_of(signer: &EcdsaKeyPair, name: &'static str) -> TrustedKey {
    TrustedKey {
        name,
        point: signer.public_key().as_ref().try_into().unwrap(),
    }
}

/// An envelope carrying `signature` in front of `json`.
fn with_signature(signature: &[u8], json: &str) -> Vec<u8> {
    let mut out = format!(
        "{MAGIC}{}\n",
        base64::engine::general_purpose::STANDARD.encode(signature)
    )
    .into_bytes();
    out.extend_from_slice(json.as_bytes());
    out
}

/// `json` wrapped as v1, with a signature over whatever `message` is.
fn wrap(signer: &EcdsaKeyPair, message: &[u8], json: &str) -> Vec<u8> {
    let sig = signer.sign(&SystemRandom::new(), message).unwrap();
    with_signature(sig.as_ref(), json)
}

/// A correct envelope: the signature covers the format tag and the JSON.
fn envelope(signer: &EcdsaKeyPair, json: &str) -> Vec<u8> {
    wrap(signer, &[SIGNED_TAG, json.as_bytes()].concat(), json)
}

const E: &str = "2ae1b6a4f2c8e1d5f4a7b3c9d0e8f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8";
const D: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

fn json_with(version: &str, issued: &str, expires: &str) -> String {
    format!(
        r#"{{"schema":1,"product":"nomo-desktop-windows-x86_64","version":"{version}","build":"1a2b3c","issued":"{issued}","expires":"{expires}","files_host":"github","engine":{{"sha256":"{E}","size":6}},"desktop":{{"sha256":"{D}","size":7}}}}"#
    )
}

fn good_json() -> String {
    json_with("2.5.9", "2026-12-20T03:00:00Z", "2027-06-18T03:00:00Z")
}

fn opened(json: &str) -> Result<Manifest, Refusal> {
    let signer = test_signer();
    open(&envelope(&signer, json), &[key_of(&signer, "t")], W)
}

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

#[test]
fn the_swift_tool_and_the_engine_agree_on_the_format() {
    // update-sample.signed was written by `tools/update-key sign-backup` (CryptoKit) with the test key: the
    // same signature encoding the Secure Enclave key makes.
    let sample = include_bytes!("../../../tests/fixtures/update-sample.signed");
    let m = open(sample, &[DEV_TEST_KEY], W).unwrap();
    assert_eq!(m.version, v("2.5.9"));
    assert_eq!(m.signed_by, "dev-test");
    assert_eq!(m.engine.size, 6);
    assert_eq!(m.desktop.size, 7);
    assert_eq!(key_of(&test_signer(), "dev-test"), DEV_TEST_KEY);
}

#[test]
fn a_good_file_opens_with_every_field() {
    let m = opened(&good_json()).unwrap();
    assert_eq!(m.version, v("2.5.9"));
    assert_eq!(m.build, "1a2b3c");
    assert_eq!(m.issued, ts("2026-12-20T03:00:00Z"));
    assert_eq!(m.expires, ts("2027-06-18T03:00:00Z"));
    assert_eq!(m.files_host, FilesHost::GitHub);
    assert_eq!(m.file(FileKind::Engine).sha256, E);
    assert_eq!(m.file(FileKind::Desktop).sha256, D);
    assert_eq!(m.signed_by, "t");
}

#[test]
fn any_changed_byte_breaks_the_signature() {
    let signer = test_signer();
    let keys = [key_of(&signer, "t")];
    let good = envelope(&signer, &good_json());
    let at = good.iter().position(|&b| b == b'\n').unwrap();
    // A byte of the JSON, then a byte of the signature (decoding to another valid signature).
    for i in [at + 30, at + 140, good.len() - 2, MAGIC.len() + 10] {
        let mut bad = good.clone();
        bad[i] = if bad[i] == b'A' { b'B' } else { b'A' };
        assert_eq!(open(&bad, &keys, W), Err(Refusal::BadSignature), "byte {i}");
    }
    // Bytes added after the signed JSON are part of what is checked.
    let mut longer = good;
    longer.push(b' ');
    assert_eq!(open(&longer, &keys, W), Err(Refusal::BadSignature));
}

#[test]
fn the_signature_covers_the_format_tag() {
    let signer = test_signer();
    let keys = [key_of(&signer, "t")];
    let json = good_json();
    // Signed over the JSON alone, or for a future format, then wrapped as v1: refused.
    let rewrapped = [
        json.as_bytes().to_vec(),
        [b"nomo-update-v2\n".as_slice(), json.as_bytes()].concat(),
        [b"nomo-update-v1 ".as_slice(), json.as_bytes()].concat(),
    ];
    for signed in rewrapped {
        assert_eq!(
            open(&wrap(&signer, &signed, &json), &keys, W),
            Err(Refusal::BadSignature),
            "{}",
            String::from_utf8_lossy(&signed)
        );
    }
    assert!(open(&envelope(&signer, &json), &keys, W).is_ok());
}

/// The P-256 group order `n`.
const N: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63, 0x25, 0x51,
];

/// `r || s` to `r || (n - s)`: the other valid signature anyone can make from one, without the key.
fn negate_s(signature: &[u8]) -> Vec<u8> {
    let (r, s) = signature.split_at(32);
    let mut twin = [0u8; 32];
    let mut borrow = 0u8;
    for i in (0..32).rev() {
        let (d, b1) = N[i].overflowing_sub(s[i]);
        let (d, b2) = d.overflowing_sub(borrow);
        twin[i] = d;
        borrow = u8::from(b1 || b2);
    }
    [r, &twin].concat()
}

#[test]
fn a_high_s_signature_is_accepted() {
    // Regression guard: CryptoKit (the Secure Enclave key) makes a high-S signature about half the time.
    // Enforcing low S would refuse half the owner's real files, so both twins must open. (n is odd, so of
    // `s` and `n - s` exactly one is above n/2.) This malleability is why `nomo update` must never key
    // anything on the signature bytes (module docs).
    let signer = test_signer();
    let keys = [key_of(&signer, "t")];
    let json = good_json();
    let sig = signer
        .sign(
            &SystemRandom::new(),
            &[SIGNED_TAG, json.as_bytes()].concat(),
        )
        .unwrap();
    let twin = negate_s(sig.as_ref());
    assert_ne!(twin.as_slice(), sig.as_ref());
    assert_eq!(negate_s(&twin).as_slice(), sig.as_ref());
    for signature in [sig.as_ref(), twin.as_slice()] {
        let m = open(&with_signature(signature, &json), &keys, W).unwrap();
        assert_eq!(m.version, v("2.5.9"));
    }
}

#[test]
fn an_envelope_of_exactly_the_limit_opens_and_one_byte_more_does_not() {
    let signer = test_signer();
    let keys = [key_of(&signer, "t")];
    let good = good_json();
    let header = MAGIC.len() + SIGNATURE_B64_LEN + 1;
    let room = MAX_ENVELOPE - header - good.len();
    // Whitespace after the object is valid JSON, and signed like any other byte.
    let padded = |extra: usize| format!("{good}{}", " ".repeat(extra));
    let at_limit = envelope(&signer, &padded(room));
    assert_eq!(at_limit.len(), MAX_ENVELOPE);
    assert!(open(&at_limit, &keys, W).is_ok());
    let over = envelope(&signer, &padded(room + 1));
    assert_eq!(over.len(), MAX_ENVELOPE + 1);
    assert_eq!(open(&over, &keys, W), Err(Refusal::TooLarge));
}

#[test]
fn crlf_inside_the_json_is_signed_like_any_other_byte() {
    let signer = test_signer();
    let keys = [key_of(&signer, "t")];
    let good = good_json();
    let crlf = good.replace(",\"", ",\r\n\"");
    let lf = good.replace(",\"", ",\n\"");
    assert_ne!(crlf, good);
    // Signed with CRLF line ends: JSON whitespace, so it opens.
    assert!(open(&envelope(&signer, &crlf), &keys, W).is_ok());
    assert!(open(&envelope(&signer, &lf), &keys, W).is_ok());
    // A checkout or editor that changed the line ends after signing changed signed bytes.
    let converted = |signed_as: &str, served_as: &str| {
        let env = envelope(&signer, signed_as);
        let at = env.iter().position(|&b| b == b'\n').unwrap();
        [&env[..=at], served_as.as_bytes()].concat()
    };
    assert_eq!(
        open(&converted(&lf, &crlf), &keys, W),
        Err(Refusal::BadSignature)
    );
    assert_eq!(
        open(&converted(&crlf, &lf), &keys, W),
        Err(Refusal::BadSignature)
    );
}

#[test]
fn only_a_trusted_key_counts() {
    let json = good_json();
    let stranger = other_signer();
    let signed = envelope(&stranger, &json);
    assert_eq!(
        open(&signed, &[DEV_TEST_KEY], W),
        Err(Refusal::BadSignature)
    );
    assert_eq!(open(&signed, &[], W), Err(Refusal::BadSignature));
    // Either key of a list is enough, and the one that signed is named.
    let m = open(&signed, &[DEV_TEST_KEY, key_of(&stranger, "backup")], W).unwrap();
    assert_eq!(m.signed_by, "backup");
}

#[test]
fn the_release_keys_refuse_a_test_signed_file_and_hold_no_test_key() {
    let signed = envelope(&test_signer(), &good_json());
    assert_eq!(
        open(&signed, &[MAIN_KEY, BACKUP_KEY], W),
        Err(Refusal::BadSignature)
    );
    assert_eq!(release_keys(), [MAIN_KEY, BACKUP_KEY]);
    assert!(!release_keys().contains(&DEV_TEST_KEY));
}

/// `release_keys_configured` (release CI's `update keys` check, and `nomo update`'s "not configured") takes only a
/// real P-256 point: the placeholder, a mistyped key and a compressed one are all "not configured".
#[test]
fn only_a_real_p256_point_counts_as_a_configured_key() {
    assert!(!is_p256_point(&[0; 65]), "the placeholder");
    assert!(is_p256_point(&DEV_TEST_KEY.point), "a real key");
    let mut typo = DEV_TEST_KEY.point;
    typo[64] ^= 1;
    assert!(!is_p256_point(&typo), "one byte off: not on the curve");
    let mut compressed = DEV_TEST_KEY.point;
    compressed[0] = 0x02;
    assert!(!is_p256_point(&compressed), "not the uncompressed form");
    // This tree carries the owner's main key (`the_main_key_is_the_owners` pins which one).
    assert!(!main_key_is_placeholder());
    assert!(release_keys_configured());
    assert!(
        !is_p256_point(&BACKUP_KEY.point),
        "no backup key yet: its slot verifies nothing"
    );
}

/// "A real point" is not "the owner's point": the SHA-256 of the main key's 65 bytes, as `update-key create`
/// printed the key at the ceremony (2026-12-12). A changed or swapped main key fails here.
#[test]
fn the_main_key_is_the_owners() {
    use sha2::{Digest as _, Sha256};
    assert_eq!(
        crate::crypto::hex(&Sha256::digest(MAIN_KEY.point)),
        "ee5497ea54eadc798393ba833a5ba7d1db3b300cbdb5782d30b56cd5f4ebd317"
    );
    assert_eq!(MAIN_KEY.name, "main");
}

#[test]
fn a_malformed_envelope_is_refused_before_any_key_is_tried() {
    let signer = test_signer();
    let keys = [key_of(&signer, "t")];
    let good = envelope(&signer, &good_json());
    let at = good.iter().position(|&b| b == b'\n').unwrap();
    let (line, rest) = good.split_at(at);
    let with_line = |line: &[u8]| [line, rest].concat();

    assert_eq!(open(b"", &keys, W), Err(Refusal::NoSignatureLine));
    assert_eq!(open(line, &keys, W), Err(Refusal::NoSignatureLine));
    assert_eq!(
        open(&vec![b' '; MAX_ENVELOPE + 1], &keys, W),
        Err(Refusal::TooLarge)
    );
    let b64 = &line[MAGIC.len()..];
    let cases: Vec<Vec<u8>> = vec![
        [b"nomo-update-v2 ", b64].concat(),
        b64.to_vec(),
        [MAGIC.as_bytes(), &b64[1..]].concat(),
        [MAGIC.as_bytes(), b64, b"AAAA"].concat(),
        [MAGIC.as_bytes(), &b64[..40], b" ", &b64[41..]].concat(),
        [MAGIC.as_bytes(), &b64[..84], b"===="].concat(),
        [MAGIC.as_bytes(), &b64[..87], b"*"].concat(),
        [b"nomo-update-v1\t", b64].concat(),
    ];
    for bad in cases {
        assert_eq!(
            open(&with_line(&bad), &keys, W),
            Err(Refusal::BadSignatureLine),
            "{}",
            String::from_utf8_lossy(&bad)
        );
    }
    // A CRLF checkout's `\r` and surrounding spaces are trimmed.
    let crlf = with_line(&[b"  ", line, b" \r"].concat());
    assert!(open(&crlf, &keys, W).is_ok());
}

#[test]
fn signed_json_of_the_wrong_shape_is_refused() {
    let good = good_json();
    let shapes = [
        // A key twice: serde refuses a duplicate struct field (the second could hide the first).
        good.replacen(
            r#""version":"2.5.9""#,
            r#""version":"2.5.9","version":"9.9.9""#,
            1,
        ),
        good.replacen(r#""size":6"#, r#""size":6,"size":7"#, 1),
        // An unknown key, at the top or in a file.
        good.replacen(
            r#""schema":1"#,
            r#""schema":1,"url":"https://evil.example/x.exe""#,
            1,
        ),
        good.replacen(r#""size":6"#, r#""size":6,"url":"x""#, 1),
        // Half a pair.
        good.replacen(&format!(r#","desktop":{{"sha256":"{D}","size":7}}"#), "", 1),
        good.replacen(r#"{"sha256":"2ae1"#, r#"{"sha":"2ae1"#, 1),
        good.replacen(r#""size":7"#, r#""size":null"#, 1),
        // Wrong types: a string schema, a float size, an escaped string, an array.
        good.replacen(r#""schema":1"#, r#""schema":"1""#, 1),
        good.replacen(r#""schema":1"#, r#""schema":1.0"#, 1),
        good.replacen(r#""size":6"#, r#""size":6.5"#, 1),
        good.replacen(r#""size":6"#, r#""size":-6"#, 1),
        // "2.5.9" with its last digit as a JSON escape (built at run time: a backslash-u escape in this source
        // is easy to lose to an editor).
        good.replacen("2.5.9", &format!("2.5.{}u0039", '\\'), 1),
        good.replacen(
            r#""files_host":"github""#,
            r#""files_host":"evil.example""#,
            1,
        ),
        good.replacen(r#""files_host":"github""#, r#""files_host":"GitHub""#, 1),
        format!("[{good}]"),
        format!("{good}{{}}"),
        String::new(),
    ];
    for (i, json) in shapes.iter().enumerate() {
        assert_ne!(json, &good, "case {i} changed nothing");
        assert_eq!(opened(json), Err(Refusal::BadJson), "{json}");
    }
}

#[test]
fn every_field_is_held_to_its_rule() {
    let good = good_json();
    let cases = [
        (good.replacen(r#""schema":1"#, r#""schema":2"#, 1), "schema"),
        (
            good.replacen(
                "nomo-desktop-windows-x86_64",
                "nomo-desktop-macos-aarch64",
                1,
            ),
            "product",
        ),
        (
            good.replacen(r#""build":"1a2b3c""#, r#""build":"""#, 1),
            "build",
        ),
        (
            good.replacen(r#""build":"1a2b3c""#, r#""build":"1A2B3C""#, 1),
            "build",
        ),
        (
            good.replacen(r#""build":"1a2b3c""#, r#""build":"0123456789abcdefg""#, 1),
            "build",
        ),
        (
            good.replacen(r#""build":"1a2b3c""#, r#""build":"../x""#, 1),
            "build",
        ),
        (good.replacen(E, &E.to_uppercase(), 1), "engine"),
        (good.replacen(E, &E[1..], 1), "engine"),
        (good.replacen(E, &format!("{E}0"), 1), "engine"),
        (good.replacen(D, &D.replace('9', "g"), 1), "desktop"),
        (good.replacen(r#""size":6"#, r#""size":0"#, 1), "engine"),
        (
            good.replacen(r#""size":7"#, r#""size":67108865"#, 1),
            "desktop",
        ),
        (
            good.replacen("2026-12-20T03:00:00Z", "2026-12-20T03:00:00+09:00", 1),
            "issued",
        ),
        (
            good.replacen("2026-12-20T03:00:00Z", "yesterday", 1),
            "issued",
        ),
        (
            good.replacen("2027-06-18T03:00:00Z", "2026-12-20T03:00:00Z", 1),
            "expires",
        ),
        (
            good.replacen("2027-06-18T03:00:00Z", "2026-12-19T03:00:00Z", 1),
            "expires",
        ),
    ];
    for (json, field) in &cases {
        assert_ne!(json, &good, "case changed nothing");
        assert_eq!(opened(json), Err(Refusal::BadField(field)), "{json}");
    }
    // Times: exactly `YYYY-MM-DDTHH:MM:SSZ`, and a real instant. One spelling per instant, so no fractions,
    // no lowercase, no leap second (jiff would read `:60` as `:59`).
    for time in [
        "2026-12-20T03:00:00z",
        "2026-12-20t03:00:00Z",
        "2026-12-20 03:00:00Z",
        "2026-12-20T03:00:00.000Z",
        "2026-12-20T03:00:00.5Z",
        "2026-12-20T03:00Z",
        "2026-12-20T3:00:00Z",
        "+02026-12-20T03:00:00Z",
        "2026-12-20T03:00:00Z ",
        "20261220T030000Z",
        "2026-13-20T03:00:00Z",
        "2026-02-30T03:00:00Z",
        "2026-12-20T24:00:00Z",
        "2026-12-20T03:00:60Z",
        "\u{ff12}026-12-20T03:00:00Z",
    ] {
        let json = good.replacen("2026-12-20T03:00:00Z", time, 1);
        assert_eq!(opened(&json), Err(Refusal::BadField("issued")), "{time}");
    }
    // The largest size taken.
    assert!(opened(&good.replacen(r#""size":7"#, r#""size":67108864"#, 1)).is_ok());
}

#[test]
fn versions_are_three_plain_numbers() {
    for bad in [
        "",
        "2",
        "2.5",
        "2.5.9.1",
        "02.5.9",
        "2.05.9",
        "2.5.09",
        "2.5.65536",
        "2.5.-1",
        "2.5.+1",
        "2.5.9-dev",
        "2.5.9+1",
        " 2.5.9",
        "2.5.9 ",
        "v2.5.9",
        "2..9",
        "2.5.",
        ".2.5",
        "2.5.9\n",
        "0.0.0-dev",
        "１.2.3",
        "2.5.000009",
    ] {
        assert_eq!(Version::parse(bad), None, "{bad:?}");
        // A raw newline is not even a JSON string; every other one is a well-formed string refused as a version.
        let want = if bad.contains('\n') {
            Refusal::BadJson
        } else {
            Refusal::BadField("version")
        };
        assert_eq!(
            opened(&json_with(
                bad,
                "2026-12-20T03:00:00Z",
                "2027-06-18T03:00:00Z"
            )),
            Err(want),
            "{bad:?}"
        );
    }
    assert_eq!(
        Version::parse("0.0.0"),
        Some(Version {
            major: 0,
            minor: 0,
            patch: 0
        })
    );
    assert_eq!(v("65535.10.0").major, 65535);
    assert!(v("2.10.0") > v("2.9.99"), "numbers, not text");
    assert!(v("3.0.0") > v("2.65535.65535"));
    assert_eq!(v("2.5.10").to_string(), "2.5.10");
}

#[test]
fn urls_come_from_the_integers_and_two_built_in_hosts() {
    let mut m = opened(&json_with(
        "2.10.0",
        "2026-12-20T03:00:00Z",
        "2027-06-18T03:00:00Z",
    ))
    .unwrap();
    assert_eq!(
        m.file_url(FileKind::Engine),
        "https://raw.githubusercontent.com/KarrixLee/nomo/v2.10.0/plugin/bin/nomo-windows-x86_64.exe"
    );
    assert_eq!(
        m.file_url(FileKind::Desktop),
        "https://raw.githubusercontent.com/KarrixLee/nomo/v2.10.0/plugin/bin/nomo-desktop-windows-x86_64.exe"
    );
    m = opened(&good_json().replacen(r#""github""#, r#""nomo.gg""#, 1)).unwrap();
    assert_eq!(
        m.file_url(FileKind::Engine),
        "https://nomo.gg/downloads/v2.5.9/nomo-windows-x86_64.exe"
    );
    for url in [W, Platform::Macos].iter().flat_map(|p| p.manifest_urls()) {
        assert!(url.starts_with("https://") && !url.contains('?'), "{url}");
    }
}

/// NOM-341: the Mac file names its own product, its app is the tag's release asset, and its engine is the
/// plugin's `nomo-darwin`. A file signed for one platform never opens as the other's.
#[test]
fn the_mac_file_is_its_own_product_and_its_app_comes_from_the_release() {
    let signer = test_signer();
    let keys = [key_of(&signer, "t")];
    let mac_json = good_json().replacen("nomo-desktop-windows-x86_64", "nomo-desktop-macos", 1);
    let mac = envelope(&signer, &mac_json);
    let windows = envelope(&signer, &good_json());
    assert_eq!(open(&mac, &keys, W), Err(Refusal::BadField("product")));
    assert_eq!(
        open(&windows, &keys, Platform::Macos),
        Err(Refusal::BadField("product"))
    );
    let mut m = open(&mac, &keys, Platform::Macos).unwrap();
    assert_eq!(m.platform, Platform::Macos);
    assert_eq!(
        m.file_url(FileKind::Desktop),
        "https://github.com/KarrixLee/nomo/releases/download/v2.5.9/nomo-desktop-macos.zip"
    );
    assert_eq!(
        m.file_url(FileKind::Engine),
        "https://raw.githubusercontent.com/KarrixLee/nomo/v2.5.9/plugin/bin/nomo-darwin"
    );
    m.files_host = FilesHost::NomoGg;
    assert_eq!(
        m.file_url(FileKind::Desktop),
        "https://nomo.gg/downloads/v2.5.9/nomo-desktop-macos.zip"
    );
    assert_eq!(
        Platform::Macos.manifest_urls()[0],
        "https://nomo.gg/update/v1/macos-universal.signed"
    );
}

#[test]
fn only_a_version_above_every_floor_is_offered() {
    let m = opened(&good_json()).unwrap();
    let now = ts("2027-01-01T00:00:00Z");
    let none = Seen::default();
    let fresh = Ok(Offer::Update { stale: false });
    let same = Ok(Offer::UpToDate { stale: false });
    assert_eq!(decide(&m, v("2.5.8"), &none, now), fresh);
    assert_eq!(
        decide(&m, v("2.5.9"), &none, now),
        same,
        "already this version"
    );
    assert_eq!(
        decide(&m, v("2.6.0"), &none, now),
        same,
        "never a downgrade"
    );
    let higher = Seen {
        highest_version: Some(v("2.5.9")),
        ..Seen::default()
    };
    assert_eq!(
        decide(&m, v("2.5.8"), &higher, now),
        same,
        "already accepted once (an applied version is never fetched again)"
    );
    let bad = Seen {
        bad_version: Some(v("2.5.9")),
        ..Seen::default()
    };
    assert_eq!(
        decide(&m, v("2.5.8"), &bad, now),
        same,
        "failed its health check"
    );
    let older_bad = Seen {
        bad_version: Some(v("2.5.8")),
        highest_version: Some(v("2.5.7")),
        ..Seen::default()
    };
    assert_eq!(decide(&m, v("2.5.7"), &older_bad, now), fresh);
}

#[test]
fn issued_never_goes_backwards_and_is_not_far_ahead() {
    let m = opened(&good_json()).unwrap();
    let now = ts("2027-01-01T00:00:00Z");
    let seen_at = |t: &str| Seen {
        highest_issued: Some(ts(t)),
        ..Seen::default()
    };
    assert_eq!(
        decide(&m, v("2.5.8"), &seen_at("2026-12-21T00:00:00Z"), now),
        Err(Refusal::IssuedWentBack)
    );
    assert!(
        decide(&m, v("2.5.8"), &seen_at("2026-12-20T03:00:00Z"), now).is_ok(),
        "the same file fetched again"
    );
    assert!(decide(&m, v("2.5.8"), &seen_at("2026-12-01T00:00:00Z"), now).is_ok());
    // Issued 2026-12-20: fine from 2026-12-13T03:00Z (7 days before), refused before that.
    assert!(decide(&m, v("2.5.8"), &Seen::default(), ts("2026-12-13T03:00:00Z")).is_ok());
    assert_eq!(
        decide(&m, v("2.5.8"), &Seen::default(), ts("2026-12-13T02:59:59Z")),
        Err(Refusal::IssuedInFuture)
    );
}

#[test]
fn an_expired_file_is_stale_but_a_strictly_newer_one_still_installs() {
    let m = opened(&good_json()).unwrap();
    let after = ts("2027-06-18T03:00:00Z");
    assert_eq!(
        decide(&m, v("2.5.8"), &Seen::default(), after),
        Ok(Offer::Update { stale: true })
    );
    assert_eq!(
        decide(&m, v("2.5.9"), &Seen::default(), after),
        Ok(Offer::UpToDate { stale: true })
    );
    assert_eq!(
        decide(&m, v("2.5.8"), &Seen::default(), ts("2027-06-18T02:59:59Z")),
        Ok(Offer::Update { stale: false })
    );
}
