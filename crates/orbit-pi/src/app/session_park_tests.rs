//! Regression tests for issue #46: switching away from a session must park its
//! process, never drop it. A session that has not claimed its file yet (pi is
//! still booting, or the `new_session` reply is in flight) parks into the
//! pending pool and re-keys into `lives` once the boot handshake names the
//! file — otherwise the next `adopt_client` overwrites (and kills) a live run.
#![cfg(unix)]

use super::*;
use crate::theme::{Theme, ThemeId};
use std::os::unix::fs::PermissionsExt as _;

/// A fake pi that swallows stdin, so the transport sees a live child without
/// spawning the real CLI. Deleted when the test ends.
struct FakePi {
    dir: PathBuf,
    bin: PathBuf,
}

impl FakePi {
    fn start(tag: &str) -> Self {
        Self::install(tag, "#!/bin/sh\nexec cat >/dev/null\n".to_string())
    }

    /// A pi that is slow to answer `new_session` (the boot window where the
    /// session file is unknown), then names its file on `get_state`.
    fn slow_boot(tag: &str, session_path: &str) -> Self {
        let script = format!(
            r#"#!/bin/sh
emit() {{ printf '%s\n' "$1" | sed "s/^{{/{{\"id\":\"$id\",/"; }}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
  case "$line" in
    *'"type":"new_session"'*)
      sleep 1
      emit '{{"type":"response","command":"new_session","success":true,"data":{{"cancelled":false}}}}'
      ;;
    *'"type":"get_state"'*)
      emit '{{"type":"response","command":"get_state","success":true,"data":{{"sessionFile":"{session}","sessionId":"sid"}}}}'
      ;;
    *) emit '{{"type":"response","success":true}}' ;;
  esac
done
"#,
            session = session_path
        );
        Self::install(tag, script)
    }

    fn install(tag: &str, script: String) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "orbit-park-{tag}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create fake-pi dir");
        let bin = dir.join("fake-pi");
        std::fs::write(&bin, script).expect("write fake pi");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake pi");
        Self { dir, bin }
    }
}

impl Drop for FakePi {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn test_app(cx: &mut gpui::TestAppContext) -> Entity<OrbitApp> {
    std::fs::create_dir_all("/tmp/orbit-park-tests").expect("parked session workspace");
    cx.update(|cx| {
        cx.set_global(Theme::for_id(ThemeId::Orbit));
        cx.new(OrbitApp::new)
    })
}

fn spawn_fake(app: &mut OrbitApp, fake: &FakePi) -> PiClient {
    let workspace = app
        .current_workspace
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    PiClient::spawn_with_bin(fake.bin.to_str().expect("utf-8 path"), &workspace, None)
        .expect("spawn fake pi")
}

fn child_alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Drive the app's heartbeat until `done` holds or the timeout lapses.
fn pump_until(
    cx: &mut gpui::TestAppContext,
    app: &Entity<OrbitApp>,
    timeout: Duration,
    done: impl Fn(&OrbitApp) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        cx.update(|cx| app.update(cx, |app, cx| app.tick(cx)));
        if cx.update(|cx| done(app.read(cx))) || Instant::now() > deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[gpui::test]
fn dead_busy_park_is_skipped_before_the_background_tick(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let fake = FakePi::install("dead-park", "#!/bin/sh\nexit 0\n".into());
    let path = fake.dir.join("session.jsonl");
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let client = spawn_fake(app, &fake);
            app.adopt_client(client);
            app.current_session_path = Some(path.clone());
            app.busy = true;
            app.queue
                .stage(QueueLane::FollowUp, "parked follow-up".into(), vec![]);
            app.park_active_session();
        });
    });
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let parked = app.lives.get_mut(&path).expect("process is still parked");
            assert!(parked.busy);
            let stamp = parked.mcp_stamp;
            let deadline = Instant::now() + Duration::from_secs(5);
            while parked.client.is_alive() {
                assert!(Instant::now() < deadline, "fake pi did not exit");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(app.take_warm_session(&path, stamp).is_none());
            assert_eq!(app.drafts[&path].text, "parked follow-up");
        });
    });
}

#[gpui::test]
fn opening_a_cold_session_blocks_send_until_pi_accepts_the_switch(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let fake = FakePi::start("attach-success");
    let path = fake.dir.join("session.jsonl");
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            let client = spawn_fake(app, &fake);
            app.adopt_client(client);
            app.current_session_path = Some(path.clone());
            app.input
                .update(cx, |input, cx| input.set_text("target draft", cx));
            assert!(app.attach_session_file(&path, cx));
            let id = app.access_transition.clone().expect("switch request");

            app.submit("target draft".into(), cx);
            assert_eq!(app.input.read(cx).text(), "target draft");
            assert!(app.prompt_in_flight.is_none());

            app.on_response("switch_session", true, None, None, &id, &mut false, cx);
            app.submit("target draft".into(), cx);
            assert!(app.prompt_in_flight.is_some());
            assert!(app.input.read(cx).text().is_empty());
        });
    });
}

