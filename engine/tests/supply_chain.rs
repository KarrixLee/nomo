//! Facts about what the binary is built from, checked on every `cargo test`.

use std::path::PathBuf;

/// build.rs compiled as a module, so its file walk is tested as written, not as re-typed here.
#[path = "../build.rs"]
#[allow(dead_code, reason = "only collect() is used here")]
#[allow(clippy::print_stdout, reason = "build.rs talks to cargo on stdout")]
mod build_script;

fn engine_file(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// HTTP/2 was dropped (owner decision, NOM-227): no `h2` crate may come back through a feature.
#[test]
fn no_http2_in_the_dependency_tree() {
    let lock = engine_file("Cargo.lock");
    assert!(
        !lock.contains("name = \"h2\""),
        "the h2 crate is in Cargo.lock again"
    );
}

/// The engine's only `unsafe` is the audited `sysctl(KERN_PROCARGS2)` call (owner decision, NOM-227):
/// one `#[allow(unsafe_code)]` and one `unsafe {` block, both in `base/procs/macos_argv.rs`.
#[test]
fn unsafe_lives_in_exactly_one_audited_place() {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["src", "tests", "fuzz/fuzz_targets"] {
        if root.join(dir).is_dir() {
            walk(&root.join(dir), &mut files);
        }
    }
    files.push(root.join("build.rs"));
    let code_patterns = [
        "unsafe {",
        "unsafe fn",
        "unsafe impl",
        "unsafe extern",
        "allow(unsafe_code)",
    ];
    let mut hits = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            // This file names the patterns in a string literal.
            if file.ends_with("supply_chain.rs") && code.contains("code_patterns") {
                continue;
            }
            for pattern in code_patterns {
                if code.contains(pattern) && !code.contains(&format!("\"{pattern}\"")) {
                    hits.push(format!(
                        "{}:{}: {}",
                        file.strip_prefix(&root).unwrap().display(),
                        n + 1,
                        line.trim()
                    ));
                }
            }
        }
    }
    assert_eq!(
        hits.len(),
        2,
        "unsafe outside the audited place:\n{}",
        hits.join("\n")
    );
    assert!(
        hits.iter()
            .all(|h| h.starts_with("src/base/procs/macos_argv.rs:")),
        "{}",
        hits.join("\n")
    );
    assert!(engine_file("Cargo.toml").contains("unsafe_code = \"deny\""));
}

/// The crypto crates are pinned exactly: one changes only in a reviewed commit that moves the pin.
#[test]
fn crypto_crates_are_pinned_exactly() {
    let manifest = engine_file("Cargo.toml");
    for krate in ["aes-gcm", "hkdf", "hmac", "sha2", "pbkdf2", "p256"] {
        let line = manifest
            .lines()
            .find(|l| l.starts_with(&format!("{krate} = ")))
            .unwrap_or_else(|| panic!("{krate} is not a direct dependency"));
        assert!(
            line.contains("version = \"="),
            "{krate} is not pinned with '=': {line}"
        );
    }
}

/// The supply-chain policy exists and keeps its teeth: advisories and yanked crates fail, duplicate
/// versions fail, OpenSSL and sysinfo are banned (`cargo deny check` enforces it in CI).
#[test]
fn cargo_deny_policy_is_in_place() {
    let policy = engine_file("deny.toml");
    for rule in [
        "yanked = \"deny\"",
        "multiple-versions = \"deny\"",
        "wildcards = \"deny\"",
        "unknown-git = \"deny\"",
        "crate = \"openssl\"",
        "crate = \"sysinfo\"",
    ] {
        assert!(policy.contains(rule), "deny.toml lost: {rule}");
    }
}

/// The build stamp covers everything that decides what the binary does (review N1): every file under
/// src, the manifest and lock, build.rs itself and the pinned toolchain.
#[test]
fn build_stamp_inputs_are_complete() {
    let script = engine_file("build.rs");
    for input in [
        "\"Cargo.toml\"",
        "\"Cargo.lock\"",
        "\"build.rs\"",
        "\"../rust-toolchain.toml\"",
        "collect(Path::new(\"src\")",
    ] {
        assert!(script.contains(input), "build.rs no longer stamps {input}");
    }
    assert!(
        !script.contains("extension().is_some_and(|e| e == \"rs\")"),
        "only .rs files are stamped"
    );
}

/// Finder and editor droppings (`.DS_Store`, vim's `.x.rs.swp`, emacs's `x.rs~` and `#x.rs#`) do not
/// change what the binary does, so they must not change the stamp (a changed stamp evicts the installed
/// helper: re-review nit 3).
#[test]
fn build_stamp_ignores_finder_and_editor_files() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("stamp-walk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub/.hidden")).unwrap();
    for name in [
        "a.rs",
        "sub/b.rs",
        "sub/asset.txt",
        ".DS_Store",
        "sub/.DS_Store",
        "sub/.b.rs.swp",
        "a.rs~",
        "#a.rs#",
        "sub/.hidden/c.rs",
    ] {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    let mut found = Vec::new();
    build_script::collect(&dir, &mut found);
    let mut found: Vec<String> = found
        .iter()
        .map(|p| p.strip_prefix(&dir).unwrap().display().to_string())
        .collect();
    found.sort();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(found, ["a.rs", "sub/asset.txt", "sub/b.rs"]);
}
