//! Right-click on a sidebar row opens a popup menu anchored to the click. Rename routes
//! through the same helper as the `r` key, Delete through the same helper as `d`, and a
//! click outside dismisses the menu.

use super::*;
use crate::session::config::SortOrder;
use crate::session::Item;
use crate::tui::dialogs::{ContextMenuAction, DialogResult, Submenu};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

fn setup_inner(env: &mut TestEnv) {
    env.view.list_inner_area = Rect::new(1, 1, 28, 10);
    env.view.list_area = Rect::new(0, 0, 30, 12);
}

#[test]
#[serial]
fn right_click_on_session_opens_session_menu_and_moves_cursor() {
    let mut env = create_test_env_with_sessions(3);
    setup_inner(&mut env);
    env.view.cursor = 0;
    env.view.update_selected();
    assert!(!env.view.has_dialog());

    // Click the third visible row (inner.y + 2 == 3) -> flat_items[2].
    assert!(env.view.handle_right_click(5, 3));
    assert_eq!(env.view.cursor, 2, "cursor should move to clicked row");
    assert!(
        env.view.has_dialog(),
        "an open context menu counts as a dialog"
    );
    let menu = env
        .view
        .context_menu
        .as_ref()
        .expect("context_menu should be open");
    assert_eq!(menu.selected_action(), ContextMenuAction::NewFromSelection);
    // The selected item is a session, not a group.
    assert!(matches!(
        env.view.flat_items[env.view.cursor],
        Item::Session { .. }
    ));
}

/// Session-menu entries route through the same helpers as their keys: Rename like `r`,
/// Archive like `z` (immediate, no dialog), Delete like `d`. Esc cancels without a dialog.
/// The menu reads New Session / Rename / Move to group (Groups grouping) / Archive / Snooze /
/// Mark unread / Hide / Add project / Highlight › / Delete.
#[test]
#[serial]
fn session_menu_entries_route_like_their_keys() {
    type Check = fn(&HomeView, &str) -> bool;
    let cases: [(&str, usize, KeyCode, Check); 4] = [
        ("rename", 1, KeyCode::Enter, |v, _| {
            v.rename_dialog.is_some()
        }),
        ("archive", 3, KeyCode::Enter, |v, id| {
            v.get_instance(id).unwrap().is_archived()
        }),
        ("delete", 9, KeyCode::Enter, |v, _| {
            v.unified_delete_dialog.is_some()
        }),
        ("esc", 0, KeyCode::Esc, |v, _| {
            v.rename_dialog.is_none() && v.unified_delete_dialog.is_none()
        }),
    ];
    for (label, downs, submit, check) in cases {
        let mut env = create_test_env_with_sessions(2);
        disable_delete_to_trash();
        setup_inner(&mut env);
        assert!(env.view.handle_right_click(5, 1), "{label}");
        let id = env.view.selected_session.clone().unwrap();
        assert!(
            !env.view.get_instance(&id).unwrap().is_archived(),
            "{label}"
        );
        // Archive is not optimistic in the daemon-first TUI: the row only flips when
        // the canonical snapshot lands, so the interaction is settled through the feed
        // (the helper no-ops for the cases that submit nothing).
        with_canonical_archive(&mut env, |env| {
            for _ in 0..downs {
                env.view.handle_key(key(KeyCode::Down), None);
            }
            env.view.handle_key(key(submit), None);
        });
        assert!(env.view.context_menu.is_none(), "{label}: menu closes");
        assert!(check(&env.view, &id), "{label}");
    }
}

