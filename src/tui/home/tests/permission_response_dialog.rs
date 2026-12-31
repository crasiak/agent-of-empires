use super::*;
use crate::daemon::PendingApproval;
use crate::session::Status;
use crate::tui::approval_poller::{ApprovalResolution, ApprovalResult};
use crate::tui::home::PermissionResponseTarget;
use aoe_plugin_api::agent_integration::{
    AgentIntegrationOption, AgentIntegrationPrompt, AgentIntegrationQuestion,
    AgentIntegrationSnapshot, AgentIntegrationStatus,
};

fn add_session_with_tool(view: &mut HomeView, title: &str, tool: &str) -> String {
    let mut inst = Instance::new(title, "/tmp/test");
    inst.tool = tool.to_string();
    let id = inst.id.clone();
    view.add_instance(inst);
    id
}
/// Fixture nonce derived at runtime: a literal flowing into a `nonce`
/// field trips CodeQL rust/hard-coded-cryptographic-value (alerts
/// 179-181), test code included.
fn test_nonce() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn pending(nonce: &str) -> Vec<PendingApproval> {
    vec![PendingApproval {
        nonce: nonce.to_string(),
        tool_name: "Bash".to_string(),
        target: "echo hi".to_string(),
        destructive: false,
        choice: false,
        accepted_decision: None,
        retry: false,
    }]
}

/// 'a' opens the permission dialog for any mapped agent, with no Waiting gate and even
/// without allow-always (omp); an unmapped agent gets an info dialog and nothing is sent,
/// and no selection is a no-op.
#[test]
#[serial]
fn a_opens_permission_dialog_only_for_supported_agents() {
    let cases = [
        (None, false, false),
        (Some("some-unmapped-tool"), false, true),
        (Some("claude"), true, false),
        (Some("omp"), true, false),
    ];
    for (tool, dialog, info) in cases {
        let mut env = create_test_env_empty();
        let selected = tool.map(|tool| {
            let id = add_session_with_tool(&mut env.view, "session-one", tool);
            env.view
                .mutate_instance(&id, |inst| inst.status = Status::Idle);
            id
        });
        env.view.selected_session = selected;
        let _ = env.view.handle_key(key(KeyCode::Char('a')), None);
        assert_eq!(
            env.view.permission_response_dialog.is_some(),
            dialog,
            "{tool:?}"
        );
        assert_eq!(env.view.info_dialog.is_some(), info, "{tool:?}");
    }
}

/// While a plugin takes `claude` over, a row that retains the native command keeps the
/// native keys; a row running the plugin's command never takes them.
#[test]
#[serial]
fn takeover_gives_native_keys_only_to_the_retained_native_command() {
    let dir = tempfile::tempdir().unwrap();
    let _reload = crate::plugin::ReloadRegistryOnDrop;
    let _app = crate::session::test_support::isolate_app_dir_at(dir.path());
    crate::session::test_support::install_agent_plugin(
        "aoe.claude",
        "id = \"aoe.claude\"\nname = \"Claude\"\nversion = \"2.0.0\"\napi_version = 28\n[[agent_integrations]]\ntool = \"claude\"\ncommand = \"claude-next\"\n[agent_integrations.launch]\noneshot_flag = \"-p\"\n",
    );
    assert!(crate::agents::get_agent("claude").is_none());

    for (command, override_command, opens) in [
        ("claude", "", true),
        ("claude --verbose", "", true),
        ("claude-next", "", false),
        // An override hides the declaration; the plugin's command still gets no native keys.
        ("claude-next", "my-claude", false),
        ("/opt/wrappers/claude --verbose", "", false),
    ] {
        let mut env = create_test_env_empty();
        let config = if override_command.is_empty() {
            String::new()
        } else {
            format!("[session.agent_command_override]\nclaude = \"{override_command}\"\n")
        };
        let app_dir = crate::session::get_app_dir().unwrap();
        std::fs::write(app_dir.join("config.toml"), config).unwrap();
        let id = add_session_with_tool(&mut env.view, "session-one", "claude");
        env.view.mutate_instance(&id, |inst| {
            inst.status = Status::Idle;
            inst.command = command.to_string();
        });
        env.view.selected_session = Some(id.clone());
        let _ = env.view.handle_key(key(KeyCode::Char('a')), None);
        assert_eq!(
            env.view.permission_response_dialog.is_some(),
            opens,
            "{command}"
        );
        if opens {
            assert!(matches!(
                env.view.pending_permission_response,
                Some(PermissionResponseTarget::Terminal(ref target)) if *target == id
            ));
        }
    }
    // An unreadable config hides who owns the keys, so none are offered.
    let mut env = create_test_env_empty();
    let id = add_session_with_tool(&mut env.view, "session-one", "claude");
    env.view
        .mutate_instance(&id, |inst| inst.status = Status::Idle);
    env.view.selected_session = Some(id);
    let app_dir = crate::session::get_app_dir().unwrap();
    std::fs::write(app_dir.join("config.toml"), "[session").unwrap();
    let _ = env.view.handle_key(key(KeyCode::Char('a')), None);
    assert!(env.view.permission_response_dialog.is_none());
    assert_eq!(
        env.view.info_dialog.as_ref().unwrap().title(),
        "Respond Failed"
    );
}

