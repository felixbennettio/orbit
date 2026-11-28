use super::sidebar::*;
use super::*;

fn store_session(name: &str, cwd: &str, modified_secs: u64) -> SessionInfo {
    SessionInfo {
        path: PathBuf::from(format!("/store/{name}.jsonl")),
        id: name.into(),
        cwd: PathBuf::from(cwd),
        title: format!("{name} title"),
        first_message: "preview".into(),
        modified: SystemTime::UNIX_EPOCH + Duration::from_secs(modified_secs),
    }
}

fn workspace_paths(paths: &[&str]) -> Vec<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

fn group_labels(rows: &[SideRow]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| match r {
            SideRow::Workspace { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect()
}

/// Build rows with every test group explicitly expanded, so session order
/// never hides a group behind its default collapsed state.
fn rows_for(
    sessions: &[SessionInfo],
    workspaces: &[PathBuf],
    sort: WorkspaceSort,
    added_at: &HashMap<PathBuf, SystemTime>,
) -> Vec<SideRow> {
    let expanded: HashSet<String> = ["alpha", "beta", "gamma", "empty"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    build_sidebar_rows(
        sessions,
        workspaces,
        sort,
        added_at,
        "none",
        &HashSet::new(),
        &expanded,
        &HashMap::new(),
        &HashSet::new(),
        &None,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
    )
}

#[test]
fn manual_keeps_the_project_list_order() {
    let sessions = vec![
        store_session("b1", "/work/beta", 10),
        store_session("a1", "/work/alpha", 20),
    ];
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);
    let rows = rows_for(
        &sessions,
        &workspaces,
        WorkspaceSort::Manual,
        &HashMap::new(),
    );
    assert_eq!(group_labels(&rows), vec!["alpha", "beta"]);
}

#[test]
fn last_updated_puts_the_newest_group_first() {
    let sessions = vec![
        store_session("b1", "/work/beta", 10),
        store_session("a1", "/work/alpha", 20),
    ];
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);
    let rows = rows_for(
        &sessions,
        &workspaces,
        WorkspaceSort::LastUpdated,
        &HashMap::new(),
    );
    assert_eq!(group_labels(&rows), vec!["alpha", "beta"]);
}

#[test]
fn last_updated_keys_on_the_newest_session_per_group() {
    // alpha's only session is old; beta has one older and one newer. The
    // group key must be beta's *max*, not whichever row happens to be first.
    let sessions = vec![
        store_session("a1", "/work/alpha", 5),
        store_session("b1", "/work/beta", 1),
        store_session("b2", "/work/beta", 30),
    ];
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);
    let rows = rows_for(
        &sessions,
        &workspaces,
        WorkspaceSort::LastUpdated,
        &HashMap::new(),
    );
    assert_eq!(group_labels(&rows), vec!["beta", "alpha"]);
}

#[test]
fn last_updated_sorts_an_empty_group_last() {
    let sessions = vec![store_session("b1", "/work/beta", 5)];
    let workspaces = workspace_paths(&["/work/empty", "/work/beta"]);
    let rows = rows_for(
        &sessions,
        &workspaces,
        WorkspaceSort::LastUpdated,
        &HashMap::new(),
    );
    assert_eq!(group_labels(&rows), vec!["beta", "empty"]);
}

#[test]
fn last_updated_does_not_override_activity_when_opening_a_session() {
    // Opening alpha must not override the explicitly selected activity sort.
    let sessions = vec![
        store_session("a1", "/work/alpha", 10),
        store_session("b1", "/work/beta", 30),
    ];
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);
    let expanded: HashSet<String> = ["alpha", "beta"].iter().map(|s| s.to_string()).collect();
    let active = Some(sessions[0].path.clone());
    let rows = build_sidebar_rows(
        &sessions,
        &workspaces,
        WorkspaceSort::LastUpdated,
        &HashMap::new(),
        "none",
        &HashSet::new(),
        &expanded,
        &HashMap::new(),
        &HashSet::new(),
        &active,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
    );
    assert_eq!(group_labels(&rows), vec!["beta", "alpha"]);
}

