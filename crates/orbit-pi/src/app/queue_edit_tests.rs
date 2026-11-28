//! Regression tests for issue #79: a pending steer or follow-up message can be
//! edited before pi delivers it, and can be pushed ahead of the rest of the
//! queue.
//!
//! pi's protocol has no per-message queue command — `queue_update` reports the
//! lanes as bare strings and `clear_queue` drops everything at once — so an
//! edit or a promotion is a rebuild: clear, then re-queue the survivors in
//! their lanes and order. These tests pin the wire sequence that rebuild
//! produces and the mirror the bar reads, because both are easy to get subtly
//! wrong (a dropped message, a lane swap, the stale `clear_queue` echo
//! resurrecting the old rows).
#![cfg(unix)]

use super::*;
use crate::theme::{Theme, ThemeId};
use orbit_rpc::PendingQueue;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::atomic::{AtomicU64, Ordering};

/// A pi stand-in that records every command line it receives, so a test can
/// assert on the exact sequence Orbit put on the wire.
struct LoggingPi {
    dir: PathBuf,
    bin: PathBuf,
    log: PathBuf,
}

impl LoggingPi {
    fn start(tag: &str) -> Self {
        static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "orbit-queue-{tag}-{}-{}",
            std::process::id(),
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create logging-pi dir");
        let bin = dir.join("logging-pi");
        let log = dir.join("commands.jsonl");
        let script = format!(
            "#!/bin/sh\nwhile IFS= read -r line; do\n  printf '%s\\n' \"$line\" >> '{log}'\ndone\n",
            log = log.display()
        );
        std::fs::write(&bin, script).expect("write logging pi");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod logging pi");
        Self { dir, bin, log }
    }

    /// The commands pi has read so far.
    fn commands(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect()
    }

