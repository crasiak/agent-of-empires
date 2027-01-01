//! E2E for the live-send takeover exit: when another surface steals the
//! size-owner lock (what the web dashboard's "take over" does), the TUI
//! must exit live mode on its own, without a keystroke, and explain who
//! took over. Guards against the old silent tug-of-war where the TUI
//! re-stole the lock on the next input batch and reverted the web's grid.

use serial_test::parallel;
use std::process::Command;
use std::time::Duration;

use crate::harness::{app_dir_in, require_tmux, TuiTestHarness};

/// Replace the pre-seeded config with one that routes activation into
/// live-send (mirrors `new_session::write_config_attach_mode_live_send`).
fn write_live_send_config(h: &TuiTestHarness) {
    let config_dir = app_dir_in(h.home_path());
    let config_content = format!(
        r#"[updates]
update_check_mode = "off"

[app_state]
has_seen_welcome = true
has_responded_to_telemetry = true
last_seen_version = "{version}"
has_acknowledged_agent_hooks = true

[session]
session_search_supervise = false
default_tool = "fake-agent"

{systemd_off}"#,
        version = env!("CARGO_PKG_VERSION"),
        systemd_off = crate::harness::SYSTEMD_OFF,
    );
    std::fs::write(config_dir.join("config.toml"), config_content).expect("write live-send config");
}

fn tmux_supports_vt_pipe() -> bool {
    let output = Command::new("tmux").arg("-V").output().expect("tmux -V");
    output.status.success()
        && agent_of_empires::tmux::tmux_pipe_version_supported(&String::from_utf8_lossy(
            &output.stdout,
        ))
}

fn list_sessions_on(socket: &std::path::Path) -> Vec<String> {
    let output = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .args(["list-sessions", "-F", "#{session_name}"])
        .output();
    match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(String::from)
            .collect(),
        _ => Vec::new(),
    }
}

