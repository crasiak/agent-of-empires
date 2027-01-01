//! `y` hides stopped sessions inside groups and shows `shown/total` on their headers.

use super::*;
use crate::session::config::{GroupByMode, SortOrder};
use crate::session::Status;

fn with_status(mut inst: Instance, status: Status) -> Instance {
    inst.status = status;
    inst
}

/// `util`: one idle session and two stopped; `ops`: two stopped; one stopped session in no group.
fn env_with_stopped(manual: bool) -> TestEnv {
    let instances = [
        with_status(instance_in("util-live", "/tmp/util", "util"), Status::Idle),
        with_status(
            instance_in("util-stopped-a", "/tmp/util", "util"),
            Status::Stopped,
        ),
        with_status(
            instance_in("util-stopped-b", "/tmp/util", "util"),
            Status::Stopped,
        ),
        with_status(
            instance_in("ops-stopped-a", "/tmp/ops", "ops"),
            Status::Stopped,
        ),
        with_status(
            instance_in("ops-stopped-b", "/tmp/ops", "ops"),
            Status::Stopped,
        ),
        with_status(
            Instance::new("loose-stopped", "/tmp/loose"),
            Status::Stopped,
        ),
    ];
    let home = test_home();
    crate::session::update_config(|config| config.session.hide_empty_groups = false).unwrap();
    seeded_env(home, &instances, manual)
}

fn session_titles(view: &HomeView) -> Vec<String> {
    view.flat_items
        .iter()
        .filter_map(|item| match item {
            Item::Session { id, .. } => view.get_instance(id).map(|i| i.title.clone()),
            _ => None,
        })
        .collect()
}

fn header_text(view: &HomeView, group: &str) -> String {
    let item = view
        .flat_items
        .iter()
        .find(|item| matches!(item, Item::Group { path, .. } if path == group))
        .unwrap_or_else(|| panic!("no {group} header"));
    rendered_row_text(view, item)
}

fn publish_statuses(view: &mut HomeView, updates: &[(&str, Status)]) {
    let mut snapshot = view
        .session_feed
        .applied_snapshot()
        .unwrap()
        .as_ref()
        .clone();
    snapshot.cursor.revision += 1;
    for (id, status) in updates {
        let row = snapshot
            .contents
            .sessions
            .iter_mut()
            .find(|row| row.id == *id)
            .unwrap();
        row.status = status.wire_str().to_string();
    }
    let cursor = snapshot.cursor.clone();
    view.session_feed
        .publish_for_test(crate::tui::session_feed::SessionFeedResult::Snapshot(
            Arc::new(snapshot),
        ));
    assert!(view.apply_session_feed());
    assert!(view.session_feed.receipt_applied(&cursor));
}

fn press_y(env: &mut TestEnv) {
    env.view.handle_key(key(KeyCode::Char('y')), None);
}

#[test]
#[serial]
fn y_hides_stopped_sessions_in_groups_and_counts_them_on_the_header() {
    let mut env = env_with_stopped(true);
    assert_eq!(session_titles(&env.view).len(), 6);
    assert!(header_text(&env.view, "util").contains("util (3)"));

    press_y(&mut env);
    let shown = session_titles(&env.view);
    assert!(shown.contains(&"util-live".to_string()));
    assert!(
        shown.contains(&"loose-stopped".to_string()),
        "a session in no group is never hidden"
    );
    assert!(shown.iter().all(|t| !t.contains("-stopped-")), "{shown:?}");
    assert!(header_text(&env.view, "util").contains("util (1/3)"));
    assert!(
        header_text(&env.view, "ops").contains("ops (0/2)"),
        "a group whose sessions are all hidden keeps its header"
    );

    press_y(&mut env);
    assert_eq!(session_titles(&env.view).len(), 6);
    assert!(header_text(&env.view, "util").contains("util (3)"));
}