/// Under a takeover, a `claude` row answers with the plugin's keys, flags or override or not.
#[test]
#[serial]
fn takeover_answers_with_the_declared_reply_keys() {
    let dir = tempfile::tempdir().unwrap();
    let _reload = crate::plugin::ReloadRegistryOnDrop;
    let _app = crate::session::test_support::isolate_app_dir_at(dir.path());
    crate::session::test_support::install_agent_plugin(
        "aoe.claude",
        "id = \"aoe.claude\"\nname = \"Claude\"\nversion = \"2.0.0\"\napi_version = 28\n[[agent_integrations]]\ntool = \"claude\"\ncommand = \"claude\"\n[agent_integrations.launch]\noneshot_flag = \"-p\"\n[agent_integrations.reply_fallback]\nallow = [{ kind = \"literal\", value = \"y\" }]\ndeny = [{ kind = \"literal\", value = \"n\" }]\n",
    );
    for (command, override_command) in [
        ("", ""),
        ("claude --verbose", ""),
        ("claude --verbose", "claude --verbose"),
    ] {
        let mut env = create_test_env_empty();
        let config = if override_command.is_empty() {
            String::new()
        } else {
            format!("[session.agent_command_override]\nclaude = \"{override_command}\"\n")
        };
        let app_dir = crate::session::get_app_dir().unwrap();
        std::fs::write(app_dir.join("config.toml"), config).unwrap();
        let _driver = env.view.session_feed.terminal_driver_for_test();
        let id = add_session_with_tool(&mut env.view, "session-one", "claude");
        env.view.mutate_instance(&id, |inst| {
            inst.status = Status::Idle;
            inst.command = command.to_string();
        });
        env.view.selected_session = Some(id.clone());
        let _ = env.view.handle_key(key(KeyCode::Char('a')), None);
        let Some(PermissionResponseTarget::Declared { agent, .. }) =
            env.view.pending_permission_response.take()
        else {
            panic!("expected the declaration's response: {command:?} {override_command:?}");
        };
        agent
            .with_definition(|definition| {
                let response = definition.permission_response.unwrap();
                assert_eq!(response.allow, [crate::agents::KeyToken::Literal("y")]);
                assert_eq!(response.deny, [crate::agents::KeyToken::Literal("n")]);
            })
            .expect("declared definition");
        // There is no pane to type into; the declaration itself must not be refused.
        env.view.execute_declared_permission_response(
            &id,
            crate::tui::dialogs::PermissionResponseChoice::Allow,
            &agent,
        );
        assert_ne!(
            env.view.info_dialog.as_ref().map(|dialog| dialog.title()),
            Some("Response Not Sent"),
            "{command:?}"
        );
    }
}

#[test]
#[serial]
fn structured_session_reuses_the_permission_dialog() {
    let mut env = create_test_env_empty();
    let id = add_session_with_tool(&mut env.view, "session-one", "claude");
    env.view
        .mutate_instance(&id, |inst| inst.view = crate::session::View::Structured);
    let nonce = test_nonce();
    env.view
        .structured_pending_approvals
        .insert(id.clone(), pending(&nonce));
    env.view.selected_session = Some(id.clone());

    let _ = env.view.handle_key(key(KeyCode::Char('a')), None);

    assert!(
        env.view.permission_response_dialog.is_some(),
        "structured sessions must use the existing permission dialog"
    );
    assert!(matches!(
        env.view.pending_permission_response,
        Some(PermissionResponseTarget::Structured { session_id, nonce: opened })
            if session_id == id && opened == nonce
    ));
}

