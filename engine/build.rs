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

#![expect(
    clippy::disallowed_methods,
    reason = "the build script reads cargo's and the builder's environment at build time, never a user's"
)]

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
    // DLL imports in turn (shell32 brings user32, gdi32 and imm32; oleaut32 brings combase). Both came with
    // sysinfo: shell32 for the `CommandLineToArgvW` its command-line refresh calls, oleaut32 for windows-result's
    // rich error text (`GetErrorInfo`, which an HRESULT error path can still call). sysinfo left the shipped build
    // (AV audit item 1), but windows-result still comes with process-wrap's `windows`, and a dependency may still
    // name shell32: both stay delay-loaded, so whichever is still imported costs no start (an unused one is
    // only a linker note).
    // Delay-loaded, each maps on its first call instead (NOM-343's runner measurement: 13.1 -> 8.3 ms per
    // start). Only these two, because both are KnownDLLs: Windows maps them from System32 whatever the
    // search path. The delay-load helper loads with `LoadLibraryExA(name, NULL, 0)`, and the dependent-load
    // flag is not documented to cover it, so a delay-loaded pdh or powrprof could be picked up beside the
    // exe: those two stay static. `delayimp.lib` is MSVC's delay-load helper. Nomo Desktop starts once per
    // sign-in and delay-loads nothing. tools/check-windows-imports.sh accepts no delay-load outside this list.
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
        link_app_icon(&target("CARGO_MANIFEST_DIR"), &target("OUT_DIR"));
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

    plugin_table(&target("CARGO_MANIFEST_DIR"), &target("OUT_DIR"));
}

/// `plugin_files.rs` in `OUT_DIR` (NOM-378): the plugin folder as the build sees it, without `bin/`, as a table of
/// `include_bytes!` the Windows engine carries (`setup::engine_copy`, `nomo setup --from-engine`). Every tracked
/// file belongs in it, dotfiles included (the Mac app's copy is `git archive`'s, and `engine_copy`'s test holds the
/// table to `git ls-files plugin`). rustc tracks each file's bytes; cargo reruns this when a file is added or
/// removed below the top level ([`walk_plugin`]). Not in the build stamp, like every file outside engine/:
/// tools/check-shipped-binaries.sh holds a release's plugin/ to the binaries commit's instead.
#[cfg_attr(
    not(test),
    expect(
        clippy::panic,
        reason = "a build script fails the build on the builder, never on a user's machine"
    )
)]
fn plugin_table(manifest_dir: &str, out_dir: &str) {
    let root = Path::new(manifest_dir).join("../plugin");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let mut files = Vec::new();
    let mut problems = Vec::new();
    walk_plugin(&root, &root.join("bin"), &mut files, &mut problems);
    // The Windows engine must carry a whole copy, exactly the files: Nomo Desktop has no other source for
    // `~/.nomo` there. Elsewhere the table is only the tests'.
    assert!(
        !windows || problems.is_empty(),
        "the plugin copy cannot be read whole: {}",
        problems.join("; ")
    );
    let mut table: Vec<(String, String)> = files
        .iter()
        .filter_map(|file| {
            let rel = file.strip_prefix(&root).ok()?.to_string_lossy();
            Some((
                rel.replace(std::path::MAIN_SEPARATOR, "/"),
                file.display().to_string(),
            ))
        })
        .collect();
    table.sort();
    for needed in [".claude-plugin/plugin.json", "scripts/run.sh"] {
        assert!(
            !windows || table.iter().any(|(rel, _)| rel == needed),
            "{} has no {needed}: the Windows engine carries the plugin copy",
            root.display()
        );
    }
    let rows: Vec<String> = table
        .iter()
        .map(|(rel, path)| format!("    ({rel:?}, include_bytes!({path:?})),\n"))
        .collect();
    let rows = rows.concat();
    let code = format!(
        "// Generated by build.rs (plugin_table): plugin/ without bin/.\n\
         #[cfg(any(windows, test))]\npub const FILES: &[(&str, &[u8])] = &[\n{rows}];\n\
         #[cfg(not(any(windows, test)))]\npub const FILES: &[(&str, &[u8])] = &[];\n"
    );
    let out = Path::new(out_dir).join("plugin_files.rs");
    if let Err(e) = fs::write(&out, code) {
        panic!("could not write {}: {e}", out.display());
    }
}

/// Finder's and Explorer's droppings: never part of the plugin.
const OS_DROPPINGS: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