/// An archived row's context menu offers Unarchive, and picking it restores
/// the session.
#[test]
#[serial]
fn right_click_unarchive_action_restores_session() {
    let mut env = create_test_env_with_sessions(2);
    setup_inner(&mut env);
    // Reveal the section and archive the first row so it stays visible.
    env.view.archived_section_collapsed = false;
    env.view.cursor = 0;
    env.view.update_selected();
    let id = env.view.selected_session.clone().unwrap();
    with_canonical_archive(&mut env, |env| {
        env.view.toggle_archive_at_cursor().unwrap();
    });
    assert!(env.view.get_instance(&id).unwrap().is_archived());

    // Right-click the archived row: its menu must read "Unarchive".
    let idx = env
        .view
        .flat_items
        .iter()
        .position(|it| matches!(it, Item::Session { id: i, .. } if i == &id))
        .expect("archived row must be visible");
    // The archived session row renders in the pinned shelf; render a real
    // frame so the shelf rect is populated, then right-click that row.
    render_geometry(&mut env.view);
    let row = shelf_row_for_idx(&env.view, idx);
    assert!(env.view.handle_right_click(5, row));
    let labels: Vec<&str> = env
        .view
        .context_menu
        .as_ref()
        .unwrap()
        .items_for_test()
        .iter()
        .map(|(_, l)| l.as_str())
        .collect();
    // Default sort here is Newest, where Snooze is gated out. The unread
    // toggle is always-on (any sort) and defaults on. The row has no observed
    // conversation, so Fork is gated out
    // (`right_click_fork_requires_provenance_not_a_tool_label`). Manual
    // grouping adds "Move to group" after Rename; the row is ungrouped, so no
    // "Remove from group". Menu is New Session / Rename / Move to group /
    // Unarchive / Mark unread / Add project / Highlight › / Delete, then upstream's
    // session-level AoE tools reach row, which every session row gets.
    assert_eq!(
        labels,
        vec![
            "New Session",
            "Rename",
            "Move to group",
            "Unarchive",
            "Snooze",
            "Mark unread",
            // Fork: upstream v1.32 adds Hide to every session row's menu.
            "Hide",
            "Add project",
            "Highlight ›",
            "Delete",
            "AoE tools reach: set to own tree",
        ]
    );

    with_canonical_archive(&mut env, |env| {
        env.view.handle_key(key(KeyCode::Down), None); // New Session -> Rename
        env.view.handle_key(key(KeyCode::Down), None); // Rename -> Move to group
        env.view.handle_key(key(KeyCode::Down), None); // Move to group -> Unarchive
        env.view.handle_key(key(KeyCode::Enter), None);
    });
    assert!(
        !env.view.get_instance(&id).unwrap().is_archived(),
        "context-menu Unarchive must unarchive the session"
    );
}

