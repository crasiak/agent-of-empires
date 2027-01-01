//! Keys a config migration renamed, read under their new name from a file that migration could not rewrite.
//!
//! A migration leaves a config it may not write, such as a Home Manager link into the read-only Nix
//! store, as it is (see `migrations::config_file::read_only_link`). Loading moves each old key to its
//! new name so such a file keeps its meaning. A `#[serde(alias)]` would not do: a profile's overrides
//! are merged onto the serialized global config, which always carries the new key, and serde refuses
//! a struct that names one field twice.

/// `(section, old key, new key)`, with the migration that renames it on disk.
const RENAMES: &[(&str, &str, &str)] = &[
    // v093
    ("session", "agent_status_hooks", "agent_hooks"),
];

/// Move each old key in `table` to its new name. A new key already there wins, as it does in the
/// migration, so a value set after the rename is never overwritten.
pub(crate) fn upgrade(table: &mut toml::Table) {
    for (section, old, new) in RENAMES {
        let Some(section) = table.get_mut(*section).and_then(toml::Value::as_table_mut) else {
            continue;
        };
        let Some(value) = section.remove(*old) else {
            continue;
        };
        section.entry(*new).or_insert(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_key_moves_and_a_new_key_wins() {
        let cases = [
            (
                "[session]\nagent_status_hooks = false\n",
                "[session]\nagent_hooks = false\n",
            ),
            (
                "[session]\nagent_status_hooks = false\nagent_hooks = true\n",
                "[session]\nagent_hooks = true\n",
            ),
            (
                "[session]\nagent_hooks = false\n",
                "[session]\nagent_hooks = false\n",
            ),
            ("session = 1\n", "session = 1\n"),
        ];
        for (before, after) in cases {
            let mut table: toml::Table = before.parse().unwrap();
            upgrade(&mut table);
            assert_eq!(table, after.parse::<toml::Table>().unwrap(), "{before}");
        }
    }

    /// What a Home Manager config that v093 had to leave means once loaded: hooks off, in a
    /// profile and in the global config, and a later `agent_hooks` still wins.
    #[test]
    #[serial_test::serial]
    fn a_config_still_holding_the_old_key_loads_under_the_new_one() {
        use crate::session::config::profile_config::{load_profile_config, merge_configs};
        use crate::session::config::Config;
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        let profile = |name: &str, content: &str| {
            let dir = app.join("profiles").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("config.toml"), content).unwrap();
        };
        profile("hm", "[session]\nagent_status_hooks = false\n");
        profile(
            "both",
            "[session]\nagent_status_hooks = false\nagent_hooks = true\n",
        );
        let global = Config::default();
        assert!(global.session.agent_hooks);
        let hooks = |name: &str| {
            merge_configs(global.clone(), &load_profile_config(name).unwrap())
                .session
                .agent_hooks
        };
        assert!(!hooks("hm"));
        assert!(hooks("both"));

        std::fs::write(
            app.join("config.toml"),
            "[session]\nagent_status_hooks = false\n",
        )
        .unwrap();
        assert!(!Config::load().unwrap().session.agent_hooks);
        assert!(!Config::config_ignored_keys()
            .iter()
            .any(|key| key.contains("agent_status_hooks")));
    }
}
