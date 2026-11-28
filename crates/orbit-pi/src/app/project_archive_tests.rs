use super::*;

fn session(id: &str, cwd: &Path) -> SessionInfo {
    SessionInfo {
        path: PathBuf::from(format!("/orbit-project-archive-tests/{id}.jsonl")),
        id: id.into(),
        cwd: cwd.to_owned(),
        title: format!("{id} session"),
        first_message: "Discuss the migration".into(),
        modified: UNIX_EPOCH,
    }
}

#[test]
fn old_workspace_records_default_to_active_and_new_records_round_trip() {
    let store = parse_workspace_store(&serde_json::json!({
        "workspaces": ["/orbit-project-archive-tests/legacy", {
            "path": "/orbit-project-archive-tests/empty/",
            "name": "Release notes", "icon": "star", "tint": "blue", "added_at": 42,
            "archived": true
        }],
        "archived_filter": "only"
    }));
    let legacy = &store.workspaces[0];
    let empty = &store.workspaces[1];
    assert_eq!(store.project_filter, SidebarProjectFilter::Active);
    assert!(!store.archived_workspaces.contains(legacy));
    assert!(store.archived_workspaces.contains(empty));
    assert_eq!(store.archived_filter, SidebarArchivedFilter::Only);

    let mut store = store;
    store.project_filter = SidebarProjectFilter::Archived;
    let loaded = parse_workspace_store(&workspace_store_json(&store));
    assert_eq!(loaded.workspaces, store.workspaces);
    assert_eq!(loaded.archived_workspaces, store.archived_workspaces);
    assert_eq!(loaded.added_at, store.added_at);
    assert_eq!(loaded.marks, store.marks);
    assert_eq!(loaded.project_filter, SidebarProjectFilter::Archived);
}