/// A trashed row's menu offers Restore (#4116) instead of the live-row triage items.
#[tokio::test]
#[serial]
async fn right_click_trashed_row_offers_restore() {
    let mut env = create_test_env_with_sessions(2);
    setup_inner(&mut env);
    env.view.trashed_section_collapsed = false;
    let id = env.view.instance_at(0).id.clone();
    let state = native_state(&["test"]).await;
    apply_published(&mut env.view, &state).await;
    super::pickers_groups_sort::settle_trash(&state, &mut env.view, &id).await;
    assert!(env.view.get_instance(&id).unwrap().is_trashed());

    let idx = env
        .view
        .flat_items
        .iter()
        .position(|it| matches!(it, Item::Session { id: i, .. } if i == &id))
        .expect("trashed row must be visible");
    render_geometry(&mut env.view);
    let row = shelf_row_for_idx(&env.view, idx);
    assert!(env.view.handle_right_click(5, row));
    let menu = env.view.context_menu.as_ref().expect("menu open");
    assert_eq!(
        menu.items_for_test()
            .iter()
            .map(|(action, label)| (*action, label.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (ContextMenuAction::Restore, "Restore"),
            (ContextMenuAction::Delete, "Delete"),
        ]
    );

    super::pickers_groups_sort::settle_row_command(
        &state,
        &mut env.view,
        &id,
        crate::tui::session_feed::SessionRequest::Restore,
        |view| {
            view.handle_key(key(KeyCode::Enter), None);
            assert!(view.context_menu.is_none());
            Ok(())
        },
    )
    .await
    .unwrap();
    assert!(
        !env.view.get_instance(&id).unwrap().is_trashed(),
        "context-menu Restore must restore the session"
    );
}

#[test]
#[serial]
fn trash_context_menu_rejects_changed_target() {
    use crate::tui::session_feed::SessionFeedResult;
    use std::sync::Arc;

    for change in ["generation", "profile", "purge", "restore", "selection"] {
        for delete in [false, true] {
            for mouse in [false, true] {
                let mut env = create_test_env_with_sessions(2);
                env.view.trashed_section_collapsed = false;
                for instance in env.view.cloned_instances() {
                    env.view.mutate_instance(&instance.id, |row| row.trash());
                }
                let id = env.view.instances().next().unwrap().id.clone();
                env.view
                    .session_feed
                    .publish_for_test(super::session_feed_tests::daemon_snapshot(
                        &env.view, &id, "Stopped",
                    ));
                env.view.apply_session_feed();
                let idx = env
                    .view
                    .flat_items
                    .iter()
                    .position(
                        |item| matches!(item, Item::Session { id: target, .. } if target == &id),
                    )
                    .unwrap();
                render_geometry(&mut env.view);
                let row = shelf_row_for_idx(&env.view, idx);
                assert!(env.view.handle_right_click(5, row));
                assert!(env.view.context_menu.is_some());
                let SessionFeedResult::Snapshot(mut snapshot) =
                    super::session_feed_tests::daemon_snapshot(&env.view, &id, "Stopped")
                else {
                    unreachable!()
                };
                let next = Arc::make_mut(&mut snapshot);
                match change {
                    "generation" => next.contents.sessions[0].lifecycle_generation += 1,
                    "profile" => next.contents.sessions[0].profile = "other".into(),
                    "purge" => next.contents.sessions.retain(|row| row.id != id),
                    "restore" => next.contents.sessions[0].trashed_at = None,
                    "selection" => {}
                    _ => unreachable!(),
                }
                env.view
                    .session_feed
                    .publish_for_test(SessionFeedResult::Snapshot(snapshot));
                env.view.apply_session_feed();
                if change == "selection" {
                    let other = env
                        .view
                        .instances()
                        .find(|row| row.id != id)
                        .unwrap()
                        .id
                        .clone();
                    env.view.select_session_by_id(&other);
                }
                let mut requests = env.view.session_feed.request_driver_for_test();
                if mouse {
                    render_geometry(&mut env.view);
                    let menu_y = row.saturating_add(1).min(36);
                    env.view
                        .handle_context_menu_click(7, menu_y + 1 + u16::from(delete));
                } else {
                    if delete {
                        send_key(&mut env, KeyCode::Down);
                    }
                    send_key(&mut env, KeyCode::Enter);
                }
                assert!(env.view.context_menu.is_none(), "{change}, delete={delete}");
                assert!(
                    env.view.unified_delete_dialog.is_none(),
                    "{change}, delete={delete}"
                );
                assert!(
                    env.view.pending_trash_session.is_none(),
                    "{change}, delete={delete}"
                );
                assert!(
                    requests(Err("unexpected menu action".into())).is_none(),
                    "{change}, delete={delete}"
                );
            }
        }
    }
}

#[test]
#[serial]
fn right_click_fork_requires_provenance_not_a_tool_label() {
    let mut env = create_test_env_empty();
    let mut parent = observed_fork_parent("claude");
    let id = parent.id.clone();
    let binding = parent.agent_session_binding.take();
    env.view.add_instance(parent);
    env.view.flat_items = env.view.build_flat_items();
    setup_inner(&mut env);
    assert!(env.view.handle_right_click(5, 1));
    assert!(!env
        .view
        .context_menu
        .as_ref()
        .unwrap()
        .items_for_test()
        .iter()
        .any(|(action, _)| *action == ContextMenuAction::Fork));
    env.view.context_menu = None;
    env.view.mutate_instance(&id, |instance| {
        instance.agent_session_binding = binding;
        instance.tool = "status-alias".into();
    });
    assert!(env.view.handle_right_click(5, 1));
    let actions: Vec<ContextMenuAction> = env
        .view
        .context_menu
        .as_ref()
        .unwrap()
        .items_for_test()
        .iter()
        .map(|(a, _)| *a)
        .collect();
    assert!(
        actions.contains(&ContextMenuAction::Fork),
        "a forkable agent (claude) must show the Fork row"
    );
}

/// A resume-only agent (gemini declares `ForkStrategy::Unsupported`) cannot fork, so the
/// menu omits the "Fork session" row rather than offering an action the palette would
/// refuse.
#[test]
#[serial]
fn right_click_session_menu_hides_fork_for_unforkable_agent() {
    let mut env = create_test_env_with_sessions(1);
    setup_inner(&mut env);
    let id = match &env.view.flat_items[0] {
        Item::Session { id, .. } => id.clone(),
        _ => panic!("expected a session row"),
    };
    env.view
        .mutate_instance(&id, |inst| inst.tool = "gemini".to_string());
    env.view.flat_items = env.view.build_flat_items();
    assert!(env.view.handle_right_click(5, 1));
    let actions: Vec<ContextMenuAction> = env
        .view
        .context_menu
        .as_ref()
        .unwrap()
        .items_for_test()
        .iter()
        .map(|(a, _)| *a)
        .collect();
    assert!(
        !actions.contains(&ContextMenuAction::Fork),
        "a resume-only agent (gemini) must not show the Fork row"
    );
}

/// Drill into the open menu's Highlight submenu with `l` and list its rows.
fn highlight_submenu_actions(env: &mut TestEnv) -> Vec<ContextMenuAction> {
    let menu = env.view.context_menu.as_mut().unwrap();
    assert!(matches!(
        menu.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)),
        DialogResult::Continue
    ));
    menu.items_for_test().iter().map(|(a, _)| *a).collect()
}

