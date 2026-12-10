//! Is an agent's Nomo plugin really installed? Evidence only, never a guess from a folder. Claude Code's check
//! is `agents::claude::nomo_plugin` (#131); OpenCode's is [`opencode_stub`], the one check setup uses.

use std::path::Path;

use crate::base::fsx;
use crate::base::paths::{EnvLookup, opencode_stub_paths};
use crate::commands::opencode_update::accepted_target;

/// A stub is a two-line file; past this it is not one of ours (as the updater's read limit).
const LIMIT: usize = 1024 * 1024;

/// OpenCode loads Nomo: the first readable global stub (`opencode_stub_paths`: `<config>/opencode/plugins/nomo.js`,
/// then the pre-2026-08-19 `plugin/nomo.js`) re-exports a checkout's bundle (`opencode_update::accepted_target`),
/// exactly what `opencode-update --global` looks for before it updates. A project's own `.opencode/` stub is not
/// looked at: it runs only inside that project.
///
/// Returns the stub's path.
pub fn opencode_stub(env: &impl EnvLookup) -> Option<String> {
    opencode_stub_paths(env)
        .into_iter()
        .find_map(|stub| {
            let text = fsx::read_limited_following(Path::new(&stub), LIMIT).ok()?;
            Some((stub, text))
        })
        .and_then(|(stub, text)| accepted_target(&text).is_some().then_some(stub))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    fn env_of(home: &Path) -> impl Fn(&str) -> Option<String> {
        let home = home.to_string_lossy().into_owned();
        move |name: &str| matches!(name, "HOME" | "USERPROFILE").then(|| home.clone())
    }

    /// Only the first readable stub counts, under either name, and only when it re-exports a checkout's bundle;
    /// someone else's `nomo.js` does not, and hides an older-named stub behind it (as the updater sees it).
    #[test]
    fn only_the_first_readable_stub_with_a_checkout_bundle_counts() {
        let tmp = TestDir::new("installed-opencode");
        let home = tmp.path().join("home");
        let env = env_of(&home);
        let dir = home.join(".config/opencode");
        let ours =
            "// nomo-opencode-install\nexport { default } from \"/p/plugin/dist/opencode.js\";\n";
        assert_eq!(opencode_stub(&env), None);
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        std::fs::create_dir_all(dir.join("plugin")).unwrap();
        std::fs::write(dir.join("plugin/nomo.js"), ours).unwrap();
        assert!(
            opencode_stub(&env).unwrap().ends_with("plugin/nomo.js"),
            "the old name"
        );
        std::fs::write(dir.join("plugins/nomo.js"), "export default {};\n").unwrap();
        assert_eq!(
            opencode_stub(&env),
            None,
            "someone else's nomo.js comes first"
        );
        std::fs::write(
            dir.join("plugins/nomo.js"),
            "export { default } from \"relative/plugin/dist/opencode.js\";\n",
        )
        .unwrap();
        assert_eq!(opencode_stub(&env), None, "a relative target is not ours");
        std::fs::write(dir.join("plugins/nomo.js"), ours).unwrap();
        assert!(opencode_stub(&env).unwrap().ends_with("plugins/nomo.js"));
    }
}
