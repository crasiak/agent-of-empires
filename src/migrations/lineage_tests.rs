use super::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(at).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

#[test]
#[serial_test::serial]
fn ambiguous_histories_refuse_before_any_store_or_lock_write() {
    for cursor in [0, 72, 79, 81] {
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        fs::write(app.join(VERSION_FILE), cursor.to_string()).unwrap();
        fs::write(
            app.join("config.toml"),
            "[session]\nagent_status_hooks = false\n",
        )
        .unwrap();
        fs::write(app.join("retained.db"), b"opaque native history").unwrap();
        let before = snapshot(&app);
        let error = run_migrations().unwrap_err().to_string();
        assert!(error.contains(&format!("cursor {cursor}")), "{error}");
        assert!(error.contains("history cannot be identified"), "{error}");
        assert!(error.contains("nothing was changed"), "{error}");
        assert_eq!(snapshot(&app), before, "cursor {cursor}");
    }
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    fs::write(
        app.join("config.toml"),
        "[session]\nagent_status_hooks = false\n",
    )
    .unwrap();
    let before = snapshot(&app);
    assert!(
        run_migrations().is_err(),
        "missing cursor with existing data is not fresh"
    );
    assert_eq!(snapshot(&app), before);
}

/// Synthetic maintained-fork schema-86 state, constructed here from published fields.
/// It is not a frozen release capture and contains no live user data.
#[test]
#[serial_test::serial]
fn fork86_upgrades_preserving_policy_and_a_second_run_changes_nothing() {
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    fs::write(app.join(VERSION_FILE), b"86").unwrap();
    fs::write(
        app.join("config.toml"),
        "[session]\nagent_status_hooks = false\ndefault_attach_mode = 'tmux'\npi_integration = 'identity'\nrestart_wake_message = 'keep this wake'\nshow_session_colors = true\n",
    ).unwrap();
    let profile = app.join("profiles/personal");
    fs::create_dir_all(&profile).unwrap();
    fs::write(
        profile.join("config.toml"),
        "[session]\nagent_status_hooks = false\ndefault_attach_mode = 'tmux'\n",
    )
    .unwrap();
    fs::write(app.join("state.toml"), "projects_more_options_open = true\n[repo_appearances.retained]\nalias = 'Keep alias'\ncolor = 'purple'\n").unwrap();
    let mut row = crate::session::Instance::new("Synthetic Cursor", "/tmp/synthetic-fork86");
    row.tool = "cursor".into();
    row.command = "agent --model x".into();
    let mut row = serde_json::to_value(row).unwrap();
    row["opaque_fork_state"] = serde_json::json!({"keep": 17});
    fs::write(
        profile.join("sessions.json"),
        serde_json::to_vec(&vec![row]).unwrap(),
    )
    .unwrap();
    let retained = app.join("native-store.bin");
    fs::write(&retained, b"native history stays byte-identical").unwrap();

    run_migrations().unwrap();
    assert_eq!(get_current_version(), 95);
    lineage::admit(&app, 95, false).unwrap();
    let config: toml::Table = fs::read_to_string(app.join("config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(config["session"]["agent_hooks"].as_bool(), Some(false));
    assert!(config["session"].get("agent_status_hooks").is_none());
    assert_eq!(
        config["session"]["default_attach_mode"].as_str(),
        Some("live_send")
    );
    assert_eq!(
        config["session"]["pi_integration"].as_str(),
        Some("identity")
    );
    assert_eq!(
        config["session"]["restart_wake_message"].as_str(),
        Some("keep this wake")
    );
    assert_eq!(
        config["session"]["show_session_colors"].as_bool(),
        Some(true)
    );
    let config: toml::Table = fs::read_to_string(profile.join("config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        config["session"]["default_attach_mode"].as_str(),
        Some("tmux")
    );
    assert_eq!(config["session"]["agent_hooks"].as_bool(), Some(false));
    let state: toml::Table = fs::read_to_string(app.join("state.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(state["projects_more_options"].as_bool(), Some(true));
    assert_eq!(
        state["repo_appearances"]["retained"]["alias"].as_str(),
        Some("Keep alias")
    );
    let rows: serde_json::Value =
        serde_json::from_slice(&fs::read(profile.join("sessions.json")).unwrap()).unwrap();
    assert_eq!(rows[0]["command"], "cursor-agent --model x");
    assert_eq!(rows[0]["opaque_fork_state"]["keep"], 17);
    assert_eq!(
        fs::read(&retained).unwrap(),
        b"native history stays byte-identical"
    );
    let before = snapshot(&app);
    run_migrations().unwrap();
    assert_eq!(snapshot(&app), before);
}

#[test]
#[serial_test::serial]
fn interrupted_fork88_and_fresh_before82_resume_with_proven_lineage() {
    for cursor in [1, 88] {
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        if cursor == 1 {
            // A fresh run records its history before its first transformation.
            lineage::admit(&app, 0, false).unwrap();
            let _runner = runner_lock::acquire(std::time::Duration::from_secs(1)).unwrap();
            lineage::publish(&app).unwrap();
        }
        fs::write(app.join(VERSION_FILE), cursor.to_string()).unwrap();
        fs::write(
            app.join("config.toml"),
            "[session]\nagent_status_hooks = false\n",
        )
        .unwrap();
        run_migrations().unwrap();
        assert_eq!(get_current_version(), CURRENT_VERSION);
        lineage::admit(&app, CURRENT_VERSION, false).unwrap();
        let before = snapshot(&app);
        run_migrations().unwrap();
        assert_eq!(snapshot(&app), before);
    }
}

#[test]
#[serial_test::serial]
fn fresh_install_records_lineage_and_reaches_current_schema() {
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    assert!(fs::read_dir(&app).unwrap().next().is_none());
    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    lineage::admit(&app, CURRENT_VERSION, false).unwrap();
    let before = snapshot(&app);
    run_migrations().unwrap();
    assert_eq!(snapshot(&app), before);
}
