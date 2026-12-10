//! Nomo Desktop's self-update file (NOM-368): the signed envelope, its strict parse, and the rules that say
//! whether it offers an update. No network and no files here; `nomo update` (fetch, apply) builds on this.
//!
//! THE TRUST ANCHOR is the owner's signature, never the host: the file is fetched from nomo.gg or GitHub, and
//! either may be wrong. The owner signs only a published release (merged into `main`, tagged, on npm) after
//! checking its binaries are the ones CI committed (`tools/sign-update.sh`), so a signature vouches for
//! CI-built binaries the owner cross-checked. The main key lives in his Mac's Secure Enclave (Touch ID per
//! signature, `tools/update-key`); an optional backup key is stored encrypted. Both are P-256 (ECDSA, SHA-256, the 64-byte
//! `r || s` signature CryptoKit makes), verified by aws-lc-rs, which is already linked as the TLS provider.
//!
//! THE ENVELOPE, one file per platform (`update/v1/windows-x86_64.signed`):
//!
//! ```text
//! nomo-update-v1 <base64 of the 64-byte signature>\n
//! <the exact JSON bytes the signature covers>
//! ```
//!
//! The signature covers `"nomo-update-v1\n"` followed by the JSON, not the JSON alone, so a file signed for a
//! future format can never be re-wrapped and read as v1.
//!
//! The JSON is parsed only after a trusted key's signature verifies, into structs that refuse unknown and
//! duplicate keys. A new field or platform therefore needs a new path (`v2`), never a change old clients would
//! refuse. No URL text is ever taken from the file: [`Manifest::file_url`] builds it from the parsed version's
//! integers, a signed choice between two built-in hosts, and a fixed file name.
//!
//! FOR `nomo update` (PR 2): never dedupe, cache or remember a file by its bytes or its signature. ECDSA
//! signatures are malleable: anyone can turn a valid signature into a second valid one (`s` to `n - s`)
//! without the key, so the same signed file can arrive as different bytes. Use the parsed `issued` and
//! `version` only, as [`decide`] does.

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, ParsedPublicKey, UnparsedPublicKey};
use base64::Engine as _;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;

use crate::base::version::PLUGIN_VERSION;

/// The largest envelope taken (the real one is under 1 KB).
pub const MAX_ENVELOPE: usize = 16 * 1024;
/// The largest file a manifest may name (the engines are ~10 MB).
pub const MAX_FILE_SIZE: u64 = 64 * 1024 * 1024;
/// Where the envelope is fetched from, in order: the owner's own site first, so a GitHub rename or outage
/// strands nobody, then the repo. The signature, not the host, decides.
pub const MANIFEST_URLS: [&str; 2] = [
    "https://nomo.gg/update/v1/windows-x86_64.signed",
    "https://raw.githubusercontent.com/KarrixLee/nomo/main/update/v1/windows-x86_64.signed",
];
/// The only product this client takes: a file signed for another platform or program is refused.
pub const PRODUCT: &str = "nomo-desktop-windows-x86_64";
/// How far in the future `issued` may be (a slow clock on the signer's side or this one's).
pub const ISSUED_SKEW: SignedDuration = SignedDuration::from_hours(7 * 24);

const MAGIC: &str = "nomo-update-v1 ";
/// What the signature covers before the JSON: the format, so a signature can only ever mean v1.
const SIGNED_TAG: &[u8] = b"nomo-update-v1\n";
/// Base64 of 64 bytes, padded.
const SIGNATURE_B64_LEN: usize = 88;
const SIGNATURE_LEN: usize = 64;
const MAX_BUILD_LEN: usize = 16;

/// A public key the client trusts: a P-256 point, uncompressed (`0x04 || X || Y`), as `update-key` prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedKey {
    /// For the trace and `status` ("signed by main").
    pub name: &'static str,
    pub point: [u8; 65],
}

// TODO(NOM-368): the owner's real public keys. He makes them with tools/update-key (main, Secure Enclave) and
// openssl (backup, optional) and pastes the base64 here as bytes. Until then these are all zeros, which is not a
// point on the curve: nothing verifies, so the updater fails closed. PR 4's release check refuses a release
// that still carries them.
const MAIN_KEY: TrustedKey = TrustedKey {
    name: "main",
    point: [0; 65],
};
const BACKUP_KEY: TrustedKey = TrustedKey {
    name: "backup",
    point: [0; 65],
};

