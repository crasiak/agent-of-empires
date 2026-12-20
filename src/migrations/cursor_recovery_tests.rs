use super::*;

// Upstream v1.29 recovery cases, mapped from upstream schema 80 to fork schema 94.
#[test]
#[serial_test::serial]
fn an_explicit_migrate_moves_cursor_commands_repaired_after_v095() {
    for renamed in [false, true] {
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        let sessions = |profile: &str| app.join("profiles").join(profile).join("sessions.json");
        fs::create_dir_all(sessions("work").parent().unwrap()).unwrap();
        crate::session::purge_owners::initialize(&app).unwrap();
        crate::tmux::tool_retirement::initialize(&app).unwrap();
        fs::write(sessions("work"), "[{").unwrap();
        fs::write(app.join(VERSION_FILE), "94").unwrap();
        run_migrations().unwrap();
        let mut row = crate::session::Instance::new("Synthetic Cursor", "/tmp/synthetic-cursor");
        row.tool = "cursor".into();
        row.command = "agent --model x".into();
        fs::write(sessions("work"), serde_json::to_vec(&[row]).unwrap()).unwrap();
        let profile = if renamed {
            crate::session::rename_profile("work", "moved").unwrap();
            "moved"
        } else {
            "work"
        };
        run_migrations_announced(None).unwrap();
        let rows: serde_json::Value =
            serde_json::from_slice(&fs::read(sessions(profile)).unwrap()).unwrap();
        assert_eq!(
            rows[0]["command"], "cursor-agent --model x",
            "renamed: {renamed}"
        );
    }
}

#[test]
#[serial_test::serial]
fn an_unused_non_utf8_profile_waits_for_repair_after_startup() {
    const CONFIG: &[u8] = b"[session.custom_agents]\ncursor = \"agent\" # caf\xe9\n";
    const ROWS: &[u8] = b"[{\"title\": \"caf\xe9\"}]";
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    let pending = app.join(".v095_cursor_command_pending");
    let unused = app.join("profiles/unused");
    let (config, rows) = (unused.join("config.toml"), unused.join("sessions.json"));
    fs::create_dir_all(&unused).unwrap();
    crate::session::purge_owners::initialize(&app).unwrap();
    crate::tmux::tool_retirement::initialize(&app).unwrap();
    fs::write(&config, CONFIG).unwrap();
    fs::write(&rows, ROWS).unwrap();
    fs::write(app.join(VERSION_FILE), "94").unwrap();
    run_migrations().unwrap();
    assert_eq!(get_current_version(), CURRENT_VERSION);
    assert_eq!(fs::read(&config).unwrap(), CONFIG);
    assert_eq!(fs::read(&rows).unwrap(), ROWS);
    assert_eq!(
        fs::read_to_string(&pending).unwrap(),
        "profiles/unused/config.toml\nprofiles/unused/sessions.json"
    );
    fs::write(&config, "[session.custom_agents]\ncursor = \"agent\"\n").unwrap();
    let mut row = crate::session::Instance::new("Synthetic Cursor", "/tmp/synthetic-cursor");
    row.tool = "cursor".into();
    row.command = "agent --model x".into();
    fs::write(&rows, serde_json::to_vec(&[row]).unwrap()).unwrap();
    run_migrations_announced(None).unwrap();
    let moved: toml::Table = fs::read_to_string(&config).unwrap().parse().unwrap();
    assert_eq!(
        moved["session"]["custom_agents"]["cursor"].as_str(),
        Some("cursor-agent")
    );
    let moved: serde_json::Value = serde_json::from_slice(&fs::read(&rows).unwrap()).unwrap();
    assert_eq!(moved[0]["command"], "cursor-agent --model x");
    assert!(!pending.exists());
}

#[test]
#[serial_test::serial]
fn profile_rename_and_delete_settle_only_the_cursor_commands_they_owe() {
    const PENDING: &str = ".v095_cursor_command_pending";
    let _home = crate::session::test_support::isolate_app_dir();
    let app = crate::session::get_app_dir().unwrap();
    let dir = |profile: &str| app.join("profiles").join(profile);
    let save_row = |profile: &str| {
        let mut row = crate::session::Instance::new("Synthetic Cursor", "/tmp/synthetic-cursor");
        row.tool = "cursor".into();
        row.command = "agent --model x".into();
        fs::write(
            dir(profile).join("sessions.json"),
            serde_json::to_vec(&[row]).unwrap(),
        )
        .unwrap();
    };
    let command = |profile: &str| {
        let rows: serde_json::Value =
            serde_json::from_slice(&fs::read(dir(profile).join("sessions.json")).unwrap()).unwrap();
        rows[0]["command"].clone()
    };
    for profile in ["deleted", "kept", "work"] {
        fs::create_dir_all(dir(profile)).unwrap();
        fs::write(dir(profile).join("sessions.json"), "[{").unwrap();
    }
    crate::session::purge_owners::initialize(&app).unwrap();
    crate::tmux::tool_retirement::initialize(&app).unwrap();
    fs::write(app.join(VERSION_FILE), "94").unwrap();
    run_migrations().unwrap();
    for profile in ["deleted", "kept", "work"] {
        save_row(profile);
    }
    fs::rename(app.join(PENDING), app.join("aside")).unwrap();
    fs::create_dir(app.join(PENDING)).unwrap();
    assert!(crate::session::rename_profile("work", "moved").is_err());
    assert!(dir("work").exists() && !dir("moved").exists());
    fs::remove_dir(app.join(PENDING)).unwrap();
    fs::rename(app.join("aside"), app.join(PENDING)).unwrap();
    crate::session::rename_profile("work", "moved").unwrap();
    crate::session::delete_profile("deleted").unwrap();
    for profile in ["deleted", "work"] {
        crate::session::create_profile(profile).unwrap();
        save_row(profile);
    }
    run_migrations_announced(None).unwrap();
    for (profile, want) in [
        ("moved", "cursor-agent --model x"),
        ("kept", "cursor-agent --model x"),
        ("work", "agent --model x"),
        ("deleted", "agent --model x"),
    ] {
        assert_eq!(command(profile), want, "{profile}");
    }
    assert!(!app.join(PENDING).exists());
}
