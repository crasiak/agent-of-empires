//! Agent-pane identity and fail-closed legacy selection.

use anyhow::{Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};

use super::{Session, SessionKind, TmuxCommandDeadline};

pub(super) const OPTION: &str = "@aoe_agent_pane";
pub(super) const ENDED_OPTION: &str = "@aoe_ended_pane";
const REASON_OPTION: &str = "@aoe_agent_pane_reason";
pub(super) const SNAPSHOT_FORMAT: &str = "#{session_id}\t#{pane_id}\t#{pane_pid}\t#{pane_dead}\t#{pane_current_command}\t#{@aoe_agent_pane}\t#{@aoe_kind}\t#{window_id}";

/// Unknown classifications stay conservative without becoming a cached agent verdict.
#[derive(Default)]
pub struct PreviewClassification {
    guarded: Option<bool>,
    attempted: Option<std::time::Instant>,
}

impl PreviewClassification {
    pub fn guarded(&self) -> bool {
        self.guarded.unwrap_or(true)
    }

    pub fn retry_due(&self, now: std::time::Instant, refresh_ms: u64) -> bool {
        self.guarded.is_none()
            && self.attempted.is_none_or(|at| {
                now.saturating_duration_since(at)
                    >= std::time::Duration::from_millis(
                        refresh_ms.max(super::GUARDED_PREVIEW_INTERVAL_MS),
                    )
            })
    }

    pub fn observe(&mut self, now: std::time::Instant, result: Option<bool>) {
        self.attempted = Some(now);
        self.guarded = result;
    }
}

#[derive(Debug, Clone)]
pub(super) struct AdoptionHint {
    pub tool: String,
    pub process: Option<(u32, crate::process::ProcessBirthIdentity)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    pub server: crate::session::TmuxServerIdentity,
    pub session_id: String,
    pub pane_id: String,
    pub pid: u32,
    pub birth: crate::process::ProcessBirthIdentity,
    nonce: uuid::Uuid,
}

impl Identity {
    pub(super) fn decode(encoded: &str) -> Result<Self> {
        anyhow::ensure!(encoded.len() <= 4096, "invalid agent-pane binding");
        let identity: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?)?;
        anyhow::ensure!(
            identity
                .session_id
                .strip_prefix('$')
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                && crate::session::launch_identity::valid_pane_id(&identity.pane_id)
                && identity.pid > 1
                && identity.server.pid > 1,
            "invalid agent-pane binding"
        );
        Ok(identity)
    }

    fn encode(&self) -> Result<String> {
        Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?))
    }

    fn capture(pane: &Candidate, deadline: &TmuxCommandDeadline) -> Result<Self> {
        let (socket, pid) = super::configured_tmux_server_identity(deadline)?
            .ok_or_else(|| binding_error("original tmux server is absent"))?;
        let birth = crate::process::process_birth_identity(pid)?
            .ok_or_else(|| binding_error("original tmux server birth is unavailable"))?;
        let identity = Self {
            server: crate::session::TmuxServerIdentity { socket, pid, birth },
            session_id: pane.session_id.clone(),
            pane_id: pane.pane_id.clone(),
            pid: pane.pid,
            birth: crate::process::process_birth_identity(pane.pid)?
                .ok_or_else(|| binding_error("pane process birth is unavailable"))?,
            nonce: uuid::Uuid::new_v4(),
        };
        identity.check_births()?;
        Ok(identity)
    }

    fn check_births(&self) -> Result<()> {
        if !(crate::process::process_birth_is_live(self.server.pid, &self.server.birth)?
            && crate::process::process_birth_is_live(self.pid, &self.birth)?)
        {
            return Err(binding_error("pane or tmux server process was replaced"));
        }
        Ok(())
    }

    fn condition(&self, encoded: Option<&str>) -> String {
        self.condition_at(OPTION, encoded, false)
    }

    fn condition_at(&self, option: &str, encoded: Option<&str>, dead: bool) -> String {
        let mut fields = vec![
            ("pid", self.server.pid.to_string()),
            ("socket_path", self.server.socket.clone()),
            ("session_id", self.session_id.clone()),
            ("pane_id", self.pane_id.clone()),
            ("pane_pid", self.pid.to_string()),
            ("pane_dead", if dead { "1" } else { "0" }.into()),
        ];
        if let Some(encoded) = encoded {
            fields.push((option, encoded.into()));
        }
        fields
            .into_iter()
            .fold("1".into(), |condition, (field, value)| {
                let value = Session::tmux_format_literal(&value);
                format!("#{{&&:{condition},#{{==:#{{{field}}},{value}}}}}")
            })
    }
}

pub(super) struct Target {
    pub identity: Identity,
    window_id: String,
    encoded: Option<String>,
    name: String,
    vt_revoked: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("{0}")]
    Binding(String),
    #[error("{0}")]
    Request(String),
    #[error("Cannot bind agent pane for session '{session}': {reason}; restart the session to record its agent-pane binding")]
    Legacy {
        session: String,
        reason: &'static str,
    },
}

fn binding_error(reason: impl Into<String>) -> anyhow::Error {
    Refusal::Binding(reason.into()).into()
}

fn observed_refusal(error: &anyhow::Error) -> bool {
    error.is::<Refusal>()
        || error.is::<GuardedEffectRefused>()
        || error.is::<OriginalPaneNotRunning>()
}

#[derive(Debug, thiserror::Error)]
#[error("Pane unavailable for session '{name}': {reason}{remedy}")]
struct Unavailable {
    name: String,
    reason: String,
    agent: bool,
    remedy: &'static str,
}

fn unavailable(name: &str, reason: impl std::fmt::Display, agent: bool) -> anyhow::Error {
    unavailable_with_cause(name, Refusal::Request(reason.to_string()).into(), agent)
}

#[derive(Debug, thiserror::Error)]
#[error("Pane operation unavailable for session '{name}'")]
struct OperationUnavailable {
    name: String,
    agent: bool,
}

pub fn is_agent_unavailable(error: &anyhow::Error) -> bool {
    is_refusal(error)
        || error
            .downcast_ref::<OperationUnavailable>()
            .is_some_and(|error| error.agent)
}

fn unavailable_with_cause(name: &str, error: anyhow::Error, agent: bool) -> anyhow::Error {
    if !observed_refusal(&error) {
        return error.context(OperationUnavailable {
            name: name.into(),
            agent,
        });
    }
    let remedy = if agent
        && (matches!(error.downcast_ref::<Refusal>(), Some(Refusal::Binding(_)))
            || error.is::<OriginalPaneNotRunning>())
    {
        "; restart the session to record its agent-pane binding"
    } else {
        ""
    };
    let reason = format!("{error:#}");
    error.context(Unavailable {
        name: name.into(),
        reason,
        agent,
        remedy,
    })
}

#[derive(Debug, thiserror::Error)]
#[error("stored agent-pane tuple is stale: the original pane is absent or dead")]
struct OriginalPaneNotRunning;

pub fn is_not_running(error: &anyhow::Error) -> bool {
    error.is::<OriginalPaneNotRunning>()
}

fn original_server_matches(identity: &Identity, deadline: &TmuxCommandDeadline) -> Result<bool> {
    Ok(
        super::configured_tmux_server_identity(deadline)?.is_some_and(|(socket, pid)| {
            socket == identity.server.socket && pid == identity.server.pid
        }) && crate::process::process_birth_is_live(identity.server.pid, &identity.server.birth)?,
    )
}

fn original_pane_is_not_running(
    identity: &Identity,
    deadline: &TmuxCommandDeadline,
) -> Result<bool> {
    if !original_server_matches(identity, deadline)? {
        return Ok(false);
    }
    let output = deadline.run(
        super::tmux_query_command_for_socket(&identity.server.socket).args([
            "list-panes",
            "-a",
            "-F",
            "#{pid}\t#{socket_path}\t#{pane_id}\t#{pane_pid}\t#{pane_dead}",
        ]),
    )?;
    anyhow::ensure!(
        output.status.success() && output.stderr.is_empty(),
        "cannot inspect original pane presence"
    );
    let text = std::str::from_utf8(&output.stdout)?;
    let mut found = false;
    let mut dead = true;
    for line in text.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        anyhow::ensure!(
            fields.len() == 5
                && fields[0].parse::<u32>()? == identity.server.pid
                && fields[1] == identity.server.socket
                && matches!(fields[4], "0" | "1"),
            "original pane inventory changed server"
        );
        if fields[2] == identity.pane_id {
            found = true;
            dead &= fields[3].parse::<u32>()? == identity.pid && fields[4] == "1";
        }
    }
    Ok((!found || dead) && original_server_matches(identity, deadline)?)
}

/// Reconcile an Error explanation from fresh dead-pane metadata, never live evidence.
pub(super) fn confirms_retained_dead_pane(
    name: &str,
    metadata: &super::PaneMetadata,
    deadline: &TmuxCommandDeadline,
) -> Result<bool> {
    if !metadata.pane_dead {
        return Ok(false);
    }
    let output = snapshot_output(name, OPTION, deadline)?;
    anyhow::ensure!(
        output.stderr.is_empty(),
        "cannot inspect retained dead pane"
    );
    let (panes, encoded) = parse_diagnostic_snapshot(&String::from_utf8_lossy(&output.stdout))?;
    if encoded.is_empty() {
        return Ok(false);
    }
    let identity = Identity::decode(&encoded)?;
    if metadata
        .server
        .as_deref()
        .is_some_and(|server| server != &identity.server)
        || metadata.session_id != identity.session_id
        || metadata.pane_id != identity.pane_id
        || metadata.pane_pid.is_some_and(|pid| pid != identity.pid)
        || !original_server_matches(&identity, deadline)?
    {
        return Ok(false);
    }
    Ok(panes.iter().any(|pane| {
        pane.dead
            && pane.session_id == identity.session_id
            && pane.pane_id == identity.pane_id
            && pane.reported_pid == metadata.pane_pid
            && pane.reported_pid.is_none_or(|pid| pid == identity.pid)
    }) && original_server_matches(&identity, deadline)?)
}

/// Status metadata for an original agent pane that tmux retains dead, built only from the binding
/// AoE recorded while the pane was alive. `None` when the binding names no dead pane in this session
/// on its original server. This is never a live target: callers still confirm it with
/// [`confirms_retained_dead_pane`] and must not read the pane's output as live evidence.
pub(super) fn retained_dead_metadata(
    name: &str,
    deadline: &TmuxCommandDeadline,
) -> Result<Option<super::PaneMetadata>> {
    let output = snapshot_output(name, OPTION, deadline)?;
    anyhow::ensure!(
        output.stderr.is_empty(),
        "cannot inspect retained dead pane"
    );
    let (panes, encoded) = parse_diagnostic_snapshot(&String::from_utf8_lossy(&output.stdout))?;
    if encoded.is_empty() {
        return Ok(None);
    }
    let identity = Identity::decode(&encoded)?;
    let Some(pane) = panes.iter().find(|pane| {
        pane.dead
            && pane.session_id == identity.session_id
            && pane.pane_id == identity.pane_id
            && pane.reported_pid.is_none_or(|pid| pid == identity.pid)
    }) else {
        return Ok(None);
    };
    if !original_server_matches(&identity, deadline)? {
        return Ok(None);
    }
    Ok(Some(super::PaneMetadata {
        launch_report: None,
        server: Some(std::sync::Arc::new(identity.server.clone())),
        session_id: identity.session_id,
        pane_id: identity.pane_id,
        session_kind: None,
        tool_owner: super::ToolPaneOwner::Unmarked,
        pane_dead: true,
        pane_current_command: None,
        pane_start_command_is_protected: false,
        pane_pid: pane.reported_pid,
        first_window: false,
        pane_title: None,
        window_activity: None,
        window_size: None,
    }))
}

pub fn is_refusal(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<Unavailable>()
        .is_some_and(|error| error.agent)
}

impl Target {
    pub(super) fn track_vt_failures(
        &mut self,
        revoked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        self.vt_revoked = Some(revoked);
    }

    pub(super) fn record_vt_failure(&self) {
        if let Some(revoked) = &self.vt_revoked {
            revoked.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub(super) fn vt_revoked(&self) -> bool {
        self.vt_revoked
            .as_ref()
            .is_some_and(|revoked| revoked.load(std::sync::atomic::Ordering::Acquire))
    }

    // Observe failures without suppressing guarded cleanup on this retained target.
    fn observe_vt_result<T>(&self, result: Result<T>) -> Result<T> {
        if result.is_err() {
            self.record_vt_failure();
        }
        result
    }

    pub fn is_bound_agent(&self) -> bool {
        self.encoded.is_some()
    }

    pub fn refusal(&self, reason: impl std::fmt::Display) -> anyhow::Error {
        unavailable(&self.name, reason, self.is_bound_agent())
    }

    pub fn preview_targets(&self, deadline: &TmuxCommandDeadline) -> Result<Vec<Self>> {
        let query = [
            "display-message",
            "-p",
            "-t",
            &self.identity.pane_id,
            "-F",
            "#{window_id}",
        ]
        .map(str::to_owned)
        .to_vec();
        let observed = self.run(&[query], deadline)?;
        let window = String::from_utf8(observed.stdout)?.trim().to_owned();
        anyhow::ensure!(
            window
                .strip_prefix('@')
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit())),
            "invalid bound window identity"
        );
        let args = ["list-panes", "-t", &window, "-F", SNAPSHOT_FORMAT]
            .map(str::to_owned)
            .to_vec();
        let condition = format!("#{{==:#{{window_id}},{window}}}");
        let output = self.run_if(&[args], &condition, deadline)?;
        let (panes, _, _) = parse_snapshot(&String::from_utf8_lossy(&output.stdout))?;
        panes
            .into_iter()
            .map(|pane| {
                anyhow::ensure!(
                    pane.session_id == self.identity.session_id,
                    "preview pane left the agent session"
                );
                Ok(Self {
                    identity: Identity::capture(&pane, deadline)?,
                    window_id: pane.window_id,
                    encoded: self.encoded.clone(),
                    name: self.name.clone(),
                    vt_revoked: None,
                })
            })
            .collect()
    }

