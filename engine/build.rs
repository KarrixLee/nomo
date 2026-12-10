//! Compile-time facts the engine reports about itself (plan 5.4 and deliberate difference D5).
//!
//! - `NOMO_PLUGIN_VERSION`: the contents of `engine/VERSION`, which the release tooling writes from
//!   `plugin/.claude-plugin/plugin.json`. No file means an unbuilt development run, which reports the
//!   `0.0.0-dev` sentinel exactly like the unbundled TypeScript engine: the lowest version there is, so a
//!   dev build never evicts an installed helper.
//! - `NOMO_BUILD_STAMP`: FNV-1a over every source file and the lock file, in base 36. The TypeScript
//!   hook hashed the helper bundle on every event to notice "same version, rebuilt" (D5); the stamp is
//!   the same fact baked in once, so the hook reads nothing. Content-derived on purpose (not a clock),
//!   so two checkouts of one commit agree and do not evict each other's helper.
//! - `NOMO_OS_ARCH`: the target's OS and CPU as `std::env::consts` names them (`macos-aarch64`,
//!   `linux-x86_64`, `windows-x86_64`, ...), the plaintext `x-cc-os` header (NOM-318). Read here so the
//!   header is one compile-time constant: `std::env::consts` values can't be joined in a `const`.

use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    // `rerun-if-changed` on a path that does not exist makes cargo rerun this script on EVERY build (and so
    // rebuild the crate: every `cargo fuzz run`, every test build). VERSION exists only while the build
    // scripts run, so it is watched only when present; its appearance is signalled by `NOMO_VERSION`,
    // which tools/dev-bin.sh and engine/build-release.sh export beside the file they write.
    if Path::new("VERSION").exists() {
        println!("cargo:rerun-if-changed=VERSION");
    }
    println!("cargo:rerun-if-env-changed=NOMO_VERSION");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../rust-toolchain.toml");

    let version = match fs::read_to_string("VERSION") {
        Ok(text) => {
            let v = text.trim();
            // A malformed stamp would ship a version the phone gates features on; fail the build loudly
            // instead (build scripts may panic: this runs on the builder, never on a user's machine).
            assert!(
                !v.is_empty()
                    && v.split('.')
                        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
                "engine/VERSION must be plain dotted numbers such as 2.5.4, found {v:?}"
            );
            v.to_owned()
        }
        Err(_) => "0.0.0-dev".to_owned(),
    };
    // The trigger must name the file it announces, or a stale binary could carry the wrong version.
    if let Ok(announced) = std::env::var("NOMO_VERSION") {
        assert!(
            announced == version,
            "NOMO_VERSION={announced:?} but engine/VERSION reads {version:?}: export NOMO_VERSION only beside the file"
        );
    }
    println!("cargo:rustc-env=NOMO_PLUGIN_VERSION={version}");

    // Cargo always sets both for a build script; an empty value would only make a tag the worker ignores.
    let target = |key| std::env::var(key).unwrap_or_default();
    println!(
        "cargo:rustc-env=NOMO_OS_ARCH={}-{}",
        target("CARGO_CFG_TARGET_OS"),
        target("CARGO_CFG_TARGET_ARCH")
    );

    // `NOMO_DEV_BUILD=1` marks a developer's build (tools/dev-bin.sh sets it; build-release.sh and the
    // release workflow never do). A dev build never rewrites the user's real hook shim when it is run by
    // hand from a checkout (hook/shim_upkeep.rs), unless `NOMO_DEV_UPKEEP=1` asks it to (sandboxes only).
    println!("cargo:rerun-if-env-changed=NOMO_DEV_BUILD");
    let dev = std::env::var("NOMO_DEV_BUILD").is_ok_and(|v| v == "1");
    println!(
        "cargo:rustc-env=NOMO_DEV_BUILD={}",
        if dev { "1" } else { "0" }
    );

    // Windows, both binaries (NOM-349): `/DEPENDENTLOADFLAG:0x800` (LOAD_LIBRARY_SEARCH_SYSTEM32) makes the
    // loader look for every STATIC import in System32 only, never beside the exe, so a userenv.dll or pdh.dll
    // planted next to nomo.exe is never loaded (Windows 10 1607+; older systems ignore the field). Linker
    // only. tools/check-windows-imports.sh reads it back from the load config.
    //
    // `nomo` only: every hook starts it, and the loader maps each static import at every start, with what that
    // DLL imports in turn (shell32 brings user32, gdi32 and imm32; oleaut32 brings combase). Both are there for
    // sysinfo: shell32 for the `CommandLineToArgvW` its command-line refresh calls (which the engine never asks
    // for since NOM-374: base/procs/windows_direct.rs reads command lines itself), oleaut32 for windows-result's
    // rich error text (`GetErrorInfo`, which an HRESULT error path can still call).
    // Delay-loaded, each maps on its first call instead (NOM-343's runner measurement: 13.1 -> 8.3 ms per
    // start). Only these two, because both are KnownDLLs: Windows maps them from System32 whatever the
    // search path. The delay-load helper loads with `LoadLibraryExA(name, NULL, 0)`, and the dependent-load
    // flag is not documented to cover it, so a delay-loaded pdh or powrprof could be picked up beside the
    // exe: those two stay static. `delayimp.lib` is MSVC's delay-load helper. Nomo Desktop starts once per
    // sign-in and delay-loads nothing. tools/check-windows-imports.sh expects exactly this list.
    if target("CARGO_CFG_TARGET_OS") == "windows" && target("CARGO_CFG_TARGET_ENV") == "msvc" {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        for dll in ["shell32.dll", "oleaut32.dll"] {
            println!("cargo:rustc-link-arg-bin=nomo=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bin=nomo=delayimp.lib");
        // Nomo Desktop only (NOM-339): its manifest makes it per-monitor DPI aware, so Windows hands its tray
        // icon the glyph frame for the screen's scaling (24 px at 150%, 32 px at 200%) instead of stretching the
        // 16 px one, and draws its menu sharp. link.exe embeds it itself: no resource compiler, no crate.
        let manifest = Path::new(&target("CARGO_MANIFEST_DIR"))
            .join("src/bin/nomo-desktop/nomo-desktop.manifest");
        println!("cargo:rustc-link-arg-bin=nomo-desktop=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=nomo-desktop=/MANIFESTINPUT:{}",
            manifest.display()
        );
        // Nomo Desktop's link map (NOM-371), for release-build.yml's `desktop-no-aws-lc` step: every symbol
        // link.exe kept, so any `aws_lc_` in it means AWS-LC got linked in (it once cost 662 KB). Beside the exe
        // (`target/<triple>/release/nomo-desktop.map`, the profile folder above OUT_DIR's `build`), never copied
        // to plugin/bin. A separate file: the exe's bytes do not change. Release builds only: `cargo test` links
        // the bin and its test exe at once, and both would write the one map.
        let out_dir = target("OUT_DIR");
        let profile_dir = Path::new(&out_dir)
            .ancestors()
            .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
            .and_then(Path::parent);
        if let (Some(dir), "release") = (profile_dir, target("PROFILE").as_str()) {
            println!(
                "cargo:rustc-link-arg-bin=nomo-desktop=/MAP:{}",
                dir.join("nomo-desktop.map").display()
            );
        }
    }

    let mut files = Vec::new();
    collect(Path::new("src"), &mut files);
    // Everything that decides what the binary does: every file under src (not only .rs: an
    // `include_str!` asset changes the build too), the manifest and lock, this script, and the pinned
    // compiler (review N1).
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "../rust-toolchain.toml",
    ] {
        files.push(PathBuf::from(file));
    }
    files.sort();
    let mut hash: u32 = 0x811c_9dc5;
    for file in &files {
        // The path is hashed too, so moving code between files is a different build. Always with `/`, so
        // a Windows build stamps the same tree as tools/source-stamp.pl and as macOS and Linux do.
        for byte in file
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
            .bytes()
            .chain(fs::read(file).unwrap_or_default())
        {
            hash ^= u32::from(byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
    }
    println!("cargo:rustc-env=NOMO_BUILD_STAMP={}", base36(hash));
}

/// Every file under `dir` except Finder and editor droppings (`.DS_Store` and any other dotfile or
/// dot-directory, vim's `.x.swp`, emacs's `x~` and `#x#`): they do not change the build, and a changed
/// stamp would evict the installed helper.
pub fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.')
            || name.ends_with('~')
            || (name.starts_with('#') && name.ends_with('#'))
        {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn base36(mut n: u32) -> String {
    let mut out = Vec::new();
    loop {
        out.extend(char::from_digit(n % 36, 36));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.iter().rev().collect()
}