#[gpui::test]
fn rejected_or_cancelled_switch_leaves_the_target_draft_and_disconnects(
    cx: &mut gpui::TestAppContext,
) {
    let app = test_app(cx);
    let fake = FakePi::start("attach-failure");
    let path = fake.dir.join("session.jsonl");
    for (success, data) in [
        (false, None),
        (true, Some(serde_json::json!({"cancelled": true}))),
    ] {
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                let client = spawn_fake(app, &fake);
                app.adopt_client(client);
                app.current_session_path = Some(path.clone());
                app.input
                    .update(cx, |input, cx| input.set_text("target draft", cx));
                app.pasted_texts
                    .push(PastedText::new("pasted draft".into()));
                assert!(app.attach_session_file(&path, cx));
                let id = app.access_transition.clone().expect("switch request");
                app.on_response(
                    "switch_session",
                    success,
                    data.as_ref(),
                    None,
                    &id,
                    &mut false,
                    cx,
                );

                assert!(app.client.is_none());
                assert_eq!(app.stop_recovery, Some(false));
                assert!(app.runtime.exited, "failed attachment can be reconnected");
                app.submit("target draft".into(), cx);
                assert_eq!(app.input.read(cx).text(), "target draft");
                assert_eq!(app.pasted_texts[0].content, "pasted draft");
                assert_eq!(app.current_session_path.as_deref(), Some(path.as_path()));
                assert!(app.prompt_in_flight.is_none());
            });
        });
        // Orbit's heartbeat drains RPC events. GPUI must run both the background
        // child reap and the foreground task that clears the recovery state.
        cx.run_until_parked();
        cx.update(|cx| {
            let app = app.read(cx);
            assert!(app.stop_recovery.is_none());
            assert!(app.client.is_none());
            assert!(app.runtime.exited);
            assert_eq!(app.input.read(cx).text(), "target draft");
            assert_eq!(app.pasted_texts[0].content, "pasted draft");
            assert_eq!(app.current_session_path.as_deref(), Some(path.as_path()));
        });
    }
}

#[gpui::test]
fn navigating_away_does_not_park_an_unconfirmed_session(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let fake = FakePi::start("attach-navigate-away");
    let path = fake.dir.join("session.jsonl");
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            let client = spawn_fake(app, &fake);
            app.adopt_client(client);
            app.current_session_path = Some(path.clone());
            app.restore_composer_draft(Some(&path), cx);
            app.input
                .update(cx, |input, cx| input.set_text("keep for later", cx));
            assert!(app.attach_session_file(&path, cx));

            app.save_composer_draft(cx);
            app.park_active_session();
            assert!(!app.lives.contains_key(&path));
            assert!(app.pending_parks.is_empty());
            assert_eq!(app.drafts[&path].text, "keep for later");
        });
    });
}

/// A claimed session parks straight into the warm pool, as before.
#[gpui::test]
fn claimed_running_session_parks_into_the_warm_pool(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let session = PathBuf::from("/tmp/orbit-park-tests/claimed.jsonl");
    let fake = FakePi::start("claimed");
    let mut pid = 0;
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let client = spawn_fake(app, &fake);
            pid = client.child_pid();
            app.adopt_client(client);
            app.current_session_path = Some(session.clone());
            app.busy = true;

            app.park_active_session();

            assert!(
                app.pending_parks.is_empty(),
                "no pending entry for a claimed file"
            );
            let parked = app.lives.get(&session).expect("parked under its path");
            assert!(parked.busy, "a mid-run session parks busy");
            assert!(child_alive(pid), "the parked process must stay alive");
        });
    });
}

