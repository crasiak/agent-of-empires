//! One-time transformations of persisted data, run in order on upgrade. See
//! `docs/development/adding-a-migration.md` to add one.

#[cfg(test)]
mod afk_tests;
mod config_file;
#[cfg(test)]
mod cursor_recovery_tests;
mod legacy_scope_recovery;
mod lineage;
#[cfg(test)]
mod lineage_tests;
#[cfg(test)]
mod persisted_shapes;
pub mod progress;
pub mod recovery;
mod runner_lock;
mod sessions_file;
pub(crate) mod setting_notices;
pub(crate) mod store_fs;
#[cfg(test)]
mod test_cases;
mod v001_xdg_linux;
mod v002_seed_sandbox_from_volumes;
mod v003_yolo_mode_config;
mod v004_unified_environment;
mod v005_cockpit_defaults;
mod v006_unlimited_cockpit_history;
mod v007_serve_log_to_legacy;
mod v008_lock_in_default_profile;
mod v009_update_check_mode;
mod v010_drop_legacy_live_send_exit_chord;
mod v011_relocate_sandbox_image;
mod v012_acp_rename;
mod v013_strip_profile_theme;
mod v014_rename_default_theme;
mod v015_rewrite_hook_strings;
mod v016_clear_archived_tmux_gone_error;
mod v017_rewrite_hook_strings_for_per_user_base;
mod v018_strip_codex_config_toml_hooks;
mod v019_move_acp_defaults_to_acp;
mod v020_move_tui_branch_suffix_to_row_tag;
mod v021_split_app_state_to_state_toml;
mod v022_prune_tuning_settings;
mod v023_clear_structured_container_error;
mod v024_backfill_detect_as;
mod v025_reenable_confirm_delete;
mod v026_repoint_acp_default_agent;
pub mod v027_isolate_sandbox_stores;
mod v028_clear_archived_live_status;
mod v029_fold_pending_initial_turn;
mod v030_global_only_profile_settings;
mod v031_conversation_provenance;
mod v032_bound_capture_exclusions;
pub mod v033_isolate_sandbox_content;
mod v034_trash_retention_minutes;
mod v035_custom_sort_order;
mod v036_session_creation_count;
mod v037_trash_lifecycle_id;
mod v038_prime_native_runtime;
mod v039_prime_control_path;
mod v040_worker_ownership;
mod v041_repo_appearances;
mod v042_afk_control;
mod v043_afk_runtime;
mod v044_afk_settlement;
mod v045_afk_questions;
mod v046_afk_authority;
mod v047_afk_batches;
mod v048_afk_usage_guards;
mod v049_afk_return_review;
mod v050_tailored_history;
mod v051_research_requests;
mod v052_document_conversations;
mod v053_skill_workshop;
mod v054_work_arc_consent;
mod v055_session_work_arc;
mod v056_pending_purge_owners;
mod v057_reconcile_session_creation_count;
mod v058_reconcile_trash_lifecycle_id;
mod v059_reconcile_serve_passphrase_policy;
mod v060_runner_scope_ownership;
mod v061_reconcile_runtime_lineages;
mod v062_tool_retirements;
mod v063_terminal_handoffs;
mod v064_session_started_at;
mod v065_sound_volume_split;
mod v066_structured_view;
mod v067_runtime_filter_acp_target;
mod v068_runtime_filter_reset;
mod v069_retained_history_identity;
mod v070_global_max_concurrent_workers;
mod v071_launch_resolved_executable;
mod v072_worker_launch_executable;
mod v073_account_limits_window_shape;
mod v074_owner_only_event_logs;
mod v075_terminal_handoff_outcome;
mod v076_unpin_default_sandbox_image;
mod v077_plugin_staging_evidence;
mod v078_builtin_sounds;
mod v079_account_limit_estimate_rows;
mod v080_retire_agent_update_fields;
mod v081_retire_restart_wake;
mod v082_shared_sidebar_view;
mod v083_shared_custom_order;
mod v084_favorite_to_pin;
mod v085_mcp_section;
mod v086_default_instructions_sent;
mod v087_suggestion_dismissal_trigger;
mod v088_live_attach_default;
mod v089_elicitation_mode_tag;
mod v090_retire_web_tour_seen;
mod v091_auto_start_in_flight;
mod v092_auto_start_attribution;
mod v093_agent_hooks_setting;
mod v094_projects_more_options;
mod v095_cursor_agent_command;
mod v096_transcript_grouping_column;
mod v097_acp_waits;
mod v098_fixed_session_opening;
mod v099_runtime_filter_core_target;
mod v100_retire_bundled_acp_agent;
mod v101_plugin_grant_run_files;
mod v102_suggestion_link_displaced;
mod v103_push_login_ids;
mod v104_drop_event_sequence_index;
mod v105_mcp_drift_stores;

/// Fixtures shared by migrations that rewrite agent hook files.
#[cfg(test)]
mod hook_fixtures {
    use crate::session::test_support::EnvGuard;
    use serde_json::Value;
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    pub(super) fn unset_agent_home_env() -> EnvGuard {
        EnvGuard::unset(crate::session::test_support::AGENT_CONFIG_DIR_VARS)
    }

    pub(super) fn setup_dirs() -> (TempDir, PathBuf, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let app_dir = tmp.path().join("app");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&app_dir).unwrap();
        (tmp, home, app_dir)
    }

    pub(super) fn write_json(path: &Path, value: &Value) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
    }
}

use crate::session::afk::schema as afk_schema;
use anyhow::{Context, Result};
use std::fs;
use tracing::{debug, info};

const CURRENT_VERSION: u32 = 105;
const VERSION_FILE: &str = ".schema_version";

