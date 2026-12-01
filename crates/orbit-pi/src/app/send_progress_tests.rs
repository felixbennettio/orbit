//! Regression tests: sending a prompt from the composer must put the app into a
//! running state *immediately*, not when pi's first event arrives.
//!
//! The busy flag used to be set only on `agent_start`, and the transcript's live
//! "Working for…" row only appeared once a step streamed — so between Enter and
//! the first token (a slow provider, a booting pi) the composer still read
//! "Send" and the transcript sat silent. Both are now armed by `submit_as`.
#![cfg(unix)]

use super::*;
use crate::theme::{Theme, ThemeId};
use std::os::unix::fs::PermissionsExt as _;

/// A pi that swallows stdin: the write succeeds, the process stays alive, and
/// no event ever comes back — the exact window the optimistic state must cover.
struct SilentPi {
    dir: PathBuf,
    bin: PathBuf,
}

impl SilentPi {
    fn start(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "orbit-send-{tag}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create silent-pi dir");
        let bin = dir.join("silent-pi");
        std::fs::write(&bin, "#!/bin/sh\nexec cat >/dev/null\n").expect("write silent pi");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod silent pi");
        Self { dir, bin }
    }
}

impl Drop for SilentPi {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn app_with_silent_pi(cx: &mut gpui::TestAppContext) -> (Entity<OrbitApp>, SilentPi) {
    let fake = SilentPi::start("progress");
    let app = cx.update(|cx| {
        cx.set_global(Theme::for_id(ThemeId::Orbit));
        cx.new(OrbitApp::new)
    });
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let workspace = std::env::temp_dir();
            let client =
                PiClient::spawn_with_bin(fake.bin.to_str().expect("utf-8 path"), &workspace, None)
                    .expect("spawn silent pi");
            app.adopt_client(client);
        })
    });
    (app, fake)
}

/// The send itself flips the app to running: the composer shows Stop and the
/// transcript shows the live row before pi says anything.
#[gpui::test]
fn submitting_a_prompt_marks_the_run_in_flight_at_once(cx: &mut gpui::TestAppContext) {
    let (app, _fake) = app_with_silent_pi(cx);
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            assert!(!app.is_running(), "idle before the send");

            app.submit_as("run the tests".to_owned(), SendMode::FollowUp, cx);

            assert!(
                app.busy,
                "the composer flips to Stop on the send, not later"
            );
            assert!(!app.transcript.is_streaming(), "no token has arrived yet");
            assert!(
                app.transcript.is_awaiting_reply(),
                "the live row is up while the answer is pending"
            );
            assert!(app.is_running(), "a pending prompt is a run in flight");
        });
    });
}

/// While that first prompt is pending, a second Enter is a follow-up, not a
/// second prompt: the same decision the app makes once pi is visibly running.
#[gpui::test]
fn a_second_prompt_while_pending_queues_as_a_follow_up(cx: &mut gpui::TestAppContext) {
    let (app, _fake) = app_with_silent_pi(cx);
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.submit_as("first".to_owned(), SendMode::FollowUp, cx);
            app.submit_as("second".to_owned(), SendMode::FollowUp, cx);

            assert!(app.queue.working(), "the follow-up is awaiting Pi's reply");
        });
    });
}

/// A prompt pi rejects never opened a turn: the run state unwinds instead of
/// leaving the composer on Stop forever.
#[gpui::test]
fn a_rejected_prompt_clears_the_run_state(cx: &mut gpui::TestAppContext) {
    let (app, _fake) = app_with_silent_pi(cx);
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.submit_as("run the tests".to_owned(), SendMode::FollowUp, cx);
            assert!(app.busy);

            app.on_command_failure("prompt", Some("model not available"));

            assert!(!app.busy, "the composer returns to Send");
            assert!(!app.transcript.is_awaiting_reply(), "the live row goes");
            assert!(
                app.error.is_some(),
                "the failure still reaches the user as a banner"
            );
        });
    });
}

