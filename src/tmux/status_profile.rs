//! Shell-free status display and reversible, session-local overrides.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum StatusProfile {
    #[default]
    Detailed,
    Lean,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusProfileRequest {
    pub profile: String,
    pub session: Option<String>,
    pub group: Option<String>,
    pub selection: Option<StatusProfile>,
}

impl StatusProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Detailed => "detailed",
            Self::Lean => "lean",
        }
    }
}

pub fn parse_rule(rule: &str) -> Result<(&str, &str, StatusProfile)> {
    let (selector, value) = rule
        .rsplit_once('=')
        .context("Expected scope:selector=lean|detailed")?;
    let (scope, key) = selector
        .split_once(':')
        .context("Expected session:ID or group:PATH")?;
    let key = if scope == "group" {
        key.trim_end_matches('/')
    } else {
        key
    };
    if !matches!(scope, "session" | "group") || key.is_empty() || key.contains('\n') {
        bail!("Expected a non-empty session:ID or group:PATH selector");
    }
    let profile = match value {
        "lean" => StatusProfile::Lean,
        "detailed" => StatusProfile::Detailed,
        _ => bail!("Status profile must be lean or detailed"),
    };
    Ok((scope, key, profile))
}

pub fn deserialize_rules<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let rules = Vec::<String>::deserialize(deserializer)?;
    Ok(rules
        .into_iter()
        .filter(|rule| {
            if let Err(error) = parse_rule(rule) {
                warn_invalid_rule(rule, &error);
                false
            } else {
                true
            }
        })
        .collect())
}

const WARNING_CACHE_LIMIT: usize = 64;

fn remember_warning(recent: &mut VecDeque<String>, rule: &str) -> bool {
    if recent.iter().any(|seen| seen == rule) {
        return false;
    }
    if recent.len() == WARNING_CACHE_LIMIT {
        recent.pop_front();
    }
    recent.push_back(rule.to_owned());
    true
}

fn warn_invalid_rule(rule: &str, error: &anyhow::Error) {
    static RECENT: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
    let warn = {
        let mut recent = RECENT
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        remember_warning(&mut recent, rule)
    };
    if warn {
        tracing::warn!(target: "tmux.status", %rule, %error, "ignoring invalid status profile rule");
    }
}

pub fn resolve(
    config: &crate::session::config::TmuxConfig,
    id: &str,
    group: &str,
) -> StatusProfile {
    let mut selected = config.status_profile;
    let mut specificity = 0;
    for rule in &config.status_profile_rules {
        let Ok((scope, key, profile)) = parse_rule(rule) else {
            continue;
        };
        let rank = match scope {
            "session" if key == id => usize::MAX,
            "group"
                if group == key
                    || group
                        .strip_prefix(key)
                        .is_some_and(|tail| tail.starts_with('/')) =>
            {
                key.len()
            }
            _ => continue,
        };
        if rank >= specificity {
            specificity = rank;
            selected = profile;
        }
    }
    selected
}

pub(crate) fn configured(profile: &str, id: &str, group: &str) -> StatusProfile {
    // Polling must not reinstall the pane-detection registry and invalidate its observations.
    let global = crate::session::Config::load_or_warn();
    let overrides = crate::session::config::profile_config::load_profile_config(profile)
        .unwrap_or_else(|error| {
            tracing::warn!(target: "tmux.status", %error, "ignoring invalid profile override");
            Default::default()
        });
    let config = crate::session::config::profile_config::merge_configs(global, &overrides);
    resolve(&config.tmux, id, group)
}

pub(crate) fn session_lock(name: &str) -> Arc<Mutex<()>> {
    type LockMap = Mutex<HashMap<String, Weak<Mutex<()>>>>;
    static LOCKS: OnceLock<LockMap> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(name).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(name.to_owned(), Arc::downgrade(&lock));
    lock
}

#[derive(Debug, thiserror::Error)]
#[error("tmux target disappeared during status profile application")]
pub(crate) struct TargetGone;

const SAVED: &str = "@aoe_status_restore";
const SESSION_OPTIONS: &[(&str, &str)] = &[
    ("status", "on"),
    ("status-left", " #S "),
    ("status-left-length", "200"),
    ("status-right", " #{@aoe_state} "),
    ("status-right-length", "40"),
    ("status-interval", "60"),
    (
        "status-format",
        "#[align=left] #S #[align=right]#{?@aoe_state,#{@aoe_state},unknown} ",
    ),
];
const WINDOW_OPTIONS: &[(&str, &str)] = &[("automatic-rename", "off")];

