//! A release-built engine ignores the test seams (NOM-388); a developer's build (`NOMO_DEV_BUILD=1`, the spec
//! suite's) honours them. `cargo test` builds the binary the way its environment says, so this checks
//! whichever kind it got, and CI's plain `cargo test` is the release kind.

mod support;

/// `NOMO_TEST_PANIC=--version` makes `nomo --version` panic (exit 0, empty stdout) in a developer's build
/// only; a release prints its version as if the variable were not there.
#[test]
fn the_panic_seam_works_in_a_developers_build_only() {
    let sandbox = support::Sandbox::new("release-seams");
    let out = sandbox
        .nomo()
        .arg("--version")
        .env("NOMO_TEST_PANIC", "--version")
        .output()
        .unwrap_or_else(|e| panic!("run nomo: {e}"));
    assert!(out.status.success(), "{out:?}");
    let printed = String::from_utf8_lossy(&out.stdout);
    if nomo::hook::shim_upkeep::DEV_BUILD {
        assert_eq!(printed, "", "a developer's build honours the seam");
    } else {
        assert_eq!(
            printed.trim_end(),
            nomo::base::version::PLUGIN_VERSION,
            "a release ignores the seam"
        );
    }
}