/// An unclaimed running session parks into the pending pool; the next
/// `adopt_client` cannot kill it, and the boot handshake re-keys it into
/// `lives` under its file.
#[gpui::test]
fn unclaimed_running_session_parks_pending_and_rekeys(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let session = "/tmp/orbit-park-tests/pending.jsonl";
    let running = FakePi::slow_boot("pending", session);
    let replacement = FakePi::start("pending-replacement");
    let mut running_pid = 0;
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let client = spawn_fake(app, &running);
            running_pid = client.child_pid();
            app.adopt_client(client);
            app.current_session_path = None;
            app.busy = true;
            app.send(CommandBody::NewSession, "new_session");

            app.park_active_session();

            assert_eq!(
                app.pending_parks.len(),
                1,
                "an unclaimed session must park pending, not stay active"
            );
            assert!(app.pending_parks[0].busy, "a mid-run session parks busy");
            assert!(app.lives.is_empty(), "no file path to key it by yet");

            // The kill scenario from #46: adopting the incoming session used
            // to overwrite (and drop) the outgoing client.
            let incoming = spawn_fake(app, &replacement);
            app.adopt_client(incoming);
            assert_eq!(app.pending_parks.len(), 1);
            assert!(
                child_alive(running_pid),
                "the pending run's process must survive the adopt"
            );
        });
    });

    pump_until(cx, &app, Duration::from_secs(5), |app| {
        app.pending_parks.is_empty() && app.lives.contains_key(Path::new(session))
    });

    cx.update(|cx| {
        app.update(cx, |app, _| {
            assert!(
                app.pending_parks.is_empty(),
                "the boot handshake must re-key it"
            );
            let parked = app
                .lives
                .get(Path::new(session))
                .expect("re-keyed into lives under its session file");
            assert!(parked.busy, "the run stays busy across the re-key");
            assert!(
                child_alive(running_pid),
                "the run's process must stay alive"
            );
        });
    });
}

#[gpui::test]
fn missing_parked_session_stays_parked_and_shows_unavailable(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let fake = FakePi::start("missing-warm");
    let session = SessionInfo {
        path: fake.dir.join("session.jsonl"),
        id: "missing".into(),
        cwd: fake.dir.join("removed-worktree"),
        title: "Missing".into(),
        first_message: String::new(),
        modified: SystemTime::UNIX_EPOCH,
    };
    cx.update(|cx| app.update(cx, |app, cx| {
        let client = spawn_fake(app, &fake);
        let pid = client.child_pid();
        let stamp = app.mcp.fingerprint_for(Some(&session.cwd));
        app.park(session.path.clone(), ParkedSession {
            client,
            accounts: app.provider_accounts.selection(),
            transcript: Transcript::new(),
            busy: true,
            added: 0,
            removed: 0,
            mcp_stamp: stamp,
            turns: crate::turn_review::TurnClock::default(),
            widgets: Vec::new(),
            queue: QueueState::default(),
            parked_at: Instant::now(),
            execution: SessionExecution::default(),
            interaction: ParkedInteraction::default(),
            retry_detail: None,
        });
        app.current_session_path = None;
        app.switch_to_session(session.clone(), true, cx);
        assert!(app.lives.contains_key(&session.path));
        assert!(child_alive(pid), "the parked process must not be killed");
        assert!(app.client.is_none());
        assert_eq!(app.current_workspace.as_deref(), Some(session.cwd.as_path()));
        assert!(matches!(&app.worktree_dialog, Some(WorktreeDialog::Unavailable { path, .. }) if *path == session.cwd));
    }));
}

/// The session-navigation shortcuts (⌘1…⌘9 / Ctrl+Tab) route through
/// `switch_to_session` exactly like a sidebar click. Switching to a warm
/// target must park — never drop — the outgoing running process.
#[gpui::test]
fn shortcut_switch_to_a_warm_session_keeps_the_running_process(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let running_path = PathBuf::from("/tmp/orbit-park-tests/shortcut-running.jsonl");
    let target_path = PathBuf::from("/tmp/orbit-park-tests/shortcut-target.jsonl");
    let running = FakePi::start("shortcut-running");
    let target = FakePi::start("shortcut-target");
    let mut running_pid = 0;
    let target_session = SessionInfo {
        path: target_path.clone(),
        id: "target".into(),
        cwd: PathBuf::from("/tmp/orbit-park-tests"),
        title: "Target".into(),
        first_message: "hi".into(),
        modified: SystemTime::UNIX_EPOCH,
    };

    cx.update(|cx| {
        app.update(cx, |app, cx| {
            // The live, mid-run session the shortcut switches away from.
            let client = spawn_fake(app, &running);
            running_pid = client.child_pid();
            app.adopt_client(client);
            app.current_session_path = Some(running_path.clone());
            app.busy = true;

            // The target is already warm in `lives`, so the switch takes the
            // resume path and never spawns a real pi.
            let parked_target = spawn_fake(app, &target);
            let target_pid = parked_target.child_pid();
            let stamp = app.mcp.fingerprint_for(Some(&target_session.cwd));
            app.park(
                target_path.clone(),
                ParkedSession {
                    accounts: app.provider_accounts.selection(),
                    client: parked_target,
                    transcript: Transcript::new(),
                    busy: false,
                    added: 0,
                    removed: 0,
                    mcp_stamp: stamp,
                    turns: crate::turn_review::TurnClock::default(),
                    widgets: Vec::new(),
                    queue: QueueState::default(),
                    parked_at: Instant::now(),
                    execution: SessionExecution::default(),
                    interaction: ParkedInteraction::default(),
                    retry_detail: None,
                },
            );

            app.switch_to_session(target_session.clone(), true, cx);

            assert_eq!(
                app.current_session_path.as_ref(),
                Some(&target_path),
                "the switch lands on the target"
            );
            assert!(
                app.lives.contains_key(&running_path),
                "the outgoing running session parks under its file"
            );
            assert!(
                child_alive(running_pid),
                "the outgoing run's process must survive the switch"
            );
            assert!(child_alive(target_pid), "the target process is now active");
        });
    });
}