#[test]
#[serial]
fn hide_stopped_composes_with_highlight_filters_and_project_aliases() {
    use crate::session::repo_appearance::{RepoAppearance, RepoColor};

    let instances: Vec<_> = [
        ("alpha-live", "alpha", Status::Idle, "red"),
        ("alpha-stopped", "alpha", Status::Stopped, "red"),
        ("alpha-excluded", "alpha", Status::Stopped, "green"),
        ("beta-stopped", "beta", Status::Stopped, "red"),
        ("gamma-excluded", "gamma", Status::Idle, "green"),
    ]
    .into_iter()
    .map(|(title, group, status, color)| {
        let mut inst = with_status(instance_in(title, &format!("/tmp/{group}"), group), status);
        inst.color = Some(color.into());
        inst
    })
    .collect();

    for grouping in [GroupByMode::Group, GroupByMode::Project] {
        let mut env = seeded_env(test_home(), &instances, true);
        env.view.hide_empty_groups = false;
        env.view.group_by = grouping;
        env.view.sort_order = SortOrder::Name;
        for group in ["alpha", "beta", "gamma"] {
            env.view.repo_appearances.insert(
                format!("/tmp/{group}"),
                RepoAppearance {
                    alias: (group == "alpha").then(|| "Alias".into()),
                    color: Some(RepoColor::Sky),
                },
            );
        }
        env.view.highlight_filters.sessions = vec![Some("red".into())];
        env.view.highlight_filters.projects = vec![Some(RepoColor::Sky)];
        env.view.search_query = Input::new("beta-stopped".into());
        env.view.rebuild_flat_items();
        select_session(&mut env, "beta-stopped");
        assert_eq!(env.view.search_matches.len(), 1);

        press_y(&mut env);
        assert_eq!(session_titles(&env.view), ["alpha-live"]);
        let label = if grouping == GroupByMode::Project {
            "Alias"
        } else {
            "alpha"
        };
        assert!(header_text(&env.view, "alpha").contains(&format!("{label} (1/2)")));
        assert!(header_text(&env.view, "beta").contains("beta (0/1)"));
        assert!(!env
            .view
            .flat_items
            .iter()
            .any(|item| matches!(item, Item::Group { path, .. } if path == "gamma")));
        assert_eq!(env.view.selected_group.as_deref(), Some("beta"));
        assert!(env.view.selected_session.is_none());
        assert!(env.view.search_matches.is_empty());

        press_y(&mut env);
        assert_eq!(session_titles(&env.view).len(), 3);
        assert_eq!(env.view.search_matches.len(), 1);
        assert!(matches!(
            &env.view.flat_items[env.view.search_matches[0]],
            Item::Session { id, .. } if env.view.get_instance(id).unwrap().title == "beta-stopped"
        ));
    }
}

/// Project grouping derives its groups from the repo, so hiding follows those groups too.
#[test]
#[serial]
fn project_grouping_hides_by_its_own_groups() {
    let mut env = env_with_stopped(false);
    env.view.group_by = GroupByMode::Project;
    env.view.rebuild_flat_items();
    assert_eq!(session_titles(&env.view).len(), 6);

    press_y(&mut env);
    assert_eq!(session_titles(&env.view), vec!["util-live".to_string()]);
    assert!(header_text(&env.view, "util").contains("util (1/3)"));
    assert!(header_text(&env.view, "loose").contains("loose (0/1)"));
}