    /// Each effect gets its own server-side guard, including the final acknowledgement.
    pub fn run(
        &self,
        commands: &[Vec<String>],
        deadline: &TmuxCommandDeadline,
    ) -> Result<std::process::Output> {
        self.run_if(commands, "1", deadline)
    }

    pub fn run_if(
        &self,
        commands: &[Vec<String>],
        additional: &str,
        deadline: &TmuxCommandDeadline,
    ) -> Result<std::process::Output> {
        self.observe_vt_result(self.run_if_inner(commands, additional, deadline, false))
    }

    pub(super) fn verify_if(&self, condition: &str, deadline: &TmuxCommandDeadline) -> Result<()> {
        self.run_if(&[], condition, deadline)?;
        self.observe_vt_result(
            self.identity
                .check_births()
                .map_err(|error| unavailable_with_cause(&self.name, error, self.is_bound_agent())),
        )
    }

    pub fn submit_enter(&self, deadline: &TmuxCommandDeadline) -> Result<()> {
        let command = vec![
            "send-keys".into(),
            "-t".into(),
            self.identity.pane_id.clone(),
            "Enter".into(),
        ];
        self.run_if_inner(&[command], "1", deadline, true)
            .map(|_| ())
            .map_err(|error| submission_error(&self.identity.pane_id, error))
    }

    fn run_if_inner(
        &self,
        commands: &[Vec<String>],
        additional: &str,
        deadline: &TmuxCommandDeadline,
        submission: bool,
    ) -> Result<std::process::Output> {
        self.identity
            .check_births()
            .map_err(|error| unavailable_with_cause(&self.name, error, self.is_bound_agent()))?;
        let (scoped, condition, commands) = self.prepare_commands(commands, additional);
        let membership = format!("#{{==:#{{W:#{{P:#{{?{condition},1,}}}}}},1}}");
        let refusal_scope =
            submission.then_some((self.identity.session_id.as_str(), membership.as_str()));
        run_guarded(
            None,
            &scoped,
            &condition,
            &commands,
            deadline,
            refusal_scope,
        )
        .map_err(|mut error| {
            if self.is_bound_agent()
                && !observed_refusal(&error)
                && !error.is::<std::io::Error>()
                && !deadline.remaining().is_zero()
            {
                if let Ok(Some(refusal)) = self.observed_change(deadline) {
                    error = error.context(refusal);
                }
            }
            unavailable_with_cause(&self.name, error, self.is_bound_agent())
        })
    }

    // A follow-up observation classifies a failed operation, never whether its effect ran.
    fn observed_change(&self, deadline: &TmuxCommandDeadline) -> Result<Option<Refusal>> {
        if !original_server_matches(&self.identity, deadline)?
            || !crate::process::process_birth_is_live(self.identity.pid, &self.identity.birth)?
        {
            return Ok(Some(Refusal::Binding(
                "original pane or tmux server is no longer live".into(),
            )));
        }
        let (panes, encoded, _) = match snapshot(&self.name, deadline) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return match error.downcast::<Refusal>() {
                    Ok(refusal) => Ok(Some(refusal)),
                    Err(error) => Err(error),
                }
            }
        };
        let pane = panes.iter().find(|pane| {
            pane.session_id == self.identity.session_id
                && pane.pane_id == self.identity.pane_id
                && pane.pid == self.identity.pid
                && !pane.dead
        });
        let changed = if Some(encoded.as_str()) != self.encoded.as_deref() || pane.is_none() {
            Some(Refusal::Binding(
                "stored agent-pane tuple no longer matches this session".into(),
            ))
        } else if pane.is_some_and(|pane| pane.window_id != self.window_id) {
            Some(Refusal::Request(
                "checked pane left the operation's window".into(),
            ))
        } else {
            None
        };
        if !original_server_matches(&self.identity, deadline)? {
            return Ok(Some(Refusal::Binding(
                "original tmux server changed".into(),
            )));
        }
        Ok(changed)
    }

    fn prepare_commands(
        &self,
        commands: &[Vec<String>],
        additional: &str,
    ) -> (String, String, Vec<Vec<String>>) {
        let binding = self.identity.condition(self.encoded.as_deref());
        let window = Session::tmux_format_literal(&self.window_id);
        let condition =
            format!("#{{&&:{binding},#{{&&:#{{==:#{{window_id}},{window}}},{additional}}}}}");
        let scoped = format!(
            "{}:{}.{}",
            self.identity.session_id, self.window_id, self.identity.pane_id
        );
        let commands = commands
            .iter()
            .map(|command| {
                let mut command = command.clone();
                for index in 1..command.len() {
                    if command[index - 1] == "-t" && command[index] == self.identity.pane_id {
                        command[index] = scoped.clone();
                    }
                }
                command
            })
            .collect::<Vec<_>>();
        (scoped, condition, commands)
    }

    pub(super) fn command_batches<'a>(
        &self,
        commands: &'a [Vec<String>],
    ) -> Result<Vec<&'a [Vec<String>]>> {
        let mut batches = Vec::new();
        let mut start = 0;
        while start < commands.len() {
            let mut end = start;
            while end < commands.len() {
                let (scoped, condition, prepared) =
                    self.prepare_commands(&commands[start..=end], "1");
                let command = guarded_command(None, &scoped, &condition, &prepared, None).0;
                if packed_argv_len(&command) > TMUX_COMMAND_ARGV_BUDGET {
                    break;
                }
                end += 1;
            }
            anyhow::ensure!(
                end > start,
                "guarded tmux command exceeds client-message size budget"
            );
            batches.push(&commands[start..end]);
            start = end;
        }
        Ok(batches)
    }

    pub(super) fn raw_byte_batch_capacity(&self) -> Result<usize> {
        let mut raw = vec![
            "send-keys".into(),
            "-t".into(),
            self.identity.pane_id.clone(),
            "-H".into(),
        ];
        let size = |command: &[String]| {
            let (scoped, condition, commands) = self.prepare_commands(&[command.to_vec()], "1");
            packed_argv_len(&guarded_command(None, &scoped, &condition, &commands, None).0)
        };
        let fixed = size(&raw);
        raw.push("00".into());
        let per_byte = size(&raw) - fixed;
        let capacity = TMUX_COMMAND_ARGV_BUDGET.saturating_sub(fixed) / per_byte;
        anyhow::ensure!(
            capacity > 0,
            "agent-pane guard exceeds tmux command size budget"
        );
        Ok(capacity)
    }
}

// Leave room for tmux's message header below its 16 KiB client-message limit.
const TMUX_COMMAND_ARGV_BUDGET: usize = 16 * 1024 - 256;

fn packed_argv_len(command: &std::process::Command) -> usize {
    command
        .get_args()
        .map(|arg| arg.as_encoded_bytes().len() + 1)
        .sum()
}

fn command_arg(value: &str) -> String {
    // Escape the command parser, not the effect's later format expansion.
    let mut quoted = String::from("\"");
    for ch in value.chars() {
        if matches!(ch, '\\' | '"' | '$') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

#[derive(Debug, thiserror::Error)]
#[error("guarded effect {effect} was refused")]
struct GuardedEffectRefused {
    effect: usize,
}

fn submission_error(pane: &str, error: anyhow::Error) -> anyhow::Error {
    if error
        .downcast_ref::<GuardedEffectRefused>()
        .is_some_and(|refusal| refusal.effect == 0)
    {
        error.context(format!(
            "Checked pane {pane} changed before Enter; AoE did not submit the message"
        ))
    } else {
        error.context(format!(
            "Enter outcome for checked pane {pane} is unconfirmed"
        ))
    }
}

fn validate_guarded_reply(
    success: bool,
    stderr_empty: bool,
    text: &str,
    refused: &str,
    complete: &str,
    effects: usize,
) -> Result<()> {
    for effect in 0..=effects {
        if text
            .lines()
            .any(|line| line == format!("{refused}:{effect}"))
        {
            return Err(GuardedEffectRefused { effect }.into());
        }
    }
    anyhow::ensure!(
        success && stderr_empty && !text.contains(refused) && text.ends_with(complete),
        "tmux effect failed or its acknowledgement is unconfirmed"
    );
    Ok(())
}

fn guarded_command(
    socket: Option<&str>,
    pane: &str,
    condition: &str,
    commands: &[Vec<String>],
    refusal_scope: Option<(&str, &str)>,
) -> (std::process::Command, String, String) {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let refused = format!("{nonce}:refused");
    let complete = format!("{nonce}:complete\n");
    let mut command = socket.map_or_else(
        super::tmux_query_command,
        super::tmux_query_command_for_socket,
    );
    for (index, effect) in commands
        .iter()
        .cloned()
        .chain(std::iter::once(vec![
            "display-message".into(),
            "-p".into(),
            complete.trim_end().into(),
        ]))
        .enumerate()
    {
        if index > 0 {
            command.arg(";");
        }
        let effect = effect
            .iter()
            .map(|arg| command_arg(arg))
            .collect::<Vec<_>>()
            .join(" ");
        let refusal = format!(
            "display-message -p {}",
            command_arg(&format!("{refused}:{index}"))
        );
        if let Some((session, membership)) = refusal_scope {
            let guarded = format!(
                "if-shell -t {} -F {} {} {}",
                command_arg(pane),
                command_arg(condition),
                command_arg(&effect),
                command_arg(&refusal)
            );
            command.args([
                "if-shell", "-t", session, "-F", membership, &guarded, &refusal,
            ]);
        } else {
            command.args(["if-shell", "-t", pane, "-F", condition, &effect, &refusal]);
        }
    }
    (command, refused, complete)
}

fn run_guarded(
    socket: Option<&str>,
    pane: &str,
    condition: &str,
    commands: &[Vec<String>],
    deadline: &TmuxCommandDeadline,
    refusal_scope: Option<(&str, &str)>,
) -> Result<std::process::Output> {
    let (mut command, refused, complete) =
        guarded_command(socket, pane, condition, commands, refusal_scope);
    anyhow::ensure!(
        packed_argv_len(&command) <= TMUX_COMMAND_ARGV_BUDGET,
        "guarded tmux command exceeds client-message size budget"
    );
    let mut output = deadline.run(&mut command)?;
    let text = String::from_utf8_lossy(&output.stdout);
    validate_guarded_reply(
        output.status.success(),
        output.stderr.is_empty(),
        &text,
        &refused,
        &complete,
        commands.len(),
    )?;
    output.stdout.truncate(output.stdout.len() - complete.len());
    Ok(output)
}

struct DiagnosticPane {
    session_id: String,
    pane_id: String,
    window_id: String,
    reported_pid: Option<u32>,
    dead: bool,
}

fn parse_diagnostic_snapshot(output: &str) -> Result<(Vec<DiagnosticPane>, String)> {
    let mut panes = Vec::new();
    let mut state = None;
    for line in output.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        anyhow::ensure!(fields.len() == 8, "invalid diagnostic pane snapshot");
        let current = (fields[5].to_owned(), fields[6].to_owned());
        anyhow::ensure!(
            state.as_ref().is_none_or(|old| old == &current),
            "inconsistent diagnostic binding snapshot"
        );
        state = Some(current);
        anyhow::ensure!(
            crate::session::launch_identity::valid_pane_id(fields[1])
                && matches!(fields[3], "0" | "1")
                && fields[7]
                    .strip_prefix('@')
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit())),
            "invalid diagnostic pane identity"
        );
        let dead = fields[3] == "1";
        let reported_pid = if dead && fields[2].is_empty() {
            None
        } else {
            Some(fields[2].parse()?)
        };
        panes.push(DiagnosticPane {
            session_id: fields[0].into(),
            pane_id: fields[1].into(),
            window_id: fields[7].into(),
            reported_pid,
            dead,
        });
    }
    let (encoded, _) = state.ok_or_else(|| binding_error("no diagnostic session panes"))?;
    Ok((panes, encoded))
}

fn ended_condition(identity: &Identity, option: &str, encoded: &str) -> Result<String> {
    anyhow::ensure!(
        Identity::decode(encoded)? == *identity,
        "diagnostic record does not match the retained identity"
    );
    let mut condition = "1".to_owned();
    for (field, value) in [
        ("pid", identity.server.pid.to_string()),
        ("socket_path", identity.server.socket.clone()),
        ("session_id", identity.session_id.clone()),
        ("pane_id", identity.pane_id.clone()),
        ("pane_dead", "1".into()),
        (option, encoded.into()),
    ] {
        let value = Session::tmux_format_literal(&value);
        condition = format!("#{{&&:{condition},#{{==:#{{{field}}},{value}}}}}");
    }
    let pid = Session::tmux_format_literal(&identity.pid.to_string());
    Ok(format!(
        "#{{&&:{condition},#{{||:#{{==:#{{pane_pid}},}},#{{==:#{{pane_pid}},{pid}}}}}}}"
    ))
}

/// Frozen diagnostic authority, never a live target or an adoption hint.
pub(crate) struct EndedPaneReceipt {
    identity: Identity,
    encoded: String,
    option: &'static str,
    window_id: String,
    name: String,
}