#[test]
#[serial]
fn a_wake_retry_offers_only_the_accepted_choice() {
    let mut env = create_test_env_empty();
    let id = add_session_with_tool(&mut env.view, "session-one", "claude");
    env.view
        .mutate_instance(&id, |inst| inst.view = crate::session::View::Structured);
    let nonce = test_nonce();
    let mut approval = pending(&nonce);
    approval[0].accepted_decision = Some("Deny".to_string());
    approval[0].retry = true;
    env.view
        .structured_pending_approvals
        .insert(id.clone(), approval);
    env.view.selected_session = Some(id.clone());

    let _ = env.view.handle_key(key(KeyCode::Char('a')), None);
    assert!(env.view.permission_response_dialog.is_some());
    // Allow is not an offered choice for a Deny retry.
    let _ = env.view.handle_key(key(KeyCode::Char('a')), None);
    assert!(env.view.permission_response_dialog.is_some());
    let _ = env.view.handle_key(key(KeyCode::Enter), None);
    assert!(env.view.permission_response_dialog.is_none());
}

#[test]
#[serial]
fn choice_list_approval_is_routed_to_the_structured_view() {
    let mut env = create_test_env_empty();
    let id = add_session_with_tool(&mut env.view, "session-one", "claude");
    env.view
        .mutate_instance(&id, |inst| inst.view = crate::session::View::Structured);
    let nonce = test_nonce();
    env.view
        .structured_pending_approvals
        .insert(id.clone(), pending(&nonce));
    // Mark the entry as a choice list (pi's ask_user_question): the generic
    // dialog has no labels to show and its Allow would answer the agent's
    // first option.
    env.view.structured_pending_approvals.get_mut(&id).unwrap()[0].choice = true;
    env.view.selected_session = Some(id.clone());

    let _ = env.view.handle_key(key(KeyCode::Char('a')), None);

    assert!(
        env.view.permission_response_dialog.is_none(),
        "a choice list must not open the generic allow/deny dialog"
    );
    assert!(
        env.view.pending_permission_response.is_none(),
        "no answer may be captured for a choice list outside the labels"
    );
    assert!(
        env.view.info_dialog.is_some(),
        "the user must be directed to the structured view"
    );
}

#[test]
#[serial]
fn resolved_structured_approval_clears_a_nonce_reintroduced_by_polling() {
    let mut env = create_test_env_empty();
    let id = add_session_with_tool(&mut env.view, "session-one", "claude");
    let nonce = test_nonce();
    env.view
        .structured_pending_approvals
        .insert(id.clone(), pending(&nonce));

    env.view.apply_structured_approval_result(ApprovalResult {
        session_id: id.clone(),
        nonce,
        resolution: ApprovalResolution::Resolved,
    });

    assert!(
        !env.view.structured_pending_approvals.contains_key(&id),
        "a completed resolution must clear a nonce reintroduced by polling"
    );
}

#[test]
fn approval_choice_maps_to_the_correct_wire_decision() {
    use crate::acp::protocol::ApprovalDecisionWire;
    use crate::tui::dialogs::PermissionResponseChoice;
    let cases = [
        (PermissionResponseChoice::Allow, ApprovalDecisionWire::Allow),
        (
            PermissionResponseChoice::AllowAlways,
            ApprovalDecisionWire::AllowAlways,
        ),
        (PermissionResponseChoice::Deny, ApprovalDecisionWire::Deny),
    ];
    for (choice, expected) in cases {
        assert_eq!(
            HomeView::approval_decision_wire(choice),
            expected,
            "{choice:?}"
        );
    }
}

#[test]
#[serial]
fn gone_structured_approval_clears_and_informs() {
    let mut env = create_test_env_empty();
    let id = add_session_with_tool(&mut env.view, "session-one", "claude");
    let nonce = test_nonce();
    env.view
        .structured_pending_approvals
        .insert(id.clone(), pending(&nonce));

    env.view.apply_structured_approval_result(ApprovalResult {
        session_id: id.clone(),
        nonce,
        resolution: ApprovalResolution::Gone,
    });

    assert!(
        !env.view.structured_pending_approvals.contains_key(&id),
        "an already-resolved approval must be cleared"
    );
    assert!(
        env.view.info_dialog.is_some(),
        "the user must be told the approval was already answered elsewhere"
    );
}