/// Version, log name, and the one-time transformation to run.
type Migration = (u32, &'static str, fn() -> Result<()>);

const MIGRATIONS: &[Migration] = &[
    (1, "xdg_linux", v001_xdg_linux::run),
    (
        2,
        "seed_sandbox_from_volumes",
        v002_seed_sandbox_from_volumes::run,
    ),
    (3, "yolo_mode_config", v003_yolo_mode_config::run),
    (4, "unified_environment", v004_unified_environment::run),
    (5, "acp_defaults", v005_cockpit_defaults::run),
    (
        6,
        "unlimited_cockpit_history",
        v006_unlimited_cockpit_history::run,
    ),
    (7, "serve_log_to_legacy", v007_serve_log_to_legacy::run),
    (
        8,
        "lock_in_default_profile",
        v008_lock_in_default_profile::run,
    ),
    (9, "update_check_mode", v009_update_check_mode::run),
    (
        10,
        "drop_legacy_live_send_exit_chord",
        v010_drop_legacy_live_send_exit_chord::run,
    ),
    (
        11,
        "relocate_sandbox_image",
        v011_relocate_sandbox_image::run,
    ),
    (12, "acp_rename", v012_acp_rename::run),
    (13, "strip_profile_theme", v013_strip_profile_theme::run),
    (14, "rename_default_theme", v014_rename_default_theme::run),
    (15, "rewrite_hook_strings", v015_rewrite_hook_strings::run),
    (
        16,
        "clear_archived_tmux_gone_error",
        v016_clear_archived_tmux_gone_error::run,
    ),
    (
        17,
        "rewrite_hook_strings_for_per_user_base",
        v017_rewrite_hook_strings_for_per_user_base::run,
    ),
    (
        18,
        "strip_codex_config_toml_hooks",
        v018_strip_codex_config_toml_hooks::run,
    ),
    (
        19,
        "move_acp_defaults_to_acp",
        v019_move_acp_defaults_to_acp::run,
    ),
    (
        20,
        "move_tui_branch_suffix_to_row_tag",
        v020_move_tui_branch_suffix_to_row_tag::run,
    ),
    (
        21,
        "split_app_state_to_state_toml",
        v021_split_app_state_to_state_toml::run,
    ),
    (22, "prune_tuning_settings", v022_prune_tuning_settings::run),
    (
        23,
        "clear_structured_container_error",
        v023_clear_structured_container_error::run,
    ),
    (24, "backfill_detect_as", v024_backfill_detect_as::run),
    (
        25,
        "reenable_confirm_delete",
        v025_reenable_confirm_delete::run,
    ),
    (
        26,
        "repoint_acp_default_agent",
        v026_repoint_acp_default_agent::run,
    ),
    (
        27,
        "isolate_sandbox_stores",
        v027_isolate_sandbox_stores::run,
    ),
    (
        28,
        "clear_archived_live_status",
        v028_clear_archived_live_status::run,
    ),
    (
        29,
        "fold_pending_initial_turn",
        v029_fold_pending_initial_turn::run,
    ),
    (
        30,
        "global_only_profile_settings",
        v030_global_only_profile_settings::run,
    ),
    (
        31,
        "conversation_provenance",
        v031_conversation_provenance::run,
    ),
    (
        32,
        "bound_capture_exclusions",
        v032_bound_capture_exclusions::run,
    ),
    (
        33,
        "isolate_sandbox_content",
        v033_isolate_sandbox_content::run,
    ),
    (
        34,
        "trash_retention_minutes",
        v034_trash_retention_minutes::run,
    ),
    (35, "custom_sort_order", v035_custom_sort_order::run),
    (
        36,
        "session_creation_count",
        v036_session_creation_count::run,
    ),
    (37, "trash_lifecycle_id", v037_trash_lifecycle_id::run),
    (38, "prime_native_runtime", v038_prime_native_runtime::run),
    (39, "prime_control_path", v039_prime_control_path::run),
    (40, "worker_ownership", v040_worker_ownership::run),
    (
        41,
        "Shared repository appearances",
        v041_repo_appearances::run,
    ),
    (afk_schema::CONTROL, "afk_control", v042_afk_control::run),
    (afk_schema::RUNTIME, "afk_runtime", v043_afk_runtime::run),
    (
        afk_schema::SETTLEMENT,
        "afk_settlement",
        v044_afk_settlement::run,
    ),
    (
        afk_schema::QUESTIONS,
        "afk_questions",
        v045_afk_questions::run,
    ),
    (
        afk_schema::AUTHORITY,
        "afk_authority",
        v046_afk_authority::run,
    ),
    (afk_schema::BATCHES, "afk_batches", v047_afk_batches::run),
    (
        afk_schema::USAGE,
        "afk_usage_guards",
        v048_afk_usage_guards::run,
    ),
    (
        afk_schema::REVIEW,
        "afk_return_review",
        v049_afk_return_review::run,
    ),
    (50, "tailored_history", v050_tailored_history::run),
    (51, "research_requests", v051_research_requests::run),
    (
        52,
        "document_conversations",
        v052_document_conversations::run,
    ),
    (53, "skill_workshop", v053_skill_workshop::run),
    (54, "work_arc_consent", v054_work_arc_consent::run),
    (55, "session_work_arc", v055_session_work_arc::run),
    (56, "pending_purge_owners", v056_pending_purge_owners::run),
    (
        57,
        "reconcile_session_creation_count",
        v057_reconcile_session_creation_count::run,
    ),
    (
        58,
        "reconcile_trash_lifecycle_id",
        v058_reconcile_trash_lifecycle_id::run,
    ),
    (
        59,
        "reconcile_serve_passphrase_policy",
        v059_reconcile_serve_passphrase_policy::run,
    ),
    (
        60,
        "runner_scope_ownership",
        v060_runner_scope_ownership::run,
    ),
    (
        61,
        "reconcile_runtime_lineages",
        v061_reconcile_runtime_lineages::run,
    ),
    (62, "tool_retirements", v062_tool_retirements::run),
    (63, "terminal_handoffs", v063_terminal_handoffs::run),
    (64, "session_started_at", v064_session_started_at::run),
    (65, "sound_volume_split", v065_sound_volume_split::run),
    (66, "structured_view", v066_structured_view::run),
    (
        67,
        "runtime_filter_acp_target",
        v067_runtime_filter_acp_target::run,
    ),
    (68, "runtime_filter_reset", v068_runtime_filter_reset::run),
    (
        69,
        "retained_history_identity",
        v069_retained_history_identity::run,
    ),
    (
        70,
        "global_max_concurrent_workers",
        v070_global_max_concurrent_workers::run,
    ),
    (
        71,
        "launch_resolved_executable",
        v071_launch_resolved_executable::run,
    ),
    (
        72,
        "worker_launch_executable",
        v072_worker_launch_executable::run,
    ),
    (
        73,
        "account_limits_window_shape",
        v073_account_limits_window_shape::run,
    ),
    (74, "owner_only_event_logs", v074_owner_only_event_logs::run),
    (
        75,
        "terminal_handoff_outcome",
        v075_terminal_handoff_outcome::run,
    ),
    (
        76,
        "unpin_default_sandbox_image",
        v076_unpin_default_sandbox_image::run,
    ),
    (
        77,
        "plugin_staging_evidence",
        v077_plugin_staging_evidence::run,
    ),
    (78, "builtin_sounds", v078_builtin_sounds::run),
    (
        79,
        "account_limit_estimate_rows",
        v079_account_limit_estimate_rows::run,
    ),
    (
        80,
        "retire_agent_update_fields",
        v080_retire_agent_update_fields::run,
    ),
    (81, "retire_restart_wake", v081_retire_restart_wake::run),
    (82, "shared_sidebar_view", v082_shared_sidebar_view::run),
    (83, "shared_custom_order", v083_shared_custom_order::run),
    (84, "favorite_to_pin", v084_favorite_to_pin::run),
    (85, "mcp_section", v085_mcp_section::run),
    (
        86,
        "default_instructions_sent",
        v086_default_instructions_sent::run,
    ),
    (
        87,
        "suggestion_dismissal_trigger",
        v087_suggestion_dismissal_trigger::run,
    ),
    (88, "live_attach_default", v088_live_attach_default::run),
    (89, "elicitation_mode_tag", v089_elicitation_mode_tag::run),
    (90, "retire_web_tour_seen", v090_retire_web_tour_seen::run),
    (91, "auto_start_in_flight", v091_auto_start_in_flight::run),
    (
        92,
        "auto_start_attribution",
        v092_auto_start_attribution::run,
    ),
    (93, "agent_hooks_setting", v093_agent_hooks_setting::run),
    (94, "projects_more_options", v094_projects_more_options::run),
    (95, "cursor_agent_command", v095_cursor_agent_command::run),
    (
        96,
        "transcript_grouping_column",
        v096_transcript_grouping_column::run,
    ),
    (97, "acp_waits", v097_acp_waits::run),
    (98, "fixed_session_opening", v098_fixed_session_opening::run),
    (
        99,
        "runtime_filter_core_target",
        v099_runtime_filter_core_target::run,
    ),
    (
        100,
        "retire_bundled_acp_agent",
        v100_retire_bundled_acp_agent::run,
    ),
    (
        101,
        "plugin_grant_run_files",
        v101_plugin_grant_run_files::run,
    ),
    (
        102,
        "suggestion_link_displaced",
        v102_suggestion_link_displaced::run,
    ),
    (103, "push_login_ids", v103_push_login_ids::run),
    (
        104,
        "drop_event_sequence_index",
        v104_drop_event_sequence_index::run,
    ),
    (105, "mcp_drift_stores", v105_mcp_drift_stores::run),
];

/// The data-schema version this build targets, i.e. the version every install
/// converges to after a successful startup (migration failures abort boot, so a
/// running install is always at this version). Surfaced in telemetry as a coarse
/// version-health signal; see `crate::telemetry`.
pub fn current_schema_version() -> u32 {
    CURRENT_VERSION
}

/// Check whether there are any pending migrations to run.
pub fn has_pending_migrations() -> bool {
    get_current_version() < CURRENT_VERSION
}

/// Check compatibility before changing or stopping a managed daemon.
pub fn ensure_schema_supported() -> Result<u32> {
    let app = crate::session::get_app_dir_path()?;
    if !app.try_exists()? {
        return Ok(0);
    }
    let current = afk_schema::read_cursor(&app)?;
    ensure_supported_version(current, CURRENT_VERSION)?;
    lineage::admit(&app, current)?;
    Ok(current)
}

/// The detached daemon child must observe its parent's completed migration.
pub fn assert_schema_current() -> Result<()> {
    let current = ensure_schema_supported()?;
    anyhow::ensure!(
        current == CURRENT_VERSION,
        "data schema version {current} is behind this build ({CURRENT_VERSION}); \
         the parent `aoe serve` must migrate before launching the daemon child"
    );
    Ok(())
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum SandboxMigrationError {
    #[error("sandbox migration is pending")]
    Deferred,
    #[error("sandbox migration failed")]
    Failed,
}

impl SandboxMigrationError {
    pub fn api_code(self) -> crate::daemon::ApiErrorCode {
        match self {
            Self::Deferred => crate::daemon::ApiErrorCode::SandboxMigrationDeferred,
            Self::Failed => crate::daemon::ApiErrorCode::SandboxMigrationFailed,
        }
    }
}

/// Move this session's shared sandbox store and isolate its native content,
/// reporting copy progress to the caller. Unproven content remains pending.
pub fn migrate_sandbox_store_for_with(
    id: &str,
    reporter: Option<progress::Reporter>,
    store: &dyn crate::session::SessionStore,
    runtime: &crate::containers::ContainerRuntime,
) -> Result<()> {
    if get_current_version() < 27 {
        return Ok(());
    }
    let _installed = progress::install(reporter);
    v027_isolate_sandbox_stores::migrate_instance(id, store, runtime)?;
    v033_isolate_sandbox_content::migrate_instance(id, runtime)
}

/// A live daemon or concurrent migration blocks the schema write. Callers
/// downcast to offer a restart.
#[derive(Debug, thiserror::Error)]
#[error("{0}; schema migration refused. Run `aoe serve --restart` with the new binary, or stop the daemon through its manager")]
pub struct DaemonBlocksMigration(pub &'static str);

pub fn run_migrations() -> Result<()> {
    run_migrations_with(None)
}

/// Run all pending migrations, sending [`progress::Event`]s to `reporter` so a
/// long one (store copies, container probes) reads as work, not a hang.
///
/// A still-pending sandbox store move is *not* retried here: v027's rows move
/// when their session next needs a container, or all at once under
/// [`run_migrations_announced`] for `aoe migrate`. This path only advances the
/// schema version and reports the migrations it actually runs.
pub fn run_migrations_with(reporter: Option<progress::Reporter>) -> Result<()> {
    run_migrations_inner(reporter, false, None, None)
}

/// [`run_migrations_with`] for an explicit `aoe migrate`: a pending sandbox
/// store move also narrates what is still pending and why.
pub fn run_migrations_announced(reporter: Option<progress::Reporter>) -> Result<()> {
    run_migrations_inner(reporter, true, None, None)
}

pub fn reconcile_serve_launch_under_transaction(
    transaction: &crate::daemon::lifecycle::Transaction,
) -> Result<()> {
    v059_reconcile_serve_passphrase_policy::run_with_transaction(transaction)
}

/// Whether reconciliation accepts this `serve.launch` schema and shape.
pub fn validate_serve_launch_schema(
    record: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    v059_reconcile_serve_passphrase_policy::validate_record_schema(record)
}

pub fn run_migrations_under_exclusion(
    reporter: Option<progress::Reporter>,
    announce: bool,
    transaction: &crate::daemon::lifecycle::Transaction,
    serve: &crate::daemon::serve_lock::ServeLock,
) -> Result<()> {
    run_migrations_inner(reporter, announce, Some(transaction), Some(serve))
}

/// Establish lineage before logging or any other persistent startup write.
/// The marker identifies history; only the schema cursor records migration progress.
pub fn admit_startup_store() -> Result<()> {
    let _admitted = lock_admitted_store()?;
    Ok(())
}

fn lock_admitted_store() -> Result<(std::path::PathBuf, std::fs::File, u32)> {
    let app = crate::session::get_app_dir()?;
    // Refuse ambiguous stores before creating even the runner's lock file.
    let current = afk_schema::read_cursor(&app)?;
    ensure_supported_version(current, CURRENT_VERSION)?;
    lineage::admit(&app, current)?;
    let runner_lock = runner_lock::acquire(std::time::Duration::from_secs(30))?;
    let current = afk_schema::read_cursor(&app)?;
    ensure_supported_version(current, CURRENT_VERSION)?;
    lineage::admit(&app, current)?;
    afk_schema::ensure_mainline(&app, current)?;
    lineage::publish(&app)?;
    Ok((app, runner_lock, current))
}

fn run_migrations_inner(
    reporter: Option<progress::Reporter>,
    announce: bool,
    transaction: Option<&crate::daemon::lifecycle::Transaction>,
    serve: Option<&crate::daemon::serve_lock::ServeLock>,
) -> Result<()> {
    let _installed = progress::install(reporter);
    let _announced = progress::install_announced(announce);
    let (app, _runner_lock, current) = lock_admitted_store()?;
    // Older daemons know serve.lock but not the lifecycle transaction. Hold
    // both before the first schema write; standalone callers include the TUI.
    let owned_transaction;
    let transaction = if (current < CURRENT_VERSION || announce) && transaction.is_none() {
        // A concurrent migrator holds this through its migration and the daemon
        // start it hands off to; match the async acquire bound.
        owned_transaction = crate::daemon::lifecycle::Transaction::acquire_blocking_for(
            std::time::Duration::from_secs(60),
        )?;
        Some(&owned_transaction)
    } else {
        transaction
    };
    // Another migrator may have completed while we acquired its transaction.
    let current = afk_schema::read_cursor(&app)?;
    ensure_supported_version(current, CURRENT_VERSION)?;
    afk_schema::ensure_mainline(&app, current)?;
    let owned_serve;
    let serve = if (current < CURRENT_VERSION || announce) && serve.is_none() {
        owned_serve = crate::daemon::serve_lock::try_lock_serve()?.ok_or(DaemonBlocksMigration(
            "A daemon or migration is starting or running",
        ))?;
        Some(&owned_serve)
    } else {
        serve
    };
    if current < CURRENT_VERSION || announce {
        let transaction = transaction.context("Missing migration lifecycle transaction")?;
        // Drop this probe before v059 and explicit recovery take nested lifetime
        // and state exclusions. The held transaction and serve lock exclude starts.
        let _lifetime = transaction
            .try_lifetime()?
            .ok_or(DaemonBlocksMigration("A daemon still owns its lifetime"))?;
        if crate::daemon::status::daemon_status() != crate::daemon::status::DaemonStatus::Absent {
            return Err(
                DaemonBlocksMigration("Existing daemon identity is live or ambiguous").into(),
            );
        }
    }
    debug!("Current schema version: {}", current);
    if current < CURRENT_VERSION {
        let pending: Vec<&Migration> = MIGRATIONS
            .iter()
            .filter(|(version, ..)| *version > current)
            .collect();
        for (index, (version, name, run)) in pending.iter().enumerate() {
            let start = std::time::Instant::now();
            info!(target: "migrations", version, name, "running migration");
            progress::report(progress::Event::Started {
                version: *version,
                name,
                position: index + 1,
                total: pending.len(),
            });
            match (*version, transaction) {
                (59, Some(transaction)) => {
                    v059_reconcile_serve_passphrase_policy::run_with_exclusion(transaction, serve)
                }
                _ => run(),
            }
            .and_then(|()| set_version(*version))
            // Names the step a user must look at; the cause stays in the chain.
            .with_context(|| format!("migration v{version:03} ({name}) failed"))?;
            progress::report(progress::Event::Finished {
                version: *version,
                elapsed: start.elapsed(),
            });
            info!(target: "migrations", version, name, duration_ms = start.elapsed().as_millis() as u64, "migration completed");
        }
    }
    if current == CURRENT_VERSION || (announce && current >= v033_isolate_sandbox_content::VERSION)
    {
        v027_isolate_sandbox_stores::reconcile_pending(announce)?;
        v033_isolate_sandbox_content::reconcile_pending(announce)?;
    }
    // A run that just executed v002 already probed Docker.
    if current >= 2 {
        retry_unfinished(announce, transaction, serve)?;
    }
    if announce {
        run_explicit_recovery(transaction, serve)?;
    }
    Ok(())
}

/// Carry pending Cursor command work before a profile directory moves.
pub(crate) fn profile_renaming(app_dir: &std::path::Path, old: &str, new: &str) -> Result<()> {
    v095_cursor_agent_command::profile_renaming(app_dir, old, new)
        .context("Cannot carry unfinished migration work to the new profile name")
}

/// Retire pending work only after the old profile directory is gone.
pub(crate) fn profile_gone(app_dir: &std::path::Path, name: &str) {
    if let Err(error) = v095_cursor_agent_command::profile_gone(app_dir, name) {
        tracing::warn!(target: "migrations.v095", %error, name, "Cursor commands stay owed under a profile name that is gone");
    }
}

fn ensure_supported_version(current: u32, supported: u32) -> Result<()> {
    if current > supported {
        anyhow::bail!(
            "data schema version {current} is newer than this build supports ({supported}); refusing to downgrade"
        );
    }
    Ok(())
}

/// Rerun v103 (upstream v089) and retry v002's deferred import under the
/// exclusion a migration needs: serve.lock, which also serializes v002's
/// marker, and no live daemon. Ordinary TUI and CLI starts hold neither, so
/// only daemon starts and `aoe migrate` retry.
fn retry_unfinished(
    explicit: bool,
    transaction: Option<&crate::daemon::lifecycle::Transaction>,
    serve: Option<&crate::daemon::serve_lock::ServeLock>,
) -> Result<()> {
    let (Some(transaction), Some(_)) = (transaction, serve) else {
        return Ok(());
    };
    if !matches!(transaction.try_lifetime(), Ok(Some(_)))
        || crate::daemon::status::daemon_status() != crate::daemon::status::DaemonStatus::Absent
    {
        return Ok(());
    }
    v103_push_login_ids::run()?;
    v002_seed_sandbox_from_volumes::retry(explicit)
}

fn run_explicit_recovery(
    transaction: Option<&crate::daemon::lifecycle::Transaction>,
    serve: Option<&crate::daemon::serve_lock::ServeLock>,
) -> Result<()> {
    let owned_transaction;
    let transaction = match transaction {
        Some(transaction) => transaction,
        None => {
            owned_transaction = crate::daemon::lifecycle::Transaction::acquire_blocking_for(
                std::time::Duration::from_secs(10),
            )?;
            &owned_transaction
        }
    };
    let owned_serve;
    let serve = match serve {
        Some(serve) => serve,
        None => {
            owned_serve = crate::daemon::serve_lock::try_lock_serve()?.ok_or_else(|| {
                anyhow::anyhow!(
                    "Daemon or migration owns serve.lock; explicit scope recovery refused"
                )
            })?;
            &owned_serve
        }
    };
    crate::daemon::serve_lock::with_inactive_serve_state(transaction, Some(serve), |_| {
        recovery::reconcile_repaired_components()?;
        // Explicit recovery also retries repaired handoff metadata after the schema pass.
        v075_terminal_handoff_outcome::run()?;
        v083_shared_custom_order::recover()?;
        v084_favorite_to_pin::recover()?;
        v095_cursor_agent_command::recover()
    })?;
    legacy_scope_recovery::run_under_exclusion(transaction, serve)
}

/// Get the schema version from the selected app directory.
fn get_current_version() -> u32 {
    crate::session::get_app_dir()
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join(VERSION_FILE)).ok())
        .and_then(|content| content.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

/// Write the version to the current app directory.
fn set_version(version: u32) -> Result<()> {
    let dir = crate::session::get_app_dir()?;
    let version_file = dir.join(VERSION_FILE);
    crate::session::atomic_write(&version_file, version.to_string().as_bytes())?;
    debug!("Updated schema version to {}", version);
    Ok(())
}

/// Explicit provenance for hand-built fork fixtures, never release captures or runtime inference.
#[cfg(any(test, debug_assertions))]
pub fn synthetic_fork_fixture(app: &std::path::Path) -> Result<()> {
    lineage::publish(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    // These hand-built fixtures model maintained-fork histories, not release captures.
    fn set_version(version: u32) -> Result<()> {
        lineage::publish(&crate::session::get_app_dir()?)?;
        super::set_version(version)
    }

    /// Synthetic fork-73 fixture retained from the v1.27 integration tests.
    #[test]
    #[serial_test::serial]
    fn deployed73_upgrade_appends_upstream_migrations_and_preserves_fork_state() {
        use std::os::unix::fs::PermissionsExt;
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        let profile = app.join("profiles/personal");
        fs::create_dir_all(&profile).unwrap();
        let config = "default_profile = 'personal'\n[session]\nshow_session_colors = true\n[sandbox]\ndefault_image = 'ghcr.io/agent-of-empires/aoe-sandbox:latest'\n";
        fs::write(app.join("config.toml"), config).unwrap();
        fs::write(
            profile.join("config.toml"),
            "[sandbox]\ndefault_image = 'my-private-image:1'\n",
        )
        .unwrap();
        let state = b"[repo_appearances]\nalias = 'Keep my alias'\ncolor = 'purple'\n";
        fs::write(app.join("state.toml"), state).unwrap();
        fs::write(app.join("afk-retained"), b"retained authority").unwrap();
        let mut row = crate::session::Instance::new("retained color", "/tmp/repo");
        row.source_profile = "personal".into();
        let intent = crate::session::test_support::launch_owed_handoff(&row);
        let mut row = serde_json::to_value(row).unwrap();
        let mut handoff = serde_json::to_value(&intent).unwrap();
        handoff.as_object_mut().unwrap().remove("outcome");
        row["terminal_handoff"] = handoff;
        row["color"] = serde_json::json!("purple");
        row["opaque_fork_state"] = serde_json::json!({"retain": 17});
        let sessions = profile.join("sessions.json");
        fs::write(&sessions, serde_json::to_vec(&vec![row.clone()]).unwrap()).unwrap();
        let log = app.join("acp_events.db.bak");
        fs::write(&log, b"retained event log backup").unwrap();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
        let evidence = b"Plugin staging acquisition started; verify the volume and its writers before removing this marker.\nmount=/unproven/legacy-stage\n";
        fs::write(app.join(crate::plugin::install::STAGING_MARKER), evidence).unwrap();
        set_version(73).unwrap();

        for _ in 0..2 {
            run_migrations().unwrap();
            assert_eq!(get_current_version(), CURRENT_VERSION);
            let migrated: serde_json::Value =
                serde_json::from_slice(&fs::read(&sessions).unwrap()).unwrap();
            let mut expected = row.clone();
            expected["terminal_handoff"]["outcome"] = serde_json::to_value(intent.outcome).unwrap();
            expected["default_instructions_sent"] = serde_json::json!(true);
            assert_eq!(migrated, serde_json::json!([expected]));
            // Upstream's v082 adds the shared grouping; the fork's repo appearances stay.
            let migrated_state: toml::Table = fs::read_to_string(app.join("state.toml"))
                .unwrap()
                .parse()
                .unwrap();
            let original_state: toml::Table = std::str::from_utf8(state).unwrap().parse().unwrap();
            assert_eq!(
                migrated_state["repo_appearances"],
                original_state["repo_appearances"]
            );
            assert_eq!(
                fs::read(app.join("afk-retained")).unwrap(),
                b"retained authority"
            );
            assert_eq!(fs::read(&log).unwrap(), b"retained event log backup");
            assert_eq!(
                fs::metadata(&log).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let config: toml::Table = fs::read_to_string(app.join("config.toml"))
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(
                config["session"]["show_session_colors"].as_bool(),
                Some(true)
            );
            assert!(config["sandbox"].get("default_image").is_none());
            let profile_config: toml::Table = fs::read_to_string(profile.join("config.toml"))
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(
                profile_config["sandbox"]["default_image"].as_str(),
                Some("my-private-image:1")
            );
            assert_eq!(
                fs::read(app.join(crate::plugin::install::STAGING_MARKER)).unwrap(),
                evidence
            );
            assert!(app.join(crate::plugin::install::RECOVERY_MARKER).is_file());
        }
    }

    #[test]
    #[serial_test::serial]
    // Synthetic fork-68 fixture retained from the v1.27 integration tests.
    fn fork68_upgrade_preserves_history_and_promotes_the_served_worker_cap() {
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        for (path, bytes) in [
            (
                "config.toml",
                "default_profile = 'personal'\n[acp]\nmax_concurrent_workers = 100\n",
            ),
            (
                "profiles/personal/config.toml",
                "[acp]\nmax_concurrent_workers = 3\n",
            ),
            (
                "profiles/work/config.toml",
                "[acp]\nmax_concurrent_workers = 7\n",
            ),
            ("serve.rollback.launch", r#"{"profile":"work"}"#),
            ("afk-authority-v3/retained.json", "retained fork authority"),
        ] {
            let path = app.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        let schema = crate::events::Schema::new("acp").unwrap();
        let database = app.join("acp_events.db");
        let conn = crate::events::open(&database, &schema).unwrap();
        let event = serde_json::to_string(&crate::acp::state::Event::ThinkingStarted).unwrap();
        crate::events::insert_event(&conn, &schema, "retained", 7, &event, 1).unwrap();
        drop(conn);
        set_version(68).unwrap();
        let mut identity = None;
        for _ in 0..2 {
            run_migrations().unwrap();
            assert_eq!(get_current_version(), CURRENT_VERSION);
            let conn = rusqlite::Connection::open(&database).unwrap();
            let observed: (String, String) = conn.query_row(
                "SELECT e.event_json, v.version FROM acp_events e JOIN acp_history_versions v USING(session_id) WHERE e.session_id = 'retained' AND e.seq = 7",
                [], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!(observed.0, event);
            if let Some(prior) = &identity {
                assert_eq!(&observed.1, prior);
            }
            identity = Some(observed.1);
            let global: toml::Table = fs::read_to_string(app.join("config.toml"))
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(
                global["acp"]["max_concurrent_workers"].as_integer(),
                Some(7)
            );
            for profile in ["personal", "work"] {
                let config: toml::Table =
                    fs::read_to_string(app.join(format!("profiles/{profile}/config.toml")))
                        .unwrap()
                        .parse()
                        .unwrap();
                assert!(config.is_empty());
            }
            assert_eq!(
                fs::read(app.join("afk-authority-v3/retained.json")).unwrap(),
                b"retained fork authority"
            );
        }
    }

    #[test]
    #[serial_test::serial]
    fn schema54_upgrade_pauses_legacy_arcs_without_touching_newer_main_state() {
        use serde_json::json;
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        let profile = app.join("profiles/test");
        fs::create_dir_all(&profile).unwrap();
        let session = crate::session::Instance::new("legacy", "/tmp/legacy");
        let mut row = serde_json::to_value(&session).unwrap();
        let at = "2026-10-20T01:02:03Z";
        row["work_arc_enabled"] = true.into();
        row["work_arc"] = json!({
            "record":{"identity":{"session_id":session.id,"pi_id":"old-pi","launch_id":"old-launch","generation":1,"leaf":"old-turn"},
                "at":at,"arc":{"goal":"Keep goal","now":"Old progress","remaining":"Checks","next":"Review"},
                "selected_route":"fake/route","provider":"fake","model":"test","usage":null},
            "attempts":[at],"pending":"stale-nonce","failed":false,"unavailable":false,"cleared":false,"epoch":7,"cost":"Unknown"
        });
        row["unrelated_current_main_field"] =
            json!({"research":"keep", "documents":["keep"], "workshop":"keep"});
        let original = serde_json::to_vec(&json!([row])).unwrap();
        let path = profile.join("sessions.json");
        fs::write(&path, &original).unwrap();
        synthetic_fork_fixture(&app).unwrap();
        fs::write(app.join(VERSION_FILE), "54").unwrap();
        let sentinels = [
            "afk-control",
            "afk-runtime",
            "afk-settlement",
            "research-requests",
            "document-conversations",
            "skill-workshop",
        ];
        for name in sentinels {
            fs::create_dir_all(app.join(name)).unwrap();
            fs::write(
                app.join(name).join("retained.json"),
                b"SYNTHETIC_UNRELATED_STATE",
            )
            .unwrap();
        }
        run_migrations().unwrap();
        let migrated: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            migrated[0]["work_arc_enabled"], false,
            "legacy conversation-only consent cannot become Session-lifetime consent"
        );
        assert_eq!(migrated[0]["work_arc"]["attempts"], json!([at]));
        assert_eq!(migrated[0]["work_arc"]["pending"], serde_json::Value::Null);
        assert_eq!(migrated[0]["work_arc"]["epoch"], 8);
        assert_eq!(
            migrated[0]["unrelated_current_main_field"],
            row["unrelated_current_main_field"]
        );
        assert_eq!(get_current_version(), CURRENT_VERSION);
        let registry = fs::read(&path).unwrap();
        assert!(
            fs::read_dir(&profile)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .any(|entry| {
                    entry.file_name().to_string_lossy().contains("migration")
                        && fs::read(entry.path()).ok().as_deref() == Some(original.as_slice())
                }),
            "migration keeps an exact old-shape backup"
        );
        for name in sentinels {
            assert_eq!(
                fs::read(app.join(name).join("retained.json")).unwrap(),
                b"SYNTHETIC_UNRELATED_STATE"
            );
        }
        run_migrations().unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            registry,
            "second startup is byte-idempotent"
        );
    }

    // CRA-1131: an app dir that is the user's own symlink (for example
    // ~/.config/agent-of-empires -> ~/.agent-of-empires) must still run
    // migrations; anchoring refused the symlinked leaf, so every command failed.
    #[test]
    #[serial_test::serial]
    fn migrations_run_when_the_app_dir_is_a_symlink() {
        let home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        let real = home.path().join("real-app-dir");
        fs::remove_dir_all(&app).unwrap();
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &app).unwrap();
        synthetic_fork_fixture(&real).unwrap();
        // Start just below the AFK schema: the runner lock and AFK migrations
        // still anchor the symlinked app dir, but no historical host-hook
        // migration (agent homes, /tmp/aoe-hooks) runs from this test.
        fs::write(
            real.join(VERSION_FILE),
            (crate::session::afk::schema::CONTROL - 1).to_string(),
        )
        .unwrap();
        run_migrations().expect("migrations through a symlinked app dir");
        assert_eq!(get_current_version(), CURRENT_VERSION);
        assert!(
            real.join(".migration-runner.lock").exists(),
            "lock lives in the resolved dir"
        );
        assert!(
            fs::symlink_metadata(&app).unwrap().file_type().is_symlink(),
            "the user's symlink is kept"
        );
    }

    #[test]
    #[serial_test::serial]
    fn concurrent_new_runners_reread_schema_after_the_stable_lock() {
        use std::time::Duration;
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        synthetic_fork_fixture(&app).unwrap();
        fs::write(app.join(VERSION_FILE), "35").unwrap();
        let held = runner_lock::acquire(Duration::ZERO).unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        let peers: Vec<_> = (0..2)
            .map(|_| {
                let sent = sent.clone();
                std::thread::spawn(move || {
                    assert_eq!(get_current_version(), 35);
                    assert!(runner_lock::acquire(Duration::ZERO).is_err());
                    sent.send(()).unwrap();
                    run_migrations().unwrap();
                })
            })
            .collect();
        received.recv_timeout(Duration::from_secs(3)).unwrap();
        received.recv_timeout(Duration::from_secs(3)).unwrap();
        drop(held);
        for peer in peers {
            peer.join().unwrap();
        }
        assert_eq!(get_current_version(), CURRENT_VERSION);
        assert!(crate::session::afk::authority::migration::run_at(&app).is_err());
        assert!(crate::session::afk::authority::migration_v2::run_at(&app).is_err());
        crate::session::afk::authority::migration_v3::run_at(&app).unwrap();
        let state: serde_json::Value = serde_json::from_slice(
            &fs::read(app.join("afk-authority-v3/migration/manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(state["phase"], "complete");
        fs::remove_file(app.join(".migration-runner.lock")).unwrap();
        std::os::unix::fs::symlink("/missing", app.join(".migration-runner.lock")).unwrap();
        assert!(run_migrations().is_err());
    }

    #[test]
    #[serial_test::serial]
    fn wake_preparation_sync_failure_retries_before_schema_publication() {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        synthetic_fork_fixture(&app).unwrap();
        crate::session::afk::authority::migration_v2::initialize_test(&app);
        crate::session::afk::authority::migration_v3::run_at(&app).unwrap();
        let root = app.join("afk-authority-v3/automatic-wake");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(root.join("writer.lock"))
            .unwrap()
            .sync_all()
            .unwrap();
        let manifest = app.join("afk-authority-v3/migration/manifest.json");
        let original = fs::read(&manifest).unwrap();
        crate::session::anchored_fs::FAIL_SYNC_ONCE.set(Some(root.clone()));
        assert!(run_migrations().is_err());
        crate::session::anchored_fs::FAIL_SYNC_ONCE.set(None);
        assert!(
            root.join("version.json").exists(),
            "version record rename preceded failed directory sync"
        );
        assert_eq!(get_current_version(), afk_schema::BATCHES);
        run_migrations().unwrap();
        assert_eq!(get_current_version(), CURRENT_VERSION);
        assert_eq!(fs::read(&manifest).unwrap(), original);
        let mut instance = crate::session::Instance::new("later authority", app.to_str().unwrap());
        instance.source_profile = "alpha".into();
        crate::session::afk::control(&instance, crate::session::afk::Operation::Off).unwrap();
        let snapshot = app.join("afk-authority-v3/profiles/alpha/snapshot.json");
        let advanced = fs::read(&snapshot).unwrap();
        crate::session::anchored_fs::FAIL_SYNC_ONCE.set(Some(root));
        assert!(v048_afk_usage_guards::run().is_err());
        crate::session::anchored_fs::FAIL_SYNC_ONCE.set(None);
        v048_afk_usage_guards::run().unwrap();
        assert_eq!(fs::read(snapshot).unwrap(), advanced);
        assert_eq!(get_current_version(), CURRENT_VERSION);
    }

    #[test]
    #[serial_test::serial]
    fn pending_schema_migration_preserves_marker_under_active_daemon_exclusion() -> Result<()> {
        for borrowed in [false, true] {
            let home = tempfile::tempdir()?;
            let _home = crate::session::test_support::isolate_app_dir_at(home.path());
            let app = crate::session::get_app_dir()?;
            std::fs::create_dir_all(&app)?;
            set_version(CURRENT_VERSION - 1)?;
            let marker = std::fs::read(app.join(VERSION_FILE))?;
            let transaction = borrowed
                .then(|| {
                    crate::daemon::lifecycle::Transaction::acquire_blocking_for(
                        std::time::Duration::from_secs(1),
                    )
                })
                .transpose()?;
            let serve = crate::daemon::serve_lock::try_lock_serve()?.unwrap();
            let _lifetime = transaction
                .as_ref()
                .map(crate::daemon::lifecycle::Transaction::lifetime)
                .transpose()?;
            let result = match &transaction {
                Some(transaction) => {
                    run_migrations_under_exclusion(None, false, transaction, &serve)
                }
                None => run_migrations(),
            };
            assert!(
                result.is_err(),
                "active daemon exclusion must block migration"
            );
            assert_eq!(std::fs::read(app.join(VERSION_FILE))?, marker);
        }
        Ok(())
    }

    #[test]
    fn test_migrations_are_sequential() {
        let mut prev = 0;
        for (version, ..) in MIGRATIONS {
            assert!(*version > prev, "Migration {version} should be > {prev}");
            prev = *version;
        }
        assert_eq!(prev, CURRENT_VERSION);
    }

    #[test]
    #[serial_test::serial]
    fn a_held_serve_lock_refuses_migration_with_a_typed_error() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        synthetic_fork_fixture(&app).unwrap();
        fs::write(app.join(VERSION_FILE), "1").unwrap();
        let _held = crate::daemon::serve_lock::try_lock_serve()
            .unwrap()
            .unwrap();

        let error = run_migrations().unwrap_err();

        assert!(error.is::<DaemonBlocksMigration>());
        assert!(error.to_string().starts_with(
            "A daemon or migration is starting or running; schema migration refused."
        ));
    }

    #[test]
    #[serial_test::serial]
    fn selected_app_dir_refuses_a_newer_schema() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        let marker = (CURRENT_VERSION + 1).to_string();
        fs::write(app.join(VERSION_FILE), &marker).unwrap();
        let retained = b"[session]\nshow_session_colors = true\n";
        fs::write(app.join("config.toml"), retained).unwrap();

        let error = run_migrations().unwrap_err().to_string();

        assert!(error.contains("refusing to downgrade"));
        assert_eq!(fs::read_to_string(app.join(VERSION_FILE)).unwrap(), marker);
        assert_eq!(fs::read(app.join("config.toml")).unwrap(), retained);
    }

    #[test]
    #[serial_test::serial]
    fn document_schema_51_upgrade_preserves_rows_and_fences_old_readers() {
        let _home = crate::session::test_support::isolate_app_dir();
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        synthetic_fork_fixture(&app).unwrap();
        fs::write(app.join(VERSION_FILE), "51").unwrap();
        let mut instance = crate::session::Instance::new("Document", "/managed/scratch/document");
        instance.tool = "pi".into();
        instance.scratch = true;
        instance.command = "ledger run pi --profile aoe-document-work --".into();
        instance.extra_args = crate::session::tailored::document::restrictive_args();
        let sid = "original-native-conversation";
        let transcript = "/protected/ledger/runtime/sessions/document.jsonl";
        instance.set_agent_conversation(
            Some(sid.into()),
            Some(crate::session::ConversationBinding {
                session_id: sid.into(),
                execution: Some(crate::session::ExecutionBinding {
                    agent: "pi".into(),
                    stores: vec!["/protected/ledger/runtime/sessions".into()],
                    configuration: vec![crate::session::ExecutionLocation {
                        filesystem: "host".into(),
                        path: "/protected/ledger/runtime".into(),
                    }],
                    cwd: instance.project_path.clone().into(),
                    cwd_filesystem: "host".into(),
                    filesystem: "host".into(),
                    exported_default_store: None,
                }),
                provenance: crate::session::ConversationProvenance::Observed,
                transcript_path: Some(transcript.into()),
            }),
            Some(transcript.into()),
        );
        let storage = crate::session::Storage::new_unwatched("document-test").unwrap();
        storage
            .update(|rows, _| {
                rows.push(instance.clone());
                Ok(())
            })
            .unwrap();
        let before = fs::read(storage.sessions_path()).unwrap();
        let row: serde_json::Value = serde_json::from_slice(&before).unwrap();
        assert_eq!(row[0]["tool"], "pi");
        assert_eq!(row[0]["scratch"], true);
        assert_eq!(row[0]["command"], instance.command);
        assert_eq!(row[0]["extra_args"], instance.extra_args);
        assert_eq!(row[0]["agent_session_id"], "original-native-conversation");
        assert!(
            row[0].get("resume_intent").is_none(),
            "default continuation uses existing fields"
        );
        assert_eq!(row[0]["agent_session_binding"]["session_id"], sid);
        assert_eq!(
            row[0]["agent_session_binding"]["execution"]["stores"][0],
            "/protected/ledger/runtime/sessions"
        );
        assert_eq!(row[0]["pi_session_path"], transcript);
        run_migrations().unwrap();
        assert_eq!(get_current_version(), CURRENT_VERSION);
        // Upstream's v086 marks the row's default instructions as sent; nothing else changes.
        let mut expected = row.clone();
        expected[0]["default_instructions_sent"] = serde_json::json!(true);
        let migrated = fs::read(storage.sessions_path()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&migrated).unwrap(),
            expected
        );
        run_migrations().unwrap();
        assert_eq!(fs::read(storage.sessions_path()).unwrap(), migrated);
        // Mirror the schema-51 startup fence against the newly published cursor.
        let cursor = afk_schema::read_cursor(&app).unwrap();
        assert!(ensure_supported_version(cursor, 51)
            .unwrap_err()
            .to_string()
            .contains("refusing to downgrade"));
    }

    #[test]
    #[serial_test::serial]
    fn the_daemon_child_check_refuses_a_schema_it_would_have_to_migrate() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join(VERSION_FILE), (CURRENT_VERSION - 1).to_string()).unwrap();

        let error = assert_schema_current().unwrap_err().to_string();

        assert!(
            error.contains("behind this build"),
            "a behind schema must be refused, not silently migrated: {error}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn the_daemon_child_check_passes_on_a_migrated_schema() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join(VERSION_FILE), CURRENT_VERSION.to_string()).unwrap();

        assert!(assert_schema_current().is_ok());
    }

    #[test]
    #[serial_test::serial]
    fn the_daemon_child_check_refuses_a_newer_schema_too() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join(VERSION_FILE), (CURRENT_VERSION + 1).to_string()).unwrap();

        assert!(assert_schema_current()
            .unwrap_err()
            .to_string()
            .contains("refusing to downgrade"));
    }

    /// Upgrading preserves the sort order, and a second run leaves state untouched.
    #[test]
    #[serial_test::serial]
    fn schema_34_advances_and_keeps_its_sort_order() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        synthetic_fork_fixture(&app).unwrap();
        fs::write(app.join(VERSION_FILE), "34").unwrap();
        let state = "sort_order = \"name\"\n";
        fs::write(app.join("state.toml"), state).unwrap();
        assert_eq!(
            crate::session::config::AppStateConfig::load()
                .unwrap()
                .sort_order,
            Some(crate::session::config::SortOrder::Name),
            "the fixture holds a non-default order the previous schema can read"
        );

        run_migrations().unwrap();
        let advanced = get_current_version();
        assert!(advanced > 34, "the version advances past 34, to {advanced}");
        assert_eq!(advanced, CURRENT_VERSION);
        assert_eq!(
            crate::session::config::AppStateConfig::load()
                .unwrap()
                .sort_order,
            Some(crate::session::config::SortOrder::Name)
        );
        let migrated_state = fs::read_to_string(app.join("state.toml")).unwrap();

        run_migrations().unwrap();
        assert_eq!(get_current_version(), advanced, "a second run stays put");
        assert_eq!(
            fs::read_to_string(app.join("state.toml")).unwrap(),
            migrated_state,
            "and leaves the state alone"
        );
    }

    #[test]
    #[serial_test::serial]
    fn schema_31_content_isolation_still_receives_upstream_provenance() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        synthetic_fork_fixture(&app).unwrap();
        fs::write(app.join(VERSION_FILE), "31").unwrap();
        fs::write(
            app.join("sessions.json"),
            r#"[{"id":"3131313131313131","agent_session_id":"old","resume_intent":{"kind":"Use","value":"target"},"retroactive_capture_excludes":["old"]}]"#,
        )
        .unwrap();

        run_migrations().unwrap();

        let rows: serde_json::Value =
            serde_json::from_slice(&fs::read(app.join("sessions.json")).unwrap()).unwrap();
        assert_eq!(rows[0]["agent_session_id"], "old");
        assert_eq!(rows[0]["agent_session_binding"]["provenance"], "unknown");
        assert!(rows[0]["agent_session_binding"]["execution"].is_null());
        assert_eq!(rows[0]["resume_binding"]["session_id"], "target");
        assert_eq!(
            rows[0]["retroactive_capture_excludes"][0]["session_id"],
            "old"
        );
        assert_eq!(get_current_version(), CURRENT_VERSION);
    }

    #[test]
    #[serial_test::serial]
    fn schema_33_upgrade_initializes_purge_ownership() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        synthetic_fork_fixture(&app).unwrap();
        fs::write(app.join(VERSION_FILE), "33").unwrap();

        run_migrations().unwrap();

        assert_eq!(get_current_version(), CURRENT_VERSION);
        let journal: serde_json::Value = serde_json::from_slice(
            &fs::read(app.join(crate::session::purge_owners::FILE_NAME)).unwrap(),
        )
        .unwrap();
        assert_eq!(journal["version"], 3);
        assert_eq!(journal["owners"], serde_json::json!([]));
    }

    #[test]
    #[serial_test::serial]
    fn current_schema_never_recreates_a_lost_purge_journal() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join(VERSION_FILE), CURRENT_VERSION.to_string()).unwrap();

        run_migrations().unwrap();
        let storage =
            crate::session::Storage::new_for_test_path("default", app.join("sessions.json"));
        assert!(crate::session::purge_owners::protection(&storage, None).is_err());
        assert!(!app.join(crate::session::purge_owners::FILE_NAME).exists());
    }

    #[test]
    #[serial_test::serial]
    fn oldest_migration_backup_of_an_upgrade_stays_readable_by_the_previous_release() {
        // v1.16.1 typed both of these as plain strings.
        #[derive(serde::Deserialize)]
        struct Pre116 {
            #[serde(default)]
            retroactive_capture_excludes: std::collections::HashSet<String>,
            pending_initial_turn: Option<String>,
        }

        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let app = crate::session::get_app_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        synthetic_fork_fixture(&app).unwrap();
        fs::write(app.join(VERSION_FILE), "28").unwrap();
        fs::write(
            app.join("sessions.json"),
            r#"[{"id":"2828282828282828","retroactive_capture_excludes":["legacy-sid"],"pending_initial_turn":"go"}]"#,
        )
        .unwrap();

        run_migrations().unwrap();

        let backups = crate::session::migration_backups(&app.join("sessions.json")).unwrap();
        assert!(
            !backups.is_empty(),
            "an upgrade that retypes a field must leave a migration backup"
        );

        let before: Vec<Pre116> =
            serde_json::from_slice(&fs::read(&backups[0].1).unwrap()).unwrap();
        assert!(before[0]
            .retroactive_capture_excludes
            .contains("legacy-sid"));
        assert_eq!(before[0].pending_initial_turn.as_deref(), Some("go"));
    }

    #[test]
    #[serial_test::serial]
    fn an_explicit_migrate_acts_on_both_sandbox_reconciliations_and_a_startup_only_reports() {
        let temp = tempfile::tempdir().unwrap();
        let _guard = crate::session::test_support::isolate_app_dir_at(temp.path());
        let _probes = v033_isolate_sandbox_content::install_test_reconcile_probes(
            |_| Ok(false),
            |_| Ok(true),
            |_| Ok(Vec::new()),
        );
        let app = crate::session::get_app_dir().unwrap();
        let home = dirs::home_dir().unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(home.join(".gemini/sandbox/history")).unwrap();
        fs::write(home.join(".gemini/sandbox/history/id.json"), b"legacy").unwrap();
        let mut instance =
            crate::session::Instance::new("One", temp.path().join("project").to_str().unwrap());
        instance.id = "one".into();
        instance.tool = "gemini".into();
        instance.sandbox_store_generation = 1;
        let mut row = serde_json::to_value(instance).unwrap();
        row["sandbox_info"] = serde_json::json!({
            "enabled":true, "image":"fixture", "container_name":"aoe-sandbox-fixture",
        });
        fs::write(
            app.join("sessions.json"),
            serde_json::to_vec(&[row]).unwrap(),
        )
        .unwrap();
        fs::write(app.join(VERSION_FILE), CURRENT_VERSION.to_string()).unwrap();
        crate::session::purge_owners::initialize(&app).unwrap();

        // A bare startup: both reconciliations defer, so neither commits.
        run_migrations_with(None).unwrap();
        let reported: serde_json::Value =
            serde_json::from_slice(&fs::read(app.join("sessions.json")).unwrap()).unwrap();
        assert_ne!(
            reported[0]["sandbox_store_generation"],
            current_store_generation(),
            "a startup must not act on the store move it reported as pending: {reported}"
        );
        assert_eq!(
            reported[0].get("sandbox_content_policy"),
            None,
            "a startup must not isolate the content it reported as pending: {reported}"
        );
        assert!(
            home.join(".gemini/sandbox").is_dir(),
            "the shared store a startup leaves pending must stay in place"
        );

        // The explicit `aoe migrate`: the same flag, now acting on both.
        run_migrations_announced(None).unwrap();
        let acted: serde_json::Value =
            serde_json::from_slice(&fs::read(app.join("sessions.json")).unwrap()).unwrap();
        assert_eq!(
            acted[0]["sandbox_store_generation"],
            current_store_generation(),
            "an explicit migrate must move the store it reported as pending: {acted}"
        );
        assert_eq!(
            acted[0]["sandbox_content_policy"],
            serde_json::json!(crate::migrations::v033_isolate_sandbox_content::CONTENT_POLICY),
            "an explicit migrate must isolate the content it reported as pending: {acted}"
        );
        assert!(
            !home.join(".gemini/sandbox").exists(),
            "a committed move retires the shared store it copied from"
        );
    }

    /// The generation a v027-committed row carries, as the JSON the registry
    /// holds it in.
    fn current_store_generation() -> serde_json::Value {
        serde_json::json!(u64::from(
            crate::session::config::container_config::CURRENT_SANDBOX_STORE_GENERATION
        ))
    }
    #[test]
    #[serial_test::serial]
    fn ordinary_current_schema_startup_never_runs_scope_authority_recovery() -> Result<()> {
        let home = tempfile::tempdir()?;
        let _home = crate::session::test_support::isolate_app_dir_at(home.path());
        let app = crate::session::get_app_dir()?;
        crate::session::purge_owners::initialize(&app)?;
        crate::tmux::tool_retirement::initialize(&app)?;
        let store = crate::session::Storage::new_unwatched("default")?;
        let mut row = crate::session::Instance::new("old", "/tmp/repo");
        row.view = crate::session::View::Terminal;
        row.terminal_scopes = None;
        store.update(|rows, _| {
            rows.push(row.clone());
            Ok(())
        })?;
        let workers = crate::process::worker_registry::workers_dir()?;
        std::fs::write(workers.join("quarantined.json"), b"{")?;
        set_version(CURRENT_VERSION)?;
        let before = std::fs::read(store.sessions_path())?;
        let transaction = crate::daemon::lifecycle::Transaction::acquire_blocking_for(
            std::time::Duration::from_secs(1),
        )?;
        let serve = crate::daemon::serve_lock::try_lock_serve()?.unwrap();
        run_migrations_under_exclusion(None, false, &transaction, &serve)?;
        assert_eq!(std::fs::read(store.sessions_path())?, before);
        assert_eq!(std::fs::read(workers.join("quarantined.json"))?, b"{");
        assert_eq!(get_current_version(), CURRENT_VERSION);
        assert!(run_migrations_under_exclusion(None, true, &transaction, &serve).is_err());
        assert_eq!(std::fs::read(store.sessions_path())?, before);
        Ok(())
    }

    #[test]
    #[serial_test::serial]
    fn explicit_recovery_runs_after_current_and_just_completed_migrations() -> Result<()> {
        for version in [CURRENT_VERSION, CURRENT_VERSION - 1] {
            let home = tempfile::tempdir()?;
            let _home = crate::session::test_support::isolate_app_dir_at(home.path());
            let app = crate::session::get_app_dir()?;
            crate::session::purge_owners::initialize(&app)?;
            crate::tmux::tool_retirement::initialize(&app)?;
            let store = crate::session::Storage::new_unwatched("default")?;
            let mut row = crate::session::Instance::new("old", "/tmp/repo");
            row.view = crate::session::View::Terminal;
            row.terminal_scopes = None;
            // Already marked, so the newest migration leaves the row's bytes alone.
            row.default_instructions_sent = true;
            store.update(|rows, _| {
                rows.push(row.clone());
                Ok(())
            })?;
            let mut persisted: serde_json::Value =
                serde_json::from_slice(&std::fs::read(store.sessions_path())?)?;
            persisted[0]["terminal_handoff"] = serde_json::Value::Null;
            std::fs::write(
                store.sessions_path(),
                serde_json::to_vec_pretty(&persisted)?,
            )?;
            set_version(version)?;
            let before = std::fs::read(store.sessions_path())?;
            let journal_path = app.join(crate::session::purge_owners::FILE_NAME);
            let journal_before = std::fs::read(&journal_path)?;
            let transaction = crate::daemon::lifecycle::Transaction::acquire_blocking_for(
                std::time::Duration::from_secs(1),
            )?;
            let serve = crate::daemon::serve_lock::try_lock_serve()?.unwrap();
            let unavailable = legacy_scope_recovery::test_support::deny_inventory();
            assert!(run_migrations_under_exclusion(None, true, &transaction, &serve).is_err());
            assert_eq!(unavailable.attempts(), 1);
            assert_eq!(get_current_version(), CURRENT_VERSION);
            assert_eq!(std::fs::read(store.sessions_path())?, before);
            assert_eq!(std::fs::read(journal_path)?, journal_before);
            assert!(crate::session::migration_backups(store.sessions_path())?.is_empty());
        }
        Ok(())
    }
}
