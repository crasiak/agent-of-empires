use super::*;
use crate::tui::dialogs::ContextMenuAction;

#[test]
#[serial]
fn work_arc_consent_is_explicit_durable_and_bound_to_the_confirmed_conversation() {
    let mut pi = observed_fork_parent("pi");
    pi.source_profile = "test".into();
    let id = pi.id.clone();
    let mut env = seeded_env(test_home(), &[pi], true);
    env.view.selected_session = Some(id.clone());
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    assert!(!env.view.get_instance(&id).unwrap().work_arc_enabled);
    assert_eq!(
        env.view.confirm_dialog.as_ref().unwrap().action(),
        "enable_work_arc"
    );
    env.view.dispatch_confirm_submit("enable_work_arc");
    assert!(env.view.get_instance(&id).unwrap().work_arc_enabled);
    assert!(Storage::new_unwatched("test").unwrap().load().unwrap()[0].work_arc_enabled);
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    let row = Storage::new_unwatched("test")
        .unwrap()
        .load()
        .unwrap()
        .remove(0);
    assert!(!row.work_arc_enabled);
    assert!(row.work_arc.record.is_none());
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    env.view
        .instances
        .get_mut(&id)
        .unwrap()
        .set_agent_conversation(Some("different".into()), None, None);
    env.view.dispatch_confirm_submit("enable_work_arc");
    assert!(!env.view.get_instance(&id).unwrap().work_arc_enabled);
}

#[test]
#[serial]
fn work_arc_pause_and_resume_retain_document_history_and_budget() {
    let home = test_home();
    let mut fixture = Fixture::new(home.0.path());
    let bound = arc::read_arc_source(&fixture.session).unwrap();
    let identity = bound.identity();
    let at = chrono::Utc::now();
    let nonce = fixture.session.work_arc.reserve(&identity, at).unwrap();
    fixture.session.work_arc.finish(&nonce, Some(arc::StoredArc {
        identity, at,
        arc: arc::WorkArc::from_json(r#"{"goal":"Stable goal","now":"Reported progress","remaining":"Checks","next":"Review"}"#).unwrap(),
        selected_route: "fake/route".into(), provider: "fake".into(), model: "synthetic".into(), usage: None,
    }), None);
    let retained = fixture.session.work_arc.record.clone();
    let id = fixture.session.id.clone();
    let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
    env.view.selected_session = Some(id.clone());
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    let storage = Storage::new_unwatched("test").unwrap();
    let paused = storage.load().unwrap().remove(0);
    assert!(!paused.work_arc_enabled);
    assert_eq!(paused.work_arc.record, retained, "pause is not erasure");
    assert_eq!(arc::projection(&paused).label(), "paused");
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    env.view.dispatch_confirm_submit("enable_work_arc");
    let mut resumed = storage.load().unwrap().remove(0);
    assert!(resumed.work_arc_enabled);
    assert_eq!(resumed.work_arc.record, retained);
    let mut later = retained.as_ref().unwrap().identity.clone();
    later.leaf = "later".into();
    assert!(
        resumed
            .work_arc
            .reserve(&later, at + chrono::Duration::minutes(1))
            .is_none(),
        "resume cannot reset cooldown"
    );
}

use crate::session::work_arc::{self as arc, test_support::Fixture, ArcStatus};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

type FakeRequest = (tokio::io::BufReader<tokio::net::UnixStream>, Value);

struct FakeRoute {
    available: std::sync::Arc<std::sync::atomic::AtomicBool>,
    generations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    reads: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for FakeRoute {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn fake_route(fixture: &Fixture) -> (FakeRoute, tokio::sync::mpsc::Receiver<FakeRequest>) {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };
    fixture.listener.set_nonblocking(true).unwrap();
    let listener =
        tokio::net::UnixListener::from_std(fixture.listener.try_clone().unwrap()).unwrap();
    let available = Arc::new(AtomicBool::new(true));
    let generations = Arc::new(AtomicUsize::new(0));
    let ready = available.clone();
    let attempts = generations.clone();
    let reads = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed_reads = reads.clone();
    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            let mut line = String::new();
            let count = stream.read_line(&mut line).await.unwrap();
            observed_reads
                .lock()
                .unwrap()
                .push(line.as_bytes().to_vec());
            if count == 0 {
                continue;
            }
            let request: Value = serde_json::from_str(&line).unwrap();
            if request["op"] == "status" {
                assert!(request.get("input").is_none(), "status contains no excerpt");
                let reply = if ready.load(Ordering::SeqCst) {
                    json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/virtual"})
                } else {
                    json!({"ok":false,"nonce":request["nonce"],"error":"unavailable"})
                };
                stream
                    .get_mut()
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            } else {
                attempts.fetch_add(1, Ordering::SeqCst);
                if sender.send((stream, request)).await.is_err() {
                    break;
                }
            }
        }
    });
    (
        FakeRoute {
            available,
            generations,
            reads,
            task,
        },
        receiver,
    )
}

fn allow_refresh(env: &mut TestEnv, id: &str) {
    let storage = Storage::new_unwatched("test").unwrap();
    storage
        .update(|rows, _| {
            let row = rows.iter_mut().find(|r| r.id == id).unwrap();
            let mut value = serde_json::to_value(&row.work_arc).unwrap();
            value["attempts"] = json!([chrono::Utc::now() - chrono::Duration::minutes(6)]);
            let record = row.work_arc.record.clone();
            let document = row.work_arc.document.clone();
            row.work_arc = serde_json::from_value(value).unwrap();
            row.work_arc.record = record;
            row.work_arc.document = document;
            Ok(())
        })
        .unwrap();
    env.view.work_arc_refresh.checked = None;
}

async fn complete_refresh(env: &mut TestEnv) {
    assert!(env.view.tick_work_arc());
    let task = env.view.work_arc_refresh.task.take().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    env.view.tick_work_arc();
}