#[test]
#[serial]
fn failed_structured_approval_informs_and_lets_polling_restore() {
    let mut env = create_test_env_empty();
    let id = add_session_with_tool(&mut env.view, "session-one", "claude");
    // The optimistic removal already ran; the poll has not re-added it yet.
    env.view.apply_structured_approval_result(ApprovalResult {
        session_id: id.clone(),
        nonce: test_nonce(),
        resolution: ApprovalResolution::Failed("boom".to_string()),
    });

    // The failed arm does not re-insert: the still-pending approval is
    // restored by the next daemon poll, not manual bookkeeping.
    assert!(
        !env.view.structured_pending_approvals.contains_key(&id),
        "the failed arm must not manufacture a map entry"
    );
    assert!(
        env.view.info_dialog.is_some(),
        "a resolve failure must surface an error dialog"
    );
}

fn integration_snapshot(
    instance_id: &str,
    prompt: AgentIntegrationPrompt,
) -> AgentIntegrationSnapshot {
    AgentIntegrationSnapshot {
        schema_version: 1,
        instance_id: instance_id.to_string(),
        provider_version: "1.0.0".to_string(),
        provider_session_id: "provider-session".to_string(),
        writer_pid: std::process::id(),
        launch_id: None,
        revision: 1,
        status: AgentIntegrationStatus::Waiting,
        reply_keys: vec!["F12".to_string()],
        prompt: Some(prompt),
    }
}

#[test]
#[serial]
fn an_archived_session_refusal_for_a_structured_approval_is_shown() {
    let mut env = create_test_env_empty();
    let id = add_session_with_tool(&mut env.view, "session-one", "claude");
    env.view.mutate_instance(&id, |inst| {
        inst.view = crate::session::View::Structured;
        inst.archived_at = Some(crate::time::Timestamp::now());
    });
    let nonce = test_nonce();

    env.view.resolve_structured_approval(
        id,
        nonce,
        crate::tui::dialogs::PermissionResponseChoice::Deny,
    );

    let info = env.view.info_dialog.as_ref().expect("refusal dialog");
    assert_eq!(info.title(), "Respond Failed");
}

#[test]
#[serial]
fn removed_integration_session_reports_response_not_sent() {
    use crate::tui::dialogs::{AgentQuestionDialog, PermissionResponseDialog};

    let prompts = [
        AgentIntegrationPrompt::Approval {
            id: "approval".to_string(),
            title: "Run command?".to_string(),
            allow_always: false,
        },
        AgentIntegrationPrompt::Question {
            id: "question".to_string(),
            title: "Choose a database".to_string(),
            questions: vec![AgentIntegrationQuestion {
                id: "database".to_string(),
                question: "Which database?".to_string(),
                options: vec![AgentIntegrationOption {
                    label: "SQLite".to_string(),
                    description: None,
                }],
                multi: false,
                recommended: None,
            }],
        },
    ];

    for prompt in prompts {
        let mut env = create_test_env_empty();
        let id = add_session_with_tool(&mut env.view, "session-one", "claude");
        let snapshot = integration_snapshot(&id, prompt.clone());
        env.view.pending_permission_response = Some(PermissionResponseTarget::Integration {
            session_id: id.clone(),
            snapshot,
        });

        let submit_key =
            match &prompt {
                AgentIntegrationPrompt::Approval {
                    title,
                    allow_always,
                    ..
                } => {
                    env.view.permission_response_dialog = Some(
                        PermissionResponseDialog::integration("session-one", title, *allow_always),
                    );
                    KeyCode::Char('a')
                }
                AgentIntegrationPrompt::Question { .. } => {
                    env.view.agent_question_dialog = Some(AgentQuestionDialog::new(prompt.clone()));
                    KeyCode::Enter
                }
            };

        env.view.instances.shift_remove(&id);
        assert!(env.view.get_instance(&id).is_none());
        let _ = env.view.handle_key(key(submit_key), None);

        let info = env.view.info_dialog.as_ref().expect("response warning");
        assert_eq!(info.title(), "Response Not Sent");
        assert_eq!(
            info.message(),
            "The session is no longer available. The response was not sent."
        );
    }
}

#[test]
#[ignore = "stdin fixture invoked through a private executable alias"]
fn permission_reply_fixture_process() {
    use std::io::{Read, Write};
    crossterm::terminal::enable_raw_mode().unwrap();
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    write!(output, "\r\nPERMISSION_FIXTURE_READY\r\n").unwrap();
    output.flush().unwrap();
    let mut received = Vec::new();
    let mut buffer = [0; 64];
    loop {
        let count = input.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        received.extend(
            buffer[..count]
                .iter()
                .copied()
                .filter(|byte| !matches!(byte, b'\r' | b'\n')),
        );
        write!(
            output,
            "\r\nPERMISSION_REPLY:{}\r\n",
            String::from_utf8_lossy(&received)
        )
        .unwrap();
        output.flush().unwrap();
    }
    crossterm::terminal::disable_raw_mode().unwrap();
}