impl EndedPaneReceipt {
    /// Diagnostic text only. It must not be used to decide status, readiness or input.
    pub(crate) fn capture_diagnostic(&self, lines: usize) -> Result<String> {
        let check_server = || -> Result<()> {
            anyhow::ensure!(
                crate::process::process_birth_is_live(
                    self.identity.server.pid,
                    &self.identity.server.birth
                )?,
                "original diagnostic server was replaced"
            );
            Ok(())
        };
        check_server()?;
        let scoped = format!(
            "{}:{}.{}",
            self.identity.session_id, self.window_id, self.identity.pane_id
        );
        let window = Session::tmux_format_literal(&self.window_id);
        let binding = ended_condition(&self.identity, self.option, &self.encoded)?;
        let condition = format!("#{{&&:{binding},#{{==:#{{window_id}},{window}}}}}");
        let capture = [
            "capture-pane",
            "-p",
            "-e",
            "-t",
            &scoped,
            "-S",
            &format!("-{lines}"),
        ]
        .map(str::to_owned)
        .to_vec();
        // On tmux 3.8 this proves the retained record, not the last exited child.
        let output = run_guarded(
            Some(&self.identity.server.socket),
            &scoped,
            &condition,
            &[capture],
            &TmuxCommandDeadline::new(),
            None,
        )
        .map_err(|error| unavailable_with_cause(&self.name, error, true))?;
        check_server()?;
        Ok(format!(
            "Output from ended pane:\n{}",
            String::from_utf8(output.stdout)?
        ))
    }
}

pub(super) fn ended_receipt(name: &str, option: &'static str) -> Result<EndedPaneReceipt> {
    let deadline = TmuxCommandDeadline::new();
    let format = SNAPSHOT_FORMAT.replace(&format!("#{{{OPTION}}}"), &format!("#{{{option}}}"));
    let output = deadline.run(super::tmux_query_command().args([
        "list-panes",
        "-s",
        "-t",
        &format!("={name}:"),
        "-F",
        &format,
    ]))?;
    anyhow::ensure!(output.status.success(), "cannot list diagnostic panes");
    let (panes, encoded) = parse_diagnostic_snapshot(&String::from_utf8_lossy(&output.stdout))?;
    anyhow::ensure!(!encoded.is_empty(), "no retained original diagnostic tuple");
    let identity = Identity::decode(&encoded)?;
    anyhow::ensure!(
        super::configured_tmux_server_identity(&deadline)?.is_some_and(|(socket, pid)| socket
            == identity.server.socket
            && pid == identity.server.pid),
        "diagnostic tuple belongs to another server"
    );
    anyhow::ensure!(
        crate::process::process_birth_is_live(identity.server.pid, &identity.server.birth)?,
        "original diagnostic server was replaced"
    );
    let pane = panes
        .iter()
        .find(|pane| {
            pane.session_id == identity.session_id
                && pane.pane_id == identity.pane_id
                && pane.reported_pid.is_none_or(|pid| pid == identity.pid)
        })
        .ok_or_else(|| anyhow::anyhow!("retained diagnostic tuple no longer names this pane"))?;
    if !pane.dead {
        identity.check_births()?;
    }
    Ok(EndedPaneReceipt {
        identity,
        encoded,
        option,
        window_id: pane.window_id.clone(),
        name: name.into(),
    })
}

fn snapshot(
    name: &str,
    deadline: &TmuxCommandDeadline,
) -> Result<(Vec<Candidate>, String, String)> {
    snapshot_at_option(name, OPTION, deadline)
}

fn snapshot_at_option(
    name: &str,
    option: &str,
    deadline: &TmuxCommandDeadline,
) -> Result<(Vec<Candidate>, String, String)> {
    let output = snapshot_output(name, option, deadline)?;
    parse_snapshot(&String::from_utf8_lossy(&output.stdout))
}

fn snapshot_output(
    name: &str,
    option: &str,
    deadline: &TmuxCommandDeadline,
) -> Result<std::process::Output> {
    let format = SNAPSHOT_FORMAT.replace(&format!("#{{{OPTION}}}"), &format!("#{{{option}}}"));
    let output = deadline.run(super::tmux_query_command().args([
        "list-panes",
        "-s",
        "-t",
        &format!("={name}:"),
        "-F",
        &format,
    ]))?;
    anyhow::ensure!(output.status.success(), "cannot list session panes");
    Ok(output)
}

fn parse_snapshot(output: &str) -> Result<(Vec<Candidate>, String, String)> {
    let mut panes = Vec::new();
    let mut state = None;
    for line in output.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        anyhow::ensure!(fields.len() == 8, "invalid pane snapshot");
        let current = (fields[5].to_owned(), fields[6].to_owned());
        if state.as_ref().is_some_and(|old| old != &current) {
            return Err(binding_error("inconsistent pane binding snapshot"));
        }
        state = Some(current);
        anyhow::ensure!(
            crate::session::launch_identity::valid_pane_id(fields[1])
                && matches!(fields[3], "0" | "1")
                && fields[7]
                    .strip_prefix('@')
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit())),
            "invalid pane identity"
        );
        // A PID-less dead row cannot be a live candidate.
        if fields[3] == "1" && fields[2].is_empty() {
            continue;
        }
        let pane = Candidate {
            session_id: fields[0].into(),
            pane_id: fields[1].into(),
            window_id: fields[7].into(),
            pid: fields[2].parse()?,
            dead: fields[3] == "1",
            command: fields[4].into(),
        };
        if !panes
            .iter()
            .any(|existing: &Candidate| existing.pane_id == pane.pane_id)
        {
            panes.push(pane);
        }
    }
    let (encoded, kind) = state.ok_or_else(|| binding_error("no session panes"))?;
    anyhow::ensure!(!panes.is_empty(), "no identifiable session panes");
    Ok((panes, encoded, kind))
}

fn contains_pid(root: u32, mut child: u32) -> bool {
    for _ in 0..128 {
        if child == root {
            return true;
        }
        let Some((parent, _)) = crate::process::parent_and_argv0(child) else {
            return false;
        };
        if parent <= 1 || parent == child {
            return false;
        }
        child = parent;
    }
    false
}

pub(super) fn resolve(
    name: &str,
    hint: Option<&AdoptionHint>,
    explicit: Option<&str>,
    auxiliary_pane: impl FnOnce() -> Option<String>,
    deadline: &TmuxCommandDeadline,
) -> Result<Target> {
    let mut agent = hint.is_some() || SessionKind::of(name, None) == Some(SessionKind::Agent);
    let result: Result<Target> = (|| {
        let (panes, encoded, kind) = snapshot(name, deadline)?;
        let marker = SessionKind::from_marker(&kind);
        if !kind.is_empty() && marker.is_none() {
            return Err(Refusal::Request("unknown session kind".into()).into());
        }
        agent = !encoded.is_empty()
            || hint.is_some()
            || marker == Some(SessionKind::Agent)
            || (kind.is_empty() && name.starts_with(super::SESSION_PREFIX));
        let target = if !encoded.is_empty() {
            let identity = Identity::decode(&encoded).map_err(|error| {
                error.context(Refusal::Binding("invalid stored agent-pane binding".into()))
            })?;
            let pane = panes.iter().find(|pane| {
                pane.pane_id == identity.pane_id
                    && pane.session_id == identity.session_id
                    && pane.pid == identity.pid
                    && !pane.dead
            });
            let pane = match pane {
                Some(pane) => pane,
                None if original_pane_is_not_running(&identity, deadline)? => {
                    return Err(OriginalPaneNotRunning.into());
                }
                None => return Err(binding_error("stored agent-pane tuple is stale")),
            };
            Target {
                identity,
                window_id: pane.window_id.clone(),
                encoded: Some(encoded),
                name: name.into(),
                vt_revoked: None,
            }
        } else if agent {
            let creation = deadline.run(super::tmux_query_command().args([
                "display-message",
                "-p",
                "-t",
                &panes[0].pane_id,
                &format!("#{{{CREATION_KEY}}}"),
            ]))?;
            anyhow::ensure!(
                creation.status.success() && creation.stderr.is_empty(),
                "cannot inspect unbound newborn state"
            );
            if !String::from_utf8_lossy(&creation.stdout).trim().is_empty() {
                return Err(binding_error(
                    "newborn pane is unbound; explicit restart required",
                ));
            }
            if let Some((pid, birth)) = hint.and_then(|hint| hint.process.as_ref()) {
                if !crate::process::process_birth_is_live(*pid, birth)? {
                    return Err(binding_error("recorded agent PID is stale"));
                }
            }
            let tool = hint.map_or("", |hint| hint.tool.as_str());
            let pid = hint.and_then(|hint| hint.process.as_ref().map(|(pid, _)| *pid));
            let tree_deadline = deadline
                .deadline
                .min(std::time::Instant::now() + LEGACY_TREE_BUDGET);
            let (pane, matched) = select_legacy(name, &panes, tool, pid, contains_pid, |root| {
                crate::process::process_tree_programs(root, LEGACY_TREE_LIMIT, tree_deadline)
            })
            .context("binding absent (legacy or lost with tmux server)")?;
            let identity = Identity::capture(pane, deadline)?;
            let encoded = identity.encode()?;
            let matched = matched.label();
            // Adopt-once holds per tmux-server lifetime, not across server/options loss.
            let reason = format!("binding absent (legacy or lost with tmux server); re-adopted on unique {matched} match");
            publish(
                name,
                &identity,
                &encoded,
                &reason,
                Publication {
                    nonce: None,
                    window_id: Some(&pane.window_id),
                    option: OPTION,
                },
                deadline,
            )?;
            tracing::warn!(target: "session.status", session = name, %reason, pane = %pane.pane_id, "agent-pane binding adopted");
            Target {
                identity,
                window_id: pane.window_id.clone(),
                encoded: Some(encoded),
                name: name.into(),
                vt_revoked: None,
            }
        } else {
            let pane = match explicit {
                Some(id) => panes.iter().find(|pane| pane.pane_id == id),
                None => {
                    let preferred = auxiliary_pane();
                    panes
                        .iter()
                        .find(|pane| Some(pane.pane_id.as_str()) == preferred.as_deref())
                        .or_else(|| panes.first())
                }
            }
            .ok_or_else(|| Refusal::Request("requested pane is not in this session".into()))?;
            Target {
                identity: Identity::capture(pane, deadline)?,
                window_id: pane.window_id.clone(),
                encoded: None,
                name: name.into(),
                vt_revoked: None,
            }
        };
        if explicit.is_some_and(|id| id != target.identity.pane_id) {
            return Err(
                Refusal::Request("requested pane is not the bound agent pane".into()).into(),
            );
        }
        target.identity.check_births()?;
        Ok(target)
    })();
    result.map_err(|e| {
        let reason = format!("{e:#}");
        if observed_refusal(&e) {
            tracing::warn!(target: "session.status", session = name, %reason, "agent-pane binding refused");
        } else {
            tracing::warn!(target: "session.status", session = name, %reason, "pane resolution unavailable");
        }
        unavailable_with_cause(name, e, agent)
    })
}

struct Publication<'a> {
    nonce: Option<uuid::Uuid>,
    window_id: Option<&'a str>,
    option: &'static str,
}

#[derive(Debug, thiserror::Error)]
#[error("binding publication failed or is unconfirmed for session '{0}'")]
struct PublicationUnconfirmed(String);

fn may_recheck_ended_after_publication(error: &anyhow::Error) -> bool {
    error.is::<PublicationUnconfirmed>()
        || matches!(error.downcast_ref::<Refusal>(), Some(Refusal::Binding(_)))
}

fn publish(
    name: &str,
    identity: &Identity,
    encoded: &str,
    reason: &str,
    publication: Publication<'_>,
    deadline: &TmuxCommandDeadline,
) -> Result<()> {
    identity.check_births()?;
    let mut condition = identity.condition_at(publication.option, Some(""), false);
    if let Some(window) = publication.window_id {
        let window = Session::tmux_format_literal(window);
        condition = format!("#{{&&:{condition},#{{==:#{{window_id}},{window}}}}}");
    }
    if let Some(nonce) = publication.nonce {
        condition = format!("#{{&&:{condition},#{{==:#{{{CREATION_KEY}}},{nonce}}}}}");
    }
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let session = command_arg(&identity.session_id);
    let reason = if publication.option == OPTION {
        format!(
            " ; set-option -t {session} {REASON_OPTION} {}",
            command_arg(reason)
        )
    } else {
        String::new()
    };
    let option = publication.option;
    let effect = format!(
        "set-option -t {session} {option} {}{reason} ; display-message -p {nonce}",
        command_arg(encoded)
    );
    let scoped = publication.window_id.map_or_else(
        || identity.pane_id.clone(),
        |window| format!("{}:{}.{}", identity.session_id, window, identity.pane_id),
    );
    let output = deadline.run(
        super::tmux_query_command().args(["if-shell", "-t", &scoped, "-F", &condition, &effect]),
    )?;
    if !(output.status.success()
        && output.stderr.is_empty()
        && String::from_utf8_lossy(&output.stdout).trim() == nonce)
    {
        return Err(PublicationUnconfirmed(name.to_owned()).into());
    }
    Ok(())
}

pub(super) const CREATION_KEY: &str = "AOE_AGENT_CREATION_ID";

pub(super) fn creation_format() -> String {
    format!("#{{pid}}\t#{{socket_path}}\t#{{session_id}}\t#{{pane_id}}\t#{{pane_pid}}\t#{{{CREATION_KEY}}}")
}