/// Developer builds only (`self_update::Source`, with `NOMO_UPDATE_MANIFEST_URL`): the public half of
/// `tests/fixtures/update-test-key.pem`, so the specs and a staging device pass can sign files. Release CI fails a binary that carries these bytes (L8).
pub const DEV_TEST_KEY: TrustedKey = TrustedKey {
    name: "dev-test",
    point: [
        0x04, 0xde, 0x66, 0x48, 0xed, 0x72, 0xdd, 0xd1, 0xf3, 0x8d, 0xc2, 0xd7, 0xbb, 0x38, 0x3b,
        0xb8, 0xbc, 0x8e, 0x01, 0xda, 0xcf, 0x6e, 0x4b, 0xcd, 0x49, 0xee, 0x6b, 0xfc, 0x8c, 0x02,
        0x39, 0xf7, 0x5d, 0xe0, 0xe3, 0xa5, 0xea, 0x3a, 0xbc, 0x2c, 0xa7, 0x3c, 0xbf, 0x0b, 0xd5,
        0x5c, 0xaa, 0xe2, 0xdf, 0x2f, 0xef, 0xdf, 0xc2, 0x39, 0x5f, 0xc2, 0x31, 0x6b, 0xe0, 0xf2,
        0x23, 0x4c, 0x8a, 0xf1, 0xe8,
    ],
};

/// Has the owner's main key replaced its placeholder with a real P-256 point? Until it has, `nomo update` refuses
/// to run at all ("not configured", no network call): an updater that can never verify anything must not look
/// like one that checked and found nothing. A mistyped key (not a point on the curve) counts as not configured,
/// so release CI's `required` check fails it (`nomo --update-keys` says `invalid`).
pub fn release_keys_configured() -> bool {
    is_p256_point(&MAIN_KEY.point)
}

/// Is the main key still the all-zero placeholder (`nomo --update-keys`: `placeholder`, not `invalid`)?
pub fn main_key_is_placeholder() -> bool {
    MAIN_KEY.point == [0; 65]
}

/// Does aws-lc-rs take `point` as an uncompressed P-256 public key (on the curve, not the point at infinity)?
fn is_p256_point(point: &[u8; 65]) -> bool {
    ParsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point).is_ok()
}

/// The owner's keys alone, whatever the build: what `nomo update` trusts against the real hosts. A developer's
/// build never sends the test key there (its private half is in this repo).
pub fn release_keys() -> &'static [TrustedKey] {
    &[MAIN_KEY, BACKUP_KEY]
}

/// Why a file was refused. Every case is a failed check (traced, retried with back-off), never an update.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("update file: over {MAX_ENVELOPE} bytes")]
    TooLarge,
    #[error("update file: no signature line")]
    NoSignatureLine,
    #[error("update file: the signature line is malformed")]
    BadSignatureLine,
    #[error("update file: no trusted key signed it")]
    BadSignature,
    #[error("update file: signed, but its JSON is not the expected shape")]
    BadJson,
    #[error("update file: bad {0}")]
    BadField(&'static str),
    #[error("update file: issued more than 7 days in the future")]
    IssuedInFuture,
    #[error("update file: older than one already verified")]
    IssuedWentBack,
}

/// A release version: strict `x.y.z` (no leading zeros, each part at most 65535), compared as integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl Version {
    /// `None` for anything but three plain numbers: no `v`, no suffix, no spaces, no leading zero.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mut next = || {
            let part = parts.next()?;
            let plain = !part.is_empty()
                && part.len() <= 5
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            plain.then(|| part.parse::<u16>().ok()).flatten()
        };
        let version = Version {
            major: next()?,
            minor: next()?,
            patch: next()?,
        };
        parts.next().is_none().then_some(version)
    }

    /// The running build's own version. `None` in a build whose version is not plain (`0.0.0-dev`): such a
    /// build never updates itself.
    pub fn running() -> Option<Self> {
        Self::parse(PLUGIN_VERSION)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Where the binaries are downloaded from: a signed choice between two hosts built into the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum FilesHost {
    /// The release tag's `plugin/bin/` on GitHub (what `npx nomo-ai` downloads).
    #[serde(rename = "github")]
    GitHub,
    /// The owner's own site, for the day GitHub cannot serve them.
    #[serde(rename = "nomo.gg")]
    NomoGg,
}

/// One of the two files an update installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Engine,
    Desktop,
}

