//! Pi identity publication and transcript validation.

use super::*;
use crate::agents::SessionCaptureBackend;

pub(super) const SESSION_SIDECAR_MAX_BYTES: usize = 4096;

/// `Unreadable` is a statement about our view of the store, never about the
/// conversation; only `Absent` may justify dropping a resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PiTranscriptState {
    Present,
    Absent,
    Unreadable,
}

/// Only a miss under a directory that reads back is `Absent`; `Path::is_file`
/// would fold a denied lookup into a miss.
fn host_transcript_state(host_path: &Path) -> PiTranscriptState {
    match std::fs::metadata(host_path) {
        Ok(metadata) if metadata.is_file() => PiTranscriptState::Present,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match host_path.parent().map(std::fs::metadata) {
                Some(Ok(parent)) if parent.is_dir() => PiTranscriptState::Absent,
                _ => PiTranscriptState::Unreadable,
            }
        }
        _ => PiTranscriptState::Unreadable,
    }
}

#[cfg(test)]
#[must_use]
pub(crate) struct FailNextPiPathWriteGuard {
    previous_armed: bool,
    previous_consumed: bool,
}

#[cfg(test)]
impl FailNextPiPathWriteGuard {
    pub(crate) fn was_consumed(&self) -> bool {
        FAIL_NEXT_PI_PATH_WRITE_CONSUMED.with(std::cell::Cell::get)
    }
}

#[cfg(test)]
impl Drop for FailNextPiPathWriteGuard {
    fn drop(&mut self) {
        FAIL_NEXT_PI_PATH_WRITE.with(|armed| armed.set(self.previous_armed));
        FAIL_NEXT_PI_PATH_WRITE_CONSUMED.with(|consumed| consumed.set(self.previous_consumed));
    }
}

/// The Pi extension's environment: its identity sidecar and waiting tools, plus
/// the usage reporter when usage tracking is on (`bin`, instance id, profile).
fn pi_extension_env(
    sidecar: &Path,
    instance_id: &str,
    usage: Option<(&Path, &str)>,
    waiting_tools: &[String],
) -> String {
    // An inherited `AOE_HOOK_BASE` would move the host Pi's status writes.
    let mut env = format!(
        "AOE_SESSION_ID_FILE={} AOE_INSTANCE_ID={} AOE_HOOK_BASE='' {}",
        shell_escape(&sidecar.to_string_lossy()),
        shell_escape(instance_id),
        pi_waiting_tools_env(waiting_tools),
    );
    if let Some((bin, profile)) = usage {
        env.push_str(&format!(
            "AOE_USAGE_BIN={} AOE_PROFILE={} ",
            shell_escape(&bin.to_string_lossy()),
            shell_escape(profile),
        ));
    }
    env
}

/// The waiting tools, and an empty owner claim: the extension lets only the
/// first Pi of a process tree write, so a Pi this launch starts must not
/// inherit a claim from the environment `aoe` or tmux was started in.
fn pi_waiting_tools_env(waiting_tools: &[String]) -> String {
    format!(
        "AOE_PI_WAITING_TOOLS={} AOE_PI_EXTENSION_PID='' ",
        shell_escape(&waiting_tools.join(","))
    )
}

impl Instance {
    #[cfg(test)]
    pub(crate) fn mark_pi_extension_launched_for_test(&mut self) {
        self.pi_extension_launched = true;
    }

    fn is_pi(&self) -> bool {
        self.resolved_capture_backend() == Some(SessionCaptureBackend::Pi)
    }

    /// Extension flag and sidecar environment for an identity-publishing backend.
    pub(super) fn identity_extension_launch(&self) -> Result<Option<(String, String)>> {
        if !self.is_pi() {
            return Ok(None);
        }
        let config = if self.is_sandboxed() {
            crate::session::config::repo_config::resolve_config_with_repo(
                &self.effective_profile(),
                Path::new(&self.project_path),
            )?
        } else {
            crate::session::config::profile_config::resolve_config_or_warn(
                &self.effective_profile(),
            )
        };
        self.identity_extension_launch_from(&config)
    }

    pub(super) fn identity_extension_launch_from(
        &self,
        config: &crate::session::config::Config,
    ) -> Result<Option<(String, String)>> {
        let sandbox_config = (self.is_sandboxed() && self.is_pi())
            .then(|| {
                self.build_container_config(&crate::session::LaunchConfig::from_resolved(
                    config.clone(),
                ))
            })
            .transpose()?;
        Ok(self.identity_extension_launch_prepared(config, sandbox_config.as_ref()))
    }

    fn identity_extension_launch_prepared(
        &self,
        config: &crate::session::config::Config,
        sandbox_config: Option<&crate::containers::ContainerConfig>,
    ) -> Option<(String, String)> {
        if config.session.pi_integration == crate::session::config::PiIntegration::None {
            return None;
        }
        let backend = self.resolved_capture_backend()?;
        backend.identity_publisher()?;
        if !self.is_sandboxed() {
            if backend != SessionCaptureBackend::Pi
                || self.command_defines_path()
                || launch_command::environment_defines_path(
                    &self.resolved_host_environment_from(config.environment.clone()),
                )
                || (crate::session::tailored::document::account(self).is_none()
                    && crate::session::ledger_pi::profile(&self.tool, &self.get_tool_command())
                        .is_none()
                    && !self.host_pi_supports_extension_flag(config))
            {
                return None;
            }
            let extension = launch_command::session_identity_extension_path().ok()?;
            let sidecar = crate::hooks::ensure_instance_dir_path(&self.id)
                .ok()?
                .join("session_id");
            let profile = self.effective_profile();
            let usage_bin = config
                .session
                .usage_tracking
                .then(std::env::current_exe)
                .and_then(Result::ok);
            return Some((
                format!(" -e {}", shell_escape(&extension.to_string_lossy())),
                pi_extension_env(
                    &sidecar,
                    &self.id,
                    usage_bin.as_deref().map(|bin| (bin, profile.as_str())),
                    &crate::agents::pi_waiting_tools(config),
                ),
            ));
        }
        let container_config = sandbox_config?;
        let mount = container_config
            .volumes
            .iter()
            .find(|mount| mount.container_path == "/root/.pi" && !mount.read_only)?;
        let bind_dir = Path::new(&mount.host_path);
        let (container_root, flag, sidecar_root) = match backend {
            SessionCaptureBackend::Pi => (
                "/root/.pi",
                String::new(),
                container_config::PI_SIDECAR_DIR_IN_CONTAINER.to_string(),
            ),

            _ => return None,
        };
        if !container_config.uses_default_container_home()
            || !container_config.path_is_mounted(bind_dir, Path::new(container_root), true)
        {
            return None;
        }
        let container = DockerContainer::from_session_id(&self.id);
        let container_known = self
            .sandbox_info
            .as_ref()
            .is_some_and(|sandbox| sandbox.container_id.is_some())
            || container.exists().ok() == Some(true);
        if container_known
            && container.mount_fingerprint_matches(container_config).ok()? != Some(true)
        {
            return None;
        }
        let waiting_tools = crate::agents::pi_waiting_tools(config);
        // The extension writes status beside the sidecar only when named this exact base.
        Some((
            flag,
            format!(
                "AOE_SESSION_ID_FILE={sidecar_root}/{}/session_id AOE_HOOK_BASE={sidecar_root} {}",
                self.id,
                pi_waiting_tools_env(&waiting_tools),
            ),
        ))
    }

    /// A sandboxed Pi's hook files, which its extension writes beside the
    /// identity sidecar in the config mount; `None` is the host base.
    pub(crate) fn hook_source(&self) -> Option<SessionSidecarSource> {
        if !self.is_sandboxed() {
            return None;
        }
        self.pi_sidecar_source()
            .filter(|source| matches!(source, SessionSidecarSource::SandboxDir(_)))
    }

