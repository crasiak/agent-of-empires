//! The assembled settings schema: every section's derived descriptors in one list.

use super::FieldDescriptor;
use crate::session::config::{
    AcpConfig, AuthConfig, BreakoutConfig, DiffConfig, LoggingConfig, McpConfig, SandboxConfig,
    ServeConfig, SessionConfig, SkillsConfig, SpeechConfig, SystemdSettings, TelemetryConfig,
    ThemeConfig, TmuxConfig, UpdatesConfig, WebConfig, WorktreeConfig,
};
use crate::sound::SoundConfig;
use crate::status_hooks::StatusHookConfig;

/// All settings descriptors, in section then field order.
pub fn schema() -> Vec<FieldDescriptor> {
    schema_ref().to_vec()
}

/// [`schema`] without the clone, for callers that only read.
pub fn schema_ref() -> &'static [FieldDescriptor] {
    static SCHEMA: std::sync::OnceLock<Vec<FieldDescriptor>> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(build_schema)
}

fn build_schema() -> Vec<FieldDescriptor> {
    let mut out = Vec::new();
    out.extend(ThemeConfig::settings_descriptors());
    out.extend(UpdatesConfig::settings_descriptors());
    out.extend(TelemetryConfig::settings_descriptors());
    out.extend(WorktreeConfig::settings_descriptors());
    out.extend(SandboxConfig::settings_descriptors());
    out.extend(TmuxConfig::settings_descriptors());
    out.extend(SystemdSettings::settings_descriptors());
    out.extend(SessionConfig::settings_descriptors());
    out.extend(SoundConfig::settings_descriptors());
    out.extend(StatusHookConfig::settings_descriptors());
    out.extend(WebConfig::settings_descriptors());
    out.extend(McpConfig::settings_descriptors());
    out.extend(AuthConfig::settings_descriptors());
    out.extend(ServeConfig::settings_descriptors());
    out.extend(AcpConfig::settings_descriptors());
    out.extend(DiffConfig::settings_descriptors());
    out.extend(BreakoutConfig::settings_descriptors());
    out.extend(SkillsConfig::settings_descriptors());
    out.extend(SpeechConfig::settings_descriptors());
    out.extend(LoggingConfig::settings_descriptors());
    out
}

/// The core [`schema`] plus a virtual `plugin:<id>` section per active plugin.
pub fn runtime_schema() -> Vec<FieldDescriptor> {
    let mut out = schema();
    for p in crate::plugin::registry().active() {
        out.extend(super::plugin::plugin_field_descriptors(
            p.id(),
            &p.manifest.settings,
        ));
    }
    out
}

pub fn descriptor(section: &str, field: &str) -> Option<&'static FieldDescriptor> {
    schema_ref()
        .iter()
        .find(|d| d.section == section && d.field == field)
}