type SavedOptions = Vec<(String, String)>;

fn run(args: &[&str]) -> Result<String> {
    let mut command = crate::tmux::tmux_command();
    command.args(args);
    let output = crate::tmux::run_tmux_command_with_timeout(&mut command)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if [
            "can't find session",
            "no such session",
            "can't find window",
            "no such window",
        ]
        .iter()
        .any(|message| stderr.contains(message))
        {
            return Err(TargetGone.into());
        }
        bail!("tmux status profile: {stderr}");
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end_matches('\n')
        .to_owned())
}

fn apply_options(target: &str, window: bool, lean: bool, options: &[(&str, &str)]) -> Result<bool> {
    let mut show = vec!["show-options", "-t", target];
    if window {
        show.push("-w");
    }
    let locals = run(&show)?;
    let marker = locals
        .lines()
        .any(|line| line.starts_with(&format!("{SAVED} ")));
    let mut set = vec!["set-option", "-t", target];
    if window {
        set.push("-w");
    }
    let mut saved_query = show.clone();
    saved_query.extend(["-v", SAVED]);
    if lean {
        if !marker {
            let mut saved = SavedOptions::new();
            for line in locals.lines() {
                let Some(name) = line.split_whitespace().next() else {
                    continue;
                };
                if options
                    .iter()
                    .any(|(option, _)| name == *option || name.starts_with(&format!("{option}[")))
                {
                    let mut query = show.clone();
                    query.extend(["-v", name]);
                    saved.push((name.to_owned(), run(&query)?));
                }
            }
            let json = serde_json::to_string(&saved)?;
            let mut args = set.clone();
            args.extend([SAVED, &json]);
            run(&args)?;
        }
        for (option, value) in options {
            let mut args = set.clone();
            if *option == "status-format" {
                let mut query = show.clone();
                query.extend(["-A", option]);
                for line in run(&query)?.lines() {
                    let Some(name) = line.split_whitespace().next() else {
                        continue;
                    };
                    let name = name.trim_end_matches('*');
                    let mut clear = set.clone();
                    clear.extend([name, ""]);
                    run(&clear)?;
                }
            }
            let option = if *option == "status-format" {
                "status-format[0]"
            } else {
                option
            };
            args.extend([option, value]);
            run(&args)?;
        }
    } else if marker {
        let saved: SavedOptions = serde_json::from_str(&run(&saved_query)?)?;
        for (option, _) in options {
            let mut args = set.clone();
            args.extend(["-u", option]);
            run(&args)?;
        }
        for (option, value) in &saved {
            let mut args = set.clone();
            args.extend([option.as_str(), value.as_str()]);
            run(&args)?;
        }
        set.extend(["-u", SAVED]);
        run(&set)?;
    }
    Ok(marker)
}

#[cfg(test)]
fn apply(session_name: &str, profile: StatusProfile) -> Result<bool> {
    let lock = session_lock(session_name);
    let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    apply_locked(session_name, profile)
}

pub(crate) fn apply_locked(session_name: &str, profile: StatusProfile) -> Result<bool> {
    let target = format!("={session_name}:");
    let lean = profile == StatusProfile::Lean;
    // A quiet option read also hides missing targets; the final check must still fail for those.
    if !lean
        && run(&[
            "show-options",
            "-qv",
            "-t",
            &target,
            SAVED,
            ";",
            "has-session",
            "-t",
            &target,
        ])?
        .is_empty()
    {
        return Ok(false);
    }
    let windows = run(&[
        "list-windows",
        "-t",
        &target,
        "-F",
        "#{window_id} #{window_linked}",
    ])?;
    if lean
        && windows
            .lines()
            .any(|line| line.split_whitespace().nth(1) == Some("1"))
    {
        bail!("Lean cannot change a window linked to another session");
    }
    let restored = apply_options(&target, false, lean, SESSION_OPTIONS)?;
    for window in windows
        .lines()
        .filter_map(|line| line.split_whitespace().next())
    {
        apply_options(window, true, lean, WINDOW_OPTIONS)?;
    }
    Ok(restored)
}