/// `session.hide_snoozed_with_stopped` folds snoozed sessions into the rows `y` hides; a session
/// in no manual group stays visible either way.
#[test]
#[serial]
fn the_setting_hides_snoozed_sessions_with_stopped_ones() {
    let mut snoozed = with_status(
        instance_in("util-snoozed", "/tmp/util", "util"),
        Status::Waiting,
    );
    snoozed.snooze(30);
    let mut loose = with_status(
        Instance::new("loose-snoozed", "/tmp/loose"),
        Status::Waiting,
    );
    loose.snooze(30);
    let mut env = seeded_env(
        test_home(),
        &[
            with_status(instance_in("util-live", "/tmp/util", "util"), Status::Idle),
            with_status(
                instance_in("util-stopped", "/tmp/util", "util"),
                Status::Stopped,
            ),
            snoozed,
            loose,
        ],
        true,
    );

    press_y(&mut env);
    let shown = session_titles(&env.view);
    assert!(shown.contains(&"util-snoozed".to_string()), "{shown:?}");
    assert!(!shown.contains(&"util-stopped".to_string()), "{shown:?}");
    assert!(header_text(&env.view, "util").contains("util (2/3)"));

    env.view.hide_snoozed_with_stopped = true;
    env.view.rebuild_flat_items();
    let shown = session_titles(&env.view);
    assert!(!shown.contains(&"util-snoozed".to_string()), "{shown:?}");
    assert!(
        shown.contains(&"loose-snoozed".to_string()),
        "a session in no group is never hidden: {shown:?}"
    );
    assert!(header_text(&env.view, "util").contains("util (1/3)"));
}

/// Editing `session.hide_snoozed_with_stopped` while `y` is on re-filters the list on the next
/// config refresh, in both directions.
#[test]
#[serial]
fn a_config_refresh_applies_the_setting_while_stopped_sessions_are_hidden() {
    let mut snoozed = with_status(
        instance_in("util-snoozed", "/tmp/util", "util"),
        Status::Waiting,
    );
    snoozed.snooze(30);
    let mut env = seeded_env(
        test_home(),
        &[
            with_status(instance_in("util-live", "/tmp/util", "util"), Status::Idle),
            with_status(
                instance_in("util-stopped", "/tmp/util", "util"),
                Status::Stopped,
            ),
            snoozed,
        ],
        true,
    );

    press_y(&mut env);
    assert!(
        session_titles(&env.view).contains(&"util-snoozed".to_string()),
        "the setting is still off"
    );

    fn set(view: &mut HomeView, on: bool) {
        crate::session::update_config(|config| {
            config.session.hide_snoozed_with_stopped = on;
        })
        .unwrap();
        view.refresh_from_config(ConfigRefreshOrigin::Interactive);
    }

    set(&mut env.view, true);
    assert!(env.view.hide_snoozed_with_stopped);
    assert_eq!(session_titles(&env.view), vec!["util-live".to_string()]);
    assert!(header_text(&env.view, "util").contains("util (1/3)"));

    set(&mut env.view, false);
    assert!(session_titles(&env.view).contains(&"util-snoozed".to_string()));
    assert!(header_text(&env.view, "util").contains("util (2/3)"));
}

/// Archived sessions keep their own section, so hiding stopped never drops one.
#[test]
#[serial]
fn the_archived_section_hides_nothing() {
    let mut archived = with_status(
        instance_in("util-archived", "/tmp/util", "util"),
        Status::Stopped,
    );
    archived.archived_at = Some(crate::time::Timestamp::now());
    let mut env = seeded_env(
        test_home(),
        &[
            with_status(instance_in("util-live", "/tmp/util", "util"), Status::Idle),
            with_status(
                instance_in("util-stopped", "/tmp/util", "util"),
                Status::Stopped,
            ),
            archived,
        ],
        true,
    );
    env.view.archived_section_collapsed = false;
    env.view.rebuild_flat_items();

    press_y(&mut env);
    let shown = session_titles(&env.view);
    assert!(!shown.contains(&"util-stopped".to_string()), "{shown:?}");
    assert!(
        shown.contains(&"util-archived".to_string()),
        "the Archived section is not a group to hide in: {shown:?}"
    );
}

