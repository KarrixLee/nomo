//! What dyld loads when the binary starts, checked on every `cargo test` (NOM-244).
//!
//! Every hook starts this binary. Linking `CoreFoundation` (or `CoreServices`, which pulls it in) made dyld
//! load about 704 libraries and run 409 initialisers at every start, +1.25 ms per hook, for a watcher only
//! the helper ran. The folder watch is kqueue now (base/watch.rs); this test fails if any dependency brings
//! a framework back.
//!
//! Two checks, because what a start loads also depends on the machine: on a GitHub macOS 26 runner even
//! `/usr/bin/true`, which links libSystem alone, loads 1,155 libraries and 436 frameworks.
//! - What the binary LINKS (`otool -L`): never a `.framework`.
//! - What a start LOADS, against this test's own executable on the same machine (a Rust program built by the
//!   same toolchain with none of the engine's dependencies; system binaries such as `/usr/bin/true` ignore
//!   `DYLD_PRINT_LIBRARIES` under SIP): nothing more, give or take libiconv and its libcharset.

#![cfg(target_os = "macos")]

use std::collections::BTreeSet;
use std::process::Command;

/// The images dyld loads to start `program args`, as dyld itself reports them, without its own path.
fn loaded_images(program: &str, args: &[&str]) -> BTreeSet<String> {
    let out = Command::new(program)
        .args(args)
        .env("DYLD_PRINT_LIBRARIES", "1")
        .output()
        .unwrap_or_else(|e| panic!("run {program}: {e}"));
    assert!(out.status.success(), "{program} failed: {out:?}");
    let images: BTreeSet<String> = String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|l| l.starts_with("dyld["))
        .filter_map(|l| l.rsplit_once("> ").map(|(_, path)| path.to_owned()))
        .filter(|path| path != program)
        .collect();
    assert!(
        !images.is_empty(),
        "dyld printed nothing for {program}: the check would pass blind"
    );
    images
}

#[test]
fn the_binary_links_no_apple_framework() {
    let out = Command::new("otool")
        .args(["-L", env!("CARGO_BIN_EXE_nomo")])
        .output()
        .expect("otool (Xcode command line tools) must be installed");
    assert!(out.status.success(), "otool -L failed: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let linked: Vec<&str> = text.lines().skip(1).map(str::trim).collect();
    assert!(!linked.is_empty(), "otool listed nothing: {text}");
    let frameworks: Vec<&&str> = linked
        .iter()
        .filter(|l| l.contains(".framework/"))
        .collect();
    assert!(
        frameworks.is_empty(),
        "nomo links {frameworks:?}: a dependency linked a framework (CoreFoundation costs every hook about \
         1.25 ms, NOM-244)"
    );
}

#[test]
fn a_start_loads_nothing_a_plain_rust_program_does_not() {
    let nomo = loaded_images(env!("CARGO_BIN_EXE_nomo"), &["--version"]);
    let me = std::env::current_exe().expect("this test's executable");
    let plain = loaded_images(&me.to_string_lossy(), &["--list"]);
    let allowed =
        |path: &str| path.ends_with("/libiconv.2.dylib") || path.ends_with("/libcharset.1.dylib");
    let extra: Vec<&String> = nomo
        .difference(&plain)
        .filter(|path| !allowed(path))
        .collect();
    assert!(
        extra.is_empty(),
        "a start of nomo loads {} image(s) a plain Rust program does not, e.g. {:?} (NOM-244)",
        extra.len(),
        extra.first()
    );
}