fn show_option(socket: &std::path::Path, session: &str, opt: &str) -> String {
    let out = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .args(["show-options", "-qv", "-t", session, opt])
        .output()
        .expect("tmux show-options");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A Web tab that opens while the TUI is in live mode falls back to capture frames, since
/// the TUI owns the size lock. The same Web socket must claim it, demote the TUI,
/// and deliver input and guarded output without depending on a preview pipe.
#[test]
#[parallel]
fn test_web_claim_takes_control_from_the_tuis_guarded_preview() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as Ws;

    require_tmux!();
    if !tmux_supports_vt_pipe() {
        eprintln!("Skipping test: tmux 3.4+ required for a VT pipe");
        return;
    }

    let mut h = TuiTestHarness::new("live_takeover_pipe");
    write_live_send_config(&h);
    let bin = h.install_path_command("fake-agent");
    std::fs::write(
        bin.join("fake-agent"),
        "#!/bin/sh\nprintf 'TAKEOVER_READY\\n'\nwhile IFS= read -r line; do printf 'TAKEOVER_REPLY:%s\\n' \"$line\"; done\n",
    )
    .expect("write responding agent");

    let project = h.project_path();
    let add = h.run_cli(&["add", project.to_str().unwrap(), "-t", "Takeover"]);
    assert!(
        add.status.success(),
        "aoe add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&h.run_cli_ok(&["list", "--json"])).expect("list json");
    let id = rows
        .iter()
        .find(|row| row["title"] == "Takeover")
        .and_then(|row| row["id"].as_str())
        .expect("session id")
        .to_string();

    // Allow a cold start after a build, but observe each readiness condition.
    const STARTUP: Duration = Duration::from_secs(30);
    // Fork: the debug TUI reports the VT channel its live worker adopts into this directory.
    // Its first arm waits for the release file, which exists from the start.
    let gate = h.home_path().join("vt-arm-gate");
    std::fs::create_dir(&gate).expect("create VT arm gate");
    std::fs::write(gate.join("attempt-1-release"), b"").expect("release the first VT arm");
    h.spawn_tui();
    let runtime_state = h.home_path().join("runtime-state");
    crate::harness::wait_until(
        STARTUP,
        Duration::from_millis(100),
        || match std::fs::read_to_string(&runtime_state) {
            Ok(state) if state == "ready" => Ok(()),
            last => Err(format!("runtime-state is {last:?}")),
        },
    );
    h.wait_for_timeout("Takeover", STARTUP);
    h.send_keys("Enter");
    h.wait_for_timeout("LIVE", STARTUP);
    h.wait_for_timeout("TAKEOVER_READY", STARTUP);

    let socket = h.home_path().join("tmux.sock");
    let agent_session = list_sessions_on(&socket)
        .into_iter()
        .find(|name| name.starts_with("aoe_dev_") && !name.starts_with("aoe_e2e_"))
        .expect("agent tmux session exists");
    let tui_owner = crate::harness::wait_until(STARTUP, Duration::from_millis(50), || {
        let owner = show_option(&socket, &agent_session, "@aoe_size_owner");
        if owner.starts_with("tui-") {
            Ok(owner)
        } else {
            Err(format!(
                "the TUI never took the size lock; holder is {owner:?}"
            ))
        }
    });

    // Fork: the live worker arms its VT pipe shortly after it takes the size lock, and may
    // first arm and drop another. A Web socket that connects before the live worker's pipe
    // holds takes the free pipe and reports the grid, so wait until the pipe the pane holds
    // is the one the live worker adopted.
    crate::harness::wait_until(STARTUP, Duration::from_millis(50), || {
        let adopted = std::fs::read_to_string(gate.join("adopted-owner")).unwrap_or_default();
        let pipe = show_option(&socket, &agent_session, "@aoe_vt_pipe_owner");
        if !adopted.is_empty() && pipe == adopted {
            Ok(())
        } else {
            Err(format!(
                "the live worker's VT pipe never held; adopted {adopted:?}, pane holds {pipe:?}"
            ))
        }
    });

    let api = app_dir_in(h.home_path()).join("daemon/api.sock");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let stream = tokio::net::UnixStream::connect(&api)
            .await
            .expect("connect api.sock");
        let (mut ws, _) = tokio_tungstenite::client_async(
            format!("ws://localhost/sessions/{id}/live-ws"),
            stream,
        )
        .await
        .expect("live-ws upgrade");
        async fn until<S>(
            ws: &mut S,
            timeout: Duration,
            what: &str,
            mut done: impl FnMut(&serde_json::Value) -> bool,
        ) -> serde_json::Value
        where
            S: futures_util::Stream<Item = Result<Ws, tokio_tungstenite::tungstenite::Error>>
                + Unpin,
        {
            tokio::time::timeout(timeout, async {
                loop {
                    match ws.next().await {
                        Some(Ok(Ws::Text(text))) => {
                            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                            if done(&value) {
                                return value;
                            }
                        }
                        Some(Ok(_)) => {}
                        other => panic!("socket ended waiting for {what}: {other:?}"),
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        }

        ws.send(Ws::Text(r#"{"type":"resize","cols":80,"rows":24}"#.into()))
            .await
            .unwrap();
        // The capture loop announces the transport on its own task, so it may arrive before
        // or after the resize's size_owner reply.
        let (mut owner, mut fallback) = (None, None);
        until(
            &mut ws,
            Duration::from_secs(10),
            "size_owner and transport",
            |v| {
                match v["type"].as_str() {
                    Some("size_owner") if owner.is_none() => owner = Some(v.clone()),
                    Some("transport") if fallback.is_none() => fallback = Some(v.clone()),
                    _ => {}
                }
                owner.is_some() && fallback.is_some()
            },
        )
        .await;
        let (owner, fallback) = (owner.unwrap(), fallback.unwrap());
        assert_eq!(owner["is_owner"], false, "{owner}");
        assert_eq!(owner["owner"], "tui", "{owner}");
        assert_eq!(fallback["grid"], false, "{fallback}");
        ws.send(Ws::Text(r#"{"type":"claim"}"#.into()))
            .await
            .unwrap();
        until(&mut ws, Duration::from_secs(10), "Web ownership", |v| {
            v["type"] == "size_owner" && v["is_owner"] == true
        })
        .await;
        let owner = show_option(&socket, &agent_session, "@aoe_size_owner");
        assert!(
            owner.starts_with("live-") && owner != tui_owner,
            "{owner:?}"
        );
        h.wait_for_timeout("Web dashboard took control", STARTUP);

        ws.send(Ws::Text(r#"{"type":"resync"}"#.into()))
            .await
            .unwrap();
        let ready = until(&mut ws, Duration::from_secs(10), "fresh output", |v| {
            v["type"] == "frame" && v.to_string().contains("TAKEOVER_READY")
        })
        .await;
        assert!(!ready.to_string().contains("TAKEOVER_REPLY:TAKEOVER_INPUT"));
        ws.send(Ws::Binary(b"TAKEOVER_INPUT\r".to_vec().into()))
            .await
            .unwrap();
        until(
            &mut ws,
            Duration::from_secs(10),
            "input acknowledgement",
            |v| {
                matches!(v["type"].as_str(), Some("frame" | "patch"))
                    && v.to_string().contains("TAKEOVER_REPLY:TAKEOVER_INPUT")
            },
        )
        .await;
        let _ = ws.close(None).await;
    });
}

/// Reading a history too deep for the grid captures only when the pane changes. A redrawn line
/// leaves the history as long as it was, so only the grid can tell.
#[test]
#[parallel]
fn a_redrawn_line_reaches_a_viewer_reading_a_history_too_deep_for_the_grid() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as Ws;

    require_tmux!();
    if !tmux_supports_vt_pipe() {
        eprintln!("Skipping test: tmux 3.4+ required for a VT pipe");
        return;
    }
    let mut h = TuiTestHarness::new_in_tmp("live_deep_reading");
    h.stop_daemon_on_drop();
    let bin = h.install_path_command("fake-agent");
    let gate = h.home_path().join("redraw");
    let agent = format!(
        r#"#!/bin/sh
seq 1 2100
until [ -e "{}" ]; do sleep 0.05; done
printf '\rREDRAWN'
sleep 300
"#,
        gate.display(),
    );
    std::fs::write(bin.join("fake-agent"), agent).expect("write agent");
    h.run_cli_ok(&["serve", "--core-only"]);
    let project = h.project_path();
    h.run_cli_ok(&["add", project.to_str().unwrap(), "-t", "Reading"]);
    let sessions = h.read_sessions();
    let row = crate::harness::session_by_title(&sessions, "Reading");
    let id = row["id"].as_str().expect("session id").to_string();
    h.run_cli_ok(&["session", "start", &id]);

    let api = app_dir_in(h.home_path()).join("daemon/api.sock");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let stream = tokio::net::UnixStream::connect(&api)
            .await
            .expect("connect");
        let url = format!("ws://localhost/sessions/{id}/live-ws");
        let (mut ws, _) = tokio_tungstenite::client_async(url, stream)
            .await
            .expect("upgrade");
        ws.send(Ws::Text(r#"{"type":"resize","cols":80,"rows":24}"#.into()))
            .await
            .unwrap();
        let mut transport = None;
        for (send, grid, text) in [
            (None, true, "2100"),
            (Some(r#"{"type":"window","lines":2200}"#), false, "2100"),
            (None, false, "REDRAWN"),
        ] {
            if let Some(send) = send {
                ws.send(Ws::Text(send.into())).await.unwrap();
            }
            if text == "REDRAWN" {
                std::fs::write(&gate, "").unwrap();
            }
            let seen = tokio::time::timeout(Duration::from_secs(30), async {
                while let Some(Ok(message)) = ws.next().await {
                    let Ws::Text(json) = message else { continue };
                    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
                    if value["type"] == "transport" {
                        transport = value["grid"].as_bool();
                    }
                    if transport == Some(grid) && json.contains(text) {
                        return true;
                    }
                }
                false
            })
            .await;
            assert_eq!(
                seen,
                Ok(true),
                "no {text} with grid={grid}, transport {transport:?}"
            );
        }
    });
}
