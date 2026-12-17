//! Agent-pane identity and fail-closed legacy selection.

use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};

use super::{Session, SessionKind, TmuxCommandDeadline};

pub(super) const OPTION: &str = "@aoe_agent_pane";
pub(super) const ENDED_OPTION: &str = "@aoe_ended_pane";
const REASON_OPTION: &str = "@aoe_agent_pane_reason";
pub(super) const SNAPSHOT_FORMAT: &str = "#{session_id}\t#{pane_id}\t#{pane_pid}\t#{pane_dead}\t#{pane_current_command}\t#{@aoe_agent_pane}\t#{@aoe_kind}\t#{window_id}";

/// Unknown classifications stay conservative without becoming a cached agent verdict.
#[derive(Default)]
pub(crate) struct PreviewClassification {
    guarded: Option<bool>,
    attempted: Option<std::time::Instant>,
}

impl PreviewClassification {
    pub(crate) fn guarded(&self) -> bool {
        self.guarded.unwrap_or(true)
    }

    pub(crate) fn retry_due(&self, now: std::time::Instant, refresh_ms: u64) -> bool {
        self.guarded.is_none()
            && self.attempted.is_none_or(|at| {
                now.saturating_duration_since(at)
                    >= std::time::Duration::from_millis(
                        refresh_ms.max(super::GUARDED_PREVIEW_INTERVAL_MS),
                    )
            })
    }

    pub(crate) fn observe(&mut self, now: std::time::Instant, result: Option<bool>) {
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
            .ok_or_else(|| anyhow::anyhow!("original tmux server is absent"))?;
        let birth = crate::process::process_birth_identity(pid)?
            .ok_or_else(|| anyhow::anyhow!("original tmux server birth is unavailable"))?;
        let identity = Self {
            server: crate::session::TmuxServerIdentity { socket, pid, birth },
            session_id: pane.session_id.clone(),
            pane_id: pane.pane_id.clone(),
            pid: pane.pid,
            birth: crate::process::process_birth_identity(pane.pid)?
                .ok_or_else(|| anyhow::anyhow!("pane process birth is unavailable"))?,
            nonce: uuid::Uuid::new_v4(),
        };
        identity.check_births()?;
        Ok(identity)
    }

    fn check_births(&self) -> Result<()> {
        anyhow::ensure!(
            crate::process::process_birth_is_live(self.server.pid, &self.server.birth)?
                && crate::process::process_birth_is_live(self.pid, &self.birth)?,
            "pane or tmux server process was replaced"
        );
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
}

#[derive(Debug, thiserror::Error)]
#[error("Pane unavailable for session '{name}': {reason}; restart the session to record its agent-pane binding")]
struct Unavailable {
    name: String,
    reason: String,
    agent: bool,
}

fn unavailable(name: &str, reason: impl std::fmt::Display, agent: bool) -> anyhow::Error {
    Unavailable {
        name: name.into(),
        reason: reason.to_string(),
        agent,
    }
    .into()
}

fn unavailable_with_cause(name: &str, error: anyhow::Error, agent: bool) -> anyhow::Error {
    let reason = format!("{error:#}");
    error.context(Unavailable {
        name: name.into(),
        reason,
        agent,
    })
}

#[derive(Debug, thiserror::Error)]
#[error("stored agent-pane tuple is stale: the original pane is absent or dead")]
struct OriginalPaneNotRunning;

pub(crate) fn is_not_running(error: &anyhow::Error) -> bool {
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

/// Reconcile an Error explanation from an exact retained dead tuple, never live evidence.
pub(super) fn confirms_retained_dead_pane(
    name: &str,
    metadata: &super::PaneMetadata,
    deadline: &TmuxCommandDeadline,
) -> Result<bool> {
    if !metadata.pane_dead {
        return Ok(false);
    }
    let (panes, encoded, _) = snapshot(name, deadline)?;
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
        || metadata.pane_pid != Some(identity.pid)
        || !original_server_matches(&identity, deadline)?
    {
        return Ok(false);
    }
    Ok(panes.iter().any(|pane| {
        pane.dead
            && pane.session_id == identity.session_id
            && pane.pane_id == identity.pane_id
            && pane.pid == identity.pid
    }) && original_server_matches(&identity, deadline)?)
}

pub(crate) fn is_refusal(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<Unavailable>()
        .is_some_and(|error| error.agent)
}

impl Target {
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
        self.run_if_inner(commands, additional, deadline, false)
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
        .map_err(|error| unavailable_with_cause(&self.name, error, self.is_bound_agent()))
    }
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
        "identity changed or tmux effect failed"
    );
    Ok(())
}