#[test]
fn opening_or_running_does_not_reorder_a_group() {
    // The store is newest-first. The open session is the oldest, and a
    // sibling is mid-run. Neither rises: only a new message changes order.
    // Pins would still lead them.
    let sessions = vec![
        store_session("a2", "/work/alpha", 30),
        store_session("a3", "/work/alpha", 20),
        store_session("a1", "/work/alpha", 10),
    ];
    let workspaces = workspace_paths(&["/work/alpha"]);
    let expanded: HashSet<String> = ["alpha"].iter().map(|s| s.to_string()).collect();
    let running: HashSet<PathBuf> = [sessions[0].path.clone()].into_iter().collect();
    let active = Some(sessions[2].path.clone());
    let rows = build_sidebar_rows(
        &sessions,
        &workspaces,
        WorkspaceSort::Manual,
        &HashMap::new(),
        "none",
        &HashSet::new(),
        &expanded,
        &HashMap::new(),
        &HashSet::new(),
        &active,
        &running,
        &HashSet::new(),
        &HashMap::new(),
    );
    let indices: Vec<usize> = rows
        .iter()
        .filter_map(|row| match row {
            SideRow::Session(ix) => Some(*ix),
            _ => None,
        })
        .collect();
    // Newest first: the running sibling (a2), the idle one (a3), then the
    // open session (a1). Clicking a1 did not move it.
    assert_eq!(indices, vec![0, 1, 2]);
}

#[test]
fn alphabetical_orders_by_label_case_insensitively() {
    let workspaces = workspace_paths(&["/work/Zeta", "/work/apple", "/work/Banana"]);
    let rows = rows_for(
        &[],
        &workspaces,
        WorkspaceSort::AlphabeticalAsc,
        &HashMap::new(),
    );
    assert_eq!(group_labels(&rows), vec!["apple", "Banana", "Zeta"]);

    let rows = rows_for(
        &[],
        &workspaces,
        WorkspaceSort::AlphabeticalDesc,
        &HashMap::new(),
    );
    assert_eq!(group_labels(&rows), vec!["Zeta", "Banana", "apple"]);
}

#[test]
fn date_added_puts_the_most_recent_first() {
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta", "/work/gamma"]);
    let added_at = HashMap::from([
        (
            PathBuf::from("/work/alpha"),
            SystemTime::UNIX_EPOCH + Duration::from_secs(100),
        ),
        (
            PathBuf::from("/work/beta"),
            SystemTime::UNIX_EPOCH + Duration::from_secs(300),
        ),
        (
            PathBuf::from("/work/gamma"),
            SystemTime::UNIX_EPOCH + Duration::from_secs(200),
        ),
    ]);
    let rows = rows_for(&[], &workspaces, WorkspaceSort::DateAdded, &added_at);
    assert_eq!(group_labels(&rows), vec!["beta", "gamma", "alpha"]);
}

#[test]
fn session_count_puts_the_busiest_group_first() {
    let sessions = vec![
        store_session("a1", "/work/alpha", 1),
        store_session("b1", "/work/beta", 1),
        store_session("b2", "/work/beta", 1),
    ];
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);
    let rows = rows_for(
        &sessions,
        &workspaces,
        WorkspaceSort::SessionCount,
        &HashMap::new(),
    );
    assert_eq!(group_labels(&rows), vec!["beta", "alpha"]);
}

#[test]
fn test_workspace_stores_do_not_use_the_real_orbit_directory() {
    let actual_home = crate::platform::home_dir().join(".orbit-pi");
    assert_ne!(workspaces_path(), actual_home.join("workspaces.json"));
    assert_ne!(
        last_workspace_path(),
        actual_home.join("last-workspace.json")
    );
    assert_eq!(workspaces_path().parent(), last_workspace_path().parent());
    let other_thread_path = std::thread::spawn(workspaces_path).join().unwrap();
    assert_ne!(workspaces_path(), other_thread_path);
}

#[test]
fn isolated_workspace_stores_still_round_trip() {
    let dir = workspace_store_dir();
    let workspace = dir.join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut store = WorkspaceStore::default();
    store.workspaces.push(workspace.clone());
    store.sort = WorkspaceSort::Manual;
    persist_workspace_store(&store);
    persist_last_workspace(&workspace);

    let reloaded = load_workspace_store();
    assert_eq!(
        reloaded.workspaces,
        vec![sessions::canonical_workspace_path(&workspace)]
    );
    assert_eq!(reloaded.sort, WorkspaceSort::Manual);
    assert_eq!(
        load_last_workspace(),
        Some(sessions::canonical_workspace_path(&workspace))
    );
}

#[test]
fn sort_keys_round_trip_through_disk() {
    for sort in WorkspaceSort::ALL {
        assert_eq!(WorkspaceSort::from_key(sort.as_str()), sort);
    }
    // A missing key (a store predating the control) or an unknown one falls
    // back to the out-of-the-box order: most recent activity first.
    assert_eq!(
        WorkspaceSort::from_key("nonsense"),
        WorkspaceSort::LastUpdated
    );
    assert_eq!(WorkspaceSort::from_key(""), WorkspaceSort::LastUpdated);
}

