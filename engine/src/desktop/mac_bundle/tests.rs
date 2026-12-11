//! The shared bundle rules (both `nomo setup`'s install and the self-update use them).

use super::*;

/// Only GitHub's own hosts, over HTTPS, no port and no userinfo: nothing that merely ends like them.
#[test]
fn the_zip_comes_only_from_githubs_exact_hosts() {
    let url = |u: &str| reqwest::Url::parse(u).unwrap();
    for good in [
        "https://github.com/KarrixLee/nomo/releases/download/v2.5.8/nomo-desktop-macos.zip",
        "https://release-assets.githubusercontent.com/github-production/x?sig=1",
        "https://objects.githubusercontent.com/x",
    ] {
        assert!(may_follow(&url(good)), "{good}");
    }
    for bad in [
        "http://github.com/x",
        "http://release-assets.githubusercontent.com/x",
        "https://github.com.evil.example/x",
        "https://evilgithubusercontent.com/x",
        "https://raw.githubusercontent.com/x",
        "https://release-assets.githubusercontent.com:444/x",
        "https://user@github.com/x",
        "https://user:pw@github.com/x",
        "http://127.0.0.1:9/x",
    ] {
        assert!(!may_follow(&url(bad)), "{bad}");
    }
}

/// Production asks for the Developer ID chain, Nomo's team and the identifier, all from the one constant each.
#[test]
fn the_requirement_names_the_team_and_the_identifier() {
    let req = requirement(false);
    for part in [
        "anchor apple generic",
        "identifier \"gg.nomo.desktop\"",
        "certificate leaf[subject.OU] = \"H79Y35YW74\"",
        "certificate 1[field.1.2.840.113635.100.6.2.6] exists",
        "certificate leaf[field.1.2.840.113635.100.6.1.13] exists",
    ] {
        assert!(req.contains(part), "{part}: {req}");
    }
    assert_eq!(requirement(true), "identifier \"gg.nomo.desktop\"");
    assert_eq!(ids::BUNDLE_ID, "gg.nomo.desktop");
}

/// The system folder is the seam's only when seams are read.
#[test]
fn the_system_applications_folder_is_a_seam_only_in_a_developers_build() {
    let env = |k: &str| (k == SYSTEM_APPS_SEAM).then(|| "/tmp/sys".to_owned());
    assert_eq!(system_apps(&env, true), Path::new("/tmp/sys"));
    assert_eq!(system_apps(&env, false), Path::new("/Applications"));
    assert_eq!(
        system_apps(&|_: &str| None, true),
        Path::new("/Applications")
    );
    assert_eq!(
        temp_base(Path::new("/Applications/Nomo Desktop.app")),
        Path::new("/Applications/.Nomo Desktop.app")
    );
}

/// A program's error output is kept to 4 lines of at most [`RUN_LINE_MAX`] characters each, never half a
/// character.
#[cfg(unix)]
#[test]
fn a_failed_programs_lines_are_capped() {
    let script = "printf 'é%.0s' $(seq 300) >&2; printf '\\nshort\\n3\\n4\\n5\\n' >&2; exit 3";
    let why = run("/bin/sh", &["-c".as_ref(), script.as_ref()]).unwrap_err();
    let said = why.split_once(": ").unwrap().1;
    let lines: Vec<&str> = said.split(" / ").collect();
    assert_eq!(lines.len(), 4, "{why}");
    assert_eq!(lines[0].chars().count(), RUN_LINE_MAX, "{why}");
    assert!(lines[0].ends_with('…'), "{why}");
    assert_eq!(lines[1..], ["short", "3", "4"]);
}