#[test]
#[serial]
fn right_click_session_menu_offers_highlight_actions() {
    let mut env = create_test_env_with_sessions(1);
    setup_inner(&mut env);
    assert!(env.view.handle_right_click(5, 1));
    let top: Vec<ContextMenuAction> = env
        .view
        .context_menu
        .as_ref()
        .unwrap()
        .items_for_test()
        .iter()
        .map(|(a, _)| *a)
        .collect();
    assert!(top.contains(&ContextMenuAction::Open(Submenu::Highlight)));
    assert!(!top.contains(&ContextMenuAction::SessionColor(Some("red"))));

    let actions = highlight_submenu_actions(&mut env);
    assert!(actions.contains(&ContextMenuAction::SessionColor(Some("red"))));
    assert!(actions.contains(&ContextMenuAction::SessionColor(Some("amber"))));
    assert!(actions.contains(&ContextMenuAction::SessionColor(Some("green"))));
    assert!(actions.contains(&ContextMenuAction::SessionColor(Some("purple"))));
    assert!(actions.contains(&ContextMenuAction::SessionColor(Some("teal"))));
    assert!(!actions.contains(&ContextMenuAction::SessionColor(None)));
}

#[test]
#[serial]
fn right_click_session_menu_clear_highlight_appears_only_when_set() {
    let mut env = create_test_env_with_sessions(1);
    setup_inner(&mut env);
    let id = match &env.view.flat_items[0] {
        Item::Session { id, .. } => id.clone(),
        _ => panic!("expected a session row"),
    };
    publish_fixture_row(&mut env.view, &id, |row| {
        row.color = Some("green".into());
    });

    assert!(env.view.handle_right_click(5, 1));
    let actions = highlight_submenu_actions(&mut env);
    assert!(actions.contains(&ContextMenuAction::SessionColor(None)));
}

#[test]
#[serial]
fn context_menu_highlight_action_persists_and_clears_color() {
    let mut env = create_test_env_with_sessions(1);
    setup_inner(&mut env);
    env.view.handle_right_click(5, 1);
    let id = env.view.selected_session.clone().unwrap();

    env.view
        .dispatch_context_menu_action(ContextMenuAction::SessionColor(Some("red")));
    assert_eq!(
        env.view.get_instance(&id).unwrap().color.as_deref(),
        Some("red")
    );
    let row = crate::session::Storage::new_unwatched("test")
        .unwrap()
        .load()
        .unwrap()
        .into_iter()
        .find(|inst| inst.id == id)
        .unwrap();
    assert_eq!(row.color.as_deref(), Some("red"));

    env.view
        .dispatch_context_menu_action(ContextMenuAction::SessionColor(None));
    assert_eq!(env.view.get_instance(&id).unwrap().color, None);
    let row = crate::session::Storage::new_unwatched("test")
        .unwrap()
        .load()
        .unwrap()
        .into_iter()
        .find(|inst| inst.id == id)
        .unwrap();
    assert_eq!(row.color, None);
}

#[test]
#[serial]
fn context_menu_highlight_action_toggles_same_color_off() {
    let mut env = create_test_env_with_sessions(1);
    setup_inner(&mut env);
    env.view.handle_right_click(5, 1);
    let id = env.view.selected_session.clone().unwrap();

    env.view
        .dispatch_context_menu_action(ContextMenuAction::SessionColor(Some("amber")));
    assert_eq!(
        env.view.get_instance(&id).unwrap().color.as_deref(),
        Some("amber")
    );

    env.view
        .dispatch_context_menu_action(ContextMenuAction::SessionColor(Some("amber")));
    assert_eq!(env.view.get_instance(&id).unwrap().color, None);
    let row = crate::session::Storage::new_unwatched("test")
        .unwrap()
        .load()
        .unwrap()
        .into_iter()
        .find(|inst| inst.id == id)
        .unwrap();
    assert_eq!(row.color, None);
}

