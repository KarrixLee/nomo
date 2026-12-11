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
//! THE ENVELOPE, one file per platform ([`Platform`]: `update/v1/windows-x86_64.signed`,
//! `update/v1/macos-universal.signed`), each naming its own product, so a file signed for one is refused by
//! the other:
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

use super::update_keys::MAIN_KEY;
pub use super::update_keys::{DEV_TEST_KEY, TrustedKey, main_key_is_placeholder, release_keys};
use crate::base::version::PLUGIN_VERSION;

/// The largest envelope taken (the real one is under 1 KB).
pub const MAX_ENVELOPE: usize = 16 * 1024;
/// The largest file a manifest may name (the engines are ~10 MB).
pub const MAX_FILE_SIZE: u64 = 64 * 1024 * 1024;
/// How far in the future `issued` may be (a slow clock on the signer's side or this one's).
pub const ISSUED_SKEW: SignedDuration = SignedDuration::from_hours(7 * 24);

const MAGIC: &str = "nomo-update-v1 ";
/// What the signature covers before the JSON: the format, so a signature can only ever mean v1.
const SIGNED_TAG: &[u8] = b"nomo-update-v1\n";
/// Base64 of 64 bytes, padded.
const SIGNATURE_B64_LEN: usize = 88;
const SIGNATURE_LEN: usize = 64;
const MAX_BUILD_LEN: usize = 16;

/// Has the owner's main key replaced its placeholder with a real P-256 point? Until it has, `nomo update` refuses
/// to run at all ("not configured", no network call): an updater that can never verify anything must not look
/// like one that checked and found nothing. A mistyped key (not a point on the curve) counts as not configured,
/// and release CI's `update keys` step fails it in either mode (`nomo --update-keys` says `invalid`). Nomo
/// Desktop never calls this: it would link AWS-LC's key parser (NOM-371, `update_keys`).
pub fn release_keys_configured() -> bool {
    is_p256_point(&MAIN_KEY.point)
}

/// Does aws-lc-rs take `point` as an uncompressed P-256 public key (on the curve, not the point at infinity)?
fn is_p256_point(point: &[u8; 65]) -> bool {
    ParsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point).is_ok()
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

/// Which Nomo Desktop an update file is for. The JSON has the same shape for both; the product, the file's
/// path and what its two files are differ.
///
/// - Windows: `engine` and `desktop` are the two programs, from the release tag's `plugin/bin/`.
/// - macOS (NOM-341): `desktop` is the signed app, `nomo-desktop-macos.zip`, a release asset (it is not in
///   `plugin/bin/`); `engine` is `nomo-darwin`, which is never downloaded: the app's own `Contents/MacOS/nomo`
///   must have its SHA-256 (the app carries the plugin's engine byte for byte), a second signed check on what
///   the zip unpacks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Macos,
}

impl Platform {
    /// This build's. Linux has no Nomo Desktop install, so its `nomo update` stops at "not installed" before
    /// any file is read.
    pub const THIS: Platform = if cfg!(target_os = "macos") {
        Platform::Macos
    } else {
        Platform::Windows
    };

    /// The only product this client takes for the platform: a file signed for another platform or program is
    /// refused.
    pub const fn product(self) -> &'static str {
        match self {
            Platform::Windows => "nomo-desktop-windows-x86_64",
            Platform::Macos => "nomo-desktop-macos",
        }
    }

    /// Where the envelope is fetched from, in order: the owner's own site first, so a GitHub rename or outage
    /// strands nobody, then the repo. The signature, not the host, decides.
    pub const fn manifest_urls(self) -> [&'static str; 2] {
        match self {
            Platform::Windows => [
                "https://nomo.gg/update/v1/windows-x86_64.signed",
                "https://raw.githubusercontent.com/KarrixLee/nomo/main/update/v1/windows-x86_64.signed",
            ],
            Platform::Macos => [
                "https://nomo.gg/update/v1/macos-universal.signed",
                "https://raw.githubusercontent.com/KarrixLee/nomo/main/update/v1/macos-universal.signed",
            ],
        }
    }

    /// The published file name of `kind` (`plugin/bin/` and SHA256SUMS, or the release asset).
    pub const fn published_name(self, kind: FileKind) -> &'static str {
        match (self, kind) {
            (Platform::Windows, FileKind::Engine) => "nomo-windows-x86_64.exe",
            (Platform::Windows, FileKind::Desktop) => crate::setup::windows::COMPANION_PUBLISHED,
            (Platform::Macos, FileKind::Engine) => "nomo-darwin",
            (Platform::Macos, FileKind::Desktop) => super::mac_bundle::ZIP,
        }
    }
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

/// One of the two files an update vouches for ([`Platform`] says what each is).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Engine,
    Desktop,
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
    /// The platform whose product it names (checked by [`open`]).
    pub platform: Platform,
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

    /// The download URL: built from the parsed integers, the host enum and the fixed file name only. The Mac
    /// app is a release asset on GitHub (GitHub answers with a redirect to its asset host, which the Mac
    /// download alone follows, and only to GitHub's hosts: `self_update`).
    pub fn file_url(&self, kind: FileKind) -> String {
        let (v, name) = (self.version, self.platform.published_name(kind));
        match (self.files_host, self.platform, kind) {
            (FilesHost::GitHub, Platform::Macos, FileKind::Desktop) => {
                format!("https://github.com/KarrixLee/nomo/releases/download/v{v}/{name}")
            }
            (FilesHost::GitHub, ..) => {
                format!("https://raw.githubusercontent.com/KarrixLee/nomo/v{v}/plugin/bin/{name}")
            }
            (FilesHost::NomoGg, ..) => format!("https://nomo.gg/downloads/v{v}/{name}"),
        }
    }
}

/// Check `envelope`'s signature against `keys`, then parse what it signed, for `platform`. Nothing in the JSON
/// is read before a key has vouched for it.
///
/// # Errors
///
/// The first check that failed ([`Refusal`]).
pub fn open(envelope: &[u8], keys: &[TrustedKey], platform: Platform) -> Result<Manifest, Refusal> {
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
    parse_signed_json(json, signed_by, platform)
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
    parse_signed_json(json, "fuzz", Platform::Windows)
}

/// Parse JSON that a trusted key signed. Only [`open`] calls it, after the signature verified.
///
/// # Errors
///
/// [`Refusal::BadJson`] for the wrong shape, [`Refusal::BadField`] for a value outside its rule.
fn parse_signed_json(
    json: &[u8],
    signed_by: &'static str,
    platform: Platform,
) -> Result<Manifest, Refusal> {
    let raw: RawManifest<'_> = serde_json::from_slice(json).map_err(|_| Refusal::BadJson)?;
    if raw.schema != 1 {
        return Err(Refusal::BadField("schema"));
    }
    if raw.product != platform.product() {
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
        platform,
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