    /// The hook status this pane's own store reports.
    pub(crate) fn hook_status(&self) -> Option<Status> {
        match self.hook_source() {
            Some(source) => crate::hooks::read_hook_observation_from(&source, &self.id)
                .map(|(status, _)| status),
            None => crate::hooks::read_hook_status(&self.id),
        }
    }

    pub(crate) fn hook_observation(&self) -> Option<tmux::detect::HookObservation> {
        match self.hook_source() {
            Some(source) => crate::hooks::read_hook_observation_from(&source, &self.id)
                .map(|(status, age)| tmux::detect::HookObservation { status, age }),
            None => crate::hooks::read_hook_status(&self.id).map(|status| {
                tmux::detect::HookObservation {
                    status,
                    age: crate::hooks::read_hook_status_age(&self.id),
                }
            }),
        }
    }

    pub(crate) fn hook_attention(&self) -> Option<crate::hooks::HookAttention> {
        match self.hook_source() {
            Some(source) => crate::hooks::read_hook_attention_from(&source, &self.id),
            None => crate::hooks::read_hook_attention(&self.id),
        }
    }

    /// Read the ID and path from the publisher recorded for this launch.
    pub(crate) fn pi_published_conversation(
        &self,
        any_age: bool,
    ) -> Option<crate::session::poller::SessionIdObservation> {
        crate::session::capture::read_pi_session_observation(
            &self.id,
            &self.extension_sidecar_source()?,
            self.active_execution.as_ref(),
            any_age,
        )
    }

    pub(crate) fn pi_sidecar_source(&self) -> Option<SessionSidecarSource> {
        (self.source_capture_backend() == Some(crate::agents::SessionCaptureBackend::Pi))
            .then(|| self.extension_sidecar_source())?
    }

    fn extension_sidecar_source(&self) -> Option<SessionSidecarSource> {
        if let Some(active) = &self.active_execution {
            return match &active.capture {
                Some(CaptureContext::Pi { source, .. }) => Some(source.clone()),

                _ => None,
            };
        }
        self.resolve_extension_sidecar_source()
    }

    pub(super) fn resolve_extension_sidecar_source(&self) -> Option<SessionSidecarSource> {
        self.resolved_capture_backend()?.identity_publisher()?;
        if self.is_sandboxed() {
            crate::session::validate_instance_id(&self.id).ok()?;
            return Some(SessionSidecarSource::SandboxDir(
                self.sandbox_capture_store_dir()?
                    .join("aoe-session")
                    .join(&self.id),
            ));
        }
        Some(SessionSidecarSource::host_hooks(&self.id))
    }

    fn sandbox_store_root(&self) -> Option<crate::session::AnchoredDir> {
        crate::session::AnchoredDir::open(&self.sandbox_capture_store_dir()?).ok()
    }

    /// A published Pi path as the host filesystem sees it.
    pub(super) fn pi_host_view_of(&self, published: &str) -> Option<PathBuf> {
        if let Some(active) = &self.active_execution {
            return match &active.container {
                Some(container) => container.host_path(Path::new(published), true),
                None => Some(PathBuf::from(published)),
            };
        }
        if !self.is_sandboxed() {
            return Some(PathBuf::from(published));
        }
        let rest = published.strip_prefix("/root/.pi/")?;
        Some(self.sandbox_capture_store_dir()?.join(rest))
    }

    fn pi_recorded_transcript_state(&self, path: &str) -> PiTranscriptState {
        if let Some(active) = &self.active_execution {
            let Some(CaptureContext::Pi { root, .. }) = &active.capture else {
                return PiTranscriptState::Unreadable;
            };
            if !Path::new(path).starts_with(root) {
                return PiTranscriptState::Unreadable;
            }
            return self
                .pi_host_view_of(path)
                .map(|path| host_transcript_state(&path))
                .unwrap_or(PiTranscriptState::Unreadable);
        }
        if !self.is_sandboxed() {
            return self
                .pi_host_view_of(path)
                .map_or(PiTranscriptState::Unreadable, |host| {
                    host_transcript_state(&host)
                });
        }
        let Some(relative) = path.strip_prefix("/root/.pi/").map(Path::new) else {
            return PiTranscriptState::Unreadable;
        };
        let (Some(parent), Some(root)) = (relative.parent(), self.sandbox_store_root()) else {
            return PiTranscriptState::Unreadable;
        };
        if !matches!(root.directory_modified(parent), Ok(Some(_))) {
            return PiTranscriptState::Unreadable;
        }
        match root.regular_lookup(relative) {
            Ok(Some(true)) => PiTranscriptState::Present,
            Ok(None) => PiTranscriptState::Absent,
            Ok(Some(false)) | Err(_) => PiTranscriptState::Unreadable,
        }
    }

    /// The recorded transcript path when its file name carries the id this row owns.
    fn pi_recorded_transcript(&self) -> Option<(&str, PiTranscriptState)> {
        let path = self.pi_session_path.as_deref()?;
        let id = self.agent_session_id.as_deref()?;
        pi_transcript_names(path, id).then(|| (path, self.pi_recorded_transcript_state(path)))
    }

    pub(super) fn pi_resumable_transcript(&self) -> Option<String> {
        let (path, state) = self.pi_recorded_transcript()?;
        (state == PiTranscriptState::Present).then(|| path.to_string())
    }

    /// Positive evidence only: pi writes transcripts lazily, so a never-prompted
    /// conversation has none, but an unreadable store proves nothing.
    pub(super) fn pi_recorded_transcript_missing(&self) -> bool {
        matches!(
            self.pi_recorded_transcript(),
            Some((_, PiTranscriptState::Absent))
        )
    }

    pub(crate) fn absorb_published_pi_session_in(
        &mut self,
        storage: &dyn crate::session::SessionStore,
    ) {
        let Some(observation) = self.pi_published_conversation(true) else {
            return;
        };
        let expected = self.conversation_state();
        let commit = super::sid_persist::persist_session_with_storage(
            storage,
            &self.id,
            &observation,
            &expected,
        );
        match commit.outcome {
            SidWrite::Applied => {
                self.apply_conversation_observation(&observation);
                self.resume_probe_failed_sid = commit.failed_sid;
            }
            // Nothing was written in any of these arms: a peer wrote between
            // capture and CAS, a peer durably owns the sid, or the row pins
            // another conversation. Reloading converges on all three.
            SidWrite::Skipped | SidWrite::OwnershipConflict | SidWrite::PinnedForeign => {
                let _ = self.reconcile_from_store(storage);
            }
            SidWrite::Failed => {}
        }
    }

    pub(crate) fn uses_pi_session_sidecar(&self) -> bool {
        self.pi_sidecar_source().is_some_and(|source| {
            self.pi_extension_launched
                || self
                    .active_execution
                    .as_ref()
                    .is_some_and(|active| matches!(active.capture, Some(CaptureContext::Pi { .. })))
                || crate::hooks::session_id_leaf(
                    self.active_execution
                        .as_ref()
                        .map(|execution| execution.launch_id.as_str()),
                )
                .is_ok_and(|leaf| {
                    source
                        .read_file(&self.id, &leaf, SESSION_SIDECAR_MAX_BYTES, None)
                        .is_some()
                })
        })
    }

    /// Whether this conversation still owns the observation's Pi transcript path.
    pub(crate) fn observation_is_current_pi_path(
        &self,
        observation: &crate::session::poller::SessionIdObservation,
    ) -> bool {
        let crate::session::poller::SessionIdGuard::InstanceSidecar {
            transcript: Some(path),
        } = &observation.guard
        else {
            return false;
        };
        pi_transcript_names(path, &observation.sid)
            && self.agent_session_id.as_deref() == Some(observation.sid.as_str())
            && self.active_execution.as_ref() == observation.execution.as_ref()
            && self.agent_session_binding.as_ref().map_or(
                observation.source().is_none(),
                |binding| {
                    binding.session_id == observation.sid
                        && binding.execution.as_ref() == observation.source()
                },
            )
            && !self.is_capture_excluded(&observation.sid, observation.source())
            && match &self.resume_intent {
                ResumeIntent::Fork { .. } | ResumeIntent::Cleared => false,
                ResumeIntent::Use(pinned) => {
                    pinned == &observation.sid
                        && self
                            .resume_binding
                            .as_ref()
                            .is_none_or(|target| target.execution.as_ref() == observation.source())
                }
                ResumeIntent::Default => true,
            }
    }