/// The cursor on a session that gets hidden lands on a row that is still there.
#[test]
#[serial]
fn hiding_the_selected_session_moves_the_selection_to_a_shown_row() {
    let mut env = env_with_stopped(true);
    let row = env
        .view
        .flat_items
        .iter()
        .position(|item| matches!(item, Item::Session { id, .. } if env.view.get_instance(id).is_some_and(|i| i.title == "util-stopped-a")))
        .expect("util-stopped-a row");
    env.view.cursor = row;
    env.view.update_selected();

    press_y(&mut env);
    assert_eq!(env.view.selected_session, None);
    assert_eq!(env.view.selected_group.as_deref(), Some("util"));
    assert!(matches!(
        &env.view.flat_items[env.view.cursor],
        Item::Group { path, .. } if path == "util"
    ));
}

/// Rows above the selection can drop out in the same rebuild, as when a reload brings in
/// sessions stopped elsewhere; the selection still lands on its own group's header.
#[test]
#[serial]
fn the_selection_finds_its_own_header_when_rows_above_it_also_drop_out() {
    let mut env = seeded_env(
        test_home(),
        &[
            with_status(
                instance_in("first-live", "/tmp/first", "first"),
                Status::Idle,
            ),
            with_status(
                instance_in("first-other", "/tmp/first", "first"),
                Status::Idle,
            ),
            with_status(
                instance_in("second-live", "/tmp/second", "second"),
                Status::Idle,
            ),
            with_status(
                instance_in("second-other", "/tmp/second", "second"),
                Status::Idle,
            ),
            with_status(
                instance_in("third-live", "/tmp/third", "third"),
                Status::Idle,
            ),
        ],
        true,
    );
    // Alphabetical, so hiding a group's only live session cannot also reorder the headers.
    env.view.apply_sort_order(SortOrder::Name);
    press_y(&mut env);
    let selected = select_session(&mut env, "second-live");
    let upper_live = env
        .view
        .instances
        .values()
        .find(|i| i.title == "first-live")
        .map(|i| i.id.clone())
        .unwrap();

    publish_statuses(
        &mut env.view,
        &[(&upper_live, Status::Stopped), (&selected, Status::Stopped)],
    );
    assert_eq!(env.view.selected_group.as_deref(), Some("second"));
}

#[test]
#[serial]
fn strict_mode_toggles_on_shift_y() {
    let mut env = env_with_stopped(true);
    env.view.strict_hotkeys = true;
    env.view.handle_key(key(KeyCode::Char('Y')), None);
    assert!(header_text(&env.view, "util").contains("util (1/3)"));
}