fn run_guarded(
    socket: Option<&str>,
    pane: &str,
    condition: &str,
    commands: &[Vec<String>],
    deadline: &TmuxCommandDeadline,
    refusal_scope: Option<(&str, &str)>,
) -> Result<std::process::Output> {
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
        let binding = self
            .identity
            .condition_at(self.option, Some(&self.encoded), true);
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
        // The dead process birth cannot be rechecked. PID reuse is an accepted diagnostic-only
        // residual; the original server birth and non-reused pane ID still fence this receipt.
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
    let (panes, encoded, _) = snapshot_at_option(name, option, &deadline)?;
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
                && pane.pid == identity.pid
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
    parse_snapshot(&String::from_utf8_lossy(&output.stdout))
}

fn parse_snapshot(output: &str) -> Result<(Vec<Candidate>, String, String)> {
    let mut panes = Vec::new();
    let mut state = None;
    for line in output.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        anyhow::ensure!(fields.len() == 8, "invalid pane snapshot");
        let current = (fields[5].to_owned(), fields[6].to_owned());
        anyhow::ensure!(
            state.as_ref().is_none_or(|old| old == &current),
            "inconsistent pane binding snapshot"
        );
        state = Some(current);
        anyhow::ensure!(
            crate::session::launch_identity::valid_pane_id(fields[1])
                && matches!(fields[3], "0" | "1")
                && fields[7]
                    .strip_prefix('@')
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit())),
            "invalid pane identity"
        );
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
    let (encoded, kind) = state.ok_or_else(|| anyhow::anyhow!("no session panes"))?;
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
    let mut agent = hint.is_some() || name.starts_with(super::SESSION_PREFIX);
    let result: Result<Target> = (|| {
        let (panes, encoded, kind) = snapshot(name, deadline)?;
        let marker = SessionKind::from_marker(&kind);
        anyhow::ensure!(kind.is_empty() || marker.is_some(), "unknown session kind");
        agent = !encoded.is_empty()
            || hint.is_some()
            || marker == Some(SessionKind::Agent)
            || (kind.is_empty() && name.starts_with(super::SESSION_PREFIX));
        let target = if !encoded.is_empty() {
            let identity = Identity::decode(&encoded)?;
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
                None => bail!("stored agent-pane tuple is stale"),
            };
            Target {
                identity,
                window_id: pane.window_id.clone(),
                encoded: Some(encoded),
                name: name.into(),
            }
        } else if agent {
            if let Some((pid, birth)) = hint.and_then(|hint| hint.process.as_ref()) {
                anyhow::ensure!(
                    crate::process::process_birth_is_live(*pid, birth)?,
                    "recorded agent PID is stale"
                );
            }
            let tool = hint.map_or("", |hint| hint.tool.as_str());
            let pid = hint.and_then(|hint| hint.process.as_ref().map(|(pid, _)| *pid));
            let pane = select_legacy(name, &panes, tool, pid, contains_pid)
                .context("binding absent (legacy or lost with tmux server)")?;
            let identity = Identity::capture(pane, deadline)?;
            let encoded = identity.encode()?;
            let matched = if pid.is_some() { "PID" } else { "agent-tool" };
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
            .ok_or_else(|| anyhow::anyhow!("requested pane is not in this session"))?;
            Target {
                identity: Identity::capture(pane, deadline)?,
                window_id: pane.window_id.clone(),
                encoded: None,
                name: name.into(),
            }
        };
        anyhow::ensure!(
            explicit.is_none_or(|id| id == target.identity.pane_id),
            "requested pane is not the bound agent pane"
        );
        target.identity.check_births()?;
        Ok(target)
    })();
    result.map_err(|e| {
        let reason = format!("{e:#}");
        tracing::warn!(target: "session.status", session = name, %reason, "agent-pane binding refused");
        unavailable_with_cause(name, e, agent)
    })
}

