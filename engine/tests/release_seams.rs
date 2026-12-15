//! A release-built engine ignores the test seams (NOM-388, NOM-389); a developer's build (`NOMO_DEV_BUILD=1`,
//! the spec suite's) honours them. `cargo test` builds the binary the way its environment says, so this
//! checks whichever kind it got, and CI's plain `cargo test` is the release kind.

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

/// NOM-389: the seams named before the `TEST` rule (`UNNAMED_SEAMS`: the timings, the services, the outbox,
/// the relay `nomo pair` uses…) read as unset in a release build, as set in a developer's. `process_env` is
/// the engine's one reader of the environment and this test links the same library, built the same way, so a
/// copy of this test started with every one of them set reads them as the engine would.
#[test]
fn the_unnamed_seams_work_in_a_developers_build_only() {
    use nomo::base::paths::{UNNAMED_SEAMS, process_env};
    // Not a seam, so either kind of build reads it.
    const CHILD: &str = "RELEASE_SEAMS_UNNAMED_CHILD";
    const NAME: &str = "the_unnamed_seams_work_in_a_developers_build_only";
    if process_env(CHILD).is_some() {
        for name in UNNAMED_SEAMS {
            assert_eq!(
                process_env(name).is_some(),
                nomo::hook::shim_upkeep::DEV_BUILD,
                "{name}"
            );
        }
        return;
    }
    let exe = std::env::current_exe().unwrap_or_else(|e| panic!("this test's path: {e}"));
    let mut child = std::process::Command::new(exe);
    child
        .args(["--exact", NAME, "--test-threads=1"])
        .env(CHILD, "1");
    for name in UNNAMED_SEAMS {
        child.env(name, "1");
    }
    let out = child
        .output()
        .unwrap_or_else(|e| panic!("run this test again: {e}"));
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{printed}");
    assert!(printed.contains("1 passed"), "the copy ran it: {printed}");
}