#[tokio::test]
#[serial]
async fn slice1_session_arc_preview_two_sessions_handoff_pause_restart_and_history() {
    let home = test_home();
    let mut first = Fixture::new(home.0.path());
    first.session.title = "Arc Alpha".into();
    let second_root = home.0.path().join("second");
    std::fs::create_dir(&second_root).unwrap();
    let mut second = Fixture::new_with_ids(
        &second_root,
        "33333333-3333-4333-8333-333333333333",
        "44444444-4444-4444-8444-444444444444",
    );
    second.session.title = "Arc Beta".into();
    let (first_route, mut first_requests) = fake_route(&first);
    let (second_route, mut second_requests) = fake_route(&second);
    let first_server = tokio::spawn(async move {
        for progress in ["Alpha initial progress", "Alpha successor progress"] {
            let (mut stream, request) = first_requests.recv().await.unwrap();
            let reply = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/local","provider":"synthetic","model":"no-inference",
                "usage":{"input":12,"output":5},"text":json!({"goal":"Alpha stable goal","now":progress,"remaining":"Alpha checks","next":"Alpha review"}).to_string()});
            stream
                .get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let second_server = tokio::spawn(async move {
        let (mut stream, request) = second_requests.recv().await.unwrap();
        let reply = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/local","provider":"synthetic","model":"no-inference",
            "usage":{"input":9,"output":3},"text":r#"{"goal":"Beta independent goal","now":"Beta progress","remaining":"Beta checks","next":"Beta review"}"#});
        stream
            .get_mut()
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    });
    let mut env = seeded_env(home, &[first.session.clone(), second.session.clone()], true);
    let first_id = first.session.id.clone();
    let second_id = second.session.id.clone();
    let select = |view: &mut HomeView, id: &str| {
        view.cursor = view
            .flat_items
            .iter()
            .position(|item| matches!(item, Item::Session { id: row_id, .. } if row_id == id))
            .unwrap();
        view.update_selected();
    };
    select(&mut env.view, &first_id);
    complete_refresh(&mut env).await;
    let initial = env
        .view
        .get_instance(&first_id)
        .unwrap()
        .work_arc
        .document
        .clone()
        .unwrap();
    let screen = render_home_to_string(&mut env.view, 160, 46);
    assert!(
        screen.contains("Alpha stable goal") && !screen.contains("Beta independent goal"),
        "{screen}"
    );
    println!("SLICE1 PREVIEW 1: Alpha current\n{screen}");
    select(&mut env.view, &second_id);
    complete_refresh(&mut env).await;
    let beta = env
        .view
        .get_instance(&second_id)
        .unwrap()
        .work_arc
        .document
        .clone()
        .unwrap();
    let screen = render_home_to_string(&mut env.view, 160, 46);
    assert!(
        screen.contains("Beta independent goal") && !screen.contains("Alpha stable goal"),
        "{screen}"
    );
    println!("SLICE1 PREVIEW 2: Beta independent\n{screen}");
    first.handoff("55555555-5555-4555-8555-555555555555");
    let storage = Storage::new_unwatched("test").unwrap();
    storage
        .update(|rows, _| {
            rows.iter_mut()
                .find(|row| row.id == first_id)
                .unwrap()
                .set_agent_conversation(
                    first.session.agent_session_id.clone(),
                    first.session.agent_session_binding.clone(),
                    None,
                );
            Ok(())
        })
        .unwrap();
    // The daemon owns the conversation fields, so the handoff arrives in its next frame.
    publish_stored_rows(&mut env, 1);
    select(&mut env.view, &first_id);
    assert_eq!(
        env.view
            .get_instance(&first_id)
            .unwrap()
            .work_arc
            .document
            .as_ref(),
        Some(&initial)
    );
    let screen = render_home_to_string(&mut env.view, 160, 46);
    assert!(
        screen.contains("carried forward") && screen.contains("Alpha stable goal"),
        "{screen}"
    );
    println!("SLICE1 PREVIEW 3: handoff retains field times and provenance\n{screen}");
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    assert!(!env.view.get_instance(&first_id).unwrap().work_arc_enabled);
    assert!(!env.view.tick_work_arc());
    env.view = test_view(Some("test"));
    select(&mut env.view, &first_id);
    let screen = render_home_to_string(&mut env.view, 160, 46);
    assert!(
        screen.contains("paused") && screen.contains("menu: expand"),
        "{screen}"
    );
    // Field rows are reserved only while the arc is enabled, so a paused arc
    // keeps its record but leaves the fields to the expand view.
    assert!(!screen.contains("Alpha stable goal"), "{screen}");
    assert_eq!(
        env.view
            .get_instance(&first_id)
            .unwrap()
            .work_arc
            .document
            .as_ref(),
        Some(&initial)
    );
    println!("SLICE1 PREVIEW 4: paused document survives fresh HomeView\n{screen}");
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ExpandWorkArc);
    let expanded = render_home_to_string(&mut env.view, 160, 46);
    assert!(
        expanded.contains("Observed:")
            && expanded.contains("Changed:")
            && expanded.contains("carried forward"),
        "{expanded}"
    );
    println!("SLICE1 PREVIEW 5: per-field local datetimes\n{expanded}");
    env.view.handle_key(key(KeyCode::Esc), None);
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    env.view.handle_key(key(KeyCode::Left), None);
    env.view.handle_key(key(KeyCode::Enter), None);
    assert!(env.view.confirm_dialog.is_none());
    assert!(env.view.get_instance(&first_id).unwrap().work_arc_enabled);
    complete_refresh(&mut env).await;
    assert_eq!(
        first_route
            .generations
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "resume cannot reset durable limits"
    );
    assert_eq!(
        env.view
            .get_instance(&first_id)
            .unwrap()
            .work_arc
            .document
            .as_ref(),
        Some(&initial)
    );
    allow_refresh(&mut env, &first_id);
    complete_refresh(&mut env).await;
    let row = env.view.get_instance(&first_id).unwrap();
    let latest = row.work_arc.document.as_ref().unwrap();
    assert_eq!(
        latest.fields[0], initial.fields[0],
        "copied Goal is not a fresh observation"
    );
    assert_eq!(
        latest.fields[1].source.pi_id,
        first.session.agent_session_id.as_deref().unwrap()
    );
    assert_eq!(storage.work_arc_history(row, 8).unwrap().len(), 2);
    assert_eq!(
        env.view
            .get_instance(&second_id)
            .unwrap()
            .work_arc
            .document
            .as_ref(),
        Some(&beta)
    );
    let latest_revision = latest.revision.clone();
    let screen = render_home_to_string(&mut env.view, 160, 46);
    assert!(screen.contains("Alpha successor progress"), "{screen}");
    println!("SLICE1 PREVIEW 6: successor updates Alpha, Beta unchanged\n{screen}");
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ExpandWorkArc);
    env.view.handle_key(key(KeyCode::End), None);
    let screen = render_home_to_string(&mut env.view, 160, 46);
    assert!(
        screen.contains("Recent history")
            && screen.contains("Alpha initial progress")
            && screen.contains("Alpha successor progress"),
        "{screen}"
    );
    println!("SLICE1 PREVIEW 7: retained audit history\n{screen}");
    println!("SLICE1 AUDIT: initial={} latest={} history=2; Beta revision={} history=1; fake generations Alpha=2 Beta={}; no provider inference", initial.revision, latest_revision, beta.revision, second_route.generations.load(std::sync::atomic::Ordering::SeqCst));
    first_server.await.unwrap();
    second_server.await.unwrap();
}

fn measured_synthetic_arc(
    row: &mut Instance,
    identity: arc::ArcIdentity,
    at: chrono::DateTime<chrono::Utc>,
    usage: Value,
) {
    let nonce = row.work_arc.reserve(&identity, at).unwrap();
    assert!(row.work_arc.finish(
        &nonce,
        Some(arc::StoredArc {
            identity,
            at,
            arc: arc::WorkArc::from_json(
                r#"{"goal":"G","now":"Synthetic cue","remaining":"Unknown","next":"Review"}"#
            )
            .unwrap(),
            selected_route: "fake/route".into(),
            provider: "fake".into(),
            model: "physical".into(),
            usage: Some(usage),
        }),
        None
    ));
}