/// The outgoing run must keep *streaming* after a switch, not just keep its
/// process alive: the parked transcript keeps draining deltas until the turn
/// settles.
#[gpui::test]
fn parked_running_session_keeps_streaming_after_a_shortcut_switch(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let running_path = PathBuf::from("/tmp/orbit-park-tests/stream-running.jsonl");
    let target_path = PathBuf::from("/tmp/orbit-park-tests/stream-target.jsonl");
    // Streams "Hello" on boot, then — after the switch — " world" and settle.
    let script = r#"#!/bin/sh
emit() { printf '%s\n' "$1"; }
emit '{"type":"agent_start"}'
emit '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Hello"}}'
sleep 1
emit '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":" world"}}'
emit '{"type":"agent_end","willRetry":false}'
emit '{"type":"agent_settled"}'
exec cat >/dev/null
"#;
    let running = FakePi::install("stream-running", script.to_string());
    let target = FakePi::start("stream-target");
    let target_session = SessionInfo {
        path: target_path.clone(),
        id: "target".into(),
        cwd: PathBuf::from("/tmp/orbit-park-tests"),
        title: "Target".into(),
        first_message: "hi".into(),
        modified: SystemTime::UNIX_EPOCH,
    };

    cx.update(|cx| {
        app.update(cx, |app, _| {
            let client = spawn_fake(app, &running);
            app.adopt_client(client);
            app.current_session_path = Some(running_path.clone());
        });
    });

    // Wait for the first delta so the session is genuinely mid-stream.
    pump_until(cx, &app, Duration::from_secs(5), |app| {
        app.transcript.is_streaming()
    });

    cx.update(|cx| {
        app.update(cx, |app, cx| {
            let parked_target = spawn_fake(app, &target);
            let stamp = app.mcp.fingerprint_for(Some(&target_session.cwd));
            app.park(
                target_path.clone(),
                ParkedSession {
                    accounts: app.provider_accounts.selection(),
                    client: parked_target,
                    transcript: Transcript::new(),
                    busy: false,
                    added: 0,
                    removed: 0,
                    mcp_stamp: stamp,
                    turns: crate::turn_review::TurnClock::default(),
                    widgets: Vec::new(),
                    queue: QueueState::default(),
                    parked_at: Instant::now(),
                    execution: SessionExecution::default(),
                    interaction: ParkedInteraction::default(),
                    retry_detail: None,
                },
            );
            app.switch_to_session(target_session.clone(), true, cx);
            assert!(
                app.lives.contains_key(&running_path),
                "the streaming session parks under its file"
            );
        });
    });

    // The remaining deltas must reach the *parked* transcript and settle it.
    pump_until(cx, &app, Duration::from_secs(5), |app| {
        app.lives
            .get(&running_path)
            .is_some_and(|parked| !parked.busy && !parked.transcript.is_streaming())
    });

    cx.update(|cx| {
        app.update(cx, |app, _| {
            let parked = app.lives.get(&running_path).expect("still parked");
            let (_, text) = parked
                .transcript
                .last_response_text()
                .expect("the parked run produced a response");
            assert!(
                text.contains("Hello world"),
                "the parked run kept streaming: {text:?}"
            );
        });
    });
}

/// Unlike native approvals and inputs, a custom terminal surface cannot be
/// parked. Its cancellation must still use pi's top-level `cancelled` flag.
#[gpui::test]
fn parked_session_cancels_custom_ui_with_a_top_level_flag(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let out = std::env::temp_dir().join(format!(
        "orbit-park-dialog-{}-{:?}.txt",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&out);
    // Capture the response for an unsupported background custom surface.
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' '{{"type":"extension_ui_request","id":"req-1","method":"custom"}}'
while IFS= read -r line; do
    case "$line" in
        *extension_ui_response*) printf '%s\n' "$line" > "{out}"; break ;;
    esac
done
exec cat >/dev/null
"#,
        out = out.display()
    );
    let fake = FakePi::install("dialog-cancel", script);

    cx.update(|cx| {
        app.update(cx, |app, _| {
            let client = spawn_fake(app, &fake);
            app.adopt_client(client);
            // Unclaimed, so it parks pending — the same pool a mid-boot
            // session lands in — and the request drains there.
            app.current_session_path = None;
            app.busy = true;
            app.park_active_session();
            assert_eq!(app.pending_parks.len(), 1);
        });
    });

    pump_until(cx, &app, Duration::from_secs(5), |_| out.exists());

    let line = std::fs::read_to_string(&out).expect("fake pi captured the cancel");
    let _ = std::fs::remove_file(&out);
    let wire: serde_json::Value =
        serde_json::from_str(line.trim()).expect("the cancel is valid JSON");
    assert_eq!(wire["type"], "extension_ui_response");
    assert_eq!(wire["id"], "req-1");
    assert_eq!(wire["cancelled"], true, "cancel must be top-level: {line}");
    assert!(
        wire.get("value").is_none(),
        "cancel must not be nested under `value`: {line}"
    );
}