    /// Persist the transcript path a poller observation carried. False only while the write keeps
    /// failing, so the caller holds the observation for a retry.
    #[cfg(test)]
    pub(crate) fn persist_observed_pi_transcript(
        &mut self,
        observation: &crate::session::poller::SessionIdObservation,
    ) -> bool {
        let crate::session::poller::SessionIdGuard::InstanceSidecar {
            transcript: Some(path),
        } = &observation.guard
        else {
            return true;
        };
        if !pi_transcript_names(path, &observation.sid) {
            return true;
        }
        match crate::session::storage::Storage::new(
            &self.effective_profile(),
            self.resolve_file_watch(),
        ) {
            Ok(storage) => self.persist_pi_transcript_into(&storage, observation, path),
            Err(_) => false,
        }
    }

    #[cfg(test)]
    pub(super) fn persist_pi_transcript_into(
        &mut self,
        storage: &crate::session::storage::Storage,
        observation: &crate::session::poller::SessionIdObservation,
        path: &str,
    ) -> bool {
        match self.store_pi_session_path(storage, observation, path) {
            Some(true) => {
                self.pi_session_path = Some(path.to_owned());
                true
            }
            // A superseded execution makes the path stale, not pending.
            Some(false) => true,
            None => false,
        }
    }

    /// Write a published path only while the durable row still owns its execution and source.
    #[cfg(test)]
    pub(super) fn store_pi_session_path(
        &self,
        storage: &crate::session::storage::Storage,
        observation: &crate::session::poller::SessionIdObservation,
        path: &str,
    ) -> Option<bool> {
        match storage.update(|instances, _| {
            #[cfg(test)]
            anyhow::ensure!(
                !Self::pi_path_write_fails_for_test(),
                "injected transcript path write failure"
            );
            let row = instances
                .iter_mut()
                .find(|row| row.id == self.id && row.observation_is_current_pi_path(observation));
            Ok(row
                .map(|row| row.pi_session_path = Some(path.to_string()))
                .is_some())
        }) {
            Ok(stored) => Some(stored),
            Err(error) => {
                tracing::warn!(
                    target: "session.store",
                    instance = %self.id,
                    "could not persist the Pi transcript path the pane published: {error}",
                );
                None
            }
        }
    }

    /// Remove the status and question a sandboxed Pi's extension wrote beside
    /// its identity sidecar, which the host base cleanup never reaches.
    pub(crate) fn clear_sandbox_hook_status(&self) {
        if !self.is_sandboxed() {
            return;
        }
        if let Some(root) = self.sandbox_store_root() {
            let base = Path::new("aoe-session").join(&self.id);
            for name in ["status", "attention"] {
                let _ = root.remove_file(&base.join(name));
            }
        }
    }

    pub(super) fn clear_pane_identity_sidecar(&self) {
        // Prime's root_session survives failed launches and is replaced only by a root.
        let host_sidecar = match self.resolved_capture_backend() {
            _ if self.capture_reads_hook_sidecar() => true,
            Some(SessionCaptureBackend::Pi) => match self.extension_sidecar_source() {
                Some(source @ SessionSidecarSource::HostHooks(_)) => {
                    source.matches_host_hooks(&self.id)
                }
                Some(SessionSidecarSource::SandboxDir(_)) => {
                    // A crashed Pi's `waiting` would otherwise show until it boots.
                    self.clear_sandbox_hook_status();
                    if let Some(root) = self.sandbox_store_root() {
                        let base = Path::new("aoe-session").join(&self.id);
                        let _ = root.remove_file(&base.join("session_id"));
                        let _ = root.remove_file(&base.join("session_path"));
                    }
                    false
                }
                None => false,
            },
            _ => false,
        };
        if host_sidecar {
            let _ = crate::hooks::unlink_session_id_via_guard(&self.id);
        }
    }

    #[cfg(test)]
    pub(crate) fn fail_next_pi_path_write_for_test() -> FailNextPiPathWriteGuard {
        let previous_armed = FAIL_NEXT_PI_PATH_WRITE.with(std::cell::Cell::get);
        let previous_consumed = FAIL_NEXT_PI_PATH_WRITE_CONSUMED.with(std::cell::Cell::get);
        assert!(
            !previous_armed && !previous_consumed,
            "a previous Pi path write failure is still active"
        );
        FAIL_NEXT_PI_PATH_WRITE.with(|armed| armed.set(true));
        FAIL_NEXT_PI_PATH_WRITE_CONSUMED.with(|consumed| consumed.set(false));
        FailNextPiPathWriteGuard {
            previous_armed,
            previous_consumed,
        }
    }

    /// Whether this thread's next Pi transcript-path write must fail. Every
    /// write site consults this, so an armed
    /// [`Self::fail_next_pi_path_write_for_test`] is consumed by the production
    /// store write and the arming test can prove that write was attempted.
    #[cfg(test)]
    pub(crate) fn pi_path_write_fails_for_test() -> bool {
        FAIL_PI_PATH_WRITES.with(std::cell::Cell::get)
            || FAIL_NEXT_PI_PATH_WRITE.with(|fail| {
                let armed = fail.replace(false);
                if armed {
                    FAIL_NEXT_PI_PATH_WRITE_CONSUMED.with(|consumed| consumed.set(true));
                }
                armed
            })
    }

    #[cfg(test)]
    pub(crate) fn fail_next_pi_path_write_consumed_for_test() -> bool {
        FAIL_NEXT_PI_PATH_WRITE_CONSUMED.with(std::cell::Cell::get)
    }

    /// Whether the host Pi this launch runs takes `--extension`. A declared Pi wrapper is asked
    /// itself, under the wrapper probe's budget; any other launch asks `which pi`, as before.
    fn host_pi_supports_extension_flag(&self, config: &crate::session::config::Config) -> bool {
        match self.declared_pi_wrapper(config) {
            Some(wrapper) => {
                crate::agents::pi_wrapper_supports_extension_flag(&wrapper) == Some(true)
            }
            None => crate::agents::pi_supports_extension_flag(),
        }
    }

    /// The program of a launch the profile declares as Pi (`agent_execution_as.<tool> = "pi"`
    /// plus an `agent_config_dir`) when it is not `which pi`. The caller has already checked the
    /// rest of `NativeExecution::pi_declared_wrapper`: a host launch, no PATH override, and no
    /// Ledger or document runtime.
    fn declared_pi_wrapper(
        &self,
        config: &crate::session::config::Config,
    ) -> Option<std::path::PathBuf> {
        if config
            .session
            .agent_execution_as
            .get(&self.tool)
            .map(String::as_str)
            != Some("pi")
        {
            return None;
        }
        // Only whether a directory is declared matters here, not where `~` points.
        config
            .session
            .agent_config_dir_for(&self.tool, &dirs::home_dir().unwrap_or_default())?;
        let parsed = launch_command::parse_launch_command(&self.get_tool_command())?;
        let program = which::which_in(
            parsed.words.first()?,
            std::env::var_os("PATH"),
            &self.project_path,
        )
        .ok()?;
        (which::which("pi").ok().as_deref() != Some(program.as_path())).then_some(program)
    }

    fn command_defines_path(&self) -> bool {
        launch_command::parse_launch_command(&self.get_tool_command())
            .is_some_and(|parsed| parsed.assignments.iter().any(|(key, _)| key == "PATH"))
    }