struct Publication<'a> {
    nonce: Option<uuid::Uuid>,
    window_id: Option<&'a str>,
    option: &'static str,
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
    anyhow::ensure!(
        output.status.success()
            && output.stderr.is_empty()
            && String::from_utf8_lossy(&output.stdout).trim() == nonce,
        "binding changed before publication for session '{name}'"
    );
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

    fn identity(&self) -> Result<Identity> {
        Ok(Identity {
            server: self.server.clone(),
            session_id: self.session_id.clone(),
            pane_id: self.pane_id.clone(),
            pid: self.pid,
            birth: crate::process::process_birth_identity(self.pid)?
                .ok_or_else(|| anyhow::anyhow!("newborn pane birth is unavailable"))?,
            nonce: self.nonce,
        })
    }

    pub fn record(&self, name: &str) -> Result<()> {
        let identity = self.identity()?;
        publish(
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
        )
    }

    pub fn record_tool_diagnostic(&self, name: &str) -> Result<()> {
        let deadline = TmuxCommandDeadline::new();
        let identity = self.identity()?;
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

pub(super) fn select_legacy<'a>(
    session: &str,
    panes: &'a [Candidate],
    tool: &str,
    known_pid: Option<u32>,
    contains_pid: impl Fn(u32, u32) -> bool,
) -> Result<&'a Candidate> {
    let mut found = None;
    for pane in panes.iter().filter(|pane| !pane.dead) {
        let matches = match known_pid {
            Some(pid) => contains_pid(pane.pid, pid),
            None => tool_matches(tool, &pane.command),
        };
        if matches {
            if found.is_some() {
                bail!("Cannot bind agent pane for session '{session}': multiple matching panes; restart the session to record its agent-pane binding");
            }
            found = Some(pane);
        }
    }
    found.ok_or_else(|| anyhow::anyhow!("Cannot bind agent pane for session '{session}': no matching pane; restart the session to record its agent-pane binding"))
}

fn tool_matches(tool: &str, command: &str) -> bool {
    let command = std::path::Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if tool.is_empty() || command.is_empty() {
        return false;
    }
    command == tool
        || crate::agents::get_agent(tool).is_some_and(|agent| agent.aliases.contains(&command))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(old.run(&[capture], &TmuxCommandDeadline::new()).is_err());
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
        tmux(&["respawn-pane", "-k", "-t", &agent, "sh"]);
        wait_for_pane_command(&agent, "sh");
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
        tmux(&["respawn-pane", "-k", "-t", &receipt.pane_id, "true"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pane_field(&receipt.pane_id, "#{pane_dead}") != "1" {
            assert!(
                std::time::Instant::now() < deadline,
                "owned pane did not exit"
            );
            std::thread::yield_now();
        }
        let recording = receipt.record(guard.name());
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
            let selected = select_legacy("fixture", &panes, "pi", pid, |root, child| {
                root == child || (root == 101 && child == 777)
            });
            match expected {
                Some(id) => assert_eq!(selected.unwrap().pane_id, id),
                None => {
                    let error = selected.unwrap_err().to_string();
                    assert!(error.contains("fixture"));
                    assert!(error.contains("restart"));
                }
            }
        }
    }
}