/// A schema section describes every field, so an undescribed key in it is skipped or a typo.
pub fn section_in_schema(section: &str) -> bool {
    schema_ref().iter().any(|d| d.section == section)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::config::settings_schema::{ValidationKind, WebWritePolicy, WidgetKind};

    #[test]
    fn split_terminal_settings_expose_defaults_and_validate_bounds() {
        let config: SessionConfig = toml::from_str("").unwrap();
        let defaults = serde_json::to_value(config).unwrap();
        for (field, default, min, max) in [
            ("split_terminal_height_percent", 50, 1, 99),
            ("split_terminal_min_width", 100, 0, 1000),
            ("split_terminal_min_height", 30, 0, 1000),
        ] {
            assert_eq!(defaults[field], default, "{field}");
            let d = descriptor("session", field).unwrap();
            assert!(!d.profile_overridable, "{field}");
            // Upstream added unit and zero metadata to number widgets; this test checks the bounds.
            assert!(
                matches!(
                    d.widget,
                    WidgetKind::Number { min: Some(low), max: Some(high), .. }
                        if low == min && high == max
                ),
                "{field}"
            );
            for (value, valid) in [(min - 1, false), (min, true), (max, true), (max + 1, false)] {
                assert_eq!(
                    super::super::validate_value(&d.validation, &serde_json::json!(value)).is_ok(),
                    valid,
                    "{field}: {value}"
                );
            }
        }
    }

    #[test]
    fn notice_timeout_is_capped_below_the_browser_timer_limit() {
        // The web dashboard passes this value to setTimeout in milliseconds,
        // which overflows above 2^31 - 1 ms (#4475).
        let d = descriptor("acp", "notice_timeout_secs").unwrap();
        assert_eq!(
            d.validation,
            ValidationKind::RangeU64 {
                min: 1,
                max: Some(2_147_483),
            }
        );
        assert!(crate::session::config::settings_schema::validate_value(
            &d.validation,
            &serde_json::json!(2_147_483)
        )
        .is_ok());
        assert!(crate::session::config::settings_schema::validate_value(
            &d.validation,
            &serde_json::json!(2_147_484)
        )
        .is_err());
    }

    #[test]
    fn breakout_settings_are_on_the_interaction_tab() {
        let layout = descriptor("breakout", "layout").expect("breakout.layout");
        assert_eq!(layout.category, "Interaction");
        assert!(layout.tui_only);
        match &layout.widget {
            WidgetKind::Select { options } => {
                let values: Vec<_> = options.iter().map(|o| o.value.as_str()).collect();
                assert_eq!(values, ["windows", "splits"]);
            }
            other => panic!("expected select, got {other:?}"),
        }

        let hosts = descriptor("breakout", "agent_hosts").expect("breakout.agent_hosts");
        assert_eq!(hosts.category, "Interaction");
        assert_eq!(hosts.widget, WidgetKind::List);
        assert!(!hosts.profile_overridable);
        assert!(matches!(hosts.web_write, WebWritePolicy::LocalOnly { .. }));
    }

    #[test]
    fn response_wait_is_bounded_when_saved() {
        assert_eq!(
            crate::session::config::WebConfig::default().notify_wait_for_response_secs,
            10
        );

        let d = descriptor("web", "notify_wait_for_response_secs").unwrap();
        assert_eq!(
            d.validation,
            ValidationKind::RangeU64 {
                min: 0,
                max: Some(600),
            }
        );
        for (value, valid) in [(0, true), (600, true), (601, false)] {
            assert_eq!(
                super::super::validate_value(&d.validation, &serde_json::json!(value)).is_ok(),
                valid,
                "{value}"
            );
        }
    }

    #[test]
    fn schema_has_no_duplicate_paths() {
        let schema = schema();
        let mut seen = std::collections::HashSet::new();
        for d in &schema {
            assert!(seen.insert(d.path()), "duplicate field path {}", d.path());
        }
    }

    #[test]
    fn session_row_tag_is_select_with_options() {
        let d = descriptor("session", "row_tag").expect("row_tag");
        match &d.widget {
            WidgetKind::Select { options } => {
                let values: Vec<_> = options.iter().map(|o| o.value.as_str()).collect();
                assert_eq!(
                    values,
                    ["none", "auto", "profile", "sandbox", "agent", "branch"]
                );
            }
            other => panic!("expected select, got {other:?}"),
        }
    }

    #[test]
    fn session_id_poller_max_threads_is_an_advanced_global_only_number() {
        let d = descriptor("session", "session_id_poller_max_threads")
            .expect("session_id_poller_max_threads descriptor");
        assert!(d.advanced, "sits under the Advanced fold");
        assert!(
            !d.profile_overridable,
            "global-only: one ceiling per process"
        );
        assert!(matches!(d.web_write, WebWritePolicy::Allow));
        assert_eq!(
            d.widget,
            WidgetKind::Number {
                min: Some(0),
                max: None,
                unit: Some(super::super::NumberUnit::Sessions),
                zero: Some(super::super::ZeroMeaning::Default),
                on_default: Some(50),
            }
        );
    }

    #[test]
    fn session_search_supervise_is_global_and_local_only() {
        let d = descriptor("session", "session_search_supervise").expect("descriptor");
        assert!(!d.profile_overridable, "the daemon reads one global value");
        assert!(matches!(d.web_write, WebWritePolicy::LocalOnly { .. }));
    }

    #[test]
    fn systemd_section_is_a_global_only_schema_section() {
        use super::super::ValidationKind;
        // (field, widget, validation, advanced)
        let cases = [
            ("enabled", WidgetKind::Toggle, ValidationKind::None, false),
            (
                "survive_daemon_restart",
                WidgetKind::Toggle,
                ValidationKind::None,
                false,
            ),
            (
                "slice",
                WidgetKind::Text {
                    multiline: false,
                    mono: false,
                },
                ValidationKind::SystemdSlice,
                true,
            ),
            (
                "memory_max",
                WidgetKind::OptionalText { mono: false },
                ValidationKind::MemoryLimit,
                true,
            ),
            (
                "tasks_max",
                WidgetKind::Number {
                    min: Some(0),
                    max: Some(4194304),
                    unit: Some(super::super::NumberUnit::Tasks),
                    zero: Some(super::super::ZeroMeaning::Default),
                    on_default: Some(4096),
                },
                ValidationKind::RangeU64 {
                    min: 0,
                    max: Some(4194304),
                },
                true,
            ),
        ];
        let fields: Vec<&str> = schema_ref()
            .iter()
            .filter(|d| d.section == "systemd")
            .map(|d| d.field.as_str())
            .collect();
        // Idle & sleep lists the rows in this order, the two toggles first.
        assert_eq!(fields, cases.iter().map(|c| c.0).collect::<Vec<_>>());
        for (field, widget, validation, advanced) in cases {
            let d = descriptor("systemd", field).unwrap();
            assert_eq!(d.category, "Systemd", "{field}");
            assert_eq!(d.widget, widget, "{field}");
            assert_eq!(d.validation, validation, "{field}");
            assert_eq!(d.advanced, advanced, "{field}");
            assert!(!d.profile_overridable, "{field} is global-only");
            assert!(matches!(d.web_write, WebWritePolicy::Allow), "{field}");
        }
    }

    #[test]
    fn schema_serializes_with_tagged_widget_policy_validation() {
        // The JSON contract of the web `SettingsFieldDescriptor` type.
        let json = serde_json::to_value(schema()).expect("schema serializes");
        let arr = json.as_array().expect("schema is a JSON array");
        assert!(!arr.is_empty());
        for d in arr {
            let obj = d.as_object().expect("descriptor is an object");
            for key in [
                "section",
                "field",
                "category",
                "label",
                "description",
                "widget",
                "web_write",
                "profile_overridable",
                "validation",
            ] {
                assert!(obj.contains_key(key), "descriptor missing `{key}`: {d}");
            }
            assert!(d["widget"].get("kind").is_some(), "widget not tagged: {d}");
            assert!(d["web_write"].get("policy").is_some());
            assert!(d["validation"].get("rule").is_some());
        }
    }

    /// The schema row for `section.field`, as `GET /api/settings/schema` serves it.
    fn served_row(path: &str) -> serde_json::Value {
        let json = serde_json::to_value(schema()).expect("schema serializes");
        json.as_array()
            .expect("schema is a JSON array")
            .iter()
            .find(|d| {
                format!(
                    "{}.{}",
                    d["section"].as_str().unwrap(),
                    d["field"].as_str().unwrap()
                ) == path
            })
            .unwrap_or_else(|| panic!("no schema row for {path}"))
            .clone()
    }

    #[test]
    fn a_declared_summary_is_served_beside_the_description() {
        let row = served_row("session.delete_to_trash");
        assert_eq!(
            row["summary"],
            "Trashed Sessions can be restored until they're purged. Turn off to erase them immediately."
        );
        assert_eq!(row["label"], "Use Trash");
        // The doc comment stays the description, for developers and the docs site.
        assert_ne!(row["description"], row["summary"]);
    }

    #[test]
    fn a_field_without_a_summary_serializes_without_the_key() {
        let row = served_row("session.sidebar_position");
        assert!(row.as_object().unwrap().get("summary").is_none(), "{row}");
        assert_eq!(row["label"], "Sidebar position");
    }

    fn paths_where(flag: impl Fn(&FieldDescriptor) -> bool) -> Vec<String> {
        let mut paths: Vec<String> = schema_ref()
            .iter()
            .filter(|d| flag(d))
            .map(|d| d.path())
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn restart_and_web_only_flags_mark_exactly_the_audited_fields() {
        // Each restart field is read once per process (a startup snapshot or a
        // OnceLock), so a saved change waits for the next start.
        let restart = [
            "acp.max_concurrent_workers",
            "logging.file_path",
            "logging.keep_count",
            "logging.max_size_mib",
            "logging.output",
            "logging.rotation",
            "logging.show_spans",
            "mcp.enabled",
            "session.session_id_poller_max_threads",
            "systemd.enabled",
            "systemd.memory_max",
            "systemd.slice",
            "systemd.survive_daemon_restart",
            "systemd.tasks_max",
            "tmux.socket_name",
            "web.notifications_enabled",
            // Fork: upstream v1.32's two notification-detail settings are read at startup too.
            "web.notify_inline_actions",
            "web.notify_on_error",
            "web.notify_on_idle",
            "web.notify_on_waiting",
            "web.notify_on_wake_fire",
            "web.notify_show_request_details",
            "web.notify_wait_for_response_secs",
        ];
        assert_eq!(paths_where(|d| d.restart), restart);
        assert_eq!(
            paths_where(|d| d.web_only),
            // Fork: upstream v1.32 marks five more settings web-only.
            [
                "speech.suggest_words",
                "theme.web_name",
                "web.auto_open_diff_pane",
                "web.auto_open_plugin_panes",
                "web.auto_open_terminal_pane",
                "web.mobile_key_bar",
                "web.server_name",
                "web.servers",
                "web.show_sidebar_counts",
            ]
        );
        assert!(paths_where(|d| d.web_only && d.tui_only).is_empty());
        for d in schema_ref() {
            assert!(
                !d.label.to_lowercase().contains("restart req"),
                "{}: the Needs restart tag replaces the label suffix",
                d.path()
            );
        }
    }

    #[test]
    fn worktree_folds_its_bare_repository_workspace_and_submodule_rows() {
        // The Worktrees page draws the rest above its Advanced fold.
        let folded: Vec<&str> = schema_ref()
            .iter()
            .filter(|d| d.section == "worktree" && d.advanced)
            .map(|d| d.field.as_str())
            .collect();
        assert_eq!(
            folded,
            [
                "bare_repo_path_template",
                "delete_branch_on_cleanup",
                "workspace_path_template",
                "workspace_by_default",
                "init_submodules",
                "default_base_branch",
            ]
        );
    }

    #[test]
    fn web_tab_fields_land_on_a_page_that_renders_their_section() {
        // Panels (now Layout) renders fields of any section, Terminal only `web` ones, Worktrees two `session` ones, and
        // Idle & sleep `session` and `acp` ones.
        let tabbed = paths_where(|d| d.web_tab.is_some());
        assert!(!tabbed.is_empty(), "no field carries web_tab");
        for d in schema_ref().iter().filter(|d| d.web_tab.is_some()) {
            assert!(
                matches!(
                    (d.section.as_str(), d.web_tab.as_deref()),
                    (_, Some("panels" | "layout"))
                        | ("web", Some("terminal"))
                        // Fork: upstream v1.32's Security page renders `web` fields.
                        | ("web", Some("security"))
                        | ("session", Some("worktrees"))
                        | ("session" | "acp", Some("idle-and-sleep"))
                ),
                "{}",
                d.path()
            );
        }
        for path in [
            "session.tie_workdir_to_name",
            "session.pre_trust_agent_folders",
        ] {
            assert_eq!(
                served_row(path)["web_tab"],
                "worktrees",
                "{path} renders on Worktrees"
            );
        }
        for path in [
            "session.auto_stop_idle_secs",
            "acp.auto_stop_idle_secs",
            "session.prevent_sleep_when_active",
            "session.prevent_sleep_idle_grace_minutes",
        ] {
            assert_eq!(
                served_row(path)["web_tab"],
                "idle-and-sleep",
                "{path} renders on Idle & sleep"
            );
        }
        assert_eq!(
            served_row("theme.idle_decay_minutes")["web_tab"],
            "layout",
            "the terminal app's list highlight renders on Layout, not Theme"
        );
        assert!(served_row("web.notify_on_wake_fire")
            .as_object()
            .unwrap()
            .get("web_tab")
            .is_none());
        assert_eq!(
            served_row("web.mobile_key_bar")["web_tab"],
            "terminal",
            "Key bar renders on the Terminal tab"
        );
    }

    #[test]
    fn core_fields_serve_the_default_from_config_default() {
        let config = serde_json::to_value(crate::session::Config::default()).unwrap();
        for path in [
            "web.auto_open_diff_pane",
            "web.auto_open_terminal_pane",
            "web.auto_open_plugin_panes",
            "web.notify_on_wake_fire",
            "session.sidebar_position",
        ] {
            let (section, field) = path.split_once('.').unwrap();
            assert_eq!(
                served_row(path)["default"],
                config[section][field],
                "{path}"
            );
        }
    }

    #[test]
    fn flags_are_served_only_when_set() {
        let flagged = served_row("logging.output");
        assert_eq!(flagged["restart"], true, "{flagged}");
        assert_eq!(flagged["label"], "Write to");
        assert!(served_row("session.show_session_colors")
            .get("web_only")
            .is_none());
        let plain = served_row("session.delete_to_trash");
        let obj = plain.as_object().unwrap();
        assert!(
            !obj.contains_key("restart") && !obj.contains_key("web_only"),
            "{plain}"
        );
    }

    #[test]
    fn summaries_and_option_labels_are_plain_words() {
        use super::super::WidgetKind;
        let banned = ["AOE_", "config.toml", "Applies to every Profile"];
        let has_flag = |text: &str| {
            text.split_whitespace().any(|w| {
                let w = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
                w.strip_prefix("--")
                    .is_some_and(|f| f.starts_with(char::is_alphabetic))
            })
        };
        let mut bad = Vec::new();
        for d in schema_ref() {
            let summary = d.summary.as_deref().unwrap_or("");
            if has_flag(summary) || banned.iter().any(|b| summary.contains(b)) {
                bad.push(format!("{} summary: {summary}", d.path()));
            }
            if let WidgetKind::Select { options } = &d.widget {
                for o in options.iter().filter(|o| {
                    o.label == o.value.to_lowercase() && o.label.chars().any(char::is_alphabetic)
                }) {
                    bad.push(format!("{} option label `{}`", d.path(), o.label));
                }
            }
        }
        assert!(
            bad.is_empty(),
            "plain-words violations:\n{}",
            bad.join("\n")
        );
    }

    #[test]
    fn number_units_and_zero_meanings() {
        use super::super::{NumberUnit as U, WidgetKind, ZeroMeaning as Z};
        let got: Vec<(String, U, Option<Z>, Option<i64>)> = schema_ref()
            .iter()
            .filter_map(|d| match &d.widget {
                WidgetKind::Number {
                    unit: Some(unit),
                    zero,
                    on_default,
                    ..
                } => Some((d.path(), *unit, *zero, *on_default)),
                _ => None,
            })
            .collect();
        let want = [
            (
                "theme.idle_decay_minutes",
                U::Minutes,
                Some(Z::Off),
                Some(5),
            ),
            ("systemd.tasks_max", U::Tasks, Some(Z::Default), Some(4096)),
            ("session.narrow_breakpoint", U::Columns, None, None),
            (
                "session.split_terminal_height_percent",
                U::Percent,
                None,
                None,
            ),
            (
                "session.split_terminal_min_width",
                U::Columns,
                Some(Z::Off),
                None,
            ),
            (
                "session.split_terminal_min_height",
                U::Rows,
                Some(Z::Off),
                None,
            ),
            ("session.snooze_duration_minutes", U::Minutes, None, None),
            (
                "session.session_id_poller_max_threads",
                U::Sessions,
                Some(Z::Default),
                Some(50),
            ),
            (
                "session.trash_retention_minutes",
                U::Minutes,
                Some(Z::Forever),
                None,
            ),
            (
                "session.auto_stop_idle_secs",
                U::Seconds,
                Some(Z::Off),
                Some(3600),
            ),
            (
                "session.prevent_sleep_idle_grace_minutes",
                U::Minutes,
                None,
                None,
            ),
            ("web.notify_wait_for_response_secs", U::Seconds, None, None),
            (
                "acp.replay_events",
                U::Events,
                Some(Z::Unlimited),
                Some(10000),
            ),
            ("acp.compaction_reminder_percent", U::Percent, None, None),
            ("acp.notice_timeout_secs", U::Seconds, None, None),
            (
                "acp.silent_orphan_grace_secs",
                U::Seconds,
                Some(Z::Off),
                None,
            ),
            ("acp.auto_stop_idle_secs", U::Seconds, Some(Z::Off), None),
            ("diff.context_lines", U::Lines, None, None),
            ("logging.max_size_mib", U::Mib, None, None),
            ("logging.keep_count", U::Files, None, None),
        ]
        .map(|(path, unit, zero, on)| (path.to_string(), unit, zero, on));
        assert_eq!(got, want);
        // Leaving 0 needs a nonzero value to fill in: `on_default`, or else the declared default.
        for d in schema_ref() {
            if let WidgetKind::Number {
                zero: Some(_),
                on_default,
                ..
            } = &d.widget
            {
                let fill = on_default.or_else(|| d.default.as_ref()?.as_i64());
                assert!(fill.is_some_and(|n| n > 0), "{} needs on_default", d.path());
            }
        }
    }

    #[test]
    fn acp_section_fields_are_all_structured_view_settings() {
        // The web tags every acp row "Structured view only" by section. A field
        // that also changes Terminal view belongs in another section, or the
        // web rule needs an exception.
        let fields: Vec<&str> = schema_ref()
            .iter()
            .filter(|d| d.section == "acp")
            .map(|d| d.field.as_str())
            .collect();
        assert_eq!(
            fields,
            [
                "structured_view",
                "structured_view_agents",
                "default_agent",
                "restrict_agents",
                "allowed_agents",
                "max_concurrent_workers",
                "replay_events",
                "node_path",
                "show_tool_durations",
                "wrap_tool_output",
                "show_message_times",
                "compaction_reminder",
                "compaction_reminder_percent",
                "notice_display",
                "notice_timeout_secs",
                "silent_orphan_grace_secs",
                "auto_stop_idle_secs",
                "rate_limit_auto_resume",
                "rate_limit_failover",
                "rate_limit_failover_accounts",
                "rate_limit_prefer_first_account",
                "allow_agent_install",
                "auto_install_adapters",
                "acp_defaults",
            ]
        );
    }

    #[test]
    fn field_declared_repo_and_write_policies() {
        use super::super::{RepoPolicy, ValidationKind, WebWritePolicy};
        for (field, validation) in [
            ("privileged", ValidationKind::None),
            ("required", ValidationKind::None),
            ("cap_add", ValidationKind::CapabilityList),
            ("cap_drop", ValidationKind::CapabilityList),
            ("security_opt", ValidationKind::SecurityOptList),
            ("extra_run_args", ValidationKind::None),
        ] {
            let d = descriptor("sandbox", field).unwrap_or_else(|| panic!("sandbox.{field}"));
            assert_eq!(d.repo_policy, RepoPolicy::Deny, "sandbox.{field}");
            assert_eq!(d.validation, validation, "sandbox.{field}");
            assert!(
                matches!(d.web_write, WebWritePolicy::LocalOnly { .. }),
                "sandbox.{field} must be local_only, got {:?}",
                d.web_write
            );
        }
    }

    #[test]
    fn field_repo_policy_resolves_from_field_then_section() {
        use super::super::RepoPolicy;
        for (section, field, expected) in [
            ("sandbox", "extra_volumes", RepoPolicy::Deny),
            ("sandbox", "selinux_relabel", RepoPolicy::Deny),
            ("sandbox", "shared_credential", RepoPolicy::Deny),
            ("worktree", "path_template", RepoPolicy::Deny),
            ("session", "default_tool", RepoPolicy::Deny),
            ("session", "pi_integration", RepoPolicy::Deny),
            ("session", "agent_detect_as", RepoPolicy::Allow),
            // Inherited from the section's repo_default.
            ("session", "yolo_mode_default", RepoPolicy::Deny),
            ("sandbox", "memory_limit", RepoPolicy::Allow),
            ("sandbox", "container_runtime", RepoPolicy::Allow),
            ("worktree", "auto_cleanup", RepoPolicy::Allow),
        ] {
            let d = descriptor(section, field).unwrap_or_else(|| panic!("{section}.{field}"));
            assert_eq!(d.repo_policy, expected, "{section}.{field}");
        }

        assert!(
            !descriptor("sandbox", "container_runtime")
                .unwrap()
                .profile_overridable
        );
    }
}
