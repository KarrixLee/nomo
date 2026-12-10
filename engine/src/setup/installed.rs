//! Is an agent's Nomo plugin really installed? Evidence only, never a guess from a folder: the same signal
//! setup's uninstall acts on. For setup's own "installed" check and uninstall (#131). Claude Code's check is
//! `agents::claude::nomo_plugin` (#131).

use std::path::Path;

use super::opencode::{MARK, STUB_PROOF};
use crate::base::fsx;
use crate::base::paths::{EnvLookup, opencode_stub_paths};

/// Far above any real stub.
const LIMIT: usize = 4 * 1024 * 1024;

/// OpenCode's global Nomo stub: `<config>/opencode/plugins/nomo.js` (or the pre-2026-08-19 `plugin/nomo.js`,
/// which OpenCode still loads), carrying Nomo's proof: the installer's mark or a re-export of a Nomo
/// `dist/opencode.js`. Exactly what `nomo-ai uninstall --opencode` would remove. A project's own
/// `.opencode/` stub is not looked at: it runs only inside that project.
///
/// Returns the stub's path.
pub fn opencode_stub(env: &impl EnvLookup) -> Option<String> {
    opencode_stub_paths(env).into_iter().find(|stub| {
        fsx::read_limited_following(Path::new(stub), LIMIT)
            .is_ok_and(|text| text.contains(MARK) || text.contains(STUB_PROOF))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    fn env_of(home: &Path) -> impl Fn(&str) -> Option<String> {
        let home = home.to_string_lossy().into_owned();
        move |name: &str| matches!(name, "HOME" | "USERPROFILE").then(|| home.clone())
    }

    /// Only a stub with Nomo's proof counts, under either name; someone else's `nomo.js` does not.
    #[test]
    fn only_a_stub_with_nomos_proof_is_opencodes_plugin() {
        let tmp = TestDir::new("installed-opencode");
        let home = tmp.path().join("home");
        let env = env_of(&home);
        let dir = home.join(".config/opencode");
        assert_eq!(opencode_stub(&env), None);
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        std::fs::create_dir_all(dir.join("plugin")).unwrap();
        std::fs::write(dir.join("plugins/nomo.js"), "export default {};\n").unwrap();
        assert_eq!(opencode_stub(&env), None, "someone else's nomo.js");
        std::fs::write(
            dir.join("plugin/nomo.js"),
            "export { default } from \"/p/dist/opencode.js\";\n",
        )
        .unwrap();
        assert!(
            opencode_stub(&env).unwrap().ends_with("plugin/nomo.js"),
            "the old name"
        );
        std::fs::write(dir.join("plugins/nomo.js"), format!("// {MARK}\n")).unwrap();
        assert!(opencode_stub(&env).unwrap().ends_with("plugins/nomo.js"));
    }
}
