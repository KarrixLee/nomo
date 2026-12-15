//! `PLUGIN_VERSION`, numeric version compare, build stamp (`shared.ts` `PLUGIN_VERSION`, `versionCore`,
//! `watchdogVersionOutranks`, `watchdogBuildDiffers`, `watchdogBuildStamp`).

use super::jsstr::js_trim;

/// The plugin version this build reports everywhere: `x-cc-version`, the blob's `pluginVersion`, records,
/// the pidfile, outbox frames, `status`. Plain dotted numbers from `engine/VERSION`, or the `0.0.0-dev`
/// sentinel for an unbuilt development run (never a `-rust` suffix: the phone would hide features).
pub const PLUGIN_VERSION: &str = env!("NOMO_PLUGIN_VERSION");

/// This computer's OS and CPU as `std::env::consts` names them (`macos-aarch64`, `linux-x86_64`,
/// `windows-x86_64`, ...): the plaintext `x-cc-os` header sent beside `x-cc-version`, so the worker can count
/// computers by OS (NOM-318). Not secret, never in a sealed blob. The build target's, fixed at compile time.
pub const OS_ARCH: &str = env!("NOMO_OS_ARCH");

/// This build's identity beyond the version (D5): content-derived at compile time, so a rebuild under
/// an unchanged version still replaces a helper running the old code.
pub const BUILD_STAMP: &str = env!("NOMO_BUILD_STAMP");

/// A plugin version as it goes into `x-cc-version`: this build's, or the one stored in an outbox frame by
/// whichever hook wrote it. Validated once (1–64 of `[A-Za-z0-9_.+-]`, the frame rule from NOM-235 L3),
/// so no header can ever carry a space, a newline or an injected field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginVersion(String);

impl PluginVersion {
    pub fn parse(v: &str) -> Option<Self> {
        let ok = (1..=64).contains(&v.len())
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'));
        ok.then(|| Self(v.to_owned()))
    }

    /// This build's [`PLUGIN_VERSION`] (plain dotted numbers or `0.0.0-dev`, checked by `build.rs`).
    pub fn current() -> Self {
        Self(PLUGIN_VERSION.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A version's numeric core (`"2.5.4+codex.1"` and `"0.0.0-dev"` → `[2,5,4]` and `[0,0,0]`), or `None`
/// when it is not plain dotted numbers. Components are JS numbers (f64), so a component past 2^53 rounds
/// exactly as TypeScript's `Number(p)` did.
pub fn version_core(v: &str) -> Option<Vec<f64>> {
    let core = js_trim(v)
        .split('+')
        .next()
        .unwrap_or("")
        .split('-')
        .next()
        .unwrap_or("");
    if core.is_empty() {
        return None;
    }
    core.split('.')
        .map(|p| {
            if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
                p.parse::<f64>().ok()
            } else {
                None
            }
        })
        .collect()
}

/// A macOS app bundle's `CFBundleShortVersionString` (`<app>/Contents/Info.plist`, XML, as Cursor's app and Nomo
/// Desktop's ship it): `None` when unreadable or not a plain version (at most 32 of `[A-Za-z0-9.-]`).
pub fn bundle_version(app: &std::path::Path) -> Option<String> {
    bundle_string(app, "CFBundleShortVersionString").filter(|v| v.len() <= 32)
}

/// The string value of `key` in a macOS app bundle's `<app>/Contents/Info.plist` (XML): `None` when unreadable
/// or not plain (at most 255 of `[A-Za-z0-9.-]`, which a version or a bundle identifier is). Unsigned: what it
/// says is only as good as whoever wrote the bundle.
pub fn bundle_string(app: &std::path::Path, key: &str) -> Option<String> {
    let plist =
        super::fsx::read_limited(&app.join("Contents").join("Info.plist"), 256 * 1024).ok()?;
    let after = plist.split(&format!("<key>{key}</key>")).nth(1)?;
    let value = after
        .trim_start()
        .strip_prefix("<string>")?
        .split("</string>")
        .next()?;
    let ok = !value.is_empty()
        && value.len() <= 255
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    ok.then(|| value.to_owned())
}

/// May a build stamped `mine` evict a live helper stamped `incumbent`? The ONLY place versions are
/// ordered, and every rule is fail-safe (when in doubt, leave the running helper alone):
/// - incumbent version absent (a bare-pid pidfile from a pre-stamp build) → older by construction → yes;
/// - both parse → numeric, component by component, missing components are 0 (`2.10` beats `2.9`);
/// - either unparseable → no (evicting on a version we cannot read is how an eviction loop starts);
/// - equal → no (the same-version rebuild case is the build stamp's job).
pub fn version_outranks(mine: &str, incumbent: Option<&str>) -> bool {
    let Some(incumbent) = incumbent else {
        return true;
    };
    let (Some(a), Some(b)) = (version_core(mine), version_core(incumbent)) else {
        return false;
    };
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0.0),
            b.get(i).copied().unwrap_or(0.0),
        );
        if x > y {
            return true;
        }
        if x < y {
            return false;
        }
    }
    false
}