#[test]
#[serial]
fn context_menu_highlight_actions_hidden_when_setting_is_off() {
    let mut env = create_test_env_with_sessions(1);
    setup_inner(&mut env);
    env.view.show_session_colors = false;

    assert!(env.view.handle_right_click(5, 1));
    let actions: Vec<ContextMenuAction> = env
        .view
        .context_menu
        .as_ref()
        .unwrap()
        .items_for_test()
        .iter()
        .map(|(a, _)| *a)
        .collect();

    assert!(!actions.iter().any(|action| matches!(
        action,
        ContextMenuAction::SessionColor(_) | ContextMenuAction::Open(Submenu::Highlight)
    )));
}

/// Purple and teal have no theme slot, so their dot is a fixed hue that still follows the
/// theme into palette mode. The dot is read off an unselected row, where selection contrast
/// cannot swap its color.
#[test]
#[serial]
fn purple_and_teal_highlights_persist_and_draw_fixed_hue_dots() {
    use ratatui::style::Color;
    for (action, name, rgb) in [
        (
            ContextMenuAction::SessionColor(Some("purple")),
            "purple",
            (0xa8, 0x55, 0xf7),
        ),
        (
            ContextMenuAction::SessionColor(Some("teal")),
            "teal",
            (0x14, 0xb8, 0xa6),
        ),
    ] {
        let mut env = create_test_env_with_sessions(2);
        setup_inner(&mut env);
        env.view.handle_right_click(5, 1);
        let id = env.view.selected_session.clone().unwrap();
        env.view.dispatch_context_menu_action(action);
        assert_eq!(
            env.view.get_instance(&id).unwrap().color.as_deref(),
            Some(name)
        );
        env.view.cursor = 1;
        env.view.update_selected();
        assert_ne!(env.view.selected_session.as_deref(), Some(id.as_str()));

        for palette_mode in [false, true] {
            let theme = crate::tui::styles::load_theme_with_mode("empire", palette_mode);
            let want = theme.fixed_hue(rgb.0, rgb.1, rgb.2);
            assert_eq!(matches!(want, Color::Indexed(_)), palette_mode, "{name}");
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
            terminal
                .draw(|f| env.view.render(f, f.area(), &theme, None))
                .unwrap();
            // Status icons share the glyph, so count only dots in the highlight hue.
            let dots = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .filter(|cell| cell.symbol() == "\u{25cf}" && cell.fg == want)
                .count();
            assert_eq!(dots, 1, "{name}, palette_mode={palette_mode}");
        }
    }
}

fn menu_actions(env: &TestEnv) -> Vec<ContextMenuAction> {
    env.view
        .context_menu
        .as_ref()
        .expect("context_menu should be open")
        .items_for_test()
        .iter()
        .map(|(a, _)| *a)
        .collect()
}

/// Screen row of the first session whose grouped state matches `grouped`.
fn session_row(env: &TestEnv, grouped: bool) -> u16 {
    let idx = env
        .view
        .flat_items
        .iter()
        .position(|item| match item {
            Item::Session { id, .. } => env
                .view
                .get_instance(id)
                .is_some_and(|inst| !inst.group_path.is_empty() == grouped),
            _ => false,
        })
        .expect("test env should have a matching session row");
    env.view.list_inner_area.y + idx as u16
}

/// Manual grouping offers "Move to group" on every session row and "Remove
/// from group" only on a row that is currently in a group.
#[test]
#[serial]
fn right_click_session_menu_offers_group_actions_in_manual_mode() {
    let mut env = create_test_env_with_groups();
    setup_inner(&mut env);

    assert!(env.view.handle_right_click(5, session_row(&env, false)));
    let actions = menu_actions(&env);
    assert!(actions.contains(&ContextMenuAction::MoveToGroup));
    assert!(!actions.contains(&ContextMenuAction::RemoveFromGroup));

    env.view.context_menu = None;
    assert!(env.view.handle_right_click(5, session_row(&env, true)));
    let actions = menu_actions(&env);
    assert!(actions.contains(&ContextMenuAction::MoveToGroup));
    assert!(actions.contains(&ContextMenuAction::RemoveFromGroup));
}