    /// Block until pi has read `count` commands, then return them. Writes cross
    /// a pipe to a child process, so the first read cannot assume they landed.
    fn wait_for(&self, count: usize) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let commands = self.commands();
            if commands.len() >= count {
                return commands;
            }
            assert!(
                Instant::now() < deadline,
                "pi never received {count} commands: {commands:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Drop everything recorded so far, so a test asserts on its own action.
    fn clear(&self) {
        let _ = std::fs::remove_file(&self.log);
    }
}

impl Drop for LoggingPi {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn app_with_logging_pi(cx: &mut gpui::TestAppContext, tag: &str) -> (Entity<OrbitApp>, LoggingPi) {
    let fake = LoggingPi::start(tag);
    let app = cx.update(|cx| {
        cx.set_global(Theme::for_id(ThemeId::Orbit));
        cx.new(OrbitApp::new)
    });
    cx.update(|cx| {
        app.update(cx, |app, _| {
            let workspace = std::env::temp_dir();
            let client =
                PiClient::spawn_with_bin(fake.bin.to_str().expect("utf-8 path"), &workspace, None)
                    .expect("spawn logging pi");
            app.adopt_client(client);
        })
    });
    (app, fake)
}

fn queue(steering: &[&str], follow_up: &[&str]) -> QueueState {
    QueueState::seed(PendingQueue {
        steering: steering.iter().map(|s| (*s).to_owned()).collect(),
        follow_up: follow_up.iter().map(|s| (*s).to_owned()).collect(),
    })
}

fn acknowledge(
    app: &mut OrbitApp,
    fake: &LoggingPi,
    count: usize,
    steering: &[&str],
    follow_up: &[&str],
    cx: &mut Context<OrbitApp>,
) {
    let commands = fake.wait_for(count);
    let command = &commands[count - 1];
    let kind = command["type"].as_str().unwrap();
    let id = command["id"].as_str().unwrap();
    let snapshot = serde_json::json!({"steering": steering, "followUp": follow_up});
    if kind == "clear_queue" {
        app.queue.update(&serde_json::json!({"steering": [], "followUp": []}));
        app.queue.reply(kind, id, true, Some(&snapshot));
    } else {
        app.queue.update(&snapshot);
        app.queue.reply(kind, id, true, None);
    }
    app.pump_queue(cx);
}

fn steer(index: usize) -> QueuedMessage {
    QueuedMessage {
        lane: QueueLane::Steer,
        index,
    }
}

fn follow_up(index: usize) -> QueuedMessage {
    QueuedMessage {
        lane: QueueLane::FollowUp,
        index,
    }
}

fn wire_types(commands: &[Value]) -> Vec<String> {
    commands
        .iter()
        .filter_map(|command| command["type"].as_str().map(str::to_owned))
        .collect()
}

fn wire_message(command: &Value) -> &str {
    command["message"].as_str().unwrap_or("")
}

#[gpui::test]
fn an_image_only_paste_reaches_pi_in_each_send_lane(cx: &mut gpui::TestAppContext) {
    use base64::Engine as _;

    let (app, fake) = app_with_logging_pi(cx, "image-only");
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let expected_images = serde_json::json!([{
        "type": "image",
        "data": base64::engine::general_purpose::STANDARD.encode(&png),
        "mimeType": "image/png",
    }]);
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            let workspace = sessions::canonical_workspace_path(&fake.dir);
            app.current_workspace = Some(workspace.clone());
            app.workspaces.push(workspace);
            for (index, mode) in [SendMode::FollowUp, SendMode::FollowUp, SendMode::Steer]
                .into_iter()
                .enumerate()
            {
                // Paste and send before the heartbeat has drained the clipboard.
                app.input
                    .update(cx, |input, _| input.pasted_images.push(image.clone()));
                app.submit_as(String::new(), mode, cx);
                assert!(app.attachments.is_empty(), "send should consume the image");
                if index == 0 {
                    assert_eq!(app.transcript.user_turn_images(0).len(), 1);
                }
            }
            acknowledge(app, &fake, 2, &[], &[""], cx);
            acknowledge(app, &fake, 3, &[""], &[""], cx);
            assert_eq!(app.queue.texts(QueueLane::FollowUp), [""]);
            assert_eq!(app.queue.texts(QueueLane::Steer), [""]);
        });
    });
    let commands = fake.wait_for(3);
    assert_eq!(wire_types(&commands), ["prompt", "follow_up", "steer"]);
    for command in commands {
        assert_eq!(command["message"], "");
        assert_eq!(command["images"], expected_images);
    }
}

#[gpui::test]
fn quotes_reach_pi_in_each_send_lane(cx: &mut gpui::TestAppContext) {
    let (app, fake) = app_with_logging_pi(cx, "quotes");
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            let workspace = sessions::canonical_workspace_path(&fake.dir);
            app.current_workspace = Some(workspace.clone());
            app.workspaces.push(workspace);
            for mode in [SendMode::FollowUp, SendMode::FollowUp, SendMode::Steer] {
                app.attach_transcript_quote("first\n\nsecond".into(), cx);
                app.attach_transcript_quote("third".into(), cx);
                app.submit_as("explain this".into(), mode, cx);
                assert!(app.pasted_texts.is_empty());
            }
            let text = "explain this\n\n> first\n>\n> second\n\n> third";
            acknowledge(app, &fake, 2, &[], &[text], cx);
            acknowledge(app, &fake, 3, &[text], &[text], cx);
        });
    });
    let commands = fake.wait_for(3);
    assert_eq!(wire_types(&commands), ["prompt", "follow_up", "steer"]);
    for command in commands {
        assert_eq!(
            wire_message(&command),
            "explain this\n\n> first\n>\n> second\n\n> third"
        );
    }
}