pub fn refresh_state(session_name: &str, state: &str) -> Result<()> {
    run(&[
        "set-option",
        "-t",
        &format!("={session_name}:"),
        "@aoe_state",
        state,
    ])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_tmux_switch_restores_local_values_and_inheritance() {
        crate::tmux::test_helpers::require_tmux!();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("tmux.sock");
        let _env = crate::session::test_support::EnvGuard::set(&[(
            crate::tmux::TMUX_SOCKET_ENV,
            socket.to_str().unwrap(),
        )]);
        struct Server;
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = run(&["kill-server"]);
            }
        }
        run(&[
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "profile-test",
            "sleep 120",
        ])
        .unwrap();
        let _server = Server;
        run(&["new-session", "-d", "-s", "untouched", "sleep 120"]).unwrap();
        run(&["new-window", "-d", "-t", "=profile-test:", "sleep 120"]).unwrap();
        run(&["set-option", "-g", "status-right", "#(printf expensive)"]).unwrap();
        run(&["set-option", "-g", "status-interval", "10"]).unwrap();
        let first_window = run(&["list-windows", "-t", "=profile-test:", "-F", "#{window_id}"])
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned();
        run(&[
            "set-option",
            "-w",
            "-t",
            &first_window,
            "automatic-rename",
            "off",
        ])
        .unwrap();
        let before = run(&["show-options", "-t", "=profile-test:"]).unwrap();
        let _ = crate::tmux::fork_probe::take();
        let probe = crate::tmux::fork_probe::arm();
        assert!(!apply("profile-test", StatusProfile::Detailed).unwrap());
        assert_eq!(crate::tmux::fork_probe::take(), 1);
        drop(probe);
        assert_eq!(
            run(&["show-options", "-t", "=profile-test:"]).unwrap(),
            before
        );
        run(&[
            "set-option",
            "-t",
            "=profile-test:",
            "status-left",
            "local left",
        ])
        .unwrap();
        run(&[
            "set-option",
            "-t",
            "=profile-test:",
            "status-format[1]",
            "local second line",
        ])
        .unwrap();
        assert!(!apply("profile-test", StatusProfile::Lean).unwrap());
        assert!(apply("profile-test", StatusProfile::Lean).unwrap());
        refresh_state("profile-test", "Waiting").unwrap();
        let query = |name, option| run(&["show-options", "-A", "-v", "-t", name, option]).unwrap();
        for (option, _) in SESSION_OPTIONS {
            assert!(!query("=profile-test:", option).contains("#("), "{option}");
        }
        assert_eq!(query("=profile-test:", "@aoe_state"), "Waiting");
        assert_eq!(query("=profile-test:", "status-format").lines().count(), 1);
        for window in run(&["list-windows", "-t", "=profile-test:", "-F", "#{window_id}"])
            .unwrap()
            .lines()
        {
            assert_eq!(
                run(&[
                    "show-options",
                    "-w",
                    "-A",
                    "-v",
                    "-t",
                    window,
                    "automatic-rename"
                ])
                .unwrap(),
                "off"
            );
        }
        assert_eq!(query("=untouched:", "status-right"), "#(printf expensive)");
        run(&["set-option", "-g", "status-right", "new global bar"]).unwrap();
        assert!(apply("profile-test", StatusProfile::Detailed).unwrap());
        assert_eq!(query("=profile-test:", "status-left"), "local left");
        assert_eq!(query("=profile-test:", "status-right"), "new global bar");
        assert_eq!(
            query("=profile-test:", "status-format[1]"),
            "local second line"
        );
        assert_eq!(query("=profile-test:", "status-interval"), "10");
        assert!(!apply("profile-test", StatusProfile::Detailed).unwrap());
        for window in run(&["list-windows", "-t", "=profile-test:", "-F", "#{window_id}"])
            .unwrap()
            .lines()
        {
            assert_eq!(
                run(&[
                    "show-options",
                    "-w",
                    "-A",
                    "-v",
                    "-t",
                    window,
                    "automatic-rename"
                ])
                .unwrap(),
                if window == first_window { "off" } else { "on" }
            );
        }
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let workers = (0..2)
            .map(|_| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    apply("profile-test", StatusProfile::Lean).unwrap()
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let mut outcomes = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        outcomes.sort();
        assert_eq!(outcomes, vec![false, true]);
        assert!(apply("profile-test", StatusProfile::Detailed).unwrap());
        assert_eq!(query("=profile-test:", "status-left"), "local left");
        assert!(apply("missing-session", StatusProfile::Detailed)
            .unwrap_err()
            .is::<TargetGone>());
        assert!(
            run(&["show-options", "-w", "-t", "@999999999", "automatic-rename"])
                .unwrap_err()
                .is::<TargetGone>()
        );
        run(&["link-window", "-s", &first_window, "-t", "untouched:5"]).unwrap();
        assert!(apply("profile-test", StatusProfile::Lean).is_err());
        assert_eq!(query("=profile-test:", "status-right"), "new global bar");
        run(&["unlink-window", "-t", "untouched:5"]).unwrap();
        let _config_env = crate::session::test_support::EnvGuard::set(&[
            ("HOME", dir.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", dir.path().to_str().unwrap()),
        ]);
        crate::session::update_config(|config| {
            config.tmux.status_bar = crate::session::config::TmuxSettingMode::Enabled;
            config.tmux.mouse = crate::session::config::TmuxSettingMode::Enabled;
        })
        .unwrap();
        run(&["set-option", "-t", "=profile-test:", SAVED, "invalid json"]).unwrap();
        run(&["set-option", "-t", "=profile-test:", "mouse", "off"]).unwrap();
        crate::tmux::status_bar::apply_all_tmux_options(
            "profile-test",
            "before",
            Some("old"),
            None,
            "default",
            ("id", ""),
        );
        assert!(query("=profile-test:", "status-right").contains("@aoe_title"));
        assert_eq!(query("=profile-test:", "mouse"), "on");
        run(&["set-option", "-u", "-t", "=profile-test:", SAVED]).unwrap();
        crate::session::update_config(|config| config.tmux.status_profile = StatusProfile::Lean)
            .unwrap();
        crate::tmux::status_bar::apply_all_tmux_options(
            "profile-test",
            "before",
            Some("old"),
            None,
            "default",
            ("id", ""),
        );
        crate::session::update_config(|config| {
            config.tmux.status_profile = StatusProfile::Detailed
        })
        .unwrap();
        crate::tmux::status_bar::apply_all_tmux_options(
            "profile-test",
            "after",
            Some("new"),
            None,
            "default",
            ("id", ""),
        );
        assert_eq!(query("=profile-test:", "@aoe_title"), "after");
        assert_eq!(query("=profile-test:", "@aoe_branch"), "new");
    }

    #[test]
    fn invalid_rule_warnings_are_deduplicated_and_bounded() {
        let mut recent = VecDeque::new();
        assert!(remember_warning(&mut recent, "group:team=invalid"));
        assert!(!remember_warning(&mut recent, "group:team=invalid"));
        for index in 0..WARNING_CACHE_LIMIT {
            assert!(remember_warning(
                &mut recent,
                &format!("group:team-{index}=invalid")
            ));
        }
        assert_eq!(recent.len(), WARNING_CACHE_LIMIT);
        assert!(!remember_warning(&mut recent, "group:team-63=invalid"));
        assert!(remember_warning(&mut recent, "group:team=invalid"));
        assert_eq!(recent.len(), WARNING_CACHE_LIMIT);
    }

    #[test]
    fn selector_precedence_and_validation() {
        let config = crate::session::config::TmuxConfig {
            status_profile_rules: vec![
                "group:team=lean".into(),
                "group:team/sub=detailed".into(),
                "session:abc=lean".into(),
            ],
            ..Default::default()
        };
        for (id, group, expected) in [
            ("other", "", StatusProfile::Detailed),
            ("other", "teammate", StatusProfile::Detailed),
            ("other", "team", StatusProfile::Lean),
            ("other", "team/sub/deep", StatusProfile::Detailed),
            ("abc", "team/sub", StatusProfile::Lean),
        ] {
            assert_eq!(resolve(&config, id, group), expected);
        }
        let tolerant: crate::session::Config = toml::from_str(
            "[tmux]\nstatus_profile='lean'\nstatus_profile_rules = ['group:bad=invalid', 'group:team/=detailed']"
        ).unwrap();
        assert_eq!(tolerant.tmux.status_profile, StatusProfile::Lean);
        assert_eq!(tolerant.tmux.status_profile_rules.len(), 1);
        assert_eq!(
            resolve(&tolerant.tmux, "other", "team/sub"),
            StatusProfile::Detailed
        );
        for rule in ["session:=lean", "other:x=lean", "group:x=unknown", "broken"] {
            assert!(parse_rule(rule).is_err(), "{rule}");
        }
        for (_, value) in SESSION_OPTIONS.iter().chain(WINDOW_OPTIONS) {
            assert!(!value.contains("#("));
        }
    }
}