/// Every file under `dir` but `bin` (what builds write into) and [`OS_DROPPINGS`], into `files`. A link is never
/// followed, and it and any read error go into `problems`, never silently left out.
///
/// Every folder and file found is a `rerun-if-changed`: cargo scans a folder whole, so a file added or removed
/// below the top level reruns this. Not `plugin/` itself, whose scan takes in `bin/`, which `tools/dev-bin.sh` and the
/// release workflow write after each build (measured: a rebuild every time).
// ponytail: a new top-level entry of plugin/ is not noticed until something else reruns this (a clean CI build
// always does); watching plugin/ itself costs a rebuild per binary copy.
fn walk_plugin(dir: &Path, bin: &Path, files: &mut Vec<PathBuf>, problems: &mut Vec<String>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return problems.push(format!("{}: {e}", dir.display())),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                problems.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        let path = entry.path();
        // Before the type: `bin/` is never read, whatever it is (a link to a build folder included).
        if path == bin {
            continue;
        }
        println!("cargo:rerun-if-changed={}", path.display());
        match entry.file_type() {
            Err(e) => problems.push(format!("{}: {e}", path.display())),
            Ok(kind) if kind.is_symlink() => {
                problems.push(format!("{}: a symbolic link", path.display()));
            }
            Ok(kind) if kind.is_dir() => walk_plugin(&path, bin, files, problems),
            Ok(_) => {
                if !OS_DROPPINGS.iter().any(|d| entry.file_name() == *d) {
                    files.push(path);
                }
            }
        }
    }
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

/// Nomo Desktop's app icon (NOM-341): Explorer, the Start-menu shortcut and Task Manager show it instead of
/// the generic program icon. A compiled resource file written here from the `.ico`, which link.exe takes like
/// any input (it runs cvtres itself): no rc.exe to find in the Windows SDK, no crate. Beside the manifest.
// Not under test: clippy lets tests panic (tests/supply_chain.rs compiles this file as a module).
#[cfg_attr(
    not(test),
    expect(
        clippy::panic,
        reason = "a build script fails the build on the builder, never on a user's machine"
    )
)]
fn link_app_icon(manifest_dir: &str, out_dir: &str) {
    let ico_path = Path::new(manifest_dir).join("src/bin/nomo-desktop/glyphs/app-icon.ico");
    let Some(res) = fs::read(&ico_path).ok().and_then(|ico| icon_res(&ico)) else {
        panic!(
            "{} is missing or not an .ico (glyphs/app_icon.py writes it)",
            ico_path.display()
        );
    };
    let res_path = Path::new(out_dir).join("nomo-desktop-icon.res");
    if let Err(e) = fs::write(&res_path, res) {
        panic!("could not write {}: {e}", res_path.display());
    }
    println!(
        "cargo:rustc-link-arg-bin=nomo-desktop={}",
        res_path.display()
    );
}

/// `N` little-endian bytes of `bytes` at `at`, when there are that many.
fn le<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

/// A `.ico` file as a resource file (`.res`, the layout rc.exe writes): one `RT_ICON` per frame and the
/// `RT_GROUP_ICON` (id 1, the program's icon) that lists them. `None`: not a well-formed `.ico`.
fn icon_res(ico: &[u8]) -> Option<Vec<u8>> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const EN_US: u16 = 0x0409;
    // Reserved 0, type 1 (icon), then the frame count.
    if u16::from_le_bytes(le(ico, 0)?) != 0 || u16::from_le_bytes(le(ico, 2)?) != 1 {
        return None;
    }
    let count = u16::from_le_bytes(le(ico, 4)?);
    let mut res = Vec::new();
    // Every .res opens with an empty entry.
    res_entry(&mut res, [0, 0], 0, 0, &[])?;
    let mut group = vec![0, 0, 1, 0];
    group.extend(count.to_le_bytes());
    for id in 1..=count {
        // ICONDIRENTRY: width, height, colours, reserved, planes, bit count (the 8 bytes the group entry keeps), then
        // the frame's size and its offset in the file; the group entry has the size and the frame's id instead.
        let at = 6 + 16 * usize::from(id - 1);
        let entry: [u8; 8] = le(ico, at)?;
        let size = usize::try_from(u32::from_le_bytes(le(ico, at + 8)?)).ok()?;
        let offset = usize::try_from(u32::from_le_bytes(le(ico, at + 12)?)).ok()?;
        let frame = ico.get(offset..offset.checked_add(size)?)?;
        res_entry(&mut res, [RT_ICON, id], 0x1010, EN_US, frame)?;
        group.extend(entry);
        group.extend(u32::try_from(size).ok()?.to_le_bytes());
        group.extend(id.to_le_bytes());
    }
    res_entry(&mut res, [RT_GROUP_ICON, 1], 0x1030, EN_US, &group)?;
    Some(res)
}

/// One resource: the 32-byte header for an ordinal type and name (`[type, name]`), then `data`, padded to 4 bytes.
/// `None` for data a resource cannot hold (4 GiB or more): the build fails rather than write a wrong size.
fn res_entry(
    res: &mut Vec<u8>,
    [kind, name]: [u16; 2],
    flags: u16,
    lang: u16,
    data: &[u8],
) -> Option<()> {
    let size = u32::try_from(data.len()).ok()?;
    res.extend(size.to_le_bytes());
    res.extend(32u32.to_le_bytes());
    for id in [kind, name] {
        res.extend(0xFFFFu16.to_le_bytes());
        res.extend(id.to_le_bytes());
    }
    res.extend(0u32.to_le_bytes()); // data version
    res.extend(flags.to_le_bytes());
    res.extend(lang.to_le_bytes());
    res.extend(0u32.to_le_bytes()); // version
    res.extend(0u32.to_le_bytes()); // characteristics
    res.extend_from_slice(data);
    res.resize(res.len().next_multiple_of(4), 0);
    Some(())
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
