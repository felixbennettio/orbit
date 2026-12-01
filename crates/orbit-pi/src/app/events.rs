use super::*;
use crate::app::composer_ops::QueuedPath;
use crate::app::sidebar::{clear_review_mark, should_mark_review};
use crate::toast::ToastKind;

/// One tick's worth of results from draining a background session.
struct ParkedDrain {
    /// An event changed the parked state — repaint.
    changed: bool,
    /// The session is mid-run (drives the sidebar loader).
    busy: bool,
    stop_expired: bool,
    /// The process named its session file; move it from the pending pool into
    /// `lives` under this path.
    rekey: Option<PathBuf>,
}

impl OrbitApp {
    /// Heartbeat (~90ms): drain protocol events into the UI. Returns whether a
    /// run is in flight so the caller can repaint faster while tokens stream.
    pub(crate) fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        self.tick_once(cx);
        self.pump_queue(cx);
        // A settle may already be in the pipe when the Stop grace expires.
        self.check_stalled_stop(cx);
        // A quit asked for while pi was forking waits for the reply that moves
        // this process onto the branch. Checked after the drain (not inside
        // it) so the reply from this tick is applied first, and on ticks with
        // no client at all, where a teardown may have invalidated the fork.
        if self.take_deferred_quit() {
            cx.quit();
            return false;
        }
        self.is_active()
    }

    fn tick_once(&mut self, cx: &mut Context<Self>) -> bool {
        // The sidebar Git button's GitHub half: due checks and seen marks.
        self.tick_git_activity(cx);
        // Let a lapsed status message disappear from the status bar.
        if self
            .status_at
            .is_some_and(|at| at.elapsed() >= STATUS_MESSAGE_TTL)
        {
            self.status_at = None;
            cx.notify();
        }
        // Retire toasts past their TTL (plus the fade-out, when animated).
        let toast_fade = if theme::reduce_motion(cx) {
            Duration::ZERO
        } else {
            crate::toast::FADE
        };
        if self.toasts.expire(Instant::now(), toast_fade) {
            cx.notify();
        }
        // The new-task page's dithered field is alive: advance its clock and
        // repaint. Only that page pays for it, and Reduce Motion or a window
        // in the background freezes it.
        if self.advance_backdrop(theme::reduce_motion(cx) || !self.window_active) {
            cx.notify();
        }
        // Session retention: once per launch, archive or delete sessions the
        // user's policy marks idle. A no-op until enabled in Settings.
        self.run_session_retention_once(cx);
        self.tick_wallpaper_library(cx);
        self.tick_repo_star(cx);
        self.tick_background(cx);
        // A workspace trusted mid-run reloads project resources only once
        // the current run has settled.
        self.tick_project_trust(cx);
        // MCP: external-change detection, the debounced `pi mcp list` probe,
        // and a deferred restart that applies new server configuration while
        // preserving the session.
        self.tick_mcp(cx);
        // The open subagent tab's live transcript: read what its child's log
        // gained since the last tick, off the UI thread.
        self.tick_child_logs(cx);
        self.tick_side_chats(cx);
        // Persist a settled panel layout (a drag writes once it stops).
        crate::layout::flush_if_settled();
        // Debug builds only: time the frames a run actually produces, so a
        // streaming session can be judged without a stopwatch at the keyboard.
        #[cfg(debug_assertions)]
        crate::perf::auto_capture(self.is_running());
        // Bound the warm-session pool: reap idle parked processes past the TTL.
        self.reap_idle_parked();
        // A banner click routes back to the session it announced.
        if let Some(path) = notifications::take_clicked_session() {
            self.activate_session_from_notification(PathBuf::from(path), cx);
        }
        // Background update checks and the install handoff report here.
        self.drain_updater_events(cx);
        // A fork reply lost to a restart path (not an RPC event) can still
        // have created a branch file. Reload the list on the next tick even
        // when no session event follows, so the new session is not invisible.
        if std::mem::take(&mut self.sessions_refresh_pending) {
            self.sessions = sessions::load_sessions();
            self.prune_workflow_store();
            self.sync_session_menu(cx);
            cx.notify();
        }
        // Sessions can be written by the CLI or another Orbit window; the
        // watcher has already scanned off-thread, so this only swaps the list.
        if let Some(reloaded) = self
            .session_watcher
            .as_ref()
            .and_then(sessions::SessionWatcher::take_reload)
        {
            // A reload that changed nothing (e.g. a bookkeeping append the
            // scan already reflected) must not rebuild the sidebar or repaint.
            if reloaded != self.sessions {
                self.sessions = reloaded;
                self.prune_workflow_store();
                self.sync_session_menu(cx);
                // The usage index is built from the same files; a write means
                // the analytics are stale (rate-limited inside the page).
                if self.usage_open {
                    self.usage.update(cx, |page, cx| page.mark_stale(cx));
                }
                cx.notify();
            }
        }
        // Usage: drain any finished scan and recompute if the filter or the
        // index moved. Cheap when nothing changed.
        self.usage.update(cx, |page, cx| page.sync(cx));
        // Workspace edits (pi, the user, or git) have no RPC event either;
        // refresh Review, the Git page, and the branch chip when the tree
        // changes.
        self.sync_workspace_watcher(cx);
        // An added or removed project needs its branch for the sidebar row's
        // metadata line; a compare of the project list, so it is free while
        // nothing moved.
        self.sync_sidebar_branches(cx);
        // A review mark is spent the moment its session is really in front of
        // the user — by click, by shortcut, by the window coming forward, or by
        // a full-page surface closing. One rule on the heartbeat instead of a
        // hook on each of those paths, so they cannot drift apart, and a
        // selection made while Orbit is behind another app deliberately does
        // not clear it (issue #83).
        let in_front = self.transcript_in_front(cx);
        if clear_review_mark(
            &mut self.awaiting_review,
            self.current_session_path.as_deref(),
            in_front,
        ) {
            cx.notify();
        }
        let workspace_dirty = self
            .workspace_watcher
            .as_ref()
            .is_some_and(watch::WorkspaceWatcher::take_dirty);
        let git_repository_dirty = self.remote.is_none()
            && self.git_panel.read(cx).repository_dirty()
            && self.git_open;
        if self.remote.is_none() && (workspace_dirty || git_repository_dirty) {
            self.git_panel.update(cx, |panel, cx| panel.refresh(cx));
        }
        if workspace_dirty {
            // Last Turn is the conversation's edit/write calls. A file save
            // must not rebuild it or throw away the reader's scroll position.
            self.sidepane
                .update(cx, |pane, cx| pane.mark_git_review_stale(cx));
            self.project_panel
                .update(cx, |panel, cx| panel.mark_stale(cx));
            // `@` ranks the same tree: a file that appeared or vanished must
            // not stay in the menu. Throttled, so a save burst walks once.
            self.invalidate_index(false, cx);
            if let Some(path) = self.file_viewer.read(cx).active_path() {
                self.file_viewer
                    .update(cx, |viewer, cx| viewer.reload(&path, cx));
            }
            self.refresh_branch_status(cx);
            // External `git worktree add`/`remove` lands as a workspace
            // change; re-list the page so Git's own worktrees appear (§30).
            self.refresh_worktrees_soon(cx);
            cx.notify();
        }
        // Expire a stalled login and auto-cancel it with pi.
        let had_login = self.auth.login().is_some();
        let auth_effects = self.auth.poll(Instant::now());
        self.handle_auth_effects(auth_effects, cx);
        if had_login || self.auth.login().is_some() {
            cx.notify();
        }
        // Keep the Runtime panel's liveness fresh (try_wait is cheap).
        if let Some(client) = self.client.as_mut() {
            self.runtime.alive = client.is_alive();
        }
        // Images pasted in the composer become message attachments.
        self.drain_pasted_files(cx);
        self.drain_pasted_images(cx);
        // Long pastes become collapsible pills above the composer.
        self.drain_pasted_texts(cx);
        // The placeholder names what Enter will do right now.
        self.sync_composer_placeholder(cx);
        // Refresh the in-transcript find hits when the query or messages moved.
        self.sync_transcript_search(cx);
        // A drag that left the window clears gpui's active drag without any
        // element event seeing it — the heartbeat drops a stale highlight.
        if self.file_drag_hovered && !cx.has_active_drag() {
            self.file_drag_hovered = false;
            cx.notify();
        }
        let (events, pulse) = {
            let Some(client) = self.client.as_mut() else {
                return self.is_active();
            };
            client.drain_with_state_heartbeat()
        };
        if pulse.resumed {
            let now = Instant::now();
            if let Some(sent) = &mut self.abort_sent_at {
                *sent = now;
            }
            if let Some((_, sent)) = &mut self.stop_reattach {
                *sent = now;
            }
        }
        // The bridge writes snapshots into the session file, not the event
        // stream; poll for new entries on a slow clock independent of events.
        self.poll_quota_entries();
        let copy_pending = self.transcript.prune_copy_feedback();
        // The one-time rail hint dismisses itself once its TTL lapses.
        if self.transcript.rail_hint_timed_out() {
            cx.notify();
        }
        let previous_status = self.execution.status();
        let mut processed_events = false;
        let mut events = events.into_iter();
        let mut pulse = Some(pulse);
        let mut refresh_sessions = false;
        while let Some(event) = events.next().or_else(|| {
            let pulse = pulse.take()?;
            let id = self.session_id.as_deref();
            self.execution.observe_pulse(
                pulse,
                self.queue.has_pending_work(),
                self.dialog.is_some() || self.approval.is_some() || self.ask.is_some()
                    || self.ask_replay.is_some() || self.custom_ui.last().is_some()
                    || self.retrying || self.is_compacting,
                |data| id.is_some_and(|id| data.get("sessionId").and_then(Value::as_str) == Some(id)),
            )
        }) {
            processed_events = true;
            let event = &event;
            self.execution.apply_event(event);
            if matches!(event, Event::TurnStart | Event::AgentSettled { .. }) {
                self.dialog = None;
                self.dialog_focus_pending = false;
                self.approval_focus_pending |= self.approval.take().is_some();
            }
            match event {
                Event::AgentStart => {
                    self.clear_follow_up_suggestions();
                    self.busy = true;
                }
                // An extension dialog blocks the run until the client answers.
                // Render it natively (select / confirm / input / editor); the
                // user's reply on the modal unblocks pi.
                Event::ExtensionUiRequest { id, method, value } => {
                    self.handle_extension_ui_request(id.clone(), method, value, cx);
                    // A dialog blocks the run until answered — the one state a
                    // user who walked away cannot otherwise discover.
                    self.notify_input_needed(method, value);
                    cx.notify();
                }
                Event::SessionInfoChanged { name } => {
                    // pi renamed the session (its own auto-title, the popover's
                    // Generate title, or the rename field echoing back).
                    // `session_name` wins over `current_title` in the header,
                    // so both move together or a re-title would not show.
                    match name {
                        Some(name) => {
                            self.current_title = Some(name.clone());
                            // Seed the rename field from the new name, unless
                            // the user is mid-edit; a manual generation owns
                            // the field it asked to refresh.
                            let seed = self.session_name.is_none() || self.title_generating;
                            self.session_name = Some(name.clone());
                            if seed {
                                self.session_name_input
                                    .update(cx, |input, cx| input.set_text(name, cx));
                            }
                        }
                        None => self.session_name = None,
                    }
                    self.title_generating = false;
                    refresh_sessions = true;
                }
                Event::Auth(event) => {
                    let effects = self.auth.on_event(event.clone());
                    self.handle_auth_effects(effects, cx);
                }
                Event::AutoRetryStart { value } => {
                    // A transient provider error is not a user-facing failure:
                    // it rides the quiet run-status strip (with the attempt
                    // counter) until the retry resolves — never the banner.
                    self.retrying = true;
                    self.retry_detail = Some(RetryDetail {
                        attempt: value.get("attempt").and_then(Value::as_u64).unwrap_or(1),
                        max: value.get("maxAttempts").and_then(Value::as_u64),
                        error: value
                            .get("errorMessage")
                            .and_then(Value::as_str)
                            .unwrap_or(&tr!("events.transient_error"))
                            .to_string(),
                    });
                }
                Event::AutoRetryEnd { value } => {
                    self.retrying = false;
                    self.retry_detail = None;
                    // A retry the user stopped is a quiet stop. The reducer
                    // exposes exhausted retries only after agent_settled.
                    if session_status::retry_cancelled(value) {
                        // A retry the user stopped is a quiet stop, not the
                        // failure the attempt before it left behind: retire
                        // both its card and the held error so the settle that
                        // follows reports neither (issue #96).
                        self.pending_agent_error = None;
                        self.transcript.mark_turn_aborted();
                    }
                }
                Event::QueueUpdate { value } => self.queue.update(value),
                Event::ExtensionError { value } => {
                    let path = value
                        .get("extensionPath")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let name = Path::new(path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|n| !n.is_empty())
                        .unwrap_or("extension");
                    let hook = value
                        .get("event")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| tr!("events.unknown"));
                    let error = value
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| tr!("events.unknown_error"));
                    self.set_error(tr!(
                        "events.extension_failed",
                        name = name,
                        hook = hook,
                        error = error
                    ));
                    // A failed title command never sends its
                    // `session_info_changed`, so drop the in-flight flag here.
                    self.title_generating = false;
                }
                Event::AgentSettled { .. } => {
                    // A remote session joins its server's sidebar list once
                    // it has a message; refetch that server.
                    self.refresh_active_remote_sessions(cx);
                    // The turn may have switched branches or committed: the
                    // header's remote branch chip reads the host again.
                    if self.remote.is_some() {
                        self.refresh_remote_git(cx);
                    }
                    self.abort_sent_at = None;
                    self.busy = false;
                    self.retrying = false;
                    self.retry_detail = None;
                    self.queue.settled();
                    self.recover_queue_drafts(cx);
                    self.close_queue_edit();
                    // The run is over, so this is where a failure it ended on
                    // is reported — never per attempt. A stop the user asked
                    // for is not a failure, and its held error is dropped
                    // (issue #96).
                    let stopped = self.execution.status() == SessionStatus::Stopped;
                    let retry_failed = self.execution.retry_failure().is_some();
                    match (stopped || retry_failed, self.pending_agent_error.take()) {
                        (false, Some(error)) => self.set_error_from(
                            AGENT_ERROR_SOURCE,
                            tr!("events.agent_error", error = error),
                        ),
                        _ => self.clear_error_from(AGENT_ERROR_SOURCE),
                    }
                    refresh_sessions = true;
                    self.refresh_context_stats();
                    #[cfg(debug_assertions)]
                    self.log_turn_diagnostics();
                    // The bridge appends its post-turn snapshot at settle;
                    // read it now instead of waiting for the slow poll.
                    self.quota_entries_next_poll = Instant::now();
                    self.poll_quota_entries();
                    // Close the turn on this frame. The Git checkpoint is
                    // best-effort and does not gate Last Turn's recorded edits.
                    self.finish_turn(cx);
                    // An MCP configuration change deferred during the run
                    // applies now, with the session preserved.
                    self.mcp_after_settle(cx);
                    // The run ended: announce it if the user is elsewhere.
                    let path = self.current_session_path.clone();
                    let title = self
                        .current_title
                        .clone()
                        .or_else(|| self.session_name.clone());
                    let summary = self.transcript.latest_turn_summary();
                    if !stopped {
                        self.notify_turn_finished(
                            path.as_deref(),
                            title.as_deref(),
                            summary.as_ref(),
                            cx,
                        );
                    }
                }
                Event::CompactionStart { .. } => {
                    // The run-status strip carries the in-progress state;
                    // no transient status line that would lapse mid-compact.
                    self.is_compacting = true;
                }
                Event::CompactionEnd { value } => {
                    self.is_compacting = false;
                    let aborted = value.get("aborted").and_then(Value::as_bool) == Some(true);
                    // A failed compaction carries `errorMessage` (docs).
                    if let Some(error) = value.get("errorMessage").and_then(Value::as_str) {
                        self.set_error(tr!("events.compaction_failed", error = error));
                    } else if aborted {
                        self.set_status(tr!("events.compaction_aborted"));
                    } else {
                        // Success: pi replaced the summarized span with a
                        // compaction summary plus the kept entries. Re-read
                        // the projection so the boundary card lands in the
                        // transcript (and pre-compaction rows drop).
                        self.send(CommandBody::GetMessages, "get_messages");
                    }
                    // Post-compaction usage is unknown until the next turn;
                    // refresh so the meter can show an empty/unknown state.
                    self.refresh_context_stats();
                }
                Event::ProcessExited => {
                    let fork_interrupted = self.take_pending_fork();
                    self.pending_session_rename = None;
                    self.session_rename_ready = false;
                    self.pending_session_branch = None;
                    self.session_branch_ready = false;
                    self.busy = false;
                    self.retrying = false;
                    self.retry_detail = None;
                    self.queue.interrupted();
                    self.close_queue_edit();
                    // The departing process's held agent error cannot belong
                    // to the next run.
                    self.pending_agent_error = None;
                    // The run is gone; its dialog (if any) can never be
                    // answered, so drop it without a reply.
                    self.dialog = None;
                    self.dialog_focus_pending = false;
                    self.approval_focus_pending |= self.approval.take().is_some();
                    // Every custom surface belonged to that process too: the
                    // promise behind it can no longer resolve, so a form left on
                    // screen would swallow keystrokes forever. Compaction and the
                    // title command also die with the process, and `is_compacting`
                    // alone keeps `is_running()` true — the composer would stay on
                    // Stop over a dead pi.
                    self.custom_ui.clear();
                    self.custom_ui_focus_pending = false;
                    self.is_compacting = false;
                    self.title_generating = false;
                    self.runtime.alive = false;
                    self.runtime.exited = true;
                    self.abort_sent_at = None;
                    self.auth.on_disconnect();
                    // An exit the app can recover from on its own is a restart,
                    // not a failure to leave on screen — see `on_process_exited`.
                    let was_reattaching = self.stop_reattach.take().is_some();
                    if was_reattaching {
                        let message = self.process_exited_banner();
                        self.fail_session_attach(cx);
                        self.set_error_from("switch_session", message);
                    } else {
                        self.on_process_exited(cx);
                    }
                    self.recover_queue_drafts(cx);
                    self.reset_queue();
                    if fork_interrupted {
                        self.set_error_from(
                            REWIND_INTERRUPTED_ERROR_SOURCE,
                            tr!("rewind.interrupted"),
                        );
                        refresh_sessions = true;
                    }
                }
                Event::MessageEnd { value } => {
                    // A failed LLM call ends the assistant message with
                    // `stopReason: "error"` + `errorMessage` (e.g. an
                    // unsupported model). Hold it for the settle rather than
                    // raising it now: pi retries a transient provider failure
                    // on the same turn, and the next attempt may recover, so
                    // only the settle knows whether the run really ended here
                    // (issue #96).
                    match transcript::message_error(value) {
                        Some(error) => self.pending_agent_error = Some(error),
                        None => {
                            // The next attempt produced a message — retire the
                            // stale agent-error banner. Matched by source, so a
                            // language change never strands it (issue #76).
                            self.pending_agent_error = None;
                            self.clear_error_from(AGENT_ERROR_SOURCE);
                        }
                    }
                    // Real edit stats from finalized tool calls.
                    let (a, r) = transcript::diff_from_message(value);
                    self.added += a;
                    self.removed += r;
                    // Every finalized message — the prompt, an assistant step,
                    // or a tool result — grows the context. Re-read the meter
                    // now so the ring follows the run instead of waiting for
                    // the settle.
                    self.refresh_context_stats();
                }
                Event::Response {
                    command,
                    success,
                    data,
                    error,
                    id,
                } => {
                    self.on_response(
                        command,
                        *success,
                        data.as_ref(),
                        error.as_deref(),
                        id,
                        &mut refresh_sessions,
                        cx,
                    );
                }
                // A running `ask_user_question` tool is tracked so its
                // `select` / `input` primitives route to the inline panel.
                Event::ToolExecutionStart { value } => {
                    self.on_ask_tool_start(value, cx);
                }
                Event::ToolExecutionEnd { value } => {
                    self.on_ask_tool_end(value, cx);
                }
                _ => {}
            }
            if self.transcript.apply_event(event) {
                cx.notify();
            }
            // A rejected attachment dropped the client. Its remaining buffered
            // events must not update the visible session.
            if self.client.is_none() {
                break;
            }
        }
        if !processed_events {
            if previous_status != self.execution.status()
                || self.busy || self.transcript.is_streaming() || copy_pending
            {
                cx.notify();
            }
            return self.is_active();
        }
        self.busy = self.execution.status().is_in_progress();
        if let Some(path) = &self.current_session_path {
            self.remember_session_outcome(path.clone(), self.execution.status());
        }
        if refresh_sessions {
            self.sessions = sessions::load_sessions();
            self.prune_workflow_store();
            self.sync_session_menu(cx);
            cx.notify();
        }
        // Responses can change app state without touching the transcript
        // (model/thinking labels, catalogs, status) — always redraw a frame
        // in which events were processed so those changes become visible.
        cx.notify();
        self.is_active()
    }

    /// Step the new-task field on its own clock, and repaint when it reaches a
    /// new frame. Returns whether the field is moving, so the clock can idle
    /// while no page shows it.
    ///
    /// [`Self::tick`] calls [`Self::advance_backdrop`] too, on the RPC beat: two
    /// callers, one owner of the phase. Whichever arrives first consumes the
    /// frame change and repaints; the other finds nothing changed, so the page
    /// still paints once per field frame.
    pub fn tick_backdrop(&mut self, cx: &mut Context<Self>) -> bool {
        // A window in the background (another app frontmost, minimised, or
        // closed to the Dock) holds the frame it was showing: no raster, no
        // upload, no repaint, no blur pass for a field nobody is watching. It
        // resumes from the same phase when the window comes back.
        let moving = self.backdrop_live && self.window_active && !theme::reduce_motion(cx);
        if !moving {
            self.backdrop_clock = None;
        }
        if moving && self.advance_backdrop(false) {
            cx.notify();
        }
        moving
    }

    /// Step the new-task backdrop's field. Returns whether the field moved on to
    /// a new frame and the window should repaint.
    ///
    /// The field is rastered at [`crate::backdrop::frame`]'s cadence, which sits
    /// just under the idle heartbeat's own. Repainting on every beat rebuilt the
    /// whole window two times in three for a frame that had not changed, on the
    /// one page a fresh install opens on, which is wasted work on every machine
    /// and competes with typing on a slow one.
    ///
    /// The phase is wall-clock seconds, not a tick counter: the heartbeat's
    /// cadence changes with the run state, and the field must not speed up
    /// while something else streams. The clock only runs while a field is
    /// actually on screen — the new-task page, or a wallpaper with its Dither
    /// effect on (`render` records both) — so a field nobody can see costs
    /// nothing. Reduce Motion holds the frame it was showing — a halftone
    /// is a perfectly good still.
    fn advance_backdrop(&mut self, reduce_motion: bool) -> bool {
        if !self.backdrop_live || reduce_motion {
            self.backdrop_clock = None;
            return false;
        }
        // Resume from the phase already on screen rather than snapping back to
        // zero: a page the reader returns to keeps the screen it left.
        if self.backdrop_clock.is_none() {
            let resumed = Duration::from_secs_f32(self.backdrop_phase);
            self.backdrop_clock = Some(Instant::now() - resumed);
        }
        let Some(clock) = self.backdrop_clock else {
            return false;
        };
        let shown = crate::backdrop::frame(self.backdrop_phase);
        self.backdrop_phase = clock.elapsed().as_secs_f32();
        crate::backdrop::frame(self.backdrop_phase) != shown
    }

    /// True while a run is in flight. The heartbeat polls fast (instead of the
    /// idle ~90 ms cadence) when this holds, so streamed tokens land smoothly
    /// rather than in visible batches, and drops back the moment it settles.
    fn is_active(&self) -> bool {
        self.busy || self.transcript.is_streaming() || self.retrying || self.is_compacting
    }

    /// Debug-build-only, local per-turn diagnostic (not telemetry: it never
    /// leaves the process, never touches the network, and is compiled out of
    /// release builds). Prints the context window, this turn's cache hit,
    /// uncached prompt, output, duration, and average rate so a "lower tok/s"
    /// can be attributed to prefill vs. decode without guessing.
    #[cfg(debug_assertions)]
    fn log_turn_diagnostics(&self) {
        let Some(usage) = self.transcript.last_message_usage() else {
            return;
        };
        let window = self.context.as_ref().map(|c| c.context_window).unwrap_or(0);
        let cache_pct = usage
            .cache_read_percent()
            .map(|p| format!("{p:.1}%"))
            .unwrap_or_else(|| "n/a".into());
        let duration = self.transcript.last_message_duration();
        let tps = duration
            .filter(|d| d.as_secs_f64() >= 1.0 && usage.output > 0)
            .map(|d| usage.output as f64 / d.as_secs_f64());
        eprintln!(
            "[orbit:perf] turn settled — window {window} tokens | cache {} ({cache_pct} hit) | prompt {} uncached | output {} | {}ms | {} tok/s avg",
            usage.cache_read,
            usage.input,
            usage.output,
            duration
                .map(|d| d.as_millis().to_string())
                .unwrap_or_else(|| "?".into()),
            tps.map(|t| format!("{t:.0}")).unwrap_or_else(|| "?".into()),
        );
    }

    /// Drain background (parked) sessions. Their runs continue in their own
    /// pi processes; events keep their transcripts current, so reopening a
    /// parked session resumes the live stream exactly where it left off.
    pub(super) fn tick_background(&mut self, cx: &mut Context<Self>) {
        if self.lives.is_empty() && self.pending_parks.is_empty() {
            return;
        }
        let mut changed = false;
        let mut any_busy = false;
        let mut dead: Vec<(PathBuf, bool)> = Vec::new();
        // Settles to announce once the `lives` borrow (and the map itself)
        // are no longer held.
        let mut finished: Vec<(PathBuf, Option<String>, Option<transcript::TurnSummary>)> =
            Vec::new();
        for (path, parked) in self.lives.iter_mut() {
            let drained =
                Self::drain_parked_session(parked, Some(path), &self.sessions, &mut finished);
            changed |= drained.changed;
            any_busy |= drained.busy;
            let status = parked.execution.status();
            // Record the outcome, but only when it moved: this runs per parked
            // session on every heartbeat, and re-inserting the same value would
            // dirty the map for nothing.
            if !status.is_in_progress()
                && self.session_outcomes.insert(path.clone(), status) != Some(status)
            {
                changed = true;
            }
            if drained.stop_expired || !parked.client.is_alive() {
                dead.push((path.clone(), drained.stop_expired));
            }
        }
        for (path, stopped) in dead {
            if let Some(parked) = self.lives.remove(&path) {
                if stopped {
                    self.reap_parked_stop(Some(path), parked, cx);
                } else {
                    self.stash_interrupted_queue(Some(path), parked.queue);
                }
                changed = true;
            }
        }
        // Pending parks: live processes whose session file pi has not named
        // yet. They drain like any parked session (a run started during boot
        // keeps going) and join `lives` under their file the moment the boot
        // handshake reveals it. A process that never claims a file is dropped
        // only when it exits or the idle TTL reaps it.
        let mut rekeyed: Vec<(PathBuf, ParkedSession)> = Vec::new();
        let mut ix = 0;
        while ix < self.pending_parks.len() {
            let drained = Self::drain_parked_session(
                &mut self.pending_parks[ix],
                None,
                &self.sessions,
                &mut finished,
            );
            changed |= drained.changed;
            any_busy |= drained.busy;
            if drained.stop_expired {
                let parked = self.pending_parks.remove(ix);
                self.reap_parked_stop(drained.rekey, parked, cx);
                changed = true;
            } else if !self.pending_parks[ix].client.is_alive() {
                let parked = self.pending_parks.remove(ix);
                self.stash_interrupted_queue(drained.rekey, parked.queue);
                changed = true;
            } else if let Some(path) = drained.rekey {
                let parked = self.pending_parks.remove(ix);
                rekeyed.push((path, parked));
                changed = true;
            } else {
                ix += 1;
            }
        }
        for (path, parked) in rekeyed {
            self.park(path, parked);
        }
        // A parked run that settled while the user was elsewhere still wants
        // saying. The settle also flips the sidebar's running loader, so the
        // final repaint is unconditional.
        for (path, title, summary) in finished {
            self.notify_turn_finished(Some(&path), title.as_deref(), summary.as_ref(), cx);
            changed = true;
        }
        if changed || any_busy {
            // Repaint while a background run is live (sidebar loader phase,
            // park-state changes) even though the visible transcript's
            // active client produced no events this tick.
            cx.notify();
        }
    }

    /// Drain one parked session's buffered events into its transcript and
    /// report what changed. `path` is `None` for a pending park: such a
    /// session also answers the boot handshake, because only the active view
    /// used to — a `new_session`/`clone` reply asks the process for
    /// `get_state`, and the reply naming `sessionFile` re-keys it into `lives`
    /// (issue #46).
    fn reap_parked_stop(
        &mut self,
        path: Option<PathBuf>,
        parked: ParkedSession,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = &path {
            self.reaping_parked.insert(path.clone());
            self.remember_session_outcome(path.clone(), SessionStatus::Stopped);
        }
        self.stash_interrupted_queue(path.clone(), parked.queue);
        let client = parked.client;
        let reap = cx.background_spawn(async move { drop(client) });
        cx.spawn(async move |this, cx| {
            reap.await;
            if let Some(path) = path {
                let _ = this.update(cx, |app, cx| {
                    app.reaping_parked.remove(&path);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn drain_parked_session(
        parked: &mut ParkedSession,
        path: Option<&Path>,
        sessions: &[SessionInfo],
        finished: &mut Vec<(PathBuf, Option<String>, Option<transcript::TurnSummary>)>,
    ) -> ParkedDrain {
        let mut changed = false;
        let mut rekey = None;
        let previous_status = parked.execution.status();
        let (events, pulse) = parked.client.drain_with_state_heartbeat();
        let mut pulse = Some(pulse);
        let mut events = events.into_iter();
        while let Some(event) = events.next().or_else(|| {
            let pulse = pulse.take()?;
            let expected = path.or(rekey.as_deref());
            parked.execution.observe_pulse(
                pulse,
                parked.queue.has_pending_work(),
                parked.interaction.dialog.is_some() || parked.interaction.approval.is_some()
                    || parked.interaction.ask.is_some() || parked.interaction.ask_replay.is_some(),
                |data| expected.is_some_and(|path| data.get("sessionFile").and_then(Value::as_str)
                    .is_some_and(|file| Path::new(file) == path)),
            )
        }) {
            let own_prompt = matches!(&event, Event::Response { id, command, .. }
                if command == "prompt" && parked.execution.prompt_id.as_deref() == Some(id));
            parked.execution.apply_event(&event);
            if own_prompt && !parked.execution.status().is_in_progress() {
                parked.transcript.abandon_reply();
                parked.turns.finish();
                parked.transcript.set_review_turn_open(false);
            }
            changed = true;
            if let Event::Response { command, id, success, data, .. } = &event {
                parked.queue.reply(command, id, *success, data.as_ref());
            }
            match &event {
                Event::AgentStart => parked.busy = true,
                // `agent_settled` is the real settle (queued steering /
                // follow-up / retry can continue past `agent_end`).
                Event::AgentSettled { .. } => {
                    parked.busy = false;
                    parked.interaction = ParkedInteraction::default();
                    parked.retry_detail = None;
                    // The clock was parked open with this run. Close it here;
                    // the active view's `finish_turn` does not see this process.
                    parked.turns.finish();
                    parked.queue.settled();
                    // A pending session has no sidebar row yet, so there is
                    // no path to name in a notification; it is re-keyed
                    // moments later and notices from then on.
                    if let Some(path) =
                        path.filter(|_| parked.execution.status() != SessionStatus::Stopped)
                    {
                        finished.push((
                            path.to_path_buf(),
                            sessions
                                .iter()
                                .find(|session| session.path == path)
                                .map(|session| session.title.clone()),
                            parked.transcript.latest_turn_summary(),
                        ));
                    }
                }
                Event::ProcessExited => {
                    parked.busy = false;
                    parked.interaction = ParkedInteraction::default();
                    parked.retry_detail = None;
                    parked.queue.interrupted();
                }
                // pi emits `queue_update` only when the queue changes, so a
                // parked session must mirror it here to restore the pending
                // bar on resume — and to drop messages pi already delivered.
                Event::QueueUpdate { value } => {
                    parked.queue.update(value);
                }
                // Native requests remain blocked until this session is opened.
                // The reducer saved the raw request; no answer is fabricated.
                Event::ExtensionUiRequest { id, method, value } => {
                    if method == "setStatus" {
                        if let Some(title) = ApprovalRequest::cancelled_title(value) {
                            if parked.interaction.approval.as_ref().is_some_and(|request| request.matches_title(title)) {
                                parked.interaction.approval = None;
                            }
                        }
                    }
                    if matches!(method.as_str(), "select" | "input") {
                        if let Some(replay) = parked.interaction.ask_replay.as_mut() {
                            // These answers were already committed by the user;
                            // replaying them must not wait for a foreground UI.
                            let reply = replay.reply(id, method);
                            let finished = replay.is_finished()
                                || matches!(reply, crate::ask::AskReplayReply::Cancel);
                            let payload = match reply {
                                crate::ask::AskReplayReply::Value(value) => serde_json::json!({
                                    "type": "extension_ui_response", "id": id, "value": value,
                                }),
                                crate::ask::AskReplayReply::Cancel => serde_json::json!({
                                    "type": "extension_ui_response", "id": id, "cancelled": true,
                                }),
                            };
                            if parked.client.send(CommandBody::Raw(payload)).is_ok() {
                                parked.execution.respond(id);
                            } else {
                                parked.execution.apply_event(&Event::ProcessExited);
                            }
                            if finished {
                                parked.interaction.ask_replay = None;
                            }
                        }
                    } else if method == "custom" {
                        let _ = parked.client.cancel_dialog(id);
                    }
                    continue;
                }
                Event::AutoRetryEnd { value } => {
                    parked.retry_detail = None;
                    if session_status::retry_cancelled(value) {
                        parked.transcript.mark_turn_aborted();
                    }
                }
                Event::TurnStart => parked.interaction = ParkedInteraction::default(),
                Event::ToolExecutionStart { value } => {
                    if value
                        .get("toolName")
                        .and_then(Value::as_str)
                        .is_some_and(crate::ask::is_ask_tool)
                    {
                        parked.interaction.ask_tool_id = value
                            .get("toolCallId")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        parked.interaction.ask_questions =
                            crate::ask::questions_from_args(value.get("args"));
                    }
                }
                Event::ToolExecutionEnd { value } => {
                    if parked.interaction.ask_tool_id.as_deref()
                        == value.get("toolCallId").and_then(Value::as_str)
                    {
                        parked.interaction = ParkedInteraction::default();
                    }
                }
                Event::MessageEnd { value } => {
                    // Real edit stats from finalized tool calls.
                    let (a, r) = transcript::diff_from_message(value);
                    parked.added += a;
                    parked.removed += r;
                }
                Event::Response {
                    command,
                    success,
                    data,
                    ..
                } if path.is_none() => {
                    if !*success {
                        if matches!(command.as_str(), "clone" | "new_session") {
                            let _ = parked.client.send(CommandBody::GetState);
                        }
                        continue;
                    }
                    let file = data
                        .as_ref()
                        .and_then(|data| data.get("sessionFile"))
                        .and_then(Value::as_str)
                        .map(PathBuf::from);
                    match command.as_str() {
                        "new_session" | "clone" => {
                            // A clone inherits the source transcript in the
                            // active view, which clears it on the reply; the
                            // parked one never saw that, so clear it here.
                            if command == "clone" {
                                parked.transcript = Transcript::new();
                                parked.turns = crate::turn_review::TurnClock::default();
                                changed = true;
                            }
                            match file {
                                Some(file) => rekey = Some(file),
                                // pi creates the file but does not echo it on
                                // this reply; the follow-up `get_state` names
                                // it (same order the active view uses).
                                None => {
                                    let _ = parked.client.send(CommandBody::GetState);
                                }
                            }
                        }
                        "get_state" | "get_session_stats" => rekey = file,
                        _ => {}
                    }
                }
                _ => {}
            }
            changed |= parked.transcript.apply_event(&event);
            if matches!(event, Event::AgentSettled { .. }) {
                parked.transcript.set_review_turn_open(parked.turns.open);
            }
        }
        let client = &parked.client;
        parked.queue.pump(|body, _| client.send(body).ok().map(|(id, _)| id));
        parked.busy = parked.execution.status().is_in_progress();
        ParkedDrain {
            changed: changed || previous_status != parked.execution.status(),
            busy: parked.busy,
            stop_expired: parked.busy
                && parked.execution.parked_stop_at.is_some_and(|sent| sent.elapsed() >= ABORT_GRACE),
            rekey,
        }
    }

    /// Replace the transcript with a `get_messages`-shaped snapshot and
    /// rebuild the top-bar diff counts from it. Shared by pi's authoritative
    /// `get_messages` response and the disk preview that paints a cold session
    /// before pi answers.
    pub(super) fn apply_messages_snapshot(&mut self, data: &Value, cx: &mut Context<Self>) {
        // A preview and pi's snapshot describe the same active session. Keep
        // its checkpoint only when the latest turn still has the same scope,
        // prompts and recorded calls; switches replace or clear the transcript.
        let old_clock = self.turns.clone();
        let old_indices = self.transcript.user_message_indices();
        let old_prompts = self.transcript.user_turn_texts();
        let old_records = self.turn_records();
        let old_len = self.transcript.message_count();
        let checkpoints = self.transcript.review_checkpoints();
        let checkpoint = self.transcript.review_card_checkpoint().map(|checkpoint| {
            (
                checkpoint,
                self.turns.latest,
                self.transcript.user_turn_texts(),
                self.turn_records(),
            )
        });
        self.transcript.load_from(data);
        self.added = 0;
        self.removed = 0;
        if let Some(messages) = data.get("messages").and_then(Value::as_array) {
            for message in messages {
                let (a, r) = transcript::diff_from_message(message);
                self.added += a;
                self.removed += r;
            }
        }
        // Message indices moved. Rebuild the turn clock without letting the
        // latest number step backwards, then refresh Last Turn.
        if old_len == self.transcript.message_count()
            && old_indices == self.transcript.user_message_indices()
            && old_prompts == self.transcript.user_turn_texts()
        {
            self.turns = old_clock.clone();
        } else {
            self.rebuild_turn_clock();
        }
        let same_turns = old_clock.starts == self.turns.starts
            && old_clock.live == self.turns.live
            && old_records == self.turn_records()
            && old_prompts == self.transcript.user_turn_texts();
        if !same_turns {
            // Reconstructed indices are not checkpoint identities (steers are
            // user rows too). Never mix cached diffs into a rebuilt turn.
            self.sidepane
                .update(cx, |pane, cx| pane.clear_turn_checkpoints(cx));
        }
        if same_turns {
            self.transcript.restore_review_checkpoints(checkpoints);
        }
        self.push_turn_records(cx);
        if let Some(((start, files), latest, prompts, records)) = checkpoint {
            if same_turns
                && latest == self.turns.latest
                && latest.and_then(|turn| self.turns.start_of(turn)) == Some(start)
                && prompts == self.transcript.user_turn_texts()
                && records == self.turn_records()
            {
                self.transcript.set_review_card_worktree_files(start, files);
            }
        }
        // Rebuilt turn numbers cannot safely identify persisted checkpoints.
        // Reopened history uses recorded calls rather than a potentially wrong diff.
    }

    /// Apply a command response to the app. The arguments are the response's
    /// own fields; `id` is what tells one `prompt` from another.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_response(
        &mut self,
        command: &str,
        success: bool,
        data: Option<&serde_json::Value>,
        error: Option<&str>,
        id: &str,
        refresh_sessions: &mut bool,
        cx: &mut Context<Self>,
    ) {
        if command == "switch_session"
            && self
                .stop_reattach
                .as_ref()
                .is_some_and(|(expected, _)| expected == id)
        {
            self.stop_reattach = None;
            let cancelled = data
                .and_then(|value| value.get("cancelled"))
                .and_then(Value::as_bool)
                == Some(true);
            if !success || cancelled {
                self.pending_session_rename = None;
                self.session_rename_ready = false;
                self.pending_session_branch = None;
                self.session_branch_ready = false;
                self.default_model_armed = false;
                self.fail_session_attach(cx);
                let cancellation = cancelled.then(|| tr!("status.cancelled"));
                self.on_command_failure(command, error.or(cancellation.as_deref()));
                return;
            }
        }
        self.queue.reply(command, id, success, data);
        if self.access_transition.as_deref() == Some(id) {
            self.access_transition = None;
            self.session_id = None;
            if !success || data.and_then(|v| v.get("cancelled")).and_then(Value::as_bool) == Some(true) {
                self.reset_session_access();
                self.send(CommandBody::GetState, "get_state");
            }
        }
        // Provider-auth commands are handled here so success/failure and the
        // no-payload replies (`auth.cancel`) never fall through the
        // data-required branch below.
        if command.starts_with("auth.") {
            self.on_auth_response(command, success, data, error, cx);
            return;
        }
        // Account quota/balance/spend from the `quota.*` namespace; carries no
        // secrets, so it merges straight into the cache.
        if command == "quota.list" {
            self.quota.on_response(success, data, error);
            // Stop the manual refresh's spin, held for its minimum duration so
            // an immediate reply still reads as a deliberate refresh.
            self.finish_quota_refresh(cx);
            cx.notify();
            return;
        }
        // The bundled bridge appends quota snapshots as session entries; poll
        // responses merge them and must not surface a stale-cursor error as a
        // user-facing banner.
        if command == "get_entries" {
            self.on_entries_response(id, success, data, error, cx);
            return;
        }
        // Dismissed or superseded picker requests cannot update a newer
        // picker or show a stale error after a session change.
        if command == "get_fork_messages" {
            if self.rewind_fetch_id.as_deref() != Some(id) {
                return;
            }
            self.rewind_fetch_id = None;
        }
        if command == "fork" {
            if self.rewind_fork_id.as_deref() != Some(id) {
                return;
            }
            self.rewind_fork_id = None;
        }
        // Only the matching reply releases the coalescing gate. If messages
        // arrived meanwhile, request one fresh snapshot after this response.
        if command == "get_session_stats" && self.context_stats_in_flight.as_deref() == Some(id) {
            self.context_stats_in_flight = None;
            if success && self.context_stats_pending {
                self.refresh_context_stats();
            } else {
                self.context_stats_pending = false;
            }
        }
        // Error handling (docs #error-handling): a failed command carries an
        // `error` string. Surface it, unwind command-specific optimistic
        // state, and stop — success paths below assume `data` is valid.
        if !success {
            if matches!(command, "switch_session" | "get_state") {
                self.pending_session_rename = None;
                self.session_rename_ready = false;
                self.pending_session_branch = None;
                self.session_branch_ready = false;
            }
            if command == "get_state" {
                // The branch reload a regenerate waits on never completed.
                self.pending_regenerate = None;
            }
            self.on_command_failure(command, error);
            match command {
                "get_fork_messages" => {
                    // The picker has nothing to show; close it rather than
                    // leave a spinner over pi's error.
                    self.rewind_fetching = false;
                    self.rewind_picker = None;
                    self.rewind_intent = ForkIntent::Edit;
                    self.rewind_prompt_images.clear();
                }
                "compact" => {
                    self.is_compacting = false;
                    self.refresh_context_stats();
                }
                // A failed switch can never complete the armed default push;
                // disarm so a later manual pick of the same model cannot be
                // overridden by the configured thinking level.
                "set_model" => {
                    self.default_model_armed = false;
                    self.send(CommandBody::GetState, "get_state");
                }
                // These changed local UI optimistically; re-read pi's state.
                "cycle_model"
                | "set_thinking_level"
                | "cycle_thinking_level"
                | "set_session_name" => {
                    self.send(CommandBody::GetState, "get_state");
                }
                _ => {}
            }
            return;
        }
        // A successful retry clears the banner it raised earlier.
        self.clear_error_from(command);
        // Commands whose replies carry no payload (e.g. `set_thinking_level`
        // answers `{"success":true}` with no `data`). They still need their
        // follow-up state refresh, so they are matched BEFORE the
        // data-required branch below.
        match command {
            "switch_session" => {
                // A resumed session keeps the model in its file (D-D).
                self.default_model_armed = false;
                // Keep the preview and settled turn clock visible until the
                // incoming snapshot arrives. Only an open turn belonged to
                // the process that was replaced.
                if self.turns.open {
                    self.reset_turns(cx);
                } else {
                    self.reset_turn_surfaces();
                }
                self.reset_queue();
                self.sync_review_context(cx);
                // Load before the potentially slower auth/quota probes.
                self.send(CommandBody::GetMessages, "get_messages");
                self.send(CommandBody::GetState, "get_state");
                self.refresh_catalogs();
                self.probe_auth();
                return;
            }
            "set_model" => {
                self.send(CommandBody::GetState, "get_state");
                self.send(
                    CommandBody::GetAvailableThinkingLevels,
                    "get_available_thinking_levels",
                );
                return;
            }
            "cycle_model" | "set_thinking_level" | "cycle_thinking_level" => {
                self.send(CommandBody::GetState, "get_state");
                return;
            }
            // Agent-control commands answer with no payload; nothing more to do.
            "set_steering_mode"
            | "set_follow_up_mode"
            | "set_auto_compaction"
            | "set_auto_retry"
            | "abort_retry"
            | "set_session_name"
            | "steer"
            | "follow_up" => {
                return;
            }
            // A prompt pi hands to an *extension command* never starts a run:
            // the answer is `{disposition: "handled"}` and no `agent_start` or
            // `agent_settled` follows. The composer arms the live "Working
            // for…" row optimistically at the send, so without this the row and
            // the Stop button stay up for a turn that does not exist — the
            // `/review` custom UI case in issue #76, where cancelling the
            // surface could not help because there was nothing to settle.
            // `started` and `queued` both mean a run is coming or continuing.
            "prompt" => {
                let handled = data
                    .as_ref()
                    .and_then(|data| data.get("disposition"))
                    .and_then(Value::as_str)
                    == Some("handled");
                // `prompt` is also how Orbit sends extension commands (the
                // title regenerator), and pi answers those `handled` too. Only
                // the composer's own prompt was armed for a run, so only its
                // reply may unwind one — otherwise regenerating a title mid-run
                // would abandon the live row of a run still streaming.
                if self.prompt_in_flight.as_deref() != Some(id) {
                    return;
                }
                self.prompt_in_flight = None;
                if handled {
                    self.abort_sent_at = None;
                    self.execution = SessionExecution::default();
                    self.busy = false;
                    self.transcript.abandon_reply();
                    // The turn opened at the send never ran: close it so the
                    // next prompt starts a fresh one.
                    self.finish_turn(cx);
                }
                return;
            }
            // `compact` also has a result payload on success; clearing the
            // compacting state belongs before the data gate.
            "compact" => {
                self.is_compacting = false;
                self.toast_info(tr!("events.context_compacted"));
                self.refresh_context_stats();
                self.send(CommandBody::GetState, "get_state");
                return;
            }
            // `get_fork_messages` answers the rewind picker. An empty payload is
            // still an answer: the list is empty, not unknown.
            "get_fork_messages" => {
                self.on_fork_messages_response(data, cx);
                return;
            }
            // `fork` moves the process onto a branched session file: treat it
            // as the session replacement it is (see `on_fork_response`).
            "fork" => {
                self.on_fork_response(data, refresh_sessions, cx);
                return;
            }
            // `clone` duplicates the session and moves the process onto the
            // copy. Adopt the new file/id when pi reports them, then reload.
            "clone" => {
                self.account_clone_pending = false;
                self.execution = SessionExecution::default();
                self.transcript.clear();
                self.current_title = None;
                self.reset_session_name(cx);
                self.current_session_path = None;
                self.added = 0;
                self.removed = 0;
                self.context = None;
                self.session_usage = None;
                self.reset_turns(cx);
                self.reset_queue();
                self.session_id = None;
                // A clone mirrors its source session; it is not put on the
                // default model.
                self.default_model_armed = false;
                if let Some(data) = data.as_ref() {
                    if let Some(file) = data.get("sessionFile").and_then(Value::as_str) {
                        self.adopt_session_file(PathBuf::from(file));
                    }
                    if let Some(id) = data.get("sessionId").and_then(Value::as_str) {
                        self.session_id = Some(id.to_string());
                        self.resolve_session_access(id);
                        self.reset_quota_entries();
                    }
                }
                self.sync_review_context(cx);
                *refresh_sessions = true;
                self.send(CommandBody::GetMessages, "get_messages");
                self.send(CommandBody::GetState, "get_state");
                self.refresh_catalogs();
                return;
            }
            _ => {}
        }

        let Some(data) = data else { return };
        match command {
            "get_state" => {
                if let Some(model) = data.get("model") {
                    if let Some(name) = model.get("name").and_then(serde_json::Value::as_str) {
                        self.model_label = name.to_string();
                    }
                    if let Some(id) = model.get("id").and_then(serde_json::Value::as_str) {
                        self.model_id = id.to_string();
                    }
                    if let Some(provider) =
                        model.get("provider").and_then(serde_json::Value::as_str)
                    {
                        self.model_provider = provider.to_string();
                    }
                }
                // The Git page labels its context with the provider/model.
                self.sync_review_context(cx);
                if let Some(level) = data
                    .get("thinkingLevel")
                    .and_then(serde_json::Value::as_str)
                {
                    self.thinking_label = level.to_string();
                }
                if let Some(file) = data.get("sessionFile").and_then(Value::as_str) {
                    self.adopt_session_file(PathBuf::from(file));
                }
                if let Some(id) = data.get("sessionId").and_then(Value::as_str) {
                    if self.access_transition.is_none() && self.session_id.as_deref() != Some(id) {
                        self.session_id = Some(id.to_string());
                        self.resolve_session_access(id);
                        // Entry ids are per-session; a different session means
                        // the bridge cursor must start over.
                        self.reset_quota_entries();
                        self.recover_latest_turn(cx);
                        self.sync_review_context(cx);
                        self.push_turn_records(cx);
                    }
                }
                // Agent control surface: streaming/compaction state, queue
                // modes, auto-compaction, and the session display name.
                let state = SessionState::from_value(data);
                self.execution.reconcile(&state);
                self.busy = state.is_streaming
                    || state.is_compacting
                    || self.execution.status().is_in_progress();
                self.is_compacting = state.is_compacting;
                self.follow_up_mode = state.follow_up_mode;
                self.steering_mode = state.steering_mode;
                self.auto_compaction = state.auto_compaction_enabled;
                match &state.session_name {
                    Some(name) if self.session_name.as_deref() != Some(name.as_str()) => {
                        self.session_name = Some(name.clone());
                        let name = name.clone();
                        self.session_name_input
                            .update(cx, |input, cx| input.set_text(name, cx));
                    }
                    None if self.session_name.is_some() => {
                        self.session_name = None;
                        self.seed_session_name_input(cx);
                    }
                    _ => {}
                }
                let loaded = |pending: Option<&PathBuf>| {
                    pending.is_some_and(|path| {
                        self.current_session_path.as_ref() == Some(path)
                            && data
                                .get("sessionFile")
                                .and_then(Value::as_str)
                                .is_some_and(|file| std::path::Path::new(file) == path)
                    })
                };
                let rename_loaded = loaded(self.pending_session_rename.as_ref());
                let branch_loaded = loaded(self.pending_session_branch.as_ref());
                if rename_loaded {
                    self.pending_session_rename = None;
                    self.session_rename_ready = true;
                    cx.notify();
                }
                if branch_loaded {
                    self.pending_session_branch = None;
                    self.session_branch_ready = true;
                    cx.notify();
                }
                self.sync_model_selector(cx);
                self.refresh_context_stats();
                // Capability probe: a pi that advertises `custom` will stream
                // `method:"custom"` frames for `ctx.ui.custom()`.
                if let Some(methods) = data
                    .get("capabilities")
                    .and_then(|caps| caps.get("extension_ui"))
                    .and_then(Value::as_array)
                {
                    self.custom_ui_supported = methods
                        .iter()
                        .any(|method| method.as_str() == Some("custom"));
                }
                // A `new_session` birth may still need its default model
                // pushed; this is a no-op otherwise.
                self.apply_default_model(cx);
                // A regenerate queued its prompt behind this reload: sending
                // it before `get_messages` landed would be wiped out by that
                // snapshot. The request id keeps an unrelated state reply from
                // firing a stale prompt.
                if self
                    .pending_regenerate
                    .as_ref()
                    .is_some_and(|pending| pending.state_id == id)
                {
                    if let Some(pending) = self.pending_regenerate.take() {
                        // The prompt's own images ride the resend, so the
                        // model sees the prompt it answered the first time.
                        self.attachments = pending.images;
                        self.submit(pending.text, cx);
                    }
                }
            }
            "get_messages" => {
                self.apply_messages_snapshot(data, cx);
                self.refresh_context_stats();
            }
            "get_available_models" => {
                self.available_models = data
                    .get("models")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|m| {
                                let id = m.get("id").and_then(serde_json::Value::as_str)?;
                                let name = m.get("name").and_then(serde_json::Value::as_str)?;
                                let provider =
                                    m.get("provider").and_then(serde_json::Value::as_str)?;
                                Some(ModelEntry {
                                    id: id.into(),
                                    name: name.into(),
                                    provider: provider.into(),
                                    context_window: m
                                        .get("contextWindow")
                                        .and_then(serde_json::Value::as_u64),
                                    thinking_levels: catalog_thinking_levels(m),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.sync_model_selector(cx);
                // The model catalog arrived after the session: retry a default
                // that could not be resolved yet.
                self.apply_default_model(cx);
                // The Git page sizes its commit-message prompt from the model's
                // context window, which only the catalog knows.
                self.sync_review_context(cx);
            }
            "get_available_thinking_levels" => {
                self.available_thinking_levels = data
                    .get("levels")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                self.sync_model_selector(cx);
            }
            "get_commands" => {
                let home = crate::platform::home_dir_opt();
                let workspace = self.current_workspace.clone();
                self.slash_commands = data
                    .get("commands")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|c| {
                                let name = c.get("name").and_then(Value::as_str)?;
                                let description =
                                    c.get("description").and_then(Value::as_str).unwrap_or("");
                                // `source` + `sourceInfo` carry the command's
                                // provenance; Orbit folds it into a scope badge.
                                let source = c.get("source").and_then(Value::as_str).unwrap_or("");
                                let info = c.get("sourceInfo");
                                let scope =
                                    info.and_then(|i| i.get("scope")).and_then(Value::as_str);
                                let origin =
                                    info.and_then(|i| i.get("origin")).and_then(Value::as_str);
                                let path = info.and_then(|i| i.get("path")).and_then(Value::as_str);
                                Some(SlashCommand {
                                    name: name.to_string(),
                                    description: description.to_string(),
                                    scope: mentions::classify_scope(
                                        source,
                                        scope,
                                        origin,
                                        path,
                                        workspace.as_deref(),
                                        home.as_deref(),
                                    ),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // A `/` menu already open picks up the fresh command list.
                self.sync_autocomplete(cx);
            }
            "get_session_stats" => {
                self.context = ContextUsage::from_stats(data);
                self.session_usage = SessionUsage::from_stats(data);
                if let Some(file) = data.get("sessionFile").and_then(Value::as_str) {
                    self.adopt_session_file(PathBuf::from(file));
                }
                self.maybe_auto_compact_at_threshold(cx);
            }
            "new_session" => {
                if !self.busy {
                    self.execution = SessionExecution::default();
                }
                self.transcript.clear();
                self.current_title = None;
                self.reset_session_name(cx);
                self.current_session_path = None;
                self.added = 0;
                self.removed = 0;
                self.context = None;
                self.last_auto_compacted_tokens = None;
                self.session_usage = None;
                // Widgets belong to the process that sent them.
                self.extension_widgets.clear();
                self.reset_turns(cx);
                self.reset_queue();
                self.sync_review_context(cx);
                *refresh_sessions = true;
                // A fresh session is born on the default model; `set_model`
                // is pushed once `get_state` reports the new id (see
                // `apply_default_model`).
                self.default_model_armed = true;
                if let Some(file) = data.get("sessionFile").and_then(Value::as_str) {
                    self.adopt_session_file(PathBuf::from(file));
                }
                self.send(CommandBody::GetState, "get_state");
                self.refresh_catalogs();
            }
            _ => {
                let _ = success;
            }
        }
    }

    /// Apply a provider-auth command response to the [`AuthManager`] and act
    /// on any effects it returns.
    pub(super) fn on_auth_response(
        &mut self,
        command: &str,
        success: bool,
        data: Option<&serde_json::Value>,
        error: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        match command {
            "auth.list" => {
                let before = self.auth.support();
                self.auth.on_list_response(success, data, error);
                if self.auth.support() != before && self.auth.support() == AuthSupport::Unsupported
                {
                    self.set_status(tr!("events.auth_rpc_missing"));
                }
            }
            "auth.status" => self.auth.on_status_response(success, data),
            "auth.login" => {
                self.auth.on_login_response(success, data, error);
                // Acknowledgement can arrive after a `started` event; make
                // sure the card reflects the manager either way.
            }
            "auth.logout" => {
                if let Some(provider) = data
                    .and_then(|data| data.get("provider"))
                    .and_then(serde_json::Value::as_str)
                {
                    self.auth.on_logout_response(success, provider);
                } else if success {
                    // Some servers answer without echoing the provider; the
                    // UI already refreshed via `auth_credentials_changed`.
                }
            }
            "auth.cancel" => {
                // Nothing to reconcile: the event stream confirms cancellation.
            }
            _ => {}
        }
        cx.notify();
    }

    /// Apply the poll shared by quota and approval history. A request sent
    /// before a session switch must never advance the new session's cursor.
    pub(super) fn on_entries_response(
        &mut self,
        id: &str,
        success: bool,
        data: Option<&serde_json::Value>,
        error: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.quota_entries_inflight.as_deref() != Some(id) {
            return;
        }
        self.quota_entries_inflight = None;
        if self.access_transition.is_some() {
            return;
        }
        if !success {
            let stale_cursor = self.quota_entries_cursor.is_some()
                && error.is_some_and(|error| error.contains("Entry not found"));
            if stale_cursor {
                self.quota_entries_cursor = None;
                self.quota_entries_next_poll = Instant::now();
                self.poll_quota_entries();
            } else {
                self.approval_history.unavailable = true;
                cx.notify();
            }
            return;
        }
        let Some(entries) = data
            .and_then(|data| data.get("entries"))
            .and_then(serde_json::Value::as_array)
        else {
            self.approval_history.unavailable = true;
            cx.notify();
            return;
        };
        if let Some(session) = self.session_id.as_deref() {
            let audit = &mut self.approval_history;
            let previous_count = audit.rows.len();
            let replace = self.quota_entries_cursor.is_none();
            if replace {
                audit.rows.clear();
                audit.page = 0;
            }
            audit.rows.extend(entries.iter().filter_map(|entry| {
                super::approval_history::ApprovalRecord::read(entry, session)
            }));
            if !audit.received
                || audit.unavailable
                || audit.rows.len() != previous_count
                || (replace && previous_count > 0)
            {
                cx.notify();
            }
            audit.received = true;
            audit.unavailable = false;
        }
        // The cursor is the last appended entry id: entries arrive in append
        // order, so the next poll asks for strictly newer ones only.
        if let Some(id) = entries
            .last()
            .and_then(|entry| entry.get("id"))
            .and_then(serde_json::Value::as_str)
        {
            self.quota_entries_cursor = Some(id.to_string());
        }
        if self.quota.on_entries(entries) {
            // A snapshot landed: no need for fast bootstrap polls.
            self.quota_entries_bootstrap = 0;
            cx.notify();
        }
    }

    /// Queue copied files using the same attachment rules as file drops.
    pub(super) fn drain_pasted_files(&mut self, cx: &mut Context<Self>) {
        let paths = self
            .input
            .update(cx, |input, _| std::mem::take(&mut input.pasted_files));
        for path in paths {
            if self.attachment_budget_exhausted() {
                self.report_attachment_limit();
                break;
            }
            self.queue_path(QueuedPath::classify(&path), None, cx);
        }
    }

    /// Move images the composer collected (clipboard paste) into the
    /// attachment queue. Called on tick and again at submit so a paste
    /// immediately followed by Enter still attaches.
    pub(super) fn drain_pasted_images(&mut self, cx: &mut Context<Self>) {
        if !self.input.read(cx).has_pasted_images() {
            return;
        }
        let pasted = self
            .input
            .update(cx, |input, _| std::mem::take(&mut input.pasted_images));
        for image in &pasted {
            if self.attachment_budget_exhausted() {
                self.report_attachment_limit();
                break;
            }
            let index = self.attachments.len();
            self.push_attachment(Attachment::from_image(image, index), cx);
        }
        if !pasted.is_empty() {
            cx.notify();
        }
    }

    /// Move long pastes the composer set aside into pill attachments. Called
    /// on tick and again at submit, so paste-then-Enter never loses the text.
    pub(super) fn drain_pasted_texts(&mut self, cx: &mut Context<Self>) {
        if !self.input.read(cx).has_pasted_texts() {
            return;
        }
        let pasted = self
            .input
            .update(cx, |input, _| std::mem::take(&mut input.pasted_texts));
        for text in pasted {
            if self.attachment_budget_exhausted() {
                self.report_attachment_limit();
                break;
            }
            self.pasted_texts.push(PastedText::new(text));
        }
        cx.notify();
    }

    /// Keep the chat composer's placeholder honest about what Enter does: an
    /// idle send starts a prompt, a send mid-run queues a follow-up or steers
    /// the live turn, depending on the configured send mode. The key changes
    /// only when that answer changes, so the heartbeat stays quiet.
    pub(super) fn sync_composer_placeholder(&mut self, cx: &mut Context<Self>) {
        let key = if self.is_running() {
            match theme::get(cx).ui.composer_send_mode {
                SendMode::FollowUp => "composer.placeholder_follow_up",
                SendMode::Steer => "composer.placeholder_steer",
            }
        } else {
            "composer.placeholder"
        };
        self.input
            .update(cx, |input, cx| input.set_placeholder_key(key, cx));
    }

    /// Post the "turn finished" notification for a settle and leave the
    /// session's row marked until the user actually reads it. Nothing is posted
    /// while the window is frontmost except the in-app toast, and a turn the
    /// user aborted holds no news. `session` is the file path that a banner
    /// click routes back to.
    ///
    /// Both settle paths meet here — the open session's and a parked background
    /// run's — which is what makes the review mark cover every session that
    /// finishes out of sight, not just the one on screen (issue #83).
    pub(super) fn notify_turn_finished(
        &mut self,
        session: Option<&Path>,
        title: Option<&str>,
        summary: Option<&transcript::TurnSummary>,
        cx: &mut Context<Self>,
    ) {
        let Some(summary) = summary else { return };
        if summary.aborted {
            return;
        }
        // The mark outlives the toast: it is the only cue left once the toast
        // has gone, and the only one that says *which* session it was.
        if let Some(path) = session {
            let in_front = self.transcript_in_front(cx);
            if should_mark_review(in_front, path, self.current_session_path.as_deref()) {
                let mark = if summary.failed {
                    ReviewMark::Failed
                } else {
                    ReviewMark::Done
                };
                if self.awaiting_review.insert(path.to_path_buf(), mark) != Some(mark) {
                    cx.notify();
                }
            }
        }
        let (subtitle, fallback, kind) = if summary.failed {
            (
                tr!("events.notify_turn_failed"),
                tr!("events.notify_turn_failed_body"),
                ToastKind::Error,
            )
        } else {
            (
                tr!("events.notify_turn_finished"),
                tr!("events.notify_turn_finished_body"),
                ToastKind::Success,
            )
        };
        let body = if summary.body.trim().is_empty() {
            fallback.as_str()
        } else {
            summary.body.as_str()
        };
        self.post_notification(session, title, &subtitle, body, kind);
    }

    /// Whether a full-page surface has replaced the chat column: Files, Git,
    /// Usage, Worktrees, or a full-width Review pane. Mirrors the renderer's own
    /// rule in `view.rs` (`feature_open` / `pane_full`) — keep the two in step,
    /// since a page that hides the transcript must also stop the review mark
    /// from being spent.
    fn chat_column_covered(&self, cx: &App) -> bool {
        let pane = self.sidepane.read(cx);
        // Same gate the renderer puts on a full-width Review pane: it only owns
        // the page once its dependencies are ready and no page already has it.
        let review_covers_chat =
            pane.is_open() && pane.is_full_width() && self.dependencies_ready();
        self.file_viewer.read(cx).is_open()
            || self.git_open
            || self.usage_open
            || self.approval_history_open
            || self.worktrees_open
            || review_covers_chat
    }

    /// Whether the transcript is the surface genuinely in front of the user:
    /// the window is frontmost and no full-page surface has replaced the chat
    /// area. A settle out of sight leaves a review mark even when the window is
    /// active (issue #83).
    fn transcript_in_front(&self, cx: &App) -> bool {
        self.window_active && !self.settings_open && !self.chat_column_covered(cx)
    }

    /// A run is blocked on an extension dialog — the one event a user cannot
    /// discover once they have left the window.
    fn notify_input_needed(&mut self, method: &str, value: &Value) {
        if !matches!(method, "select" | "confirm" | "input" | "editor") {
            return;
        }
        let title = self
            .current_title
            .clone()
            .or_else(|| self.session_name.clone());
        let waiting_body = tr!("events.notify_waiting_body");
        let body = value
            .get("title")
            .or_else(|| value.get("message"))
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .unwrap_or(&waiting_body);
        let session = self.current_session_path.clone();
        self.post_notification(
            session.as_deref(),
            title.as_deref(),
            &tr!("events.notify_waiting"),
            body,
            ToastKind::Warning,
        );
    }

    /// Deliver a background notification through every enabled channel.
    /// While the window is frontmost the banner and sound stay quiet — the
    /// in-app toast carries the event instead.
    fn post_notification(
        &mut self,
        session: Option<&Path>,
        title: Option<&str>,
        subtitle: &str,
        body: &str,
        kind: ToastKind,
    ) {
        let prefs = self.notification_prefs;
        if !prefs.desktop && !prefs.sound && !prefs.toasts {
            return;
        }
        if self.window_active {
            if prefs.toasts {
                let title = title
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or("Orbit Pi");
                self.push_toast(
                    kind,
                    title,
                    Some(notifications::preview(
                        body,
                        notifications::BODY_PREVIEW_CHARS,
                    )),
                );
            }
            return;
        }
        if prefs.desktop {
            let title = title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or("Orbit Pi");
            notifications::notify(session, title, subtitle, body);
        }
        if prefs.sound {
            notifications::play_sound();
        }
    }

    /// Re-point the workspace watcher when the active workspace moves.
    /// Comparing the last-attempted dir (rather than the live watcher) means
    /// a backend that failed to start is retried on the next workspace
    /// change, not every heartbeat. The branch chip belongs to the workspace,
    /// so it refetches here too.
    pub(super) fn sync_workspace_watcher(&mut self, cx: &mut Context<Self>) {
        if self.workspace_watch_dir == self.current_workspace {
            return;
        }
        self.workspace_watch_dir = self.current_workspace.clone();
        self.workspace_watcher = self
            .current_workspace
            .as_deref()
            .and_then(watch::WorkspaceWatcher::start);
        self.refresh_branch_status(cx);
        // The status bar's "Work in" chip and the Worktrees page both read the
        // repository's worktree list, so keep it current on every workspace
        // move (one background `git worktree list`).
        self.refresh_worktrees(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The review mark is only spent when the chat column is genuinely in front
    /// of the user. Every surface that replaces the chat area has to count as
    /// "covered", or a settle behind it would look read (issue #83).
    #[gpui::test]
    fn a_full_page_surface_is_not_the_transcript_in_front(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(crate::theme::Theme::for_id(crate::theme::ThemeId::Orbit));
            let app = cx.new(OrbitApp::new);
            app.update(cx, |app, cx| {
                app.window_active = true;
                assert!(
                    app.transcript_in_front(cx),
                    "a frontmost window on the chat is the transcript in front"
                );

                app.git_open = true;
                assert!(!app.transcript_in_front(cx), "the Git page covers it");
                app.git_open = false;

                app.usage_open = true;
                assert!(!app.transcript_in_front(cx), "the Usage page covers it");
                app.usage_open = false;

                app.worktrees_open = true;
                assert!(!app.transcript_in_front(cx), "the Worktrees page covers it");
                app.worktrees_open = false;

                app.settings_open = true;
                assert!(!app.transcript_in_front(cx), "Settings covers it");
                app.settings_open = false;

                app.window_active = false;
                assert!(!app.transcript_in_front(cx), "a background window is not");
                app.window_active = true;
                assert!(app.transcript_in_front(cx));
            });
        });
    }
}
