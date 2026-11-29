//! Facts about what the binary is built from, checked on every `cargo test`.

use std::path::PathBuf;

fn engine_file(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// HTTP/2 was dropped (owner decision, NOM-227): no `h2` crate may come back through a feature.
#[test]
fn no_http2_in_the_dependency_tree() {
    let lock = engine_file("Cargo.lock");
    assert!(!lock.contains("name = \"h2\""), "the h2 crate is in Cargo.lock again");
}
