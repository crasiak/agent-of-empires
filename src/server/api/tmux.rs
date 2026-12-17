//! Daemon-owned status profile selection and live application.

use std::sync::Arc;

use super::AppState;
use crate::tmux::status_profile::StatusProfileRequest;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

static SELECTION_WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn set_status_profile(
    State(state): State<Arc<AppState>>,
    _guard: super::mutation_guard::ElevatedMutationGuard,
    Json(mut body): Json<StatusProfileRequest>,
) -> Response {
    if state.read_only {
        return super::read_only_response();
    }
    if state.cityhall_mode {
        return super::cityhall_response();
    }
    body.group = body
        .group
        .map(|group| group.trim_end_matches('/').to_owned());
    if body.session.is_some() && body.group.is_some() {
        return (StatusCode::BAD_REQUEST, "Choose session or group, not both").into_response();
    }
    let _namespace = state.profile_namespace.read().await;
    let _selection_write = SELECTION_WRITE.lock().await;
    if *state.canonical_health.read().await != crate::daemon::RuntimeHealth::Healthy {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if body.profile.is_empty() {
        body.profile = state.served_profile().to_string();
    }
    if !state
        .canonical_metadata
        .read()
        .await
        .profiles
        .iter()
        .any(|p| p.name == body.profile)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rows = state
        .instances
        .read()
        .await
        .iter()
        .filter(|row| row.source_profile == body.profile)
        .cloned()
        .collect::<Vec<_>>();
    if body
        .session
        .as_ref()
        .is_some_and(|id| !rows.iter().any(|row| row.id == *id))
    {
        return super::session_not_found();
    }
    if body
        .group
        .as_ref()
        .is_some_and(|group| group.is_empty() || group.contains('\n'))
    {
        return (StatusCode::BAD_REQUEST, "Group must be a non-empty path").into_response();
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let global_rules = crate::session::config::Config::load()?
            .tmux
            .status_profile_rules;
        crate::session::update_profile_config(&body.profile, |config| {
            update_selection(config, &body, &global_rules)
        })?;
        let config = crate::tmux::tmux_option_config(&body.profile);
        let mut applied = Vec::new();
        let mut failed = Vec::new();
        let mut skipped = Vec::new();
        for row in rows {
            let matches = body.session.as_ref().is_none_or(|id| *id == row.id)
                && body.group.as_ref().is_none_or(|group| {
                    row.group_path == *group
                        || row
                            .group_path
                            .strip_prefix(group)
                            .is_some_and(|tail| tail.starts_with('/'))
                });
            if !matches {
                continue;
            }
            let Some(name) = row.tmux_env_session_name() else {
                skipped.push(row.id);
                continue;
            };
            let selected =
                crate::tmux::status_profile::resolve(&config.tmux, &row.id, &row.group_path);
            let lock = crate::tmux::status_profile::session_lock(&name);
            let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            let branch = row.worktree_info.as_ref().map(|worktree| worktree.branch.as_str())
                .or_else(|| row.workspace_info.as_ref().map(|workspace| workspace.branch.as_str()));
            let sandbox = row.sandbox_info.as_ref().filter(|info| info.enabled)
                .map(|info| crate::tmux::status_bar::SandboxDisplay { container_name: info.container_name.clone() });
            match crate::tmux::status_bar::apply_selected_status_bar_locked(&name, &row.title, branch, sandbox.as_ref(), &config, selected).and_then(|_| {
                if selected == crate::tmux::status_profile::StatusProfile::Lean {
                    crate::tmux::status_profile::refresh_state(&name, &format!("{:?}", row.status))?;
                }
                Ok(())
            }) {
                Ok(()) => applied.push(row.id),
                Err(error) if error.is::<crate::tmux::status_profile::SessionGone>() => skipped.push(row.id),
                Err(error) => {
                    failed.push(serde_json::json!({"id": row.id, "error": error.to_string()}))
                }
            }
        }
        Ok(serde_json::json!({"saved": true, "applied": applied, "skipped": skipped, "failed": failed}))
    })
    .await;
    match result {
        Ok(Ok(reply)) => Json(reply).into_response(),
        Ok(Err(error)) => {
            tracing::warn!(target: "tmux.status", %error, "status profile selection failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn update_selection(
    config: &mut crate::session::config::profile_config::ProfileConfig,
    body: &StatusProfileRequest,
    global_rules: &[String],
) -> anyhow::Result<()> {
    let tmux = config
        .overrides
        .entry("tmux".to_owned())
        .or_insert_with(|| serde_json::json!({}));
    let tmux = tmux
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Invalid tmux configuration"))?;
    let selector = body
        .session
        .as_ref()
        .map(|id| format!("session:{id}"))
        .or_else(|| body.group.as_ref().map(|group| format!("group:{group}")));
    if let Some(selector) = selector {
        let mut rules: Vec<String> = tmux
            .get("status_profile_rules")
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()?
            .unwrap_or_else(|| global_rules.to_vec());
        rules.retain(|rule| {
            crate::tmux::status_profile::parse_rule(rule)
                .is_ok_and(|(scope, key, _)| format!("{scope}:{key}") != selector)
        });
        if let Some(selection) = body.selection {
            let rule = format!("{selector}={}", selection.as_str());
            crate::tmux::status_profile::parse_rule(&rule)?;
            rules.push(rule);
        }
        tmux.insert("status_profile_rules".into(), serde_json::to_value(rules)?);
    } else if let Some(selection) = body.selection {
        tmux.insert("status_profile".into(), serde_json::to_value(selection)?);
    } else {
        tmux.remove("status_profile");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::status_profile::StatusProfile;

    #[test]
    fn switching_and_inheritance_preserve_unrelated_rules() {
        let mut config = crate::session::config::profile_config::ProfileConfig::default();
        let mut body = StatusProfileRequest {
            profile: "test".into(),
            session: None,
            group: Some("team".into()),
            selection: Some(StatusProfile::Lean),
        };
        let global = vec!["session:other=detailed".into()];
        update_selection(&mut config, &body, &global).unwrap();
        body.selection = Some(StatusProfile::Detailed);
        update_selection(&mut config, &body, &global).unwrap();
        assert_eq!(
            config.overrides["tmux"]["status_profile_rules"],
            serde_json::json!(["session:other=detailed", "group:team=detailed"])
        );
        body.selection = None;
        update_selection(&mut config, &body, &global).unwrap();
        assert_eq!(
            config.overrides["tmux"]["status_profile_rules"],
            serde_json::json!(["session:other=detailed"])
        );
    }
}
