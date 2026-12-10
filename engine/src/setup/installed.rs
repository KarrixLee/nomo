//! Is an agent's Nomo plugin really installed? Evidence only, never a guess from a folder: the same signal
//! setup's uninstall acts on. A cache folder or a checkout can outlive an uninstall; these entries cannot.
//! Used by `nomo update` (it defers to a plugin's own updates) and by setup's own "installed" check.

use std::path::Path;

use serde::Deserialize;

use super::opencode::{MARK, STUB_PROOF};
use crate::base::fsx;
use crate::base::paths::{EnvLookup, home_text, opencode_stub_paths};

/// Far above any real `installed_plugins.json`, `settings.json` or stub.
const LIMIT: usize = 4 * 1024 * 1024;

/// Claude Code's Nomo plugin (`nomo-cc@…`), registered AND not turned off: its entry in
/// `plugins/installed_plugins.json` (what `claude plugin uninstall`, setup's uninstall step, removes), and no
/// `false` for it in `settings.json`'s `enabledPlugins` (missing counts as on). Claude Code's folders:
/// `~/.claude` and each `CLAUDE_CONFIG_DIR` entry (comma-separated, as `activity::claude::claude_roots`).
///
/// Returns the plugin's registry name (`nomo-cc@nomo`).
pub fn claude_code_plugin(env: &impl EnvLookup) -> Option<String> {
    #[derive(Deserialize)]
    #[expect(
        clippy::zero_sized_map_values,
        reason = "only the plugin names are read; each entry's value is skipped unparsed"
    )]
    struct Installed {
        #[serde(default)]
        plugins: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
    }
    /// `enabledPlugins` only; a value is `true`, `false` or whatever a later Claude Code writes there.
    #[derive(Deserialize)]
    struct Settings {
        #[serde(default, rename = "enabledPlugins")]
        enabled: std::collections::BTreeMap<String, serde_json::Value>,
    }
    let home = home_text(env);
    let configured = env("CLAUDE_CONFIG_DIR").unwrap_or_default();
    let dirs = std::iter::once(format!("{home}/.claude")).chain(
        configured
            .split(',')
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned),
    );
    for dir in dirs {
        let dir = Path::new(&dir);
        let Some(installed) =
            fsx::read_limited_following(&dir.join("plugins/installed_plugins.json"), LIMIT)
                .ok()
                .and_then(|t| serde_json::from_str::<Installed>(&t).ok())
        else {
            continue;
        };
        let settings = fsx::read_limited_following(&dir.join("settings.json"), LIMIT)
            .ok()
            .and_then(|t| serde_json::from_str::<Settings>(&t).ok());
        let turned_off = |name: &str| {
            settings
                .as_ref()
                .and_then(|s| s.enabled.get(name))
                .is_some_and(|v| *v == serde_json::Value::Bool(false))
        };
        if let Some(name) = installed
            .plugins
            .into_keys()
            .find(|name| name.starts_with("nomo-cc@") && !turned_off(name))
        {
            return Some(name);
        }
    }
    None
}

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

    fn env_of(home: &Path, claude: Option<&Path>) -> impl Fn(&str) -> Option<String> {
        let home = home.to_string_lossy().into_owned();
        let claude = claude.map(|d| d.to_string_lossy().into_owned());
        move |name: &str| match name {
            "HOME" | "USERPROFILE" => Some(home.clone()),
            "CLAUDE_CONFIG_DIR" => claude.clone(),
            _ => None,
        }
    }

    /// A leftover cache is not an install, a registered but turned-off plugin runs no hooks, and
    /// `CLAUDE_CONFIG_DIR` is Claude Code's folder too.
    #[test]
    fn only_a_registered_enabled_claude_code_plugin_counts() {
        let tmp = TestDir::new("installed-claude");
        let home = tmp.path().join("home");
        let other = tmp.path().join("other-claude");
        let env = env_of(&home, None);
        let claude = home.join(".claude");
        std::fs::create_dir_all(claude.join("plugins/cache/nomo/nomo-cc/2.5.8")).unwrap();
        assert_eq!(claude_code_plugin(&env), None, "a cache folder alone");
        let registry =
            r#"{"version":2,"plugins":{"other@x":[{}],"nomo-cc@nomo":[{"scope":"user"}]}}"#;
        std::fs::write(claude.join("plugins/installed_plugins.json"), registry).unwrap();
        assert_eq!(claude_code_plugin(&env).as_deref(), Some("nomo-cc@nomo"));
        let settings = |on: bool| {
            std::fs::write(
                claude.join("settings.json"),
                format!(r#"{{"enabledPlugins":{{"nomo-cc@nomo":{on}}}}}"#),
            )
            .unwrap();
        };
        settings(false);
        assert_eq!(claude_code_plugin(&env), None, "turned off");
        settings(true);
        assert!(claude_code_plugin(&env).is_some());

        std::fs::remove_dir_all(&claude).unwrap();
        std::fs::create_dir_all(other.join("plugins")).unwrap();
        std::fs::write(other.join("plugins/installed_plugins.json"), registry).unwrap();
        assert_eq!(claude_code_plugin(&env), None);
        assert!(claude_code_plugin(&env_of(&home, Some(&other))).is_some());
    }

    /// Only a stub with Nomo's proof counts, under either name; someone else's `nomo.js` does not.
    #[test]
    fn only_a_stub_with_nomos_proof_is_opencodes_plugin() {
        let tmp = TestDir::new("installed-opencode");
        let home = tmp.path().join("home");
        let env = env_of(&home, None);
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