#[test]
fn the_default_sort_is_last_updated() {
    assert_eq!(WorkspaceSort::default(), WorkspaceSort::LastUpdated);
}

/// The workspace store keeps each project's mark (icon stem + tint key) across
/// a load, omits it when unset, and still reads the legacy bare-path format.
#[test]
fn workspace_marks_round_trip_through_the_store() {
    let value: Value = serde_json::from_str(
        r#"{
            "sort": "manual",
            "workspaces": [
                { "path": "/work/alpha", "added_at": 10, "icon": "rocket-01", "tint": "accent" },
                { "path": "/work/beta", "added_at": 20 },
                "/work/gamma"
            ]
        }"#,
    )
    .expect("valid store JSON");

    let store = parse_workspace_store(&value);
    assert_eq!(store.workspaces.len(), 3);
    assert_eq!(store.sort, WorkspaceSort::Manual);
    assert_eq!(
        store.marks.get(&PathBuf::from("/work/alpha")),
        Some(&WorkspaceMark {
            icon: Some("rocket-01".into()),
            tint: Some("accent".into()),
            name: None,
        })
    );
    // No mark stored for beta or the legacy bare path.
    assert!(!store.marks.contains_key(&PathBuf::from("/work/beta")));
    assert!(!store.marks.contains_key(&PathBuf::from("/work/gamma")));
}

/// Dragging a project header above (or below) another moves that group to the
/// new edge, and every other project keeps its order (issue #143).
#[test]
fn reorder_moves_a_group_before_or_after_its_target() {
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta", "/work/gamma"]);

    assert_eq!(
        reorder_workspaces(&workspaces, "gamma", "alpha", false),
        workspace_paths(&["/work/gamma", "/work/alpha", "/work/beta"])
    );
    assert_eq!(
        reorder_workspaces(&workspaces, "alpha", "gamma", true),
        workspace_paths(&["/work/beta", "/work/gamma", "/work/alpha"])
    );
    assert_eq!(
        reorder_workspaces(&workspaces, "alpha", "beta", true),
        workspace_paths(&["/work/beta", "/work/alpha", "/work/gamma"])
    );
    assert_eq!(
        reorder_workspaces(&workspaces, "alpha", "beta", false),
        workspace_paths(&["/work/alpha", "/work/beta", "/work/gamma"]),
        "a drop that lands where the group already is changes nothing"
    );
}

/// Same-named folders are separate project actions and reorder independently.
#[test]
fn reorder_disambiguates_projects_with_duplicate_labels() {
    let workspaces = workspace_paths(&["/one/app", "/work/api", "/two/app", "/work/web"]);

    assert_eq!(
        reorder_workspaces(&workspaces, "/one/app", "web", true),
        workspace_paths(&["/work/api", "/two/app", "/work/web", "/one/app"])
    );
}

/// An unknown label (a stale row, a project removed mid-drag) leaves the list
/// untouched instead of dropping projects.
#[test]
fn reorder_ignores_unknown_labels() {
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);

    assert_eq!(
        reorder_workspaces(&workspaces, "ghost", "alpha", true),
        workspaces
    );
    assert_eq!(
        reorder_workspaces(&workspaces, "alpha", "ghost", false),
        workspaces
    );
}

/// A drag is applied to the order on screen: rewriting the stored list to the
/// displayed group order first is what makes the move land where the user saw
/// it, whatever sort mode produced that order.
#[test]
fn order_rewrites_the_store_to_the_displayed_groups() {
    let workspaces = workspace_paths(&["/work/alpha", "/work/beta", "/work/gamma"]);
    let displayed = vec!["gamma".to_string(), "alpha".to_string(), "beta".to_string()];

    assert_eq!(
        order_workspaces_by_labels(&workspaces, &displayed),
        workspace_paths(&["/work/gamma", "/work/alpha", "/work/beta"])
    );
    // A project missing from the order keeps its place at the end, never lost.
    assert_eq!(
        order_workspaces_by_labels(&workspaces, &["beta".to_string()]),
        workspace_paths(&["/work/beta", "/work/alpha", "/work/gamma"])
    );
}