/// Do two build stamps describe different builds? Only when both are known and differ: an unknown stamp
/// falls back to the version rule, because guessing "different" would SIGTERM the helper on every hook.
pub fn build_differs(incumbent: Option<&str>, current: Option<&str>) -> bool {
    matches!((incumbent, current), (Some(a), Some(b)) if a != b)
}

/// FNV-1a 32-bit (offset 0x811c9dc5, prime 0x01000193) of `bytes`, in base 36: the TypeScript helper's
/// build-stamp algorithm (over its bundle) and the one `build.rs` bakes in over the sources. Pure; the
/// unbounded file reader TypeScript had is deliberately not ported (the stamp is compiled in, D5).
pub fn fnv1a_base36(bytes: &[u8]) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in bytes {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let mut digits = Vec::new();
    loop {
        digits.extend(char::from_digit(hash % 36, 36));
        hash /= 36;
        if hash == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn os_arch_is_the_running_targets_os_and_cpu() {
        assert_eq!(
            OS_ARCH,
            format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
        );
    }

    #[test]
    fn version_vectors() {
        for r in rows("m2-version.json") {
            let name = str_at(&r, "/name");
            let input = &r["input"];
            let expected = &r["expected"];
            if name.starts_with("versionCore") {
                let got = version_core(input["version"].as_str().unwrap());
                let want: Option<Vec<f64>> = expected["core"]
                    .as_array()
                    .map(|a| a.iter().map(|n| n.as_f64().unwrap()).collect());
                assert_eq!(got, want, "{name}");
            } else if name.starts_with("outranks") {
                assert_eq!(
                    version_outranks(input["mine"].as_str().unwrap(), input["incumbent"].as_str()),
                    expected["outranks"].as_bool().unwrap(),
                    "{name}"
                );
            } else if name.starts_with("buildDiffers") {
                assert_eq!(
                    build_differs(input["incumbent"].as_str(), input["current"].as_str()),
                    expected["differs"].as_bool().unwrap(),
                    "{name}"
                );
            } else if name.starts_with("buildStamp") {
                // TypeScript stamps a readable file; an unreadable one has no stamp (nothing to hash here).
                let got = input["contentHex"]
                    .as_str()
                    .map(|h| fnv1a_base36(&crate::crypto::from_hex(h).unwrap()));
                assert_eq!(got.as_deref(), expected["stamp"].as_str(), "{name}");
            }
        }
    }

    #[test]
    fn header_versions_are_validated() {
        for ok in ["2.5.4", "0.0.0-dev", "2.5.4+codex.1", "1_2"] {
            assert_eq!(
                PluginVersion::parse(ok).map(|v| v.as_str().to_owned()),
                Some(ok.to_owned())
            );
        }
        for bad in [
            "",
            "2.5.4\r\nx-cc-role: watchdog",
            "2.5 4",
            "v/2",
            &"9".repeat(65),
        ] {
            assert!(PluginVersion::parse(bad).is_none(), "{bad:?}");
        }
        assert_eq!(PluginVersion::current().as_str(), PLUGIN_VERSION);
    }

    #[test]
    fn baked_in_identity_is_well_formed() {
        assert!(version_core(PLUGIN_VERSION).is_some(), "{PLUGIN_VERSION}");
        assert!(!PLUGIN_VERSION.contains("rust"));
        assert!(!BUILD_STAMP.is_empty() && BUILD_STAMP.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    /// AG-37: a build with no `engine/VERSION` reports the dev sentinel (the TypeScript engine's unbundled
    /// run did the same, and the real worker refuses it, so such a build is dev-only). `cargo test` never
    /// writes the file; only `engine/build-release.sh` and `tools/dev-bin.sh` do, around their own build.
    #[test]
    fn unstamped_build_reports_the_dev_sentinel() {
        if option_env!("NOMO_VERSION").is_none() {
            assert_eq!(PLUGIN_VERSION, "0.0.0-dev");
        }
    }
}
