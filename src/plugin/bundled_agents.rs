//! Offline agent contracts, not installed plugins or implicit capability grants.
//!
//! Only an active, approved declaration can supersede these defaults. Launch
//! stays host-side so disabling a plugin leaves a launchable command; status
//! does not. Without a declaration, the OMP fallback reads no pane-derived
//! status, while the Claude and Antigravity fallbacks read pane status through
//! their native detectors.

use std::sync::LazyLock;

use crate::agents::{
    AgentDef, ForkStrategy, ResumeStrategy, SessionCaptureBackend, SessionCaptureContext,
    SessionCaptureSpec, SessionSupport,
};

use super::agent_definition::DefinitionData;

fn manifest(source: &str, tool: &str) -> aoe_plugin_api::PluginManifest {
    let manifest = aoe_plugin_api::PluginManifest::from_toml_str(source)
        .unwrap_or_else(|e| panic!("bundled {tool} fallback declaration must validate: {e}"));
    assert_eq!(manifest.agent_integrations.len(), 1);
    assert_eq!(manifest.agent_integrations[0].tool, tool);
    manifest
}

/// Claude's fork, which a manifest cannot declare yet.
pub(crate) const CLAUDE_FORK_ARGS: &str = "--resume {parent} --fork-session --session-id {child}";

static CLAUDE_MANIFEST: LazyLock<aoe_plugin_api::PluginManifest> =
    LazyLock::new(|| manifest(include_str!("../../assets/agents/claude.toml"), "claude"));
static CLAUDE_DATA: LazyLock<DefinitionData<'static>> =
    LazyLock::new(|| DefinitionData::new(&CLAUDE_MANIFEST.agent_integrations[0]));
/// The declaration lacks the pane detector, non-strict hook installation, session support and
/// fork: a manifest cannot declare Claude capture, which `resume` and `fork` require.
static CLAUDE: LazyLock<AgentDef<'static>> = LazyLock::new(|| {
    let mut definition = CLAUDE_DATA
        .definition(&CLAUDE_MANIFEST.agent_integrations[0], false)
        .expect("bundled Claude fallback must declare a command");
    definition.detect_status = crate::tmux::status_detection::detect_claude_status;
    definition.pane_detection = crate::agents::PaneDetection::Manifest;
    definition.fork_strategy = ForkStrategy::Template(CLAUDE_FORK_ARGS);
    definition.structured_fork = true;
    if let Some(hooks) = definition.hook_config.as_mut() {
        hooks.strict = false;
    }
    definition.session_support = Some(SessionSupport {
        resume: ResumeStrategy::FlagPair {
            existing: "--resume",
            new_session: "--session-id",
        },
        capture: Some(SessionCaptureSpec {
            backend: SessionCaptureBackend::Claude,
            host: SessionCaptureContext::PaneScoped,
            sandbox: SessionCaptureContext::PaneScoped,
            preassign: false,
        }),
    });
    definition
});

static OMP_MANIFEST: LazyLock<aoe_plugin_api::PluginManifest> =
    LazyLock::new(|| manifest(include_str!("../../assets/agents/omp.toml"), "omp"));
static OMP_DATA: LazyLock<DefinitionData<'static>> =
    LazyLock::new(|| DefinitionData::new(&OMP_MANIFEST.agent_integrations[0]));
static OMP: LazyLock<AgentDef<'static>> = LazyLock::new(|| {
    let mut definition = OMP_DATA
        .definition(&OMP_MANIFEST.agent_integrations[0], false)
        .expect("bundled OMP fallback must declare a command");
    definition.display_name = "Oh My Pi";
    definition.pane_detection = crate::agents::PaneDetection::HookOnly;
    definition
});

static ANTIGRAVITY_MANIFEST: LazyLock<aoe_plugin_api::PluginManifest> = LazyLock::new(|| {
    manifest(
        include_str!("../../assets/agents/antigravity.toml"),
        "antigravity",
    )
});
static ANTIGRAVITY_DATA: LazyLock<DefinitionData<'static>> =
    LazyLock::new(|| DefinitionData::new(&ANTIGRAVITY_MANIFEST.agent_integrations[0]));