impl FileKind {
    /// The published file name (`plugin/bin/`, SHA256SUMS).
    pub const fn published_name(self) -> &'static str {
        match self {
            FileKind::Engine => "nomo-windows-x86_64.exe",
            FileKind::Desktop => crate::setup::windows::COMPANION_PUBLISHED,
        }
    }
}

/// A file's signed SHA-256 (64 lowercase hex characters) and size (1 byte to [`MAX_FILE_SIZE`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSpec {
    pub sha256: String,
    pub size: u64,
}

/// A verified update file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub version: Version,
    /// The release's build stamp (`nomo --build-stamp`), handed to the install as its stamp.
    pub build: String,
    pub issued: Timestamp,
    pub expires: Timestamp,
    pub files_host: FilesHost,
    pub engine: FileSpec,
    pub desktop: FileSpec,
    /// Which trusted key signed it ([`TrustedKey::name`]).
    pub signed_by: &'static str,
}

impl Manifest {
    pub fn file(&self, kind: FileKind) -> &FileSpec {
        match kind {
            FileKind::Engine => &self.engine,
            FileKind::Desktop => &self.desktop,
        }
    }

    /// The download URL: built from the parsed integers, the host enum and the fixed file name only.
    pub fn file_url(&self, kind: FileKind) -> String {
        let (v, name) = (self.version, kind.published_name());
        match self.files_host {
            FilesHost::GitHub => {
                format!("https://raw.githubusercontent.com/KarrixLee/nomo/v{v}/plugin/bin/{name}")
            }
            FilesHost::NomoGg => format!("https://nomo.gg/downloads/v{v}/{name}"),
        }
    }
}

/// Check `envelope`'s signature against `keys`, then parse what it signed. Nothing in the JSON is read before
/// a key has vouched for it.
///
/// # Errors
///
/// The first check that failed ([`Refusal`]).
pub fn open(envelope: &[u8], keys: &[TrustedKey]) -> Result<Manifest, Refusal> {
    if envelope.len() > MAX_ENVELOPE {
        return Err(Refusal::TooLarge);
    }
    let newline = envelope
        .iter()
        .position(|&b| b == b'\n')
        .ok_or(Refusal::NoSignatureLine)?;
    let (line, json) = envelope.split_at(newline);
    let json = json.get(1..).unwrap_or_default();
    let signature = signature_from(line)?;
    let signed = [SIGNED_TAG, json].concat();
    let signed_by = keys
        .iter()
        .find(|key| {
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &key.point[..])
                .verify(&signed, &signature)
                .is_ok()
        })
        .ok_or(Refusal::BadSignature)?
        .name;
    parse_signed_json(json, signed_by)
}

/// The signature line: the magic, then exactly 88 characters of standard base64 decoding to 64 bytes.
/// Surrounding whitespace (a `\r` from a CRLF checkout) is trimmed; nothing inside is.
fn signature_from(line: &[u8]) -> Result<[u8; SIGNATURE_LEN], Refusal> {
    let line = std::str::from_utf8(line.trim_ascii()).map_err(|_| Refusal::BadSignatureLine)?;
    let b64 = line.strip_prefix(MAGIC).ok_or(Refusal::BadSignatureLine)?;
    if b64.len() != SIGNATURE_B64_LEN {
        return Err(Refusal::BadSignatureLine);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| Refusal::BadSignatureLine)?;
    bytes.try_into().map_err(|_| Refusal::BadSignatureLine)
}

/// The JSON exactly as signed. Every key required, no other key, no key twice (serde refuses a duplicate
/// struct field), strings without escapes (borrowed `&str`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest<'a> {
    schema: u8,
    product: &'a str,
    version: &'a str,
    build: &'a str,
    issued: &'a str,
    expires: &'a str,
    files_host: FilesHost,
    #[serde(borrow)]
    engine: RawFile<'a>,
    #[serde(borrow)]
    desktop: RawFile<'a>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile<'a> {
    sha256: &'a str,
    size: u64,
}

/// The fuzz target's way past the signature (random bytes never carry one). It exists only in a fuzz build
/// (`cargo fuzz` sets `--cfg fuzzing`), so no engine code can ever parse a file without checking it.
///
/// # Errors
///
/// As [`open`], after the signature.
#[cfg(fuzzing)]
pub fn parse_verified_json(json: &[u8]) -> Result<Manifest, Refusal> {
    parse_signed_json(json, "fuzz")
}