/// A running session must survive a round-trip through a session in another
/// workspace. The MCP stamp is workspace-specific, so comparing a parked
/// session's stamp against the *current* workspace's fingerprint made every
/// cross-workspace switch look like a config change and drop — killing — the
/// parked run (issue #46 follow-up).
#[gpui::test]
fn cross_workspace_switch_back_resumes_the_running_session(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let ws_a = PathBuf::from("/tmp/orbit-park-tests/ws-a");
    let ws_b = PathBuf::from("/tmp/orbit-park-tests/ws-b");
    std::fs::create_dir_all(&ws_a).expect("ws-a");
    std::fs::create_dir_all(&ws_b).expect("ws-b");
    let running_path = ws_a.join("running.jsonl");
    let target_path = ws_b.join("target.jsonl");
    let running = FakePi::start("xws-running");
    let target = FakePi::start("xws-target");
    let mut running_pid = 0;
    let running_session = SessionInfo {
        path: running_path.clone(),
        id: "running".into(),
        cwd: ws_a.clone(),
        title: "Running".into(),
        first_message: "hi".into(),
        modified: SystemTime::UNIX_EPOCH,
    };
    let target_session = SessionInfo {
        path: target_path.clone(),
        id: "target".into(),
        cwd: ws_b.clone(),
        title: "Target".into(),
        first_message: "hi".into(),
        modified: SystemTime::UNIX_EPOCH,
    };

    cx.update(|cx| {
        app.update(cx, |app, cx| {
            // A live run in workspace A, stamped like a process from yet
            // another workspace — what the lagging current-workspace
            // fingerprint used to produce. Only "never drop a busy run"
            // can save it when switching back.
            let client = spawn_fake(app, &running);
            running_pid = client.child_pid();
            app.adopt_client(client);
            app.current_session_path = Some(running_path.clone());
            app.current_workspace = Some(ws_a.clone());
            app.mcp_stamp = app
                .mcp
                .fingerprint_for(Some(Path::new("/tmp/orbit-park-tests/ws-stale")));
            app.busy = true;

            // The target is warm in workspace B, keyed to B's own fingerprint.
            let parked_target = spawn_fake(app, &target);
            let stamp_b = app.mcp.fingerprint_for(Some(&ws_b));
            app.park(
                target_path.clone(),
                ParkedSession {
                    accounts: app.provider_accounts.selection(),
                    client: parked_target,
                    transcript: Transcript::new(),
                    busy: false,
                    added: 0,
                    removed: 0,
                    mcp_stamp: stamp_b,
                    turns: crate::turn_review::TurnClock::default(),
                    widgets: Vec::new(),
                    queue: QueueState::default(),
                    parked_at: Instant::now(),
                    execution: SessionExecution::default(),
                    interaction: ParkedInteraction::default(),
                    retry_detail: None,
                },
            );

            // A -> B (A parks) then B -> A (must resume A, not kill it).
            app.switch_to_session(target_session.clone(), true, cx);
            assert_eq!(app.current_session_path.as_ref(), Some(&target_path));
            assert!(child_alive(running_pid), "A keeps running while B is open");

            app.switch_to_session(running_session.clone(), true, cx);
            assert_eq!(
                app.current_session_path.as_ref(),
                Some(&running_path),
                "the switch back lands on A"
            );
            assert_eq!(
                app.client.as_ref().map(PiClient::child_pid),
                Some(running_pid),
                "A resumes its own warm process"
            );
            assert!(child_alive(running_pid), "A's run was not killed");
        });
    });
}