    /// A host Pi launch that can carry selectors may pin `--session-id`.
    pub(super) fn pi_session_id_pinnable(&self) -> bool {
        self.is_pi()
            && !self.is_sandboxed()
            && !self.command_defines_path()
            && !launch_command::environment_defines_path(&self.resolved_host_environment())
            && crate::agents::pi_supports_session_id_flag()
    }
}

#[cfg(test)]
thread_local! {
    /// Fails this thread's transcript-path writes while set.
    pub(crate) static FAIL_PI_PATH_WRITES: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static FAIL_NEXT_PI_PATH_WRITE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static FAIL_NEXT_PI_PATH_WRITE_CONSUMED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Whether a Pi transcript file name (`<timestamp>_<id>.jsonl`) carries `sid`.
fn pi_transcript_names(path: &str, sid: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.rsplit_once('_'))
        .and_then(|(_, tail)| tail.strip_suffix(".jsonl"))
        .is_some_and(|uuid| uuid == sid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::instance::test_helpers::*;
    use crate::session::test_support::EnvGuard;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    #[serial_test::serial]
    fn pi_poller_after_reload_uses_only_the_current_launch_publication() {
        let temp = tempfile::tempdir().unwrap();
        let _app = crate::session::test_support::isolate_app_dir_at(temp.path());
        let fixture = crate::session::work_arc::test_support::Fixture::new(temp.path());
        let session: Instance =
            serde_json::from_value(serde_json::to_value(&fixture.session).unwrap()).unwrap();
        assert!(
            session.uses_pi_session_sidecar(),
            "a reloaded launch can find its qualified publication"
        );
        assert!(session.supports_session_poller());
        let launch = &session.active_execution.as_ref().unwrap().launch_id;
        std::fs::remove_file(fixture.hooks.join(format!("session_id.{launch}"))).unwrap();
        std::fs::write(
            fixture.hooks.join("session_id"),
            "stale-legacy-conversation",
        )
        .unwrap();
        std::fs::write(
            fixture.hooks.join("session_id.old-launch"),
            "stale-launch-conversation",
        )
        .unwrap();
        // The launch's Pi capture admits its poller, which reads only that launch's leaf.
        assert!(session.supports_session_poller());
        assert!(
            session.pi_published_conversation(true).is_none(),
            "another launch or legacy leaf cannot be observed"
        );
    }

    #[test]
    #[serial_test::serial]
    fn fresh_launch_clears_every_host_identity_sidecar() {
        let tmp = tempfile::TempDir::new().unwrap();
        let _app = crate::session::test_support::isolate_app_dir_at(&tmp.path().join("app"));
        for tool in ["cursor", "pi"] {
            let mut inst = Instance::new(tool, "/tmp/test");
            inst.tool = tool.to_string();
            inst.detect_as = tool.to_string();
            crate::hooks::write_session_id_via_guard(&inst.id, "stale-sid", None).unwrap();
            assert!(crate::hooks::session_id_sidecar_exists(&inst.id));

            inst.clear_pane_identity_sidecar();
            assert!(
                !crate::hooks::session_id_sidecar_exists(&inst.id),
                "{tool} retained stale pane identity"
            );
        }
    }

    #[test]
    fn clearing_the_conversation_drops_its_transcript_path() {
        let mut inst = tool_instance("pi", "/tmp/pi-clear");
        inst.agent_session_id = Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa".to_string());
        inst.pi_session_path = Some(
            "/store/2026-01-01T00-00-00-000Z_aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa.jsonl"
                .to_string(),
        );
        inst.resume_intent = ResumeIntent::Cleared;

        let (sid, is_existing) = inst.acquire_session_id_with(None, &|_| None);

        assert_eq!(sid, None, "no pin without a mint seam");
        assert!(!is_existing);
        assert_eq!(
            inst.pi_session_path, None,
            "the dropped conversation's transcript must not linger"
        );
    }

    #[test]
    #[serial_test::serial]
    fn an_unresolvable_sandbox_source_fails_closed() {
        let temp = tempfile::tempdir().unwrap();
        let _home = EnvGuard::set(&[("HOME", temp.path())]);

        let mut inst = Instance::new("pi-unresolvable", "/tmp/pi-unresolvable");
        inst.id = "../escape".to_string();
        inst.tool = "pi".to_string();
        inst.sandbox_info = Some(test_sandbox("aoe-pi-unresolvable", None));

        assert_eq!(
            inst.pi_sidecar_source(),
            None,
            "no source is the safe answer"
        );
        assert!(
            !inst.uses_pi_session_sidecar(),
            "a pane with no resolvable source does not publish"
        );
        assert!(
            !inst.supports_session_poller(),
            "and must not poll, which would read the host sidecar"
        );
        assert!(inst.pi_published_conversation(true).is_none());

        let host = tool_instance("pi", "/tmp/pi-unresolvable");
        assert!(matches!(
            host.pi_sidecar_source(),
            Some(SessionSidecarSource::HostHooks(_))
        ));
    }

    #[test]
    #[serial_test::serial]
    fn reloaded_sandbox_session_still_finds_its_sidecar() {
        let temp = tempfile::tempdir().unwrap();
        let _home = crate::session::test_support::isolate_home(temp.path());

        let mut inst = tool_instance("pi", "/tmp/pi-reload");
        inst.sandbox_info = Some(test_sandbox("aoe-pi-reload", None));
        admit_sandbox_fixture(&inst);
        inst.mark_pi_extension_launched_for_test();

        let reloaded: Instance =
            serde_json::from_str(&serde_json::to_string(&inst).unwrap()).unwrap();
        assert!(
            !reloaded.uses_pi_session_sidecar(),
            "nothing published yet, so nothing to find"
        );

        let dir = reloaded
            .pi_sidecar_source()
            .and_then(|s| match s {
                crate::session::instance::SessionSidecarSource::SandboxDir(d) => Some(d),
                _ => None,
            })
            .expect("a sandboxed pane has a bind-backed sidecar");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("session_id"),
            "01a053b6-c470-78de-9d8f-bc00ef05332a\n",
        )
        .unwrap();

        assert!(
            reloaded.uses_pi_session_sidecar(),
            "the published file is what a reloaded session has to go on"
        );
        assert!(
            reloaded.supports_session_poller(),
            "poller repair must stay available after a reload"
        );
        assert_eq!(
            reloaded
                .pi_published_conversation(true)
                .as_ref()
                .map(|observation| observation.sid.as_str()),
            Some("01a053b6-c470-78de-9d8f-bc00ef05332a"),
            "and the final flush must read it"
        );
    }
    #[test]
    #[serial_test::serial]
    fn reloaded_pi_stop_flushes_only_its_scoped_child_transcript() {
        let (_hooks, _base, _hooks_tmp) = crate::hooks::test_support::BaseGuard::ready();
        let home = tempfile::tempdir().unwrap();
        let _app = crate::session::test_support::isolate_app_dir_at(home.path());
        let root = home.path().canonicalize().unwrap();
        let profile = "pi-scoped-stop";
        let sid = "01a053b6-c470-78de-9d8f-bc00ef05332a";
        let launch = "22222222-3333-4333-8444-555555555555";
        let mut inst = tool_instance("pi", root.to_str().unwrap());
        inst.source_profile = profile.into();
        let source = SessionSidecarSource::host_hooks(&inst.id);
        let binding = crate::session::ExecutionBinding {
            agent: "pi".into(),
            stores: vec![root.clone()],
            configuration: Vec::new(),
            cwd: root.clone(),
            cwd_filesystem: "host".into(),
            filesystem: "host".into(),
            exported_default_store: None,
        };
        inst.active_execution = Some(ActiveExecution {
            launch_id: launch.into(),
            binding: binding.clone(),
            capture: Some(CaptureContext::Pi {
                source,
                root: root.clone(),
            }),
            container: None,
        });
        inst.set_agent_conversation(
            Some(sid.into()),
            Some(crate::session::ConversationBinding {
                session_id: sid.into(),
                execution: Some(binding),
                provenance: crate::session::ConversationProvenance::Preallocated,
                transcript_path: None,
            }),
            None,
        );
        let storage = crate::session::storage::Storage::new_unwatched(profile).unwrap();
        storage
            .update(|rows, _| {
                rows.push(inst.clone());
                Ok(())
            })
            .unwrap();
        let reloaded = storage.load().unwrap().remove(0);
        assert!(!reloaded.pi_extension_launched);
        assert!(reloaded.supports_session_poller());
        assert!(reloaded.final_publication_observation().is_none());
        let sidecar = crate::hooks::ensure_instance_dir_path(&inst.id).unwrap();
        crate::hooks::write_session_id_via_guard(&inst.id, sid, Some(launch)).unwrap();
        let id_only = reloaded.final_publication_observation().unwrap();
        assert_eq!(id_only.sid, sid);
        assert!(id_only.transcript_path.is_none());
        let child = root.join(format!("child_{sid}.jsonl"));
        std::fs::write(
            &child,
            format!("{{\"type\":\"session\",\"id\":\"{sid}\"}}\n"),
        )
        .unwrap();
        std::fs::write(
            sidecar.join(format!("session_path.{launch}")),
            child.to_str().unwrap(),
        )
        .unwrap();
        let parent =
            publish_host_pi_transcript(&inst.id, "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa", &root);
        let parent_bytes = std::fs::read(&parent).unwrap();
        reloaded.stop().unwrap();
        let stopped = storage.load().unwrap().remove(0);
        assert_eq!(stopped.status, Status::Stopped);
        assert_eq!(stopped.agent_session_id.as_deref(), Some(sid));
        let observed = stopped.agent_session_binding.unwrap();
        assert_eq!(
            observed.provenance,
            crate::session::ConversationProvenance::Observed
        );
        assert_eq!(observed.transcript_path.as_ref(), Some(&child));
        assert_eq!(stopped.pi_session_path.as_deref(), child.to_str());
        assert_eq!(std::fs::read(parent).unwrap(), parent_bytes);
        assert!(!sidecar.exists());
    }

    #[test]
    #[serial_test::serial]
    #[cfg(unix)]
    fn sandbox_pi_sidecar_reads_are_bounded_and_nonblocking() {
        use nix::sys::stat::Mode;
        use nix::unistd::mkfifo;

        let temp = tempfile::tempdir().unwrap();
        let _home = crate::session::test_support::isolate_home(temp.path());
        let mut inst = tool_instance("pi", "/tmp/pi-bounded");
        inst.sandbox_info = Some(test_sandbox("aoe-pi-bounded", None));
        admit_sandbox_fixture(&inst);
        let SessionSidecarSource::SandboxDir(dir) = inst.pi_sidecar_source().unwrap() else {
            panic!("sandboxed Pi must publish into its config bind");
        };
        std::fs::create_dir_all(&dir).unwrap();
        let sidecar = dir.join("session_id");
        std::fs::write(&sidecar, vec![b'x'; SESSION_SIDECAR_MAX_BYTES + 1]).unwrap();
        assert!(inst.pi_published_conversation(true).is_none());

        std::fs::remove_file(&sidecar).unwrap();
        mkfifo(&sidecar, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
        assert!(inst.pi_published_conversation(true).is_none());
        let poll = crate::session::capture::pi_sidecar_poll_fn(
            inst.id.clone(),
            SessionSidecarSource::SandboxDir(dir.clone()),
            None,
        );
        assert!(poll().is_none());

        std::fs::remove_file(&sidecar).unwrap();
        let root = dir.parent().and_then(std::path::Path::parent).unwrap();
        std::fs::remove_dir_all(root.join("aoe-session")).unwrap();
        let foreign = temp.path().join("foreign-aoe-session");
        std::fs::create_dir_all(foreign.join(&inst.id)).unwrap();
        std::fs::write(
            foreign.join(&inst.id).join("session_id"),
            "99999999-9999-4999-8999-999999999999",
        )
        .unwrap();
        std::os::unix::fs::symlink(&foreign, root.join("aoe-session")).unwrap();
        assert!(
            poll().is_none(),
            "the poller must anchor above the replaceable aoe-session ancestor"
        );
    }

    #[test]
    #[serial_test::serial]
    fn sandboxed_pi_with_its_own_config_dir_uses_its_mounted_sidecar() {
        const STALE_ID: &str = "01a053b6-c470-78de-9d8f-bc00ef05332a";
        let _guard = crate::session::test_support::isolate_app_dir();
        let app_dir = crate::session::get_app_dir().unwrap();

        let sandboxed_pi = |id: &str| {
            let mut inst = Instance::new(id, "/tmp/pi-own-config");
            inst.tool = "pi".to_string();
            inst.sandbox_info = Some(test_sandbox("aoe-pi-own-config", None));
            inst
        };

        let inst = sandboxed_pi("piownconfig01");
        admit_sandbox_fixture(&inst);
        let SessionSidecarSource::SandboxDir(stale_sidecar) = inst.pi_sidecar_source().unwrap()
        else {
            panic!("sandboxed Pi must publish into its config bind");
        };
        std::fs::create_dir_all(&stale_sidecar).unwrap();
        std::fs::write(stale_sidecar.join("session_id"), format!("{STALE_ID}\n")).unwrap();

        std::fs::write(
            app_dir.join("config.toml"),
            r#"[session.agent_config_dir]
pi = "~/.pi-personal"
"#,
        )
        .unwrap();

        let mut declared = sandboxed_pi("piownconfig01");
        set_pi_integration(&declared, "identity");
        admit_sandbox_fixture(&declared);
        let (_, env_prefix) = declared
            .identity_extension_launch()
            .unwrap()
            .expect("declared sandbox config supports the pane extension");
        assert!(env_prefix.contains("AOE_SESSION_ID_FILE=/root/.pi/aoe-session/"));
        declared.mark_pi_extension_launched_for_test();
        assert!(declared.pi_sidecar_source().is_some());
        assert!(declared.uses_pi_session_sidecar());
        assert!(declared.pi_published_conversation(true).is_none());

        let mut cmd = String::from("pi");
        declared
            .apply_session_flags(
                &mut cmd,
                crate::agents::get_agent("pi"),
                None,
                &super::execution::AgentLaunchContext::host(
                    crate::agents::get_agent("pi"),
                    declared
                        .default_selector_agent()
                        .and_then(|agent| declared.host_agent_command(agent, None))
                        .as_ref(),
                ),
                &mut declared.conversation_state(),
            )
            .unwrap();
        assert!(
            !cmd.contains(STALE_ID) && !cmd.contains("--session"),
            "a sidecar from the unmounted default store must not reach the launch line: {cmd:?}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn sandbox_transcript_paths_validate_in_the_host_namespace() {
        let _app = crate::session::test_support::isolate_app_dir();
        let mut inst = tool_instance("pi", "/tmp/pi-ns");
        inst.sandbox_info = Some(test_sandbox("aoe-pi-ns", None));
        admit_sandbox_fixture(&inst);

        let published = "/root/.pi/sessions/--proj--/2026-01-01T00-00-00-000Z_x.jsonl";
        let host = inst
            .pi_host_view_of(published)
            .expect("a container path maps to the sandbox dir");
        let sandbox_root = inst.sandbox_capture_store_dir().unwrap();
        assert!(host.starts_with(&sandbox_root),);
        assert!(host.ends_with("sessions/--proj--/2026-01-01T00-00-00-000Z_x.jsonl"));
        assert_eq!(
            inst.pi_host_view_of("/elsewhere/x.jsonl"),
            None,
            "a path outside the bind cannot be mapped"
        );

        let host_inst = tool_instance("pi", "/tmp/pi-ns");
        assert_eq!(
            host_inst.pi_host_view_of("/home/u/.pi/x.jsonl"),
            Some(std::path::PathBuf::from("/home/u/.pi/x.jsonl"))
        );
    }

    #[test]
    #[serial_test::serial]
    fn pi_only_calls_a_transcript_missing_when_its_store_was_readable() {
        let _guard = crate::session::test_support::isolate_app_dir();
        let id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
        let leaf = format!("2026-01-01T00-00-00-000Z_{id}.jsonl");

        let mut inst = tool_instance("pi", "/tmp/pi-store");
        inst.agent_session_id = Some(id.to_string());
        inst.sandbox_info = Some(test_sandbox("aoe-pi-store", None));
        inst.pi_session_path = Some(format!("/root/.pi/agent/sessions/--proj--/{leaf}"));
        admit_sandbox_fixture(&inst);

        assert!(
            !inst.pi_recorded_transcript_missing(),
            "an uninspectable store is not evidence the conversation is gone"
        );
        assert_eq!(inst.pi_resumable_transcript(), None);

        let store = inst.sandbox_capture_store_dir().expect("bind dir");
        let sessions = store.join("agent").join("sessions").join("--proj--");
        std::fs::create_dir_all(&sessions).unwrap();

        assert!(
            inst.pi_recorded_transcript_missing(),
            "a readable store with no file is the pane's own answer"
        );

        std::fs::write(sessions.join(&leaf), "{}\n").unwrap();
        assert!(!inst.pi_recorded_transcript_missing());
        assert_eq!(
            inst.pi_resumable_transcript(),
            Some(format!("/root/.pi/agent/sessions/--proj--/{leaf}")),
            "the pane resumes its own transcript by the path it published"
        );

        inst.pi_session_path = Some(format!("/home/u/.pi/agent/sessions/--proj--/{leaf}"));
        assert!(!inst.pi_recorded_transcript_missing());
    }

    #[test]
    fn pi_never_calls_a_transcript_missing_on_a_store_it_could_not_ask_about() {
        let temp = tempfile::tempdir().unwrap();
        let id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
        let leaf = format!("2026-01-01T00-00-00-000Z_{id}.jsonl");
        let store = temp.path().join("sessions");

        let mut inst = tool_instance("pi", "/tmp/pi-host-store");
        inst.agent_session_id = Some(id.to_string());
        inst.pi_session_path = Some(store.join(&leaf).to_string_lossy().into_owned());

        assert!(
            !inst.pi_recorded_transcript_missing(),
            "a store directory that is not there says nothing about the conversation"
        );

        std::fs::create_dir_all(&store).unwrap();
        assert!(
            inst.pi_recorded_transcript_missing(),
            "a readable store with no file is the pane's own answer"
        );

        std::fs::write(store.join(&leaf), "{}\n").unwrap();
        assert!(!inst.pi_recorded_transcript_missing());

        let not_a_dir = temp.path().join("occupied");
        std::fs::write(&not_a_dir, "").unwrap();
        inst.pi_session_path = Some(not_a_dir.join(&leaf).to_string_lossy().into_owned());
        assert!(
            !inst.pi_recorded_transcript_missing(),
            "a store path that is not a directory says nothing about the conversation"
        );
        inst.pi_session_path = Some(store.join(&leaf).to_string_lossy().into_owned());

        if !nix::unistd::Uid::effective().is_root() {
            std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o600)).unwrap();
            let denied = !inst.pi_recorded_transcript_missing();
            std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(
                denied,
                "a transcript AoE is not allowed to stat must not read as gone"
            );
        }
    }

    #[test]
    #[serial_test::serial]
    fn pi_launch_drops_the_failing_session_selector_when_the_transcript_is_gone() {
        let (_hooks, _base, _hooks_tmp) = crate::hooks::test_support::BaseGuard::ready();
        let temp = tempfile::tempdir().unwrap();
        let _home = crate::session::test_support::isolate_app_dir_at(temp.path());

        let profile = "pi-missing-transcript";
        let profile_dir = crate::session::get_profile_dir(profile).unwrap();
        std::fs::write(
            profile_dir.join("config.toml"),
            "environment = [\"PATH=/usr/bin\"]\n",
        )
        .unwrap();

        let id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
        let transcript = temp
            .path()
            .join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));

        let mut inst = tool_instance("pi", "/tmp/pi-gone");
        inst.command = "pi".to_string();
        inst.source_profile = profile.to_string();
        inst.agent_session_id = Some(id.to_string());
        inst.pi_session_path = Some(transcript.to_string_lossy().into_owned());

        let mut cmd = "pi".to_string();
        let resumed = inst
            .apply_session_flags(
                &mut cmd,
                crate::agents::get_agent("pi"),
                None,
                &super::execution::AgentLaunchContext::host(
                    crate::agents::get_agent("pi"),
                    inst.default_selector_agent()
                        .and_then(|agent| inst.host_agent_command(agent, None))
                        .as_ref(),
                ),
                &mut inst.conversation_state(),
            )
            .unwrap();
        assert_eq!(cmd, "pi", "no selector may be handed to a doomed resume");
        assert!(!resumed, "nothing was resumed");
        assert_eq!(
            inst.agent_session_id.as_deref(),
            Some(id),
            "acquisition leaves the row's id alone; only the selector is dropped"
        );

        std::fs::write(&transcript, "{}\n").unwrap();
        let mut cmd = "pi".to_string();
        assert!(inst
            .apply_session_flags(
                &mut cmd,
                crate::agents::get_agent("pi"),
                None,
                &super::execution::AgentLaunchContext::host(
                    inst.default_selector_agent(),
                    inst.default_selector_agent()
                        .and_then(|agent| inst.host_agent_command(agent, None))
                        .as_ref()
                ),
                &mut inst.conversation_state()
            )
            .unwrap());
        assert_eq!(cmd, format!("pi --session '{}'", transcript.display()));
    }

    #[test]
    #[serial_test::serial]
    fn an_observed_transcript_path_stays_retryable_until_stored() {
        let home = tempfile::tempdir().unwrap();
        let _home_guard = crate::session::test_support::isolate_app_dir_at(home.path());
        let profile = "pi-path-retry";
        let sid = "01a05234-8889-72e2-a7c9-7ebc27b25b78";
        let mut inst = Instance::new("pipathretry00001", "/tmp/pi-path-retry");
        inst.source_profile = profile.to_string();
        inst.tool = "pi".to_string();
        inst.sandbox_info = Some(test_sandbox("aoe-pi-path-retry", None));
        inst.agent_session_id = Some(sid.to_string());
        let storage = crate::session::storage::Storage::new_unwatched(profile).unwrap();
        let seed = inst.clone();
        storage
            .update(|instances, _| {
                *instances = vec![seed.clone()];
                Ok(())
            })
            .unwrap();
        let stored = |storage: &crate::session::storage::Storage| {
            storage.load().unwrap()[0].pi_session_path.clone()
        };
        let published =
            format!("/root/.pi/agent/sessions/--proj--/2026-01-01T00-00-00-000Z_{sid}.jsonl");
        let observation = crate::session::poller::SessionIdObservation::instance_sidecar(
            sid.to_string(),
            Some(published.clone()),
        );

        // No sidecar exists to re-read: only the observation carries the path.
        let failing_writes = storage.fail_writes_for_test();
        assert!(!inst.persist_pi_transcript_into(&storage, &observation, &published));
        assert_eq!(
            inst.pi_session_path, None,
            "an unstored path must not look current"
        );
        drop(failing_writes);
        assert_eq!(stored(&storage), None);

        assert!(inst.persist_observed_pi_transcript(&observation));
        assert_eq!(stored(&storage), Some(published.clone()));
        assert_eq!(inst.pi_session_path, Some(published));

        let foreign = crate::session::poller::SessionIdObservation::instance_sidecar(
            sid.to_string(),
            Some("/root/.pi/agent/sessions/--proj--/2026-01-01T00-00-00-000Z_other.jsonl".into()),
        );
        let before = stored(&storage);
        assert!(inst.persist_observed_pi_transcript(&foreign));
        assert_eq!(
            stored(&storage),
            before,
            "a path naming another id is not stored"
        );

        inst.pi_session_path = None;
        let moved_on =
            format!("/root/.pi/agent/sessions/--proj--/2026-01-02T00-00-00-000Z_{sid}.jsonl");
        let moved_observation = crate::session::poller::SessionIdObservation::instance_sidecar(
            sid.to_string(),
            Some(moved_on.clone()),
        );
        storage
            .update(|instances, _| {
                instances[0].resume_intent = ResumeIntent::Fork { from: sid.into() };
                Ok(())
            })
            .unwrap();
        assert!(inst.persist_pi_transcript_into(&storage, &moved_observation, &moved_on));
        assert_eq!(
            stored(&storage),
            before,
            "a pending fork cannot change the anchor path"
        );

        storage
            .update(|instances, _| {
                instances[0].agent_session_id = Some("row-moved-on".into());
                Ok(())
            })
            .unwrap();
        assert!(
            inst.persist_pi_transcript_into(&storage, &moved_observation, &moved_on),
            "a row that moved to another id makes the path stale, not pending"
        );
        assert_eq!(
            stored(&storage),
            before,
            "a row that no longer holds the id is not written"
        );
    }

    #[test]
    fn pi_resumes_by_published_path_only_for_its_own_transcript() {
        let temp = tempfile::tempdir().unwrap();
        let id = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
        let other = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";
        let mine = temp
            .path()
            .join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));
        std::fs::write(&mine, "{}\n").unwrap();
        let theirs = temp
            .path()
            .join(format!("2026-01-01T00-00-00-000Z_{other}.jsonl"));
        std::fs::write(&theirs, "{}\n").unwrap();

        let mut inst = tool_instance("pi", "/tmp/pi-path");
        inst.agent_session_id = Some(id.to_string());

        assert_eq!(
            inst.pi_resumable_transcript(),
            None,
            "no path published yet"
        );

        inst.pi_session_path = Some(mine.to_string_lossy().to_string());
        assert_eq!(
            inst.pi_resumable_transcript().as_deref(),
            Some(mine.to_string_lossy().as_ref()),
            "the pane's own transcript resumes by path"
        );

        inst.pi_session_path = Some(theirs.to_string_lossy().to_string());
        assert_eq!(
            inst.pi_resumable_transcript(),
            None,
            "a path for another conversation must not be resumed"
        );

        inst.agent_session_id = Some("aaaaaaaa".to_string());
        inst.pi_session_path = Some(mine.to_string_lossy().to_string());
        assert_eq!(inst.pi_resumable_transcript(), None, "partial pin");
        inst.agent_session_id = Some(id.to_string());

        inst.pi_session_path = Some(
            temp.path()
                .join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl.gone"))
                .to_string_lossy()
                .to_string(),
        );
        assert_eq!(inst.pi_resumable_transcript(), None, "the file must exist");
    }

    #[test]
    fn pi_relaunch_of_an_unwritten_pin_uses_the_creating_flag() {
        let inst = tool_instance("pi", "/tmp/pi-pinned");

        let minted = Some("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
        for (label, pinnable, sid, explicit, expected) in [
            ("minted, pinnable", true, minted, false, false),
            ("minted, old binary", false, minted, true, true),
            ("user-pinned partial", true, Some("aaaaaaaa"), true, true),
            ("user-pinned full uuid", true, minted, true, true),
            ("no id", false, None, false, false),
        ] {
            assert_eq!(
                inst.resume_flag_arm_is_existing(None, sid.is_some(), pinnable, sid, explicit),
                expected,
                "{label}"
            );
        }

        let claude = tool_instance("claude", "/tmp/pi-pinned");
        assert!(claude.resume_flag_arm_is_existing(None, true, true, minted, false));
        assert!(!claude.pi_session_id_pinnable());
    }

    #[test]
    fn pi_extension_env_adds_usage_vars_only_when_enabled() {
        let sidecar = std::path::Path::new("/tmp/aoe-hooks-1/abc/session_id");
        let bin = std::path::Path::new("/opt/aoe");
        let tools = ["ask_user".to_string(), "permission_gate".to_string()];
        let without = pi_extension_env(sidecar, "abc", None, &tools);
        assert!(without.starts_with("AOE_SESSION_ID_FILE="));
        assert!(without.contains("AOE_INSTANCE_ID='abc'"));
        assert!(!without.contains("AOE_USAGE_BIN"));
        let entries = shell_words::split(&without).unwrap();
        for cleared in ["AOE_HOOK_BASE=", "AOE_PI_EXTENSION_PID="] {
            assert!(
                entries.iter().any(|entry| entry == cleared),
                "the host clears an inherited {cleared} so a Pi AoE launched owns the default base: {entries:?}"
            );
        }
        let with = pi_extension_env(sidecar, "abc", Some((bin, "work")), &tools);
        for needle in [
            "AOE_USAGE_BIN='/opt/aoe'",
            "AOE_INSTANCE_ID='abc'",
            "AOE_PROFILE='work'",
            "AOE_PI_WAITING_TOOLS='ask_user,permission_gate'",
        ] {
            assert!(with.contains(needle), "{with}");
        }
        assert!(without.contains("AOE_PI_WAITING_TOOLS='ask_user,permission_gate' "));
    }

    /// The sandbox env names the config mount as the hook base, and only from
    /// the branch whose gates admit the identity publisher at all.
    #[test]
    #[serial_test::serial]
    fn sandboxed_pi_names_its_hook_base_only_through_the_mount_gates() {
        let _guard = crate::session::test_support::isolate_app_dir();
        let app_dir = crate::session::get_app_dir().unwrap();
        std::fs::write(
            app_dir.join("config.toml"),
            "[agents.pi]\nwaiting_tools = [\"permission_gate\", \"bad name\"]\n",
        )
        .unwrap();
        let mut inst = tool_instance("pi", "/tmp/pi-hook-base");
        inst.sandbox_info = Some(test_sandbox("aoe-pi-hook-base", None));
        set_pi_integration(&inst, "identity");
        admit_sandbox_fixture(&inst);
        let (_, env) = inst
            .identity_extension_launch()
            .unwrap()
            .expect("the default sandbox admits the publisher");
        let entries = shell_words::split(&env).unwrap();
        for entry in [
            format!(
                "AOE_SESSION_ID_FILE=/root/.pi/aoe-session/{}/session_id",
                inst.id
            ),
            "AOE_HOOK_BASE=/root/.pi/aoe-session".to_string(),
            "AOE_PI_WAITING_TOOLS=ask_user,permission_gate".to_string(),
            // A Pi this launch starts owns the pane, whatever the env it inherits.
            "AOE_PI_EXTENSION_PID=".to_string(),
        ] {
            assert!(entries.contains(&entry), "{entry} missing from {entries:?}");
        }

        let mut other_home = inst.clone();
        other_home.sandbox_info.as_mut().unwrap().extra_env = Some(vec!["HOME=/home/agent".into()]);
        assert!(
            other_home.identity_extension_launch().is_err(),
            "a non-default container home has no mount to name"
        );
    }

    /// A sandboxed Pi's status and attention come from its config mount, beside
    /// its identity sidecar; every other row keeps the host base.
    #[test]
    #[serial_test::serial]
    fn sandboxed_pi_reads_its_hook_files_from_its_config_mount() {
        let (_hooks, _base, _hooks_tmp) = crate::hooks::test_support::BaseGuard::ready();
        let _app = crate::session::test_support::isolate_app_dir();
        let write_host = |id: &str, status: &str| {
            let dir = crate::hooks::ensure_instance_dir_path(id).unwrap();
            std::fs::write(dir.join("status"), status).unwrap();
        };

        let mut inst = tool_instance("pi", "/tmp/pi-sbx-hook");
        inst.sandbox_info = Some(test_sandbox("aoe-pi-sbx-hook", None));
        admit_sandbox_fixture(&inst);
        let Some(SessionSidecarSource::SandboxDir(dir)) = inst.hook_source() else {
            panic!("a sandboxed Pi reads hook files from its config mount");
        };
        assert_eq!(inst.pi_sidecar_source(), inst.hook_source());
        write_host(&inst.id, "idle");
        assert_eq!(inst.hook_status(), None, "the host base is not this pane's");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("status"), "waiting").unwrap();
        std::fs::write(dir.join("attention"), "Deploy now?").unwrap();
        assert_eq!(inst.hook_status(), Some(Status::Waiting));
        let observed = inst.hook_observation().expect("a sandbox status");
        assert_eq!(observed.status, Status::Waiting);
        assert!(observed.age.is_some());
        assert_eq!(
            inst.hook_attention().map(|a| a.summary),
            Some("Deploy now?".to_string())
        );

        let host = tool_instance("pi", "/tmp/pi-host-hook");
        let mut claude = tool_instance("claude", "/tmp/claude-sbx-hook");
        claude.sandbox_info = Some(test_sandbox("aoe-claude-sbx-hook", None));
        for other in [&host, &claude] {
            assert_eq!(other.hook_source(), None, "{}", other.tool);
            write_host(&other.id, "running");
            assert_eq!(other.hook_status(), Some(Status::Running), "{}", other.tool);
        }
    }

    /// Launch, stop and delete leave a sandboxed Pi no stale status or question.
    /// Stop and delete keep its identity sidecar; launch drops that as before.
    #[test]
    #[serial_test::serial]
    fn sandboxed_pi_hook_files_are_cleared_at_launch_stop_and_delete() {
        let (_hooks, _base, _hooks_tmp) = crate::hooks::test_support::BaseGuard::ready();
        let _app = crate::session::test_support::isolate_app_dir();
        let mut inst = tool_instance("pi", "/tmp/pi-sbx-clear");
        inst.sandbox_info = Some(test_sandbox("aoe-pi-sbx-clear", None));
        admit_sandbox_fixture(&inst);
        let Some(SessionSidecarSource::SandboxDir(dir)) = inst.hook_source() else {
            panic!("a sandboxed Pi has its hook files in its config mount");
        };
        let seed = || {
            std::fs::create_dir_all(&dir).unwrap();
            for (name, value) in [
                ("status", "waiting"),
                ("attention", "Deploy now?"),
                ("session_id", "sess\n"),
            ] {
                std::fs::write(dir.join(name), value).unwrap();
            }
        };
        let left = || {
            let mut names: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };

        seed();
        inst.clear_sandbox_hook_status();
        assert_eq!(left(), ["session_id"], "stop and delete keep the identity");

        seed();
        inst.clear_pane_identity_sidecar();
        assert!(
            left().is_empty(),
            "launch clears status, attention and identity"
        );

        let host = tool_instance("pi", "/tmp/pi-host-clear");
        let host_dir = crate::hooks::ensure_instance_dir_path(&host.id).unwrap();
        std::fs::write(host_dir.join("status"), "running").unwrap();
        host.clear_sandbox_hook_status();
        assert_eq!(
            host.hook_status(),
            Some(Status::Running),
            "the host base is cleanup_hook_status_dir's"
        );
    }

    /// A declared Pi wrapper is asked itself whether it takes `--extension`, under the wrapper
    /// probe's 30 s budget, so a cold launcher slower than the 5 s `which pi` budget still gets
    /// the identity extension. Any other launch keeps asking `which pi`.
    #[test]
    #[serial_test::serial]
    fn a_declared_pi_wrapper_decides_its_own_identity_extension() {
        const PROFILE: &str = "pi-declared-wrapper-identity";
        let home = tempfile::tempdir().unwrap();
        let _app = crate::session::test_support::isolate_app_dir_at(home.path());
        let _env = EnvGuard::unset(&["PI_CODING_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"]);
        // `which pi` does not take `--extension`, so a wrapper that gets it was asked itself.
        let _pi = crate::session::test_support::install_login_shell_path_command(
            home.path(),
            "pi",
            "#!/bin/sh\nprintf '%s\\n' '--session-id --session'\n",
        );
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let write_wrapper = |name: &str, script: &str| {
            let wrapper = home.path().join("wrappers").join(name);
            std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
            std::fs::write(&wrapper, script).unwrap();
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
            wrapper
        };
        let instance = |command: &str| {
            let mut inst = tool_instance("pi", project.to_str().unwrap());
            inst.source_profile = PROFILE.into();
            inst.command = command.into();
            inst
        };
        declare_execution_aliases(PROFILE, &[("pi", "pi")], home.path());

        // Slower than the 5 s first budget `which pi` gets, well inside the wrapper's 30 s.
        crate::agents::forget_agent_help_for_test();
        let slow = write_wrapper(
            "pi-slow",
            "#!/bin/sh\nsleep 7\nprintf '%s\\n' '--extension --session-id --fork'\n",
        );
        let mut inst = instance(slow.to_str().unwrap());
        let started = std::time::Instant::now();
        let (flag, env) = inst
            .identity_extension_launch()
            .unwrap()
            .expect("a slow declared wrapper that lists --extension gets the extension");
        assert!(
            started.elapsed() >= std::time::Duration::from_secs(7),
            "the wrapper itself was probed"
        );
        assert!(flag.contains("pi-aoe-session-id.js"), "{flag}");
        assert!(env.contains("AOE_SESSION_ID_FILE="), "{env}");
        // The launch line carries it, so the row is eligible for a session-id poller.
        let command = inst
            .build_host_command(
                crate::agents::get_agent("pi"),
                None,
                &mut inst.conversation_state(),
            )
            .unwrap()
            .command
            .unwrap();
        assert!(command.contains("pi-aoe-session-id.js"), "{command}");
        assert!(inst.pi_extension_launched);

        // A wrapper whose help lacks the flag gets none, though nothing else changed.
        crate::agents::forget_agent_help_for_test();
        let old = write_wrapper("pi-old", "#!/bin/sh\nprintf '%s\\n' '--session-id'\n");
        assert!(instance(old.to_str().unwrap())
            .identity_extension_launch()
            .unwrap()
            .is_none());

        // A wrapper whose `--help` fails is treated as not answering: no extension.
        crate::agents::forget_agent_help_for_test();
        let broken = write_wrapper("pi-broken", "#!/bin/sh\nexit 3\n");
        assert!(instance(broken.to_str().unwrap())
            .identity_extension_launch()
            .unwrap()
            .is_none());

        // Without `agent_config_dir` the wrapper is not declared, so `which pi` still decides,
        // and it does not list --extension.
        crate::agents::forget_agent_help_for_test();
        let path =
            crate::session::config::profile_config::get_profile_config_path(PROFILE).unwrap();
        std::fs::write(&path, "[session.agent_execution_as]\npi = \"pi\"\n").unwrap();
        let fast = write_wrapper(
            "pi-fast",
            "#!/bin/sh\nprintf '%s\\n' '--extension --session-id'\n",
        );
        assert!(instance(fast.to_str().unwrap())
            .identity_extension_launch()
            .unwrap()
            .is_none());

        // A plain `pi` session keeps asking `which pi`, here one that lists --extension.
        crate::agents::forget_agent_help_for_test();
        std::fs::write(&path, "").unwrap();
        std::fs::write(
            home.path().join("bin/pi"),
            "#!/bin/sh\nprintf '%s\\n' '--session-id --session --extension'\n",
        )
        .unwrap();
        assert!(instance("pi")
            .identity_extension_launch()
            .unwrap()
            .is_some());
        crate::agents::forget_agent_help_for_test();
    }
}
