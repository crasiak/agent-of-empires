//! Maintained-fork migration execution and unchanged refusal of ambiguous upstream data.

use anyhow::Result;
use serial_test::serial;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::common::{hermetic_home, EnvGuard};

/// These hand-built pre-divergence shapes represent maintained-fork test histories,
/// not captured upstream stores. Their lineage is explicit fixture input.
fn synthetic_fork_lineage(app: &Path) -> Result<()> {
    fs::write(app.join(".schema_lineage"), "lineage = 'crasiak-fork'\n")?;
    Ok(())
}

#[test]
#[serial]
fn migrations_advance_to_current_version_once() -> Result<()> {
    let current = agent_of_empires::migrations::current_schema_version();
    for seed in [None, Some("0")] {
        let _temp = hermetic_home();
        let app = agent_of_empires::session::get_app_dir()?;
        let version = app.join(".schema_version");
        if let Some(seed) = seed {
            synthetic_fork_lineage(&app)?;
            fs::write(&version, seed)?;
        }
        agent_of_empires::migrations::run_migrations()?;
        assert_eq!(fs::read_to_string(&version)?.parse::<u32>()?, current);
        let after = snapshot(&app)?;
        agent_of_empires::migrations::run_migrations()?;
        assert_eq!(snapshot(&app)?, after, "{seed:?}");
    }
    Ok(())
}

/// Runs the whole pipeline with a `docker` on the ambient PATH that records any call.
#[cfg(unix)]
#[test]
#[serial]
fn pipeline_never_runs_the_ambient_docker() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let ambient = tempfile::tempdir()?;
    let called = ambient.path().join("called");
    let script = ambient.path().join("docker");
    fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", called.display()),
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let mut path = EnvGuard::new(&["PATH"]);
    let mut dirs = vec![ambient.path().to_path_buf()];
    dirs.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    path.set("PATH", std::env::join_paths(dirs)?);
    let _temp = hermetic_home();
    agent_of_empires::migrations::run_migrations()?;
    assert!(!called.exists(), "the pipeline reached the ambient docker");
    Ok(())
}

#[test]
#[serial]
fn post_v029_migrations_run_together_before_version_advances() -> Result<()> {
    let _temp = hermetic_home();
    let app = agent_of_empires::session::get_app_dir()?;
    synthetic_fork_lineage(&app)?;
    let profile = agent_of_empires::session::get_profile_dir("work")?.join("config.toml");
    let sessions = profile.with_file_name("sessions.json");
    fs::write(app.join(".schema_version"), "29")?;
    fs::write(app.join("config.toml"), "default_profile = 'work'\n")?;
    fs::write(&profile, "[invalid")?;
    fs::write(
        &sessions,
        r#"[{"agent_session_id":"legacy","retroactive_capture_excludes":["excluded"]}]"#,
    )?;
    assert!(agent_of_empires::migrations::run_migrations().is_err());
    assert_eq!(fs::read_to_string(app.join(".schema_version"))?, "29");
    assert_eq!(fs::read_to_string(&profile)?, "[invalid");
    fs::write(&profile, "[theme]\nname = 'dracula'\n[session]\nconfirm_before_quit = false\ndefault_tool = 'codex'\n")?;
    agent_of_empires::migrations::run_migrations()?;
    let global = agent_of_empires::session::Config::load()?;
    assert_eq!(global.theme.name, "dracula");
    assert!(!global.session.confirm_before_quit);
    let effective = agent_of_empires::session::resolve_config("work")?;
    assert_eq!(effective.theme.name, "dracula");
    assert!(!effective.session.confirm_before_quit);
    assert_eq!(effective.session.default_tool.as_deref(), Some("codex"));
    let saved: toml::Table = fs::read_to_string(&profile)?.parse()?;
    assert!(!saved.contains_key("theme"));
    assert_eq!(saved["session"].as_table().unwrap().len(), 1);
    let rows: serde_json::Value = serde_json::from_slice(&fs::read(&sessions)?)?;
    assert_eq!(rows[0]["agent_session_binding"]["session_id"], "legacy");
    assert_eq!(
        rows[0]["retroactive_capture_excludes"][0]["session_id"],
        "excluded"
    );
    assert_eq!(
        fs::read_to_string(app.join(".schema_version"))?.parse::<u32>()?,
        agent_of_empires::migrations::current_schema_version()
    );
    Ok(())
}

#[test]
#[serial]
fn schema_v30_runs_pr_conversation_migrations() -> Result<()> {
    let _temp = hermetic_home();
    let app = agent_of_empires::session::get_app_dir()?;
    synthetic_fork_lineage(&app)?;
    let sessions = app.join("sessions.json");
    fs::write(app.join(".schema_version"), "30")?;
    fs::write(
        &sessions,
        r#"[{"id":"3030303030303030","agent_session_id":"legacy","retroactive_capture_excludes":["excluded"]}]"#,
    )?;
    agent_of_empires::migrations::run_migrations()?;
    let rows: serde_json::Value = serde_json::from_slice(&fs::read(&sessions)?)?;
    assert_eq!(rows[0]["agent_session_binding"]["session_id"], "legacy");
    assert_eq!(
        rows[0]["retroactive_capture_excludes"][0]["session_id"],
        "excluded"
    );
    assert_eq!(
        fs::read_to_string(app.join(".schema_version"))?.parse::<u32>()?,
        agent_of_empires::migrations::current_schema_version()
    );
    Ok(())
}

/// Copies `from` into `to` with the modes v1.26.0 wrote, which git does not keep:
/// owner-only files and an owner-only `daemon` directory.
#[cfg(unix)]
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&target)?;
            if entry.file_name() == "daemon" {
                fs::set_permissions(&target, fs::Permissions::from_mode(0o700))?;
            }
            copy_tree(&entry.path(), &target)?;
        } else if entry.file_name() != "README.md" {
            fs::copy(entry.path(), &target)?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}

fn snapshot(root: &Path) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
    fn walk(root: &Path, at: &Path, files: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) -> Result<()> {
        for entry in fs::read_dir(at)? {
            let entry = entry?;
            let path = entry.path();
            let directory = entry.file_type()?.is_dir();
            files.insert(
                path.strip_prefix(root)?.to_owned(),
                if directory {
                    None
                } else {
                    Some(fs::read(&path)?)
                },
            );
            if directory {
                walk(root, &path, files)?;
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files)?;
    Ok(files)
}

/// Frozen upstream v1.26.0 schema 63, not a maintained-fork fixture.
/// Preserve its checked-in bytes; neither configuration nor a guessed marker can admit it.
#[cfg(unix)]
#[test]
#[serial]
fn frozen_upstream_v1_26_0_refuses_without_changing_the_store() -> Result<()> {
    // Without its cursor the store looks like a never-run dir, which is admitted as fresh
    // (Home Manager and Ledger seed config first); only the cursor-63 store is checked.
    {
        let _temp = hermetic_home();
        let app = agent_of_empires::session::get_app_dir()?;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/app-dirs/v1.26.0");
        copy_tree(&fixture, &app)?;
        let before = snapshot(&app)?;
        let error = agent_of_empires::migrations::run_migrations()
            .unwrap_err()
            .to_string();
        assert!(error.contains("history cannot be identified"), "{error}");
        assert!(error.contains("nothing was changed"), "{error}");
        assert_eq!(snapshot(&app)?, before);
    }
    Ok(())
}