/// Parse JSON that a trusted key signed. Only [`open`] calls it, after the signature verified.
///
/// # Errors
///
/// [`Refusal::BadJson`] for the wrong shape, [`Refusal::BadField`] for a value outside its rule.
fn parse_signed_json(json: &[u8], signed_by: &'static str) -> Result<Manifest, Refusal> {
    let raw: RawManifest<'_> = serde_json::from_slice(json).map_err(|_| Refusal::BadJson)?;
    if raw.schema != 1 {
        return Err(Refusal::BadField("schema"));
    }
    if raw.product != PRODUCT {
        return Err(Refusal::BadField("product"));
    }
    let version = Version::parse(raw.version).ok_or(Refusal::BadField("version"))?;
    let build_ok = (1..=MAX_BUILD_LEN).contains(&raw.build.len())
        && raw
            .build
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase());
    if !build_ok {
        return Err(Refusal::BadField("build"));
    }
    let issued = utc_time(raw.issued).ok_or(Refusal::BadField("issued"))?;
    let expires = utc_time(raw.expires).ok_or(Refusal::BadField("expires"))?;
    if expires <= issued {
        return Err(Refusal::BadField("expires"));
    }
    Ok(Manifest {
        version,
        build: raw.build.to_owned(),
        issued,
        expires,
        files_host: raw.files_host,
        engine: file_spec(&raw.engine).ok_or(Refusal::BadField("engine"))?,
        desktop: file_spec(&raw.desktop).ok_or(Refusal::BadField("desktop"))?,
        signed_by,
    })
}

/// Exactly `YYYY-MM-DDTHH:MM:SSZ`: UTC, whole seconds, capital `T` and `Z`, no offset. One spelling per
/// instant, so the shape is checked byte by byte before jiff reads the numbers. The seconds' first digit is
/// 0 to 5: jiff would read a leap second `:60` as `:59`, a second spelling.
fn utc_time(text: &str) -> Option<Timestamp> {
    let shape = text.len() == 20
        && text.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b'T',
            13 | 16 => b == b':',
            17 => (b'0'..=b'5').contains(&b),
            19 => b == b'Z',
            _ => b.is_ascii_digit(),
        });
    shape.then(|| text.parse().ok()).flatten()
}

fn file_spec(raw: &RawFile<'_>) -> Option<FileSpec> {
    let hex = raw.sha256.len() == 64
        && raw
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (hex && (1..=MAX_FILE_SIZE).contains(&raw.size)).then(|| FileSpec {
        sha256: raw.sha256.to_owned(),
        size: raw.size,
    })
}

/// What this computer has seen before (`update-state.json`, kept by `nomo update`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seen {
    /// The highest version ever accepted.
    pub highest_version: Option<Version>,
    /// A version that failed its health check after install: never offered again.
    pub bad_version: Option<Version>,
    /// The newest `issued` of any file verified here.
    pub highest_issued: Option<Timestamp>,
}

/// What a verified, current file says to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Install it. `stale`: past its expiry, still strictly newer (status says "stale").
    Update { stale: bool },
    /// Nothing newer. `stale`: the info itself is past its expiry (a frozen mirror, or no release for months).
    UpToDate { stale: bool },
}

/// Decide on a verified `manifest` for a build running `running`, with what `seen` remembers, at `now`.
///
/// Offer only a version above the floor: the running build's own version, the highest ever accepted, and a
/// version that failed (so a failed or already-applied release is never downloaded again). An `issued` older
/// than one already verified is a replay and refused; so is one implausibly far ahead.
///
/// # Errors
///
/// [`Refusal::IssuedWentBack`], [`Refusal::IssuedInFuture`].
pub fn decide(
    manifest: &Manifest,
    running: Version,
    seen: &Seen,
    now: Timestamp,
) -> Result<Offer, Refusal> {
    if seen.highest_issued.is_some_and(|h| manifest.issued < h) {
        return Err(Refusal::IssuedWentBack);
    }
    if now
        .checked_add(ISSUED_SKEW)
        .is_ok_and(|limit| manifest.issued > limit)
    {
        return Err(Refusal::IssuedInFuture);
    }
    let floor = [Some(running), seen.highest_version, seen.bad_version]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(running);
    let stale = now >= manifest.expires;
    Ok(if manifest.version > floor {
        Offer::Update { stale }
    } else {
        Offer::UpToDate { stale }
    })
}

#[cfg(test)]
mod tests;
