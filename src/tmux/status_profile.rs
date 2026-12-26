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
    run_command(crate::tmux::tmux_command(), args)
}

fn run_command(mut command: std::process::Command, args: &[&str]) -> Result<String> {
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
    apply_options_with(target, window, lean, options, run)
}

fn apply_options_with(
    target: &str,
    window: bool,
    lean: bool,
    options: &[(&str, &str)],
    run: impl Fn(&[&str]) -> Result<String>,
) -> Result<bool> {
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

    struct PrivateTmux {
        dir: tempfile::TempDir,
    }

    impl PrivateTmux {
        fn new() -> Self {
            let server = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            server
                .run(&[
                    "-f",
                    "/dev/null",
                    "new-session",
                    "-d",
                    "-s",
                    "inheritance",
                    "sleep 120",
                ])
                .unwrap();
            assert_eq!(
                server
                    .run(&["display-message", "-p", "#{socket_path}"])
                    .unwrap(),
                server.dir.path().join("tmux.sock").to_str().unwrap()
            );
            server
        }

        fn run(&self, args: &[&str]) -> Result<String> {
            let mut command = std::process::Command::new("tmux");
            command.arg("-S").arg(self.dir.path().join("tmux.sock"));
            run_command(command, args)
        }
    }

    impl Drop for PrivateTmux {
        fn drop(&mut self) {
            let _ = self.run(&["kill-session", "-t", "=inheritance:"]);
        }
    }

    #[test]
    fn private_tmux_restores_global_inheritance() {
        let _env = crate::session::test_support::EnvGuard::read_lock();
        crate::tmux::test_helpers::require_tmux!();
        let server = PrivateTmux::new();
        let target = "=inheritance:";
        server
            .run(&["set-option", "-g", "status-right", "#(printf expensive)"])
            .unwrap();
        server
            .run(&["set-option", "-g", "status-interval", "10"])
            .unwrap();
        let before = server.run(&["show-options", "-t", target]).unwrap();
        let apply_session = |lean| {
            apply_options_with(target, false, lean, SESSION_OPTIONS, |args| {
                server.run(args)
            })
            .unwrap()
        };
        assert!(!apply_session(true));
        assert!(!server
            .run(&["show-options", "-Av", "-t", target, "status-right"])
            .unwrap()
            .contains("#("));
        server
            .run(&["set-option", "-g", "status-right", "new global bar"])
            .unwrap();
        server
            .run(&["set-option", "-g", "status-interval", "20"])
            .unwrap();
        assert!(apply_session(false));
        assert_eq!(server.run(&["show-options", "-t", target]).unwrap(), before);
        assert_eq!(
            server
                .run(&["show-options", "-Av", "-t", target, "status-right"])
                .unwrap(),
            "new global bar"
        );
        assert_eq!(
            server
                .run(&["show-options", "-Av", "-t", target, "status-interval"])
                .unwrap(),
            "20"
        );

        let window = server
            .run(&["list-windows", "-t", target, "-F", "#{window_id}"])
            .unwrap();
        server
            .run(&["set-option", "-gw", "automatic-rename", "on"])
            .unwrap();
        let before = server.run(&["show-options", "-w", "-t", &window]).unwrap();
        let apply_window = |lean| {
            apply_options_with(&window, true, lean, WINDOW_OPTIONS, |args| server.run(args))
                .unwrap()
        };
        assert!(!apply_window(true));
        server
            .run(&["set-option", "-gw", "automatic-rename", "off"])
            .unwrap();
        assert!(apply_window(false));
        assert_eq!(
            server.run(&["show-options", "-w", "-t", &window]).unwrap(),
            before
        );
        assert_eq!(
            server
                .run(&["show-options", "-wAv", "-t", &window, "automatic-rename"])
                .unwrap(),
            "off"
        );
    }

    #[test]
    fn isolated_tmux_switch_restores_local_values() {
        let _env = crate::session::test_support::EnvGuard::read_lock();
        crate::tmux::test_helpers::require_tmux!();
        // Fail before creating guards or sessions if an inherited override points elsewhere.
        assert_eq!(
            crate::tmux::tmux_socket(),
            Some(crate::tmux::TmuxSocket::Path(
                std::env::temp_dir()
                    .join(format!("aoe-unit-test-tmux-{}.sock", std::process::id()))
            ))
        );
        let dir = tempfile::tempdir().unwrap();
        let session = crate::tmux::test_helpers::TmuxTestSession::new("status-profile");
        let untouched = crate::tmux::test_helpers::TmuxTestSession::new("status-untouched");
        let target = format!("={}:", session.name());
        let other_target = format!("={}:", untouched.name());
        crate::tmux::test_helpers::settle_server();
        for name in [session.name(), untouched.name()] {
            run(&[
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                name,
                "sleep 120",
            ])
            .unwrap();
            run(&[
                "set-option",
                "-t",
                &format!("={name}:"),
                "status-right",
                "#(printf expensive)",
            ])
            .unwrap();
        }
        run(&["new-window", "-d", "-t", &target, "sleep 120"]).unwrap();
        run(&["set-option", "-t", &target, "status-interval", "10"]).unwrap();
        let windows = run(&["list-windows", "-t", &target, "-F", "#{window_id}"]).unwrap();
        let first_window = windows.lines().next().unwrap();
        for window in windows.lines() {
            run(&[
                "set-option",
                "-w",
                "-t",
                window,
                "automatic-rename",
                if window == first_window { "off" } else { "on" },
            ])
            .unwrap();
        }
        let before = run(&["show-options", "-t", &target]).unwrap();
        let _ = crate::tmux::fork_probe::take();
        let probe = crate::tmux::fork_probe::arm();
        assert!(!apply(session.name(), StatusProfile::Detailed).unwrap());
        assert_eq!(crate::tmux::fork_probe::take(), 1);
        drop(probe);
        assert_eq!(run(&["show-options", "-t", &target]).unwrap(), before);
        run(&["set-option", "-t", &target, "status-left", "local left"]).unwrap();
        run(&[
            "set-option",
            "-t",
            &target,
            "status-format[1]",
            "local second line",
        ])
        .unwrap();
        assert!(!apply(session.name(), StatusProfile::Lean).unwrap());
        assert!(apply(session.name(), StatusProfile::Lean).unwrap());
        refresh_state(session.name(), "Waiting").unwrap();
        let query = |name, option| run(&["show-options", "-A", "-v", "-t", name, option]).unwrap();
        for (option, _) in SESSION_OPTIONS {
            assert!(!query(&target, option).contains("#("), "{option}");
        }
        assert_eq!(query(&target, "@aoe_state"), "Waiting");
        assert_eq!(query(&target, "status-format").lines().count(), 1);
        for window in windows.lines() {
            assert_eq!(
                run(&["show-options", "-wAv", "-t", window, "automatic-rename"]).unwrap(),
                "off"
            );
        }
        assert_eq!(query(&other_target, "status-right"), "#(printf expensive)");
        assert!(apply(session.name(), StatusProfile::Detailed).unwrap());
        assert_eq!(query(&target, "status-left"), "local left");
        assert_eq!(query(&target, "status-right"), "#(printf expensive)");
        assert_eq!(query(&target, "status-format[1]"), "local second line");
        assert_eq!(query(&target, "status-interval"), "10");
        assert!(!apply(session.name(), StatusProfile::Detailed).unwrap());
        for window in windows.lines() {
            assert_eq!(
                run(&["show-options", "-wAv", "-t", window, "automatic-rename"]).unwrap(),
                if window == first_window { "off" } else { "on" }
            );
        }
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let workers = (0..2)
            .map(|_| {
                let barrier = barrier.clone();
                let name = session.name().to_owned();
                std::thread::spawn(move || {
                    barrier.wait();
                    apply(&name, StatusProfile::Lean).unwrap()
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
        assert!(apply(session.name(), StatusProfile::Detailed).unwrap());
        assert_eq!(query(&target, "status-left"), "local left");
        let missing = crate::tmux::test_helpers::TmuxTestSession::new("status-missing");
        assert!(apply(missing.name(), StatusProfile::Detailed)
            .unwrap_err()
            .is::<TargetGone>());
        assert!(
            run(&["show-options", "-w", "-t", "@999999999", "automatic-rename"])
                .unwrap_err()
                .is::<TargetGone>()
        );
        let link_target = format!("{}5", other_target);
        run(&["link-window", "-s", first_window, "-t", &link_target]).unwrap();
        assert!(apply(session.name(), StatusProfile::Lean).is_err());
        assert_eq!(query(&target, "status-right"), "#(printf expensive)");
        run(&["unlink-window", "-t", &link_target]).unwrap();
        let _config_env = crate::session::test_support::EnvGuard::set(&[
            ("HOME", dir.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", dir.path().to_str().unwrap()),
        ]);
        crate::session::update_config(|config| {
            config.tmux.status_bar = crate::session::config::TmuxSettingMode::Enabled;
            config.tmux.mouse = crate::session::config::TmuxSettingMode::Enabled;
        })
        .unwrap();
        run(&["set-option", "-t", &target, SAVED, "invalid json"]).unwrap();
        run(&["set-option", "-t", &target, "mouse", "off"]).unwrap();
        crate::tmux::status_bar::apply_all_tmux_options(
            session.name(),
            "before",
            Some("old"),
            None,
            "default",
            ("id", ""),
        );
        assert!(query(&target, "status-right").contains("@aoe_title"));
        assert_eq!(query(&target, "mouse"), "on");
        run(&["set-option", "-u", "-t", &target, SAVED]).unwrap();
        crate::session::update_config(|config| config.tmux.status_profile = StatusProfile::Lean)
            .unwrap();
        crate::tmux::status_bar::apply_all_tmux_options(
            session.name(),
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
            session.name(),
            "after",
            Some("new"),
            None,
            "default",
            ("id", ""),
        );
        assert_eq!(query(&target, "@aoe_title"), "after");
        assert_eq!(query(&target, "@aoe_branch"), "new");
        assert_eq!(query(&other_target, "status-right"), "#(printf expensive)");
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
