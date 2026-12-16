//! Agent-pane identity and fail-closed legacy selection.

use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};

use super::{Session, SessionKind, TmuxCommandDeadline};

pub(super) const OPTION: &str = "@aoe_agent_pane";
const REASON_OPTION: &str = "@aoe_agent_pane_reason";
pub(super) const SNAPSHOT_FORMAT: &str = "#{session_id}\t#{pane_id}\t#{pane_pid}\t#{pane_dead}\t#{pane_current_command}\t#{@aoe_agent_pane}\t#{@aoe_kind}";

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
            identity.session_id.strip_prefix('$').is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                && crate::session::launch_identity::valid_pane_id(&identity.pane_id)
                && identity.pid > 1 && identity.server.pid > 1,
            "invalid agent-pane binding"
        );
        Ok(identity)
    }

    fn encode(&self) -> Result<String> {
        Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?))
    }

    fn capture(pane: &Candidate) -> Result<Self> {
        let identity = Self {
            server: super::ToolSession::server_identity()?,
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
        let mut fields = vec![
            ("pid", self.server.pid.to_string()),
            ("socket_path", self.server.socket.clone()),
            ("session_id", self.session_id.clone()),
            ("pane_id", self.pane_id.clone()),
            ("pane_pid", self.pid.to_string()),
            ("pane_dead", "0".into()),
        ];
        if let Some(encoded) = encoded {
            fields.push((OPTION, encoded.into()));
        }
        fields.into_iter().fold("1".into(), |condition, (field, value)| {
            let value = Session::tmux_format_literal(&value);
            format!("#{{&&:{condition},#{{==:#{{{field}}},{value}}}}}")
        })
    }
}

pub(super) struct Target {
    pub identity: Identity,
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
    Unavailable { name: name.into(), reason: reason.to_string(), agent }.into()
}

pub(crate) fn is_refusal(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Unavailable>().is_some_and(|error| error.agent)
}

impl Target {
    pub fn is_bound_agent(&self) -> bool { self.encoded.is_some() }

    pub fn refusal(&self, reason: impl std::fmt::Display) -> anyhow::Error {
        unavailable(&self.name, reason, self.is_bound_agent())
    }

    pub fn preview_targets(&self, deadline: &TmuxCommandDeadline) -> Result<Vec<Self>> {
        let args = ["list-panes", "-t", &self.identity.pane_id, "-F", SNAPSHOT_FORMAT].map(str::to_owned).to_vec();
        let output = self.run(&[args], deadline)?;
        let (panes, _, _) = parse_snapshot(&String::from_utf8_lossy(&output.stdout))?;
        panes.into_iter().map(|pane| {
            anyhow::ensure!(pane.session_id == self.identity.session_id, "preview pane left the agent session");
            Ok(Self { identity: Identity::capture(&pane)?, encoded: self.encoded.clone(), name: self.name.clone() })
        }).collect()
    }

    /// Each effect gets its own server-side guard, including the final acknowledgement.
    pub fn run(&self, commands: &[Vec<String>], deadline: &TmuxCommandDeadline) -> Result<std::process::Output> {
        self.run_if(commands, "1", deadline)
    }

    pub fn run_if(&self, commands: &[Vec<String>], additional: &str, deadline: &TmuxCommandDeadline) -> Result<std::process::Output> {
        self.identity.check_births().map_err(|e| self.refusal(e))?;
        let binding = self.identity.condition(self.encoded.as_deref());
        let condition = format!("#{{&&:{binding},{additional}}}");
        run_guarded(&self.identity.pane_id, &condition, commands, deadline)
            .map_err(|e| self.refusal(e))
    }
}