#[test]
#[serial]
fn native_permission_dispatch_re_adopts_only_a_unique_tool_after_binding_loss() {
    use crate::tmux::test_helpers::{
        require_tmux, settle_server, wait_for_pane_command, TmuxTestSession,
    };
    require_tmux!();
    fn tmux(args: &[&str]) -> String {
        let output = crate::tmux::TmuxCommandDeadline::new()
            .run(crate::tmux::tmux_query_command().args(args))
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
    fn wait_ready(pane: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let screen = tmux(&["capture-pane", "-p", "-t", pane]);
            if screen.contains("PERMISSION_FIXTURE_READY") {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "permission fixture {pane} was not ready: {screen:?}"
            );
            std::thread::yield_now();
        }
    }
    for declared in [false, true] {
        let mut env = create_test_env_empty();
        let _driver = env.view.session_feed.terminal_driver_for_test();
        let manifest: aoe_plugin_api::PluginManifest = toml::from_str(
            r#"
id = "acme.cat-reply"
name = "Synthetic cat reply"
version = "1.0.0"
api_version = 34
[[agent_integrations]]
tool = "cat"
command = "cat"
[agent_integrations.reply_fallback]
allow = [{ kind = "literal", value = "allow-fixture" }, { kind = "named", value = "Enter" }]
deny = [{ kind = "literal", value = "deny-fixture" }]
"#,
        )
        .unwrap();
        let plugins = if declared {
            vec![crate::plugin::LoadedPlugin {
                manifest,
                enabled: true,
                trust: aoe_plugin_api::TrustLevel::Community,
                validation: crate::plugin::registry::ValidationState::Local,
                source: None,
                dir: None,
                manifest_hash: String::new(),
                granted: true,
            }]
        } else {
            Vec::new()
        };
        let _registry = crate::plugin::install_test_registry(plugins);
        let tool = if declared { "cat" } else { "codex" };
        let executable = env._temp.path().join(tool);
        let current = std::env::current_exe().unwrap();
        std::fs::hard_link(&current, &executable)
            .or_else(|_| std::fs::copy(&current, &executable).map(|_| ()))
            .unwrap();
        let helper = concat!(module_path!(), "::permission_reply_fixture_process")
            .split_once("::")
            .unwrap()
            .1;
        let command = format!(
            "{} --ignored --exact {} --nocapture --test-threads=1",
            crate::session::environment::shell_escape_script_word(executable.to_str().unwrap()),
            crate::session::environment::shell_escape_script_word(helper),
        );
        let expected = if declared {
            "PERMISSION_REPLY:allow-fixture"
        } else {
            "PERMISSION_REPLY:y"
        };
        for matches in [1, 0, 2] {
            let mut inst = Instance::new(
                "permission-loss-fixture",
                env._temp.path().to_str().unwrap(),
            );
            inst.tool = tool.into();
            inst.source_profile = "test".into();
            let id = inst.id.clone();
            let session = inst.tmux_session().unwrap();
            let _owned = TmuxTestSession::from_name(session.name());
            settle_server();
            let shell = tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                session.name(),
                "sh -c 'printf SHELL_ONLY; exec sleep 3600'",
            ]);
            wait_for_pane_command(&shell, "sleep");
            tmux(&["set-option", "-t", session.name(), "@aoe_kind", "agent"]);
            let agent = tmux(&[
                "new-window",
                "-d",
                "-t",
                session.name(),
                "-P",
                "-F",
                "#{pane_id}",
                &command,
            ]);
            wait_for_pane_command(&agent, tool);
            wait_ready(&agent);
            session.try_capture_pane(20).unwrap();
            assert!(
                !tmux(&["display-message", "-p", "-t", &agent, "#{@aoe_agent_pane}"]).is_empty()
            );
            tmux(&["set-option", "-u", "-t", session.name(), "@aoe_agent_pane"]);
            if matches == 0 {
                tmux(&["kill-pane", "-t", &agent]);
            }
            if matches == 2 {
                let other = tmux(&[
                    "new-window",
                    "-d",
                    "-t",
                    session.name(),
                    "-P",
                    "-F",
                    "#{pane_id}",
                    &command,
                ]);
                wait_for_pane_command(&other, tool);
                wait_ready(&other);
            }
            tmux(&["select-window", "-t", &shell]);
            Storage::new_unwatched("test")
                .unwrap()
                .update(|rows, _| {
                    rows.push(inst.clone());
                    Ok(())
                })
                .unwrap();
            env.view.add_instance(inst);
            env.view.info_dialog = None;
            if declared {
                let definition = env
                    .view
                    .get_instance(&id)
                    .unwrap()
                    .declared_agent()
                    .unwrap();
                env.view.execute_declared_permission_response(
                    &id,
                    crate::tui::dialogs::PermissionResponseChoice::Allow,
                    &definition,
                );
            } else {
                env.view.execute_permission_response(
                    &id,
                    crate::tui::dialogs::PermissionResponseChoice::Allow,
                );
            }
            if matches == 1 {
                assert!(env.view.info_dialog.is_none());
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while !tmux(&["capture-pane", "-p", "-t", &agent]).contains(expected) {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "permission input did not reach {tool}"
                    );
                    std::thread::yield_now();
                }
                assert!(
                    !tmux(&["display-message", "-p", "-t", &agent, "#{@aoe_agent_pane}"])
                        .is_empty()
                );
            } else {
                let reason = env.view.info_dialog.as_ref().unwrap().message();
                assert!(
                    reason.contains(if matches == 0 {
                        "no matching pane"
                    } else {
                        "multiple matching panes"
                    }),
                    "{reason}"
                );
                assert!(
                    tmux(&["display-message", "-p", "-t", &shell, "#{@aoe_agent_pane}"]).is_empty()
                );
                if matches == 2 {
                    assert!(!tmux(&["capture-pane", "-p", "-t", &agent]).contains(expected));
                }
            }
            assert!(!tmux(&["capture-pane", "-p", "-t", &shell]).contains(expected));
        }
    }
}