/// The composer's second send button (#131) sends in the lane Enter does not
/// pick: with the default "queue a follow-up", it steers the live turn.
#[gpui::test]
fn the_alternate_send_takes_the_other_lane(cx: &mut gpui::TestAppContext) {
    let (app, _fake) = app_with_silent_pi(cx);
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            assert_eq!(
                theme::get(cx).ui.composer_send_mode,
                crate::composer_send::SendMode::FollowUp,
                "precondition: Enter queues"
            );
            app.busy = true;
            app.input.update(cx, |input, cx| {
                input.set_text("look at the tests first", cx)
            });
            app.send_composer_alternate(cx);
            assert!(app.queue.working());
            app.queue.update(&serde_json::json!({"steering": ["look at the tests first"], "followUp": []}));
            assert_eq!(app.queue.texts(QueueLane::Steer), ["look at the tests first"]);
            assert!(app.queue.active.follow_up.is_empty(), "not queued behind the run");
            assert!(
                app.input.read(cx).text().is_empty(),
                "the composer is cleared"
            );
        });
    });
}

#[gpui::test]
fn retry_continue_sends_directly_even_with_unsent_composer_draft(cx: &mut gpui::TestAppContext) {
    let (_fake, app, cx) = {
        let fake = SilentPi::start("retry-continue");
        cx.update(|cx| {
            cx.set_global(Theme::for_id(ThemeId::Orbit));
            cx.set_global(crate::theme::AppearancePrefs::default());
        });
        let (app, cx) = cx.add_window_view(|_, cx| {
            let mut app = OrbitApp::new(cx);
            let workspace = std::env::temp_dir();
            let client =
                PiClient::spawn_with_bin(fake.bin.to_str().expect("utf-8 path"), &workspace, None)
                    .expect("spawn silent pi");
            app.adopt_client(client);
            app
        });
        (fake, app, cx)
    };
    app.update_in(cx, |app, window, cx| {
        app.execution.apply_event(&orbit_rpc::Event::AgentStart);
        app.execution.apply_event(&orbit_rpc::Event::AutoRetryEnd {
            value: serde_json::json!({
                "success": false,
                "attempt": 3,
                "finalError": "Upstream response stream timed out",
            }),
        });
        app.execution
            .apply_event(&orbit_rpc::Event::AgentSettled { aborted: false });
        assert_eq!(
            app.execution.retry_failure().and_then(|f| f.final_error()),
            Some("Upstream response stream timed out")
        );

        app.input.update(cx, |input, cx| {
            input.set_text("unsent draft stays intact", cx)
        });
        app.draft_retry_continuation(window, cx);

        assert!(app.busy, "Continue dispatches the continuation prompt immediately");
        assert!(app.transcript.is_awaiting_reply());
        assert!(app.execution.retry_failure().is_none());
        assert_eq!(
            app.input.read(cx).text(),
            "unsent draft stays intact",
            "the unsent composer draft is preserved"
        );
    });
}

#[gpui::test]
fn auto_compaction_threshold_fires_native_compact_when_context_reaches_selected_percent(
    cx: &mut gpui::TestAppContext,
) {
    let (app, _fake) = app_with_silent_pi(cx);
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.auto_compaction = true;
            app.auto_compaction_threshold =
                crate::auto_compaction::AutoCompactionThreshold::Percent(80);
            app.context = Some(orbit_rpc::ContextUsage {
                tokens: Some(75_000),
                context_window: 100_000,
                percent: Some(75.0),
            });
            app.maybe_auto_compact_at_threshold(cx);
            assert!(!app.is_compacting, "below 80% threshold does not compact");

            app.context = Some(orbit_rpc::ContextUsage {
                tokens: Some(81_000),
                context_window: 100_000,
                percent: Some(81.0),
            });
            app.maybe_auto_compact_at_threshold(cx);
            assert!(app.is_compacting, "reaching 80% threshold triggers compact");
            assert_eq!(app.last_auto_compacted_tokens, Some(81_000));

            app.is_compacting = false;
            app.maybe_auto_compact_at_threshold(cx);
            assert!(
                !app.is_compacting,
                "same token floor does not re-trigger compaction in a loop"
            );
        });
    });
}