/// Project and org grouping never show manual groups, so a move there would
/// look like a no-op; both entries stay off outside manual mode.
#[test]
#[serial]
fn right_click_session_menu_hides_group_actions_outside_manual_mode() {
    use crate::session::config::GroupByMode;
    let mut env = create_test_env_with_groups();
    setup_inner(&mut env);
    let mode = GroupByMode::Project;
    env.view.group_by = mode;
    env.view.flat_items = env.view.build_flat_items();
    env.view.context_menu = None;
    let idx = env
        .view
        .flat_items
        .iter()
        .position(|item| matches!(item, Item::Session { .. }))
        .expect("session row");
    let row = env.view.list_inner_area.y + idx as u16;
    assert!(env.view.handle_right_click(5, row));
    let actions = menu_actions(&env);
    assert!(
        !actions.contains(&ContextMenuAction::MoveToGroup),
        "{mode:?}"
    );
    assert!(
        !actions.contains(&ContextMenuAction::RemoveFromGroup),
        "{mode:?}"
    );
}

/// "Move to group" opens the Edit Session dialog with the cursor already on
/// the group field, so typing lands in the group rather than the title.
#[test]
#[serial]
fn context_menu_move_to_group_opens_edit_dialog_on_group_field() {
    let mut env = create_test_env_with_groups();
    setup_inner(&mut env);
    env.view.handle_right_click(5, session_row(&env, false));
    env.view.context_menu = None;
    env.view
        .dispatch_context_menu_action(ContextMenuAction::MoveToGroup);

    env.view.handle_key(key(KeyCode::Char('x')), None);
    let dialog = env
        .view
        .rename_dialog
        .as_ref()
        .expect("Move to group should open the edit dialog");
    assert_eq!(dialog.title_value(), "");
    assert_eq!(dialog.group_value(), "x");
}

/// "Remove from group" submits an ungroup for the session, with no follow-up dialog.
#[test]
#[serial]
fn context_menu_remove_from_group_clears_group_path() {
    let mut env = create_test_env_with_groups();
    setup_inner(&mut env);
    env.view.handle_right_click(5, session_row(&env, true));
    let id = env.view.selected_session.clone().unwrap();
    env.view.context_menu = None;
    let mut respond = env.view.session_feed.request_driver_for_test();
    env.view
        .dispatch_context_menu_action(ContextMenuAction::RemoveFromGroup);

    assert!(env.view.rename_dialog.is_none());
    let (captured, request) = respond(Err("fixture".into())).expect("ungroup submitted");
    assert_eq!(captured, id);
    assert!(matches!(
        request,
        crate::tui::session_feed::SessionRequest::Rename(body)
            if body.group.as_deref() == Some("") && body.title.is_none()
    ));
}

/// The Snooze row mirrors the `'h'` keybinding, which fires only in Attention sort, so the
/// menu omits it in every other sort. For a forkable agent the Fork row is sort-independent.
#[test]
#[serial]
fn right_click_session_menu_offers_snooze_and_fork() {
    let mut env = create_test_env_empty();
    env.view.add_instance(observed_fork_parent("claude"));
    env.view.add_instance(observed_fork_parent("claude"));
    setup_inner(&mut env);

    for sort in [SortOrder::Custom, SortOrder::Name] {
        env.view.sort_order = sort;
        env.view.flat_items = env.view.build_flat_items();
        assert!(env.view.handle_right_click(5, 1), "{sort:?}");
        let actions: Vec<ContextMenuAction> = env
            .view
            .context_menu
            .as_ref()
            .unwrap()
            .items_for_test()
            .iter()
            .map(|(a, _)| *a)
            .collect();
        assert!(
            actions.contains(&ContextMenuAction::ToggleSnooze),
            "{sort:?}"
        );
        assert!(actions.contains(&ContextMenuAction::Fork), "{sort:?}");
        env.view.context_menu = None;
    }
}

/// Clicks that open neither a menu nor a dialog.
#[test]
#[serial]
fn sidebar_clicks_that_open_nothing() {
    type Click = fn(&mut HomeView) -> bool;
    // Sessions occupy inner rows 0 and 1 (y=1, y=2); y=5 is empty list space, y=50 is
    // past the list.
    let cases: [(&str, bool, Click); 3] = [
        ("right-click past the list", false, |v| {
            v.handle_right_click(5, 50)
        }),
        ("right-click under an overlay", true, |v| {
            v.handle_right_click(5, 1)
        }),
        ("menu click with no menu open", false, |v| {
            v.handle_context_menu_click(5, 5)
        }),
    ];
    let mut env = create_test_env_with_sessions(2);
    setup_inner(&mut env);
    for (label, overlay, click) in cases {
        env.view.show_help = overlay;
        assert!(!click(&mut env.view), "{label}");
        assert!(env.view.context_menu.is_none(), "{label}");
        assert!(env.view.new_dialog.is_none(), "{label}");
    }
}