#[gpui::test]
fn project_archive_filters_rows_and_keeps_session_archive_independent(
    cx: &mut gpui::TestAppContext,
) {
    let root = Path::new("/orbit-project-archive-tests");
    let active = root.join("main/shared");
    let archived = root.join("old/shared");
    let empty = root.join("empty");
    let live = session("active-project", &active);
    let kept = session("archived-project-active-session", &archived);
    let marked = session("archived-project-archived-session", &archived);
    crate::archive::add(&marked.path);
    let app = cx.update(|cx| {
        cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
        cx.new(OrbitApp::new)
    });
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.workspaces = vec![active.clone(), archived.clone(), empty.clone()];
            app.sessions = vec![live.clone(), kept.clone(), marked.clone()];
            app.remote_hosts = vec![crate::remote_hosts::RemoteHost {
                name: "linked to archived project".into(),
                ssh: "archive-test-host".into(),
                user: None,
                port: None,
                dir: "/srv/shared".into(),
                enabled: true,
                local_dir: Some(archived.to_string_lossy().into_owned()),
            }];
            app.current_workspace = Some(archived.clone());
            app.current_session_path = None;
            app.sidebar_project_filter = SidebarProjectFilter::Active;
            app.sidebar_archived_filter = SidebarArchivedFilter::Hide;
            app.sidebar_cursor = Some(100);
            app.set_workspace_archived(&archived, true, cx);
            app.set_workspace_archived(&empty, true, cx);
            assert_eq!(app.sidebar_sessions_filtered()[0].path, live.path);
            assert_eq!(app.sidebar_sessions_filtered().len(), 1);
            assert!(app.sidebar_cursor.is_none());
            let rows = app.sidebar_rows(&app.sidebar_sessions_filtered(), &HashSet::new());
            assert!(!rows
                .iter()
                .any(|row| matches!(row, SideRow::RemoteHost { .. })));
            assert!(app.remote_session_rows().is_empty());

            app.sidebar_group_by = SidebarGroupBy::OneList;
            app.sidebar_search
                .update(cx, |input, cx| input.set_text("missing", cx));
            app.sidebar_query = "missing".into();
            app.set_sidebar_project_filter(SidebarProjectFilter::Archived, cx);
            assert!(app.sidebar_search.read(cx).text().is_empty());
            assert!(app.sidebar_query.is_empty());
            let sessions = app.sidebar_sessions_filtered();
            assert_eq!(sessions.len(), 2);
            assert_eq!(sessions[0].path, kept.path);
            assert_eq!(sessions[1].path, marked.path);
            let rows = app.sidebar_rows(&sessions, &HashSet::new());
            assert!(rows.iter().any(
                |row| matches!(row, SideRow::Workspace { cwd, count: 0, .. } if cwd == &empty)
            ));
            assert!(!rows
                .iter()
                .any(|row| matches!(row, SideRow::Workspace { cwd, .. } if cwd == &active)));
            assert!(rows
                .iter()
                .any(|row| matches!(row, SideRow::RemoteHost { .. })));

            app.sidebar_group_by = SidebarGroupBy::Workspace;
            app.set_sidebar_project_filter(SidebarProjectFilter::All, cx);
            let rows = app.sidebar_rows(&app.sidebar_sessions_filtered(), &HashSet::new());
            for project in [&active, &archived, &empty] {
                assert!(rows
                    .iter()
                    .any(|row| matches!(row, SideRow::Workspace { cwd, .. } if cwd == project)));
            }
            app.set_sidebar_project_filter(SidebarProjectFilter::Archived, cx);
            app.set_workspace_archived(&archived, false, cx);
            let sessions = app.sidebar_sessions_filtered();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].path, marked.path);
            assert!(crate::archive::contains(&marked.path));
            assert!(!crate::archive::contains(&kept.path));
            app.set_sidebar_project_filter(SidebarProjectFilter::All, cx);
            assert_eq!(app.sidebar_sessions_filtered().len(), 2);
            app.add_workspace(empty.clone(), cx);
            assert!(app.archived_workspaces.contains(&empty));
            app.set_sidebar_project_filter(SidebarProjectFilter::Archived, cx);
            app.set_workspace_archived(&empty, false, cx);
            assert!(!app.archived_workspaces.contains(&empty));
            assert!(app.workspaces.contains(&empty));
            assert!(app.sidebar_rows(&[], &HashSet::new()).is_empty());

            app.remove_workspace(&archived, cx);
            assert!(super::settings::archived_session_matches(
                &app.sessions,
                &crate::archive::all().paths(),
                ""
            )
            .iter()
            .any(|session| session.path == marked.path));
            app.restore_archived_session(&marked.path, cx);
            assert!(!crate::archive::contains(&marked.path));
            assert!(!app.workspaces.contains(&archived));
        });
    });
    crate::archive::remove(&marked.path);
}

#[gpui::test]
fn archived_sidebar_lists_individual_archives_once_across_projects(cx: &mut gpui::TestAppContext) {
    let root = Path::new("/orbit-project-archive-tests/sidebar");
    let active = root.join("active");
    let archived = root.join("archived");
    let removed = root.join("removed");
    let live = session("sidebar-live", &active);
    let archived_sessions = [
        session("sidebar-active-archive", &active),
        session("sidebar-listed-archive", &archived),
        session("sidebar-removed-archive", &removed),
    ];
    for item in &archived_sessions {
        crate::archive::add(&item.path);
    }
    cx.update(|cx| {
        cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
        let app = cx.new(OrbitApp::new);
        app.update(cx, |app, _| {
            app.workspaces = vec![active.clone(), archived.clone()];
            app.archived_workspaces = HashSet::from([archived.clone()]);
            app.sessions = [live.clone()]
                .into_iter()
                .chain(archived_sessions.iter().cloned())
                .collect();
            app.sidebar_project_filter = SidebarProjectFilter::Active;
            app.sidebar_archived_filter = SidebarArchivedFilter::Hide;
            let sessions = app.sidebar_sessions_filtered();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].path, live.path);

            app.sidebar_project_filter = SidebarProjectFilter::Archived;
            for filter in [
                SidebarArchivedFilter::Hide,
                SidebarArchivedFilter::Show,
                SidebarArchivedFilter::Only,
            ] {
                app.sidebar_archived_filter = filter;
                let sessions = app.sidebar_sessions_filtered();
                let rows = app.sidebar_rows(&sessions, &HashSet::new());
                let heading = rows
                    .iter()
                    .position(|row| matches!(row, SideRow::ArchivedSessionSection { count: 3 }))
                    .expect("the archive has a labelled section");
                assert!(rows
                    .iter()
                    .any(|row| matches!(row, SideRow::Workspace { cwd, .. } if cwd == &archived)));
                let listed: Vec<_> = rows
                    .iter()
                    .filter_map(|row| match row {
                        SideRow::Session(ix) => Some(sessions[*ix].path.as_path()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    listed,
                    archived_sessions.each_ref().map(|item| item.path.as_path())
                );
                assert!(rows[heading + 1..=heading + 3]
                    .iter()
                    .all(|row| matches!(row, SideRow::Session(_))));
            }

            app.sidebar_query = "/removed".into();
            let sessions = app.sidebar_sessions_filtered();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].path, archived_sessions[2].path);
        });
    });
    for item in &archived_sessions {
        crate::archive::remove(&item.path);
    }
}