/// Editing one queued message must leave the rest of the queue exactly as it
/// was: same lanes, same order, only the edited text changed.
#[gpui::test]
fn editing_a_queued_message_requeues_the_survivors_in_order(cx: &mut gpui::TestAppContext) {
    let (app, fake) = app_with_logging_pi(cx, "edit");
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.queue = queue(&["tighten the hero"], &["then add tests"]);
            fake.clear();

            app.begin_queue_edit(steer(0), window, cx);
            app.queue_edit
                .as_ref()
                .expect("the field opened")
                .input
                .update(cx, |input, cx| input.set_text("tighten the hero copy", cx));
            app.commit_queue_edit(window, cx);

            acknowledge(app, &fake, 1, &["tighten the hero"], &["then add tests"], cx);
            acknowledge(app, &fake, 2, &["tighten the hero copy"], &[], cx);
            acknowledge(app, &fake, 3, &["tighten the hero copy"], &["then add tests"], cx);
            assert_eq!(app.queue.texts(QueueLane::Steer), ["tighten the hero copy"]);
            assert_eq!(app.queue.texts(QueueLane::FollowUp), ["then add tests"]);
            assert!(app.queue_edit.is_none(), "the field closes on save");
        });
    });

    let commands = fake.wait_for(3);
    assert_eq!(
        wire_types(&commands),
        vec!["clear_queue", "steer", "follow_up"],
        "the rebuild clears once, then re-queues each lane"
    );
    assert_eq!(wire_message(&commands[1]), "tighten the hero copy");
    assert_eq!(wire_message(&commands[2]), "then add tests");
}

#[gpui::test]
fn clear_racing_queue_delivery_recovers_the_edit_as_a_draft(cx: &mut gpui::TestAppContext) {
    for (tag, update, remaining, expected) in [
        (
            "other-delivered",
            Some("original"),
            "original",
            "revised\n\ncurrent draft",
        ),
        (
            "edited-delivered",
            Some("other"),
            "other",
            "other\n\nrevised\n\ncurrent draft",
        ),
        (
            "reply-only",
            None,
            "original",
            "other\n\nrevised\n\ncurrent draft",
        ),
    ] {
        let (app, fake) = app_with_logging_pi(cx, tag);
        let window_cx = cx.add_empty_window();
        window_cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.queue = queue(&["other", "original"], &[]);
                let images = &mut app.queue.active.lane_mut(QueueLane::Steer)[1].images;
                *images = Arc::new(vec![Attachment {
                    name: "queued.png".into(),
                    mime: "image/png".into(),
                    data: "AQ==".into(),
                    preview: None,
                    original_len: 1,
                    stored_len: 1,
                    compressed: false,
                }]);
                fake.clear();
                app.input
                    .update(cx, |input, cx| input.set_text("current draft", cx));
                app.begin_queue_edit(steer(1), window, cx);
                app.queue_edit
                    .as_ref()
                    .expect("the field opened")
                    .input
                    .update(cx, |input, cx| input.set_text("revised", cx));
                app.commit_queue_edit(window, cx);
                assert!(app.queue_edit.is_none());

                // Pi delivers one row after Save, then confirms clearing only
                // the remaining row. The old rebuild is no longer safe.
                assert_eq!(wire_types(&fake.wait_for(1)), ["clear_queue"]);
                if let Some(queued) = update {
                    app.queue.update(&serde_json::json!({
                        "steering": [queued], "followUp": [],
                    }));
                }
                acknowledge(app, &fake, 1, &[remaining], &[], cx);

                assert_eq!(app.input.read(cx).text(), expected);
                assert_eq!(app.attachments.len(), 1);
                assert_eq!(app.attachments[0].data, "AQ==");
                assert!(app.queue.is_empty());
                assert!(!app.queue.working(), "the stale rebuild must not replay");
            });
        });
        assert_eq!(wire_types(&fake.commands()), ["clear_queue"]);
    }
}