/// Issue #57: the pending queue must survive a switch away and back. pi only
/// emits `queue_update` when the queue changes, so a warm session that
/// reopens with an unchanged queue would show an empty bar unless Orbit keeps
/// the mirror on the parked session.
#[gpui::test]
fn queued_messages_survive_a_switch_away_and_back(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let running_path = PathBuf::from("/tmp/orbit-park-tests/queue-running.jsonl");
    let target_path = PathBuf::from("/tmp/orbit-park-tests/queue-target.jsonl");
    let running = FakePi::start("queue-running");
    let target = FakePi::start("queue-target");
    let running_session = SessionInfo {
        path: running_path.clone(),
        id: "running".into(),
        cwd: PathBuf::from("/tmp/orbit-park-tests"),
        title: "Running".into(),
        first_message: "hi".into(),
        modified: SystemTime::UNIX_EPOCH,
    };
    let target_session = SessionInfo {
        path: target_path.clone(),
        id: "target".into(),
        cwd: PathBuf::from("/tmp/orbit-park-tests"),
        title: "Target".into(),
        first_message: "hi".into(),
        modified: SystemTime::UNIX_EPOCH,
    };

    cx.update(|cx| {
        app.update(cx, |app, cx| {
            // A live run with a follow-up queued behind it — the bar above
            // the composer is showing it.
            let client = spawn_fake(app, &running);
            app.adopt_client(client);
            app.current_session_path = Some(running_path.clone());
            app.busy = true;
            app.queue = QueueState::seed(orbit_rpc::PendingQueue {
                steering: vec![],
                follow_up: vec!["summarize when done".into()],
            });

            let parked_target = spawn_fake(app, &target);
            let stamp = app.mcp.fingerprint_for(Some(&target_session.cwd));
            app.park(
                target_path.clone(),
                ParkedSession {
                    accounts: app.provider_accounts.selection(),
                    client: parked_target,
                    transcript: Transcript::new(),
                    busy: false,
                    added: 0,
                    removed: 0,
                    mcp_stamp: stamp,
                    turns: crate::turn_review::TurnClock::default(),
                    widgets: Vec::new(),
                    queue: QueueState::default(),
                    parked_at: Instant::now(),
                    execution: SessionExecution::default(),
                    interaction: ParkedInteraction::default(),
                    retry_detail: None,
                },
            );

            app.switch_to_session(target_session.clone(), true, cx);
            assert!(
                app.queue.is_empty(),
                "the target shows its own (empty) queue"
            );

            app.switch_to_session(running_session.clone(), true, cx);
            assert_eq!(
                app.queue.texts(QueueLane::FollowUp),
                ["summarize when done"],
                "the queued message returns with the session"
            );
        });
    });
}

/// The parked mirror must not go stale: a `queue_update` drained while the
/// session is in the background has to replace the value captured at park
/// time, so a follow-up pi already delivered is not shown again on resume.
#[gpui::test]
fn parked_queue_tracks_updates_while_away(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let running_path = PathBuf::from("/tmp/orbit-park-tests/queue-drain.jsonl");
    let target_path = PathBuf::from("/tmp/orbit-park-tests/queue-drain-target.jsonl");
    // Emits an empty `queue_update` a beat after boot (pi drained the
    // follow-up), then stays alive in the background.
    let script = r#"#!/bin/sh
sleep 1
printf '%s\n' '{"type":"queue_update","steering":[],"followUp":[]}'
exec cat >/dev/null
"#;
    let running = FakePi::install("queue-drain", script.to_string());
    let target = FakePi::start("queue-drain-target");
    let running_session = SessionInfo {
        path: running_path.clone(),
        id: "running".into(),
        cwd: PathBuf::from("/tmp/orbit-park-tests"),
        title: "Running".into(),
        first_message: "hi".into(),
        modified: SystemTime::UNIX_EPOCH,
    };
    let target_session = SessionInfo {
        path: target_path.clone(),
        id: "target".into(),
        cwd: PathBuf::from("/tmp/orbit-park-tests"),
        title: "Target".into(),
        first_message: "hi".into(),
        modified: SystemTime::UNIX_EPOCH,
    };

    cx.update(|cx| {
        app.update(cx, |app, cx| {
            let client = spawn_fake(app, &running);
            app.adopt_client(client);
            app.current_session_path = Some(running_path.clone());
            app.busy = true;
            app.queue = QueueState::seed(orbit_rpc::PendingQueue {
                steering: vec![],
                follow_up: vec!["delivered while away".into()],
            });

            let parked_target = spawn_fake(app, &target);
            let stamp = app.mcp.fingerprint_for(Some(&target_session.cwd));
            app.park(
                target_path.clone(),
                ParkedSession {
                    accounts: app.provider_accounts.selection(),
                    client: parked_target,
                    transcript: Transcript::new(),
                    busy: false,
                    added: 0,
                    removed: 0,
                    mcp_stamp: stamp,
                    turns: crate::turn_review::TurnClock::default(),
                    widgets: Vec::new(),
                    queue: QueueState::default(),
                    parked_at: Instant::now(),
                    execution: SessionExecution::default(),
                    interaction: ParkedInteraction::default(),
                    retry_detail: None,
                },
            );
            app.switch_to_session(target_session.clone(), true, cx);
        });
    });

    // The parked process drains the empty queue.
    pump_until(cx, &app, Duration::from_secs(5), |app| {
        app.lives
            .get(&running_path)
            .is_some_and(|parked| parked.queue.is_empty())
    });

    cx.update(|cx| {
        app.update(cx, |app, cx| {
            assert!(
                app.lives
                    .get(&running_path)
                    .is_some_and(|parked| parked.queue.is_empty()),
                "the parked mirror tracked the drained queue"
            );
            app.switch_to_session(running_session.clone(), true, cx);
            assert!(
                app.queue.is_empty(),
                "the delivered follow-up is not shown again on resume"
            );
        });
    });
}