/// A drag is applied to the order on screen (issue #143): with "Last updated"
/// active, the stored insertion order is not what the user sees, so a move
/// pins the displayed order first, applies itself, and pins the sort to Manual
/// — otherwise the next repaint would re-sort the move away.
#[gpui::test]
fn moving_a_project_applies_to_the_displayed_order(cx: &mut gpui::TestAppContext) {
    use crate::theme::{Theme, ThemeId};

    let app = cx.update(|cx| {
        cx.set_global(Theme::for_id(ThemeId::Orbit));
        cx.new(OrbitApp::new)
    });
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.workspaces = workspace_paths(&["/work/alpha", "/work/beta", "/work/gamma"]);
            app.workspace_sort = WorkspaceSort::LastUpdated;
            app.sessions = vec![
                store_session("a1", "/work/alpha", 10),
                store_session("b1", "/work/beta", 20),
                store_session("g1", "/work/gamma", 30),
            ];
            assert_eq!(
                app.project_group_order(),
                vec!["gamma", "beta", "alpha"],
                "most recent activity leads"
            );

            // The user drags alpha between gamma and beta.
            app.move_project_group("alpha", "beta", false, cx);

            assert_eq!(
                app.workspaces,
                workspace_paths(&["/work/gamma", "/work/alpha", "/work/beta"])
            );
            assert_eq!(app.workspace_sort, WorkspaceSort::Manual);
            assert_eq!(app.project_group_order(), vec!["gamma", "alpha", "beta"]);
            // The order on disk is the order the user now sees.
            let stored = load_workspace_store();
            assert_eq!(stored.sort, WorkspaceSort::Manual);
            assert_eq!(stored.workspaces, app.workspaces);
        });
    });
}

/// Moving a group past the edge of the list is a no-op — and it must not
/// switch the sort as a side effect of an impossible move.
#[gpui::test]
fn moving_past_the_edge_keeps_the_order(cx: &mut gpui::TestAppContext) {
    use crate::theme::{Theme, ThemeId};

    let app = cx.update(|cx| {
        cx.set_global(Theme::for_id(ThemeId::Orbit));
        cx.new(OrbitApp::new)
    });
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);
            app.workspace_sort = WorkspaceSort::LastUpdated;
            app.sessions = vec![
                store_session("a1", "/work/alpha", 10),
                store_session("b1", "/work/beta", 20),
            ];

            app.nudge_project_group("alpha", 1, cx);
            assert_eq!(
                app.workspaces,
                workspace_paths(&["/work/alpha", "/work/beta"])
            );
            assert_eq!(
                app.workspace_sort,
                WorkspaceSort::LastUpdated,
                "an edge move leaves the sort alone"
            );

            app.nudge_project_group("alpha", -1, cx);
            assert_eq!(
                app.workspaces,
                workspace_paths(&["/work/alpha", "/work/beta"])
            );
        });
    });
}

/// A drop that lands where the group already sits in the displayed order is a
/// no-op — it must not pin the order or change the sort as a side effect.
#[gpui::test]
fn a_drop_that_changes_nothing_writes_nothing(cx: &mut gpui::TestAppContext) {
    use crate::theme::{Theme, ThemeId};

    let app = cx.update(|cx| {
        cx.set_global(Theme::for_id(ThemeId::Orbit));
        cx.new(OrbitApp::new)
    });
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);
            app.workspace_sort = WorkspaceSort::LastUpdated;
            app.sessions = vec![
                store_session("a1", "/work/alpha", 10),
                store_session("b1", "/work/beta", 20),
            ];
            // Displayed: beta, alpha. Dropping alpha after beta is where it
            // already is.
            app.move_project_group("alpha", "beta", true, cx);

            assert_eq!(
                app.workspaces,
                workspace_paths(&["/work/alpha", "/work/beta"]),
                "the stored insertion order is left alone"
            );
            assert_eq!(app.workspace_sort, WorkspaceSort::LastUpdated);
        });
    });
}