fn command_arg(value: &str) -> String {
    // Escape the command parser, not the effect's later format expansion.
    let mut quoted = String::from("\"");
    for ch in value.chars() {
        if matches!(ch, '\\' | '"' | '$') { quoted.push('\\'); }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

fn run_guarded(pane: &str, condition: &str, commands: &[Vec<String>], deadline: &TmuxCommandDeadline) -> Result<std::process::Output> {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let refused = format!("{nonce}:refused");
    let complete = format!("{nonce}:complete\n");
    let mut command = super::tmux_query_command();
    for (index, effect) in commands.iter().cloned()
        .chain(std::iter::once(vec!["display-message".into(), "-p".into(), complete.trim_end().into()]))
        .enumerate()
    {
        if index > 0 { command.arg(";"); }
        let effect = effect.iter().map(|arg| command_arg(arg)).collect::<Vec<_>>().join(" ");
        let refusal = format!("display-message -p {}", command_arg(&refused));
        command.args(["if-shell", "-t", pane, "-F", condition, &effect, &refusal]);
    }
    let mut output = deadline.run(&mut command)?;
    let text = String::from_utf8_lossy(&output.stdout);
    anyhow::ensure!(output.status.success() && output.stderr.is_empty() && !text.contains(&refused) && text.ends_with(&complete), "identity changed or tmux effect failed");
    output.stdout.truncate(output.stdout.len() - complete.len());
    Ok(output)
}

fn snapshot(name: &str, deadline: &TmuxCommandDeadline) -> Result<(Vec<Candidate>, String, String)> {
    let output = deadline.run(super::tmux_query_command().args(["list-panes", "-s", "-t", &format!("={name}:"), "-F", SNAPSHOT_FORMAT]))?;
    anyhow::ensure!(output.status.success(), "cannot list session panes");
    parse_snapshot(&String::from_utf8_lossy(&output.stdout))
}

fn parse_snapshot(output: &str) -> Result<(Vec<Candidate>, String, String)> {
    let mut panes = Vec::new();
    let mut state = None;
    for line in output.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        anyhow::ensure!(fields.len() == 7, "invalid pane snapshot");
        let current = (fields[5].to_owned(), fields[6].to_owned());
        anyhow::ensure!(state.as_ref().is_none_or(|old| old == &current), "inconsistent pane binding snapshot");
        state = Some(current);
        anyhow::ensure!(crate::session::launch_identity::valid_pane_id(fields[1]) && matches!(fields[3], "0" | "1"), "invalid pane identity");
        let pane = Candidate {
            session_id: fields[0].into(), pane_id: fields[1].into(), pid: fields[2].parse()?, dead: fields[3] == "1", command: fields[4].into(),
        };
        if !panes.iter().any(|existing: &Candidate| existing.pane_id == pane.pane_id) {
            panes.push(pane);
        }
    }
    let (encoded, kind) = state.ok_or_else(|| anyhow::anyhow!("no session panes"))?;
    Ok((panes, encoded, kind))
}

fn contains_pid(root: u32, mut child: u32) -> bool {
    for _ in 0..128 {
        if child == root { return true; }
        let Some((parent, _)) = crate::process::parent_and_argv0(child) else { return false; };
        if parent <= 1 || parent == child { return false; }
        child = parent;
    }
    false
}

pub(super) fn resolve(name: &str, hint: Option<&AdoptionHint>, explicit: Option<&str>, deadline: &TmuxCommandDeadline) -> Result<Target> {
    let mut agent = hint.is_some() || name.starts_with(super::SESSION_PREFIX);
    let result: Result<Target> = (|| {
        let (panes, encoded, kind) = snapshot(name, deadline)?;
        let marker = SessionKind::from_marker(&kind);
        anyhow::ensure!(kind.is_empty() || marker.is_some(), "unknown session kind");
        agent = !encoded.is_empty() || hint.is_some() || marker == Some(SessionKind::Agent)
            || (kind.is_empty() && name.starts_with(super::SESSION_PREFIX));
        let target = if !encoded.is_empty() {
            let identity = Identity::decode(&encoded)?;
            anyhow::ensure!(panes.iter().any(|pane| pane.pane_id == identity.pane_id && pane.session_id == identity.session_id && pane.pid == identity.pid && !pane.dead), "stored agent-pane tuple is stale");
            Target { identity, encoded: Some(encoded), name: name.into() }
        } else if agent {
            if let Some((pid, birth)) = hint.and_then(|hint| hint.process.as_ref()) {
                anyhow::ensure!(crate::process::process_birth_is_live(*pid, birth)?, "recorded agent PID is stale");
            }
            let tool = hint.map_or("", |hint| hint.tool.as_str());
            let pid = hint.and_then(|hint| hint.process.as_ref().map(|(pid, _)| *pid));
            let pane = select_legacy(name, &panes, tool, pid, contains_pid)
                .context("binding absent (legacy or lost with tmux server)")?;
            let identity = Identity::capture(pane)?;
            let encoded = identity.encode()?;
            let matched = if pid.is_some() { "PID" } else { "agent-tool" };
            // Adopt-once holds per tmux-server lifetime, not across server/options loss.
            let reason = format!("binding absent (legacy or lost with tmux server); re-adopted on unique {matched} match");
            publish(name, &identity, &encoded, &reason, deadline)?;
            tracing::warn!(target: "session.status", session = name, %reason, pane = %pane.pane_id, "agent-pane binding adopted");
            Target { identity, encoded: Some(encoded), name: name.into() }
        } else {
            let pane = match explicit {
                Some(id) => panes.iter().find(|pane| pane.pane_id == id),
                None => panes.first(),
            }.ok_or_else(|| anyhow::anyhow!("requested pane is not in this session"))?;
            Target { identity: Identity::capture(pane)?, encoded: None, name: name.into() }
        };
        anyhow::ensure!(explicit.is_none_or(|id| id == target.identity.pane_id), "requested pane is not the bound agent pane");
        target.identity.check_births()?;
        Ok(target)
    })();
    result.map_err(|e| {
        let reason = format!("{e:#}");
        tracing::warn!(target: "session.status", session = name, %reason, "agent-pane binding refused");
        unavailable(name, reason, agent)
    })
}

fn publish(name: &str, identity: &Identity, encoded: &str, reason: &str, deadline: &TmuxCommandDeadline) -> Result<()> {
    identity.check_births()?;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let session = command_arg(&identity.session_id);
    let effect = format!("set-option -t {session} {OPTION} {} ; set-option -t {session} {REASON_OPTION} {} ; display-message -p {nonce}", command_arg(encoded), command_arg(reason));
    let output = deadline.run(super::tmux_query_command().args([
        "if-shell", "-t", &identity.pane_id, "-F", &identity.condition(Some("")), &effect,
    ]))?;
    anyhow::ensure!(output.status.success() && output.stderr.is_empty() && String::from_utf8_lossy(&output.stdout).trim() == nonce, "binding changed before publication for session '{name}'");
    Ok(())
}

pub(super) fn record_new(name: &str, output: &[u8]) -> Result<()> {
    let (panes, _, _) = parse_snapshot(&String::from_utf8_lossy(output)).context("new-session did not return its pane identity")?;
    anyhow::ensure!(panes.len() == 1, "new-session returned ambiguous pane identity");
    let identity = Identity::capture(&panes[0])?;
    publish(name, &identity, &identity.encode()?, "recorded at session creation", &TmuxCommandDeadline::new())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Candidate {
    pub session_id: String,
    pub pane_id: String,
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
        || crate::agents::get_agent(tool)
            .is_some_and(|agent| agent.aliases.contains(&command))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str, pid: u32, command: &str) -> Candidate {
        Candidate {
            session_id: "$12".into(),
            pane_id: id.into(),
            pid,
            dead: false,
            command: command.into(),
        }
    }

    fn tmux(args: &[&str]) -> String {
        let output = super::super::TmuxCommandDeadline::new()
            .run(super::super::tmux_command().args(args)).unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim_end_matches('\n').to_owned()
    }

    fn legacy_fixture(base: &str) -> (super::super::test_helpers::TmuxTestSession, String, String) {
        use super::super::test_helpers::{settle_server, wait_for_pane_command, TmuxTestSession};
        settle_server();
        let guard = TmuxTestSession::new(&format!("{}binding", super::super::SESSION_PREFIX));
        let shell = tmux(&["new-session", "-d", "-P", "-F", "#{pane_id}", "-s", guard.name(), "-x", "80", "-y", "24", "sh -c 'printf SHELL_ONLY; exec sh'"]);
        tmux(&["set-option", "-t", guard.name(), "@aoe_kind", "agent"]);
        let agent = tmux(&["new-window", "-a", "-t", &shell, "-P", "-F", "#{pane_id}", "sh -c 'printf AGENT_ONLY; exec cat'"]);
        tmux(&["set-option", "-w", "-t", &agent, "pane-base-index", base]);
        wait_for_pane_command(&agent, "cat");
        tmux(&["select-window", "-t", &shell]);
        (guard, shell, agent)
    }

    #[test]
    fn intended_pane_capture_and_all_input_paths_ignore_base_index_and_active_window() {
        use super::super::test_helpers::{pane_field, require_tmux};
        require_tmux!();
        for base in ["0", "1"] {
            let (guard, shell, agent) = legacy_fixture(base);
            let session = Session::from_name(guard.name()).with_agent_tool("cat");
            assert_eq!(pane_field(&agent, "#{pane_index}"), base);
            let capture = session.try_capture_pane(20).unwrap();
            assert!(capture.contains("AGENT_ONLY"), "{capture:?}");
            assert!(!capture.contains("SHELL_ONLY"));
            assert_eq!(session.get_pane_pid().unwrap().to_string(), pane_field(&agent, "#{pane_pid}"));
            let original = pane_field(&agent, "#{@aoe_agent_pane}");
            assert!(!original.is_empty());
            assert_eq!(super::super::batch_pane_metadata().unwrap().get(guard.name()).unwrap().pane_id, agent);
            assert!(pane_field(&agent, "#{@aoe_agent_pane_reason}").contains("unique agent-tool"));
            assert!(session.capture_plain(20).unwrap().contains("AGENT_ONLY"));
            assert!(session.capture_pane_full().unwrap().contains("AGENT_ONLY"));
            let (capture, cursor) = session.capture_pane_with_cursor(20).unwrap();
            assert!(capture.contains("AGENT_ONLY"));
            assert!(cursor.is_some(), "formatted cursor probes must survive the guard");
            for payload in ["x;", "literal#{}$;", "paste-one\npaste-two"] {
                session.send_keys_to_pane(&agent, payload, 0).unwrap();
            }
            session.send_raw_bytes(b"raw-input").unwrap();
            session.send_key_tokens(&[crate::agents::KeyToken::Literal("-token-"), crate::agents::KeyToken::Named("Enter")]).unwrap();
            session.send_named_key("Enter", 1).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let capture = session.try_capture_pane(40).unwrap();
                if capture.contains("literal#{}$;") && capture.contains("raw-input-token-") && capture.contains("paste-two") { break; }
                assert!(std::time::Instant::now() < deadline, "agent did not receive exact input: {capture:?}");
                std::thread::yield_now();
            }
            assert!(!tmux(&["capture-pane", "-p", "-t", &shell]).contains("raw-input"));
            let client = Session::from_name(guard.name()).with_agent_tool("not-the-tool");
            assert_eq!(client.live_pane_target_with_deadline(&TmuxCommandDeadline::new()).unwrap(), agent);
            assert_eq!(pane_field(&agent, "#{@aoe_agent_pane}"), original);
            let shell_width = pane_field(&shell, "#{window_width}");
            assert!(session.steal_size_owner("binding-fixture"));
            assert!(session.resize_window_if_owner("binding-fixture", 72, 20));
            assert_eq!(pane_field(&agent, "#{window_width}"), "72");
            assert_eq!(pane_field(&shell, "#{window_width}"), shell_width);
            tmux(&["split-window", "-h", "-b", "-t", &agent, "sh"]);
            assert!(session.pane_format("#{window_panes} #{window_zoomed_flag}", &TmuxCommandDeadline::new()).unwrap().starts_with("2 "));
            let geom = super::super::PaneGeom::parse(&pane_field(&agent, "#{pane_left} #{pane_top} #{pane_width} #{pane_height}")).unwrap();
            let (_, cursor) = session.capture_window_composited_with_cursor(20).unwrap();
            assert_eq!(cursor.unwrap().composite_pane0, Some(geom), "the bound pane, not layout pane zero, owns the cursor/input origin");
            #[cfg(unix)]
            assert!(super::super::vt::VtChannel::acquire_with_deadline(guard.name(), &TmuxCommandDeadline::new()).is_err());
        }
    }

    #[test]
    fn loss_re_adopts_only_unique_identity_and_stale_tuples_never_retarget() {
        use super::super::test_helpers::{pane_field, require_tmux, wait_for_pane_command};
        require_tmux!();
        let logs = crate::session::test_support::LogCapture::start();
        let (guard, shell, agent) = legacy_fixture("1");
        let pid: u32 = pane_field(&agent, "#{pane_pid}").parse().unwrap();
        let birth = crate::process::process_birth_identity(pid).unwrap().unwrap();
        let by_pid = Session::from_name(guard.name()).with_agent_tool("pi").with_agent_process(pid, birth);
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
        assert!(logged.contains(guard.name()) && logged.contains(&reason), "{logged}");
        tmux(&["set-option", "-u", "-t", guard.name(), OPTION]);
        let second = tmux(&["new-window", "-d", "-t", guard.name(), "-P", "-F", "#{pane_id}", "cat"]);
        wait_for_pane_command(&second, "cat");
        let error = session.try_capture_pane(20).unwrap_err().to_string();
        assert!(error.contains("multiple matching") && error.contains(guard.name()) && error.contains("restart"));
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
            let pane = tmux(&["new-session", "-d", "-P", "-F", "#{pane_id}", "-s", guard.name(), "sh"]);
            tmux(&["set-option", "-t", guard.name(), "@aoe_kind", "agent"]);
            for _ in 0..matches {
                let pane = tmux(&["new-window", "-d", "-t", guard.name(), "-P", "-F", "#{pane_id}", "cat"]);
                wait_for_pane_command(&pane, "cat");
            }
            assert!(tmux(&["display-message", "-p", "-t", &pane, "#{@aoe_agent_pane}"]).is_empty());
            let result = session.try_capture_pane(20);
            assert_eq!(result.is_ok(), matches == 1, "replacement with {matches} matches: {result:?}");
            if let Err(error) = result {
                let error = error.to_string();
                assert!(error.contains(guard.name()) && error.contains("restart"));
            }
        }
    }

    #[test]
    fn queue_local_guards_refuse_moved_panes_and_enter_after_text() {
        use super::super::test_helpers::{on_text_typed, pane_field, require_tmux, TmuxTestSession};
        require_tmux!();
        let (guard, _, agent) = legacy_fixture("1");
        let session = Session::from_name(guard.name()).with_agent_tool("cat");
        let checked = session.pane_target(None, &TmuxCommandDeadline::new()).unwrap();
        let foreign = TmuxTestSession::new("agent_binding_foreign");
        let foreign_pane = tmux(&["new-session", "-d", "-P", "-F", "#{pane_id}", "-s", foreign.name(), "sh"]);
        let moved = agent.clone();
        let destination = foreign_pane.clone();
        on_text_typed(&agent, move || { tmux(&["join-pane", "-d", "-s", &moved, "-t", &destination]); });
        assert!(session.send_keys_to_pane(&agent, "unsubmitted", 0).is_err());
        assert_eq!(pane_field(&agent, "#{session_id}"), pane_field(&foreign_pane, "#{session_id}"));
        assert!(crate::process::process_birth_is_live(checked.identity.pid, &checked.identity.birth).unwrap());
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
    fn creation_records_newborn_identity_before_any_lookup() {
        use super::super::test_helpers::{only_pane_id, pane_field, require_tmux, settle_server, TmuxTestSession};
        require_tmux!();
        let _app = crate::session::test_support::isolate_app_dir();
        let _locale = crate::session::test_support::EnvGuard::set(&[("LC_ALL", "C"), ("LC_CTYPE", "C"), ("LANG", "C")]);
        let directory = tempfile::tempdir().unwrap();
        settle_server();
        let guard = TmuxTestSession::new("agent_binding_new");
        let session = Session::from_name(guard.name());
        session.create(directory.path().to_str().unwrap(), Some("cat"), "default").unwrap();
        let pane = only_pane_id(guard.name());
        let encoded = pane_field(&pane, "#{@aoe_agent_pane}");
        assert!(!encoded.is_empty(), "creation, not a later lookup, records the tuple");
        let identity = Identity::decode(&encoded).unwrap();
        assert_eq!(identity.pane_id, pane);
        assert_eq!(identity.pid.to_string(), pane_field(&pane, "#{pane_pid}"));
        identity.check_births().unwrap();
        super::super::test_helpers::wait_for_pane_command(&pane, "cat");
        let (resolved, command, _) = session.agent_pane_command().unwrap();
        assert_eq!(resolved, pane);
        assert_eq!(command, "cat");
        assert_eq!(pane_field(&pane, "#{@aoe_agent_pane_reason}"), "recorded at session creation");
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