#[gpui::test]
fn reading_a_result_does_not_erase_its_execution_outcome(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let path = PathBuf::from("/tmp/orbit-park-tests/completed.jsonl");
    cx.update(|cx| {
        app.update(cx, |app, _| {
            app.current_session_path = Some(path.clone());
            app.execution.start();
            app.execution
                .apply_event(&Event::AgentSettled { aborted: false });
            app.awaiting_review.insert(path.clone(), ReviewMark::Done);
            super::sidebar::clear_review_mark(&mut app.awaiting_review, Some(&path), true);
            assert_eq!(
                app.sidebar_session_statuses().get(&path),
                Some(&SessionStatus::Completed)
            );
            assert!(!app.awaiting_review.contains_key(&path));
        });
    });
}

#[gpui::test]
fn parked_prompt_rejection_or_handled_response_closes_turn(cx: &mut gpui::TestAppContext) {
    for (tag, response) in [
        (
            "rejected",
            r#"{"type":"response","id":"send-1","command":"prompt","success":false,"error":"rejected"}"#,
        ),
        (
            "handled",
            r#"{"type":"response","id":"send-1","command":"prompt","success":true,"data":{"disposition":"handled"}}"#,
        ),
    ] {
        let app = test_app(cx);
        let fake = FakePi::install(
            tag,
            format!("#!/bin/sh\nprintf '%s\\n' '{response}'\nexec cat >/dev/null\n"),
        );
        let path = fake.dir.join("session.jsonl");
        cx.update(|cx| {
            app.update(cx, |app, _| {
                let client = spawn_fake(app, &fake);
                app.adopt_client(client);
                app.current_session_path = Some(path.clone());
                app.execution.start();
                app.execution.prompt_id = Some("send-1".into());
                app.turns.begin(0);
                app.abort_sent_at = Some(Instant::now());
                app.park_active_session();
            })
        });
        pump_until(cx, &app, Duration::from_secs(5), |app| {
            app.lives
                .get(&path)
                .is_some_and(|parked| parked.execution.prompt_id.is_none())
        });
        cx.update(|cx| {
            app.update(cx, |app, _| {
                let parked = app.lives.get_mut(&path).expect("session remains parked");
                assert!(!parked.busy);
                assert!(
                    parked.execution.parked_stop_at.is_none(),
                    "{tag} must clear Stop"
                );
                assert!(!parked.turns.open, "{tag} must close the turn");
                assert!(parked.turns.begin(1), "the next prompt starts a new turn");
            })
        });
    }
}

/// The fake omits `agent_settled` and emits terminal events after the first
/// probe is sent. Recovery must wait for a later, authoritative probe.
fn missed_settle_over_rpc(cx: &mut gpui::TestAppContext, parked: bool) {
    let app = test_app(cx);
    let path = PathBuf::from("/tmp/orbit-park-tests/missed-settle.jsonl");
    let fake = FakePi::install(
        "missed-settle",
        r#"#!/bin/sh
first_probe=yes
while IFS= read -r line; do
  case "$line" in
    *'"type":"get_state"'*'"id":"orbit-state-heartbeat-'*|*'"id":"orbit-state-heartbeat-'*'"type":"get_state"'*)
      id=$(printf '%s\n' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
      if [ "$first_probe" = yes ]; then
        first_probe=no
        printf '%s\n' '{"type":"agent_start"}' \
          '{"type":"turn_start"}' \
          '{"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"done"}]}}' \
          '{"type":"agent_end"}'
      fi
      printf '%s\n' '{"type":"response","command":"get_state","id":"'"$id"'","success":true,"data":{"sessionId":"sid","sessionFile":"/tmp/orbit-park-tests/missed-settle.jsonl","orbitRunPhaseV1":"settled","isStreaming":false,"isCompacting":false,"pendingMessageCount":0}}'
      ;;
  esac
done
"#
        .to_owned(),
    );
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let client = spawn_fake(app, &fake);
            app.adopt_client(client);
            app.current_session_path = Some(path.clone());
            app.session_id = Some("sid".into());
            app.turns.begin(0);
            if parked {
                app.park_active_session();
            }
        });
    });
    pump_until(cx, &app, Duration::from_secs(12), |app| {
        if parked {
            app.session_outcomes.get(&path) == Some(&SessionStatus::Completed)
        } else {
            app.execution.status() == SessionStatus::Completed
        }
    });
    cx.update(|cx| {
        let app = app.read(cx);
        if parked {
            let session = app.lives.get(&path).expect("session remains parked");
            assert_eq!(session.execution.status(), SessionStatus::Completed);
            assert!(!session.busy && !session.turns.open);
        } else {
            assert_eq!(app.execution.status(), SessionStatus::Completed);
            assert!(!app.is_running() && !app.turns.open);
        }
    });
}