#[gpui::test]
fn archived_sidebar_keyboard_menu_restores_an_unlisted_session(cx: &mut gpui::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let mut archived = session("sidebar-keyboard-restore", root.path());
    archived.path = root.path().join("session.jsonl");
    std::fs::write(&archived.path, "").unwrap();
    crate::archive::add(&archived.path);
    cx.update(|cx| {
        cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
        crate::bind_keys(cx);
    });
    let (app, cx) = cx.add_window_view(|_, cx| {
        let mut app = OrbitApp::new(cx);
        for dependency in &mut app.deps {
            dependency.installed = true;
        }
        app.setup_open = false;
        app.settings_open = false;
        app.sidebar_visible = true;
        app.workspaces.clear();
        app.archived_workspaces.clear();
        app.sidebar_project_filter = SidebarProjectFilter::Archived;
        app.sidebar_archived_filter = SidebarArchivedFilter::Hide;
        app.sessions = vec![archived.clone()];
        app
    });
    cx.simulate_resize(gpui::size(px(1200.), px(640.)));
    cx.update(|window, cx| window.focus(&app.read(cx).sidebar_focus));
    cx.simulate_keystrokes("end shift-f10");
    cx.update(|_, cx| {
        let menu = app
            .read(cx)
            .session_menu
            .as_ref()
            .expect("open the session menu");
        assert_eq!(menu.path, archived.path);
        assert!(!menu.reorderable);
    });
    cx.simulate_keystrokes("down down enter");
    assert!(!crate::archive::contains(&archived.path));
    cx.update(|window, cx| {
        let app = app.read(cx);
        assert!(app.session_menu.is_none());
        assert!(app.sidebar_focus.is_focused(window));
        assert!(app.sidebar_sessions_filtered().is_empty());
        assert!(app.workspaces.is_empty());
    });
}

#[gpui::test]
fn project_filter_can_be_activated_with_the_keyboard(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
        crate::bind_keys(cx);
    });
    let cx = cx.add_empty_window();
    let app = cx.update(|_, cx| cx.new(OrbitApp::new));
    cx.update(|_, cx| {
        app.update(cx, |app, _| {
            for dependency in &mut app.deps {
                dependency.installed = true;
            }
            app.setup_open = false;
            app.settings_open = false;
            app.sidebar_visible = true;
        });
    });
    let draw = |cx: &mut gpui::VisualTestContext| {
        let _ = cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(820.)),
            |_, _| app.clone(),
        );
    };
    draw(cx);
    cx.update(|window, cx| window.focus(&app.read(cx).sidebar_project_filter_focus[2]));
    draw(cx);
    cx.simulate_keystrokes("enter");
    draw(cx);
    cx.update(|window, cx| {
        let app = app.read(cx);
        assert_eq!(app.sidebar_project_filter, SidebarProjectFilter::Archived);
        assert!(app.sidebar_project_filter_focus[2].is_focused(window));
        assert!(app.sidebar_cursor.is_none());
    });
}