/// Arranged sessions sort by their stored place; a session with no place (one
/// created after the group was arranged) keeps its recency slot above the
/// arranged block, so new work is still first under its project header.
#[test]
fn an_arranged_group_keeps_its_order_and_new_sessions_lead() {
    let sessions = vec![
        store_session("new", "/work/alpha", 40),
        store_session("a2", "/work/alpha", 20),
        store_session("a1", "/work/alpha", 10),
    ];
    let workspaces = workspace_paths(&["/work/alpha"]);
    let expanded: HashSet<String> = ["alpha".to_string()].into_iter().collect();
    let ranks: HashMap<PathBuf, usize> = [
        (PathBuf::from("/store/a1.jsonl"), 0),
        (PathBuf::from("/store/a2.jsonl"), 1),
    ]
    .into_iter()
    .collect();
    let rows = build_sidebar_rows(
        &sessions,
        &workspaces,
        WorkspaceSort::Manual,
        &HashMap::new(),
        "none",
        &HashSet::new(),
        &expanded,
        &HashMap::new(),
        &HashSet::new(),
        &None,
        &HashSet::new(),
        &HashSet::new(),
        &ranks,
    );
    let order: Vec<String> = rows
        .iter()
        .filter_map(|row| match row {
            SideRow::Session(ix) => Some(sessions[*ix].id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(order, vec!["new", "a1", "a2"]);
}

/// `reorder_session_paths` is the session twin of the project reorder: before /
/// after a target row, a no-op onto itself, and nothing for an unknown path.
#[test]
fn reorder_session_paths_moves_a_row_before_or_after_its_target() {
    let paths = workspace_paths(&["/store/a1.jsonl", "/store/a2.jsonl", "/store/a3.jsonl"]);

    assert_eq!(
        reorder_session_paths(&paths, &paths[2], &paths[0], false),
        workspace_paths(&["/store/a3.jsonl", "/store/a1.jsonl", "/store/a2.jsonl"])
    );
    assert_eq!(
        reorder_session_paths(&paths, &paths[0], &paths[2], true),
        workspace_paths(&["/store/a2.jsonl", "/store/a3.jsonl", "/store/a1.jsonl"])
    );
    assert_eq!(
        reorder_session_paths(&paths, &paths[1], &paths[1], true),
        paths
    );
    assert_eq!(
        reorder_session_paths(&paths, Path::new("/store/absent.jsonl"), &paths[0], true),
        paths
    );
}

/// Dragging a session inside its project group persists that group's order —
/// the row builder then lays the group out that way.
#[gpui::test]
fn moving_a_session_persists_its_group_order(cx: &mut gpui::TestAppContext) {
    use crate::theme::{Theme, ThemeId};

    let app = cx.update(|cx| {
        cx.set_global(Theme::for_id(ThemeId::Orbit));
        cx.new(OrbitApp::new)
    });
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.workspaces = workspace_paths(&["/work/alpha", "/work/beta"]);
            // The active project is the one group that starts expanded; the
            // rows below are alpha's.
            app.current_workspace = Some(PathBuf::from("/work/alpha"));
            app.sessions = vec![
                store_session("a1", "/work/alpha", 30),
                store_session("a2", "/work/alpha", 20),
                store_session("b1", "/work/beta", 10),
            ];
            let a1 = PathBuf::from("/store/a1.jsonl");
            let a2 = PathBuf::from("/store/a2.jsonl");
            let b1 = PathBuf::from("/store/b1.jsonl");

            // Recency puts a1 first; drag a1 below a2.
            app.move_session(&a1, &a2, true, cx);
            let sessions = app.sidebar_sessions_filtered();
            let rows = app.sidebar_rows(&sessions, &HashSet::new());
            let order: Vec<&PathBuf> = rows
                .iter()
                .filter_map(|row| match row {
                    SideRow::Session(ix) => Some(&sessions[*ix].path),
                    _ => None,
                })
                .collect();
            // Alpha is the expanded group; beta's row is collapsed away.
            assert_eq!(order, vec![&a2, &a1]);
            assert_eq!(crate::session_order::ranks().get(&a1), Some(&1));

            // A session never leaves its folder: a drop in another project is
            // refused, and the stored order is left alone.
            app.move_session(&a1, &b1, true, cx);
            assert_eq!(crate::session_order::ranks().get(&a1), Some(&1));
        });
    });
}

/// A renamed project keeps its name across a save and a load; the folder path
/// stays the key, and a project without one writes no `name` key (#166).
#[test]
fn a_project_name_round_trips_through_the_store() {
    let alpha = PathBuf::from("/work/alpha");
    let beta = PathBuf::from("/work/beta");
    let mut store = WorkspaceStore {
        workspaces: vec![alpha.clone(), beta.clone()],
        ..WorkspaceStore::default()
    };
    store.marks.insert(
        alpha.clone(),
        WorkspaceMark {
            name: Some("Website".into()),
            ..WorkspaceMark::default()
        },
    );
    let saved = workspace_store_json(&store);
    assert_eq!(saved["workspaces"][0]["name"], "Website");
    assert!(saved["workspaces"][1].get("name").is_none());

    let restored = parse_workspace_store(&saved);
    assert_eq!(
        restored.marks.get(&alpha).and_then(|mark| mark.name.as_deref()),
        Some("Website")
    );
    assert!(!restored.marks.contains_key(&beta));

    // A hand-edited blank name is no name at all.
    let blank: Value = serde_json::from_str(
        r#"{ "workspaces": [ { "path": "/work/alpha", "added_at": 1, "name": "  " } ] }"#,
    )
    .expect("valid store JSON");
    assert!(parse_workspace_store(&blank).marks.is_empty());
}