#[gpui::test]
fn foreground_drain_recovers_a_missing_settle(cx: &mut gpui::TestAppContext) {
    missed_settle_over_rpc(cx, false);
}

#[gpui::test]
fn parked_drain_recovers_a_missing_settle(cx: &mut gpui::TestAppContext) {
    missed_settle_over_rpc(cx, true);
}

#[gpui::test]
fn a_background_approval_stays_pending_and_opens_on_resume(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let fake = FakePi::install("pending-approval", r#"#!/bin/sh
printf '%s\n' '{"type":"agent_start"}' '{"type":"extension_ui_request","id":"allow-edit","method":"select","title":"[orbit-guard] edit\tfile.rs","options":["Allow once","Deny"]}'
while IFS= read -r line; do :; done
"#.to_string());
    let path = fake.dir.join("session.jsonl");
    let session = SessionInfo {
        path: path.clone(),
        id: "pending-approval".into(),
        cwd: fake.dir.clone(),
        title: "Pending approval".into(),
        first_message: "edit a file".into(),
        modified: SystemTime::now(),
    };
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let client = spawn_fake(app, &fake);
            app.adopt_client(client);
            app.current_session_path = Some(path.clone());
            app.busy = true;
            app.execution.start();
            app.park_active_session();
        });
    });
    pump_until(cx, &app, Duration::from_secs(5), |app| {
        app.lives
            .get(&path)
            .is_some_and(|parked| parked.execution.status() == SessionStatus::WaitingApproval)
    });
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            let parked = app.lives.get(&path).expect("session remains parked");
            assert_eq!(parked.execution.status(), SessionStatus::WaitingApproval);
            assert!(parked.busy, "waiting work must not be reaped as idle");
            app.switch_to_session(session.clone(), true, cx);
            assert_eq!(
                app.approval.as_ref().map(|request| request.id.as_str()),
                Some("allow-edit")
            );
            assert_eq!(app.execution.status(), SessionStatus::WaitingApproval);
            // Switching away again must park this exact approval, not deny it.
            app.park_active_session();
            assert!(app.approval.is_none());
            app.switch_to_session(session.clone(), true, cx);
            assert_eq!(
                app.approval.as_ref().map(|request| request.id.as_str()),
                Some("allow-edit")
            );
            app.approval = None;
            app.respond_to_dialog("allow-edit", &DialogResponse::Value("Allow once".into()));
            assert_eq!(app.execution.status(), SessionStatus::Running);
        });
    });
}

#[gpui::test]
fn background_completion_survives_process_reaping_and_reading(cx: &mut gpui::TestAppContext) {
    let app = test_app(cx);
    let fake = FakePi::install("completed-status", r#"#!/bin/sh
printf '%s\n' '{"type":"agent_start"}' '{"type":"message_start","message":{"role":"assistant","content":[]}}' '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Done"}],"stopReason":"stop"}}' '{"type":"agent_end","willRetry":false}' '{"type":"agent_settled","aborted":false}'
exec cat >/dev/null
"#.to_string());
    let path = fake.dir.join("session.jsonl");
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let client = spawn_fake(app, &fake);
            app.adopt_client(client);
            app.current_session_path = Some(path.clone());
            app.busy = true;
            app.park_active_session();
        });
    });
    pump_until(cx, &app, Duration::from_secs(5), |app| {
        app.session_outcomes.get(&path) == Some(&SessionStatus::Completed)
    });
    cx.update(|cx| {
        app.update(cx, |app, _| {
            assert_eq!(
                app.sidebar_session_statuses().get(&path),
                Some(&SessionStatus::Completed)
            );
            app.lives.remove(&path);
            app.awaiting_review.remove(&path);
            assert_eq!(
                app.sidebar_session_statuses().get(&path),
                Some(&SessionStatus::Completed)
            );
        });
    });
}