#[test]
#[serial]
fn right_click_on_empty_sidebar_opens_empty_menu() {
    // Right-clicking the empty area opens the dedicated 3-item menu, so the mouse reaches
    // New / Sort / Grouping the way `n`/`o`/`g` do.
    let mut env = create_test_env_with_sessions(2);
    setup_inner(&mut env);
    assert!(env.view.handle_right_click(5, 5));
    let menu = env.view.context_menu.as_ref().expect("menu opened");
    let labels: Vec<String> = menu
        .items_for_test()
        .iter()
        .map(|(_, label)| label.clone())
        .collect();
    assert_eq!(
        labels,
        vec!["New Session", "Change Sort", "Change Grouping"]
    );
}

/// Hit a key through the home view's handle_key path so the dispatch tests run the wiring
/// real input does. Click and keyboard both funnel through `dispatch_context_menu_action`,
/// so this covers the dispatcher without mocking the menu's `last_area`.
fn send_key(env: &mut crate::tui::home::tests::TestEnv, code: crossterm::event::KeyCode) {
    env.view.handle_key(
        crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE),
        None,
    );
}

/// An open Hidden section shows its sessions' subagents, and each line resolves to its session.
#[test]
#[serial]
fn hidden_rows_list_their_subagents() {
    let mut rows = [
        instance_in("one", "/tmp/one", ""),
        instance_in("two", "/tmp/two", ""),
    ];
    rows.iter_mut().for_each(Instance::hide);
    let mut env = seeded_env(test_home(), &rows, true);
    let view = &mut env.view;
    view.hidden_section_collapsed = false;
    for row in &rows {
        let child = crate::daemon::SubagentSummary {
            id: "child".into(),
            title: "child task".into(),
            state: "running".into(),
        };
        view.structured_subagents
            .insert(row.id.clone(), (vec![child], 1));
    }
    view.rebuild_flat_items();
    let screen = render_home_to_string(view, 120, 40);

    let shelf = view.shelf_inner_area;
    let lines: Vec<_> = screen
        .lines()
        .enumerate()
        .skip(shelf.y as usize)
        .take(shelf.height as usize)
        .map(|(y, text)| {
            let idx = view.resolve_row_to_index(shelf.x, y as u16);
            (idx, text.contains("child task"))
        })
        .collect();
    assert_eq!(
        lines,
        [
            (Some(0), false),
            (Some(1), false),
            (Some(1), true),
            (Some(2), false),
            (Some(2), true),
        ]
    );
}

