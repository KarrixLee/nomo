//! What dyld loads when the binary starts, checked on every `cargo test` (NOM-244).
//!
//! Every hook starts this binary. Linking `CoreFoundation` (or `CoreServices`, which pulls it in) made dyld load
//! about 704 libraries and run 409 initialisers at every start, +1.25 ms per hook, for a watcher only the
//! helper ran. The folder watch is kqueue now (base/watch.rs); this test fails if any dependency brings
//! those frameworks back.

#![cfg(target_os = "macos")]

/// The libraries `nomo --version` loads, as dyld itself reports them.
fn loaded_libraries() -> Vec<String> {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_nomo"))
        .arg("--version")
        .env("DYLD_PRINT_LIBRARIES", "1")
        .output()
        .expect("run nomo --version");
    assert!(out.status.success(), "nomo --version failed: {out:?}");
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|l| l.contains("dyld"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_start_loads_no_apple_framework() {
    let libraries = loaded_libraries();
    assert!(
        !libraries.is_empty(),
        "dyld printed nothing: the check would pass blind"
    );
    let frameworks: Vec<&String> = libraries
        .iter()
        .filter(|l| l.contains(".framework/"))
        .collect();
    assert!(
        frameworks.is_empty(),
        "a start of nomo loads {} framework(s), e.g. {:?}: a dependency linked one (CoreFoundation costs \
         every hook about 1.25 ms, NOM-244)",
        frameworks.len(),
        frameworks.first()
    );
    // libSystem and its parts only (84 libraries when this test was written); a jump means a new link.
    assert!(
        libraries.len() < 150,
        "a start of nomo loads {} libraries",
        libraries.len()
    );
}