#[cfg(unix)]
#[gpui::test]
fn a_listed_project_can_be_restored_after_its_path_becomes_a_symlink(
    cx: &mut gpui::TestAppContext,
) {
    let root = std::env::temp_dir().join(format!("orbit-archive-alias-{}", std::process::id()));
    std::fs::create_dir_all(root.join("target")).unwrap();
    let root = root.canonicalize().unwrap();
    let listed = root.join("listed");
    let target = root.join("target");
    std::os::unix::fs::symlink(&target, &listed).unwrap();
    cx.update(|cx| {
        cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
        let app = cx.new(OrbitApp::new);
        app.update(cx, |app, cx| {
            app.workspaces = vec![listed.clone(), target.clone()];
            app.archived_workspaces = HashSet::from([listed.clone(), target.clone()]);
            app.set_workspace_archived(&listed, false, cx);
            assert!(!app.archived_workspaces.contains(&listed));
            assert!(app.archived_workspaces.contains(&target));
        });
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn archived_sessions_keyboard_reaches_and_restores_the_last_row(cx: &mut gpui::TestAppContext) {
    let workspace = Path::new("/orbit-project-archive-tests/keyboard");
    let sessions: Vec<_> = (0..40)
        .map(|ix| session(&format!("keyboard-{ix}"), workspace))
        .collect();
    for session in &sessions {
        crate::archive::add(&session.path);
    }
    let last = sessions.last().unwrap().path.clone();
    cx.update(|cx| {
        cx.set_global(theme::Theme::for_id(theme::ThemeId::Orbit));
        crate::bind_keys(cx);
    });
    // Keyboard dispatch redraws the window root when focus changes.
    let (app, cx) = cx.add_window_view(|_, cx| {
        let mut app = OrbitApp::new(cx);
        app.setup_open = false;
        app.settings_open = true;
        app.settings_section = SettingsSection::ArchivedSessions;
        app.sessions = sessions.clone();
        app
    });
    cx.simulate_resize(gpui::size(px(1200.), px(640.)));
    cx.update(|window, cx| {
        let search = app.read(cx).archived_sessions_search.read(cx);
        search.focus(window);
        assert!(search.focus_handle(cx).is_focused(window));
    });
    cx.simulate_keystrokes("tab");
    cx.update(|window, cx| assert!(app.read(cx).archived_sessions_focus.is_focused(window)));
    cx.simulate_keystrokes("end");
    cx.update(|_, cx| {
        let app = app.read(cx);
        assert_eq!(app.archived_sessions_cursor, sessions.len() - 1);
        assert!(app.archived_sessions_list.logical_scroll_top().item_ix > 0);
    });
    cx.simulate_keystrokes("enter");
    assert!(!crate::archive::contains(&last));
    assert!(crate::archive::contains(&sessions[0].path));
    for session in &sessions {
        crate::archive::remove(&session.path);
    }
}

#[test]
fn archived_sessions_search_uses_the_full_store_and_live_membership() {
    let unlisted = session("removed-project", Path::new("/former/Project"));
    let active = session("active", Path::new("/current/Project"));
    let sessions = [unlisted.clone(), active];
    let mut archived = crate::archive::ArchivedSessions::default();
    archived.add(&unlisted.path);
    for query in ["  MIGRATION ", "removed-project", "/former/", ""] {
        let matches =
            super::settings::archived_session_matches(&sessions, &archived.paths(), query);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, unlisted.path);
    }
    assert!(
        super::settings::archived_session_matches(&sessions, &archived.paths(), "missing")
            .is_empty()
    );
    archived.remove(&unlisted.path);
    assert!(super::settings::archived_session_matches(&sessions, &archived.paths(), "").is_empty());
}