/// Picking the hide row sends what it named, even when another Client has since changed the
/// mark or moved the session to a different hidden group.
#[test]
#[serial]
fn the_hide_row_sends_what_it_named() {
    use crate::daemon::{NamespaceMutation, SessionMutation};
    let mut own = instance_in("own", "/tmp/own", "work");
    own.hide();
    let rows = [
        instance_in("plain", "/tmp/plain", "work"),
        own,
        instance_in("member", "/tmp/member", "old"),
        instance_in("peer", "/tmp/peer", "other"),
    ];
    for (row, label, group) in [
        ("plain", "Hide", None),
        ("own", "Unhide", None),
        ("member", "Unhide group", Some("old")),
        ("work", "Hide Group", Some("work")),
        ("old", "Unhide Group", Some("old")),
    ] {
        let mut env = seeded_env(test_home(), &rows, true);
        let view = &mut env.view;
        view.hidden_section_collapsed = false;
        let tree = view.group_trees.get_mut("test").unwrap();
        tree.set_hidden("old", true);
        tree.set_hidden("other", true);
        view.rebuild_flat_items();
        render_geometry(view);
        let is_row = |item: &Item| match item {
            Item::Session { id, .. } => view.get_instance(id).unwrap().title == row,
            Item::Group { path, .. } => path == row,
            _ => false,
        };
        let idx = view.flat_items.iter().position(is_row).unwrap();
        let y = match view.shelf_start() {
            Some(start) if idx >= start => shelf_row_for_idx(view, idx),
            _ => view.list_inner_area.y + idx as u16,
        };
        assert!(view.handle_right_click(5, y), "{row}");
        let items = view.context_menu.as_ref().unwrap().items_for_test();
        let at = items.iter().position(|(_, shown)| *shown == label);
        for _ in 0..at.unwrap_or_else(|| panic!("{row}: no {label} in {items:?}")) {
            view.handle_key(key(KeyCode::Down), None);
        }

        for inst in view.cloned_instances() {
            view.mutate_instance(&inst.id, |inst| match inst.title.as_str() {
                "plain" => inst.hide(),
                "own" => inst.unhide(),
                "member" => inst.group_path = "other".into(),
                _ => {}
            });
        }
        let tree = view.group_trees.get_mut("test").unwrap();
        tree.set_hidden("work", true);
        tree.set_hidden("old", false);
        view.rebuild_flat_items();

        let hidden = !label.starts_with("Unhide");
        if let Some(group) = group {
            let mut respond = view.session_feed.namespace_driver_for_test();
            view.handle_key(key(KeyCode::Enter), None);
            let sent = respond(Err("refused".into()));
            assert!(
                matches!(&sent, Some(NamespaceMutation::HideGroup(body)) if body.group.profile == "test" && body.group.path == group && body.hidden == hidden),
                "{row}"
            );
        } else {
            let mut respond = view.session_feed.command_driver_for_test();
            view.handle_key(key(KeyCode::Enter), None);
            let sent = respond(Err("refused".into()));
            assert!(
                matches!(&sent, Some((id, SessionMutation::Hidden(body))) if view.get_instance(id).unwrap().title == row && body.hidden == hidden),
                "{row}"
            );
        }
    }
}

/// The Hide key sends what the row's menu offers, in both hotkey modes and in the menu.
#[test]
#[serial]
fn the_hide_key_toggles_sessions_and_groups() {
    use crate::daemon::{NamespaceMutation, SessionMutation};
    let mut own = instance_in("own", "/tmp/own", "work");
    own.hide();
    let rows = [
        instance_in("plain", "/tmp/plain", "work"),
        own,
        instance_in("member", "/tmp/member", "old"),
    ];
    for (strict, in_menu, pressed) in [(false, false, 'w'), (true, false, 'W'), (false, true, 'w')]
    {
        for (row, group, hidden) in [
            ("plain", None, true),
            ("own", None, false),
            ("work", Some("work"), true),
            ("old", Some("old"), false),
        ] {
            let case = format!("{row} strict={strict} menu={in_menu}");
            let mut env = seeded_env(test_home(), &rows, true);
            let view = &mut env.view;
            view.strict_hotkeys = strict;
            view.hidden_section_collapsed = false;
            view.group_trees
                .get_mut("test")
                .unwrap()
                .set_hidden("old", true);
            view.rebuild_flat_items();
            let is_row = |item: &Item| match item {
                Item::Session { id, .. } => view.get_instance(id).unwrap().title == row,
                Item::Group { path, .. } => path == row,
                _ => false,
            };
            view.cursor = view.flat_items.iter().position(is_row).unwrap();
            view.update_selected();
            if in_menu {
                let target = view.hide_target_at_cursor().unwrap();
                view.context_menu = Some(
                    crate::tui::dialogs::ContextMenuDialog::for_group((0, 0)).with_hide(target),
                );
            }
            if group.is_some() {
                let mut respond = view.session_feed.namespace_driver_for_test();
                view.handle_key(key(KeyCode::Char(pressed)), None);
                let Some(NamespaceMutation::HideGroup(body)) = respond(Err("refused".into()))
                else {
                    panic!("{case}: no group change");
                };
                assert_eq!(
                    (Some(body.group.path.as_str()), body.hidden),
                    (group, hidden),
                    "{case}"
                );
            } else {
                let mut respond = view.session_feed.command_driver_for_test();
                view.handle_key(key(KeyCode::Char(pressed)), None);
                let Some((id, SessionMutation::Hidden(body))) = respond(Err("refused".into()))
                else {
                    panic!("{case}: no session change");
                };
                let title = view.get_instance(&id).unwrap().title.as_str();
                assert_eq!((title, body.hidden), (row, hidden), "{case}");
            }
        }
    }
}