/// The session environment nonce is installed by new-session itself, not a later name lookup.
#[derive(Clone)]
pub(super) struct Newborn {
    server: crate::session::TmuxServerIdentity,
    session_id: String,
    pane_id: String,
    pid: u32,
    nonce: uuid::Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CreationState {
    Bound,
    EndedUnbound,
}

impl Newborn {
    pub fn from_output(output: &[u8], nonce: uuid::Uuid) -> Result<Self> {
        anyhow::ensure!(output.len() <= 8192, "oversized newborn receipt");
        let text = std::str::from_utf8(output)?;
        let fields = text.trim_end_matches('\n').split('\t').collect::<Vec<_>>();
        anyhow::ensure!(fields.len() == 6, "invalid newborn receipt");
        let server_pid: u32 = fields[0].parse()?;
        let pid: u32 = fields[4].parse()?;
        anyhow::ensure!(
            server_pid > 1
                && pid > 1
                && fields[1].starts_with('/')
                && !fields[1].contains('\n')
                && fields[2]
                    .strip_prefix('$')
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()))
                && crate::session::launch_identity::valid_pane_id(fields[3])
                && uuid::Uuid::parse_str(fields[5])? == nonce,
            "invalid newborn identity or creation nonce"
        );
        let server = crate::session::TmuxServerIdentity {
            socket: fields[1].into(),
            pid: server_pid,
            birth: crate::process::process_birth_identity(server_pid)?
                .ok_or_else(|| anyhow::anyhow!("creation server birth is unavailable"))?,
        };
        Ok(Self {
            server,
            session_id: fields[2].into(),
            pane_id: fields[3].into(),
            pid,
            nonce,
        })
    }

    /// The creation receipt as the pane observation launch callers record.
    pub(super) fn legacy_observation(&self) -> crate::session::LegacyToolObservation {
        crate::session::LegacyToolObservation {
            identity: crate::session::LegacyToolIdentity {
                session_id: self.session_id.clone(),
                pane_id: self.pane_id.clone(),
                pane_pid: Some(self.pid),
            },
            server: std::sync::Arc::new(self.server.clone()),
        }
    }

    fn identity(&self) -> Result<Option<Identity>> {
        let Some(birth) = crate::process::process_birth_identity(self.pid)? else {
            return Ok(None);
        };
        Ok(Some(Identity {
            server: self.server.clone(),
            session_id: self.session_id.clone(),
            pane_id: self.pane_id.clone(),
            pid: self.pid,
            birth,
            nonce: self.nonce,
        }))
    }

    fn verify_unbound_origin(&self) -> Result<()> {
        let check_server = || -> Result<()> {
            anyhow::ensure!(
                crate::process::process_birth_is_live(self.server.pid, &self.server.birth)?,
                "creation server was replaced"
            );
            Ok(())
        };
        check_server()?;
        let format = format!("#{{pid}}\t#{{socket_path}}\t#{{session_id}}\t#{{pane_id}}\t#{{pane_pid}}\t#{{pane_dead}}\t#{{{CREATION_KEY}}}\t#{{{OPTION}}}");
        let output = TmuxCommandDeadline::new().run(super::tmux_query_command().args([
            "display-message",
            "-p",
            "-t",
            &self.pane_id,
            &format,
        ]))?;
        anyhow::ensure!(
            output.status.success() && output.stderr.is_empty(),
            "cannot verify ended newborn origin"
        );
        let text = std::str::from_utf8(&output.stdout)?;
        let fields = text.trim_end_matches('\n').split('\t').collect::<Vec<_>>();
        anyhow::ensure!(
            fields.len() == 8
                && fields[0] == self.server.pid.to_string()
                && fields[1] == self.server.socket
                && fields[2] == self.session_id
                && fields[3] == self.pane_id
                && matches!(fields[5], "0" | "1")
                && (fields[4].parse::<u32>().ok() == Some(self.pid)
                    || (fields[4].is_empty() && fields[5] == "1"))
                && fields[6] == self.nonce.to_string()
                && fields[7].is_empty(),
            "ended newborn origin changed or acquired a binding"
        );
        check_server()
    }

    pub fn record(&self, name: &str) -> Result<CreationState> {
        let Some(identity) = self.identity()? else {
            self.verify_unbound_origin()?;
            return Ok(CreationState::EndedUnbound);
        };
        let result = publish(
            name,
            &identity,
            &identity.encode()?,
            "recorded at session creation",
            Publication {
                nonce: Some(self.nonce),
                window_id: None,
                option: OPTION,
            },
            &TmuxCommandDeadline::new(),
        );
        match result {
            Ok(()) => Ok(CreationState::Bound),
            Err(error) => {
                if may_recheck_ended_after_publication(&error) && self.identity()?.is_none() {
                    self.verify_unbound_origin()?;
                    Ok(CreationState::EndedUnbound)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub fn record_tool_diagnostic(&self, name: &str) -> Result<()> {
        let deadline = TmuxCommandDeadline::new();
        let identity = self
            .identity()?
            .ok_or_else(|| anyhow::anyhow!("newborn pane birth is unavailable for diagnostics"))?;
        let (panes, _, kind) = snapshot_at_option(name, ENDED_OPTION, &deadline)?;
        anyhow::ensure!(
            SessionKind::from_marker(&kind) == Some(SessionKind::Tool),
            "diagnostic receipt requires the created tool session"
        );
        let pane = panes
            .iter()
            .find(|pane| {
                pane.session_id == self.session_id
                    && pane.pane_id == self.pane_id
                    && pane.pid == self.pid
                    && !pane.dead
            })
            .ok_or_else(|| anyhow::anyhow!("original tool pane is no longer live"))?;
        publish(
            name,
            &identity,
            &identity.encode()?,
            "",
            Publication {
                nonce: Some(self.nonce),
                window_id: Some(&pane.window_id),
                option: ENDED_OPTION,
            },
            &deadline,
        )
    }

    fn cleanup(&self) -> Result<()> {
        anyhow::ensure!(
            crate::process::process_birth_is_live(self.server.pid, &self.server.birth)?,
            "creation server was replaced"
        );
        let mut condition = "1".to_owned();
        for (field, value) in [
            ("pid", self.server.pid.to_string()),
            ("socket_path", self.server.socket.clone()),
            ("session_id", self.session_id.clone()),
            (CREATION_KEY, self.nonce.to_string()),
        ] {
            condition = format!(
                "#{{&&:{condition},#{{==:#{{{field}}},{}}}}}",
                Session::tmux_format_literal(&value)
            );
        }
        let effect = format!("kill-session -t {}", command_arg(&self.session_id));
        let refused = format!("{}:cleanup-refused", self.nonce);
        let refusal = format!("display-message -p {}", command_arg(&refused));
        let output = TmuxCommandDeadline::new().run(super::tmux_query_command().args([
            "if-shell",
            "-t",
            &self.session_id,
            "-F",
            &condition,
            &effect,
            &refusal,
        ]))?;
        // No post-kill acknowledgement: killing the last session may exit the server.
        anyhow::ensure!(
            output.status.success() && output.stderr.is_empty() && output.stdout.is_empty(),
            "original creation session absent or cleanup fence refused"
        );
        Ok(())
    }

    pub fn finish<T>(&self, name: &str, result: Result<T>) -> Result<T> {
        result.map_err(|error| {
            let cleanup = match self.cleanup() {
                Ok(()) => "removed the original creation session".to_owned(),
                Err(refusal) => format!("cleanup refused or unconfirmed: {refusal:#}"),
            };
            tracing::warn!(target: "session.create", session = name,
                server_pid = self.server.pid, server_socket = %self.server.socket,
                server_birth = ?self.server.birth, session_id = %self.session_id,
                pane_id = %self.pane_id, creation_nonce = %self.nonce, %cleanup,
                "newborn setup failed");
            error.context(format!("Newborn setup for session '{name}': {cleanup}"))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Candidate {
    pub session_id: String,
    pub pane_id: String,
    pub window_id: String,
    pub pid: u32,
    pub dead: bool,
    pub command: String,
}

/// The evidence that proved a legacy pane runs the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LegacyMatch {
    /// The recorded agent PID is in the pane's process tree.
    Pid,
    /// `pane_current_command` names the tool.
    Tool,
    /// A process in the pane's tree runs the tool: its argv[0] or executable names it.
    Process,
}

impl LegacyMatch {
    fn label(self) -> &'static str {
        match self {
            Self::Pid => "PID",
            Self::Tool => "agent-tool",
            Self::Process => "agent-process",
        }
    }
}

/// Bounds the process-tree read behind one legacy pane.
const LEGACY_TREE_LIMIT: usize = 256;
const LEGACY_TREE_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

pub(super) fn select_legacy<'a>(
    session: &str,
    panes: &'a [Candidate],
    tool: &str,
    known_pid: Option<u32>,
    contains_pid: impl Fn(u32, u32) -> bool,
    tree_programs: impl Fn(u32) -> Option<Vec<crate::process::ProcessProgram>>,
) -> Result<(&'a Candidate, LegacyMatch)> {
    let refuse = |reason| -> anyhow::Error {
        Refusal::Legacy {
            session: session.into(),
            reason,
        }
        .into()
    };
    let names = tool_names(tool);
    let mut found = None;
    for pane in panes.iter().filter(|pane| !pane.dead) {
        let matched = match known_pid {
            Some(pid) => contains_pid(pane.pid, pid).then_some(LegacyMatch::Pid),
            None if names.is_empty() => None,
            None if path_names_tool(&names, &pane.command) => Some(LegacyMatch::Tool),
            // A pane whose tree cannot be read might be a second match.
            None => tree_programs(pane.pid)
                .ok_or_else(|| refuse("pane process tree unreadable"))?
                .iter()
                .any(|program| program_runs_tool(&names, program))
                .then_some(LegacyMatch::Process),
        };
        if let Some(matched) = matched {
            if found.is_some() {
                return Err(refuse("multiple matching panes"));
            }
            found = Some((pane, matched));
        }
    }
    found.ok_or_else(|| refuse("no matching pane"))
}

/// The names the tool's processes run as: the tool id, its binary, aliases and retired binaries.
fn tool_names(tool: &str) -> Vec<&str> {
    if tool.is_empty() {
        return Vec::new();
    }
    let mut names = vec![tool];
    if let Some(agent) = crate::agents::get_agent(tool) {
        let binary = std::path::Path::new(agent.binary)
            .file_name()
            .and_then(|name| name.to_str());
        names.extend(binary);
        names.extend(agent.aliases.iter().copied());
        names.extend(agent.retired_binaries.iter().copied());
    }
    names.retain(|name| !name.is_empty());
    names
}

fn program_runs_tool(names: &[&str], program: &crate::process::ProcessProgram) -> bool {
    program
        .argv0
        .as_deref()
        .is_some_and(|argv0| path_names_tool(names, argv0))
        || program
            .executable
            .as_deref()
            .and_then(|path| path.to_str())
            .is_some_and(|path| path_names_tool(names, path))
}

/// True when `path`'s basename is one of `names`, or `path` is `<name>/versions/<version>`,
/// the layout Claude Code's native installer runs from (its process title is the version).
fn path_names_tool(names: &[&str], path: &str) -> bool {
    fn name(path: Option<&std::path::Path>) -> Option<&str> {
        path?.file_name()?.to_str()
    }
    let path = std::path::Path::new(path);
    if name(Some(path)).is_some_and(|base| names.contains(&base)) {
        return true;
    }
    let versions = path.parent();
    name(versions) == Some("versions")
        && name(versions.and_then(|dir| dir.parent())).is_some_and(|dir| names.contains(&dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_failures_preserve_operational_causes_without_binding_advice() {
        for kind in [
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::PermissionDenied,
        ] {
            let cause = anyhow::Error::new(std::io::Error::new(kind, "inspection failed"))
                .context("process inspection");
            let error = unavailable_with_cause("fixture", cause, true);
            assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), kind);
            assert!(!is_refusal(&error), "{error:#}");
            assert!(!format!("{error:#}").contains("restart"));
        }
        for cause in [
            anyhow::anyhow!("tmux command failed"),
            anyhow::anyhow!("stale binding words are not identity evidence"),
            parse_snapshot("malformed").unwrap_err(),
        ] {
            let error = unavailable_with_cause("fixture", cause, true);
            assert!(!is_refusal(&error), "{error:#}");
            assert!(!format!("{error:#}").contains("restart"));
        }
        let error = unavailable("fixture", "checked pane left the preview window", true);
        assert!(is_refusal(&error));
        assert!(!format!("{error:#}").contains("restart"));
        let cause = select_legacy("fixture", &[], "pi", None, |_, _| false, |_| None).unwrap_err();
        let error = unavailable_with_cause("fixture", cause, true);
        assert!(is_refusal(&error));
        assert!(format!("{error:#}").contains("restart"));
        let error = unavailable_with_cause("fixture", OriginalPaneNotRunning.into(), true);
        assert!(is_refusal(&error) && is_not_running(&error));
        assert!(format!("{error:#}").contains("restart"));
    }

    #[test]
    fn bound_agent_deadline_errors_do_not_become_binding_refusals() {
        use super::super::test_helpers::require_tmux;
        require_tmux!();
        let (guard, _, _) = legacy_fixture("1");
        let session = Session::from_name(guard.name()).with_agent_tool("cat");
        let target = session
            .pane_target(None, &TmuxCommandDeadline::new())
            .unwrap();
        assert!(target.is_bound_agent());
        let spent = TmuxCommandDeadline::with_timeout(std::time::Duration::ZERO);
        let effect_error = target
            .run(
                &[vec!["display-message".into(), "-p".into(), "unused".into()]],
                &spent,
            )
            .unwrap_err();
        let resolution_error = session
            .pane_target(None, &spent)
            .err()
            .expect("spent resolution refuses");
        let plain_error = session.capture_plain_with_deadline(20, &spent).unwrap_err();
        for error in [effect_error, resolution_error, plain_error] {
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::TimedOut
            );
            assert!(!is_refusal(&error), "{error:#}");
            assert!(!format!("{error:#}").contains("restart"));
        }
    }

    #[test]
    fn observed_binding_loss_does_not_prove_enter_was_withheld() {
        let error = anyhow::anyhow!("effect acknowledgement unconfirmed")
            .context(Refusal::Binding("pane moved after the attempt".into()));
        let error = unavailable_with_cause("fixture", error, true);
        assert!(is_refusal(&error));
        let error = submission_error("%42", error);
        assert!(error.to_string().contains("unconfirmed"));
        assert!(!error.to_string().contains("did not submit"));
        assert!(!error.is::<GuardedEffectRefused>());
        assert!(format!("{error:#}").contains("acknowledgement"));
        let error = unavailable_with_cause("shell", binding_error("pane changed"), false);
        assert!(!is_refusal(&error));
        assert!(!format!("{error:#}").contains("restart"));
    }

    #[test]
    fn guarded_submission_requires_an_effect_refusal_before_claiming_no_enter() {
        for (reply, success, stderr_empty, no_submit, okay) in [
            ("nonce:complete\n", true, true, false, true),
            (
                "nonce:refused:0\nnonce:refused:1\n",
                true,
                true,
                true,
                false,
            ),
            ("nonce:refused:1\n", true, true, false, false),
            ("", false, false, false, false),
            ("nonce:complete\n", false, true, false, false),
            ("another:refused:0\n", true, true, false, false),
            (
                "nonce:refused:9\nnonce:complete\n",
                true,
                true,
                false,
                false,
            ),
            (
                "prefixnonce:refused:0\nnonce:complete\n",
                true,
                true,
                false,
                false,
            ),
        ] {
            let result = validate_guarded_reply(
                success,
                stderr_empty,
                reply,
                "nonce:refused",
                "nonce:complete\n",
                1,
            );
            assert_eq!(result.is_ok(), okay, "{reply:?}");
            if let Err(error) = result {
                let error = submission_error("%42", error);
                assert_eq!(
                    error.to_string().contains("did not submit"),
                    no_submit,
                    "{reply:?}: {error}"
                );
                assert!(error.to_string().contains("%42"));
                if no_submit {
                    assert!(error.is::<GuardedEffectRefused>());
                }
            }
        }
    }

    fn pane(id: &str, pid: u32, command: &str) -> Candidate {
        Candidate {
            session_id: "$12".into(),
            pane_id: id.into(),
            window_id: "@9".into(),
            pid,
            dead: false,
            command: command.into(),
        }
    }

    fn tmux(args: &[&str]) -> String {
        let output = super::super::TmuxCommandDeadline::new()
            .run(super::super::tmux_command().args(args))
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end_matches('\n')
            .to_owned()
    }

    fn legacy_fixture(base: &str) -> (super::super::test_helpers::TmuxTestSession, String, String) {
        use super::super::test_helpers::{settle_server, wait_for_pane_command, TmuxTestSession};
        settle_server();
        let guard = TmuxTestSession::new(&format!("{}binding", super::super::SESSION_PREFIX));
        let shell = tmux(&[
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            guard.name(),
            "-x",
            "80",
            "-y",
            "24",
            "sh -c 'printf SHELL_ONLY; exec sh'",
        ]);
        tmux(&["set-option", "-t", guard.name(), "@aoe_kind", "agent"]);
        let shell_window = tmux(&["display-message", "-p", "-t", &shell, "#{window_id}"]);
        let agent = tmux(&[
            "new-window",
            "-a",
            "-t",
            &shell_window,
            "-P",
            "-F",
            "#{pane_id}",
            "sh -c 'printf AGENT_ONLY; exec cat'",
        ]);
        tmux(&["set-option", "-w", "-t", &agent, "pane-base-index", base]);
        wait_for_pane_command(&agent, "cat");
        tmux(&["select-window", "-t", &shell_window]);
        (guard, shell, agent)
    }

    #[test]
    fn stale_binding_metadata_does_not_hide_a_healthy_neighbor() {
        use super::super::test_helpers::{pane_field, require_tmux, wait_for_pane_command};
        require_tmux!();
        let (healthy_guard, _, healthy_pane) = legacy_fixture("1");
        let healthy = Session::from_name(healthy_guard.name()).with_agent_tool("cat");
        assert!(healthy.try_capture_pane(20).unwrap().contains("AGENT_ONLY"));
        let (stale_guard, _, stale_pane) = legacy_fixture("1");
        let stale = Session::from_name(stale_guard.name()).with_agent_tool("cat");
        stale.try_capture_pane(20).unwrap();
        let original = pane_field(&stale_pane, "#{@aoe_agent_pane}");
        let original_pid = pane_field(&stale_pane, "#{pane_pid}");
        tmux(&["respawn-pane", "-k", "-t", &stale_pane, "cat"]);
        wait_for_pane_command(&stale_pane, "cat");
        assert_ne!(pane_field(&stale_pane, "#{pane_pid}"), original_pid);
        for binding in [original.as_str(), "corrupt-stored-tuple"] {
            tmux(&["set-option", "-t", stale_guard.name(), OPTION, binding]);
            let inventory = super::super::batch_pane_inventory().unwrap();
            assert!(inventory.unavailable.contains(stale_guard.name()));
            assert!(inventory.blocks_absence_recovery(stale_guard.name()));
            let metadata = &inventory.metadata;
            let neighbor = metadata
                .get(healthy_guard.name())
                .expect("healthy metadata survives");
            assert_eq!(neighbor.pane_id, healthy_pane);
            assert!(!neighbor.pane_dead);
            assert!(!metadata.contains_key(stale_guard.name()));
            assert!(stale.try_capture_pane(20).is_err());
            assert_eq!(pane_field(&stale_pane, "#{@aoe_agent_pane}"), binding);
            assert!(healthy.try_capture_pane(20).unwrap().contains("AGENT_ONLY"));
        }
    }

    #[test]
    fn bound_command_batches_fit_and_preserve_every_acknowledged_row() {
        use super::super::test_helpers::require_tmux;
        require_tmux!();
        let (guard, _, _) = legacy_fixture("1");
        let session = Session::from_name(guard.name()).with_agent_tool("cat");
        let deadline = TmuxCommandDeadline::new();
        let target = session.pane_target(None, &deadline).unwrap();
        let commands = (0..80)
            .map(|row| {
                vec![
                    "display-message".into(),
                    "-p".into(),
                    format!("BATCH{row:03}"),
                ]
            })
            .collect::<Vec<_>>();
        let batches = target.command_batches(&commands).unwrap();
        assert!(batches.len() > 1);
        let mut output = Vec::new();
        let mut offset = 0;
        for batch in batches {
            let (scoped, condition, prepared) = target.prepare_commands(batch, "1");
            assert!(
                packed_argv_len(&guarded_command(None, &scoped, &condition, &prepared, None).0)
                    <= TMUX_COMMAND_ARGV_BUDGET
            );
            offset += batch.len();
            if offset < commands.len() {
                let (scoped, condition, prepared) =
                    target.prepare_commands(&commands[offset - batch.len()..=offset], "1");
                assert!(
                    packed_argv_len(&guarded_command(None, &scoped, &condition, &prepared, None).0)
                        > TMUX_COMMAND_ARGV_BUDGET
                );
            }
            output.extend(target.run(batch, &deadline).unwrap().stdout);
        }
        assert_eq!(
            String::from_utf8(output).unwrap(),
            (0..80)
                .map(|row| format!("BATCH{row:03}\n"))
                .collect::<String>()
        );
    }

    #[test]
    fn bound_raw_input_delivers_4096_bytes_within_the_packed_command_budget() {
        use super::super::test_helpers::{
            bind_agent_pane, pane_field, require_tmux, settle_server, wait_for_pane_command,
            TmuxTestSession,
        };
        require_tmux!();
        settle_server();
        let directory = tempfile::tempdir().unwrap();
        let received = directory.path().join("received");
        let quoted = format!("'{}'", received.to_string_lossy().replace('\'', "'\\''"));
        let guard = TmuxTestSession::new(&format!("{}raw_budget", super::super::SESSION_PREFIX));
        let launch = format!("stty raw -echo; printf RAW_READY; exec cat > {quoted}");
        let pane = tmux(&[
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            guard.name(),
            &launch,
        ]);
        wait_for_pane_command(&pane, "cat");
        assert!(tmux(&["capture-pane", "-p", "-t", &pane]).contains("RAW_READY"));
        bind_agent_pane(guard.name(), &pane);
        let session = Session::from_name(guard.name()).with_agent_tool("cat");
        let target = session
            .pane_target(None, &TmuxCommandDeadline::new())
            .unwrap();
        assert!(target.is_bound_agent());
        let capacity = target.raw_byte_batch_capacity().unwrap();
        assert!(capacity > 0 && capacity < 4096);
        for (size, fits) in [(capacity, true), (capacity + 1, false), (4096, false)] {
            let mut raw = vec!["send-keys".into(), "-t".into(), pane.clone(), "-H".into()];
            raw.extend(std::iter::repeat_n("61".to_owned(), size));
            let (scoped, condition, commands) = target.prepare_commands(&[raw], "1");
            let command = guarded_command(None, &scoped, &condition, &commands, None).0;
            assert_eq!(
                packed_argv_len(&command) <= TMUX_COMMAND_ARGV_BUDGET,
                fits,
                "{size}"
            );
        }
        let binding = pane_field(&pane, "#{@aoe_agent_pane}");
        let payload = (0..4096).map(|i| b'a' + (i % 26) as u8).collect::<Vec<_>>();
        session.send_raw_bytes(&payload).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let actual = std::fs::read(&received).unwrap();
            if actual.len() >= payload.len() {
                assert_eq!(actual, payload);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "only {} raw bytes received",
                actual.len()
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(pane_field(&pane, "#{@aoe_agent_pane}"), binding);
    }

    #[test]
    fn intended_pane_capture_and_all_input_paths_ignore_base_index_and_active_window() {
        use super::super::test_helpers::{pane_field, require_tmux};
        require_tmux!();
        for base in ["0", "1"] {
            let (guard, shell, agent) = legacy_fixture(base);
            #[cfg(unix)]
            let directory_for_channel = tempfile::tempdir().unwrap();
            let session = Session::from_name(guard.name()).with_agent_tool("cat");
            assert_eq!(pane_field(&agent, "#{pane_index}"), base);
            let capture = session.try_capture_pane(20).unwrap();
            assert!(capture.contains("AGENT_ONLY"), "{capture:?}");
            assert!(!capture.contains("SHELL_ONLY"));
            assert_eq!(
                session.get_pane_pid().unwrap().to_string(),
                pane_field(&agent, "#{pane_pid}")
            );
            let original = pane_field(&agent, "#{@aoe_agent_pane}");
            assert!(!original.is_empty());
            assert_eq!(
                super::super::batch_pane_metadata()
                    .unwrap()
                    .get(guard.name())
                    .unwrap()
                    .pane_id,
                agent
            );
            assert!(pane_field(&agent, "#{@aoe_agent_pane_reason}").contains("unique agent-tool"));
            #[cfg(unix)]
            let misleading_channel = super::super::vt::register_live_target_for_test(
                guard.name(),
                directory_for_channel.path(),
                &shell,
            );
            assert!(session.capture_plain(20).unwrap().contains("AGENT_ONLY"));
            assert!(session.capture_pane_full().unwrap().contains("AGENT_ONLY"));
            let (capture, cursor) = session.capture_pane_with_cursor(20).unwrap();
            assert!(capture.contains("AGENT_ONLY"));
            assert!(
                cursor.is_some(),
                "formatted cursor probes must survive the guard"
            );
            for payload in ["x;", "literal#{}$;", "paste-one\npaste-two"] {
                session.send_keys_to_pane(&agent, payload, 0).unwrap();
            }
            session.send_raw_bytes(b"raw-input").unwrap();
            session
                .send_key_tokens(&[
                    crate::agents::KeyToken::Literal("-token-"),
                    crate::agents::KeyToken::Named("Enter"),
                ])
                .unwrap();
            session.send_named_key("Enter", 1).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let capture = session.try_capture_pane(40).unwrap();
                if capture.contains("literal#{}$;")
                    && capture.contains("raw-input-token-")
                    && capture.contains("paste-two")
                {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "agent did not receive exact input: {capture:?}"
                );
                std::thread::yield_now();
            }
            assert!(!tmux(&["capture-pane", "-p", "-t", &shell]).contains("raw-input"));
            let client = Session::from_name(guard.name()).with_agent_tool("not-the-tool");
            assert_eq!(
                client
                    .live_pane_target_with_deadline(&TmuxCommandDeadline::new())
                    .unwrap(),
                agent
            );
            assert_eq!(pane_field(&agent, "#{@aoe_agent_pane}"), original);
            let shell_width = pane_field(&shell, "#{window_width}");
            tmux(&["set-option", "-w", "-t", &shell, "window-size", "largest"]);
            assert!(session.steal_size_owner("binding-fixture"));
            assert!(session.resize_window_if_owner("binding-fixture", 72, 20));
            assert_eq!(pane_field(&agent, "#{window_width}"), "72");
            assert_eq!(pane_field(&shell, "#{window_width}"), shell_width);
            let shell_window = pane_field(&shell, "#{window_id}");
            tmux(&["select-window", "-t", &shell_window]);
            session.reset_size_to_latest_client();
            session.release_size_owner("not-the-owner");
            assert_eq!(
                tmux(&["show-options", "-w", "-v", "-t", &agent, "window-size"]),
                "manual"
            );
            session.release_size_owner("binding-fixture");
            assert!(session.size_owner().is_none());
            assert_eq!(
                tmux(&["show-options", "-w", "-v", "-t", &agent, "window-size"]),
                "latest"
            );
            let agent_window = pane_field(&agent, "#{window_id}");
            tmux(&["resize-window", "-t", &agent_window, "-x", "72", "-y", "20"]);
            tmux(&["select-window", "-t", &shell_window]);
            session.reset_size_to_latest_client();
            assert_eq!(
                tmux(&["show-options", "-w", "-v", "-t", &agent, "window-size"]),
                "latest"
            );
            assert_eq!(
                tmux(&["show-options", "-w", "-v", "-t", &shell, "window-size"]),
                "largest"
            );
            tmux(&["split-window", "-h", "-b", "-t", &agent, "sh"]);
            assert!(session
                .pane_format(
                    "#{window_panes} #{window_zoomed_flag}",
                    &TmuxCommandDeadline::new()
                )
                .unwrap()
                .starts_with("2 "));
            let geom = super::super::PaneGeom::parse(&pane_field(
                &agent,
                "#{pane_left} #{pane_top} #{pane_width} #{pane_height}",
            ))
            .unwrap();
            let (_, cursor) = session.capture_window_composited_with_cursor(20).unwrap();
            assert_eq!(
                cursor.unwrap().composite_pane0,
                Some(geom),
                "the bound pane, not layout pane zero, owns the cursor/input origin"
            );
            #[cfg(unix)]
            drop(misleading_channel);
            #[cfg(unix)]
            assert!(super::super::vt::VtChannel::acquire_with_deadline(
                guard.name(),
                &TmuxCommandDeadline::new()
            )
            .is_err());
        }
    }

    #[test]
    fn a_window_move_refuses_the_old_operation_without_rebinding_the_agent() {
        use super::super::test_helpers::{pane_field, require_tmux};
        require_tmux!();
        let (guard, _, agent) = legacy_fixture("0");
        let session = Session::from_name(guard.name()).with_agent_tool("cat");
        let old = session
            .pane_target(None, &TmuxCommandDeadline::new())
            .unwrap();
        let binding = pane_field(&agent, "#{@aoe_agent_pane}");
        let destination = tmux(&[
            "new-window",
            "-d",
            "-t",
            guard.name(),
            "-P",
            "-F",
            "#{pane_id}",
            "cat",
        ]);
        tmux(&["join-pane", "-d", "-s", &agent, "-t", &destination]);
        assert_ne!(pane_field(&agent, "#{window_id}"), old.window_id);
        assert_eq!(pane_field(&agent, "#{session_id}"), old.identity.session_id);
        assert_eq!(
            pane_field(&agent, "#{pane_pid}"),
            old.identity.pid.to_string()
        );
        let capture = ["capture-pane", "-p", "-t", &agent]
            .map(str::to_owned)
            .to_vec();
        let error = old
            .run(&[capture], &TmuxCommandDeadline::new())
            .unwrap_err();
        assert!(is_refusal(&error), "{error:#}");
        assert!(!format!("{error:#}").contains("restart"));
        assert!(matches!(
            old.observed_change(&TmuxCommandDeadline::new()).unwrap(),
            Some(Refusal::Request(_))
        ));
        assert!(session.try_capture_pane(20).unwrap().contains("AGENT_ONLY"));
        assert_eq!(pane_field(&agent, "#{@aoe_agent_pane}"), binding);
    }

    #[test]
    fn loss_re_adopts_only_unique_identity_and_stale_tuples_never_retarget() {
        use super::super::test_helpers::{pane_field, require_tmux, wait_for_pane_command};
        require_tmux!();
        let logs = crate::session::test_support::LogCapture::start();
        let (guard, shell, agent) = legacy_fixture("1");
        let pid: u32 = pane_field(&agent, "#{pane_pid}").parse().unwrap();
        let birth = crate::process::process_birth_identity(pid)
            .unwrap()
            .unwrap();
        let by_pid = Session::from_name(guard.name())
            .with_agent_tool("pi")
            .with_agent_process(pid, birth);
        assert!(by_pid.try_capture_pane(20).unwrap().contains("AGENT_ONLY"));
        assert!(pane_field(&agent, "#{@aoe_agent_pane_reason}").contains("unique PID"));
        let first = pane_field(&agent, "#{@aoe_agent_pane}");
        // A server/options loss removes the runtime receipt, not the adoption requirement.
        tmux(&["set-option", "-u", "-t", guard.name(), OPTION]);
        let session = Session::from_name(guard.name()).with_agent_tool("cat");
        session.try_capture_pane(20).unwrap();
        assert_ne!(pane_field(&agent, "#{@aoe_agent_pane}"), first);
        let reason = pane_field(&agent, "#{@aoe_agent_pane_reason}");
        assert!(reason.contains("lost with tmux server") && reason.contains("unique agent-tool"));
        let logged = logs.contents();
        assert!(
            logged.contains(guard.name()) && logged.contains(&reason),
            "{logged}"
        );
        tmux(&["set-option", "-u", "-t", guard.name(), OPTION]);
        let second = tmux(&[
            "new-window",
            "-d",
            "-t",
            guard.name(),
            "-P",
            "-F",
            "#{pane_id}",
            "cat",
        ]);
        wait_for_pane_command(&second, "cat");
        let error = session.try_capture_pane(20).unwrap_err().to_string();
        assert!(
            error.contains("multiple matching")
                && error.contains(guard.name())
                && error.contains("restart")
        );
        tmux(&["kill-pane", "-t", &second]);
        tmux(&["respawn-pane", "-k", "-t", &agent, "/bin/sh"]);
        let shell_command = if cfg!(target_os = "macos") {
            "bash"
        } else {
            "sh"
        };
        wait_for_pane_command(&agent, shell_command);
        let error = session.try_capture_pane(20).unwrap_err().to_string();
        assert!(error.contains("no matching") && error.contains("lost with tmux server"));
        // A retained tuple is never discarded to adopt a different matching pane.
        tmux(&["respawn-pane", "-k", "-t", &agent, "cat"]);
        wait_for_pane_command(&agent, "cat");
        session.try_capture_pane(20).unwrap();
        let old = pane_field(&agent, "#{@aoe_agent_pane}");
        tmux(&["respawn-pane", "-k", "-t", &agent, "cat"]);
        wait_for_pane_command(&agent, "cat");
        assert!(session.try_capture_pane(20).is_err());
        assert!(session.send_raw_bytes(b"must-not-send").is_err());
        assert_eq!(pane_field(&shell, "#{@aoe_agent_pane}"), old);
    }

    #[test]
    fn replacement_without_runtime_options_requires_a_unique_match() {
        use super::super::test_helpers::{require_tmux, settle_server, wait_for_pane_command};
        require_tmux!();
        for matches in 0..=2 {
            let (guard, _, _) = legacy_fixture("1");
            let session = Session::from_name(guard.name()).with_agent_tool("cat");
            session.try_capture_pane(20).unwrap();
            tmux(&["kill-session", "-t", guard.name()]);
            settle_server();
            let pane = tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                guard.name(),
                "sh",
            ]);
            tmux(&["set-option", "-t", guard.name(), "@aoe_kind", "agent"]);
            for _ in 0..matches {
                let pane = tmux(&[
                    "new-window",
                    "-d",
                    "-t",
                    guard.name(),
                    "-P",
                    "-F",
                    "#{pane_id}",
                    "cat",
                ]);
                wait_for_pane_command(&pane, "cat");
            }
            assert!(tmux(&["display-message", "-p", "-t", &pane, "#{@aoe_agent_pane}"]).is_empty());
            let result = session.try_capture_pane(20);
            assert_eq!(
                result.is_ok(),
                matches == 1,
                "replacement with {matches} matches: {result:?}"
            );
            if let Err(error) = result {
                let error = error.to_string();
                assert!(error.contains(guard.name()) && error.contains("restart"));
            }
        }
    }

    #[test]
    fn queue_local_guards_refuse_moved_panes_and_enter_after_text() {
        use super::super::test_helpers::{
            on_text_typed, pane_field, require_tmux, TmuxTestSession,
        };
        require_tmux!();
        let (guard, _, agent) = legacy_fixture("1");
        let session = Session::from_name(guard.name()).with_agent_tool("cat");
        let checked = session
            .pane_target(None, &TmuxCommandDeadline::new())
            .unwrap();
        let foreign = TmuxTestSession::new("agent_binding_foreign");
        let foreign_pane = tmux(&[
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            foreign.name(),
            "sh",
        ]);
        let moved = agent.clone();
        let destination = foreign_pane.clone();
        on_text_typed(&agent, move || {
            tmux(&["join-pane", "-d", "-s", &moved, "-t", &destination]);
        });
        assert!(session.send_keys_to_pane(&agent, "unsubmitted", 0).is_err());
        assert_eq!(
            pane_field(&agent, "#{session_id}"),
            pane_field(&foreign_pane, "#{session_id}")
        );
        assert!(crate::process::process_birth_is_live(
            checked.identity.pid,
            &checked.identity.birth
        )
        .unwrap());
        for args in [
            vec!["capture-pane", "-p", "-t", &agent],
            vec!["send-keys", "-t", &agent, "Enter"],
            vec!["send-keys", "-t", &agent, "-H", "78"],
        ] {
            let args = args.into_iter().map(str::to_owned).collect();
            assert!(checked.run(&[args], &TmuxCommandDeadline::new()).is_err());
        }
        assert!(session.try_capture_pane_in(&agent, 20).is_err());
    }

    #[test]
    fn continuation_repair_refuses_a_move_or_respawn_after_the_primary_read() {
        use super::super::test_helpers::{on_continuation_repair, require_tmux, TmuxTestSession};
        require_tmux!();
        for moved in [true, false] {
            let (guard, _, agent) = legacy_fixture("1");
            let session = Session::from_name(guard.name()).with_agent_tool("cat");
            let checked = session
                .pane_target(None, &TmuxCommandDeadline::new())
                .unwrap();
            let read = ["capture-pane", "-p", "-t", &agent]
                .map(str::to_owned)
                .to_vec();
            let primary = checked.run(&[read], &TmuxCommandDeadline::new()).unwrap();
            assert!(String::from_utf8_lossy(&primary.stdout).contains("AGENT_ONLY"));
            let foreign = TmuxTestSession::new("agent_repair_foreign");
            let destination = tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                foreign.name(),
                "cat",
            ]);
            let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let reached = fired.clone();
            let changed = agent.clone();
            on_continuation_repair(&agent, move || {
                reached.store(true, std::sync::atomic::Ordering::SeqCst);
                if moved {
                    tmux(&["join-pane", "-d", "-s", &changed, "-t", &destination]);
                } else {
                    tmux(&["respawn-pane", "-k", "-t", &changed, "cat"]);
                }
            });
            // Synthetic link rows drive repair independently of the installed tmux's OSC 8 support.
            let mut rows = b"\x1b]8;;https://fixture.invalid\x1b\\A\x1b]8;;\x1b\\\nB\n".to_vec();
            let original = rows.clone();
            let error = super::super::wraps::relink_continuations(
                &agent,
                &mut rows,
                &[0],
                2,
                Some(&checked),
                &TmuxCommandDeadline::new(),
            )
            .unwrap_err();
            assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
            assert!(is_refusal(&error), "{error:#}");
            assert_eq!(
                rows, original,
                "refused repair must not publish replacement rows"
            );
            if moved {
                assert!(crate::process::process_birth_is_live(
                    checked.identity.pid,
                    &checked.identity.birth
                )
                .unwrap());
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn creation_records_newborn_identity_before_any_lookup() {
        use super::super::test_helpers::{
            only_pane_id, pane_field, require_tmux, settle_server, TmuxTestSession,
        };
        require_tmux!();
        let _app = crate::session::test_support::isolate_app_dir();
        let _locale = crate::session::test_support::EnvGuard::set(&[
            ("LC_ALL", "C"),
            ("LC_CTYPE", "C"),
            ("LANG", "C"),
        ]);
        let directory = tempfile::tempdir().unwrap();
        settle_server();
        let guard = TmuxTestSession::new("agent_binding_new");
        let session = Session::from_name(guard.name());
        session
            .create(
                directory.path().to_str().unwrap(),
                Some("exec cat"),
                "default",
            )
            .unwrap();
        let pane = only_pane_id(guard.name());
        let encoded = pane_field(&pane, "#{@aoe_agent_pane}");
        assert!(
            !encoded.is_empty(),
            "creation, not a later lookup, records the tuple"
        );
        let identity = Identity::decode(&encoded).unwrap();
        assert_eq!(identity.pane_id, pane);
        assert_eq!(identity.pid.to_string(), pane_field(&pane, "#{pane_pid}"));
        identity.check_births().unwrap();
        super::super::test_helpers::wait_for_pane_command(&pane, "cat");
        let (resolved, command, _) = session.agent_pane_command().unwrap();
        assert_eq!(resolved, pane);
        assert_eq!(command, "cat");
        assert_eq!(
            pane_field(&pane, "#{@aoe_agent_pane_reason}"),
            "recorded at session creation"
        );
    }

    #[test]
    fn unknown_preview_classification_retries_on_its_floor_then_recovers() {
        let start = std::time::Instant::now();
        for refresh in [25, 750] {
            let floor = refresh.max(super::super::GUARDED_PREVIEW_INTERVAL_MS);
            let at = |ms| start + std::time::Duration::from_millis(ms);
            let mut state = PreviewClassification::default();
            assert!(state.retry_due(start, refresh));
            state.observe(start, None);
            assert!(state.guarded());
            for ms in 0..floor {
                assert!(!state.retry_due(at(ms), refresh));
            }
            assert!(state.retry_due(at(floor), refresh));
            state.observe(at(floor), None);
            assert!(state.guarded());
            assert!(!state.retry_due(at(2 * floor - 1), refresh));
            assert!(state.retry_due(at(2 * floor), refresh));
            state.observe(at(2 * floor), Some(false));
            assert!(
                !state.guarded(),
                "auxiliary transports must become eligible without retargeting"
            );
            assert!(!state.retry_due(at(100 * floor), refresh));
            let mut agent = PreviewClassification::default();
            agent.observe(start, Some(true));
            assert!(agent.guarded());
            assert!(!agent.retry_due(at(100 * floor), refresh));
        }
    }

    #[test]
    fn ended_diagnostics_require_the_original_dead_tuple_and_server() {
        use super::super::test_helpers::require_tmux;
        require_tmux!();
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("t");
        struct PrivateServer(std::path::PathBuf);
        impl Drop for PrivateServer {
            fn drop(&mut self) {
                let _ = TmuxCommandDeadline::new().run(
                    super::super::tmux_query_command_for_socket(self.0.to_str().unwrap())
                        .arg("kill-server"),
                );
            }
        }
        let _server = PrivateServer(socket.clone());
        let run = |args: &[&str]| {
            let output = TmuxCommandDeadline::new()
                .run(
                    super::super::tmux_query_command_for_socket(socket.to_str().unwrap())
                        .args(["-f", "/dev/null"])
                        .args(args),
                )
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout)
                .unwrap()
                .trim_end_matches('\n')
                .to_owned()
        };
        let create = || {
            let nonce = uuid::Uuid::new_v4();
            let output = run(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                &creation_format(),
                "-e",
                &format!("{CREATION_KEY}={nonce}"),
                "-s",
                "ended",
                "sh",
                "-c",
                "printf ENDED_MARKER; exec cat",
            ]);
            Newborn::from_output(output.as_bytes(), nonce).unwrap()
        };
        let born = create();
        let identity = Identity {
            server: born.server.clone(),
            session_id: born.session_id.clone(),
            pane_id: born.pane_id.clone(),
            pid: born.pid,
            birth: crate::process::process_birth_identity(born.pid)
                .unwrap()
                .unwrap(),
            nonce: born.nonce,
        };
        let encoded = identity.encode().unwrap();
        run(&["set-option", "-t", &born.session_id, OPTION, &encoded]);
        run(&[
            "set-option",
            "-p",
            "-t",
            &born.pane_id,
            "remain-on-exit",
            "on",
        ]);
        let receipt = EndedPaneReceipt {
            identity: identity.clone(),
            encoded: encoded.clone(),
            option: OPTION,
            window_id: run(&["display-message", "-p", "-t", &born.pane_id, "#{window_id}"]),
            name: "ended".into(),
        };
        assert!(
            receipt.capture_diagnostic(20).is_err(),
            "live panes are not diagnostic sources"
        );
        run(&["send-keys", "-t", &born.pane_id, "C-d"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while run(&["display-message", "-p", "-t", &born.pane_id, "#{pane_dead}"]) != "1" {
            assert!(std::time::Instant::now() < deadline, "owned pane must end");
            std::thread::yield_now();
        }
        let diagnostic = receipt.capture_diagnostic(20).unwrap();
        assert!(
            diagnostic.starts_with("Output from ended pane:\n")
                && diagnostic.contains("ENDED_MARKER")
        );
        let mut wrong_pid = identity.clone();
        wrong_pid.pid = wrong_pid.pid.checked_add(1).unwrap();
        run(&[
            "set-option",
            "-t",
            &born.session_id,
            OPTION,
            &wrong_pid.encode().unwrap(),
        ]);
        assert!(
            receipt.capture_diagnostic(20).is_err(),
            "the original recorded PID remains part of the frozen receipt"
        );
        run(&["set-option", "-t", &born.session_id, OPTION, &encoded]);
        let inconsistent = EndedPaneReceipt {
            identity: wrong_pid,
            encoded: encoded.clone(),
            option: OPTION,
            window_id: receipt.window_id.clone(),
            name: "ended".into(),
        };
        assert!(inconsistent.capture_diagnostic(20).is_err());
        let mut wrong_window = EndedPaneReceipt {
            identity: receipt.identity.clone(),
            encoded: encoded.clone(),
            option: OPTION,
            window_id: receipt.window_id.clone(),
            name: "ended".into(),
        };
        wrong_window.window_id.push('0');
        assert!(wrong_window.capture_diagnostic(20).is_err());
        let mut changed = identity;
        changed.nonce = uuid::Uuid::new_v4();
        run(&[
            "set-option",
            "-t",
            &born.session_id,
            OPTION,
            &changed.encode().unwrap(),
        ]);
        assert!(
            receipt.capture_diagnostic(20).is_err(),
            "changed receipts must refuse"
        );
        run(&["kill-server"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while crate::process::process_birth_is_live(born.server.pid, &born.server.birth).unwrap() {
            assert!(
                std::time::Instant::now() < deadline,
                "private server must exit before replacement"
            );
            std::thread::yield_now();
        }
        let replacement = create();
        assert!(
            replacement.server.pid != born.server.pid
                || replacement.server.birth != born.server.birth
        );
        run(&[
            "set-option",
            "-t",
            &replacement.session_id,
            OPTION,
            &encoded,
        ]);
        assert!(
            receipt.capture_diagnostic(20).is_err(),
            "a restarted private server cannot satisfy the old receipt"
        );
    }

    #[test]
    fn diagnostic_pid_fallback_never_relaxes_live_snapshots() {
        for (dead, diagnostic_allowed) in [("0", false), ("1", true)] {
            let snapshot = format!("$1\t%2\t\t{dead}\tcat\trecord\tagent\t@3\n");
            assert_eq!(
                parse_diagnostic_snapshot(&snapshot).is_ok(),
                diagnostic_allowed
            );
            assert!(parse_snapshot(&snapshot).is_err());
        }
        assert!(parse_diagnostic_snapshot("$1\t%2\tinvalid\t1\tcat\trecord\tagent\t@3\n").is_err());
    }

    #[test]
    fn live_inventory_never_promotes_a_pidless_dead_neighbor() {
        let ended = "$1\t%1\t\t1\tcat\trecord\tagent\t@3\n";
        let live = "$1\t%2\t42\t0\tcat\trecord\tagent\t@3\n";
        let (panes, encoded, kind) = parse_snapshot(&format!("{ended}{live}")).unwrap();
        assert_eq!((encoded.as_str(), kind.as_str()), ("record", "agent"));
        assert_eq!(panes.len(), 1);
        assert_eq!(
            (panes[0].pane_id.as_str(), panes[0].pid, panes[0].dead),
            ("%2", 42, false)
        );
        assert!(parse_snapshot(ended).is_err());
        for (dead, pid, record, window) in [
            ("0", "", "record", "@3"),
            ("1", "invalid", "record", "@3"),
            ("1", " ", "record", "@3"),
            ("1", "", "changed", "@3"),
            ("1", "", "record", "invalid"),
        ] {
            let unreadable = format!("$1\t%1\t{pid}\t{dead}\tcat\t{record}\tagent\t{window}\n");
            assert!(parse_snapshot(&format!("{unreadable}{live}")).is_err());
        }
    }

    #[test]
    fn bound_status_metadata_allows_only_a_native_empty_dead_pid() {
        let birth = crate::process::ProcessBirthIdentity {
            boot_id: "fixture-boot".into(),
            start_id: "fixture-start".into(),
        };
        let identity = Identity {
            server: crate::session::TmuxServerIdentity {
                socket: "/tmp/bound-status-fixture".into(),
                pid: 99,
                birth: birth.clone(),
            },
            session_id: "$1".into(),
            pane_id: "%2".into(),
            pid: 42,
            birth,
            nonce: uuid::Uuid::from_u128(42),
        };
        let encoded = identity.encode().unwrap();
        let name = format!("{}bound_status", super::super::SESSION_PREFIX);
        for (dead, pid, session, pane, readable) in [
            ("0", "42", "$1", "%2", true),
            ("1", "42", "$1", "%2", true),
            ("1", "", "$1", "%2", true),
            ("0", "", "$1", "%2", false),
            ("1", "43", "$1", "%2", false),
            ("1", "invalid", "$1", "%2", false),
            ("1", " ", "$1", "%2", false),
            ("1", "0", "$1", "%2", false),
            ("1", "", "$9", "%2", false),
            ("1", "", "$1", "%9", false),
        ] {
            let row = format!(
                "binding={encoded}|{name}|{session}|{pane}|agent|0|0|{dead}|80|24|cat|cat|{pid}\n"
            );
            let metadata = super::super::parse_pane_metadata(&row);
            assert_eq!(
                metadata.contains_key(&name),
                readable,
                "dead={dead} pid={pid:?} session={session} pane={pane}"
            );
            if let Some(metadata) = metadata.get(&name) {
                assert_eq!(metadata.pane_pid, pid.parse().ok());
                assert_eq!(metadata.pane_dead, dead == "1");
            }
        }
    }

    #[test]
    fn ended_receipt_recovers_the_recorded_pane_not_its_live_neighbor() {
        use super::super::test_helpers::{pane_field, require_tmux};
        require_tmux!();
        let (guard, born) = newborn_fixture();
        born.record(guard.name()).unwrap();
        let live = ended_receipt(guard.name(), OPTION).unwrap();
        assert!(live.capture_diagnostic(20).is_err());
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &born.pane_id,
            "remain-on-exit",
            "on",
        ]);
        tmux(&[
            "send-keys",
            "-l",
            "-t",
            &born.pane_id,
            "ENDED_LOOKUP_MARKER",
        ]);
        tmux(&["send-keys", "-t", &born.pane_id, "Enter", "C-d"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pane_field(&born.pane_id, "#{pane_dead}") != "1" {
            assert!(std::time::Instant::now() < deadline, "owned pane must end");
            std::thread::yield_now();
        }
        let neighbor = tmux(&[
            "split-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &born.pane_id,
            "sh",
            "-c",
            "printf AUX_NOT_DIAGNOSTIC; exec cat",
        ]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !tmux(&["capture-pane", "-p", "-t", &neighbor]).contains("AUX_NOT_DIAGNOSTIC") {
            assert!(
                std::time::Instant::now() < deadline,
                "neighbor must produce its marker"
            );
            std::thread::yield_now();
        }
        tmux(&["select-pane", "-t", &neighbor]);
        let recovered = ended_receipt(guard.name(), OPTION).unwrap();
        assert_eq!(recovered.identity, live.identity);
        assert_eq!(recovered.window_id, live.window_id);
        let diagnostic = recovered.capture_diagnostic(20).unwrap();
        assert!(diagnostic.contains("ENDED_LOOKUP_MARKER"));
        assert!(!diagnostic.contains("AUX_NOT_DIAGNOSTIC"));
    }

    #[test]
    fn birth_read_errors_do_not_become_normal_ended_publications() {
        let errors = [
            (PublicationUnconfirmed("fixture".into()).into(), true),
            (
                binding_error("pane or tmux server process was replaced"),
                true,
            ),
            (Refusal::Request("refused input".into()).into(), false),
            (
                std::io::Error::from(std::io::ErrorKind::PermissionDenied).into(),
                false,
            ),
            (
                std::io::Error::from(std::io::ErrorKind::InvalidData).into(),
                false,
            ),
            (
                anyhow::anyhow!("process membership unavailable").context("native birth read"),
                false,
            ),
            (
                anyhow::anyhow!(PublicationUnconfirmed("fixture".into()).to_string()),
                false,
            ),
        ];
        for (error, allowed) in errors {
            assert_eq!(
                may_recheck_ended_after_publication(&error),
                allowed,
                "{error:#}"
            );
        }
    }

    #[test]
    fn an_ended_unbound_newborn_never_becomes_an_adoption_hint() {
        use super::super::test_helpers::{pane_field, require_tmux};
        require_tmux!();
        let _home = crate::session::test_support::isolate_app_dir();
        let (guard, born) = newborn_fixture();
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &born.pane_id,
            "remain-on-exit",
            "on",
        ]);
        tmux(&["send-keys", "-t", &born.pane_id, "C-d"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pane_field(&born.pane_id, "#{pane_dead}") != "1"
            || crate::process::process_birth_identity(born.pid)
                .unwrap()
                .is_some()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "original pane did not end"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            born.record(guard.name()).unwrap(),
            CreationState::EndedUnbound
        );
        assert!(Session::from_name(guard.name()).exists_live());
        assert!(pane_field(&born.pane_id, "#{@aoe_agent_pane}").is_empty());
        assert!(born.record_tool_diagnostic(guard.name()).is_err());
        let session = Session::from_name(guard.name()).with_agent_tool("cat");
        assert!(session
            .pane_target(None, &TmuxCommandDeadline::new())
            .is_err());
        tmux(&["respawn-pane", "-k", "-t", &born.pane_id, "cat"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pane_field(&born.pane_id, "#{pane_dead}") != "0" {
            assert!(
                std::time::Instant::now() < deadline,
                "replacement did not start"
            );
            std::thread::yield_now();
        }
        assert!(session
            .pane_target(None, &TmuxCommandDeadline::new())
            .is_err());
        assert!(pane_field(&born.pane_id, "#{@aoe_agent_pane}").is_empty());
        tmux(&[
            "set-environment",
            "-u",
            "-t",
            &born.session_id,
            CREATION_KEY,
        ]);
        assert!(born.verify_unbound_origin().is_err());
    }

    #[test]
    fn a_fast_exit_keeps_the_created_session_without_live_authority() {
        use super::super::test_helpers::{require_tmux, TmuxTestSession};
        require_tmux!();
        let _home = crate::session::test_support::isolate_app_dir();
        let dir = tempfile::tempdir().unwrap();
        let guard = TmuxTestSession::new("fast_exit_creation");
        let session = Session::from_name(guard.name()).with_agent_tool("sh");
        session
            .create(dir.path().to_str().unwrap(), Some("exit 0"), "default")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !session.is_pane_dead() {
            assert!(
                std::time::Instant::now() < deadline,
                "fast command did not exit"
            );
            std::thread::yield_now();
        }
        assert!(session.exists_live());
        assert!(session
            .pane_target(None, &TmuxCommandDeadline::new())
            .is_err());
    }

    #[test]
    fn newborn_receipt_rejects_missing_malformed_or_foreign_creation_identity() {
        let nonce = uuid::Uuid::new_v4();
        let foreign = uuid::Uuid::new_v4();
        for output in [
            String::new(),
            format!("11\t/tmp/socket\t$2\t%3\t22\t{foreign}\n"),
            format!("11\t/tmp/socket\tbad-session\t%3\t22\t{nonce}\n"),
            format!("11\t/tmp/socket\t$2\tbad-pane\t22\t{nonce}\n"),
            format!("11\trelative/socket\t$2\t%3\t22\t{nonce}\n"),
        ] {
            assert!(Newborn::from_output(output.as_bytes(), nonce).is_err());
        }
    }

    fn newborn_fixture() -> (super::super::test_helpers::TmuxTestSession, Newborn) {
        let guard = super::super::test_helpers::TmuxTestSession::new("agent_newborn_fence");
        let nonce = uuid::Uuid::new_v4();
        let output = TmuxCommandDeadline::new()
            .run(super::super::tmux_query_command().args([
                "new-session",
                "-d",
                "-P",
                "-F",
                &creation_format(),
                "-e",
                &format!("{CREATION_KEY}={nonce}"),
                "-s",
                guard.name(),
                "cat",
            ]))
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt = Newborn::from_output(&output.stdout, nonce).unwrap();
        (guard, receipt)
    }

    #[test]
    fn failed_newborn_cleanup_owns_the_session_even_after_its_pane_dies() {
        use super::super::test_helpers::{pane_field, require_tmux, TmuxTestSession};
        require_tmux!();
        let sentinel = TmuxTestSession::new("agent_newborn_sentinel");
        tmux(&["new-session", "-d", "-s", sentinel.name(), "cat"]);
        let (guard, receipt) = newborn_fixture();
        tmux(&[
            "set-option",
            "-w",
            "-t",
            &receipt.pane_id,
            "remain-on-exit",
            "on",
        ]);
        tmux(&["send-keys", "-t", &receipt.pane_id, "C-d"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pane_field(&receipt.pane_id, "#{pane_dead}") != "1" {
            assert!(
                std::time::Instant::now() < deadline,
                "owned pane did not exit"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            receipt.record(guard.name()).unwrap(),
            CreationState::EndedUnbound
        );
        let recording = receipt.record_tool_diagnostic(guard.name());
        assert!(recording.is_err());
        let failure = receipt.finish(guard.name(), recording).unwrap_err();
        assert!(
            failure
                .to_string()
                .contains("removed the original creation session"),
            "{failure:#}"
        );
        assert!(!Session::from_name(guard.name()).exists_live());
        assert!(Session::from_name(sentinel.name()).exists_live());
    }

    #[test]
    fn newborn_cleanup_refuses_replacement_nonce_loss_and_wrong_server() {
        use super::super::test_helpers::{require_tmux, TmuxTestSession};
        require_tmux!();
        let sentinel = TmuxTestSession::new("agent_newborn_keep_server");
        tmux(&["new-session", "-d", "-s", sentinel.name(), "cat"]);
        let (guard, receipt) = newborn_fixture();
        let mut wrong_server = receipt.clone();
        wrong_server.server.socket.push_str(".foreign");
        assert!(wrong_server.cleanup().is_err());
        let mut wrong_birth = receipt.clone();
        wrong_birth.server.pid = std::process::id();
        assert!(wrong_birth.cleanup().is_err());
        assert!(Session::from_name(guard.name()).exists_live());
        tmux(&[
            "set-environment",
            "-u",
            "-t",
            &receipt.session_id,
            CREATION_KEY,
        ]);
        assert!(
            receipt.record(guard.name()).is_err(),
            "recording must still require the creation nonce"
        );
        assert!(receipt.cleanup().is_err());
        assert!(Session::from_name(guard.name()).exists_live());
        tmux(&["kill-session", "-t", &receipt.session_id]);
        tmux(&["new-session", "-d", "-s", guard.name(), "cat"]);
        let failure: Result<()> =
            receipt.finish(guard.name(), Err(anyhow::anyhow!("forced setup failure")));
        assert!(failure
            .unwrap_err()
            .to_string()
            .contains("cleanup refused or unconfirmed"));
        assert!(
            Session::from_name(guard.name()).exists_live(),
            "same-name replacement must survive"
        );
        assert!(Session::from_name(sentinel.name()).exists_live());
    }

    #[test]
    fn legacy_adoption_requires_one_identity_match_not_pane_order() {
        let shell = pane("%4", 101, "zsh");
        let agent = pane("%9", 202, "pi");
        let mut dead = agent.clone();
        dead.dead = true;
        for (panes, pid, expected) in [
            (vec![shell.clone(), agent.clone()], None, Some("%9")),
            (vec![agent.clone(), shell.clone()], None, Some("%9")),
            (vec![shell.clone()], None, None),
            (vec![agent.clone(), pane("%10", 303, "pi")], None, None),
            (vec![dead], None, None),
            (vec![pane("%11", 404, "spin")], None, None),
            (vec![pane("%11", 404, "")], None, None),
            // A recorded PID is authoritative: a tool-name match cannot replace it.
            (vec![shell.clone(), agent.clone()], Some(777), Some("%4")),
            (vec![agent.clone()], Some(777), None),
            (vec![shell.clone(), pane("%10", 101, "pi")], Some(777), None),
        ] {
            let selected = select_legacy(
                "fixture",
                &panes,
                "pi",
                pid,
                |root, child| root == child || (root == 101 && child == 777),
                |_| Some(Vec::new()),
            );
            match expected {
                Some(id) => assert_eq!(selected.unwrap().0.pane_id, id),
                None => {
                    let error = selected.unwrap_err().to_string();
                    assert!(error.contains("fixture"));
                    assert!(error.contains("restart"));
                }
            }
        }
    }

    /// A real legacy session whose agent runs under a wrapper from `<tool>/versions/<version>`,
    /// so the pane's command never names the tool.
    #[test]
    fn legacy_session_adopts_a_versioned_agent_under_a_wrapper_once() {
        use super::super::test_helpers::{
            pane_field, require_tmux, settle_server, TmuxTestSession,
        };
        require_tmux!();
        let wait_for_agent = |pane: &str| {
            let pid = pane_field(pane, "#{pane_pid}").parse().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !crate::process::process_tree_programs(pid, 64, deadline).is_some_and(|tree| {
                tree.iter().any(|program| {
                    program
                        .argv0
                        .as_deref()
                        .is_some_and(|argv0| argv0.ends_with("/9.9.9"))
                })
            }) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{pane} never started the agent"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_ne!(pane_field(pane, "#{pane_current_command}"), "fixturetool");
        };
        let root = tempfile::tempdir().unwrap();
        let versions = root.path().join("fixturetool").join("versions");
        std::fs::create_dir_all(&versions).unwrap();
        let agent = versions.join("9.9.9");
        // A multicall coreutils (NixOS) cannot run as `9.9.9`, so fall back to bash.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let on_path =
            |name: &'static str| std::env::split_paths(&path).map(move |dir| dir.join(name));
        let (_, args) = ["/bin/cat", "/usr/bin/cat"]
            .into_iter()
            .map(std::path::PathBuf::from)
            .chain(on_path("cat"))
            .map(|path| (path, ""))
            .chain(on_path("bash").map(|path| (path, " -c \"read -r line\"")))
            .find(|(candidate, args)| {
                // Store copies are read-only, so a failed candidate cannot be overwritten.
                let _ = std::fs::remove_file(&agent);
                std::fs::copy(candidate, &agent).is_ok()
                    && std::process::Command::new(&agent)
                        .args(
                            (!args.is_empty())
                                .then_some(["-c", "true"])
                                .into_iter()
                                .flatten(),
                        )
                        .stdin(std::process::Stdio::null())
                        .status()
                        .is_ok_and(|status| status.success())
            })
            .expect("cat or bash runs under another name");
        let command = format!(
            "sh -c 'printf AGENT_ONLY; {}{args}; exit 0'",
            agent.display()
        );
        for agents in 1..=2 {
            settle_server();
            let guard = TmuxTestSession::new(&format!("{}versioned", super::super::SESSION_PREFIX));
            let first = tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                guard.name(),
                "-x",
                "80",
                "-y",
                "24",
                &command,
            ]);
            tmux(&["set-option", "-t", guard.name(), "@aoe_kind", "agent"]);
            wait_for_agent(&first);
            if agents == 2 {
                let second = tmux(&[
                    "new-window",
                    "-d",
                    "-t",
                    guard.name(),
                    "-P",
                    "-F",
                    "#{pane_id}",
                    &command,
                ]);
                wait_for_agent(&second);
            }
            let session = Session::from_name(guard.name()).with_agent_tool("fixturetool");
            let result = session.try_capture_pane(20);
            if agents == 2 {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("multiple matching panes"), "{error}");
                let binding = format!("#{{{OPTION}}}");
                assert!(tmux(&["display-message", "-p", "-t", &first, &binding]).is_empty());
                continue;
            }
            assert!(result.unwrap().contains("AGENT_ONLY"));
            assert!(!tmux(&[
                "display-message",
                "-p",
                "-t",
                &first,
                &format!("#{{{OPTION}}}")
            ])
            .is_empty());
            let reason = tmux(&[
                "display-message",
                "-p",
                "-t",
                &first,
                &format!("#{{{REASON_OPTION}}}"),
            ]);
            assert!(
                reason.contains("re-adopted on unique agent-process match"),
                "{reason}"
            );
            // The published binding keeps resolving.
            assert!(session.try_capture_pane(20).unwrap().contains("AGENT_ONLY"));
        }
    }

    fn program(argv0: &str, executable: &str) -> crate::process::ProcessProgram {
        crate::process::ProcessProgram {
            argv0: (!argv0.is_empty()).then(|| argv0.into()),
            executable: (!executable.is_empty()).then(|| executable.into()),
        }
    }

    /// Trees copied from legacy sessions whose `pane_current_command` is a process title.
    #[test]
    fn legacy_adoption_finds_the_agent_in_the_pane_process_tree() {
        const CLAUDE: &str = "/Users/u/.local/share/claude/versions/2.1.355";
        const PI: &str = "/nix/store/h-pi-bolt-core-jit-1.4.9/libexec/pi-bolt/pi";
        let wrapper = || {
            vec![
                program("bash", "/bin/bash"),
                program("ledger", "/Users/u/.nix-profile/bin/ledger"),
                program(
                    "/nix/store/h-python/bin/python3.11",
                    "/nix/store/h-python/bin/python3.11",
                ),
            ]
        };
        let claude_tree = || {
            let mut tree = wrapper();
            tree.push(program(CLAUDE, CLAUDE));
            tree
        };
        // A title rewritten into argv[0] still leaves the executable path.
        let retitled_tree = || {
            let mut tree = wrapper();
            tree.push(program("2.1.355", CLAUDE));
            tree
        };
        let pi_tree = || {
            let mut tree = wrapper();
            tree.push(program(PI, PI));
            tree.push(program("node", "/nix/store/h-node/bin/node"));
            tree
        };
        let near_misses = || {
            let mut tree = wrapper();
            for (argv0, executable) in [
                (
                    "/Users/u/.headroom/bin/claude-personal-sub-headroom-ledger",
                    "",
                ),
                (
                    "/u/hooks/bin/pi-ic-darwin-arm64",
                    "/u/hooks/bin/pi-ic-darwin-arm64",
                ),
                ("/u/.local/share/other/versions/2.1.355", ""),
                ("/u/.local/share/claude/2.1.355", ""),
                ("claude-helper", ""),
            ] {
                tree.push(program(argv0, executable));
            }
            tree
        };
        let trees = |root: u32| match root {
            1 => Some(claude_tree()),
            2 => Some(retitled_tree()),
            3 => Some(pi_tree()),
            4 => Some(near_misses()),
            5 => Some(wrapper()),
            _ => None,
        };
        let mut dead = pane("%2", 1, "2.1.355");
        dead.dead = true;
        let cases: [(&str, Vec<Candidate>, Option<(&str, LegacyMatch)>, &str); 11] = [
            (
                "claude",
                vec![pane("%1", 1, "2.1.355")],
                Some(("%1", LegacyMatch::Process)),
                "",
            ),
            (
                "claude",
                vec![pane("%1", 2, "2.1.355")],
                Some(("%1", LegacyMatch::Process)),
                "",
            ),
            (
                "pi",
                vec![pane("%1", 3, "pi-bin")],
                Some(("%1", LegacyMatch::Process)),
                "",
            ),
            (
                "claude",
                vec![pane("%1", 5, "zsh"), pane("%2", 1, "2.1.355")],
                Some(("%2", LegacyMatch::Process)),
                "",
            ),
            // The pane title still wins before any tree is read.
            (
                "claude",
                vec![pane("%1", 9, "claude")],
                Some(("%1", LegacyMatch::Tool)),
                "",
            ),
            (
                "claude",
                vec![pane("%1", 4, "2.1.355")],
                None,
                "no matching pane",
            ),
            (
                "pi",
                vec![pane("%1", 1, "2.1.355")],
                None,
                "no matching pane",
            ),
            (
                "claude",
                vec![dead, pane("%3", 5, "zsh")],
                None,
                "no matching pane",
            ),
            (
                "claude",
                vec![pane("%1", 1, "2.1.355"), pane("%2", 2, "2.1.355")],
                None,
                "multiple matching panes",
            ),
            (
                "claude",
                vec![pane("%1", 9, "claude"), pane("%2", 1, "2.1.355")],
                None,
                "multiple matching panes",
            ),
            (
                "claude",
                vec![pane("%1", 1, "2.1.355"), pane("%2", 8, "zsh")],
                None,
                "pane process tree unreadable",
            ),
        ];
        for (tool, panes, expected, refusal) in cases {
            let selected = select_legacy("fixture", &panes, tool, None, |_, _| false, trees);
            match expected {
                Some((id, kind)) => {
                    let (pane, matched) = selected.unwrap();
                    assert_eq!(
                        (pane.pane_id.as_str(), matched),
                        (id, kind),
                        "{tool} {panes:?}"
                    );
                }
                None => {
                    let error = selected.unwrap_err().to_string();
                    assert!(error.contains(refusal), "{tool} {panes:?}: {error}");
                    assert!(error.contains("restart"));
                }
            }
        }
        // Neither an unknown tool nor a recorded PID reads a process tree.
        let panes = [pane("%1", 1, "2.1.355")];
        let unread =
            |_: u32| -> Option<Vec<crate::process::ProcessProgram>> { panic!("process tree read") };
        assert!(select_legacy("fixture", &panes, "", None, |_, _| false, unread).is_err());
        assert!(select_legacy("fixture", &panes, "claude", Some(7), |_, _| false, unread).is_err());
    }
}
