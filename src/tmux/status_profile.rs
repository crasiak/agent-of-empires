//! Shell-free status display and reversible, session-local overrides.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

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
    let (selector, value) = rule.rsplit_once('=').context("Expected scope:selector=lean|detailed")?;
    let (scope, key) = selector.split_once(':').context("Expected session:ID or group:PATH")?;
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

pub fn deserialize_rules<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let rules = Vec::<String>::deserialize(deserializer)?;
    for rule in &rules {
        parse_rule(rule).map_err(serde::de::Error::custom)?;
    }
    Ok(rules)
}

pub fn resolve(config: &crate::session::config::TmuxConfig, id: &str, group: &str) -> StatusProfile {
    let mut selected = config.status_profile;
    let mut specificity = 0;
    for rule in &config.status_profile_rules {
        let Ok((scope, key, profile)) = parse_rule(rule) else { continue };
        let rank = match scope {
            "session" if key == id => usize::MAX,
            "group" if group == key || group.strip_prefix(key).is_some_and(|tail| tail.starts_with('/')) => key.len(),
            _ => continue,
        };
        if rank >= specificity {
            specificity = rank;
            selected = profile;
        }
    }
    selected
}

const SAVED: &str = "@aoe_status_restore";
const SESSION_OPTIONS: &[(&str, &str)] = &[
    ("status", "on"),
    ("status-left", " #S "),
    ("status-left-length", "200"),
    ("status-right", " #{@aoe_state} "),
    ("status-right-length", "40"),
    ("status-interval", "60"),
    ("status-format", "#[align=left] #S #[align=right]#{?@aoe_state,#{@aoe_state},unknown} "),
];
const WINDOW_OPTIONS: &[(&str, &str)] = &[("automatic-rename", "off")];

type SavedOptions = Vec<(String, String)>;

fn run(args: &[&str]) -> Result<String> {
    let mut command = crate::tmux::tmux_command();
    command.args(args);
    let output = crate::tmux::run_tmux_command_with_timeout(&mut command)?;
    if !output.status.success() {
        bail!("tmux status profile: {}", String::from_utf8_lossy(&output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end_matches('\n').to_owned())
}

fn apply_options(target: &str, window: bool, lean: bool, options: &[(&str, &str)]) -> Result<bool> {
    let mut show = vec!["show-options", "-t", target];
    if window { show.push("-w"); }
    let locals = run(&show)?;
    let marker = locals.lines().any(|line| line.starts_with(&format!("{SAVED} ")));
    let mut set = vec!["set-option", "-t", target];
    if window { set.push("-w"); }
    let mut saved_query = show.clone();
    saved_query.extend(["-v", SAVED]);
    if lean {
        if !marker {
            let mut saved = SavedOptions::new();
            for line in locals.lines() {
                let Some(name) = line.split_whitespace().next() else { continue };
                if options.iter().any(|(option, _)| name == *option || name.starts_with(&format!("{option}["))) {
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
            // Clear arrays, including any inherited second status line.
            if *option == "status-format" {
                args.extend(["-u", option]);
                run(&args)?;
                args = set.clone();
            }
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
            args.extend([option, value]);
            run(&args)?;
        }
        set.extend(["-u", SAVED]);
        run(&set)?;
    }
    Ok(marker)
}

pub fn apply(session_name: &str, profile: StatusProfile) -> Result<bool> {
    let target = format!("={session_name}:");
    let lean = profile == StatusProfile::Lean;
    let restored = apply_options(&target, false, lean, SESSION_OPTIONS)?;
    for window in run(&["list-windows", "-t", &target, "-F", "#{window_id}"])?.lines() {
        apply_options(window, true, lean, WINDOW_OPTIONS)?;
    }
    Ok(restored)
}

pub fn refresh_state(session_name: &str, state: &str) -> Result<()> {
    run(&["set-option", "-t", &format!("={session_name}:"), "@aoe_state", state])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for rule in ["session:=lean", "other:x=lean", "group:x=unknown", "broken"] {
            assert!(parse_rule(rule).is_err(), "{rule}");
        }
        for (_, value) in SESSION_OPTIONS.iter().chain(WINDOW_OPTIONS) {
            assert!(!value.contains("#("));
        }
    }
}