static ANTIGRAVITY: LazyLock<AgentDef<'static>> = LazyLock::new(|| {
    let mut definition = ANTIGRAVITY_DATA
        .definition(&ANTIGRAVITY_MANIFEST.agent_integrations[0], false)
        .expect("bundled Antigravity fallback must declare a command");
    definition.detect_status = crate::tmux::status_detection::detect_antigravity_status;
    definition.pane_detection = crate::agents::PaneDetection::Manifest;
    definition
});

fn manifests() -> [&'static aoe_plugin_api::PluginManifest; 3] {
    [&CLAUDE_MANIFEST, &OMP_MANIFEST, &ANTIGRAVITY_MANIFEST]
}

/// First-wave takeovers do not remove the built-in or change non-Terminal routing.
pub(crate) fn host_terminal_provider(tool: &str) -> Option<&'static str> {
    match tool {
        "prime-agent" => Some("agent-of-empires.prime-agent"),
        _ => None,
    }
}

pub fn contains(tool: &str) -> bool {
    manifests()
        .into_iter()
        .flat_map(|manifest| &manifest.agent_integrations)
        .any(|entry| entry.tool == tool)
}

/// The sandbox mounts each fallback declares, with its tool. Registry-free, so
/// store layout never depends on which plugins are loaded.
pub(crate) fn sandbox_mounts() -> impl Iterator<
    Item = (
        &'static str,
        &'static aoe_plugin_api::agent_integration::AgentSandboxMount,
    ),
> {
    manifests()
        .into_iter()
        .flat_map(|manifest| &manifest.agent_integrations)
        .flat_map(|entry| {
            entry
                .sandbox_mounts
                .iter()
                .map(|mount| (entry.tool.as_str(), mount))
        })
}

/// Static fallback metadata; callers decide whether an approved declaration takes over.
pub(crate) fn definitions() -> impl Iterator<Item = &'static AgentDef<'static>> {
    [&*CLAUDE, &*OMP, &*ANTIGRAVITY].into_iter()
}

/// The fallback identity for `tool`, even once an approved declaration has
/// taken over its listing. A session stored with the fallback's own command
/// keeps that native identity, and its pane detector stays available.
pub(crate) fn definition(tool: &str) -> Option<&'static AgentDef<'static>> {
    definitions().find(|agent| agent.name == tool)
}