#[test]
fn a_saved_reply_is_not_reported_as_unsent() {
    let title = |error: anyhow::Error| {
        crate::tui::home::input::reply_error_dialog(&error)
            .title()
            .to_string()
    };
    let not_woken = crate::plugin::agent_integration::ReplyNotWoken("refused".into());
    assert_eq!(title(not_woken.into()), "Agent Not Woken");
    assert_eq!(title(anyhow::anyhow!("no pane")), "Response Not Sent");
}

#[test]
#[serial]
fn declared_response_reports_missing_or_changed_session() {
    let manifest: aoe_plugin_api::PluginManifest = toml::from_str(
        "id = \"acme.reply\"\nname = \"Reply\"\nversion = \"1.0.0\"\napi_version = 21\n[[agent_integrations]]\ntool = \"reply-helper\"\ncommand = \"reply-helper\"\n",
    )
    .unwrap();
    let registry = std::sync::Arc::new(crate::plugin::registry::PluginRegistry::from_test_plugins(
        vec![crate::plugin::registry::LoadedPlugin {
            manifest,
            enabled: true,
            trust: aoe_plugin_api::TrustLevel::Community,
            validation: crate::plugin::registry::ValidationState::Local,
            source: None,
            dir: None,
            manifest_hash: String::new(),
            granted: true,
        }],
    ));
    let agent = crate::plugin::agent_integration::declared_agent(
        registry,
        "reply-helper",
        std::iter::empty(),
    )
    .unwrap();
    let mut env = create_test_env_empty();
    let _driver = env.view.session_feed.terminal_driver_for_test();
    let id = add_session_with_tool(&mut env.view, "session-one", "reply-helper");
    env.view.execute_declared_permission_response(
        &id,
        crate::tui::dialogs::PermissionResponseChoice::Allow,
        &agent,
    );
    assert_eq!(
        env.view.info_dialog.as_ref().unwrap().title(),
        "Response Not Sent"
    );
    env.view.info_dialog = None;
    env.view.session_feed.set_native_permission_for_test(false);
    env.view.execute_declared_permission_response(
        &id,
        crate::tui::dialogs::PermissionResponseChoice::Allow,
        &agent,
    );
    assert_eq!(
        env.view.info_dialog.as_ref().unwrap().title(),
        "Respond Failed"
    );
    env.view.session_feed.set_native_permission_for_test(true);
    env.view.info_dialog = None;
    env.view.instances.shift_remove(&id);
    env.view.execute_declared_permission_response(
        &id,
        crate::tui::dialogs::PermissionResponseChoice::Allow,
        &agent,
    );
    assert_eq!(
        env.view.info_dialog.as_ref().unwrap().title(),
        "Respond Failed"
    );
}
