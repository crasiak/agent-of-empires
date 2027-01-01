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

/// The private `afk` root that fork migration v042 creates and every fork main install
/// at cursors 42 and above carries.
fn create_fork_afk_root(app: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let root = app.join("afk");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
#[serial_test::serial]
fn ambiguous_histories_refuse_before_any_store_or_lock_write() {
    // Upstream v1.32 writes cursors up to 91, so unmarked 83 through 91 without the
    // fork's private afk root are ambiguous too.
    for cursor in [0, 72, 79, 81, 82, 83, 86, 91] {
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
    // Home Manager and Ledger seed config before the first run; no release has run here.
    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    assert!(app.join(".schema_lineage").is_file());
}

/// A fork main (cdbbd0790, schema 86) run that stopped after v061 leaves cursor 61, its
/// private AFK roots and no lineage marker, because cdbbd0790 never wrote one. Migrations
/// 1 to 61 keep the fork's numbering in this registry, so this child run produces the same
/// store once the marker it publishes is removed.
#[test]
#[serial_test::serial]
fn unmarked_fork_main_run_stopped_at_61_resumes() {
    const CHILD: &str = "AOE_TEST_INTERRUPT_FORK_MAIN_MIGRATION";
    if std::env::var_os(CHILD).is_some() {
        let reporter: progress::Reporter = std::sync::Arc::new(|event| {
            if matches!(event, progress::Event::Finished { version: 61, .. }) {
                std::process::exit(73);
            }
        });
        run_migrations_with(Some(reporter)).unwrap();
        panic!("production runner did not reach the interruption checkpoint");
    }
    let temp = tempfile::tempdir().unwrap();
    let _home = crate::session::test_support::isolate_app_dir_at(temp.path());
    let app = crate::session::get_app_dir().unwrap();
    fs::write(
        app.join("config.toml"),
        "[session]\nagent_status_hooks = false\n",
    )
    .unwrap();
    let output = crate::process::run_with_timeout(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "migrations::lineage_tests::unmarked_fork_main_run_stopped_at_61_resumes",
                "--nocapture",
            ])
            .env(CHILD, "1"),
        std::time::Duration::from_secs(60),
    )
    .unwrap()
    .expect("interrupted migration child exceeded its deadline");
    assert_eq!(output.status.code(), Some(73), "{output:?}");
    assert_eq!(fs::read_to_string(app.join(VERSION_FILE)).unwrap(), "61");
    fs::remove_file(app.join(".schema_lineage")).unwrap();
    assert!(app.join("afk").is_dir());
    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    assert!(app.join(".schema_lineage").is_file());
    let before = snapshot(&app);
    run_migrations().unwrap();
    assert_eq!(snapshot(&app), before);
}

/// The deployed installs (Mac and Cove, 2026-12-31) sit at cursor 86 with the private
/// afk root and no lineage marker, because the fork main they ran (cdbbd0790) never
/// wrote one. Upstream v1.32 also writes cursor 86, so the afk root is what admits
/// them. This child run stops after v086 and the test removes the marker it published,
/// reproducing that state through the production runner.
#[test]
#[serial_test::serial]
fn deployed_unmarked_fork86_install_is_admitted_and_upgrades() {
    const CHILD: &str = "AOE_TEST_INTERRUPT_FORK86_MIGRATION";
    if std::env::var_os(CHILD).is_some() {
        let reporter: progress::Reporter = std::sync::Arc::new(|event| {
            if matches!(event, progress::Event::Finished { version: 86, .. }) {
                std::process::exit(73);
            }
        });
        run_migrations_with(Some(reporter)).unwrap();
        panic!("production runner did not reach the interruption checkpoint");
    }
    let temp = tempfile::tempdir().unwrap();
    let _home = crate::session::test_support::isolate_app_dir_at(temp.path());
    let app = crate::session::get_app_dir().unwrap();
    fs::write(
        app.join("config.toml"),
        "[session]\nagent_status_hooks = false\n",
    )
    .unwrap();
    let output = crate::process::run_with_timeout(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "migrations::lineage_tests::deployed_unmarked_fork86_install_is_admitted_and_upgrades",
                "--nocapture",
            ])
            .env(CHILD, "1"),
        std::time::Duration::from_secs(60),
    )
    .unwrap()
    .expect("interrupted migration child exceeded its deadline");
    assert_eq!(output.status.code(), Some(73), "{output:?}");
    assert_eq!(fs::read_to_string(app.join(VERSION_FILE)).unwrap(), "86");
    fs::remove_file(app.join(".schema_lineage")).unwrap();
    assert!(app.join("afk").is_dir());
    ensure_schema_supported().unwrap();
    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    assert!(app.join(".schema_lineage").is_file());
    let before = snapshot(&app);
    run_migrations().unwrap();
    assert_eq!(snapshot(&app), before);
}