#[tokio::test]
#[serial]
async fn queued_projection_cannot_rollback_canonical_peer_state() {
    for update_kind in ["current", "loading-final", "status-only"] {
        for pending in [false, true] {
            let home = test_home();
            let fixture = Fixture::new(home.0.path());
            let (route, mut requests) = fake_route(&fixture);
            let id = fixture.session.id.clone();
            let mut session = fixture.session.clone();
            measured_synthetic_arc(
                &mut session,
                arc::read_arc_source(&fixture.session).unwrap().identity(),
                chrono::Utc::now() - chrono::Duration::minutes(6),
                json!({"input":11}),
            );
            let mut env = seeded_env(home, &[session], true);
            env.view.selected_session = Some(id.clone());
            if update_kind == "loading-final" {
                fixture.append("requested", "initial", "Synthetic requested work");
            } else if update_kind == "status-only" {
                route
                    .available
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
            env.view.tick_work_arc();
            if update_kind == "loading-final" {
                let (mut stream, request) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
                        .await
                        .unwrap()
                        .unwrap();
                let reply = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/route","provider":"fake","model":"physical",
                    "usage":{"input":21},"text":r#"{"goal":"G","now":"Delayed reply","remaining":"Unknown","next":"Review"}"#});
                stream
                    .get_mut()
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let task = env.view.work_arc_refresh.task.take().unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap();
            fixture.append("peer-B", "initial", "Synthetic peer progress");
            let peer_identity = arc::read_arc_source(&fixture.session).unwrap().identity();
            let storage = Storage::new_unwatched("test").unwrap();
            storage
                .update(|rows, _| {
                    let row = rows.iter_mut().find(|row| row.id == id).unwrap();
                    let at = chrono::Utc::now() + chrono::Duration::minutes(6);
                    measured_synthetic_arc(
                        row,
                        peer_identity.clone(),
                        at,
                        json!({"input":77,"output":9}),
                    );
                    if pending {
                        let mut later = peer_identity.clone();
                        later.leaf = "peer-C-pending".into();
                        row.work_arc
                            .reserve(&later, at + chrono::Duration::minutes(6))
                            .unwrap();
                    }
                    Ok(())
                })
                .unwrap();
            env.view.reload_storage_only();
            env.view.selected_session = Some(id.clone());
            let canonical = env.view.get_instance(&id).unwrap().clone();
            assert_eq!(
                canonical.work_arc.record.as_ref().unwrap().identity.leaf,
                "peer-B"
            );
            assert_eq!(canonical.work_arc_status, None);
            env.view.tick_work_arc();
            let row = env.view.get_instance(&id).unwrap();
            assert_eq!(
                row.work_arc, canonical.work_arc,
                "{update_kind}, pending={pending}: no rollback of record, budget, pending or usage"
            );
            assert_eq!(
                row.work_arc_status, None,
                "stale queued status cannot replace canonical state"
            );
            assert_eq!(arc::projection(row), ArcStatus::Stale);
            assert!(env.view.work_arc_refresh.task.is_none());
        }
    }
}

#[tokio::test]
#[serial]
async fn identical_canonical_reload_still_accepts_useful_updates() {
    for transition in ["current", "loading", "final"] {
        let home = test_home();
        let fixture = Fixture::new(home.0.path());
        let (_route, mut requests) = fake_route(&fixture);
        let id = fixture.session.id.clone();
        let mut session = fixture.session.clone();
        measured_synthetic_arc(
            &mut session,
            arc::read_arc_source(&fixture.session).unwrap().identity(),
            chrono::Utc::now() - chrono::Duration::minutes(6),
            json!({"input":11}),
        );
        let mut env = seeded_env(home, &[session], true);
        env.view.selected_session = Some(id.clone());
        if transition != "current" {
            fixture.append("requested", "initial", "Synthetic follow-up");
        }
        env.view.tick_work_arc();
        if transition != "current" {
            let (mut stream, request) =
                tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
                    .await
                    .unwrap()
                    .unwrap();
            if transition == "loading" {
                env.view.reload_storage_only();
                env.view.selected_session = Some(id.clone());
                assert!(env.view.tick_work_arc());
                assert_eq!(
                    arc::projection(env.view.get_instance(&id).unwrap()),
                    ArcStatus::Loading
                );
            }
            let reply = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/route","provider":"fake","model":"physical",
                "usage":{"input":21},"text":r#"{"goal":"G","now":"Completed","remaining":"Unknown","next":"Review"}"#});
            stream
                .get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
        let task = env.view.work_arc_refresh.task.take().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        env.view.reload_storage_only();
        env.view.selected_session = Some(id.clone());
        let canonical = env.view.get_instance(&id).unwrap().work_arc.clone();
        assert!(env.view.tick_work_arc(), "{transition}");
        let row = env.view.get_instance(&id).unwrap();
        assert_eq!(row.work_arc, canonical, "{transition}");
        assert_eq!(arc::projection(row), ArcStatus::Current, "{transition}");
    }
}

#[tokio::test(flavor = "current_thread")]
#[serial]
async fn ui_invalidation_cancels_write_without_polling_the_refresh_future() {
    let home = test_home();
    let fixture = Fixture::new(home.0.path());
    let (mut route, _requests) = fake_route(&fixture);
    let id = fixture.session.id.clone();
    let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
    env.view.selected_session = Some(id.clone());
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let (finished, done) = std::sync::mpsc::channel();
    *arc::test_support::WRITE_GATE.lock().unwrap() = Some((id.clone(), entered, gate, finished));
    env.view.tick_work_arc();
    tokio::time::timeout(std::time::Duration::from_secs(5), ready)
        .await
        .unwrap()
        .unwrap();
    let reads_before = route.reads.lock().unwrap().len();
    assert_eq!(
        route.generations.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    env.view.selected_session = None;
    env.view.invalidate_work_arc_selection();
    release.send(()).unwrap();
    // This blocks the sole runtime thread: the outer refresh cannot poll cancellation first.
    done.recv_timeout(std::time::Duration::from_secs(2))
        .expect("send worker returned while outer future stayed unpolled");
    let task = env.view.work_arc_refresh.task.take().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while route.reads.lock().unwrap().len() == reads_before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("server observed the generation connection reach data or EOF");
    let reads = route.reads.lock().unwrap()[reads_before..].to_vec();
    let generations = route.generations.load(std::sync::atomic::Ordering::SeqCst);
    route.task.abort();
    assert!((&mut route.task).await.unwrap_err().is_cancelled());
    let row = Storage::new_unwatched("test")
        .unwrap()
        .load()
        .unwrap()
        .remove(0);
    let state = serde_json::to_value(&row.work_arc).unwrap();
    assert!(row.work_arc_enabled);
    assert_eq!(
        state["attempts"].as_array().unwrap().len(),
        1,
        "cancellation cannot refund a reserved attempt"
    );
    assert_eq!(row.work_arc.cost, arc::ArcCost::Unknown);
    assert!(row.work_arc.record.is_none());
    assert!(
        reads.iter().all(Vec::is_empty),
        "canceled send transmitted {} bytes before the outer future polled",
        reads.iter().map(Vec::len).sum::<usize>()
    );
    assert_eq!(generations, 0);
}

#[tokio::test]
#[serial]
async fn canonical_revocation_or_source_change_before_send_transmits_no_excerpt() {
    use std::sync::atomic::Ordering;
    for change in ["pause", "conversation", "binding", "epoch", "owner", "leaf"] {
        let home = test_home();
        let fixture = Fixture::new(home.0.path());
        let (route, _requests) = fake_route(&fixture);
        let id = fixture.session.id.clone();
        let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
        env.view.selected_session = Some(id.clone());
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        *crate::tui::home::work_arc::SEND_HOOK.lock().unwrap() = Some((id.clone(), entered, wait));
        env.view.tick_work_arc();
        tokio::time::timeout(std::time::Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(route.generations.load(Ordering::SeqCst), 0);
        if change == "leaf" {
            fixture.append("new-leaf", "initial", "New synthetic progress");
        } else {
            Storage::new_unwatched("test")
                .unwrap()
                .update(|rows, _| {
                    match change {
                        "pause" => {
                            rows[0].work_arc_enabled = false;
                            rows[0].work_arc.invalidate();
                        }
                        "conversation" => {
                            rows[0].set_agent_conversation(Some("successor".into()), None, None)
                        }
                        "binding" => {
                            rows[0].agent_session_binding.as_mut().unwrap().session_id =
                                "foreign".into()
                        }
                        "epoch" => rows[0].work_arc.invalidate(),
                        "owner" => {
                            let mut peer = rows[0].clone();
                            peer.id = Instance::new("other", "/tmp/other").id;
                            rows.push(peer);
                        }
                        _ => unreachable!(),
                    }
                    Ok(())
                })
                .unwrap();
        }
        release.send(()).unwrap();
        let mut task = env.view.work_arc_refresh.task.take().unwrap();
        let settled = tokio::time::timeout(std::time::Duration::from_secs(5), &mut task).await;
        if settled.is_err() {
            task.abort();
            let _ = task.await;
        }
        assert!(
            matches!(settled, Ok(Ok(()))),
            "{change}: guarded attempt must settle without a model reply"
        );
        assert_eq!(
            route.generations.load(Ordering::SeqCst),
            0,
            "{change}: no excerpt crosses the canonical guard"
        );
    }
}

#[tokio::test]
#[serial]
async fn corrupt_possible_owner_blocks_transcript_before_route_or_generation() {
    use std::sync::atomic::Ordering;
    let home = test_home();
    let fixture = Fixture::new(home.0.path());
    let (route, _requests) = fake_route(&fixture);
    let id = fixture.session.id.clone();
    let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
    env.view.selected_session = Some(id);
    let storage = Storage::new_unwatched("test").unwrap();
    let path = storage.sessions_path();
    let mut rows: Vec<Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    rows.push(json!({"id":fixture.session.id,"agent_session_id":fixture.session.agent_session_id,"work_arc":"damaged"}));
    let raw = serde_json::to_vec(&rows).unwrap();
    std::fs::write(path, &raw).unwrap();
    *arc::test_support::SOURCE_READS.lock().unwrap() = Some((fixture.transcript.clone(), 0));
    complete_refresh(&mut env).await;
    let (_, reads) = arc::test_support::SOURCE_READS
        .lock()
        .unwrap()
        .take()
        .unwrap();
    assert_eq!(
        reads, 0,
        "unknown ownership blocks before opening the transcript"
    );
    assert_eq!(route.generations.load(Ordering::SeqCst), 0);
    assert_eq!(
        std::fs::read(path).unwrap(),
        raw,
        "guard does not repair or prune the store"
    );
    assert!(path.with_file_name("sessions.corrupt.jsonl").exists());
}

#[tokio::test]
#[serial]
async fn work_arc_controller_tracks_synthetic_progress_branches_and_completion_with_durable_budget()
{
    let home = test_home();
    let fixture = Fixture::new(home.0.path());
    let (_route, mut requests) = fake_route(&fixture);
    let id = fixture.session.id.clone();
    let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
    env.view.selected_session = Some(id.clone());
    let server = tokio::spawn(async move {
        for now in [
            "Proposed plan",
            "Reported implementation",
            "Blocked on review",
            "Returned to main branch",
            "Agent reports complete",
        ] {
            let (mut stream, request) = requests.recv().await.unwrap();
            assert_eq!(request["instance_id"], id);
            assert!(request["input"]
                .as_str()
                .unwrap()
                .contains("Synthetic goal"));
            let reply = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/virtual","provider":"fake","model":"physical",
                "usage":{"input":10,"output":4},"text":json!({"goal":"Implement widget","now":now,"remaining":"Unknown","next":"Review reported evidence"}).to_string()});
            stream
                .get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let id = fixture.session.id.clone();
    for (leaf, parent, evidence) in [
        ("initial", "goal", ""),
        ("progress", "initial", "Reported implementation"),
        ("detour", "initial", "Blocked on review"),
        ("return", "progress", "Returned to main branch"),
        ("complete", "return", "Agent reports complete"),
    ] {
        if leaf != "initial" {
            fixture.append(leaf, parent, evidence);
            allow_refresh(&mut env, &id);
        }
        complete_refresh(&mut env).await;
        let row = env.view.get_instance(&id).unwrap();
        assert_eq!(arc::projection(row), ArcStatus::Current);
        assert_eq!(row.work_arc.record.as_ref().unwrap().identity.leaf, leaf);
        assert_eq!(row.work_arc.cost, arc::ArcCost::Measured);
        let stored = Storage::new_unwatched("test")
            .unwrap()
            .load()
            .unwrap()
            .remove(0);
        assert_eq!(
            arc::projection(&stored),
            ArcStatus::Stale,
            "restart needs source validation"
        );
        assert!(!serde_json::to_string(&stored.work_arc)
            .unwrap()
            .contains("Synthetic goal"));
        env.view.work_arc_refresh.checked = None;
        let storage = Storage::new_unwatched("test").unwrap();
        let metadata = std::fs::metadata(storage.sessions_path()).unwrap();
        let before = std::fs::read(storage.sessions_path()).unwrap();
        complete_refresh(&mut env).await;
        assert_eq!(
            arc::projection(env.view.get_instance(&id).unwrap()),
            ArcStatus::Current,
            "same leaf doesn't request model again"
        );
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::metadata(storage.sessions_path()).unwrap().ino(),
            metadata.ino(),
            "unchanged validation does not replace the store"
        );
        assert_eq!(std::fs::read(storage.sessions_path()).unwrap(), before);
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    fixture.append("later", "complete", "More work");
    env.view.work_arc_refresh.checked = None;
    complete_refresh(&mut env).await;
    assert_eq!(
        arc::projection(env.view.get_instance(&id).unwrap()),
        ArcStatus::Stale,
        "five-minute budget prevents another generation"
    );
}

#[tokio::test]
#[serial]
async fn work_arc_disable_aborts_live_socket_and_cannot_restore_a_late_cue() {
    let home = test_home();
    let fixture = Fixture::new(home.0.path());
    let (_route, mut requests) = fake_route(&fixture);
    let id = fixture.session.id.clone();
    let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
    env.view.selected_session = Some(id.clone());
    let (started, ready) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _request) = requests.recv().await.unwrap();
        started.send(()).unwrap();
        let mut byte = [0_u8; 1];
        assert_eq!(
            stream.read(&mut byte).await.unwrap(),
            0,
            "disable drops the model IPC"
        );
    });
    env.view.tick_work_arc();
    tokio::time::timeout(std::time::Duration::from_secs(5), ready)
        .await
        .unwrap()
        .unwrap();
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    env.view.tick_work_arc();
    let stored = Storage::new_unwatched("test")
        .unwrap()
        .load()
        .unwrap()
        .remove(0);
    assert!(!stored.work_arc_enabled);
    assert!(stored.work_arc.record.is_none());
    assert_eq!(
        arc::projection(env.view.get_instance(&id).unwrap()),
        ArcStatus::Off
    );
    assert_eq!(
        stored.work_arc.cost,
        arc::ArcCost::Unknown,
        "in-flight spend not zero"
    );
}

#[tokio::test]
#[serial]
async fn work_arc_controller_rejects_late_results_after_leaf_clear_owner_or_selection_changes() {
    for change in ["leaf", "clear", "owner", "selection", "purge"] {
        let home = test_home();
        let fixture = Fixture::new(home.0.path());
        let (_route, mut requests) = fake_route(&fixture);
        let id = fixture.session.id.clone();
        let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
        env.view.selected_session = Some(id.clone());
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, reply) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, request) = requests.recv().await.unwrap();
            started.send(()).unwrap();
            reply.await.unwrap();
            let result = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/route","provider":"fake","model":"physical",
                "text":r#"{"goal":"G","now":"Old leaf","remaining":"Unknown","next":"Review"}"#});
            let _ = stream
                .get_mut()
                .write_all(format!("{result}\n").as_bytes())
                .await;
        });
        env.view.tick_work_arc();
        tokio::time::timeout(std::time::Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        let storage = Storage::new_unwatched("test").unwrap();
        match change {
            "leaf" => fixture.append("new-leaf", "initial", "New evidence"),
            "clear" => {
                storage
                    .update(|rows, _| {
                        rows[0].set_agent_conversation(None, None, None);
                        Ok(())
                    })
                    .unwrap();
                env.view
                    .instances
                    .insert(id.clone(), storage.load().unwrap().remove(0));
            }
            "owner" => {
                let mut duplicate = fixture.session.clone();
                duplicate.id = Instance::new("other", "/tmp/other").id;
                seed_profile("other", &[duplicate]);
            }
            "selection" => env.view.selected_session = None,
            "purge" => {
                storage
                    .update(|rows, _| {
                        rows.clear();
                        Ok(())
                    })
                    .unwrap();
                env.view.instances.shift_remove(&id);
            }
            _ => unreachable!(),
        }
        env.view.tick_work_arc();
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        if let Some(task) = env.view.work_arc_refresh.task.take() {
            tokio::time::timeout(std::time::Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap();
        }
        env.view.tick_work_arc();
        assert!(
            storage
                .load()
                .unwrap()
                .iter()
                .all(|row| row.work_arc.record.is_none()),
            "{change}"
        );
        assert!(
            env.view
                .get_instance(&id)
                .is_none_or(|row| arc::projection(row) != ArcStatus::Current),
            "{change}"
        );
    }
}

#[tokio::test]
#[serial]
async fn work_arc_failed_attempt_preserves_last_good_as_stale_and_unknown_cost() {
    for unavailable in [false, true] {
        let home = test_home();
        let fixture = Fixture::new(home.0.path());
        let (_route, mut requests) = fake_route(&fixture);
        let id = fixture.session.id.clone();
        let mut session = fixture.session.clone();
        let identity = arc::read_arc_source(&session).unwrap().identity();
        let nonce = session
            .work_arc
            .reserve(&identity, chrono::Utc::now() - chrono::Duration::minutes(6))
            .unwrap();
        session.work_arc.finish(
            &nonce,
            Some(arc::StoredArc {
                identity,
                at: chrono::Utc::now(),
                arc: arc::WorkArc::from_json(
                    r#"{"goal":"G","now":"Last good","remaining":"Unknown","next":"Review"}"#,
                )
                .unwrap(),
                selected_route: "fake/route".into(),
                provider: "fake".into(),
                model: "model".into(),
                usage: Some(json!({"input":12})),
            }),
            None,
        );
        fixture.append("next", "initial", "Reported new work");
        let mut env = seeded_env(home, &[session], true);
        env.view.selected_session = Some(id.clone());
        let server = tokio::spawn(async move {
            let (mut stream, request) = requests.recv().await.unwrap();
            stream
            .get_mut()
            .write_all(
                format!(
                    "{}\n",
                    json!({"ok":false,"nonce":request["nonce"],"error":if unavailable { "unavailable" } else { "failed" },"usage":{"input":0,"output":0}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        });
        complete_refresh(&mut env).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        let row = env.view.get_instance(&id).unwrap();
        let expected = if unavailable {
            ArcStatus::Unavailable
        } else {
            ArcStatus::Failed
        };
        assert_eq!(arc::projection(row), expected);
        assert_eq!(
            row.work_arc.record.as_ref().unwrap().identity.leaf,
            "initial"
        );
        assert_eq!(
            row.work_arc.cost,
            if unavailable {
                arc::ArcCost::NoRequest
            } else {
                arc::ArcCost::Unknown
            }
        );
        env.view.work_arc_refresh.checked = None;
        complete_refresh(&mut env).await;
        assert_eq!(
            arc::projection(env.view.get_instance(&id).unwrap()),
            expected,
            "failure respects retry spacing"
        );
    }
}

#[tokio::test]
#[serial]
async fn work_arc_rejected_cue_retains_measured_attempt_usage() {
    for text in [
        "not JSON".to_owned(),
        json!({"goal":"word ".repeat(81),"now":"N","remaining":"R","next":"X"}).to_string(),
    ] {
        let home = test_home();
        let fixture = Fixture::new(home.0.path());
        let (_route, mut requests) = fake_route(&fixture);
        let id = fixture.session.id.clone();
        let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
        env.view.selected_session = Some(id.clone());
        let usage = json!({"input":25,"output":8,"cost":{"total":0.02}});
        let receipt = usage.clone();
        let server = tokio::spawn(async move {
            let (mut stream, request) = requests.recv().await.unwrap();
            let reply = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/virtual",
                "provider":"fake","model":"physical","usage":receipt,"text":text});
            stream
                .get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        });
        complete_refresh(&mut env).await;
        server.await.unwrap();
        let row = env.view.get_instance(&id).unwrap();
        assert_eq!(arc::projection(row), ArcStatus::Failed);
        assert!(row.work_arc.record.is_none());
        assert_eq!(row.work_arc.cost, arc::ArcCost::Measured);
        let state = serde_json::to_value(&row.work_arc).unwrap();
        assert_eq!(state["last_attempt_usage"], usage);
        let stored = Storage::new_unwatched("test").unwrap().load().unwrap();
        assert_eq!(serde_json::to_value(&stored[0].work_arc).unwrap(), state);
    }
}

#[tokio::test]
#[serial]
async fn unchanged_work_arc_becomes_unavailable_when_route_disappears_without_new_attempt() {
    let home = test_home();
    let fixture = Fixture::new(home.0.path());
    let (route, mut requests) = fake_route(&fixture);
    let id = fixture.session.id.clone();
    let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
    env.view.selected_session = Some(id.clone());
    let server = tokio::spawn(async move {
        let (mut stream, request) = requests.recv().await.unwrap();
        let reply = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/virtual","provider":"fake","model":"physical",
            "text":r#"{"goal":"G","now":"Last good","remaining":"Unknown","next":"Review"}"#});
        stream
            .get_mut()
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    });
    complete_refresh(&mut env).await;
    server.await.unwrap();
    assert_eq!(
        arc::projection(env.view.get_instance(&id).unwrap()),
        ArcStatus::Current
    );
    let before = Storage::new_unwatched("test")
        .unwrap()
        .load()
        .unwrap()
        .remove(0)
        .work_arc;
    route
        .available
        .store(false, std::sync::atomic::Ordering::SeqCst);
    env.view.work_arc_refresh.checked = None;
    complete_refresh(&mut env).await;
    let row = env.view.get_instance(&id).unwrap();
    assert_eq!(arc::projection(row), ArcStatus::Unavailable);
    assert_eq!(row.work_arc.record, before.record);
    assert_eq!(
        Storage::new_unwatched("test")
            .unwrap()
            .load()
            .unwrap()
            .remove(0)
            .work_arc,
        before,
        "status consumes no budget"
    );
    assert_eq!(
        route.generations.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
#[serial]
async fn work_arc_loading_survives_production_reload_only_with_unchanged_provenance_and_state() {
    let home = test_home();
    let fixture = Fixture::new(home.0.path());
    let (_route, mut requests) = fake_route(&fixture);
    let id = fixture.session.id.clone();
    let mut env = seeded_env(home, std::slice::from_ref(&fixture.session), true);
    env.view.selected_session = Some(id.clone());
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, request) = requests.recv().await.unwrap();
        started.send(()).unwrap();
        wait.await.unwrap();
        let reply = json!({"ok":true,"nonce":request["nonce"],"selected_route":"fake/virtual","provider":"fake","model":"physical",
            "text":r#"{"goal":"G","now":"N","remaining":"Unknown","next":"Review"}"#});
        stream
            .get_mut()
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    });
    env.view.tick_work_arc();
    tokio::time::timeout(std::time::Duration::from_secs(5), ready)
        .await
        .unwrap()
        .unwrap();
    env.view.tick_work_arc();
    assert_eq!(
        arc::projection(env.view.get_instance(&id).unwrap()),
        ArcStatus::Loading
    );
    env.view.reload_storage_only();
    assert_eq!(
        arc::projection(env.view.get_instance(&id).unwrap()),
        ArcStatus::Loading
    );
    release.send(()).unwrap();
    let task = env.view.work_arc_refresh.task.take().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    server.await.unwrap();
    env.view.tick_work_arc();
    assert_eq!(
        arc::projection(env.view.get_instance(&id).unwrap()),
        ArcStatus::Current
    );
    let original = env.view.get_instance(&id).unwrap().clone();
    for change in [
        "consent",
        "epoch",
        "conversation",
        "execution",
        "generation",
        "record",
    ] {
        env.view.instances.insert(id.clone(), original.clone());
        Storage::new_unwatched("test")
            .unwrap()
            .update(|rows, _| {
                rows[0] = original.clone();
                match change {
                    "consent" => rows[0].work_arc_enabled = false,
                    "epoch" => rows[0].work_arc.clear(),
                    "conversation" => {
                        rows[0].set_agent_conversation(Some("other".into()), None, None)
                    }
                    "execution" => {
                        rows[0].active_execution.as_mut().unwrap().launch_id =
                            uuid::Uuid::new_v4().to_string()
                    }
                    "generation" => rows[0].lifecycle_generation += 1,
                    "record" => {
                        rows[0].work_arc.record = None;
                        rows[0].work_arc.document = None;
                        rows[0].work_arc.revision = None;
                    }
                    _ => unreachable!(),
                }
                Ok(())
            })
            .unwrap();
        env.view.reload_storage_only();
        assert_eq!(
            env.view.get_instance(&id).unwrap().work_arc_status,
            None,
            "{change}"
        );
    }
}

#[test]
#[serial]
fn steno_arc_survives_a_reload_from_disk() {
    let mut claude = observed_fork_parent("claude");
    claude.source_profile = "test".into();
    let id = claude.id.clone();
    let mut env = seeded_env(test_home(), &[claude], true);
    let steno = arc::StenoArc {
        lines: arc::steno::ArcLines {
            goal: "Goal [w1]".into(),
            recent: "Recent [w2]".into(),
            pending: "Next [w2]".into(),
            notes: "Unknown".into(),
        },
        covered: "covered through w2 (turns 11-20); reduced w1-w2".into(),
        at: chrono::Utc::now(),
        generated_at: None,
        current: false,
        path: "/tmp/arc.json".into(),
    };
    crate::session::work_arc::steno::set_for_test(
        env.view.instances.get_mut(&id).unwrap(),
        Some(steno.clone()),
    );
    env.view.reload();
    assert_eq!(
        arc::steno::arc(env.view.get_instance(&id).unwrap()),
        Some(&steno)
    );
}

#[test]
#[serial]
fn a_cited_window_opens_and_t_drills_into_its_turns() {
    let dir = tempfile::tempdir().unwrap();
    let record = |name: &str, narrative: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.join("windows")).unwrap();
        std::fs::write(
            path.join("windows/03.json"),
            serde_json::json!({"window": 3, "turns": [21, 30], "narrative": narrative, "fields": {}})
                .to_string(),
        )
        .unwrap();
        std::fs::write(
            path.join("events.jsonl"),
            serde_json::json!({"kind": "user", "text": text, "turn": 22,
                "ts": "2026-11-21T10:00:00Z"})
            .to_string(),
        )
        .unwrap();
        arc::StenoArc {
            lines: arc::steno::ArcLines {
                goal: "Goal [w3]".into(),
                recent: "Unknown".into(),
                pending: "Unknown".into(),
                notes: "Unknown".into(),
            },
            covered: String::new(),
            at: chrono::Utc::now(),
            generated_at: None,
            current: true,
            path: path.join("derive/arc.json"),
        }
    };
    let original = record("original", "Fixed the parser.", "fix the parser");
    let other_record = record("other", "Another record.", "wrong record");
    for drift in ["unchanged", "selection", "record"] {
        let claude = observed_fork_parent("claude");
        let id = claude.id.clone();
        let mut other = Instance::new("other", "/tmp/repo");
        other.source_profile = "test".into();
        other.tool = "claude".into();
        other.agent_session_id = Some("other-conversation".into());
        let other_id = other.id.clone();
        let mut env = seeded_env(test_home(), &[claude, other], true);
        env.view.selected_session = Some(id.clone());
        crate::session::work_arc::steno::set_for_test(
            env.view.instances.get_mut(&id).unwrap(),
            Some(original.clone()),
        );
        crate::session::work_arc::steno::set_for_test(
            env.view.instances.get_mut(&other_id).unwrap(),
            Some(other_record.clone()),
        );
        env.view.open_steno_windows(&[3]);
        match drift {
            "selection" => {
                env.view.select_session_by_id(&other_id);
                assert_eq!(env.view.selected_session.as_ref(), Some(&other_id));
            }
            "record" => {
                crate::session::work_arc::steno::set_for_test(
                    env.view.instances.get_mut(&id).unwrap(),
                    Some(other_record.clone()),
                );
            }
            _ => {}
        }
        let dialog = env.view.info_dialog.as_ref().unwrap();
        assert!(dialog.title().starts_with("Window w3"));
        assert!(dialog.message().contains("Fixed the parser."));
        env.view.handle_key(key(KeyCode::Char('t')), None);
        let dialog = env.view.info_dialog.as_ref().unwrap();
        assert!(dialog.title().starts_with("Transcript w3"));
        assert!(
            dialog.message().contains("turn 22 · user\nfix the parser"),
            "{drift}: {}",
            dialog.message()
        );
        assert!(!dialog.message().contains("wrong record"));
        env.view.handle_key(key(KeyCode::Char('t')), None);
        assert!(env
            .view
            .info_dialog
            .as_ref()
            .unwrap()
            .title()
            .starts_with("Transcript w3"));
    }
}

fn steno_fixture(current: bool) -> arc::StenoArc {
    arc::StenoArc {
        lines: arc::steno::ArcLines {
            goal: "Ship the arc panel [w5]".into(),
            recent: "Ran the suite [w6]".into(),
            pending: "Open the PR [w6]".into(),
            notes: "Unknown".into(),
        },
        covered: "covered through w6".into(),
        at: chrono::Utc::now(),
        generated_at: None,
        current,
        path: "/tmp/arc.json".into(),
    }
}

#[test]
#[serial]
fn the_menu_never_grants_work_arc_consent_for_a_session_with_a_steno_arc() {
    // A session the generator cannot serve: the toggle is a no-op and is not even offered.
    let mut claude = Instance::new("claude", "/tmp/repo");
    claude.source_profile = "test".into();
    claude.tool = "claude".into();
    claude.agent_session_id = Some("native-id".into());
    let claude_id = claude.id.clone();
    let baseline = claude.work_arc.consent_version;
    // A Pi session: turning it on still needs the consent dialog.
    let mut pi = observed_fork_parent("pi");
    pi.source_profile = "test".into();
    let pi_id = pi.id.clone();
    let mut env = seeded_env(test_home(), &[claude, pi], true);
    for id in [&claude_id, &pi_id] {
        crate::session::work_arc::steno::set_for_test(
            env.view.instances.get_mut(id).unwrap(),
            Some(steno_fixture(true)),
        );
    }

    env.view.selected_session = Some(claude_id.clone());
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    assert!(env.view.confirm_dialog.is_none());
    let row = env.view.get_instance(&claude_id).unwrap();
    assert!(!row.work_arc_enabled);
    assert_eq!(row.work_arc.consent_version, baseline);
    let stored = Storage::new_unwatched("test").unwrap().load().unwrap();
    for row in &stored {
        assert!(!row.work_arc_enabled, "{}", row.id);
        assert_eq!(row.work_arc.consent_version, baseline, "{}", row.id);
    }

    env.view.selected_session = Some(pi_id.clone());
    env.view
        .dispatch_context_menu_action(ContextMenuAction::ToggleWorkArc);
    assert_eq!(
        env.view.confirm_dialog.as_ref().unwrap().action(),
        "enable_work_arc"
    );
    assert!(!env.view.get_instance(&pi_id).unwrap().work_arc_enabled);
    for row in Storage::new_unwatched("test").unwrap().load().unwrap() {
        assert!(!row.work_arc_enabled && row.work_arc.consent_version == baseline);
    }
}

fn write_steno_arc(root: &std::path::Path, sid: &str, body: &str) {
    let record = root.join("personal/claude").join(sid).join("derive");
    std::fs::create_dir_all(&record).unwrap();
    std::fs::write(record.join("arc.json"), body).unwrap();
}

fn steno_doc(sid: &str) -> String {
    format!(
        r#"{{"arc_version":2,"arc":{{"goal":"Ship it [w5]","recent":"Ran tests [w6]","pending":"Open the PR [w6]","notes":"Unknown"}},"covered":{{"session_id":"{sid}","text":"covered through w6","window":6,"turns":[51,53],"partial":true}},"words":11}}"#
    )
}

/// A temporary live root for the view, with every row's slot emptied: as at TUI start.
fn fresh_steno_root(env: &mut TestEnv) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    env.view.work_arc_refresh.steno_root = Some(root.path().to_path_buf());
    for row in env.view.instances.values_mut() {
        row.steno = Default::default();
    }
    root
}

fn steno_doc_with_goal(sid: &str, goal: &str) -> String {
    steno_doc(sid).replace("Ship it [w5]", goal)
}

fn claude_row(sid: &str) -> Instance {
    let mut claude = Instance::new("claude", "/tmp/repo");
    claude.source_profile = "test".into();
    claude.tool = "claude".into();
    claude.agent_session_id = Some(sid.into());
    claude
}

/// The arc text the panel would draw for the row, title included.
fn shown_arc_text(env: &TestEnv, id: &str) -> String {
    let (title, lines) =
        crate::tui::components::preview::arc_view(env.view.get_instance(id).unwrap());
    let lines = lines.map(|lines| lines.map(|(_, value)| value.to_string()).join(" | "));
    format!("{title} {}", lines.unwrap_or_default())
}

#[test]
#[serial]
fn the_arc_band_height_is_settled_before_selection_and_a_failed_read_is_not_current() {
    use crate::tui::components::preview::agent_info_height;
    let claude = claude_row("native-id");
    let id = claude.id.clone();
    let mut env = seeded_env(test_home(), &[claude], true);
    env.view.selected_session = None;
    let root = fresh_steno_root(&mut env);
    let height = |env: &TestEnv| agent_info_height(env.view.get_instance(&id).unwrap());
    let (without, with) = (5 + 1, 5 + 9);
    assert_eq!(height(&env), without);

    // Loaded in the background, before the row is ever selected.
    write_steno_arc(root.path(), "native-id", &steno_doc("native-id"));
    std::fs::write(
        root.path().join("personal/claude/native-id/state.json"),
        r#"{"turns":53}"#,
    )
    .unwrap();
    assert!(env.view.sweep_steno_rows_in(4));
    assert_eq!(height(&env), with);
    assert!(shown_arc_text(&env, &id).starts_with("current, "));

    // Selecting it re-reads the same arc: nothing changes, so its pane is not resized.
    env.view.selected_session = Some(id.clone());
    assert!(!env.view.refresh_steno_row(&id));
    assert_eq!(height(&env), with);

    // A failed read keeps the last good arc and the height, but never calls it current.
    write_steno_arc(root.path(), "native-id", "{\"arc_version\":2,");
    assert!(env.view.refresh_steno_row(&id));
    let row = env.view.get_instance(&id).unwrap();
    assert!(arc::steno::arc(row).is_some() && arc::steno::read_failed(row));
    assert_eq!(height(&env), with);
    let shown = shown_arc_text(&env, &id);
    assert!(shown.starts_with("stale (last read failed), "), "{shown}");
    assert!(shown.contains("Ship it [w5]"), "{shown}");
    assert!(!env.view.refresh_steno_row(&id), "still failing: no change");

    // A good read again is current again.
    write_steno_arc(root.path(), "native-id", &steno_doc("native-id"));
    assert!(env.view.refresh_steno_row(&id));
    assert!(shown_arc_text(&env, &id).starts_with("current, "));

    // Only a missing file drops it.
    std::fs::remove_file(
        root.path()
            .join("personal/claude/native-id/derive/arc.json"),
    )
    .unwrap();
    assert!(env.view.refresh_steno_row(&id));
    assert_eq!(height(&env), without);
}

/// The status.rs reload clones the displayed row and then overwrites its conversation id.
/// Whatever the new conversation's file holds, the old conversation's arc is never shown.
#[test]
#[serial]
fn a_reload_onto_another_conversation_never_shows_the_old_arc() {
    for case in ["no file", "invalid file", "oversized file", "valid file"] {
        let claude = claude_row("native-id");
        let id = claude.id.clone();
        let mut env = seeded_env(test_home(), &[claude], true);
        let root = fresh_steno_root(&mut env);
        write_steno_arc(
            root.path(),
            "native-id",
            &steno_doc_with_goal("native-id", "Old conversation goal [w5]"),
        );
        env.view
            .prime_steno_arcs(crate::tui::home::work_arc::STENO_PRIME_CAP);
        assert!(shown_arc_text(&env, &id).contains("Old conversation goal"));

        match case {
            "no file" => {}
            "invalid file" => write_steno_arc(root.path(), "successor", "{\"arc_version\":2,"),
            "oversized file" => write_steno_arc(
                root.path(),
                "successor",
                &format!("{}{}", steno_doc("successor"), " ".repeat(70 * 1024)),
            ),
            _ => write_steno_arc(
                root.path(),
                "successor",
                &steno_doc_with_goal("successor", "New conversation goal [w5]"),
            ),
        }
        let sessions = env
            .view
            .instances()
            .map(|row| {
                let mut wire =
                    crate::server::api::sessions::session_response_from_instance(row, false);
                if row.id == id {
                    wire.agent_session_id = Some("successor".into());
                }
                wire
            })
            .collect();
        env.view
            .apply_canonical_projection(&fixture_snapshot(sessions, "test", "test", 7), false)
            .unwrap();
        let row = env.view.get_instance(&id).unwrap();
        assert_eq!(row.agent_session_id.as_deref(), Some("successor"), "{case}");
        let shown = shown_arc_text(&env, &id);
        assert!(!shown.contains("Old conversation goal"), "{case}: {shown}");
        // The new conversation was looked up before the next draw: no tick needed.
        assert!(arc::steno::checked(row), "{case}");
        if case == "valid file" {
            assert!(shown.contains("New conversation goal"), "{case}: {shown}");
        } else {
            assert!(arc::steno::arc(row).is_none(), "{case}");
            assert_eq!(
                crate::tui::components::preview::agent_info_height(row),
                5 + 1,
                "{case}"
            );
        }
        // Later reads of the new conversation cannot bring the old arc back either.
        env.view.selected_session = Some(id.clone());
        env.view.refresh_steno_row(&id);
        assert!(
            !shown_arc_text(&env, &id).contains("Old conversation goal"),
            "{case}"
        );
    }
}

/// Any other path that rewrites the id in place (a successor binding, a restart) is covered
/// by the same accessor: the arc disappears at once, before any file is read.
#[test]
#[serial]
fn an_in_place_conversation_change_hides_the_arc_until_the_new_one_is_read() {
    let claude = claude_row("native-id");
    let id = claude.id.clone();
    let mut env = seeded_env(test_home(), &[claude], true);
    let root = fresh_steno_root(&mut env);
    write_steno_arc(
        root.path(),
        "native-id",
        &steno_doc_with_goal("native-id", "Old conversation goal [w5]"),
    );
    env.view
        .prime_steno_arcs(crate::tui::home::work_arc::STENO_PRIME_CAP);
    env.view.selected_session = Some(id.clone());
    env.view.open_steno_windows(&[5]);
    assert!(env.view.info_dialog.is_some());

    env.view
        .mutate_instance(&id, |row| row.agent_session_id = Some("successor".into()));
    let row = env.view.get_instance(&id).unwrap();
    assert!(arc::steno::arc(row).is_none() && !arc::steno::checked(row));
    assert!(!shown_arc_text(&env, &id).contains("Old conversation goal"));
    // The cited-window popup opened for the old conversation does not drill into its record.
    env.view.handle_key(key(KeyCode::Char('t')), None);
    let dialog = env.view.info_dialog.as_ref().unwrap();
    assert!(
        dialog.message().contains("moved to another conversation"),
        "{}",
        dialog.message()
    );
    // Back in the old conversation, its own arc is the right one to show again.
    env.view
        .mutate_instance(&id, |row| row.agent_session_id = Some("native-id".into()));
    assert!(shown_arc_text(&env, &id).contains("Old conversation goal"));
}

/// Start-up: the first snapshot settles every row's band height before the first draw, so
/// the pane pre-sizer never sizes an arc-bearing pane for the short band and back.
#[test]
#[serial]
fn the_first_snapshot_settles_every_band_before_the_first_draw() {
    use crate::tui::components::preview::agent_info_height;
    let rows: Vec<Instance> = (0..6).map(|i| claude_row(&format!("sid-{i}"))).collect();
    let ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
    let mut env = seeded_env(test_home(), &rows, true);
    let root = fresh_steno_root(&mut env);
    for i in [0, 2, 4] {
        let sid = format!("sid-{i}");
        write_steno_arc(root.path(), &sid, &steno_doc(&sid));
    }
    let sessions = env
        .view
        .instances()
        .map(|row| crate::server::api::sessions::session_response_from_instance(row, false))
        .collect();
    env.view
        .apply_canonical_projection(&fixture_snapshot(sessions, "test", "test", 3), false)
        .unwrap();
    for (i, id) in ids.iter().enumerate() {
        let row = env.view.get_instance(id).unwrap();
        assert!(arc::steno::checked(row), "{i}");
        let expected = if i % 2 == 0 { 5 + 9 } else { 5 + 1 };
        assert_eq!(agent_info_height(row), expected, "{i}");
    }
    // Nothing is left for the tick to change, so no pane is resized after the first draw.
    assert!(!env
        .view
        .prime_steno_arcs(crate::tui::home::work_arc::STENO_PENDING_PER_TICK));
}

/// The session menu built in input.rs offers "Enable/Pause work arc" only where the switch can
/// change: a Pi session (enabling goes through the consent dialog) or a session already enabled
/// (to pause it). A flag-off Claude session with a Steno arc gets only "Expand work arc".
#[test]
#[serial]
fn the_session_menu_offers_the_work_arc_switch_only_where_it_can_change() {
    let steno_off = claude_row("steno-off");
    let mut steno_on = claude_row("steno-on");
    steno_on.work_arc_enabled = true;
    let pi = observed_fork_parent("pi");
    let cases = [
        (steno_off.id.clone(), false),
        (steno_on.id.clone(), true),
        (pi.id.clone(), true),
    ];
    let mut env = seeded_env(test_home(), &[steno_off, steno_on, pi], true);
    for (id, _) in &cases {
        crate::session::work_arc::steno::set_for_test(
            env.view.instances.get_mut(id).unwrap(),
            Some(steno_fixture(true)),
        );
    }
    env.view.list_inner_area = ratatui::layout::Rect::new(1, 1, 28, 20);
    env.view.list_area = ratatui::layout::Rect::new(0, 0, 30, 22);
    for (id, offered) in cases {
        env.view.context_menu = None;
        env.view.select_session_by_id(&id);
        assert_eq!(env.view.selected_session.as_deref(), Some(id.as_str()));
        assert!(env
            .view
            .handle_right_click(5, env.view.list_inner_area.y + env.view.cursor as u16));
        assert_eq!(env.view.selected_session.as_deref(), Some(id.as_str()));
        let actions: Vec<_> = env
            .view
            .context_menu
            .as_ref()
            .expect("session menu")
            .items_for_test()
            .iter()
            .map(|(action, _)| *action)
            .collect();
        assert_eq!(
            actions.contains(&ContextMenuAction::ToggleWorkArc),
            offered,
            "{id}: {actions:?}"
        );
        assert!(actions.contains(&ContextMenuAction::ExpandWorkArc), "{id}");
    }
}