fn select_session(env: &mut TestEnv, title: &str) -> String {
    let (row, id) = env
        .view
        .flat_items
        .iter()
        .enumerate()
        .find_map(|(row, item)| match item {
            Item::Session { id, .. }
                if env.view.get_instance(id).is_some_and(|i| i.title == title) =>
            {
                Some((row, id.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {title} row"));
    env.view.cursor = row;
    env.view.update_selected();
    id
}

/// A session stopped while hiding is on leaves the list at once, and the selection stays with
/// its group instead of jumping to the row that slid up. Starting it again brings it back.
#[test]
#[serial]
fn a_session_crossing_into_or_out_of_stopped_follows_the_toggle_at_once() {
    let mut env = env_with_stopped(true);
    press_y(&mut env);
    let live = select_session(&mut env, "util-live");

    publish_statuses(&mut env.view, &[(&live, Status::Stopped)]);
    assert!(!session_titles(&env.view).contains(&"util-live".to_string()));
    assert!(header_text(&env.view, "util").contains("util (0/3)"));
    assert_eq!(env.view.selected_group.as_deref(), Some("util"));
    assert_eq!(env.view.selected_session, None);

    publish_statuses(&mut env.view, &[(&live, Status::Idle)]);
    assert!(session_titles(&env.view).contains(&"util-live".to_string()));
    assert!(header_text(&env.view, "util").contains("util (1/3)"));
}

/// A parent group counts its subgroups' sessions, shown and total alike.
#[test]
#[serial]
fn a_parent_header_counts_its_subgroups() {
    let mut env = seeded_env(
        test_home(),
        &[
            with_status(instance_in("util-live", "/tmp/util", "util"), Status::Idle),
            with_status(
                instance_in("sub-live", "/tmp/sub", "util/sub"),
                Status::Idle,
            ),
            with_status(
                instance_in("sub-stopped", "/tmp/sub", "util/sub"),
                Status::Stopped,
            ),
        ],
        true,
    );
    press_y(&mut env);
    assert!(header_text(&env.view, "util").contains("util (2/3)"));
    assert!(header_text(&env.view, "util/sub").contains("sub (1/2)"));
}

#[test]
#[serial]
fn unified_group_counts_hidden_sessions_across_profiles() {
    let (_temp, _guard) = test_home();
    crate::session::update_config(|config| config.session.hide_empty_groups = false).unwrap();
    seed_profile(
        "alpha",
        &[
            with_status(instance_in("a-live", "/tmp/a", "util"), Status::Idle),
            with_status(instance_in("a-stopped", "/tmp/a", "util"), Status::Stopped),
        ],
    );
    seed_profile(
        "beta",
        &[
            with_status(
                instance_in("b-stopped-1", "/tmp/b", "util"),
                Status::Stopped,
            ),
            with_status(
                instance_in("b-stopped-2", "/tmp/b", "util"),
                Status::Stopped,
            ),
            with_status(
                instance_in("b-stopped-3", "/tmp/b", "util"),
                Status::Stopped,
            ),
        ],
    );
    let mut view = test_view(None);
    view.group_by = GroupByMode::Group;
    view.rebuild_flat_items();
    view.update_selected();
    view.handle_key(key(KeyCode::Char('y')), None);

    let text = header_text(&view, "util");
    assert!(text.contains("util (1/5)"), "{text}");
    assert_eq!(
        view.flat_items
            .iter()
            .filter(|item| matches!(item, Item::Group { path, .. } if path == "util"))
            .count(),
        1
    );
    view.switch_profile(Some("beta".to_string())).unwrap();
    let text = header_text(&view, "util");
    assert!(text.contains("util (0/3)"), "{text}");
}

/// A hidden structured session the daemon reports working again comes back into its group.
#[test]
#[serial]
fn a_structured_session_lifted_out_of_stopped_reappears() {
    let mut acp = with_status(
        instance_in("acp-stopped", "/tmp/util", "util"),
        Status::Stopped,
    );
    acp.tool = "claude".into();
    acp.view = crate::session::View::Structured;
    let id = acp.id.clone();
    let mut env = seeded_env(
        test_home(),
        &[
            with_status(instance_in("util-live", "/tmp/util", "util"), Status::Idle),
            acp,
        ],
        true,
    );
    press_y(&mut env);
    assert!(!session_titles(&env.view).contains(&"acp-stopped".to_string()));

    publish_statuses(&mut env.view, &[(&id, Status::Running)]);
    assert!(session_titles(&env.view).contains(&"acp-stopped".to_string()));
    assert!(header_text(&env.view, "util").contains("util (2)"));
}

/// A session menu closes when its session stops and drops out under it, rather than acting on the
/// group header the selection falls back to.
#[test]
#[serial]
fn a_session_menu_closes_when_its_session_is_hidden() {
    let mut env = env_with_stopped(true);
    press_y(&mut env);
    let id = select_session(&mut env, "util-live");
    env.view.list_inner_area = ratatui::layout::Rect::new(1, 1, 28, 20);
    env.view.list_area = ratatui::layout::Rect::new(0, 0, 30, 22);
    assert!(env
        .view
        .handle_right_click(5, env.view.list_inner_area.y + env.view.cursor as u16));
    assert_eq!(env.view.selected_session.as_deref(), Some(id.as_str()));
    assert!(env.view.context_menu.is_some());

    publish_statuses(&mut env.view, &[(&id, Status::Stopped)]);

    assert_eq!(env.view.selected_group.as_deref(), Some("util"));
    assert!(env.view.context_menu.is_none());
}

/// Live-send on a session's terminal ends when the session is stopped elsewhere and hiding takes
/// its row away: the terminal can outlive the agent, and keys must not reach a pane no longer
/// shown.
#[test]
#[serial]
fn live_send_ends_when_its_session_is_hidden() {
    let mut env = env_with_stopped(true);
    press_y(&mut env);
    let id = select_session(&mut env, "util-live");
    live_send_to_terminal(&mut env, &id);

    publish_statuses(&mut env.view, &[(&id, Status::Stopped)]);

    assert!(!session_titles(&env.view).contains(&"util-live".to_string()));
    assert!(env.view.live_send.is_none(), "live-send ends with its row");
    assert_eq!(env.view.selected_group.as_deref(), Some("util"));
}

fn live_send_to_terminal(env: &mut TestEnv, id: &str) {
    let title = env.view.get_instance(id).unwrap().title.clone();
    let mut state = live_send_state(
        id,
        &title,
        &crate::tmux::TerminalSession::resolve_name(id, &title),
    );
    state.target = crate::tui::home::live_send::LiveSendTarget::Terminal;
    env.view.live_send = Some(state);
}

/// Headers count the rows that need you, and the "Needs you" filter keeps only those rows,
/// in their usual places and under their own headers.
#[test]
#[serial]
fn needs_you_counts_on_headers_and_filters_the_list() {
    let mut env = env_with_stopped(true);
    let waiting = select_session(&mut env, "util-stopped-a");
    let error = select_session(&mut env, "ops-stopped-b");
    publish_statuses(
        &mut env.view,
        &[(&waiting, Status::Waiting), (&error, Status::Error)],
    );
    assert!(header_text(&env.view, "util").contains("util (3) \u{25cf}1"));
    assert!(header_text(&env.view, "ops").contains("ops (2) \u{25cf}1"));

    // A finished turn nobody has looked at yet needs you too.
    let unread = select_session(&mut env, "util-live");
    env.view.mutate_instance(&unread, |inst| inst.unread = true);
    assert!(header_text(&env.view, "util").contains("util (3) \u{25cf}2"));

    env.view.toggle_needs_you_only();
    let mut shown = session_titles(&env.view);
    shown.sort();
    assert_eq!(shown, ["ops-stopped-b", "util-live", "util-stopped-a"]);

    env.view.toggle_needs_you_only();
    assert_eq!(session_titles(&env.view).len(), 6);

    // A hidden row needs you nowhere: not under its Group or the Hidden section, nor in the filter.
    env.view.mutate_instance(&waiting, |inst| inst.hide());
    let counts = env.view.needs_you_counts();
    let under = |path: &str| counts.under(path, None, env.view.group_by);
    assert_eq!(
        (under("util"), under(crate::session::HIDDEN_SECTION_PATH)),
        (1, 0)
    );
    env.view.toggle_needs_you_only();
    let mut shown = session_titles(&env.view);
    shown.sort();
    assert_eq!(shown, ["ops-stopped-b", "util-live"]);
}

/// The filter reads Hide from the stored row, not from Repository grouping's display path, and
/// leaves out a hidden row even while it is the selection kept.
#[test]
#[serial]
fn needs_you_reads_hide_from_the_stored_row() {
    let mut env = env_with_stopped(true);
    let waiting = select_session(&mut env, "util-stopped-a");
    publish_statuses(&mut env.view, &[(&waiting, Status::Waiting)]);
    let tree = env.view.group_trees.get_mut("test").unwrap();
    tree.set_hidden("ops", true);
    let mut shown = env.view.get_instance(&waiting).unwrap().clone();
    shown.group_path = "ops/util".into();
    assert!(env.view.listed_by_needs_you(&shown));

    env.view.mutate_instance(&waiting, |inst| inst.hide());
    env.view.needs_you_kept = Some(waiting.clone());
    assert!(!env.view.listed_by_needs_you(&shown));
}

/// Right-clicking another row under the needs-you filter drops the kept row above it, and
/// the menu opens on the row clicked.
#[test]
#[serial]
fn a_right_click_that_drops_the_kept_row_opens_on_the_row_clicked() {
    let mut env = env_with_stopped(false);
    // Repository drops the headers left with no rows, so the clicked row is the last.
    env.view.apply_group_by(GroupByMode::Project);
    let a = select_session(&mut env, "util-stopped-b");
    let b = select_session(&mut env, "util-stopped-a");
    publish_statuses(
        &mut env.view,
        &[(&a, Status::Waiting), (&b, Status::Waiting)],
    );
    env.view.toggle_needs_you_only();
    select_session(&mut env, "util-stopped-b");
    publish_statuses(
        &mut env.view,
        &[(&a, Status::Running), (&b, Status::Waiting)],
    );
    assert_eq!(
        session_titles(&env.view),
        ["util-stopped-b", "util-stopped-a"]
    );
    env.view.list_inner_area = ratatui::layout::Rect::new(1, 1, 28, 20);
    env.view.list_area = ratatui::layout::Rect::new(0, 0, 30, 22);
    let clicked = env.view.session_row(&b).unwrap();
    assert_eq!(clicked + 1, env.view.flat_items.len(), "the last row");

    assert!(env
        .view
        .handle_right_click(5, env.view.list_inner_area.y + clicked as u16));

    assert_eq!(session_titles(&env.view), ["util-stopped-a"]);
    assert_eq!(env.view.selected_session.as_deref(), Some(b.as_str()));
    assert!(matches!(&env.view.flat_items[env.view.cursor], Item::Session { id, .. } if *id == b));
    assert!(env.view.context_menu.is_some());
}

/// Right-clicking a Repository header whose only row is the kept one drops that header, so
/// no menu opens on the row that takes its place.
#[test]
#[serial]
fn a_right_click_on_a_header_that_drops_opens_no_menu() {
    let mut env = env_with_stopped(false);
    env.view.apply_group_by(GroupByMode::Project);
    let kept = select_session(&mut env, "util-stopped-a");
    let other = select_session(&mut env, "ops-stopped-b");
    publish_statuses(
        &mut env.view,
        &[(&kept, Status::Waiting), (&other, Status::Waiting)],
    );
    env.view.toggle_needs_you_only();
    select_session(&mut env, "util-stopped-a");
    publish_statuses(&mut env.view, &[(&kept, Status::Running)]);
    let clicked = env
        .view
        .flat_items
        .windows(2)
        .position(|pair| {
            matches!(&pair[0], Item::Group { .. })
                && matches!(&pair[1], Item::Session { id, .. } if *id == kept)
        })
        .expect("the kept row's header");
    env.view.list_inner_area = ratatui::layout::Rect::new(1, 1, 28, 20);
    env.view.list_area = ratatui::layout::Rect::new(0, 0, 30, 22);

    assert!(env
        .view
        .handle_right_click(5, env.view.list_inner_area.y + clicked as u16));

    assert_eq!(session_titles(&env.view), ["ops-stopped-b"]);
    assert!(env.view.context_menu.is_none());
}

/// Under Repository, a needs-you filter that matches nothing leaves no rows, and no session or
/// group stays selected for the preview or the next action.
#[test]
#[serial]
fn a_needs_you_filter_with_no_matches_clears_the_selection() {
    let mut env = env_with_stopped(false);
    env.view.apply_group_by(GroupByMode::Project);
    select_session(&mut env, "util-live");

    env.view.toggle_needs_you_only();

    assert!(env.view.flat_items.is_empty());
    assert_eq!(env.view.selected_session, None);
    assert_eq!(env.view.selected_group, None);
}