/// Whether an approved declaration for the bundled `tool` supersedes its fallback.
pub(crate) fn taken_over(registry: &std::sync::Arc<super::PluginRegistry>, tool: &str) -> bool {
    contains(tool)
        && super::agent_integration::declared_agent(registry.clone(), tool, std::iter::empty())
            .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{DetectionMethod, YoloMode};

    /// The fallback is the only Claude definition: it must keep the launch,
    /// resume and hook contract the built-in entry used to carry, and declare the
    /// trust table a takeover plugin mirrors (not read for the fallback's own trust).
    #[test]
    fn claude_fallback_carries_the_launch_contract() {
        let claude = definition("claude").unwrap();

        assert_eq!((claude.name, claude.binary), ("claude", "claude"));
        assert_eq!(claude.oneshot_flag, Some("-p"));
        assert_eq!(claude.instruction_flag, Some("--append-system-prompt {}"));
        assert!(matches!(
            &claude.yolo,
            Some(crate::agents::YoloMode::CliFlag(
                "--dangerously-skip-permissions"
            ))
        ));
        assert_eq!(
            claude.container_env,
            &[("CLAUDE_CONFIG_DIR", "/root/.claude")]
        );
        assert_eq!(claude.send_keys_enter_delay_ms, 150);
        assert_eq!(
            claude.fork_strategy,
            ForkStrategy::Template(CLAUDE_FORK_ARGS)
        );
        assert!(claude.sidecar_hooks.is_none());
        assert_eq!(
            claude.session_support.map(|support| support.resume),
            Some(ResumeStrategy::FlagPair {
                existing: "--resume",
                new_session: "--session-id",
            })
        );

        let hooks = claude.hook_config.as_ref().unwrap();
        assert_eq!(hooks.settings_rel_path, ".claude/settings.json");
        assert_eq!(hooks.config_dir_env_var, Some("CLAUDE_CONFIG_DIR"));
        assert!(!hooks.strict);
        use crate::agents::HookIdentityField::SessionId;
        use crate::agents::HookStatus::{Idle, Running, Waiting};
        let events: Vec<_> = crate::agents::resolved_hook_events(claude, &Default::default())
            .unwrap()
            .into_iter()
            .map(|event| {
                (
                    event.name,
                    event.matcher,
                    event.status,
                    event.identity_field,
                    event.waiting_tools,
                )
            })
            .collect();
        let row = |name: &str, matcher, status, identity, waiting: &[&str]| {
            (
                name.to_string(),
                Option::<&str>::map(matcher, str::to_string),
                status,
                identity,
                waiting
                    .iter()
                    .map(|tool| tool.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            events,
            [
                row("SessionStart", None, None, Some(SessionId), &[]),
                row(
                    "PreToolUse",
                    None,
                    Some(Running),
                    None,
                    &["AskUserQuestion"]
                ),
                // Fork: the attention writer rides the AskUserQuestion matcher.
                row("PreToolUse", Some("AskUserQuestion"), None, None, &[]),
                row(
                    "PostToolUse",
                    Some("AskUserQuestion"),
                    Some(Running),
                    None,
                    &[]
                ),
                row(
                    "UserPromptSubmit",
                    None,
                    Some(Running),
                    Some(SessionId),
                    &[]
                ),
                row("Stop", None, Some(Idle), None, &[]),
                row("StopFailure", None, Some(Idle), None, &[]),
                row(
                    "Notification",
                    Some("permission_prompt|elicitation_dialog|agent_needs_input"),
                    Some(Waiting),
                    None,
                    &[]
                ),
                row(
                    "Notification",
                    Some("idle_prompt|agent_completed"),
                    Some(Idle),
                    None,
                    &[]
                ),
                row("PermissionRequest", None, Some(Waiting), None, &[]),
                row("ElicitationResult", None, Some(Running), None, &[]),
                // Fork: usage-only entries.
                row("PostCompact", None, None, None, &[]),
                row("SessionEnd", None, None, None, &[]),
            ]
        );

        let trust = claude.trust.expect("declared trust");
        assert_eq!(trust.file, ".claude.json");
        assert_eq!(
            trust.config_dir_env_var.as_deref(),
            Some("CLAUDE_CONFIG_DIR")
        );
        assert_eq!(trust.pointer, "/projects/{path}/hasTrustDialogAccepted");
        assert_eq!(
            trust.value,
            aoe_plugin_api::agent_integration::AgentTrustValue::Bool(true)
        );
        assert!(crate::hooks::declared_trust_applies_in_sandbox(
            trust, false
        ));
    }

    #[test]
    fn lookups_cover_both_fallbacks() {
        assert!(contains("claude") && contains("omp") && !contains("codex"));
        assert!(definition("claude").is_some() && definition("omp").is_some());
        assert!(definition("codex").is_none());
    }

    /// With no plugin, `antigravity` launches and reads panes as the old built-in did.
    #[test]
    fn antigravity_fallback_keeps_the_built_in_launch_contract() {
        let agent = super::definition("antigravity").expect("bundled fallback");
        assert!(matches!(agent.detection, DetectionMethod::Which("agy")));
        assert!(matches!(
            agent.yolo,
            Some(YoloMode::CliFlag("--dangerously-skip-permissions"))
        ));
        assert!(std::ptr::fn_addr_eq(
            agent.detect_status,
            crate::tmux::status_detection::detect_antigravity_status
                as fn(&str) -> crate::session::Status
        ));
    }
}
