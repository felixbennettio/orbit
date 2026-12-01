use super::composer_ops::CompletionIntent;
use super::mcp_ui::QuotaPopupTab;
use super::*;
use crate::ui::button::{Button, ButtonVariant};
use crate::context_meter::context_ring;
use crate::quota::{canonical_provider, is_five_hour_window, note_should_render, QuotaHeadline};
use crate::theme::tokens::{
    panel, popover, ButtonSize, DynamicSpacing, IconSize, Radius, StyledExt, TextSize,
};
use crate::ui::button::IconButton;
use crate::ui::button::{ButtonGroup, SegmentFill};
use crate::ui::feedback::{progress_bar, ProgressSize, ProgressTrack};
use crate::ui::popover::PopoverExt;
use crate::ui::popover::{dropdown_below, DropdownAlign};
use crate::ui::prelude::*;
use crate::ui::style::surface::SurfaceExt;
use gpui::{Div, Stateful};

/// A workspace-relative `/`-separated path for the Files toolbar. Falls back
/// to the absolute path when the file lies outside the workspace.
fn relative_display(root: &std::path::Path, path: &std::path::Path) -> String {
    path.strip_prefix(root)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.to_string_lossy().to_string())
}

/// The path mention one attached file folds into a prompt. Workspace-relative
/// when the file lives inside the workspace (short, and portable between
/// machines), absolute otherwise. Whitespace makes it a code span rather than
/// an `@` token, which would end at the first space and split the path.
fn attached_file_mention(file: &AttachedFile, cwd: Option<&Path>) -> String {
    let shown = match cwd {
        Some(cwd) => relative_display(cwd, &file.path),
        None => file.path.to_string_lossy().replace('\\', "/"),
    };
    if shown.chars().any(char::is_whitespace) {
        format!("`{shown}`")
    } else {
        format!("@{shown}")
    }
}

/// The path on one line of a folded file block, or `None` when the line is not
/// a file mention. `@path` is the mention the composer types; a backticked path
/// is how [`attached_file_mention`] writes one that contains whitespace.
fn attached_file_path(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix('@') {
        return (!rest.is_empty() && !rest.chars().any(char::is_whitespace)).then_some(rest);
    }
    let inner = line.strip_prefix('`')?.strip_suffix('`')?;
    // A backticked span is a path only when it reads like one — `` `npm test` ``
    // is prose the person typed, not an attachment.
    let path_like = inner.contains('/') || inner.contains('.');
    (!inner.is_empty() && path_like).then_some(inner)
}

/// Minimum time a manual quota refresh keeps its spinner turning, so a reply
/// that lands in a few milliseconds still reads as a deliberate refresh rather
/// than a one-frame flicker.
const QUOTA_REFRESH_MIN_SPIN: Duration = Duration::from_millis(450);

/// Ceiling for a `quota.list` reply. Past it the spinner self-clears, so a
/// bridge-only pi (no `quota.list`) can never leave the button stuck spinning.
const QUOTA_REFRESH_TIMEOUT: Duration = Duration::from_millis(4000);

/// Top-bar provider-quota popover width: room for a provider name, its plan
/// badge, and a window row.
const QUOTA_POPOVER_W: f32 = 320.;
/// Largest total height of the quota popover before its card list scrolls.
const QUOTA_POPOVER_MAX_H: f32 = 460.;

/// How much a hidden provider card is dimmed inside the popover's "Hidden"
/// group: present and readable, but visibly out of the active list.
const HIDDEN_CARD_DIM: f32 = 0.6;
/// The session-details dock's card width, and the horizontal room its card
/// gutters take: [`panel::gutter`] beside the chat column and again at the
/// window's right edge (6px each at the default density), like the Explorer.
pub(super) const SESSION_DETAILS_W: f32 = 320.;
pub(super) const SESSION_DETAILS_GUTTER: f32 = 12.;
/// The details card's header row, matching the Explorer's header height.
const SESSION_DETAILS_HEADER_H: f32 = 40.;
/// One inspector row in the details panel (a minimum: rows grow with the UI
/// font instead of clipping).
const SESSION_DETAILS_ROW_H: f32 = 28.;
/// A figure row in the Activity and Usage groups: denser than an inspector
/// row, since it carries one line of text and no glyph.
const SESSION_DETAILS_STAT_H: f32 = 24.;

impl OrbitApp {
    /// True while a run is in flight: the busy flag, a streaming transcript, or
    /// a prompt that is still waiting on its first step.
    pub(super) fn is_running(&self) -> bool {
        self.busy || self.transcript.is_streaming() || self.transcript.is_awaiting_reply()
    }

    /// Whether the active model offers a thinking level to pick. pi answers
    /// `["off"]` for a model without reasoning, and the list is empty until
    /// `get_available_thinking_levels` replies, so neither case has a choice to
    /// offer — one rule, read by the composer chip and the command palette
    /// alike, so the chip and its shortcut can never disagree about whether the
    /// picker has options.
    pub(super) fn can_choose_thinking(&self) -> bool {
        self.available_thinking_levels.len() > 1
    }

    /// Whether New Task can reuse the active process in place with
    /// `new_session`: only when no turn is in flight and the process is
    /// alive. A run in flight must be parked so `new_session` cannot abort
    /// it; a dead process must be replaced by a fresh spawn instead of
    /// sending the command into a stdin nobody reads (issue #30).
    pub(super) fn can_reuse_session(&self) -> bool {
        !self.is_running()
            && !self.account_clone_pending
            && self.runtime_is_live()
            && self.remote.is_none()
            && self.provider_accounts.uses_defaults()
    }

    pub(super) fn submit(&mut self, text: String, cx: &mut Context<Self>) {
        self.submit_as(text, theme::get(cx).ui.composer_send_mode, cx);
    }

    /// Keyboard path for explicit steering, independent of the Enter preference.
    pub(super) fn on_steer(
        &mut self,
        _: &crate::SteerRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_composer_as(SendMode::Steer, window, cx);
    }

    pub(super) fn on_send_alternate(
        &mut self,
        _: &crate::SendAlternate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_composer_as(theme::get(cx).ui.composer_send_mode.opposite(), window, cx);
    }

    fn submit_composer_as(&mut self, mode: SendMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.approval.is_some() || self.stop_recovery.is_some() || self.stop_reattach.is_some() {
            return;
        }
        // Enter can be the key that confirms an IME candidate; never submit a
        // composition in flight (the platform routes it to the IME first, but
        // other backends may dispatch the action anyway).
        {
            let input = self.input.read(cx);
            if input.is_composing() || !input.focus_handle(cx).is_focused(window) {
                return;
            }
        }
        if self.commit_autocomplete_if_open(CompletionIntent::Send, cx) {
            return;
        }
        let text = self.input.read(cx).text();
        self.submit_as(text, mode, cx);
    }

    /// Fold text attachments into the prompt after the typed text. Quotes
    /// keep their own block and preserve whitespace within each line.
    pub(super) fn fold_pasted_texts(text: &str, pasted: &[PastedText]) -> String {
        if pasted.is_empty() {
            return text.to_string();
        }
        let mut folded = text.to_string();
        for block in pasted {
            if !folded.is_empty() {
                folded.push_str("\n\n");
            }
            if block.quoted {
                for (ix, line) in block.content.lines().enumerate() {
                    if ix > 0 {
                        folded.push('\n');
                    }
                    folded.push('>');
                    if !line.is_empty() {
                        folded.push(' ');
                        folded.push_str(line);
                    }
                }
            } else {
                folded.push_str(&block.content);
            }
        }
        folded
    }