/// Issue #100, queue bar: Enter is how an IME confirms a candidate, and Sogou
/// keeps that session open after the pinyin buffer is emptied. Saving here
/// would store the draft with the preedit in it (or, for an empty one, close
/// the field on the keystroke the IME owns).
#[gpui::test]
fn enter_during_an_ime_composition_does_not_save_the_queue_edit(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler as _;

    let (app, fake) = app_with_logging_pi(cx, "ime-edit");
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.queue = queue(&["tighten the hero"], &[]);
            fake.clear();
            app.begin_queue_edit(steer(0), window, cx);
            let input = app
                .queue_edit
                .as_ref()
                .expect("the field opened")
                .input
                .clone();

            // "nihao", then Backspace down to an empty pinyin buffer: the
            // candidate window is still up, the preedit is not.
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
                input.replace_and_mark_text_in_range(None, "", None, window, cx);
            });
            assert!(input.read(cx).is_composing());

            app.commit_queue_edit(window, cx);

            assert!(
                app.queue_edit.is_some(),
                "the composition keeps the field open"
            );
            assert_eq!(
                app.queue.texts(QueueLane::Steer),
                ["tighten the hero"],
                "nothing saved"
            );
        });
    });
    assert!(
        fake.commands().is_empty(),
        "the queue was not rebuilt for a half-composed draft"
    );
}

/// "Send now" on a follow-up moves it into the steering lane at the front:
/// steering is delivered before the next model call, which is the earliest
/// point short of aborting the run.
#[gpui::test]
fn send_now_promotes_a_follow_up_into_the_steer_lane(cx: &mut gpui::TestAppContext) {
    let (app, fake) = app_with_logging_pi(cx, "promote");
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.queue = queue(&["keep going"], &["first", "send me first"]);
            fake.clear();

            app.send_queued_now(follow_up(1), cx);

            acknowledge(app, &fake, 1, &["keep going"], &["first", "send me first"], cx);
            acknowledge(app, &fake, 2, &["send me first"], &[], cx);
            acknowledge(app, &fake, 3, &["send me first", "keep going"], &[], cx);
            acknowledge(app, &fake, 4, &["send me first", "keep going"], &["first"], cx);
            assert_eq!(app.queue.texts(QueueLane::Steer), ["send me first", "keep going"]);
            assert_eq!(app.queue.texts(QueueLane::FollowUp), ["first"]);
        });
    });

    let commands = fake.wait_for(4);
    assert_eq!(
        wire_types(&commands),
        vec!["clear_queue", "steer", "steer", "follow_up"]
    );
    assert_eq!(wire_message(&commands[1]), "send me first");
    assert_eq!(wire_message(&commands[2]), "keep going");
    assert_eq!(wire_message(&commands[3]), "first");
}

/// The message pi delivers next has nowhere to move, so the action must not
/// rebuild the whole queue to say so.
#[gpui::test]
fn send_now_is_a_no_op_for_the_message_pi_delivers_next(cx: &mut gpui::TestAppContext) {
    let (app, fake) = app_with_logging_pi(cx, "noop");
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.queue = queue(&["already first"], &["later"]);
            fake.clear();

            app.send_queued_now(steer(0), cx);

            assert_eq!(app.queue.texts(QueueLane::Steer), ["already first"]);
            assert_eq!(app.queue.texts(QueueLane::FollowUp), ["later"]);
            assert!(!app.queue.working(), "nothing was sent");
        });
    });

    // Give the writer thread a beat, then prove it stayed quiet.
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        fake.commands().is_empty(),
        "a promotion with nowhere to go must not touch pi's queue"
    );
}

/// A blank draft is not a message: the field stays open instead of dropping
/// the queued text behind the user's back.
#[gpui::test]
fn an_empty_draft_keeps_the_field_open(cx: &mut gpui::TestAppContext) {
    let (app, fake) = app_with_logging_pi(cx, "blank");
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.queue = queue(&[], &["do not lose me"]);
            fake.clear();

            app.begin_queue_edit(follow_up(0), window, cx);
            app.queue_edit
                .as_ref()
                .expect("the field opened")
                .input
                .update(cx, |input, cx| input.set_text("   ", cx));
            app.commit_queue_edit(window, cx);

            assert!(app.queue_edit.is_some(), "the field stays open");
            assert_eq!(app.queue.texts(QueueLane::FollowUp), ["do not lose me"]);
        });
    });

    std::thread::sleep(Duration::from_millis(50));
    assert!(
        fake.commands().is_empty(),
        "an empty draft must not rebuild the queue"
    );
}