/// Synthetic maintained-fork schema-86 state, constructed here from published fields.
/// It is not a frozen release capture and contains no live user data. Like the deployed
/// installs it has no lineage marker, only the private afk root fork v042 created.
#[test]
#[serial_test::serial]
fn fork86_upgrades_preserving_policy_and_a_second_run_changes_nothing() {
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    fs::write(app.join(VERSION_FILE), b"86").unwrap();
    create_fork_afk_root(&app);
    assert!(!app.join(".schema_lineage").exists());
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
    assert_eq!(get_current_version(), CURRENT_VERSION);
    lineage::admit(&app, CURRENT_VERSION).unwrap();
    let config: toml::Table = fs::read_to_string(app.join("config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(config["session"]["agent_hooks"].as_bool(), Some(false));
    assert!(config["session"].get("agent_status_hooks").is_none());
    // Migration v098 (upstream v084) removes the attach-mode settings.
    assert!(config["session"].get("default_attach_mode").is_none());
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
    assert!(config["session"].get("default_attach_mode").is_none());
    assert_eq!(config["session"]["agent_hooks"].as_bool(), Some(false));
    let state: toml::Table = fs::read_to_string(app.join("state.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(state["projects_more_options"].as_bool(), Some(true));
    // The profile chose tmux, so v098 tells the owner that opening is now fixed.
    assert!(
        state["setting_notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|notice| notice["to"].as_str() == Some("fixed")),
        "{state:?}"
    );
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
fn explicitly_marked_fork82_upgrades_retained_history() {
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    synthetic_fork_fixture(&app).unwrap();
    fs::write(app.join(VERSION_FILE), "82").unwrap();
    let marker = fs::read(app.join(".schema_lineage")).unwrap();
    let database = app.join("acp_events.db");
    let schema = crate::events::Schema::new("acp").unwrap();
    let conn = crate::events::open(&database, &schema).unwrap();
    let event = serde_json::to_string(&crate::acp::state::Event::ThinkingStarted).unwrap();
    crate::events::insert_event(&conn, &schema, "retained", 7, &event, 1).unwrap();
    drop(conn);

    run_migrations().unwrap();

    assert_eq!(get_current_version(), CURRENT_VERSION);
    assert_eq!(fs::read(app.join(".schema_lineage")).unwrap(), marker);
    let conn = rusqlite::Connection::open(database).unwrap();
    let (retained, grouping): (String, Option<String>) = conn.query_row(
        "SELECT event_json, transcript_grouping FROM acp_events WHERE session_id = 'retained' AND seq = 7",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(retained, event);
    assert_eq!(grouping, None);
    drop(conn);
    let before = snapshot(&app);
    run_migrations().unwrap();
    assert_eq!(snapshot(&app), before);
}

#[test]
#[serial_test::serial]
fn interrupted_fork88_resumes_with_proven_lineage() {
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    fs::write(app.join(VERSION_FILE), "88").unwrap();
    // Unmarked 88 is also an upstream v1.32 cursor; the afk root proves the fork.
    create_fork_afk_root(&app);
    fs::write(
        app.join("config.toml"),
        "[session]\nagent_status_hooks = false\n",
    )
    .unwrap();
    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    lineage::admit(&app, CURRENT_VERSION).unwrap();
    let before = snapshot(&app);
    run_migrations().unwrap();
    assert_eq!(snapshot(&app), before);
}

#[test]
#[serial_test::serial]
fn interrupted_fresh_production_run_resumes_before82() {
    const CHILD: &str = "AOE_TEST_INTERRUPT_FRESH_MIGRATION";
    if std::env::var_os(CHILD).is_some() {
        let reporter: progress::Reporter = std::sync::Arc::new(|event| {
            if matches!(event, progress::Event::Finished { version: 1, .. }) {
                // Exit without unwinding the runner's exclusions or reporter guard.
                std::process::exit(73);
            }
        });
        run_migrations_with(Some(reporter)).unwrap();
        panic!("production runner did not reach the interruption checkpoint");
    }
    let temp = tempfile::tempdir().unwrap();
    let _home = crate::session::test_support::isolate_app_dir_at(temp.path());
    let app = crate::session::get_app_dir().unwrap();
    assert!(fs::read_dir(&app).unwrap().next().is_none());
    let output = crate::process::run_with_timeout(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "migrations::lineage_tests::interrupted_fresh_production_run_resumes_before82",
                "--nocapture",
            ])
            .env(CHILD, "1"),
        std::time::Duration::from_secs(30),
    )
    .unwrap()
    .expect("interrupted migration child exceeded its deadline");
    assert_eq!(output.status.code(), Some(73), "{output:?}");
    assert_eq!(fs::read_to_string(app.join(VERSION_FILE)).unwrap(), "1");
    let marker = fs::read(app.join(".schema_lineage")).unwrap();
    lineage::admit(&app, 1).unwrap();
    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    assert_eq!(fs::read(app.join(".schema_lineage")).unwrap(), marker);
    let before = snapshot(&app);
    run_migrations().unwrap();
    assert_eq!(snapshot(&app), before);
}

#[test]
#[serial_test::serial]
fn fresh_install_records_lineage_and_reaches_current_schema() {
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    assert!(fs::read_dir(&app).unwrap().next().is_none());
    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    lineage::admit(&app, CURRENT_VERSION).unwrap();
    let before = snapshot(&app);
    run_migrations().unwrap();
    assert_eq!(snapshot(&app), before);
}

/// The Mac's shape on 2027-01-01: fork 86 with Home Manager profile configs that are links into a
/// read-only store. The upgrade reaches the current schema, leaves each link and its file as they
/// were, and the loaded profile still turns agent hooks off.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn fork86_with_read_only_linked_profiles_upgrades_and_keeps_their_meaning() {
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    fs::write(app.join(VERSION_FILE), b"86").unwrap();
    create_fork_afk_root(&app);
    fs::write(
        app.join("config.toml"),
        "[session]\nagent_status_hooks = true\ndefault_attach_mode = 'tmux'\n",
    )
    .unwrap();
    let content = "[session]\nagent_status_hooks = false\n\n[session.agent_command_override]\ncodex = \"/opt/bin/codex-wrapper\"\n\n[tmux]\nstatus_profile = \"lean\"\n";
    let store = tempfile::tempdir().unwrap();
    let linked = app.join("profiles/hm/config.toml");
    crate::migrations::config_file::tests::read_only_linked(store.path(), &linked, content);

    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    assert!(fs::symlink_metadata(&linked)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_to_string(&linked).unwrap(), content);
    let global: toml::Table = fs::read_to_string(app.join("config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(global["session"]["agent_hooks"].as_bool(), Some(true));

    use crate::session::config::profile_config::{load_profile_config, merge_configs};
    let config = merge_configs(
        crate::session::config::Config::load().unwrap(),
        &load_profile_config("hm").unwrap(),
    );
    assert!(!config.session.agent_hooks);
    assert_eq!(
        config
            .session
            .agent_command_override
            .get("codex")
            .map(String::as_str),
        Some("/opt/bin/codex-wrapper")
    );

    run_migrations().unwrap();
    assert_eq!(fs::read_to_string(&linked).unwrap(), content);
}