    /// Fold queued file attachments into the prompt text. pi's `prompt`
    /// payload carries images only, so a file rides as a path the agent opens
    /// with its own tools. Each one gets its own line — an `@` token ends at
    /// the first space, so a path with whitespace is backticked as a code span
    /// instead of being cut in half.
    pub(super) fn fold_attached_files(
        text: &str,
        files: &[AttachedFile],
        cwd: Option<&Path>,
    ) -> String {
        if files.is_empty() {
            return text.to_string();
        }
        let mentions = files
            .iter()
            .map(|file| attached_file_mention(file, cwd))
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            // A file on its own is the whole prompt — no leading blank block.
            mentions
        } else {
            format!("{text}\n\n{mentions}")
        }
    }

    /// Split a sent user message back into the prose the person typed and the
    /// file mentions [`Self::fold_attached_files`] appended. The contract is
    /// the fold's own shape — a blank line, then one `@path` (or backticked
    /// path) per line — so a message that merely mentions a file mid-sentence
    /// is left exactly as typed. `None` when the tail is not that block.
    pub(crate) fn split_attached_files(text: &str) -> Option<(&str, Vec<&str>)> {
        let (body, tail) = match text.rsplit_once("\n\n") {
            Some(parts) => parts,
            // A file-only message is the whole block.
            None => ("", text),
        };
        let mut paths = Vec::new();
        for line in tail.lines() {
            paths.push(attached_file_path(line)?);
        }
        if paths.is_empty() {
            None
        } else {
            Some((body, paths))
        }
    }

    /// The image payload pi expects on `prompt` / `follow_up` / `steer`.
    pub(super) fn prompt_images(attachments: &[Attachment]) -> Option<Vec<Value>> {
        if attachments.is_empty() {
            None
        } else {
            Some(
                attachments
                    .iter()
                    .map(|a| a.to_prompt_image())
                    .collect::<Vec<_>>(),
            )
        }
    }

    pub(super) fn submit_as(&mut self, text: String, mode: SendMode, cx: &mut Context<Self>) {
        // Hold the entire draft while pi is waiting for approval.
        if self.approval.is_some() || self.stop_recovery.is_some() || self.stop_reattach.is_some()
            || self.rewind_transition_pending(cx) || self.is_stopping() {
            return;
        }
        if !self.queue.can_submit() {
            self.toast_warning(tr!("view.queue_reconciling"));
            cx.notify();
            return;
        }
        // A manual send supersedes a regenerate still waiting for its branch
        // reload; otherwise the queued prompt would follow this one.
        self.pending_regenerate = None;
        // Collect any paste that raced the submit tick, then fold the long
        // pastes back in: a pill is only a compact way to *hold* text.
        self.drain_pasted_files(cx);
        self.drain_pasted_images(cx);
        self.drain_pasted_texts(cx);
        let text = Self::fold_pasted_texts(text.trim(), &self.pasted_texts);
        // Files are folded as `@path` mentions, so a message may be nothing
        // but attachments.
        // A tray filled before the session went remote (a parked draft) is
        // held back the same way `push_file` refuses new files.
        if self.refuse_files_for_remote(self.files.len()) {
            cx.notify();
            return;
        }
        let files = std::mem::take(&mut self.files);
        let text = Self::fold_attached_files(&text, &files, self.current_workspace.as_deref());
        if text.trim().is_empty() && self.attachments.is_empty() {
            // Files contribute mentions above, while images can be sent
            // without text. Preserve the tray when there is no payload.
            self.files = files;
            return;
        }
        // pi's `follow_up`, `steer`, and `prompt` all carry images, so
        // attachments ride whatever we send.
        let attachments = std::mem::take(&mut self.attachments);
        let pasted_texts = std::mem::take(&mut self.pasted_texts);
        // While the agent is running, steer redirects the live turn and
        // follow-up waits for it to settle. pi emits the user message into the
        // transcript when it is actually delivered; until then the queue bar
        // above the composer mirrors it.
        if self.is_running() {
            let lane = match mode {
                SendMode::Steer => QueueLane::Steer,
                SendMode::FollowUp => QueueLane::FollowUp,
            };
            self.composer_is_new_task = false;
            self.prompt_history.borrow_mut().record(&text);
            self.input.update(cx, |input, cx| input.clear(cx));
            self.queue.stage(lane, text, attachments);
            self.pump_queue(cx);
            cx.notify();
            return;
        }
        let (body, label) = mode.command(false, text.clone(), Self::prompt_images(&attachments));
        let Some(id) = self.send_tracked(body, label) else {
            // Keep the prompt and attachments so nothing is lost.
            self.attachments = attachments;
            self.files = files;
            self.pasted_texts = pasted_texts;
            cx.notify();
            return;
        };
        // A sent task is now a session, even if pi has yet to report its file.
        self.composer_is_new_task = false;
        // Sent, so the prompt joins the ↑/↓ recall log.
        self.prompt_history.borrow_mut().record(&text);
        // Not running: a normal prompt starts a new turn. Sending it commits
        // the user to a folder, so make sure it is in Orbit's own sidebar
        // list — the launch-cwd path never picked one explicitly.
        if let Some(cwd) = self
            .current_workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
        {
            self.add_workspace(cwd, cx);
        }
        let opened = self.begin_turn(cx);
        // The composer's own prompt is the only one whose `handled` answer may
        // tear down the working row (see `prompt_in_flight`).
        self.prompt_in_flight = Some(id.clone());
        self.execution.prompt_id = Some(id);
        // The turn is in flight from here, not from pi's `agent_start`: the
        // composer flips to Stop, the heartbeat polls at 60 Hz, and every
        // `is_running()` gate agrees, so a slow provider (or a pi that is still
        // booting) can never look like a dropped keystroke. `agent_start`
        // re-sets the same flag, and every settle path clears it.
        self.busy = true;
        self.execution.start();
        // Same for the transcript: the live "Working for…" row goes up now,
        // with its clock running from the send.
        self.transcript.expect_reply();
        // The empty page becomes a session on this frame: arm the composer's
        // settle so it docks into the session layout instead of jumping. Only a
        // page that was empty animates — a follow-up in an open session has
        // nowhere to travel, and a session resumed from the sidebar was never on
        // the new-task page at all.
        if self.transcript.is_empty() {
            self.new_task_settle_gen = self.new_task_settle_gen.wrapping_add(1);
            self.new_task_settle_at = None;
            self.new_task_settle_pending = true;
        }
        // Show the prompt immediately — pi does not echo it back in RPC mode.
        // The decoded previews ride along so the chat window shows what was
        // attached (pi echoes/snapshots carry image blocks for reloads).
        let appended = self.transcript.append_user_message(
            &text,
            attachments
                .iter()
                .filter_map(|a| a.preview.clone())
                .collect(),
        );
        // The same prompt after an aborted turn is deduped onto the existing
        // user row. Drop the turn we just opened so a reload does not invent
        // an extra number for a row that was never stored.
        if opened && !appended {
            self.turns.cancel_begin();
            // The deduplicated prompt still starts a run on the existing turn.
            self.turns.open = true;
            self.push_turn_records(cx);
        }
        self.input.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    /// Dispatch an out-of-band continuation prompt directly over RPC while
    /// keeping the composer's unsent text, files, and images untouched.
    pub(super) fn send_direct_prompt(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if self.approval.is_some()
            || self.stop_recovery.is_some()
            || self.stop_reattach.is_some()
            || self.rewind_transition_pending(cx)
            || self.is_running()
            || self.is_stopping()
            || self.queue.has_pending_work()
            || !self.queue.can_submit()
        {
            return false;
        }
        let text = text.trim().to_string();
        if text.is_empty() {
            return false;
        }
        self.pending_regenerate = None;
        let Some(id) = self.send_tracked(
            CommandBody::Prompt {
                message: text.clone(),
                images: None,
                streaming_behavior: None,
            },
            "prompt",
        ) else {
            return false;
        };
        self.composer_is_new_task = false;
        if let Some(cwd) = self
            .current_workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
        {
            self.add_workspace(cwd, cx);
        }
        let opened = self.begin_turn(cx);
        self.prompt_in_flight = Some(id.clone());
        self.execution.prompt_id = Some(id);
        self.busy = true;
        self.execution.start();
        self.transcript.expect_reply();
        if self.transcript.is_empty() {
            self.new_task_settle_gen = self.new_task_settle_gen.wrapping_add(1);
            self.new_task_settle_at = None;
            self.new_task_settle_pending = true;
        }
        let appended = self.transcript.append_user_message(&text, Vec::new());
        if opened && !appended {
            self.turns.cancel_begin();
            self.turns.open = true;
            self.push_turn_records(cx);
        }
        cx.notify();
        true
    }

    /// Start a new user turn. Last Turn numbers the turn here, before the
    /// user message is appended, and does not wait on a session id or a Git
    /// checkpoint. The checkpoint spawn is skipped when there is nothing to
    /// write it against.
    pub(super) fn begin_turn(&mut self, cx: &mut Context<Self>) -> bool {
        let index = self.transcript.message_count();
        if !self.turns.begin(index) {
            return false;
        }
        self.push_turn_records(cx);
        let Some(session) = self.session_id.clone() else {
            return true;
        };
        let turn = self.turns.count;
        let cwd = self
            .current_workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        cx.spawn(async move |_this, cx| {
            let _ = cx
                .background_executor()
                .spawn(async move { checkpoint::capture_turn_start(&cwd, &session, turn) })
                .await;
        })
        .detach();
        true
    }

    /// A run settled. Last Turn and the transcript's changed-files card update
    /// on this call — the card first from the turn's `edit` / `write` calls,
    /// then from the turn's checkpoint range once that read lands. A missing
    /// repo or a failed capture does not hide the calls themselves.
    pub(super) fn finish_turn(&mut self, cx: &mut Context<Self>) {
        let turn = self.turns.open.then_some(self.turns.latest).flatten();
        self.turns.finish();
        self.push_turn_records(cx);
        // Last Turn already reloaded from the records just pushed. Git
        // sources still need a worktree refresh.
        self.sidepane
            .update(cx, |pane, cx| pane.mark_git_review_stale(cx));
        self.git_panel
            .update(cx, |panel, cx| panel.mark_review_stale(cx));
        // Only a turn that was actually open settles here; a rejected prompt
        // reuses the clock without a run behind it.
        if let Some(turn) = turn.filter(|_| self.session_id.is_some()) {
            self.spawn_turn_worktree_read(turn, true, cx);
        }
    }

    /// Read the turn's checkpoint range off the UI thread and hand the result
    /// to the two surfaces that describe that turn: the transcript's
    /// changed-files card and Last Turn's worktree extras.
    ///
    /// `capture` writes the end checkpoint at settle. A later read is only
    /// permitted for a turn opened by this process: rebuilt historical turn
    /// numbers cannot safely identify persisted checkpoint refs. A missing
    /// repository or refs leave both surfaces on recorded calls.
    pub(super) fn spawn_turn_worktree_read(
        &mut self,
        turn: usize,
        capture: bool,
        cx: &mut Context<Self>,
    ) {
        // Reconstructed turn ordinals can coincide with unrelated Git refs.
        if !self.turns.live.contains(&turn) {
            return;
        }
        let Some(session) = self.session_id.clone() else {
            return;
        };
        let Some(start) = self.turns.start_of(turn) else {
            return;
        };
        let cwd = self
            .current_workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        // Paths the turn's calls named, normalized the way Review shows them.
        // Everything the worktree changed outside this list is Last Turn's
        // extras; the card lists the whole range.
        let recorded = self
            .turn_records()
            .calls_for(turn)
            .iter()
            .filter_map(|call| {
                crate::turn_review::normalize_review_path(
                    &call.path,
                    self.current_workspace.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        let generation = self
            .sidepane
            .update(cx, |pane, cx| pane.begin_turn_checkpoint(turn, cx));
        cx.spawn(async move |this, cx| {
            let key = session.clone();
            let capture_cwd = cwd.clone();
            let read = cx
                .background_executor()
                .spawn(async move {
                    if capture {
                        checkpoint::capture_turn(&capture_cwd, &key, turn).ok()?;
                    }
                    let diff = git_ops::collect_review_diff(
                        &capture_cwd,
                        crate::review::Source::LastTurn { turn_count: turn },
                        Some(&key),
                    )
                    .ok()?;
                    let card = git_ops::turn_files_from_numstat(
                        crate::review::Source::LastTurn { turn_count: turn },
                        &diff.numstat,
                        &recorded,
                    );
                    let extras = git_ops::outside_call_paths(&card, &recorded);
                    Some((extras, card, diff))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if !app
                    .sidepane
                    .read(cx)
                    .is_turn_checkpoint_pending(turn, generation)
                {
                    return;
                }
                if app.session_id.as_deref() != Some(session.as_str())
                    || app
                        .current_workspace
                        .as_ref()
                        .is_some_and(|current| current != &cwd)
                    || app.turns.start_of(turn) != Some(start)
                    || (app.turns.open && app.turns.latest == Some(turn))
                {
                    app.sidepane.update(cx, |pane, cx| {
                        pane.finish_turn_checkpoint(turn, generation, cx);
                    });
                    return;
                }
                if let Some((extras, card, diff)) = read {
                    app.transcript.set_review_card_worktree_files(start, card);
                    let ranges = app.turns.ranges(app.transcript.message_count());
                    app.transcript.set_review_ranges(&ranges);
                    app.sidepane.update(cx, |pane, cx| {
                        pane.set_turn_checkpoint(turn, extras, diff, cx);
                    });
                }
                app.sidepane.update(cx, |pane, cx| {
                    pane.finish_turn_checkpoint(turn, generation, cx);
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Forget the active session's turn clock and clear Last Turn's records.
    pub(super) fn reset_turns(&mut self, cx: &mut Context<Self>) {
        self.turns = crate::turn_review::TurnClock::default();
        self.reset_turn_surfaces();
        self.push_turn_records(cx);
    }

    /// Close the surfaces that point into the transcript's rows. The turn
    /// clock is left alone: see the `switch_session` reply, where the session
    /// is already on screen.
    pub(super) fn reset_turn_surfaces(&mut self) {
        // The find hits belong to the previous session's transcript.
        self.transcript_search = None;
        // Fork points belong to the previous session's entries, and a picker
        // left over it would fork whatever session replaced it.
        self.rewind_picker = None;
        self.rewind_fetching = false;
        self.rewind_fetch_id = None;
        self.rewind_preselect = None;
        self.rewind_intent = ForkIntent::Edit;
        self.pending_regenerate = None;
        self.rewind_prompt_images.clear();
    }

    /// Push each turn's `edit` / `write` calls, and the latest turn number,
    /// to the docked Review pane. Records stay off the Git page; it only
    /// receives the turn number so its stored context does not go stale.
    pub(super) fn push_turn_records(&mut self, cx: &mut Context<Self>) {
        let len = self.transcript.message_count();
        let ranges = self.turns.ranges(len);
        let start = ranges.last().map(|&(_, start, _)| start);
        self.transcript.set_review_card_scope(
            start,
            self.current_workspace.as_deref(),
            self.turns.open,
        );
        self.transcript.set_review_ranges(&ranges);
        let records = self.turn_records();
        let session = self.session_id.clone();
        let latest = self.turns.latest;
        let running = self.turns.open;
        self.sidepane.update(cx, |pane, cx| {
            pane.set_turn_context(session.clone(), latest, cx);
            pane.set_turn_records(records, cx);
            pane.set_turn_running(running, cx);
        });
        let git_workspace = self.local_git_workspace();
        self.git_panel.update(cx, |panel, cx| {
            panel.set_workspace(git_workspace, cx);
            panel.set_review_turn_context(session, latest, cx);
        });
    }

    pub(super) fn turn_records(&self) -> crate::turn_review::TurnRecords {
        let len = self.transcript.message_count();
        let turns = self
            .turns
            .ranges(len)
            .into_iter()
            .map(|(turn, start, end)| (turn, self.transcript.recorded_calls(start, end)))
            .collect();
        crate::turn_review::TurnRecords { turns }
    }

    pub(super) fn rebuild_turn_clock(&mut self) {
        let indices = self.transcript.user_message_indices();
        self.turns.rebuild(&indices);
    }

    /// Forget the queued-message mirror — the queue belongs to the previous
    /// session/process. The next `queue_update`/`get_state` re-establishes it.
    pub(super) fn reset_queue(&mut self) {
        self.queue = QueueState::default();
        self.close_queue_edit();
    }

    pub(super) fn close_queue_edit(&mut self) {
        if let Some(edit) = self.queue_edit.take() {
            self.queue_edit_return_focus = Some(edit.focus);
        }
    }

    pub(super) fn queued_message(&self, target: QueuedMessage) -> Option<&QueueEntry> {
        self.queue.active.lane(target.lane).get(target.index)
    }

    fn replace_queue(&mut self, desired: queue::QueueRows, cx: &mut Context<Self>) {
        self.queue.clear(QueueClear::Replace {
            original: self.queue.active.clone(),
            desired,
        });
        self.pump_queue(cx);
    }

    pub(super) fn pump_queue(&mut self, cx: &mut Context<Self>) {
        let mut queue = std::mem::take(&mut self.queue);
        queue.pump(|body, label| self.send_tracked(body, label));
        self.queue = queue;
        self.reanchor_queue_edit(cx);
        self.recover_queue_drafts(cx);
    }

    pub(super) fn recover_queue_drafts(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.queue.warning) {
            self.set_error_from("queue", tr!("view.queue_recovery_error"));
            cx.notify();
        }
        let recovered = self.queue.take_recovery();
        if !recovered.text.is_empty() {
            self.restore_queued_text(recovered.text, cx);
        }
        if !recovered.attachments.is_empty() {
            // Recovery can exceed the normal attachment tray limit.
            self.attachments.splice(..0, recovered.attachments);
            cx.notify();
        }
    }

    pub(super) fn stash_interrupted_queue(&mut self, path: Option<PathBuf>, mut queue: QueueState) {
        queue.interrupted();
        let mut recovered = queue.take_recovery();
        if !recovered.is_empty() {
            let draft = match path {
                Some(path) => self.drafts.entry(path).or_default(),
                None => self.new_task_draft.get_or_insert_with(ComposerDraft::default),
            };
            if !recovered.text.is_empty() {
                if !draft.text.is_empty() {
                    recovered.text.push_str("\n\n");
                    recovered.text.push_str(&draft.text);
                }
                draft.text = recovered.text;
            }
            draft.attachments.splice(..0, recovered.attachments);
            queue.warning = true;
        }
        if queue.warning {
            self.toast_warning(tr!("view.queue_recovery_error"));
        }
    }

    /// Open the queue bar's inline editor on one queued message (issue #79).
    pub(super) fn begin_queue_edit(
        &mut self,
        target: QueuedMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.queue.can_rebuild() || self.is_stopping() || self.queue_edit.is_some() {
            return;
        }
        let Some(entry) = self.queued_message(target) else {
            return;
        };
        let text = entry.text.clone();
        let entry_id = entry.id;
        let input = cx.new(|cx| {
            ComposerInput::new(cx)
                .with_element_id("queue-edit-input")
                .with_placeholder_key("view.queue_edit_placeholder")
                .with_key_context("Composer QueueEdit")
                .with_max_lines(3)
                .with_text(text.clone())
        });
        // The Save control reads the draft, so it repaints with every edit.
        let sub = cx.observe(&input, |_, _, cx| cx.notify());
        self.queue_edit = Some(QueueEdit {
            target,
            entry_id,
            focus: input.read(cx).focus_handle(cx),
            input: input.clone(),
            _sub: sub,
        });
        input.read(cx).focus(window);
        cx.notify();
    }

    /// Write the inline draft back into the queue.
    pub(super) fn commit_queue_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.queue_edit.as_ref() else {
            return;
        };
        // Enter can be the key that confirms an IME candidate in the edit
        // field; the preedit is still in the buffer and must not become the
        // queued message. Save (⏎ or the button) waits for the composition to
        // end, the same rule the chat composer follows (issue #100).
        if edit.input.read(cx).is_composing() || !self.queue.can_rebuild() || self.is_stopping() {
            return;
        }
        let target = edit.target;
        let text = edit.input.read(cx).text().trim().to_owned();
        let mut queue = self.queue.active.clone();
        let Some(slot) = queue.lane_mut(target.lane).get_mut(target.index) else {
            return;
        };
        if slot.id != edit.entry_id || (text.is_empty() && slot.images.is_empty()) {
            return;
        }
        if slot.text == text {
            self.cancel_queue_edit(window, cx);
            return;
        }
        slot.text = text;
        self.queue_edit = None;
        self.replace_queue(queue, cx);
        self.input.read(cx).focus(window);
        cx.notify();
    }

    /// Close the inline editor, leaving the queued message as it was.
    pub(super) fn cancel_queue_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.queue_edit.take().is_some() {
            self.input.read(cx).focus(window);
            cx.notify();
        }
    }

    /// Deliver one queued message ahead of everything else (issue #79).
    ///
    /// There is no "promote" command either, so the message is re-queued as a
    /// steering message at the front of the steer lane: pi delivers steering
    /// before the next model call, the earliest point short of aborting the
    /// run. A message already at that point has nowhere to move, so the bar
    /// does not offer the action for it.
    pub(super) fn send_queued_now(&mut self, target: QueuedMessage, cx: &mut Context<Self>) {
        if target.lane == QueueLane::Steer && target.index == 0 {
            return;
        }
        if !self.queue.can_rebuild() || self.queued_message(target).is_none() {
            return;
        }
        let mut queue = self.queue.active.clone();
        let entry = queue.lane_mut(target.lane).remove(target.index);
        queue.steering.insert(0, entry);
        self.replace_queue(queue, cx);
        cx.notify();
    }

    pub(super) fn delete_queued_steer(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.queue.can_rebuild() || self.queue_edit.is_some() {
            return;
        }
        let mut queue = self.queue.active.clone();
        let Some(index) = queue.steering.iter().position(|entry| entry.id == id) else {
            return;
        };
        queue.steering.remove(index);
        self.replace_queue(queue, cx);
        cx.notify();
    }

    /// Follow the same local row as Pi delivers other entries in the lane.
    pub(super) fn reanchor_queue_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.queue_edit.as_mut() else {
            return;
        };
        let lane = self.queue.active.lane(edit.target.lane);
        match lane.iter().position(|message| message.id == edit.entry_id) {
            Some(index) => edit.target.index = index,
            None => {
                self.close_queue_edit();
                cx.notify();
            }
        }
    }

    /// Park the active session's process so it stays warm in the background,
    /// whether it is mid-run or idle. Re-opening it resumes the same process
    /// (no Node spawn), so session switching is near-instant. Running parked
    /// sessions keep draining events; idle ones are reaped after
    /// [`PARKED_IDLE_TTL`](crate::app::PARKED_IDLE_TTL).
    ///
    /// A process that has not claimed a session file yet (pi still booting, or
    /// a `new_session` reply in flight) joins the pending pool instead:
    /// leaving it active would let the incoming `adopt_client` overwrite — and
    /// kill — a live run on the next switch (issue #46).
    pub(super) fn park_active_session(&mut self) {
        self.account_clone_pending = false;
        // A client that hasn't confirmed its session file cannot join the
        // warm pool under the target's path.
        if self.stop_reattach.is_some() {
            self.drop_client();
            return;
        }
        // A remote session is not in the sidebar (pi keeps its file on the
        // host), so a parked remote process could never be resumed: stop it
        // and say so rather than leave it running out of reach.
        if let Some(host) = self.remote.take() {
            if self.client.is_some() {
                self.drop_client();
                let queue = std::mem::take(&mut self.queue);
                self.stash_interrupted_queue(self.current_session_path.clone(), queue);
                self.toast_info(tr!("remote.session_stopped", host = host.name));
            }
            return;
        }
        let Some(client) = self.client.take() else {
            return;
        };
        let busy = self.busy
            || self.transcript.is_streaming()
            || self.retrying
            || self.is_compacting
            || self.execution.status().is_in_progress();
        if busy && !self.execution.status().is_in_progress() {
            self.execution.start();
        }
        if let Some(path) = &self.current_session_path {
            self.remember_session_outcome(path.clone(), self.execution.status());
        }
        let mut execution = std::mem::take(&mut self.execution);
        execution.parked_stop_at = self.abort_sent_at.take();
        let interaction = ParkedInteraction {
            dialog: self.dialog.take(),
            approval: self.approval.take(),
            ask: self.ask.take(),
            ask_tool_id: self.ask_tool_id.take(),
            ask_questions: std::mem::take(&mut self.ask_questions),
            ask_replay: self.ask_replay.take(),
        };
        self.dialog_focus_pending = false;
        self.approval_focus_pending = false;
        self.ask_focus_pending = false;
        self.prompt_in_flight = None;
        self.retrying = false;
        self.is_compacting = false;
        let transcript = std::mem::replace(&mut self.transcript, Transcript::new());
        let widgets = std::mem::take(&mut self.extension_widgets);
        let parked = ParkedSession {
            client,
            accounts: self.provider_accounts.selection(),
            transcript,
            busy,
            execution,
            interaction,
            retry_detail: self.retry_detail.take(),
            added: self.added,
            removed: self.removed,
            mcp_stamp: self.mcp_stamp,
            widgets,
            queue: std::mem::take(&mut self.queue),
            parked_at: Instant::now(),
            turns: std::mem::take(&mut self.turns),
        };
        match self.current_session_path.take() {
            Some(path) => self.park(path, parked),
            None => self.pending_parks.push(parked),
        }
    }

    /// Keep the next checkpoint ref numbered past any ref already stored.
    /// Last Turn itself comes from the conversation, so this does not write
    /// `turns.latest` and does not refresh the Review pane.
    pub(super) fn recover_latest_turn(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session_id.clone() else {
            return;
        };
        let cwd = self
            .current_workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let lookup_session = session.clone();
            let latest = cx
                .background_executor()
                .spawn(async move { checkpoint::latest_turn(&cwd, &lookup_session) })
                .await;
            let _ = this.update(cx, |app, _cx| {
                if app.session_id.as_deref() != Some(session.as_str()) {
                    return;
                }
                if let Some(latest) = latest {
                    // Continue numbering after the recovered turn so new refs
                    // never clobber the persisted ones.
                    app.turns.note_checkpoint(latest);
                }
            });
        })
        .detach();
    }

    pub(super) fn on_submit(
        &mut self,
        _: &crate::Submit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The session-details rename field shares the `Composer` key context;
        // Enter there commits the name instead of reaching the main composer.
        if self
            .session_name_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            self.rename_session(cx);
            return;
        }
        // Enter in the worktree rename/move field is the dialog's primary
        // button.
        if self
            .worktree_field_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            self.confirm_worktree_dialog(cx);
            return;
        }
        // Shared Composer fields must never submit the main chat draft.
        self.submit_composer_as(theme::get(cx).ui.composer_send_mode, window, cx);
    }

    /// Tab accepts the highlighted autocomplete entry; with the menu closed
    /// it is a no-op (gpui binds no tab navigation in the Composer context).
    pub(super) fn on_autocomplete_accept(
        &mut self,
        _: &crate::AutocompleteAccept,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_open {
            let search = self.settings_search.read(cx);
            if search.focus_handle(cx).is_focused(window) {
                if !search.is_composing() {
                    window.focus(&self.settings_nav_focus);
                }
                return;
            }
            if self.settings_section == SettingsSection::ArchivedSessions {
                let search = self.archived_sessions_search.read(cx);
                if search.focus_handle(cx).is_focused(window) {
                    // This search has no autocomplete. Let the global Tab
                    // binding traverse the visible Settings controls.
                    if !search.is_composing() {
                        cx.propagate();
                    }
                    return;
                }
            }
        }
        // Only the main composer owns the completion menu — picker filter
        // inputs share the `Composer` key context but must never reach it. A
        // field in a form modal takes Tab as the modal's focus ring instead.
        if !self.input.read(cx).focus_handle(cx).is_focused(window) {
            self.modal_focus_step(false, window, cx);
            return;
        }
        // Tab can page IME candidates; moving focus here would drop the
        // composition (issue #100).
        if self.input.read(cx).is_composing() {
            return;
        }
        // With the menu open, Tab accepts the highlighted entry; with it
        // closed, Tab is the workbench's focus-traversal key and must not be
        // swallowed by this binding.
        if !self.commit_autocomplete_if_open(CompletionIntent::Accept, cx) {
            window.focus_next();
        }
    }

    /// The composer's alternate-lane button: the same send as
    /// [`Self::on_send_click`], in the lane the Enter preference does not pick.
    pub(super) fn on_send_alternate_click(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_composer_alternate(cx);
    }

    /// Send the composer's text in the lane the Enter preference does not
    /// pick (#131).
    pub(super) fn send_composer_alternate(&mut self, cx: &mut Context<Self>) {
        if self.stop_reattach.is_some()
            || self.approval.is_some()
            || self.input.read(cx).is_composing()
        {
            return;
        }
        if self.commit_autocomplete_if_open(CompletionIntent::Send, cx) {
            return;
        }
        let text = self.input.read(cx).text();
        let mode = theme::get(cx).ui.composer_send_mode.opposite();
        self.submit_as(text, mode, cx);
    }

    pub(super) fn on_send_click(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.stop_reattach.is_some()
            || self.approval.is_some()
            || self.input.read(cx).is_composing()
        {
            return;
        }
        if self.commit_autocomplete_if_open(CompletionIntent::Send, cx) {
            return;
        }
        let text = self.input.read(cx).text();
        self.submit(text, cx);
    }

    pub(super) fn on_abort(
        &mut self,
        _: &crate::AbortRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Escape backs out of the topmost surface: the image lightbox, the
        // command palette (when focus somehow sits outside it), the
        // autocomplete menu first, then settings, popovers, then a running
        // agent.
        if self.lightbox.take().is_some() {
            cx.notify();
            return;
        }
        if self.transcript_search.is_some() {
            self.close_search(cx);
            return;
        }
        if self.command_palette.take().is_some() {
            self.input.read(cx).focus(window);
            cx.notify();
            return;
        }
        if self.workspace_picker.take().is_some() {
            self.input.read(cx).focus(window);
            cx.notify();
            return;
        }
        // The Worktrees dialog is a modal surface: Escape closes it before
        // anything underneath (menus, the page, a running agent).
        if self.worktree_dialog.is_some() {
            let clone = matches!(self.worktree_dialog, Some(WorktreeDialog::Clone));
            self.cancel_worktree_dialog(cx);
            if clone {
                self.input.read(cx).focus(window);
            }
            return;
        }
        // Approval history covers the inline approval bar. Leave the page
        // before Escape can answer an approval the user cannot see.
        if self.approval_history_open && !self.settings_open {
            self.leave_approval_history(window, cx);
            return;
        }
        // A pending access-guard approval is answered first: escape denies it.
        if self.approval.is_some() {
            self.respond_to_approval(None, window, cx);
            return;
        }
        // The composer's right-click spelling menu sits above everything it
        // belongs to, so Escape closes it before the autocomplete menu, the
        // composer's own pickers, or a running run.
        if self.input.read(cx).is_spell_menu_open() {
            self.input
                .update(cx, |input, cx| input.close_spell_menu(cx));
            return;
        }
        if self.autocomplete.borrow().open {
            self.autocomplete_dismissed = true;
            cx.notify();
            return;
        }
        if self.add_menu_open {
            self.close_add_menu(window, cx);
            return;
        }
        if self.access_menu_open {
            self.close_access_menu(window, cx);
            return;
        }
        if self.work_in_menu_open {
            self.close_work_in_menu(window, cx);
            return;
        }
        if self.git_open && self.git_panel.read(cx).has_modal() {
            self.git_panel
                .update(cx, |panel, cx| panel.dismiss_modal(cx));
            return;
        }
        // An issue/PR detail or new-form is a page inside the Git page: Escape
        // steps back to its list instead of leaving the whole page (and never
        // reaches the run-abort below).
        if self.git_open && self.git_panel.read(cx).has_transient_view() {
            self.git_panel
                .update(cx, |panel, cx| panel.close_transient_view(cx));
            return;
        }
        if self.git_open {
            self.close_git(cx);
            return;
        }
        if self.worktree_menu.take().is_some() || self.worktree_advanced_open {
            self.worktree_advanced_open = false;
            cx.notify();
            return;
        }
        if self.worktrees_open {
            self.close_worktrees(cx);
            return;
        }
        if self.settings_open {
            // Escape closes an open dropdown first, then leaves settings.
            if self.settings_select.take().is_some() {
                cx.notify();
                return;
            }
            self.close_settings_with_focus(window, cx);
            return;
        }
        if self.model_selector.is_some() {
            self.close_model_selector(window, cx);
            return;
        }
        if self.open_in_menu_open {
            self.open_in_menu_open = false;
            cx.notify();
            return;
        }
        if self.context_popup != ContextPopup::None {
            self.context_popup = ContextPopup::None;
            cx.notify();
            return;
        }
        // The session-details panel stays docked, but its rename field can hold
        // keyboard focus: Escape cancels the edit and hands focus back to the
        // composer before it falls through to aborting a run.
        if self.session_details_open
            && self
                .session_name_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            self.cancel_session_name_edit(window, cx);
            return;
        }
        // The Review pane's source menu is closed by Escape before the key
        // falls through to aborting a run.
        if self.sidepane.read(cx).is_source_menu_open() {
            self.sidepane
                .update(cx, |pane, cx| pane.close_source_menu(cx));
            return;
        }
        // Interactive Esc: drop the pending queue first so its text can be
        // restored to the composer when the `clear_queue` response lands
        // (docs), then abort the run.
        self.request_abort(cx);
        cx.notify();
    }

    /// Ask pi to stop the current run.
    ///
    /// Bound the time spent waiting for pi to answer the stop. The budget
    /// starts at the user's request because queue reconciliation can delay
    /// sending the abort itself.
    pub(super) fn request_abort(&mut self, cx: &mut Context<Self>) {
        if self.stop_recovery.is_some() || self.stop_reattach.is_some() {
            return;
        }
        // A second press is the user saying "now" — once it reads as a second
        // press. Stop and Esc share this path and a double-tapped Esc is common,
        // so inside the retry window the first request stands: a healthy pi is
        // busy writing the aborted turn into the session at that point, and
        // killing it there would throw that away.
        if let Some(sent_at) = self.abort_sent_at {
            if sent_at.elapsed() >= ABORT_RETRY_GRACE {
                self.force_stop_run(cx);
            }
            return;
        }
        if self.is_running() || self.execution.status().is_in_progress() {
            self.abort_sent_at = Some(Instant::now());
        }
        self.queue.stop();
        self.pump_queue(cx);
    }

    /// Whether a stop has gone out that pi has not answered yet. The composer
    /// reads this to say it is waiting on pi, so a stop being waited on never
    /// reads as a dead button.
    pub(super) fn is_stopping(&self) -> bool {
        self.abort_sent_at.is_some()
    }

    /// Turn a stop pi never answered into a local action.
    ///
    /// Runs on the heartbeat. Every way a run can end clears the timestamp, so a
    /// turn that settles normally never reaches this.
    pub(super) fn check_stalled_stop(&mut self, cx: &mut Context<Self>) {
        if self
            .stop_reattach
            .as_ref()
            .is_some_and(|(_, sent)| sent.elapsed() >= ABORT_GRACE)
        {
            self.fail_session_attach(cx);
            self.on_command_failure("switch_session", Some(&tr!("sidebar.status_unresponsive")));
            return;
        }
        let Some(sent_at) = self.abort_sent_at else {
            return;
        };
        if sent_at.elapsed() >= ABORT_GRACE {
            self.force_stop_run(cx);
        }
    }

    pub(super) fn restore_queued_text(&mut self, queued: String, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).text();
        let restored = if typed.trim().is_empty() {
            queued
        } else {
            // Keep the queued text first because it was written first.
            format!("{queued}\n\n{typed}")
        };
        self.input
            .update(cx, |input, cx| input.set_text(restored, cx));
        cx.notify();
    }

    /// End the run by taking down the process that owns it, then bring a fresh
    /// pi back on the same session.
    ///
    /// This is the difference between asking and cancelling. pi cannot honour an
    /// `abort` it never reads, so the only cancel that always lands is the one
    /// Orbit performs itself — the shape Zed gives a language server: the request
    /// is a courtesy, dropping the process is the cancel.
    ///
    /// The local side closes *first*, exactly as a dying process would close it.
    /// Waiting for the next heartbeat to notice would leave the composer on Stop
    /// over a process that is already going, and a respawn that failed would
    /// never clear it at all.
    fn force_stop_run(&mut self, cx: &mut Context<Self>) {
        self.abort_sent_at = None;
        if !self.is_running() && !self.execution.status().is_in_progress() {
            cx.notify();
            return;
        }
        // The deferred MCP apply was waiting for a settle that will never come.
        self.mcp_apply_pending = false;
        self.mcp_apply_forced = false;
        self.reap_active_client(true, cx);
    }

    pub(super) fn on_abort_mouse(
        &mut self,
        _: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.approval.is_some() {
            self.respond_to_approval(None, window, cx);
        }
        self.request_abort(cx);
    }

    /// A navigation away from the starting task must not replay its dock on
    /// the next session, even if the first animation frame never arrived.
    pub(super) fn cancel_new_task_settle(&mut self) {
        self.new_task_settle_pending = false;
        self.new_task_settle_at = None;
    }

    /// Close every main-area surface and dock so the new-task page owns the
    /// window. New Task is reachable while Review, Git, Files, Usage, the
    /// Explorer, the terminal, or Settings is up; without this the fresh task
    /// opens behind a panel that still covers the chat column.
    pub(super) fn close_surfaces_for_new_task(&mut self, cx: &mut Context<Self>) {
        self.cancel_new_task_settle();
        self.pending_session_rename = None;
        self.session_rename_ready = false;
        self.pending_session_branch = None;
        self.session_branch_ready = false;
        self.settings_open = false;
        self.provider_editor = None;
        self.provider_key_editor = None;
        self.approval_history_open = false;
        if self.git_open {
            self.close_git(cx);
        }
        if self.usage_open {
            self.close_usage(cx);
        }
        if self.file_viewer.read(cx).is_open() {
            self.close_files(cx);
        }
        self.sidepane.update(cx, |pane, cx| pane.close(cx));
        self.project_panel.update(cx, |panel, cx| panel.close(cx));
        self.terminal_panel.update(cx, |panel, cx| panel.close(cx));
        self.sync_terminal_active(cx);
    }

    pub(super) fn on_new_session(
        &mut self,
        _: &crate::NewSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rewind_transition_pending(cx) {
            return;
        }
        if self.guard_subagent_navigation(subagents_ui::SubagentAction::NewSession, cx) {
            return;
        }
        // A run in flight must not be sacrificed to start a new task. pi's
        // `new_session` replaces the session and calls `abort()` on the live
        // turn (`agent-session-runtime.teardownCurrent`), which surfaces as
        // "This operation was aborted". Park the running session instead — its
        // process keeps going in the background — and start the new task on a
        // fresh pi process. An idle session is cheap to reuse in place, but
        // only while its process is alive: a dead one (see issue #30) gets a
        // fresh process too rather than a command into the void.
        if !self.can_reuse_session() {
            let cwd = self
                .current_workspace
                .clone()
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            self.begin_new_task(cwd, window, cx);
            return;
        }
        self.close_surfaces_for_new_task(cx);
        self.swap_to_new_task_draft(cx);
        self.current_session_path = None;
        if self.send(CommandBody::NewSession, "new_session") {
            self.session_id = None;
            self.reset_session_access();
        }
        self.input.read(cx).focus(window);
        cx.notify();
    }

    /// Start a GitHub task in the Git page's repository without sending it
    /// or discarding either draft.
    pub(super) fn start_github_task(
        &mut self,
        root: PathBuf,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rewind_transition_pending(cx) {
            return;
        }
        if self.account_switching {
            self.toast_warning(tr!("accounts.switch_in_progress"));
            cx.notify();
            return;
        }
        let stored_draft = self
            .new_task_draft
            .as_ref()
            .is_some_and(|draft| !draft.text.is_empty() || !draft.is_empty());
        let current_draft = if self.composer_is_new_task || self.current_session_path.is_none() {
            let input = self.input.read(cx);
            !input.text().is_empty()
                || !self.attachments.is_empty()
                || !self.files.is_empty()
                || !self.pasted_texts.is_empty()
                || !input.pasted_files.is_empty()
                || input.has_pasted_images()
                || input.has_pasted_texts()
        } else {
            false
        };
        if stored_draft || current_draft {
            self.push_toast(
                crate::toast::ToastKind::Warning,
                tr!("session.github_draft_conflict_title"),
                Some(tr!("session.github_draft_conflict").to_string()),
            );
            cx.notify();
            return;
        }
        if self.guard_subagent_navigation(
            subagents_ui::SubagentAction::NewGithubTask(root.clone(), prompt.clone()),
            cx,
        ) {
            return;
        }
        self.on_new_session_in_workspace(root, window, cx);
        self.input
            .update(cx, |input, cx| input.set_text(prompt, cx));
        cx.notify();
    }

    /// Duplicate the open session as-is (`clone`). pi creates the copy and
    /// switches the process onto it; the `clone` response handler reloads the
    /// transcript and re-keys the session.
    pub(super) fn clone_session(&mut self, cx: &mut Context<Self>) {
        if self.rewind_transition_pending(cx) {
            return;
        }
        if self.account_clone_pending {
            return;
        }
        if self.send(CommandBody::CloneSession, "clone") {
            self.account_clone_pending = true;
            self.session_id = None;
            self.reset_session_access();
            // The process is moving to a new file. If navigation wins the
            // reply race, park it as pending rather than under its source.
            self.current_session_path = None;
        }
        cx.notify();
    }

    /// Plus on a workspace group: start a fresh session rooted at that cwd.
    pub(super) fn on_new_session_in_workspace(
        &mut self,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rewind_transition_pending(cx) {
            return;
        }
        if self.guard_subagent_navigation(
            subagents_ui::SubagentAction::NewSessionInWorkspace(cwd.clone()),
            cx,
        ) {
            return;
        }
        // Same workspace with a live idle process: reuse it in place. A run
        // in flight is parked instead, so `new_session` never aborts it; a
        // dead process (or a different workspace) always needs its own.
        if self.current_workspace.as_ref() == Some(&cwd) && self.can_reuse_session() {
            self.close_surfaces_for_new_task(cx);
            self.swap_to_new_task_draft(cx);
            self.current_session_path = None;
            if self.send(CommandBody::NewSession, "new_session") {
                self.session_id = None;
                self.reset_session_access();
            }
            self.input.read(cx).focus(window);
            cx.notify();
            return;
        }
        self.begin_new_task(cwd, window, cx);
    }

    /// Start a fresh task rooted at `cwd` on its own pi process, parking a
    /// live active session first so a running one keeps going in the
    /// background (a dead one is dropped). Shared by New Task and a
    /// workspace group's "+".
    pub(super) fn begin_new_task(
        &mut self,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rewind_transition_pending(cx) {
            return;
        }
        if self.account_switching {
            self.toast_warning(tr!("accounts.switch_in_progress"));
            cx.notify();
            return;
        }
        // Custom terminal surfaces cannot run offscreen; native blocking
        // requests are parked with their session and restored on return.
        self.cancel_custom_surfaces(cx);
        // A new task owns the window: drop whatever surface was covering the
        // chat column before the fresh session paints.
        self.close_surfaces_for_new_task(cx);
        // A live session is parked so a run in flight keeps going in the
        // background. A dead one holds nothing worth keeping: drop it (its
        // exit banner goes with it) instead of parking a corpse.
        self.save_composer_draft(cx);
        if self.runtime_is_live() {
            self.park_active_session();
        } else {
            self.cancel_open_dialog(cx);
            self.drop_client();
            let queue = std::mem::take(&mut self.queue);
            self.stash_interrupted_queue(self.current_session_path.clone(), queue);
        }

        self.execution = SessionExecution::default();
        self.busy = false;
        self.transcript.clear();
        self.current_title = None;
        self.reset_session_name(cx);
        self.current_session_path = None;
        self.added = 0;
        self.removed = 0;
        self.context = None;
        self.reset_turns(cx);
        self.reset_queue();
        // A brand-new task starts unscoped (Build) and waits for its own id:
        // clearing the id keeps a mode chosen on the New Task page pending
        // instead of writing it to the session we just parked.
        self.session_id = None;
        self.reset_session_access();
        self.workflow_pending = None;
        self.workflow_mode = WorkflowMode::default();
        // A new task from ⌘N is local: remote tasks start from a host row in
        // the folder picker. Set this before publishing the new workspace.
        self.remote = None;
        self.add_workspace(cwd.clone(), cx);
        self.set_current_workspace(cwd.clone(), cx);
        // The New Task page has no file — its draft lives in its own slot.
        self.restore_composer_draft(None, cx);

        let spawned = self.spawn_pi(&cwd, true);
        match spawned {
            Ok(client) => {
                self.adopt_client(client);
                self.mcp_stamp = self.mcp.fingerprint_for(Some(&cwd));
                self.send(CommandBody::NewSession, "new_session");
                self.refresh_catalogs();
                // Capability probes queue after the new-session request.
                self.probe_auth();
                self.set_status(tr!("session.new_session"));
            }
            Err(err) => {
                let message = tr!("runtime.pi_spawn_failed", error = err);
                self.client = None;
                self.runtime.error = Some(message.clone());
                self.set_error_from("account_profiles", message);
            }
        }
        self.input.read(cx).focus(window);
        cx.notify();
    }

    /// Open the OS folder picker and start (or restart) the task in the
    /// selected directory. Used from the new-task page and the status bar.
    pub(super) fn on_pick_folder_click(
        &mut self,
        _: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse_for_folder(window, cx);
    }

    /// The native folder dialog — the workspace picker's "Choose folder…" row
    /// and the status-bar chip both land here.
    ///
    /// The panel is opened *asynchronously*: GPUI holds a mutable borrow of this
    /// entity for the duration of the event handler, and the blocking
    /// `rfd::FileDialog::pick_folder` runs a nested main-thread modal loop that
    /// re-enters the app. A task queued on that loop that touches this same
    /// entity then panics with `already borrowed`. The async prompt returns
    /// immediately (a sheet, not a nested `runModal`) and resolves once the
    /// user answers, so the borrow is long gone.
    pub(super) fn browse_for_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let receiver = cx.update(|_window, app| {
                app.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(tr!("session.choose_folder").into()),
                })
            });
            let Ok(receiver) = receiver else {
                return;
            };
            let folder = match receiver.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(folder) = folder else {
                return;
            };
            let _ = this.update_in(cx, |app, window, cx| {
                app.start_task_in_folder(folder, window, cx);
            });
        })
        .detach();
    }

    /// Add a folder to the sidebar as a project, without starting a task.
    ///
    /// A project is Orbit's own grouping of sessions by working folder, so this
    /// writes nothing to pi: it records the folder in `workspaces.json` and the
    /// group appears with its own `+` for starting a task there. Used by the
    /// palette's **New project…** and the new-task folder picker's row (#131).
    pub(super) fn new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let receiver = cx.update(|_window, app| {
                app.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(tr!("session.new_project_prompt").into()),
                })
            });
            let Ok(receiver) = receiver else {
                return;
            };
            let folder = match receiver.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(folder) = folder else {
                return;
            };
            let _ = this.update(cx, |app, cx| app.add_project(folder, cx));
        })
        .detach();
    }

    /// Record `folder` as a project and say so. Adding one that is already
    /// listed is a no-op with a different sentence, rather than silence.
    fn add_project(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let name = sessions::workspace_label(&folder);
        let target = sessions::canonical_workspace_path(&folder);
        let listed = self
            .workspaces
            .iter()
            .any(|workspace| sessions::canonical_workspace_path(workspace) == target);
        if listed {
            self.toast_info(tr!("sidebar.project_already_listed", name = name));
        } else {
            self.add_workspace(folder, cx);
            self.toast_success(tr!("sidebar.project_added", name = name));
        }
        cx.notify();
    }

    pub(super) fn take_warm_session(
        &mut self,
        path: &Path,
        mcp_stamp: u64,
    ) -> Option<ParkedSession> {
        let mut parked = self.lives.remove(path)?;
        // The child can exit between the last background tick and a click.
        // Check it here even if it was busy, and recover its undelivered queue.
        if parked.client.is_alive() && (parked.busy || parked.mcp_stamp == mcp_stamp) {
            return Some(parked);
        }
        parked.execution.apply_event(&Event::ProcessExited);
        self.remember_session_outcome(path.to_path_buf(), parked.execution.status());
        self.stash_interrupted_queue(Some(path.to_path_buf()), parked.queue);
        None
    }

    /// Switch the live session. With `push`, the visit is recorded in the
    /// top-bar history (forward entries are dropped, like browser history).
    ///
    /// Each session gets its own pi process, so switching never interrupts a
    /// run: the outgoing session is *parked* mid-run (its process and live
    /// transcript keep going in the background — events drain every tick),
    /// and a parked target resumes exactly where it left off. Idle sessions
    /// are torn down and reload from disk when reopened.
    pub(super) fn switch_to_session(
        &mut self,
        session: SessionInfo,
        push: bool,
        cx: &mut Context<Self>,
    ) {
        if self.rewind_transition_pending(cx) {
            return;
        }
        if self.reaping_parked.contains(&session.path) {
            return;
        }
        if self.account_switching {
            self.toast_warning(tr!("accounts.switch_in_progress"));
            cx.notify();
            return;
        }
        self.pending_session_rename = None;
        self.session_rename_ready = false;
        self.pending_session_branch = None;
        self.session_branch_ready = false;
        // Opening a session means viewing the chat: leave whichever full-page
        // surface (GitHub / Usage) was covering the main area. Without this
        // the switch happens out of sight and the page stays up, so clicking
        // a session reads as a no-op.
        if self.git_open {
            self.close_git(cx);
        }
        if self.usage_open {
            self.close_usage(cx);
        }
        if self.current_session_path.as_ref() == Some(&session.path) {
            return;
        }
        // Resolve and freeze the target binding before touching the outgoing
        // process. A missing/corrupt account cannot silently open on Default.
        let accounts = match self.provider_accounts.selection_for_session(&session.path) {
            Ok(accounts) => accounts,
            Err(error) => {
                self.set_error_from("account_profiles", error.to_string());
                cx.notify();
                return;
            }
        };
        if self
            .lives
            .get(&session.path)
            .is_some_and(|parked| parked.accounts != accounts)
        {
            self.set_error_from(
                "account_profiles",
                "Session account selection disagrees with its parked process",
            );
            cx.notify();
            return;
        }
        self.cancel_new_task_settle();
        // Native dialogs and approvals stay pending with their own session.
        self.cancel_custom_surfaces(cx);
        // ── park the outgoing session (running or idle) ──
        // Its unsent composer text/attachments go with it, keyed to the file.
        self.save_composer_draft(cx);
        self.park_active_session();
        if let Err(error) = self.provider_accounts.activate_session(&session.path) {
            self.set_error_from("account_profiles", error.to_string());
            cx.notify();
            return;
        }
        self.clear_error_from("switch_session");
        self.auth = AuthManager::new();
        self.quota = QuotaManager::new();
        self.provider_auth.clear();
        self.busy = false;
        self.added = 0;
        self.removed = 0;
        self.last_auto_compacted_tokens = None;
        self.transcript = Transcript::new();
        // No client means the clock was not parked with a process. Drop it
        // either way so the outgoing session cannot leak into the next one;
        // a warm resume puts its own clock back below.
        self.turns = crate::turn_review::TurnClock::default();
        // pi names the incoming session on `get_state`. Until then its id is
        // unknown: keeping the outgoing one resolved the incoming transcript's
        // worktree read against that session's checkpoints, and the
        // changed-files card listed its files.
        self.session_id = None;
        self.reset_session_access();
        self.access_mode = AccessMode::load_for(&session.id);
        self.push_turn_records(cx);
        // The queue belongs to the session we just left; the target's state
        // re-establishes it from `get_state`/`queue_update`.
        self.reset_queue();
        // Interaction state is per-session too. `park_active_session` hands it
        // to the parked process when there is one; a session with no live
        // process (or a parked one being dropped as stale) has nothing to hand
        // over, and leaving its dialog, approval, questionnaire, or retry
        // bookkeeping in place would show it on the incoming session.
        self.execution = SessionExecution::default();
        self.prompt_in_flight = None;
        // A stop belonged to the session being left; the incoming process has
        // nothing in flight for the deadline to be about.
        self.abort_sent_at = None;
        self.retrying = false;
        self.is_compacting = false;
        self.retry_detail = None;
        self.dialog = None;
        self.dialog_focus_pending = false;
        self.approval = None;
        self.approval_focus_pending = false;
        self.ask = None;
        self.ask_tool_id = None;
        self.ask_questions.clear();
        self.ask_replay = None;
        self.ask_focus_pending = false;

        // ── activate the target ──
        // A parked process spawned before the latest MCP configuration change
        // is stale: drop it and cold-start so it loads the current servers.
        // The stamp is workspace-specific, so compare against the *target
        // session's* workspace — the manager is still pointed at the workspace
        // being left. Using the current fingerprint made every cross-workspace
        // switch look like a config change and drop (kill) the parked run.
        // A busy session is never dropped for staleness: the live run wins,
        // and the new config applies on its next idle reopen.
        let mcp_stamp = self.mcp.fingerprint_for(Some(&session.cwd));
        if !session.cwd.is_dir() {
            // Keep a warm process parked: it may still be finishing a run in
            // the removed directory, but it cannot safely become active.
            self.extension_widgets.clear();
            self.execution = SessionExecution::from_status(
                self.session_outcomes
                    .get(&session.path)
                    .copied()
                    .unwrap_or_default(),
            );
            self.preview_session_transcript(session.path.clone(), cx);
            self.client = None;
            self.worktree_dialog_error = None;
            self.worktree_dialog = Some(WorktreeDialog::Unavailable {
                path: session.cwd.clone(),
                local: None,
            });
            self.find_missing_worktree_local(session.cwd.clone(), session.path.clone(), cx);
        } else if let Some(parked) = self.take_warm_session(&session.path, mcp_stamp) {
            // Resume a background run. The parked transcript is already up
            // to date (its events drain every tick); anything buffered in
            // the process channel streams in from the next tick on.
            self.adopt_client(parked.client);
            self.mcp_stamp = parked.mcp_stamp;
            self.transcript = parked.transcript;
            self.turns = parked.turns;
            self.push_turn_records(cx);
            self.busy = parked.busy;
            self.execution = parked.execution;
            self.abort_sent_at = self.execution.parked_stop_at.take();
            self.prompt_in_flight = self.execution.prompt_id.clone();
            self.retrying = self.execution.retrying;
            self.is_compacting = self.execution.compacting;
            self.retry_detail = parked.retry_detail;
            self.dialog = parked.interaction.dialog;
            self.approval = parked.interaction.approval;
            self.ask = parked.interaction.ask;
            self.ask_tool_id = parked.interaction.ask_tool_id;
            self.ask_questions = parked.interaction.ask_questions;
            self.ask_replay = parked.interaction.ask_replay;
            self.dialog_focus_pending = self.dialog.is_some();
            self.approval_highlight = 0;
            self.ask_focus_pending = self.ask.is_some();
            // Requests received while parked have no UI entity yet. Reopen
            // the saved request only when there is no existing surface.
            if self.dialog.is_none() && self.approval.is_none() && self.ask.is_none() {
                if let Some(request) = self.execution.pending_request.clone() {
                    self.handle_extension_ui_request(
                        request.id,
                        &request.method,
                        &request.value,
                        cx,
                    );
                }
            }
            self.added = parked.added;
            self.removed = parked.removed;
            self.extension_widgets = parked.widgets;
            // pi re-emits `queue_update` only on a change, so a warm resume
            // restores the pending bar from the drained mirror instead.
            self.queue = parked.queue;
            self.send(CommandBody::GetState, "get_state");
            self.refresh_context_stats();
            // A warm process already reported capabilities; a cheap refresh
            // keeps a long-parked session's auth/quota current.
            self.probe_auth();
        } else {
            // Cold session (its process was torn down): paint the stored
            // transcript from disk in the same frame so the switch never waits
            // on pi boot. `get_messages` supersedes it moments later.
            self.extension_widgets.clear();
            self.execution = SessionExecution::from_status(
                self.session_outcomes
                    .get(&session.path)
                    .copied()
                    .unwrap_or_default(),
            );
            self.preview_session_transcript(session.path.clone(), cx);
            // Spawn a dedicated pi process rooted at the session's
            // workspace and point it at the session file. Every listed
            // session is a local file, so it runs locally.
            self.remote = None;
            let spawned = self.spawn_pi(&session.cwd, false);
            match spawned {
                Ok(client) => {
                    self.adopt_client(client);
                    self.mcp_stamp = mcp_stamp;
                    self.attach_session_file(&session.path, cx);
                    // `get_state` and the capability probes are sent from
                    // the switch_session success handler: querying state
                    // eagerly here races the switch (pi answers with the
                    // default model), and the probes only get queued after
                    // the load commands, so a slow auth/quota lookup can't
                    // delay the transcript.
                }
                Err(err) => {
                    let message = tr!("runtime.pi_spawn_failed", error = err);
                    self.client = None;
                    self.runtime = RuntimeStatus {
                        exited: true,
                        error: Some(message.clone()),
                        ..RuntimeStatus::default()
                    };
                    self.set_error_from("switch_session", message);
                }
            }
        }
        self.current_title = Some(session.title.clone());
        self.reset_session_name(cx);
        self.seed_session_name_input(cx);
        // Opening a session keeps its folder in Orbit's own sidebar list.
        self.add_workspace(session.cwd.clone(), cx);
        self.set_current_workspace(session.cwd.clone(), cx);
        // The warm resume above pushed the card while `current_workspace`
        // still named the session being left. Push again so absolute tool
        // paths normalize against the session that is now on screen.
        self.push_turn_records(cx);
        self.current_session_path = Some(session.path.clone());
        // The incoming session's own draft (if any) lands in the composer —
        // never the previous session's half-written text.
        self.restore_composer_draft(Some(&session.path.clone()), cx);
        self.recover_queue_drafts(cx);
        if push {
            self.session_history.truncate(self.history_index + 1);
            let new_entry = self
                .session_history
                .last()
                .map(|last| last.path != session.path)
                .unwrap_or(true);
            if new_entry {
                self.session_history.push(session);
            }
            self.history_index = self.session_history.len().saturating_sub(1);
        }
        cx.notify();
    }

    /// Render a session's stored messages straight from disk, off the UI
    /// thread, so reopening a cold session shows content immediately instead
    /// of waiting for pi to boot and answer `switch_session` → `get_messages`.
    /// The authoritative snapshot replaces this when it lands; a preview that
    /// is already superseded (snapshot arrived, or the user switched again) is
    /// dropped.
    pub(super) fn preview_session_transcript(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let payload = cx
                .background_executor()
                .spawn({
                    let path = path.clone();
                    async move { sessions::read_messages_payload(&path) }
                })
                .await;
            let Some(payload) = payload else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                let still_active = app.current_session_path.as_ref() == Some(&path);
                if !still_active || !app.transcript.is_empty() {
                    return;
                }
                app.apply_messages_snapshot(&payload, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn on_open_session(&mut self, session: SessionInfo, cx: &mut Context<Self>) {
        self.switch_to_session(session, true, cx);
    }

    pub(super) fn on_history_back(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.history_index > 0 {
            self.history_index -= 1;
            if let Some(session) = self.session_history.get(self.history_index).cloned() {
                self.switch_to_session(session, false, cx);
                return;
            }
        }
        cx.notify();
    }

    pub(super) fn on_history_forward(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.history_index + 1 < self.session_history.len() {
            self.history_index += 1;
            if let Some(session) = self.session_history.get(self.history_index).cloned() {
                self.switch_to_session(session, false, cx);
                return;
            }
        }
        cx.notify();
    }

    /// Open the session-details panel in the right dock. The top-bar chip
    /// closes it again through [`Self::on_session_details_click`], and so does
    /// the panel's own close button. It shares the dock with Review and the
    /// Explorer, so opening it closes both.
    pub(super) fn open_session_details(&mut self, cx: &mut Context<Self>) {
        self.session_details_open = true;
        // The quota popover floats over the dock; do not leave it hanging.
        self.quota_popup_open = false;
        // One right dock at a time.
        self.sidepane.update(cx, |pane, cx| pane.close(cx));
        if self.project_panel.read(cx).is_open() {
            self.project_panel.update(cx, |panel, cx| panel.close(cx));
        }
        // Seed the rename field from the live title so the input isn't empty
        // when pi auto-titled via `session_info_changed` and hasn't echoed
        // `sessionName` yet.
        self.seed_session_name_input(cx);
        cx.notify();
    }

    /// The top bar's info chip: toggle the session-details panel. The panel is
    /// a dock, not a popover, so no outside click dismisses it and the chip
    /// needs no click-through guard: a click that also closed a top-bar
    /// popover still opens (or closes) the panel.
    pub(super) fn on_session_details_click(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu_dismissed_at.clear();
        self.toggle_session_details(cx);
    }

    /// Open the session-details panel, or close it when it is showing.
    pub(super) fn toggle_session_details(&mut self, cx: &mut Context<Self>) {
        if self.session_details_open {
            self.close_session_details(cx);
        } else {
            self.open_session_details(cx);
        }
    }

    /// Close the session-details panel.
    pub(super) fn close_session_details(&mut self, cx: &mut Context<Self>) {
        self.session_name_editing = false;
        if self.session_details_open {
            self.session_details_open = false;
            cx.notify();
        }
    }

    /// The rename row's **Generate title** control: a magic-wand button
    /// beside the name field that asks the bundled title extension to name
    /// the session from its conversation. It swaps to a spinner and goes
    /// inert while the command is in flight, so the wait reads as work rather
    /// than a dropped click. Hidden when the running pi did not expose the
    /// extension's command, so a stray `/generate-title` can never be sent as
    /// an ordinary user prompt.
    fn generate_title_button(&self, theme: Theme, this: Entity<OrbitApp>) -> Option<AnyElement> {
        if !self.can_generate_title() {
            return None;
        }
        let generating = self.title_generating;
        let size = ButtonSize::Default;
        let glyph = if generating {
            crate::ui::prelude::spinner(
                "sess-generate-title-spinner",
                size.icon_size().px(&theme),
                theme.accent_text,
                theme,
            )
        } else {
            icon(
                "icons/magic-wand.svg",
                size.icon_size().px(&theme),
                theme.text_muted,
            )
            .into_any_element()
        };
        let button = IconButton::glyph("sess-generate-title", glyph).size(size);
        Some(if generating {
            // In flight: a held face behind the spinner, nothing to press.
            button
                .render(&theme)
                .cursor_default()
                .bg(theme.overlay)
                .into_any_element()
        } else {
            button
                .tip(tr!("session.generate_title"))
                .faded(&theme, |el| {
                    el.on_click(move |_, _, cx| {
                        this.update(cx, |app, cx| app.generate_session_title(cx));
                    })
                })
        })
    }

    /// Whether the bundled title extension registered its command with pi.
    fn can_generate_title(&self) -> bool {
        self.slash_commands
            .iter()
            .any(|command| command.name == "generate-title")
    }

    /// Ask the bundled title extension to (re)name the open session. The
    /// message is an extension command, so pi runs it without adding a turn
    /// or transcript entry; its `setSessionName` comes back as
    /// `session_info_changed` (handled in `events.rs`).
    pub(super) fn generate_session_title(&mut self, cx: &mut Context<Self>) {
        // The command is a prompt: during a fork pi would run it on the new
        // branch, and the reply's session reset would clear the spinner.
        if self.rewind_transition_pending(cx) {
            return;
        }
        if self.session_id.is_none() || !self.can_generate_title() {
            return;
        }
        self.title_generating = true;
        if !self.send(
            CommandBody::Prompt {
                message: "/generate-title".into(),
                images: None,
                streaming_behavior: None,
            },
            "generate_title",
        ) {
            self.title_generating = false;
        }
        cx.notify();
    }

    /// Open the Git card (Changes / History / Graph) and load it.
    pub(super) fn open_git(&mut self, cx: &mut Context<Self>) {
        self.git_open = true;
        // One main-area feature at a time.
        self.approval_history_open = false;
        self.usage_open = false;
        self.worktrees_open = false;
        self.session_details_open = false;
        // Files is another main-area feature; leave it for the Git card.
        self.close_files(cx);
        // Review owns the right dock and would otherwise show beside the Git
        // page; opening Git replaces it. Opening Review closes Git in turn
        // (see `close_git_for_review`).
        self.sidepane.update(cx, |pane, cx| pane.close(cx));
        let workspace = self.local_git_workspace();
        self.git_panel.update(cx, |panel, cx| {
            if workspace.is_none() {
                panel.hide(cx);
            }
            panel.set_workspace(workspace.clone(), cx);
            if workspace.is_some() {
                panel.show(cx);
            }
        });
        if self.remote.is_some() {
            self.refresh_remote_git(cx);
        }
        self.sync_terminal_active(cx);
        cx.notify();
    }

    /// Open the Git page on its **Changes** tab from the toolbar counts.
    pub(super) fn open_git_changes(&mut self, cx: &mut Context<Self>) {
        self.open_git(cx);
        self.git_panel.update(cx, |panel, cx| panel.set_tab(0, cx));
    }

    /// ⌘⇧G: open the Git page, or leave it when it is already open. The
    /// sidebar footer button is the top affordance now; this keeps the GitHub
    /// surface one chord away.
    pub(super) fn on_open_git(
        &mut self,
        _: &crate::OpenGit,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_open {
            self.close_git(cx);
        } else {
            self.open_git(cx);
        }
    }

    /// Close the Git page and return to the chat.
    pub(super) fn close_git(&mut self, cx: &mut Context<Self>) {
        self.git_open = false;
        self.git_panel.update(cx, |panel, cx| panel.hide(cx));
        self.sync_terminal_active(cx);
        cx.notify();
    }

    /// Leave the Git page when the Review dock takes the window. The Git page
    /// is a main-area surface and Review owns the right dock, so leaving both
    /// mounted shows them side by side; opening either replaces the other.
    pub(super) fn close_git_for_review(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.approval_history_open) {
            self.sync_terminal_active(cx);
            cx.notify();
        }
        if self.git_open {
            self.git_open = false;
            self.git_panel.update(cx, |panel, cx| panel.hide(cx));
            self.sync_terminal_active(cx);
            cx.notify();
        }
    }

    /// Open Review (⌘⇧R and the palette), replacing the Git page.
    pub(super) fn open_review(&mut self, cx: &mut Context<Self>) {
        if self.block_local_surface_for_remote() {
            cx.notify();
            return;
        }
        self.close_git_for_review(cx);
        // One right dock at a time.
        self.session_details_open = false;
        self.sidepane.update(cx, |pane, cx| pane.show_review(cx));
    }

    /// Open the Usage card and let it load (or refresh) the session store.
    pub(super) fn open_usage(&mut self, cx: &mut Context<Self>) {
        self.usage_open = true;
        self.approval_history_open = false;
        self.git_open = false;
        self.worktrees_open = false;
        self.session_details_open = false;
        // Files is another main-area feature; leave it for the Usage card.
        self.close_files(cx);
        self.usage.update(cx, |page, cx| page.open(cx));
        self.sync_terminal_active(cx);
        cx.notify();
    }

    /// Leave the Usage page.
    pub(super) fn close_usage(&mut self, cx: &mut Context<Self>) {
        self.usage_open = false;
        self.usage.update(cx, |page, cx| page.close(cx));
        self.sync_terminal_active(cx);
        cx.notify();
    }

    /// Toggle the full-page history for the active session. Keep the shared
    /// cursor and page when reopening, and request entries immediately.
    pub(super) fn toggle_approval_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.approval_history_open {
            self.leave_approval_history(window, cx);
            return;
        }
        if self.git_open {
            self.close_git(cx);
        }
        if self.usage_open {
            self.close_usage(cx);
        }
        if self.worktrees_open {
            self.close_worktrees(cx);
        }
        if self.file_viewer.read(cx).is_open() {
            self.close_files(cx);
        }
        self.close_session_details(cx);
        self.sidepane.update(cx, |pane, cx| pane.close(cx));
        self.approval_history_open = true;
        self.quota_entries_next_poll = Instant::now();
        self.poll_quota_entries();
        self.sync_terminal_active(cx);
        cx.notify();
    }

    pub(super) fn leave_approval_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.approval_history_open = false;
        self.input.read(cx).focus(window);
        self.sync_terminal_active(cx);
        cx.notify();
    }

    /// Sidebar nav row: Git is a destination, toggled like Usage. The same
    /// handler the "…" overflow menu row and ⌘⇧G share.
    pub(super) fn on_git_nav_click(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_open {
            self.close_git(cx);
        } else {
            self.open_git(cx);
        }
    }

    /// Sidebar nav row: Usage is a destination, toggled like Settings.
    pub(super) fn on_usage_nav_click(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.usage_open {
            self.close_usage(cx);
        } else {
            self.open_usage(cx);
        }
    }

    /// Open a session the Usage page named, by pi's session id (§29). The id
    /// is resolved against the loaded session list; a session the sidebar has
    /// not picked up yet forces one reload before giving up.
    pub(super) fn open_session_by_id(&mut self, id: &str, _: &mut Window, cx: &mut Context<Self>) {
        let mut target = self.sessions.iter().find(|s| s.id == id).cloned();
        if target.is_none() {
            self.sessions = sessions::load_sessions();
            target = self.sessions.iter().find(|s| s.id == id).cloned();
        }
        if let Some(session) = target {
            self.switch_to_session(session, true, cx);
            cx.notify();
        }
    }

    /// Open the session a clicked notification announced, by session-file
    /// path. The banner may outlive its session (deleted, or the list is
    /// stale); a missing target is a no-op rather than an error.
    pub(super) fn activate_session_from_notification(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.activate_window_pending = true;
        let mut target = self.sessions.iter().find(|s| s.path == path).cloned();
        if target.is_none() {
            self.sessions = sessions::load_sessions();
            target = self.sessions.iter().find(|s| s.path == path).cloned();
        }
        if let Some(session) = target {
            self.switch_to_session(session, true, cx);
        }
        cx.notify();
    }

    /// Forget a previous session's display name so it cannot leak into a
    /// new or switched session before `get_state` arrives.
    pub(super) fn reset_session_name(&mut self, cx: &mut Context<Self>) {
        self.session_name = None;
        self.title_generating = false;
        self.session_name_input
            .update(cx, |input, cx| input.set_text(String::new(), cx));
    }

    /// Fill the rename field from the live title. Used when the popover
    /// opens, and when switching sessions, so the input matches the header
    /// instead of a stale (or empty) `sessionName`.
    pub(super) fn seed_session_name_input(&mut self, cx: &mut Context<Self>) {
        let text = self
            .session_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                self.current_title
                    .as_deref()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        if self.session_name_input.read(cx).text() != text {
            self.session_name_input
                .update(cx, |input, cx| input.set_text(text, cx));
        }
    }

    /// The command palette's Rename Session: open the details panel (it owns
    /// the rename field) and put the caret in it.
    pub(super) fn begin_session_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_session_rename.is_some() {
            return;
        }
        self.open_session_details(cx);
        self.begin_session_name_edit(window, cx);
    }

    /// Switch the panel's name row to the rename field, seeded with the live
    /// title and focused, so typing replaces nothing until the user edits.
    pub(super) fn begin_session_name_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session_name_editing = true;
        self.seed_session_name_input(cx);
        let handle = self.session_name_input.read(cx).focus_handle(cx);
        window.focus(&handle);
        cx.notify();
    }

    /// Leave the rename field without committing: the field is reseeded from
    /// the live title and focus returns to the composer.
    pub(super) fn cancel_session_name_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session_name_editing = false;
        self.seed_session_name_input(cx);
        self.input.read(cx).focus(window);
        cx.notify();
    }

    /// The Update button's success glyph: a green check that scales and fades
    /// in when a rename commits. Reduce motion renders it statically.
    fn rename_check(theme: Theme, cx: &App) -> AnyElement {
        let svg = gpui::svg()
            .path("icons/check.svg")
            .flex_none()
            .size(IconSize::XSmall.px(&theme))
            .text_color(theme.action_fg);
        if theme::reduce_motion(cx) {
            return svg.into_any_element();
        }
        svg.with_animation(
            "sess-rename-check",
            Animation::new(Motion::Layout.duration(&theme)).with_easing(Motion::Layout.easing()),
            |svg, d| {
                let scale = 0.5 + 0.5 * d;
                svg.opacity(d)
                    .with_transformation(Transformation::scale(gpui::size(scale, scale)))
            },
        )
        .into_any_element()
    }

    /// The session-details panel: the active session's name, environment and
    /// identifiers, docked on the right edge beside the chat (the same slot
    /// Review and the Explorer take, one at a time). The caller decides
    /// whether it shows; see `OrbitApp::session_details_visible`.
    pub(super) fn render_session_details_panel(&self, cx: &Context<Self>) -> AnyElement {
        let theme = *theme::get(cx);
        let this = cx.entity();
        let session_id = self.session_id.clone().unwrap_or_default();
        let session_file = self
            .current_session_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let workspace_path = self
            .current_workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let model = self.model_label.clone();
        let thinking = self.thinking_label.clone();
        // Set on a successful commit and cleared by its timer; drives the
        // button's brief success check.
        let rename_saved = self.rename_saved_at.is_some();

        // Header names the surface and carries the dock's close control, like
        // the Explorer's. The session's own title already lives in the rename
        // field below, so it is not repeated here.
        let header = div()
            .h(px(SESSION_DETAILS_HEADER_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base04.px(&theme))
            .pl(DynamicSpacing::Base12.px(&theme))
            .pr(DynamicSpacing::Base06.px(&theme))
            .border_b_1()
            .border_color(theme.hairline())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(TextSize::Small.px(&theme))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_primary)
                    .child(tr!("session.session_details")),
            )
            .child(
                IconButton::new("session-details-close", "icons/x.svg")
                    .tip(tr!("common.close"))
                    .faded(&theme, |button| {
                        button.on_click({
                            let this = this.clone();
                            move |_, _, cx| {
                                this.update(cx, |app, cx| app.close_session_details(cx));
                            }
                        })
                    }),
            );
        // With no live session there is nothing to name; say so instead of
        // showing an empty rename field.
        let no_session = session_id.is_empty().then(|| {
            div()
                .px(DynamicSpacing::Base12.px(&theme))
                .pb(DynamicSpacing::Base04.px(&theme))
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_muted)
                .child(tr!("session.no_active"))
        });

        // pi owns the name. At rest the row shows the title as text with an
        // edit button (and Generate title); editing swaps in the rename field
        // with Update / Cancel. Enter or Update commits (`set_session_name`),
        // Escape or Cancel leaves it unchanged.
        let name_block = (!session_id.is_empty()).then(|| {
            let row = div()
                .px(DynamicSpacing::Base12.px(&theme))
                .pb(DynamicSpacing::Base04.px(&theme))
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base04.px(&theme))
                .text_size(TextSize::Small.px(&theme));
            if self.session_name_editing {
                row.child(
                    input_field_frame(div(), &theme)
                        .flex_1()
                        .min_w_0()
                        // The panel's controls are one size: the field takes
                        // the Default button height and the row's small type,
                        // so all three scale together with the UI font size.
                        .min_h(ButtonSize::Default.height(&theme))
                        .h(ButtonSize::Default.height(&theme))
                        .py(px(0.))
                        .px(DynamicSpacing::Base06.px(&theme))
                        .text_size(TextSize::Small.px(&theme))
                        .overflow_hidden()
                        .child(self.session_name_input.clone()),
                )
                .child(Self::name_action_button(
                    "sess-rename",
                    tr!("session.update"),
                    true,
                    theme,
                    {
                        let this = this.clone();
                        move |_, cx| this.update(cx, |app, cx| app.rename_session(cx))
                    },
                ))
                .child(Self::name_action_button(
                    "sess-rename-cancel",
                    tr!("settings.cancel"),
                    false,
                    theme,
                    {
                        let this = this.clone();
                        move |window, cx| {
                            this.update(cx, |app, cx| app.cancel_session_name_edit(window, cx))
                        }
                    },
                ))
            } else {
                let title = self
                    .session_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .or_else(|| {
                        self.current_title
                            .as_deref()
                            .map(str::trim)
                            .filter(|title| !title.is_empty())
                    })
                    .map(str::to_owned);
                let untitled = title.is_none();
                row.child(
                    div()
                        .id("sess-title")
                        .debug_selector(|| "sess-title".into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if untitled {
                            theme.text_muted
                        } else {
                            theme.text_primary
                        })
                        .when_some(title.clone(), |el, title| el.tip(title))
                        .child(title.unwrap_or_else(|| tr!("app.session_name"))),
                )
                // A committed rename confirms itself with a check that pops in
                // beside the new title.
                .children(rename_saved.then(|| Self::rename_check(theme, cx)))
                .children(self.generate_title_button(theme, this.clone()))
                .child(
                    IconButton::new("sess-edit-title", "icons/pencil.svg")
                        .tip(tr!("explorer.rename"))
                        .faded(&theme, |el| {
                            let this = this.clone();
                            el.debug_selector(|| "sess-edit-title".into()).on_click(
                                move |_, window, cx| {
                                    this.update(cx, |app, cx| {
                                        app.begin_session_name_edit(window, cx)
                                    });
                                },
                            )
                        }),
                )
            }
        });

        // ── Environment ── where this session runs: the machine, the folder
        // and the checked-out branch. A remote session names its host and
        // leaves out the local branch, which would be the wrong machine's.
        let mut environment = Self::details_section(tr!("session.environment"), false, theme);
        match &self.remote {
            Some(host) => {
                environment = environment.child(Self::details_row(
                    "sess-machine",
                    "icons/server-stack.svg",
                    host.name.clone(),
                    Some(host.location()),
                    theme,
                ));
            }
            None => {
                environment = environment
                    .child(Self::details_row(
                        "sess-machine",
                        "icons/monitor.svg",
                        tr!("session.this_computer"),
                        None,
                        theme,
                    ))
                    .child(
                        Self::details_row(
                            "sess-folder",
                            "icons/folder.svg",
                            sessions::workspace_label(&workspace_path),
                            Some(crate::skills::display_path(&workspace_path)),
                            theme,
                        )
                        .tip(workspace_path.to_string_lossy().into_owned()),
                    )
                    .children(self.branch.as_ref().map(|branch| {
                        let divergence = branch.ahead_behind.and_then(|(ahead, behind)| {
                            let mut parts = Vec::new();
                            if ahead > 0 {
                                parts.push(format!("↑{ahead}"));
                            }
                            if behind > 0 {
                                parts.push(format!("↓{behind}"));
                            }
                            (!parts.is_empty()).then(|| parts.join(" "))
                        });
                        Self::details_row(
                            "sess-branch",
                            "icons/branch.svg",
                            branch.name.clone(),
                            divergence,
                            theme,
                        )
                    }));
            }
        }

        // ── Model ── the provider's mark, the model, and the thinking level
        // on one line, as the composer's chips name them.
        let model_section = Self::details_section(tr!("session.detail_model"), true, theme).child(
            div()
                .id("sess-model")
                .min_h(theme.ui_px(SESSION_DETAILS_ROW_H))
                .px(DynamicSpacing::Base12.px(&theme))
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(icon_dyn(
                    crate::model_selector::provider_icon(&self.model_provider),
                    IconSize::Small.px(&theme),
                    provider_mark_color(&self.model_provider, &theme, theme.text_muted),
                ))
                .child(Self::details_label(
                    if model.is_empty() {
                        "—".to_string()
                    } else {
                        model
                    },
                    theme,
                ))
                .children((!thinking.is_empty()).then(|| Self::details_meta(thinking, theme))),
        );

        // ── Context ── the window's fill as a short bar plus the numbers.
        // Before pi reports a measurement the row says so instead of
        // painting a fake 0%.
        let context_section = {
            let usage = self
                .context
                .as_ref()
                .filter(|usage| crate::context_meter::has_usage(Some(usage)));
            let fraction = usage
                .and_then(|usage| usage.percent)
                .map(|percent| (percent / 100.0).clamp(0.0, 1.0) as f32);
            let row = div()
                .id("sess-context")
                .min_h(theme.ui_px(SESSION_DETAILS_ROW_H))
                .px(DynamicSpacing::Base12.px(&theme))
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme));
            let row = match usage {
                Some(usage) => {
                    let tokens =
                        usage
                            .tokens
                            .map(crate::context_meter::format_tokens)
                            .map(|used| {
                                format!(
                                    "{used} / {}",
                                    crate::context_meter::format_tokens(usage.context_window)
                                )
                            });
                    row.child(Self::context_bar(fraction, theme))
                        .child(Self::details_label(
                            crate::context_meter::format_percent(usage).unwrap_or_default(),
                            theme,
                        ))
                        .children(tokens.map(|tokens| Self::details_meta(tokens, theme)))
                }
                None => row.child(Self::details_meta_left(tr!("session.no_usage"), theme)),
            };
            Self::details_section(tr!("session.context"), true, theme).child(row)
        };

        // ── Activity ── what crossed the wire, counted from the transcript:
        // prompts sent, replies received, tool calls and how many failed.
        let activity = self.transcript.activity_counts();
        let activity_section = (activity.sent + activity.received > 0).then(|| {
            let failed = (activity.failed_tools > 0).then(|| {
                (
                    tr!("session.failed_count", count = activity.failed_tools),
                    theme.error,
                )
            });
            Self::details_section(tr!("session.activity"), true, theme)
                .child(Self::details_stat(
                    "sess-sent",
                    tr!("session.prompts_sent"),
                    activity.sent.to_string(),
                    None,
                    theme,
                ))
                .child(Self::details_stat(
                    "sess-received",
                    tr!("session.replies_received"),
                    activity.received.to_string(),
                    None,
                    theme,
                ))
                .child(Self::details_stat(
                    "sess-tool-calls",
                    tr!("usage.stat_tool_calls"),
                    activity.tool_calls.to_string(),
                    failed,
                    theme,
                ))
        });

        // ── Usage ── the session's running token and cost totals from pi's
        // `get_session_stats`. Absent until pi reports them; a model with no
        // cost table leaves the Cost row out rather than showing $0.
        let usage_section = self.session_usage.as_ref().map(|usage| {
            let tokens = crate::context_meter::format_tokens;
            Self::details_section(tr!("session.usage"), true, theme)
                .child(Self::details_stat(
                    "sess-usage-input",
                    tr!("context_meter.input"),
                    tokens(usage.input),
                    None,
                    theme,
                ))
                .child(Self::details_stat(
                    "sess-usage-output",
                    tr!("context_meter.output"),
                    tokens(usage.output),
                    None,
                    theme,
                ))
                .when(usage.cache_read + usage.cache_write > 0, |section| {
                    section
                        .child(Self::details_stat(
                            "sess-usage-cache-read",
                            tr!("context_meter.cache_read"),
                            tokens(usage.cache_read),
                            None,
                            theme,
                        ))
                        .child(Self::details_stat(
                            "sess-usage-cache-write",
                            tr!("context_meter.cache_write"),
                            tokens(usage.cache_write),
                            None,
                            theme,
                        ))
                })
                .children(usage.cost.map(|cost| {
                    Self::details_stat(
                        "sess-usage-cost",
                        tr!("context_meter.cost"),
                        crate::context_meter::format_cost(cost),
                        None,
                        theme,
                    )
                }))
        });

        // ── Changes ── the working tree's counts with the two places they
        // lead: Review beside the chat, and the Git page to commit. A remote
        // session has no local tree, so the section is left out.
        let changes_section = self.remote.is_none().then(|| {
            let dirty = self.added > 0 || self.removed > 0;
            let action = |id: &'static str, label: String, open_git: bool| {
                let this = this.clone();
                Button::keyed(gpui::ElementId::Name(id.into()), ButtonVariant::Outline)
                    .label(label)
                    .on_click(&theme, move |_, _, cx| {
                        this.update(cx, |app, cx| {
                            if open_git {
                                app.open_git(cx);
                            } else {
                                app.open_review(cx);
                            }
                            cx.notify();
                        });
                    })
                    .debug_selector(move || id.to_string())
                    .into_any_element()
            };
            let counts = if dirty {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(DynamicSpacing::Base06.px(&theme))
                    .text_size(TextSize::Small.px(&theme))
                    .font_family(theme::code_font_family())
                    .child(
                        div()
                            .text_color(theme.success)
                            .child(format!("+{}", self.added)),
                    )
                    .child(
                        div()
                            .text_color(theme.error)
                            .child(format!("−{}", self.removed)),
                    )
                    .into_any_element()
            } else {
                Self::details_meta_left(tr!("sidepane.no_changes"), theme).into_any_element()
            };
            Self::details_section(tr!("git_panel.section_changes"), true, theme).child(
                // Wraps rather than clips: at a large UI font or with longer
                // translated labels the actions drop under the counts.
                div()
                    .min_h(theme.ui_px(SESSION_DETAILS_ROW_H + 4.))
                    .px(DynamicSpacing::Base12.px(&theme))
                    .py(DynamicSpacing::Base02.px(&theme))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(DynamicSpacing::Base08.px(&theme))
                    .child(icon(
                        "icons/file-diff.svg",
                        IconSize::Small.px(&theme),
                        theme.text_muted,
                    ))
                    .child(counts)
                    .child(action("sess-review", tr!("sidepane.review"), false))
                    .children(dirty.then(|| action("sess-commit", tr!("git_panel.commit"), true))),
            )
        });

        // ── Identifiers ── what a bug report or a script needs, each with
        // its own copy button.
        let identifiers = (!session_id.is_empty()).then(|| {
            Self::details_section(tr!("session.details"), true, theme)
                .child(self.session_detail_row(0, &tr!("session.detail_id"), &session_id, theme))
                .child(self.session_detail_row(
                    1,
                    &tr!("session.detail_file"),
                    &session_file,
                    theme,
                ))
        });

        let body = div()
            .id("session-details-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(
                Self::details_section(tr!("session.section_session"), false, theme)
                    .children(no_session)
                    .children(name_block),
            )
            .child(environment.border_t_1().border_color(theme.hairline_subtle()))
            .child(model_section)
            .child(context_section)
            .children(activity_section)
            .children(usage_section)
            .children(changes_section)
            .children(identifiers)
            .child(div().flex_none().h(DynamicSpacing::Base08.px(&theme)));

        // The dock reads as a rounded card beside the chat, like the Explorer:
        // the card gutter beside the chat, at the window's right edge and at
        // its bottom, then a flat surface with a hairline — glass over a
        // full-window wallpaper, like the pages.
        let gutter = crate::theme::tokens::panel::gutter(&theme);
        div()
            .id("session-details-panel")
            .debug_selector(|| "session-details-panel".into())
            .flex_none()
            .w(px(SESSION_DETAILS_GUTTER + SESSION_DETAILS_W))
            .h_full()
            .pl(gutter)
            .pr(gutter)
            .pb(gutter)
            .flex()
            .flex_col()
            .min_h_0()
            .font_family(theme::ui_font_family())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(theme.surface)
                    .overflow_hidden()
                    .dock_card(
                        &theme,
                        div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .child(header)
                            .child(body),
                    ),
            )
            .into_any_element()
    }

    /// The top-bar quota chip: the rolling 5-hour limit of the provider the
    /// active model is using — provider mark, window label, percentage, and
    /// a context-style ring gauge — falling back to that provider's
    /// most-constrained window or balance, then to the account that will run
    /// out first. It stays provider-independent: everything comes from the
    /// normalized [`QuotaReport`] list, so a new adapter needs no UI change.
    /// `None` (hidden) when pi lacks `quota.*` or nothing has been reported.
    pub(super) fn render_quota_chip(
        &self,
        compact: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        // The chip is the only way into the usage popover, and the popover now
        // carries the MCP status pane too. Render it when either side has
        // something to show, so an MCP-only setup is not left without the
        // control. `None` (hidden) when pi lacks `quota.*` and no MCP server
        // is configured.
        let mcp_chip = self.mcp_chip_parts(*theme::get(cx));
        if self.quota.usage_reports(&self.model_provider).is_empty() && mcp_chip.is_none() {
            return None;
        }
        let theme = *theme::get(cx);

        // A top-bar chip like its neighbours: the meter's ink rests on the
        // titlebar, and the hover/open state lifts it onto the shared chip
        // glass (fill, stronger border), so the whole row reads as one quiet
        // instrument line until the pointer reaches it.
        let mut chip = press(header_chip(
            div()
                .id("top-quota")
                .debug_selector(|| "top-quota".to_string())
                .group(BUTTON_GROUP)
                .relative()
                .h(px(HEADER_CTRL_H))
                // A Medium button's padding; the left keeps its extra 2px.
                .pl(ButtonSize::Medium.padding_x(&theme) + DynamicSpacing::Base02.px(&theme))
                .pr(ButtonSize::Medium.padding_x(&theme))
                // The quota meter is a header chip: it takes the
                // same button radius as the rest of the top-bar controls.
                .rounded(header_ctrl_radius(&theme))
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base06.px(&theme))
                .cursor_pointer(),
            &theme,
        ))
        .when(self.quota_popup_open, |s| header_lift(s, &theme))
        .on_mouse_up(MouseButton::Left, cx.listener(Self::on_quota_click))
        .children(self.render_quota_popup(cx));

        // Hairline between the account identity and the meter block: the
        // two halves of the chip answer different questions (whose usage /
        // how much is left) and deserve a visible seam.
        let divider = || div().flex_none().w(px(1.)).h(px(13.)).bg(theme.hairline());

        // The provider mark anchors every headline: the meter is only
        // truthful if the account it belongs to is identified beside it. The
        // mark alone keeps the status row short; its tooltip names the
        // provider, and the popover's cards spell every name out.
        let provider_head = |report: &QuotaReport| {
            div()
                .id("status-quota-provider")
                .debug_selector(|| "status-quota-provider".to_string())
                .flex()
                .items_center()
                .tip(providers::provider_display_name(&report.provider))
                .child(icon_dyn(
                    provider_icon(&report.provider),
                    IconSize::XSmall.px(&theme),
                    provider_mark_color(&report.provider, &theme, theme.text_muted),
                ))
        };

        match self.quota.headline(&self.model_provider) {
            QuotaHeadline::Window { report, window } => {
                chip = chip.child(provider_head(report)).child(divider());
                // Drop the window label when the title bar is tight so the
                // session name still has room to truncate instead of colliding.
                if !compact {
                    chip = chip.child(
                        div()
                            .max_w(px(72.))
                            .truncate()
                            .text_size(TextSize::XSmall.px(&theme))
                            .text_color(theme.text_muted)
                            .child(if is_five_hour_window(window) {
                                "5h".to_string()
                            } else {
                                window.label.clone()
                            }),
                    );
                }
                if let Some(fraction) = window.fraction() {
                    // Tabular figures keep the number from jittering as
                    // usage ticks during a run. Like the context meter beside
                    // it, the chip stays neutral with room to spare and takes
                    // amber, then red, as the window runs out — colour
                    // appearing is the signal. The popover keeps the full
                    // green → amber → red scale for its per-window meters.
                    let tint = if fraction >= QUOTA_WARN_FRACTION {
                        quota_tint(fraction, theme)
                    } else {
                        theme.text_secondary
                    };
                    chip = chip
                        .child(
                            div()
                                .font(crate::usage::view::num_font())
                                .text_size(TextSize::Small.px(&theme))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(tint)
                                .child(format!("{}%", (fraction * 100.0).round() as i32)),
                        )
                        .child(context_ring(
                            fraction,
                            tint,
                            crate::context_meter::ring_track(Some(fraction), &theme),
                        ));
                }
            }
            // A balance-only account (DeepSeek, OpenRouter) has no window to
            // meter; the amount is the whole story.
            QuotaHeadline::Balance { report, balance } => {
                let text = if balance.currency.is_empty() {
                    quota_amount(balance.amount)
                } else {
                    format!("{} {}", quota_amount(balance.amount), balance.currency)
                };
                chip = chip.child(provider_head(report)).child(divider()).child(
                    div()
                        .font(crate::usage::view::num_font())
                        .text_size(TextSize::Small.px(&theme))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child(text),
                );
            }
            // Nothing metered anywhere (notes, errors): the chip keeps the
            // popover reachable. With MCP servers configured it becomes the
            // MCP status chip — the pane behind it is the only place their
            // state is visible from the top bar.
            QuotaHeadline::Quiet => match mcp_chip {
                Some((dot, label)) => {
                    chip = chip
                        .child(icon(
                            "icons/tools/mcp.svg",
                            IconSize::Small.px(&theme),
                            theme.text_secondary,
                        ))
                        .child(div().size(px(6.)).rounded_full().bg(dot))
                        .child(
                            div()
                                .text_size(TextSize::Small.px(&theme))
                                .text_color(theme.text_secondary)
                                .child(label),
                        );
                }
                None => {
                    chip = chip
                        .child(icon(
                            "icons/spark.svg",
                            IconSize::Small.px(&theme),
                            theme.text_secondary,
                        ))
                        .child(
                            div()
                                .text_size(TextSize::Small.px(&theme))
                                .text_color(theme.text_secondary)
                                .child(tr!("session.usage")),
                        );
                }
            },
        }

        Some(chip.into_any_element())
    }

    /// The quota popover: every connected provider's windows and balances,
    /// grouped by provider and read from the normalized model. Rendered only
    /// while open; anchored under the chip.
    pub(super) fn render_quota_popup(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.quota_popup_open {
            return None;
        }
        let theme = theme::get(cx).for_floating();
        let this = cx.entity();

        let reports = self.quota.usage_reports(&self.model_provider);
        // The user's hide list only shapes the popover; Settings still shows
        // every connected provider. Split once so the header count and the
        // "Hidden" group agree, and so a hidden provider is one click back.
        // The list is account-keyed, so one entry hides a card collapsed to
        // either sibling id (`ollama` / `ollama-cloud`).
        let hidden = &self.hidden_quota_providers;
        let (visible, hidden_reports): (Vec<&QuotaReport>, Vec<&QuotaReport>) = reports
            .into_iter()
            .partition(|report| !hidden.contains(&report.provider));
        let count = visible.len();
        // One glyph that turns in place instead of swapping to a loader, so
        // the click never changes the control's shape. Active, it wears the
        // accent; idle, the shared hover group lifts its ink. Reduce Motion
        // keeps the spin off, but the accent still marks the active state.
        let refresh_icon = refresh_glyph(
            "quota-refresh-spin",
            ButtonSize::Medium.icon_size().px(&theme),
            self.quota_refreshing,
            theme.text_secondary,
            theme,
        );
        let refresh_button = IconButton::glyph("quota-refresh", refresh_icon)
            .size(ButtonSize::Medium)
            .tip(tr!("common.refresh"))
            .on_mouse_up(&theme, cx.listener(Self::on_quota_refresh));

        // Two panes in one popover: the original provider quotas and the MCP
        // server list. A segmented control keeps the switch in the header
        // without adding a row (the body cap math below depends on this
        // header's height).
        let tab = self.quota_popup_tab;
        let mut tabs = ButtonGroup::new(SegmentFill::Active).size(ButtonSize::Default);
        for candidate in QuotaPopupTab::ALL {
            let this = this.clone();
            tabs = tabs
                .segment(
                    ElementId::Name(format!("quota-tab-{}", candidate.as_str()).into()),
                    tr!(candidate.label_key()),
                    tab == candidate,
                    move |_, _, cx| {
                        this.update(cx, |app, cx| app.mcp_popup_tab(candidate, cx));
                    },
                )
                .selector(format!("quota-tab-chip-{}", candidate.as_str()));
        }
        let tabs = tabs.render(&theme);

        let header = div()
            .flex_none()
            .px(DynamicSpacing::Base12.px(&theme))
            .py(px(10.))
            .border_b_1()
            .border_color(theme.hairline())
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base08.px(&theme))
            .child(tabs)
            .child(div().flex_1())
            .child(match tab {
                QuotaPopupTab::Providers => div()
                    .flex()
                    .items_center()
                    .gap(DynamicSpacing::Base08.px(&theme))
                    .child(
                        div()
                            .text_size(TextSize::Small.px(&theme))
                            .text_color(theme.text_secondary)
                            .child(tr!("session.provider_count", count = count)),
                    )
                    .child(refresh_button)
                    .into_any_element(),
                QuotaPopupTab::Mcp => self.mcp_popup_summary(theme, this.clone(), cx),
            });

        // One card per provider, 8 px apart: the boundary between accounts
        // is what tells a glance which numbers belong together. The list is
        // the scroll region, content-sized up to the space the popover cap
        // leaves under the header. It must not lean on `flex_1`: inside the
        // deferred, anchored popover the available height is zero, where a
        // flexible child collapses and the cards get clipped instead (the
        // same reason the model picker's list carries its own `max_h`).
        // Ordinary children keep it independent of measured-layout sizing.
        let header_h = ButtonSize::Medium.height(&theme) + px(21.);
        let body_max_h = px(QUOTA_POPOVER_MAX_H) - header_h;
        let body: AnyElement = match tab {
            QuotaPopupTab::Providers => {
                let mut cards = div()
                    .id("quota-popup-body")
                    .debug_selector(|| "quota-popup-body".to_string())
                    .w_full()
                    .max_h(body_max_h)
                    .overflow_y_scroll()
                    .p(DynamicSpacing::Base08.px(&theme))
                    .flex()
                    .flex_col()
                    .gap(DynamicSpacing::Base08.px(&theme))
                    .children(visible.iter().map(|report| {
                        quota_provider_card(
                            self,
                            report,
                            theme,
                            false,
                            Some(self.quota_visibility_button(
                                canonical_provider(&report.provider),
                                false,
                                cx,
                            )),
                        )
                    }));
                if !hidden_reports.is_empty() {
                    cards = cards.child(self.quota_hidden_section(&hidden_reports, theme, cx));
                }
                if visible.is_empty() && hidden_reports.is_empty() {
                    cards = cards.child(self.quota_popup_empty(theme, this.clone()));
                }
                cards.into_any_element()
            }
            QuotaPopupTab::Mcp => self.mcp_popup_panel(theme, body_max_h, this.clone(), cx),
        };

        let popup = div()
            .debug_selector(|| "quota-popup".to_string())
            .w(px(QUOTA_POPOVER_W))
            .max_h(px(QUOTA_POPOVER_MAX_H))
            .font_family(theme::ui_font_family())
            .elevation_2(&theme)
            .flex()
            .flex_col()
            .overflow_hidden()
            // Clicks inside the card (the refresh button) must not bubble to
            // the chip that toggles this popover.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .dismiss_on_outside({
                let this = this.clone();
                move |_: &MouseDownEvent, _, cx: &mut App| {
                    this.update(cx, |app, cx| {
                        if app.quota_popup_open {
                            // Arm the click-through guard so this same
                            // click's mouse-up on the chip cannot
                            // immediately re-open the popover.
                            app.menu_dismissed_at.arm();
                            app.quota_popup_open = false;
                            cx.notify();
                        }
                    });
                }
            })
            .child(header)
            .child(body);

        // The chip sits in the top bar, so the popover hangs below it,
        // end-aligned with the chip's right edge.
        Some(
            dropdown_below(
                DropdownAlign::End,
                popover::MENU_OFFSET,
                popup,
                "anchored_popover-in-3",
                &theme,
            )
            .into_any_element(),
        )
    }

    /// The eye toggle on a provider card in the quota popover: hides
    /// the provider from the list, or restores one from the "Hidden" group.
    /// A Compact glyph so it sits inside a card header without inflating the
    /// row. The element id varies with the state so the visible and hidden
    /// forms never collide.
    fn quota_visibility_button(
        &self,
        provider: &str,
        hidden: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = *theme::get(cx);
        let (path, label) = if hidden {
            ("icons/eye.svg", tr!("session.show_provider"))
        } else {
            ("icons/eye-off.svg", tr!("session.hide_provider"))
        };
        let id = SharedString::from(format!(
            "quota-{}-{provider}",
            if hidden { "show" } else { "hide" }
        ));
        // The toggle names the account it hides, not the active model's id:
        // both Ollama ids share one card, so both store the same entry.
        let selector = id.to_string();
        let provider = provider.to_string();
        IconButton::new(id, path)
            .size(ButtonSize::Compact)
            .tip(label.clone())
            .on_mouse_up(
                &theme,
                cx.listener(
                    move |this: &mut Self,
                          _: &MouseUpEvent,
                          _: &mut Window,
                          cx: &mut Context<Self>| {
                        this.hidden_quota_providers.toggle(&provider);
                        this.hidden_quota_providers.persist();
                        cx.notify();
                    },
                ),
            )
            .debug_selector(move || selector.clone())
            .into_any_element()
    }

    /// The Providers pane with nothing to show (no quota reports yet, or a
    /// pi without `quota.*`). Points at the other pane rather than sitting
    /// empty — the chip that opened it is the MCP status chip in that case.
    fn quota_popup_empty(&self, theme: Theme, this: Entity<OrbitApp>) -> AnyElement {
        div()
            .w_full()
            .py(DynamicSpacing::Base16.px(&theme))
            .flex()
            .flex_col()
            .items_center()
            .gap(DynamicSpacing::Base06.px(&theme))
            .child(icon(
                "icons/spark.svg",
                IconSize::Medium.px(&theme),
                theme.text_muted,
            ))
            .child(
                div()
                    .text_size(TextSize::Small.px(&theme))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_primary)
                    .child(tr!("session.no_provider_usage")),
            )
            .child(
                Button::keyed("quota-empty-mcp", ButtonVariant::Primary)
.size(ButtonSize::Compact)
.render(&theme)
                    .debug_selector(|| "quota-empty-mcp".to_string())
                    .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                        this.update(cx, |app, cx| {
                            app.mcp_popup_tab(QuotaPopupTab::Mcp, cx);
                        });
                    })
                    .child(tr!("session.show_mcp_servers")),
            )
            .into_any_element()
    }

    /// The folded "Hidden" group at the foot of the top-bar quota popover.
    /// Lists the providers the user removed from the list, each with a restore
    /// button, so hiding is a one-click round trip rather than a config hunt.
    /// A header row carries the count and folds the group.
    fn quota_hidden_section(
        &self,
        reports: &[&QuotaReport],
        theme: Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let open = self.quota_hidden_open;
        let chevron = if open {
            "icons/chevron-down.svg"
        } else {
            "icons/chevron-right.svg"
        };
        let mut group = div()
            .debug_selector(|| "quota-hidden".to_string())
            .w_full()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base08.px(&theme))
            .child(
                div()
                    .id("quota-hidden-toggle")
                    .debug_selector(|| "quota-hidden-toggle".to_string())
                    .w_full()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(DynamicSpacing::Base06.px(&theme))
                    .px(DynamicSpacing::Base04.px(&theme))
                    .py(px(2.))
                    .rounded(Radius::Medium.px(&theme))
                    .hover_state(&theme)
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::on_quota_hidden_toggle))
                    .child(icon(chevron, IconSize::XSmall.px(&theme), theme.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .text_size(TextSize::XSmall.px(&theme))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text_muted)
                            .child(tr!("session.hidden_providers", count = reports.len())),
                    ),
            );
        if open {
            group = group.children(reports.iter().map(|report| {
                div()
                    .w_full()
                    .opacity(HIDDEN_CARD_DIM)
                    .child(quota_provider_card(
                        self,
                        report,
                        theme,
                        true,
                        Some(self.quota_visibility_button(
                            canonical_provider(&report.provider),
                            true,
                            cx,
                        )),
                    ))
            }));
        }
        group.into_any_element()
    }

    /// Re-fetch account quota on demand from the popover's refresh button.
    /// Sends `quota.list` (the patched-pi path) and drains any bridge snapshot
    /// that has already landed, so the bridge path is not gated on the slow
    /// entry poll. The spinner turns until the reply lands — held for at least
    /// [`QUOTA_REFRESH_MIN_SPIN`] — or [`QUOTA_REFRESH_TIMEOUT`] lapses.
    pub(super) fn quota_refresh(&mut self, cx: &mut Context<Self>) {
        if self.quota_refreshing {
            return;
        }
        self.quota_refreshing = true;
        self.quota_refresh_started = Some(Instant::now());
        self.refresh_quota();
        self.quota_entries_next_poll = Instant::now();
        self.poll_quota_entries();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(QUOTA_REFRESH_TIMEOUT).await;
            let _ = this.update(cx, |app, cx| {
                if app.quota_refreshing {
                    app.quota_refreshing = false;
                    app.quota_refresh_started = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// End a manual refresh once its spin has been visible for
    /// [`QUOTA_REFRESH_MIN_SPIN`]. A reply that beats that floor schedules the
    /// remainder instead of snapping the spinner away.
    pub(super) fn finish_quota_refresh(&mut self, cx: &mut Context<Self>) {
        if !self.quota_refreshing {
            return;
        }
        let elapsed = self
            .quota_refresh_started
            .map(|started| started.elapsed())
            .unwrap_or(QUOTA_REFRESH_MIN_SPIN);
        if elapsed >= QUOTA_REFRESH_MIN_SPIN {
            self.quota_refreshing = false;
            self.quota_refresh_started = None;
            cx.notify();
            return;
        }
        let wait = QUOTA_REFRESH_MIN_SPIN - elapsed;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |app, cx| {
                if app.quota_refreshing {
                    app.quota_refreshing = false;
                    app.quota_refresh_started = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Click handler for the popover's refresh button.
    pub(super) fn on_quota_refresh(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The header's control is contextual: it probes MCP while the MCP
        // tab is showing, and re-reads provider quotas otherwise.
        if self.quota_popup_tab == QuotaPopupTab::Mcp {
            self.mcp_refresh(cx);
        } else {
            self.quota_refresh(cx);
        }
    }

    /// Toggle the top-bar quota popover.
    pub(super) fn on_quota_click(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A dismissal from this same click's mouse-down must not
        // immediately re-open (see `toggle_workspace_menu`).
        if self.menu_dismissed_at.swallows() {
            return;
        }
        self.toggle_quota_popup(cx);
    }

    /// Open or close the top-bar usage popover. Opening picks the pane that
    /// matches the chip the user clicked: when the chip is showing the MCP
    /// status chip (nothing metered), the popover opens on the MCP pane
    /// instead of an empty provider list.
    pub(super) fn toggle_quota_popup(&mut self, cx: &mut Context<Self>) {
        self.quota_popup_open = !self.quota_popup_open;
        if self.quota_popup_open {
            let theme = *theme::get(cx);
            let quiet = matches!(
                self.quota.headline(&self.model_provider),
                QuotaHeadline::Quiet
            );
            if quiet && self.mcp_chip_parts(theme).is_some() {
                self.quota_popup_tab = QuotaPopupTab::Mcp;
            }
        }
        cx.notify();
    }

    /// Fold or unfold the popover's "Hidden" provider group.
    pub(super) fn on_quota_hidden_toggle(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.quota_hidden_open = !self.quota_hidden_open;
        cx.notify();
    }

    /// A read-only identifier row in the session-details popover, with a copy
    /// affordance that copies `value` to the clipboard.
    pub(super) fn session_detail_row(
        &self,
        ix: usize,
        label: &str,
        value: &str,
        theme: Theme,
    ) -> impl IntoElement + use<> {
        let label = label.to_string();
        let value = value.to_string();
        let v = value.clone();
        div()
            .px(DynamicSpacing::Base12.px(&theme))
            .py(DynamicSpacing::Base06.px(&theme))
            .flex()
            .items_start()
            .gap(DynamicSpacing::Base08.px(&theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(DynamicSpacing::Base02.px(&theme))
                    .child(
                        div()
                            .text_size(TextSize::Small.px(&theme))
                            .text_color(theme.text_muted)
                            .child(label),
                    )
                    // An id or a path is code: the code face, wrapped in full.
                    // Truncating it cut off the tail — the file name, the
                    // last id digits — which is the part that tells two apart.
                    .child(
                        div()
                            .debug_selector(move || format!("sess-detail-value-{ix}"))
                            .w_full()
                            .min_w_0()
                            .font_family(theme::code_font_family())
                            .text_size(theme.code_px(12.))
                            .line_height(theme.code_px(17.))
                            .text_color(theme.text_primary)
                            .whitespace_normal()
                            .child(if value.is_empty() {
                                "—".to_string()
                            } else {
                                value
                            }),
                    ),
            )
            .child(
                IconButton::new(("sess-copy", ix), "icons/copy.svg")
                    .size(ButtonSize::Compact)
                    .ink(theme.text_muted)
                    .tip(tr!("common.copy"))
                    .on_click(&theme, move |_, _window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(v.clone()));
                    }),
            )
    }

    pub(super) fn render_approval_history(
        &self,
        theme: Theme,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        use super::approval_history::{CommandPayload, Disposition, HumanChoice, PAGE_SIZE};

        let mut section = div()
            .w_full()
            .min_w_0()
            .overflow_x_hidden()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base06.px(&theme));
        let unavailable = self.client.is_none() || !self.runtime.alive;
        if self.session_id.is_none() {
            let status = if unavailable {
                tr!("approval.history_unavailable")
            } else if self.current_session_path.is_some() {
                tr!("approval.history_loading")
            } else {
                tr!("approval.history_empty")
            };
            return section.child(
                div()
                    .px(DynamicSpacing::Base12.px(&theme))
                    .text_size(TextSize::Small.px(&theme))
                    .text_color(theme.text_muted)
                    .child(status),
            );
        }
        let history = &self.approval_history;
        let unavailable = unavailable || history.unavailable;
        let status = match (history.rows.is_empty(), unavailable, history.received) {
            (false, true, _) => Some(tr!("approval.history_stale")),
            (true, true, _) => Some(tr!("approval.history_unavailable")),
            (true, false, true) => Some(tr!("approval.history_empty")),
            (true, false, false) => Some(tr!("approval.history_loading")),
            (false, false, _) => None,
        };
        if let Some(message) = status {
            section = section.child(
                div()
                    .px(DynamicSpacing::Base12.px(&theme))
                    .text_size(TextSize::Small.px(&theme))
                    .text_color(if unavailable {
                        theme.text_secondary
                    } else {
                        theme.text_muted
                    })
                    .child(message),
            );
        }
        if history.rows.is_empty() {
            return section;
        }

        let rows = history.visible_rows();
        let start = history.page.saturating_mul(PAGE_SIZE).min(rows.len());
        let end = start.saturating_add(PAGE_SIZE).min(rows.len());
        for &(index, record) in &rows[start..end] {
            let disposition = match record.disposition {
                Disposition::AutoAllowed => tr!("approval.history_auto_allowed"),
                Disposition::Pending => tr!("approval.history_pending"),
                Disposition::Manual => tr!("approval.history_manual"),
                Disposition::Cancelled => tr!("approval.history_cancelled"),
                Disposition::Superseded => tr!("approval.history_superseded"),
            };
            let human = record.human.as_ref().map(|choice| match choice {
                HumanChoice::AllowOnce => tr!("approval.history_allow_once"),
                HumanChoice::AlwaysAllow => tr!("approval.history_always_allow"),
                HumanChoice::Deny => tr!("approval.history_denied"),
            });
            let meta = |text: String| {
                div()
                    .whitespace_normal()
                    .text_color(theme.text_muted)
                    .child(text)
            };
            let subject = record.tool.clone().unwrap_or_else(|| record.family.label());
            let family = if record.child {
                if let Some(agent) = &record.agent {
                    format!("{agent} · {subject}")
                } else {
                    tr!("approval.history_child", family = subject)
                }
            } else {
                subject
            };
            let payload_heading = if record.family == crate::permissions::Target::Exec {
                tr!("transcript.command")
            } else {
                tr!("mcp.arguments")
            };
            section = section.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(DynamicSpacing::Base02.px(&theme))
                    .px(DynamicSpacing::Base12.px(&theme))
                    .py(DynamicSpacing::Base06.px(&theme))
                    .text_size(TextSize::Small.px(&theme))
                    .text_color(theme.text_primary)
                    .child(format!("{family} · {disposition}"))
                    .children(record.model.as_ref().map(|(provider, id)| {
                        let model = format!("{provider} / {id}");
                        let reviewer_step = if record.review_superseded {
                            tr!("approval.history_superseded")
                        } else if matches!(record.disposition, Disposition::AutoAllowed) {
                            tr!("approval.history_auto_allowed")
                        } else {
                            record.reason.as_ref().map_or_else(
                                || tr!("approval.history_manual"),
                                |reason| reason.label(),
                            )
                        };
                        meta(format!("{model} · {reviewer_step}"))
                    }))
                    .children(human.map(|choice| {
                        if record.model.is_some() {
                            meta(format!("→ {choice}"))
                        } else {
                            meta(choice)
                        }
                    }))
                    .children(record.reason.as_ref().filter(|_| record.model.is_none()).map(|reason| meta(reason.label())))
                    .children(record.approval_id.as_ref().zip(record.opinion.as_ref()).map(|(id, opinion)| {
                        let expanded = history.expanded_opinion.as_ref() == Some(id);
                        let this = cx.entity();
                        let id = id.clone();
                        div()
                            .child(Self::name_action_button(
                                "approval-history-opinion", tr!("approval.history_opinion"), false, theme,
                                move |_, cx| {
                                    this.update(cx, |app, cx| {
                                        let selected = &mut app.approval_history.expanded_opinion;
                                        *selected = (selected.as_ref() != Some(&id)).then(|| id.clone());
                                        cx.notify();
                                    });
                                },
                            ))
                            .id(("approval-history-entry-opinion", index))
                            .w_full()
                            .min_w_0()
                            .when(expanded, |row| {
                                row.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_normal()
                                        .child(gpui::StyledText::new(opinion.clone())),
                                )
                            })
                    }))
                    .child(meta(record.timestamp.clone()))
                    .children(record.command.as_ref().map(|command| {
                        let payload = match command {
                            CommandPayload::Text(text) => div()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .font_family(crate::theme::code_font_family())
                                .child(gpui::StyledText::new(text.clone())),
                            CommandPayload::Omitted => meta("[…]".into()),
                        };
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .gap(DynamicSpacing::Base02.px(&theme))
                            .p(DynamicSpacing::Base06.px(&theme))
                            .rounded(Radius::Small.px(&theme))
                            .bg(theme.surface_secondary)
                            .child(meta(payload_heading.clone()))
                            .child(payload)
                    })),
            );
        }

        let this = cx.entity();
        let page_button = |id, label, page| {
            let this = this.clone();
            Self::name_action_button(id, label, false, theme, move |_, cx| {
                this.update(cx, |app, cx| {
                    app.approval_history.page = page;
                    cx.notify();
                });
            })
        };
        if history.page > 0 || end < rows.len() {
            section = section.child(
                div()
                    .px(DynamicSpacing::Base12.px(&theme))
                    .flex()
                    .flex_wrap()
                    .gap(DynamicSpacing::Base06.px(&theme))
                    .children((history.page > 0).then(|| {
                        page_button(
                            "approval-history-newer",
                            tr!("approval.history_newer"),
                            history.page - 1,
                        )
                    }))
                    .children((end < rows.len()).then(|| {
                        page_button(
                            "approval-history-older",
                            tr!("approval.history_older"),
                            history.page + 1,
                        )
                    })),
            );
        }
        section
    }

    /// The rename row's text buttons at the panel's one control size:
    /// `primary` takes the action fill (Update), the other is the quiet
    /// bordered secondary (Cancel).
    fn name_action_button(
        id: &'static str,
        label: String,
        primary: bool,
        theme: Theme,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let variant = if primary {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Outline
        };
        Button::new(id, variant)
            .size(ButtonSize::Default)
            .label(label)
            .faded(&theme, move |button| {
                button
                    .debug_selector(move || id.to_string())
                    .flex_none()
                    .text_size(TextSize::Small.px(&theme))
                    .on_click(move |_, window, cx| on_click(window, cx))
            })
    }

    /// One titled group of the session-details panel. `rule` draws the
    /// quiet hairline that separates it from the group above.
    fn details_section(title: String, rule: bool, theme: Theme) -> Div {
        div()
            .flex_none()
            .flex()
            .flex_col()
            .pt(DynamicSpacing::Base12.px(&theme))
            .pb(DynamicSpacing::Base06.px(&theme))
            .when(rule, |section| {
                section.border_t_1().border_color(theme.hairline_subtle())
            })
            .child(
                div()
                    .px(DynamicSpacing::Base12.px(&theme))
                    .pb(DynamicSpacing::Base06.px(&theme))
                    .text_size(TextSize::Small.px(&theme))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_secondary)
                    .child(title),
            )
    }

    /// An inspector row: glyph, primary label, and a muted trailing value
    /// that truncates first so the label stays readable.
    pub(super) fn details_row(
        id: &'static str,
        glyph: &'static str,
        label: String,
        meta: Option<String>,
        theme: Theme,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .min_h(theme.ui_px(SESSION_DETAILS_ROW_H))
            .px(DynamicSpacing::Base12.px(&theme))
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base08.px(&theme))
            .child(icon(glyph, IconSize::Small.px(&theme), theme.text_muted))
            .child(Self::details_label(label, theme))
            .children(meta.map(|meta| Self::details_meta(meta, theme)))
    }

    /// A figure row: a muted label leading and the value trailing in
    /// tabular figures, so a column of numbers lines up on its last digit.
    /// `note` is an optional trailing qualifier in its own tone (a failure
    /// count in the error ink).
    fn details_stat(
        id: &'static str,
        label: String,
        value: String,
        note: Option<(String, Hsla)>,
        theme: Theme,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .min_h(theme.ui_px(SESSION_DETAILS_STAT_H))
            .px(DynamicSpacing::Base12.px(&theme))
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base08.px(&theme))
            .text_size(TextSize::Small.px(&theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_muted)
                    .child(label),
            )
            .children(note.map(|(note, ink)| {
                div()
                    .flex_none()
                    .font(crate::ui::style::text::num_font())
                    .text_color(ink)
                    .child(note)
            }))
            .child(
                div()
                    .flex_none()
                    .font(crate::ui::style::text::num_font())
                    .text_color(theme.text_primary)
                    .child(value),
            )
    }

    fn details_label(text: String, theme: Theme) -> Div {
        div()
            .flex_shrink_0()
            .max_w(px(SESSION_DETAILS_W * 0.6))
            .truncate()
            .text_size(TextSize::Small.px(&theme))
            .text_color(theme.text_primary)
            .child(text)
    }

    /// The trailing value: right-aligned, muted, and the first to give way.
    fn details_meta(text: String, theme: Theme) -> Div {
        div().flex_1().min_w_0().flex().justify_end().child(
            div()
                .min_w_0()
                .truncate()
                .text_size(TextSize::Small.px(&theme))
                .text_color(theme.text_muted)
                .child(text),
        )
    }

    /// A muted note that fills a row on its own ("No changes").
    fn details_meta_left(text: String, theme: Theme) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(TextSize::Small.px(&theme))
            .text_color(theme.text_muted)
            .child(text)
    }

    /// The context row's meter: a short track filled to the used fraction in
    /// the composer ring's colours, escalating to warning and error.
    fn context_bar(fraction: Option<f32>, theme: Theme) -> Div {
        let width = 44.;
        let fill = crate::context_meter::fill_color(fraction, &theme);
        div()
            .flex_none()
            .w(px(width))
            .h(px(4.))
            .rounded_full()
            .bg(crate::context_meter::ring_track(fraction, &theme))
            .overflow_hidden()
            .child(
                div()
                    .h_full()
                    .rounded_full()
                    .w(px(width * fraction.unwrap_or(0.)))
                    .bg(fill),
            )
    }

    pub(super) fn on_toggle_sidebar(
        &mut self,
        _: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(window, cx);
        cx.notify();
    }

    /// The keyboard/menu route to the sidebar toggle (cmd/ctrl-b, View ▸
    /// Toggle Sidebar). Shares [`Self::toggle_sidebar`] with the titlebar
    /// button, so both slide the same panel.
    pub(super) fn on_toggle_sidebar_action(
        &mut self,
        _: &crate::ToggleSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(window, cx);
        cx.notify();
    }

    /// Flip the sessions sidebar. The render drives its slide from the panel's
    /// own open state (`motion::panel::slide`), so the change is all this has to
    /// commit. Hiding the sidebar while it holds keyboard focus hands focus back
    /// to the composer — a clipped column must never swallow typing.
    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = window.focused(cx) == Some(self.sidebar_focus.clone());
        self.sidebar_visible = !self.sidebar_visible;
        if !self.sidebar_visible {
            self.sidebar_cursor = None;
            if had_focus {
                self.input.read(cx).focus(window);
            }
        }
        self.record_arrangement(cx);
    }

    /// The clean top-bar chip: flip the right dock, opening Review. The dirty
    /// `+N −N` state never reaches here; it opens the Git page's Changes tab.
    pub(super) fn on_toggle_side_pane(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_side_pane(cx);
    }

    /// Flip the right dock, closing the Git page it shares the window with.
    /// Split from the click handler so it can be called without synthesizing
    /// an event.
    pub(super) fn toggle_side_pane(&mut self, cx: &mut Context<Self>) {
        if self.block_local_surface_for_remote() {
            cx.notify();
            return;
        }
        let pane_open = self.sidepane.read(cx).is_open();
        if pane_open && self.side_chat_selected() {
            self.activate_dock_tab(crate::right_dock::DockTab::Review, cx);
            return;
        }
        if !pane_open {
            if self.side_chat_selected() {
                self.activate_dock_tab(crate::right_dock::DockTab::Review, cx);
            }
            // Opening Review replaces the Git page, which shares the window.
            self.close_git_for_review(cx);
            // One right dock at a time.
            self.session_details_open = false;
        }
        self.sidepane.update(cx, |pane, cx| pane.toggle(cx));
        cx.notify();
    }

    /// Flip the bottom terminal panel (cmd-j). Focus moves into the shell on
    /// open, so the next keystroke lands there rather than in the composer.
    pub(super) fn on_toggle_terminal(
        &mut self,
        _: &crate::ToggleTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_panel
            .update(cx, |panel, cx| panel.toggle(window, cx));
        cx.notify();
    }

    /// Open another shell tab in the current workspace (⌘T in the terminal).
    pub(super) fn on_new_terminal_tab(
        &mut self,
        _: &crate::NewTerminalTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_panel
            .update(cx, |panel, cx| panel.new_tab(window, cx));
        cx.notify();
    }

    /// Close the active terminal tab (⌘W in the terminal). Its shell gets
    /// SIGHUP; the panel closes when it was the last tab.
    pub(super) fn on_close_terminal_tab(
        &mut self,
        _: &crate::CloseTerminalTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_panel
            .update(cx, |panel, cx| panel.close_active_tab(window, cx));
        cx.notify();
    }

    /// Cycle terminal tabs (⌘⇧[ / ⌘⇧]). Wraps at the ends and does nothing
    /// with fewer than two tabs.
    pub(super) fn on_next_terminal_tab(
        &mut self,
        _: &crate::NextTerminalTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_panel
            .update(cx, |panel, cx| panel.cycle_tab(1, window, cx));
        cx.notify();
    }

    pub(super) fn on_prev_terminal_tab(
        &mut self,
        _: &crate::PrevTerminalTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_panel
            .update(cx, |panel, cx| panel.cycle_tab(-1, window, cx));
        cx.notify();
    }

    /// Switch the Git page's tab (⌘1–⌘6). A no-op unless the page is open, so
    /// the shortcuts never surprise a chat session.
    pub(super) fn on_git_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_open {
            self.git_panel
                .update(cx, |panel, cx| panel.set_tab(index, cx));
            // A tab with a keyboard list takes focus, so ↑/↓ and Enter work
            // straight after the shortcut.
            if let Some(list) = self.git_panel.read(cx).list_focus_handle() {
                window.focus(&list);
            }
        }
    }

    /// Flip the left project-panel dock (⌘⇧E / Ctrl+Shift+E).
    pub(super) fn on_toggle_project_panel(
        &mut self,
        _: &crate::ToggleProjectPanel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_project_panel(cx);
    }

    pub(super) fn toggle_project_panel(&mut self, cx: &mut Context<Self>) {
        if self.block_local_surface_for_remote() {
            cx.notify();
            return;
        }
        let opening = !self.project_panel.read(cx).is_open();
        self.project_panel.update(cx, |panel, cx| panel.toggle(cx));
        if opening {
            // The Explorer and the Review pane are mutually exclusive right
            // docks: opening the tree closes Review — and the session details.
            self.sidepane.update(cx, |pane, cx| pane.close(cx));
            self.session_details_open = false;
        }
        cx.notify();
    }

    /// Open a workspace file in the Files surface — the project panel's open
    /// callback. One main-area page at a time, like Git and Usage. The panel
    /// passes the workspace-relative path for the toolbar label; the app must
    /// not re-read the panel here — this runs inside the panel's own listener,
    /// so the entity is already leased and `read` would abort.
    pub(super) fn open_file_in_viewer(
        &mut self,
        path: PathBuf,
        display: String,
        cx: &mut Context<Self>,
    ) {
        if self.guard_subagent_navigation(
            subagents_ui::SubagentAction::OpenFile(path.clone(), display.clone()),
            cx,
        ) {
            return;
        }
        self.settings_open = false;
        self.approval_history_open = false;
        self.git_open = false;
        self.usage_open = false;
        self.worktrees_open = false;
        self.file_viewer
            .update(cx, |viewer, cx| viewer.show(path, display, cx));
        self.sync_terminal_active(cx);
        cx.notify();
    }

    /// Run an Explorer file operation (new file/folder, rename, delete) on the
    /// background executor, then reconcile the tree and any open Files tabs.
    /// The panel only sends workspace-relative paths; everything that touches
    /// the filesystem happens here, off the UI thread.
    pub(super) fn on_file_op(
        &mut self,
        request: crate::explorer::FileOpRequest,
        cx: &mut Context<Self>,
    ) {
        use crate::explorer::{ops, walk, FileOpRequest};

        let Some(root) = self
            .current_workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
        else {
            self.toast_error(tr!("explorer.err_no_workspace"));
            cx.notify();
            return;
        };

        match request {
            FileOpRequest::NewFile { dir, name } => {
                let parent = walk::absolute(&root, &dir);
                let display_root = root.clone();
                let create = name.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { ops::create_file(&parent, &create) })
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        match result {
                            Ok(path) => {
                                app.clear_explorer_notice(cx);
                                app.project_panel
                                    .update(cx, |panel, cx| panel.mark_stale(cx));
                                app.invalidate_index(true, cx);
                                let display = relative_display(&display_root, &path);
                                app.open_file_in_viewer(path, display, cx);
                                app.toast_success(tr!("explorer.created_file", name = name));
                            }
                            Err(error) => app.explorer_op_error(&error, cx),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            FileOpRequest::NewFolder { dir, name } => {
                let parent = walk::absolute(&root, &dir);
                let create = name.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { ops::create_dir(&parent, &create) })
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        match result {
                            Ok(_) => {
                                app.clear_explorer_notice(cx);
                                app.project_panel
                                    .update(cx, |panel, cx| panel.mark_stale(cx));
                                app.invalidate_index(true, cx);
                                app.toast_success(tr!("explorer.created_folder", name = name));
                            }
                            Err(error) => app.explorer_op_error(&error, cx),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            FileOpRequest::Rename { path, name } => {
                let target = walk::absolute(&root, &path);
                if self.file_viewer.read(cx).has_dirty_under(&target) {
                    self.toast_warning(tr!("explorer.err_unsaved"));
                    cx.notify();
                    return;
                }
                let display_root = root.clone();
                let old_display = path.clone();
                let rename_target = target.clone();
                let rename_name = name.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { ops::rename(&rename_target, &rename_name) })
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        match result {
                            Ok(new_path) => {
                                let new_display = relative_display(&display_root, &new_path);
                                app.file_viewer.update(cx, |viewer, cx| {
                                    viewer.reconcile_rename(
                                        &target,
                                        &new_path,
                                        &old_display,
                                        &new_display,
                                        cx,
                                    )
                                });
                                app.clear_explorer_notice(cx);
                                app.project_panel
                                    .update(cx, |panel, cx| panel.mark_stale(cx));
                                app.invalidate_index(true, cx);
                                app.toast_success(tr!("explorer.renamed", name = name));
                            }
                            Err(error) => app.explorer_op_error(&error, cx),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            FileOpRequest::Delete { path, is_dir: _ } => {
                let target = walk::absolute(&root, &path);
                if self.file_viewer.read(cx).has_dirty_under(&target) {
                    self.toast_warning(tr!("explorer.err_unsaved"));
                    cx.notify();
                    return;
                }
                let name = path.rsplit('/').next().unwrap_or(path.as_str()).to_string();
                let trash_target = target.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { crate::platform::trash_path(&trash_target) })
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        match result {
                            Ok(()) => {
                                app.file_viewer
                                    .update(cx, |viewer, cx| viewer.close_under(&target, cx));
                                app.clear_explorer_notice(cx);
                                app.project_panel
                                    .update(cx, |panel, cx| panel.mark_stale(cx));
                                app.invalidate_index(true, cx);
                                app.toast_success(tr!("explorer.deleted", name = name));
                            }
                            Err(error) => {
                                let message = format!("{}: {error}", tr!("explorer.err_delete"));
                                app.project_panel
                                    .update(cx, |panel, cx| panel.set_notice(Some(message), cx));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    /// Clear the Explorer's operation-error strip.
    fn clear_explorer_notice(&mut self, cx: &mut Context<Self>) {
        self.project_panel
            .update(cx, |panel, cx| panel.set_notice(None, cx));
    }

    /// Surface a failed create/rename in the Explorer's notice strip.
    fn explorer_op_error(&mut self, error: &crate::explorer::ops::OpError, cx: &mut Context<Self>) {
        let message = error.message();
        self.project_panel
            .update(cx, |panel, cx| panel.set_notice(Some(message), cx));
    }

    /// Leave the Files surface and return to the chat.
    pub(super) fn close_files(&mut self, cx: &mut Context<Self>) {
        // Worktrees closes Files as part of claiming the main column.
        if self.worktrees_open {
            self.approval_history_open = false;
        }
        self.file_viewer.update(cx, |viewer, cx| viewer.hide(cx));
        self.sync_terminal_active(cx);
        cx.notify();
    }

    /// `cmd-w` while the Files surface owns the keyboard.
    pub(super) fn on_close_files(
        &mut self,
        _: &crate::CloseFiles,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_files(cx);
    }

    /// Hands the transcript's changed-files cards a way to open the side
    /// pane's Review tab on that run's **Last Turn** git diff (the pane lives
    /// in the app, the cards don't know that). Each card supplies its own turn
    /// number, not the latest turn at the time of the click.
    pub(super) fn review_opener(&self, cx: &Context<Self>) -> crate::transcript_view::ReviewOpener {
        let pane = self.sidepane.clone();
        let app = cx.entity().downgrade();
        Rc::new(move |turn, _window, cx| {
            // Resolve the selected card, never the latest turn at click time.
            let _ = app.update(cx, |app, cx| {
                app.push_turn_records(cx);
                app.close_git_for_review(cx);
                // The open latest turn's own checkpoint read lands when it
                // settles; everything else is read here, once.
                let latest_open = app.turns.open && app.turns.latest == Some(turn);
                let checkpoint_known = {
                    let pane = pane.read(cx);
                    pane.has_turn_checkpoint(turn) || pane.has_pending_turn_checkpoint(turn)
                };
                if app.turns.live.contains(&turn) && !latest_open && !checkpoint_known {
                    app.spawn_turn_worktree_read(turn, false, cx);
                }
                pane.update(cx, |pane, cx| pane.show_review_turn(Some(turn), cx));
            });
        })
    }

    /// Hands the transcript's attachment tiles a way to open the app's
    /// full-window image lightbox (the tiles don't own that surface).
    pub(super) fn image_opener(&self, cx: &Context<Self>) -> crate::transcript_view::ImageOpener {
        let this = cx.weak_entity();
        Rc::new(move |image, _window, cx| {
            this.update(cx, |app, cx| {
                app.lightbox = Some(image);
                cx.notify();
            })
            .ok();
        })
    }

    /// Whether one of the composer's anchored popovers currently owns the
    /// keyboard. See [`Self::on_composer_click`] for why this gates focus.
    pub(super) fn composer_popup_open(&self) -> bool {
        self.model_selector.is_some()
            || self.add_menu_open
            || self.access_menu_open
            || self.workflow_menu_open
    }

    pub(super) fn on_composer_click(
        &mut self,
        _: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A composer-anchored popover (model/thinking picker, add menu, access
        // menu, workflow menu) rides a descendant of the composer box, so a
        // click that opens one — or a click on its search field — bubbles here
        // after the popover has grabbed focus. Pulling focus back to the
        // composer input would silently kill the popover's ↑/↓/Enter/Escape,
        // which is exactly what made the chip pickers feel dead next to the
        // command palette and branch picker. The popovers dismiss on an
        // outside mouse-down, so a click meant to close one has already cleared
        // these flags by the time the mouse-up lands.
        if self.composer_popup_open() {
            return;
        }
        self.input.read(cx).focus(window);
    }

    pub(super) fn on_refresh(
        &mut self,
        _: &crate::RefreshSessions,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Sessions first: the CLI or another Orbit window may have written
        // since the list was last read.
        self.sessions = sessions::load_sessions();
        self.sync_session_menu(cx);
        self.refresh_remote_sessions(false, cx);
        // The status bar's branch chip and every sidebar row's branch line.
        self.refresh_branch_status(cx);
        self.refresh_sidebar_branches(cx);

        // Config-backed catalogs are re-read unconditionally, not just while
        // their Settings page is open. A manual Refresh is a full resync: a
        // plugin installed from a terminal, a provider edited into
        // models.json, or a skill dropped into the workspace should be in
        // Orbit's state even when the page that shows it is closed.
        self.reload_custom_providers(cx);
        self.refresh_plugins(cx);
        self.refresh_skills(cx);
        // MCP config, secrets, metadata, and runtime state. Re-reading is
        // cheap; the probe (which starts servers) stays with the open page.
        self.mcp.set_workspace(self.current_workspace.as_deref());
        self.mcp.refresh();
        self.mcp_external_change = false;

        // Worktrees for the active repository, when their page is up.
        if self.worktrees_open {
            self.refresh_worktrees(cx);
        }
        // The Explorer tree (a cheap no-op when it was never loaded).
        self.project_panel
            .update(cx, |panel, cx| panel.mark_stale(cx));
        // `@` ranks this tree too; a workspace switch invalidates at once.
        self.invalidate_index(true, cx);
        // The Review pane's diff, only while it is showing.
        if self.sidepane.read(cx).is_open() {
            self.sidepane
                .update(cx, |pane, cx| pane.refresh_from_button(cx));
        }
        // Git status/branch (the panel itself no-ops when closed).
        self.git_panel.update(cx, |panel, cx| panel.refresh(cx));
        // Usage analytics when its page is open.
        if self.usage_open {
            self.usage.update(cx, |page, cx| page.refresh(cx));
        }
        // Section-only probes and reads that would otherwise cost a process
        // or a filesystem scan for data nothing is showing.
        if self.settings_open {
            match self.settings_section {
                SettingsSection::Mcp => self.mcp_refresh(cx),
                SettingsSection::RemoteHosts => self.remote_hosts_section_opened(cx),
                SettingsSection::GitAccounts if !self.git_accounts_loading => {
                    self.refresh_git_accounts_for_workspace(cx)
                }
                SettingsSection::General => self.refresh_notification_auth(cx),
                _ => {}
            }
        }
        // The running agent can change under us (re-auth, model list, a
        // compaction moved the context estimate) — re-ask it directly. The
        // primary state/catalog commands go first so the slow auth/quota
        // probes never queue in front of them.
        if self.client.is_some() {
            self.send(CommandBody::GetState, "get_state");
            self.refresh_catalogs();
            self.refresh_context_stats();
            self.refresh_auth();
            if self.approval_history_open {
                self.quota_entries_next_poll = Instant::now();
                self.poll_quota_entries();
            }
        }
        self.toast_info(tr!("view.refreshed"));
        cx.notify();
    }

    /// `cmd-shift-c`: copy the newest assistant response — the keyboard
    /// mirror of the message footer's copy button. Lights the same green
    /// check in that row's footer.
    pub(super) fn on_copy_last_response(
        &mut self,
        _: &crate::CopyLastResponse,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((ix, text)) = self.transcript.last_response_text() else {
            self.toast_warning(tr!("session.no_response_to_copy"));
            cx.notify();
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.transcript.mark_copied(ix);
        self.toast_success(tr!("session.copied_latest_response"));
        cx.notify();
    }

    /// `cmd-up` / `cmd-down`: jump between user turns — the keyboard mirror
    /// of the navigation rail. Jumping is also using the rail, so it
    /// dismisses the one-time rail hint.
    pub(super) fn on_prev_turn(
        &mut self,
        _: &crate::PrevTurn,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.transcript.jump_turn(-1);
        self.transcript.dismiss_rail_hint();
        cx.notify();
    }

    pub(super) fn on_next_turn(
        &mut self,
        _: &crate::NextTurn,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.transcript.jump_turn(1);
        self.transcript.dismiss_rail_hint();
        cx.notify();
    }
}

/// Meter/accent color for a consumed fraction. Green → amber → red at the
/// same thresholds the Settings quota meters use, so the two surfaces agree.
/// The used fraction at which a quota meter turns `warning`.
const QUOTA_WARN_FRACTION: f32 = 0.75;

fn quota_tint(fraction: f32, theme: Theme) -> Hsla {
    if fraction >= 0.9 {
        theme.error
    } else if fraction >= QUOTA_WARN_FRACTION {
        theme.warning
    } else {
        theme.success
    }
}

/// Amount text for the quota surfaces: whole amounts drop the decimals so a
/// balance reads `110 CNY`, not `110.00 CNY`.
fn quota_amount(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// Countdown copy for a window reset in the top-bar popover: `resets in
/// 3h 12m` is read at a glance where an absolute timestamp needs arithmetic.
/// Past a week the countdown stops helping, and a timestamp in the past is
/// stale, so both fall back to the absolute local time the Settings card
/// shows. `now_ms` is injected to keep the label a pure function.
fn quota_reset_hint(resets_at: i64, now_ms: i64) -> String {
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    let remaining = resets_at.saturating_sub(now_ms);
    let hint = if remaining <= 0 {
        return tr!("session.resets_at", time = format_epoch_ms(resets_at));
    } else if remaining < MINUTE {
        tr!("session.in_lt_1m")
    } else if remaining < HOUR {
        tr!("session.in_minutes", minutes = remaining / MINUTE)
    } else if remaining < DAY {
        let hours = remaining / HOUR;
        let minutes = (remaining % HOUR) / MINUTE;
        if minutes == 0 {
            tr!("session.in_hours", hours = hours)
        } else {
            tr!("session.in_hours_minutes", hours = hours, minutes = minutes)
        }
    } else if remaining < 7 * DAY {
        let days = remaining / DAY;
        let hours = (remaining % DAY) / HOUR;
        if hours == 0 {
            tr!("session.in_days", days = days)
        } else {
            tr!("session.in_days_hours", days = days, hours = hours)
        }
    } else {
        return tr!("session.resets_at", time = format_epoch_ms(resets_at));
    };
    tr!("session.resets_in", hint = hint)
}

/// One provider card in the top-bar quota popover: a raised block carrying
/// the provider's mark, plan, windows, and balances, with the meter and its
/// countdown beside every window. Provider-independent: it renders whatever
/// the normalized report carries (windows, balances, note, error) and names
/// the provider by id only, never a bespoke label. `action` is the caller's
/// hide/show toggle, dropped into the header's trailing edge.
fn quota_provider_card(
    app: &OrbitApp,
    report: &QuotaReport,
    theme: Theme,
    hidden: bool,
    action: Option<AnyElement>,
) -> AnyElement {
    let name = providers::provider_display_name(&report.provider);
    let amount = quota_amount;

    let mut header = div()
        .flex()
        .items_center()
        .gap(px(7.))
        .child(icon_dyn(
            provider_icon(&report.provider),
            IconSize::Small.px(&theme),
            provider_mark_color(&report.provider, &theme, theme.text_muted),
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(TextSize::Small.px(&theme))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_primary)
                .child(name),
        );
    if let Some(plan) = &report.plan {
        header = header.child(app.provider_badge(
            plan,
            theme.accent_text,
            theme.accent.opacity(0.12),
            theme,
        ));
    }
    if let Some(action) = action {
        header = header.child(action);
    }

    // The card fill is the ink wash rather than `surface_elevated`: the popup
    // itself already sits on that elevation, so a raised card would vanish
    // inside it. The wash steps off any surface in every palette.
    let card_selector = format!(
        "quota-card-{}-{}",
        if hidden { "hidden" } else { "visible" },
        report.provider
    );
    let mut block = div()
        .debug_selector(move || card_selector.clone())
        .w_full()
        .rounded(panel::RADIUS.px(&theme))
        .border_1()
        .border_color(theme.hairline())
        .bg(theme.overlay)
        .px(DynamicSpacing::Base12.px(&theme))
        .py(px(10.))
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base08.px(&theme))
        .child(header);

    for window in &report.windows {
        let value = if let Some(percent) = window.used_percent {
            tr!("session.percent_used", percent = format!("{percent:.0}"))
        } else if let (Some(used), Some(limit)) = (window.used, window.limit) {
            tr!(
                "session.used_of_limit",
                used = amount(used),
                limit = amount(limit)
            )
        } else if let Some(used) = window.used {
            match &window.unit {
                Some(unit) => tr!("session.amount_unit", amount = amount(used), unit = unit),
                None => amount(used),
            }
        } else {
            continue;
        };

        let mut row = div().w_full().flex().flex_col().gap(px(5.)).child(
            div()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(TextSize::Small.px(&theme))
                        .text_color(theme.text_secondary)
                        .child(window.label.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(TextSize::Small.px(&theme))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .child(value),
                ),
        );

        if let Some(fraction) = window.fraction() {
            row = row.child(progress_bar(
                &theme,
                fraction,
                quota_tint(fraction, theme),
                ProgressSize::Medium,
                ProgressTrack::Solid,
                None,
            ));
        }
        if let Some(resets_at) = window.resets_at {
            row = row.child(
                div()
                    .text_size(TextSize::XSmall.px(&theme))
                    .text_color(theme.text_secondary)
                    .child(quota_reset_hint(
                        resets_at,
                        chrono::Local::now().timestamp_millis(),
                    )),
            );
        }
        block = block.child(row);
    }

    for balance in &report.balances {
        let text = if balance.currency.is_empty() {
            amount(balance.amount)
        } else {
            format!("{} {}", amount(balance.amount), balance.currency)
        };
        block = block.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.px(&theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(TextSize::Small.px(&theme))
                        .text_color(theme.text_secondary)
                        .child(balance.label.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(TextSize::Small.px(&theme))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .child(text),
                ),
        );
    }

    if let Some(error) = &report.error {
        block = block.child(
            div()
                .text_size(TextSize::XSmall.px(&theme))
                .text_color(theme.error)
                .child(error.clone()),
        );
    } else if note_should_render(report) {
        if let Some(note) = &report.note {
            block = block.child(
                div()
                    .text_size(TextSize::XSmall.px(&theme))
                    .text_color(theme.text_muted)
                    .child(note.clone()),
            );
        }
    }

    block.into_any_element()
}

#[cfg(test)]
mod approval_history_page_tests {
    use super::*;

    #[gpui::test]
    fn escape_leaves_history_without_answering_the_hidden_approval(cx: &mut gpui::TestAppContext) {
        let app = cx.update(|cx| {
            cx.set_global(Theme::for_id(theme::ThemeId::Orbit));
            cx.new(OrbitApp::new)
        });
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.toggle_approval_history(window, cx);
                let request = crate::dialog::ApprovalRequest {
                    id: "pending-approval".into(),
                    tool: "write".into(),
                    detail: "notes.md".into(),
                    reason: None,
                    options: vec!["Allow once".into(), "Deny".into()],
                };
                app.open_approval(request.clone(), cx);

                app.on_abort(&crate::AbortRun, window, cx);

                assert!(!app.approval_history_open);
                assert_eq!(app.approval.as_ref(), Some(&request));
            });
        });
    }
}

#[cfg(test)]
mod quota_reset_tests {
    use super::*;

    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;

    #[test]
    fn reset_hint_reads_as_a_short_countdown() {
        let now = 1_000_000_000_000;
        assert_eq!(quota_reset_hint(now + 30_000, now), "resets in <1m");
        assert_eq!(quota_reset_hint(now + 42 * MINUTE, now), "resets in 42m");
        assert_eq!(quota_reset_hint(now + 2 * HOUR, now), "resets in 2h");
        assert_eq!(
            quota_reset_hint(now + 3 * HOUR + 12 * MINUTE, now),
            "resets in 3h 12m"
        );
        assert_eq!(quota_reset_hint(now + 3 * DAY, now), "resets in 3d");
        assert_eq!(
            quota_reset_hint(now + 2 * DAY + 4 * HOUR + 5 * MINUTE, now),
            "resets in 2d 4h"
        );
    }

    #[test]
    fn reset_hint_falls_back_to_the_absolute_time() {
        let now = 1_000_000_000_000;
        // More than a week out: a countdown stops being useful.
        let far = now + 8 * DAY;
        assert_eq!(
            quota_reset_hint(far, now),
            format!("resets {}", format_epoch_ms(far))
        );
        // A stale report (reset time already passed) also stays absolute.
        let past = now - DAY;
        assert_eq!(
            quota_reset_hint(past, now),
            format!("resets {}", format_epoch_ms(past))
        );
    }
}