/// pi's `clear_queue` reply carries the list from *before* the rebuild. Applying
/// it would blink the old rows back in (and, worse, leave the mirror wrong
/// until the next `queue_update`).
#[gpui::test]
fn the_clear_queue_echo_does_not_resurrect_the_replaced_queue(cx: &mut gpui::TestAppContext) {
    let (app, fake) = app_with_logging_pi(cx, "echo");
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.queue = queue(&[], &["old text"]);
            app.send_queued_now(follow_up(0), cx);
            assert_eq!(app.queue.texts(QueueLane::FollowUp), ["old text"]);
            acknowledge(app, &fake, 1, &[], &["old text"], cx);
            assert!(app.queue.is_empty(), "the removed rows are gone");
            acknowledge(app, &fake, 2, &["old text"], &[], cx);
            assert_eq!(app.queue.texts(QueueLane::Steer), ["old text"]);
            assert!(app.queue.active.follow_up.is_empty());
        });
    });
}

/// Stopping returns a queued quotation to the composer without replacing the
/// draft the user started writing while it waited.
#[gpui::test]
fn stopping_restores_queued_quotes_alongside_the_current_draft(cx: &mut gpui::TestAppContext) {
    let (app, fake) = app_with_logging_pi(cx, "stop-quote");
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.input
                .update(cx, |input, cx| input.set_text("new draft", cx));
            app.attach_transcript_quote("new quote".into(), cx);
            app.queue = queue(&[], &["queued\n\n> old quote"]);
            app.request_abort(cx);
            acknowledge(app, &fake, 1, &[], &["queued\n\n> old quote"], cx);

            assert_eq!(
                app.input.read(cx).text(),
                "queued\n\n> old quote\n\nnew draft"
            );
            assert_eq!(app.pasted_texts.len(), 1);
            assert_eq!(app.pasted_texts[0].content, "new quote");
        });
    });
}

/// A queued message can be delivered while its editor is open. The field then
/// belongs to no queued message and must close — otherwise Save would rewrite
/// whatever now sits at that index.
#[gpui::test]
fn a_delivered_message_closes_its_editor(cx: &mut gpui::TestAppContext) {
    let (app, _fake) = app_with_logging_pi(cx, "delivered");
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.queue = queue(&[], &["shipped", "still queued"]);
            app.begin_queue_edit(follow_up(0), window, cx);

            // pi delivered the first follow-up: only the survivor remains.
            app.queue.update(&serde_json::json!({"steering": [], "followUp": ["still queued"]}));
            app.pump_queue(cx);

            assert!(
                app.queue_edit.is_none(),
                "the field closed with the message it was editing"
            );
        });
    });
}

/// The message keeps its text across a `queue_update`, so the editor follows it
/// to the new position instead of closing or saving onto its neighbour.
#[gpui::test]
fn a_shifted_message_reanchors_instead_of_closing(cx: &mut gpui::TestAppContext) {
    let (app, _fake) = app_with_logging_pi(cx, "shifted");
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.queue = queue(&[], &["ahead", "still queued"]);
            app.begin_queue_edit(follow_up(1), window, cx);

            // Pi delivered the first message while the second was being edited.
            app.queue.update(&serde_json::json!({"steering": [], "followUp": ["still queued"]}));
            app.reanchor_queue_edit(cx);

            let edit = app.queue_edit.as_ref().expect("the field is still open");
            assert_eq!(edit.target.lane, QueueLane::FollowUp);
            assert_eq!(edit.target.index, 0);
        });
    });
}
