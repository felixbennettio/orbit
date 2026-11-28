use super::format::*;
use super::*;
use gpui::Timer;

impl OrbitApp {
    /// Record a status message; the status bar surfaces it briefly (see
    /// [`STATUS_MESSAGE_TTL`]). Internal RPC chatter never calls this —
    /// only user-meaningful facts and failures.
    pub(super) fn set_status(&mut self, message: impl Into<String>) {
        self.status = message.into();
        self.status_at = Some(Instant::now());
    }

    /// Record a command / protocol / extension error. Unlike the transient
    /// status line, errors persist (in a red banner) until dismissed or
    /// superseded, so a failure is never silently lost.
    pub(super) fn set_error(&mut self, message: impl Into<String>) {
        self.raise_error(message, None);
    }

    /// Record an error raised by a named source — a wire command, or a
    /// non-command event such as a failed assistant message. A later success
    /// on the same source retires the banner by comparing it, never by
    /// matching the banner's translated text.
    pub(super) fn set_error_from(&mut self, source: &str, message: impl Into<String>) {
        self.raise_error(message, Some(source.to_string()));
    }

    fn raise_error(&mut self, message: impl Into<String>, source: Option<String>) {
        let message = message.into();
        // The banner renders on the chat and settings surfaces. The Git and
        // Usage pages own the main area, so an error raised while one of them
        // is open also surfaces as a toast — the failure is never off-screen.
        if self.git_open || self.usage_open {
            self.toast_error(message.clone());
        }
        self.error = Some(message);
        self.error_source = source;
    }

    /// Dismiss the current error banner.
    pub(super) fn dismiss_error(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.error_source = None;
        cx.notify();
    }

    /// A successful command clears the banner it previously raised (e.g. a
    /// retried `set_model`), so a fixed error doesn't linger. A banner raised
    /// by something else — another command, or an event that names no command —
    /// is left alone.
    pub(super) fn clear_error_from(&mut self, source: &str) {
        if self.error_source.as_deref() == Some(source) {
            self.error = None;
            self.error_source = None;
        }
    }

    /// Surface a failed command's `error` — the docs' `success: false`
    /// contract. A `parse` command is pi's response to unparseable input.
    pub(super) fn on_command_failure(
        &mut self,
        command: &str,
        error: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if command == "parse" {
            self.set_error_from(
                "parse",
                tr!(
                    "runtime.protocol_error",
                    error = error.unwrap_or(&tr!("runtime.parse_failed"))
                ),
            );
            return;
        }
        if command == "clone" {
            self.account_clone_pending = false;
            // A failed clone stayed on its source file; reclaim that binding.
            self.send(CommandBody::GetState, "get_state");
        }
        // A rejected prompt never opened a turn. The run state was set
        // optimistically when the prompt went out, so unwind it here instead of
        // leaving the composer on Stop and the transcript waiting for an answer
        // that is not coming (see `submit_as`).
        if command == "prompt" {
            self.execution.fail();
            self.busy = false;
            self.transcript.abandon_reply();
            // pi is the authority on whether something else is still running;
            // `get_state` re-syncs `busy` from it.
            self.send(CommandBody::GetState, "get_state");
        }
        let fallback = tr!("runtime.unspecified_error");
        let detail = error.unwrap_or(&fallback);
        self.set_error_from(
            command,
            tr!(
                "helpers.command_failed_detail",
                label = humanize_command(command),
                detail = detail
            ),
        );
    }

    /// Send a command to pi. Returns `false` when the write failed (or
    /// there is no process) so callers can keep the user's input intact.
    pub(super) fn send(&mut self, body: CommandBody, label: &str) -> bool {
        self.send_tracked(body, label).is_some()
    }

    /// [`Self::send`], returning pi's id for the command it queued. A caller
    /// that must recognise that command's own reply (a `prompt` and its
    /// `disposition`) keeps the id; everyone else drops it.
    pub(super) fn send_tracked(&mut self, body: CommandBody, label: &str) -> Option<String> {
        if self.account_switching {
            self.toast_warning(tr!("accounts.switch_in_progress"));
            return None;
        }
        if matches!(
            &body,
            CommandBody::Prompt { .. } | CommandBody::FollowUp { .. } | CommandBody::Steer { .. }
        ) && self.stop_reattach.is_some()
        {
            return None;
        }
        if self.remote.is_none()
            && matches!(
                &body,
                CommandBody::Prompt { .. }
                    | CommandBody::FollowUp { .. }
                    | CommandBody::Steer { .. }
            )
        {
            if let Err(error) = self.provider_accounts.routes() {
                self.set_error_from("account_profiles", error.to_string());
                return None;
            }
        }
        if self.remote.is_none() && self.access_pending.is_some()
            && matches!(&body, CommandBody::Prompt { .. } | CommandBody::FollowUp { .. } | CommandBody::Steer { .. })
        {
            self.toast_warning(tr!("access.mode_set_unavailable", mode = self.access_mode.label()));
            return None;
        }
        let changes_session = matches!(&body, CommandBody::NewSession | CommandBody::SwitchSession { .. } | CommandBody::CloneSession);
        let Some(client) = self.client.as_ref() else {
            self.toast_warning(tr!("runtime.pi_not_running"));
            return None;
        };
        match client.send(body) {
            Ok((id, _)) => {
                if changes_session {
                    self.access_transition = Some(id.clone());
                }
                Some(id)
            }
            Err(err) => {
                // Tagged with `label`: a later success on the same command
                // clears this banner, so a transient write failure cannot
                // strand a red banner the user has no way to dismiss.
                self.set_error_from(
                    label,
                    tr!("runtime.send_failed", label = label, error = err),
                );
                None
            }
        }
    }

    /// Re-fetch the model catalog and thinking levels for the current session.
    pub(super) fn refresh_catalogs(&mut self) {
        self.send(CommandBody::GetAvailableModels, "get_available_models");
        self.send(
            CommandBody::GetAvailableThinkingLevels,
            "get_available_thinking_levels",
        );
        self.send(CommandBody::GetCommands, "get_commands");
    }

    /// Re-fetch the current context-window estimate. Cheap; call after
    /// settle, session switch, compaction, and model changes.
    pub(super) fn refresh_context_stats(&mut self) {
        if self.context_stats_in_flight.is_some() {
            self.context_stats_pending = true;
            return;
        }
        self.context_stats_pending = false;
        self.context_stats_in_flight =
            self.send_tracked(CommandBody::GetSessionStats, "get_session_stats");
    }

    /// Make `client` the active pi process, resetting uptime / exit state.
    ///
    /// Callers send their primary command (`switch_session` / `new_session` /
    /// `get_state`) *before* [`probe_auth`](Self::probe_auth), so the slow
    /// provider-auth/quota probes never queue in front of the session load.
    pub(super) fn adopt_client(&mut self, client: PiClient) {
        self.clear_error_from("account_profiles");
        self.runtime = RuntimeStatus {
            started_at: Some(Instant::now()),
            alive: true,
            exited: false,
            error: None,
        };
        self.client = Some(client);
        self.stop_reattach = None;
        self.access_transition = None;
        // A new process starts a new session stream: entry ids from the old
        // process mean nothing here, and its unanswered stats request is gone.
        self.context_stats_in_flight = None;
        self.context_stats_pending = false;
        self.reset_quota_entries();
        // Nothing is in flight in a process that just started, so a stop left
        // pending on the previous one must not escalate against this one.
        self.abort_sent_at = None;
    }

    /// Tear down the active pi process (dropping `PiClient` kills the child).
    pub(super) fn drop_client(&mut self) {
        self.account_clone_pending = false;
        if self.execution.status().is_in_progress() {
            self.execution.stop();
        }
        if let Some(path) = &self.current_session_path {
            self.remember_session_outcome(path.clone(), self.execution.status());
        }
        // A process that exited on its own left its exit banner up; dropping
        // it supersedes that failure — a fresh process follows in the task /
        // restart paths, and an explicit stop acknowledges it.
        if self.runtime.exited
            && self.error_source.as_deref() != Some(REWIND_INTERRUPTED_ERROR_SOURCE)
        {
            self.error = None;
            self.error_source = None;
        }
        self.client = None;
        self.stop_reattach = None;
        self.access_transition = None;
        // The departing process owed us a stats reply that will never come.
        self.context_stats_in_flight = None;
        self.context_stats_pending = false;
        if self.take_pending_fork() {
            // The fork reply died with the client, but pi can write the branch
            // file first: keep the warning and make the sidebar pick it up.
            self.set_error_from(REWIND_INTERRUPTED_ERROR_SOURCE, tr!("rewind.interrupted"));
            self.sessions_refresh_pending = true;
        }
        self.runtime = RuntimeStatus::default();
        // The stop this clock belonged to has no process left to answer it.
        self.abort_sent_at = None;
        // A prompt the departing process never answered cannot be recognised
        // later, and the next process starts its own id sequence.
        self.prompt_in_flight = None;
        // Extension widgets belonged to the departing process.
        self.extension_widgets.clear();
        // So did every custom UI surface: its extension is gone with the
        // process, so nothing can answer it (issue #76).
        self.custom_ui.clear();
        self.custom_ui_focus_pending = false;
        self.is_compacting = false;
        self.title_generating = false;
        // A modal dialog or approval belonged to that process too: it can never
        // be answered, and its keys would land in the next one.
        self.dialog = None;
        self.dialog_focus_pending = false;
        self.approval = None;
        self.approval_focus_pending = false;
        self.ask = None;
        self.ask_tool_id = None;
        self.ask_questions.clear();
        self.ask_replay = None;
        self.ask_focus_pending = false;
        // Queued messages were queued for a run that no longer exists, and the
        // retry counter was counting that run's attempts.
        self.queue.interrupted();
        self.queue_edit = None;
        self.retrying = false;
        self.retry_detail = None;
        // A held agent error belonged to the departing run's attempt.
        self.pending_agent_error = None;
        // A login in flight dies with its process; remember the provider so
        // the next `auth.list` can reconcile a completion that happened while
        // Orbit was reconnecting.
        self.auth.on_disconnect();
        self.quota.on_disconnect();
        self.reset_quota_entries();
        // A `get_entries` still in flight dies with its process; without this the
        // poll would stay blocked forever on a response that can never arrive.
        self.quota_entries_inflight = false;
    }

    /// Forget the bridge cursor and schedule an immediate poll. Called when
    /// the active session (and therefore the entry-id space) changes. The
    /// workflow mode is per session, so it resolves here too: a pending New
    /// Task choice is committed to the new id, otherwise the stored mode is
    /// loaded.
    pub(super) fn reset_quota_entries(&mut self) {
        self.quota_entries_cursor = None;
        self.quota_entries_inflight = false;
        self.quota_entries_bootstrap = QUOTA_ENTRY_BOOTSTRAP_POLLS;
        self.quota_entries_next_poll = Instant::now();
        if let Some(id) = self.session_id.clone() {
            match self.workflow_pending.take() {
                Some(mode) => {
                    crate::workflow::persist_for(&id, mode);
                    self.workflow_mode = mode;
                }
                None => self.workflow_mode = crate::workflow::load_for(&id),
            }
            // A different session is a different pushed-default record.
            self.default_model_pushed = DefaultModelPushed::default();
        }
    }

    /// The catalog entry for the configured default model, if the catalog has
    /// it. A removed or renamed model must never poison a session (fail soft);
    /// a default without a provider matches by id alone, mirroring pi's own
    /// fuzzy match.
    pub(super) fn default_model_entry(&self) -> Option<&ModelEntry> {
        let id = self.session_default.model_id.as_deref()?;
        self.available_models.iter().find(|model| {
            model.id == id
                && self
                    .session_default
                    .provider
                    .as_deref()
                    .is_none_or(|provider| model.provider == provider)
        })
    }

    /// The resolved default as `(provider, id)`.
    fn resolve_default_model(&self) -> Option<(String, String)> {
        self.default_model_entry()
            .map(|model| (model.provider.clone(), model.id.clone()))
    }

    /// Push the default model to the live session. One-shot: armed by a
    /// `new_session` birth and disarmed once there is nothing left that can be
    /// applied. An unset, unknown, or already-active model is skipped silently.
    ///
    /// May be called again when the model catalog arrives after the session
    /// (it is requested right after `get_state`); the `default_model_pushed`
    /// record keeps that from resending `set_model`.
    pub(super) fn apply_default_model(&mut self, cx: &mut Context<Self>) {
        if !self.default_model_armed {
            return;
        }
        let Some(session) = self.session_id.clone() else {
            return;
        };
        if self.client.is_none() {
            return;
        }
        if self.session_default.is_unset() {
            // Nothing to push; nothing to retry later.
            self.default_model_armed = false;
            return;
        }
        if self.default_model_pushed.session.as_deref() != Some(session.as_str()) {
            self.default_model_pushed = DefaultModelPushed {
                session: Some(session),
                ..DefaultModelPushed::default()
            };
        }
        let model = self.resolve_default_model();
        if model.is_none() && self.available_models.is_empty() {
            // The catalog that would let us honour the default hasn't loaded
            // yet; stay armed for the `get_available_models` response.
            return;
        }
        let model_live = model
            .as_ref()
            .is_some_and(|(provider, id)| self.model_id == *id && self.model_provider == *provider);
        if let Some((provider, id)) = &model {
            if !model_live {
                let sent = self.default_model_pushed.model.as_ref()
                    == Some(&(provider.clone(), id.clone()));
                if !sent {
                    // Sent directly, not through `set_model`: the public setter
                    // disarms the session-birth default, which the push itself
                    // must not do.
                    self.send(
                        CommandBody::SetModel {
                            model_id: id.clone(),
                            provider: provider.clone(),
                        },
                        "set_model",
                    );
                    self.default_model_pushed.model = Some((provider.clone(), id.clone()));
                    cx.notify();
                }
                // pi applies the switch asynchronously and resets the level to
                // the model's own default when it lands, so a thinking level
                // sent now would be lost. Stay armed: the `get_state` that
                // follows the `set_model` response calls us again with the new
                // model live.
                return;
            }
        } else {
            // A missing model disarms: a removed/renamed id must not make
            // every later catalog refresh retry (fail soft).
            self.default_model_armed = false;
            return;
        }
        // Only once the default model is live: the supported levels come from
        // its catalog entry, so a stale or unsupported level is skipped the
        // same way a missing model is.
        let levels = self
            .default_model_entry()
            .map(|model| model.thinking_levels.clone())
            .unwrap_or_default();
        let thinking = self
            .session_default
            .thinking
            .clone()
            .filter(|level| levels.iter().any(|candidate| candidate == level));
        if let Some(level) = thinking {
            if self.thinking_label != level
                && self.default_model_pushed.thinking.as_deref() != Some(level.as_str())
            {
                self.send(
                    CommandBody::SetThinkingLevel {
                        level: level.clone(),
                    },
                    "set_thinking_level",
                );
                self.default_model_pushed.thinking = Some(level);
                cx.notify();
            }
        }
        self.default_model_armed = false;
    }

    /// Write the default model and persist it. It takes effect on the next
    /// session; the composer chip can still change the live one.
    pub(super) fn set_default_model(&mut self, slot: crate::session_defaults::SessionDefault) {
        self.session_default = slot;
        self.session_default.persist();
    }

    /// Poll the active process for new quota-bridge session entries, at most
    /// once per [`QUOTA_ENTRY_POLL_INTERVAL`]. The bridge appends a snapshot
    /// only when the numbers change, so a quiet account returns no entries.
    pub(super) fn poll_quota_entries(&mut self) {
        if self.extensions.quota().is_none() && self.extensions.workflow().is_none() {
            return;
        }
        if self.quota_entries_inflight || self.quota_entries_next_poll > Instant::now() {
            return;
        }
        if !self.client.as_mut().is_some_and(|client| client.is_alive()) {
            return;
        }
        self.quota_entries_inflight = true;
        let interval = if self.quota_entries_bootstrap > 0 {
            self.quota_entries_bootstrap -= 1;
            QUOTA_ENTRY_BOOTSTRAP_INTERVAL
        } else {
            QUOTA_ENTRY_POLL_INTERVAL
        };
        self.quota_entries_next_poll = Instant::now() + interval;
        let sent = self.send(
            CommandBody::GetEntries {
                since: self.quota_entries_cursor.clone(),
            },
            "get_entries",
        );
        if !sent {
            // No response is coming; unblock the next attempt.
            self.quota_entries_inflight = false;
        }
    }

    /// Ask pi for provider auth capabilities. Harmless on a pi that doesn't
    /// implement `auth.*`: the failed `auth.list` response marks auth
    /// unsupported and the Providers page keeps the file/Terminal fallback.
    pub(super) fn probe_auth(&mut self) {
        let wanted = self.auth.on_reconnect();
        self.send(CommandBody::AuthList, "auth.list");
        for provider in wanted {
            self.send(CommandBody::AuthStatus { provider }, "auth.status");
        }
        self.refresh_quota();
    }

    /// Ask pi for account quota/balance/spend for every connected provider.
    /// Harmless on a pi build without the quota RPC: the failed response marks
    /// it unsupported and the cards simply omit quota meters.
    pub(super) fn refresh_quota(&mut self) {
        if self.quota.support() == QuotaSupport::Unsupported {
            return;
        }
        self.send(CommandBody::QuotaList { provider: None }, "quota.list");
    }

    /// Refresh capabilities and per-provider status against the *current*
    /// process without clearing what the card already knows. Used when the
    /// Providers page opens and on Refresh.
    pub(super) fn refresh_auth(&mut self) {
        // Quota is its own namespace: a pi build without `auth.*` can still
        // report usage, so refresh it before the auth capability early return.
        self.refresh_quota();
        if self.auth.support() == AuthSupport::Unsupported {
            return;
        }
        self.send(CommandBody::AuthList, "auth.list");
        if self.auth.is_busy() {
            // A login is mid-flight; don't disturb it with status refreshes.
            return;
        }
        let providers: Vec<String> = self
            .auth
            .providers()
            .iter()
            .map(|provider| provider.id.clone())
            .collect();
        for provider in providers {
            self.send(CommandBody::AuthStatus { provider }, "auth.status");
        }
    }

    /// Perform the side effects the [`AuthManager`] emitted. The manager does
    /// no I/O; opening the browser and sending cancels happen here.
    pub(super) fn handle_auth_effects(&mut self, effects: Vec<AuthEffect>, cx: &mut Context<Self>) {
        self.sync_auth_prompt(cx);
        if effects.is_empty() {
            return;
        }
        for effect in effects {
            match effect {
                AuthEffect::OpenUrl(url) => {
                    if let Err(err) = platform::open_url(&url) {
                        self.toast_warning(tr!("runtime.browser_failed", error = err));
                    }
                }
                AuthEffect::CancelLogin(session_id) => {
                    self.send(CommandBody::AuthCancel { session_id }, "auth.cancel");
                }
                AuthEffect::RefreshProviders => {
                    // The login/logout already took effect in pi; no restart
                    // banner is needed on the RPC path.
                    self.provider_auth_dirty = false;
                    if let Some(session) = self.auth.login() {
                        if session.phase == LoginPhase::Succeeded {
                            self.toast_success(tr!(
                                "runtime.signed_in_to",
                                provider = session.provider
                            ));
                        }
                    }
                    self.send(CommandBody::AuthList, "auth.list");
                    self.refresh_quota();
                    self.refresh_catalogs();
                    self.reload_custom_providers(cx);
                }
            }
        }
        cx.notify();
    }

    /// Start a provider login through the RPC namespace. `method` comes from
    /// the provider's discovered capability, never a hardcoded flow.
    pub(super) fn auth_start_login(
        &mut self,
        provider: String,
        name: String,
        method: String,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.account_auth_path(&provider) {
            self.set_error_from("account_profiles", error.to_string());
            cx.notify();
            return;
        }
        if self.selected_account_id(&provider).is_some()
            && (self.auth.support() != AuthSupport::Supported || self.client.is_none())
        {
            // A Terminal login would silently modify Default, not this profile.
            self.toast_warning(tr!("accounts.rpc_required"));
            cx.notify();
            return;
        }
        if self.auth.is_busy() {
            self.auth_cancel_login(cx);
        }
        if self.auth.support() == AuthSupport::Unsupported {
            self.provider_oauth_login(provider, name, cx);
            return;
        }
        let session_id = self.auth.start_login(&provider, &method);
        self.sync_auth_prompt(cx);
        self.send(
            CommandBody::AuthLogin {
                provider,
                method,
                session_id: Some(session_id),
            },
            "auth.login",
        );
        cx.notify();
    }

    /// Cancel the active login and tell pi to tear its flow down.
    pub(super) fn auth_cancel_login(&mut self, cx: &mut Context<Self>) {
        if let Some(session_id) = self.auth.cancel_login() {
            self.send(CommandBody::AuthCancel { session_id }, "auth.cancel");
        }
        cx.notify();
    }

    pub(super) fn runtime_state(&self) -> RuntimeState {
        if self.client.is_none() {
            if self.runtime.error.is_some() {
                RuntimeState::Failed
            } else {
                RuntimeState::Stopped
            }
        } else if self.runtime.exited || !self.runtime.alive {
            RuntimeState::Exited
        } else {
            RuntimeState::Running
        }
    }

    /// Whether the active pi process is alive and has not exited — the only
    /// state in which commands sent over its stdin can still be answered. A
    /// never-started, stopped, or dead process all read as not live.
    pub(super) fn runtime_is_live(&self) -> bool {
        matches!(self.runtime_state(), RuntimeState::Running)
    }

    /// A queued retry may have been superseded by an explicit start or stop.
    pub(super) fn sidebar_runtime_retrying(&self) -> bool {
        self.auto_restart_scheduled && self.should_auto_restart_now()
    }

    /// Spawn the pi process (Start button). No-op while one is running.
    pub(super) fn runtime_start(&mut self, cx: &mut Context<Self>) {
        if self.client.is_some() || self.stop_recovery.is_some() {
            return;
        }
        let cwd = self
            .current_workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        match self.spawn_pi(&cwd, self.current_session_path.is_none()) {
            Ok(client) => {
                self.adopt_client(client);
                self.mcp_stamp = self.mcp.fingerprint_for(Some(&cwd));
                if let Some(path) = self.current_session_path.clone() {
                    self.attach_session_file(&path, cx);
                } else {
                    self.send(CommandBody::GetState, "get_state");
                    self.refresh_catalogs();
                    self.probe_auth();
                    self.toast_info(tr!("runtime.pi_process_started"));
                }
            }
            Err(err) => {
                let message = tr!("runtime.pi_spawn_failed", error = err);
                self.client = None;
                self.runtime.error = Some(message.clone());
                self.toast_error(message);
            }
        }
        cx.notify();
    }

    /// Stop the pi process (Stop button).
    pub(super) fn runtime_stop(&mut self, cx: &mut Context<Self>) {
        if self.rewind_transition_pending(cx) {
            return;
        }
        if let Some(restart) = &mut self.stop_recovery {
            *restart = false;
        }
        if self.client.is_some() {
            self.reap_active_client(false, cx);
        }
    }

    pub(super) fn reap_active_client(&mut self, restart: bool, cx: &mut Context<Self>) {
        if self.stop_recovery.is_some() {
            return;
        }
        let Some(client) = self.client.take() else {
            return;
        };
        self.queue.interrupted();
        self.recover_queue_drafts(cx);
        self.pending_regenerate = None;
        self.busy = false;
        self.transcript.apply_event(&Event::ProcessExited);
        self.finish_turn(cx);
        self.drop_client();
        let path = self.current_session_path.clone();
        self.stop_recovery = Some(restart && path.is_some());
        let reap = cx.background_spawn(async move { drop(client) });
        cx.spawn(async move |this, cx| {
            reap.await;
            let _ = this.update(cx, |app, cx| {
                let reattach = app.stop_recovery.take() == Some(true)
                    && app.client.is_none()
                    && app.current_session_path == path;
                if reattach {
                    if app.respawn_into_session(cx) {
                        app.toast_warning(tr!("runtime.pi_unresponsive_restart"));
                    }
                } else if app.client.is_none()
                    && app.current_session_path == path
                    && !app.runtime.exited
                {
                    app.toast_info(tr!("runtime.pi_process_stopped"));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Stop then start the pi process (Restart button, and the automatic
    /// respawn after an exit).
    pub(super) fn runtime_restart(&mut self, cx: &mut Context<Self>) {
        if self.stop_recovery.is_some() || self.rewind_transition_pending(cx) {
            return;
        }
        let was_running = self.is_running();
        self.drop_client();
        self.recover_queue_drafts(cx);
        if was_running {
            self.busy = false;
            self.transcript.apply_event(&Event::ProcessExited);
            self.finish_turn(cx);
        }
        self.runtime_start(cx);
    }

    /// Force a clean relaunch of the whole workbench: start a replacement
    /// instance of this build, stop every child process Orbit owns, and quit
    /// this one. The replacement spawns its own pi and reads sessions from
    /// disk, so the agent, catalog, and extensions all come up fresh.
    ///
    /// Spawning happens before teardown: if the platform refuses to launch a
    /// second instance, the current session is left exactly as it was.
    pub(super) fn reload_app(&mut self, cx: &mut Context<Self>) {
        if self.rewind_transition_pending(cx) {
            return;
        }
        if self.reloading_app {
            return;
        }
        self.reloading_app = true;
        if let Err(error) = platform::relaunch_current_app() {
            self.reloading_app = false;
            self.toast_error(tr!("settings.reload_app_failed", error = error));
            cx.notify();
            return;
        }
        self.stop_all_pi_processes();
        // Shells are children too: tear their PTYs down so the replacement
        // process does not inherit a window full of orphaned terminals.
        self.terminal_panel
            .update(cx, |panel, cx| panel.shutdown(cx));
        cx.quit();
    }

    /// Drop every pi process Orbit owns, active or parked. Used by
    /// [`Self::reload_app`] so no agent child outlives the window.
    fn stop_all_pi_processes(&mut self) {
        self.drop_client();
        self.lives.clear();
        self.pending_parks.clear();
        self.auto_restart_scheduled = false;
    }

    /// Start a fresh process on the session the UI is showing, quietly, after
    /// the previous one was dropped.
    ///
    /// This is the shape for "that process cannot serve this session any more":
    /// it spawns without the startup toast (the caller has its own line to say
    /// what happened) and re-attaches by path, so the conversation survives the
    /// process instead of landing in an empty new session. The caller drops the
    /// old client first — the forced stop does, the MCP apply does.
    ///
    /// Returns whether a process came back: a session pi never claimed has
    /// nothing to re-attach, and a failed spawn leaves its banner to explain.
    pub(super) fn respawn_into_session(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(session_path) = self.current_session_path.clone() else {
            return false;
        };
        let workspace = self.workspace_dir();
        match self.spawn_pi(&workspace, false) {
            Ok(client) => {
                self.adopt_client(client);
                self.mcp_stamp = self.mcp.fingerprint_for(Some(&workspace));
                let attaching = self.attach_session_file(&session_path, cx);
                cx.notify();
                attaching
            }
            Err(err) => {
                let message = tr!("runtime.pi_spawn_failed", error = err);
                self.client = None;
                self.runtime.error = Some(message.clone());
                self.toast_error(message);
                cx.notify();
                false
            }
        }
    }

    /// A fresh process has its own session until pi confirms the requested
    /// file. Keep sends blocked and never park it under that file meanwhile.
    pub(super) fn attach_session_file(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        self.stop_reattach = self
            .send_tracked(
                CommandBody::SwitchSession {
                    session_path: path.to_string_lossy().into_owned(),
                },
                "switch_session",
            )
            .map(|id| (id, Instant::now()));
        if self.stop_reattach.is_none() {
            self.fail_session_attach(cx);
            return false;
        }
        true
    }

    pub(super) fn fail_session_attach(&mut self, cx: &mut Context<Self>) {
        if self.stop_recovery.is_some() {
            // An earlier client's reap can still be in progress after navigation.
            self.drop_client();
        } else {
            self.reap_active_client(false, cx);
        }
        self.runtime.exited = true;
        cx.notify();
    }

    /// Decide whether an exit is worth respawning on its own, consuming one
    /// attempt when it is. A process that stayed up for
    /// [`AUTO_RESTART_HEALTHY_UPTIME`] resets the count first: that is a new
    /// failure, not a crash loop, so the budget refills.
    pub(super) fn take_auto_restart(&mut self) -> bool {
        if self
            .runtime
            .started_at
            .is_some_and(|at| at.elapsed() >= AUTO_RESTART_HEALTHY_UPTIME)
        {
            self.auto_restarts = 0;
        }
        if self.auto_restarts >= AUTO_RESTART_LIMIT {
            return false;
        }
        self.auto_restarts += 1;
        true
    }

    /// Whether the queued respawn should still happen. A Start or Stop while
    /// it waits clears `exited`, so the user wins. The exited client may still
    /// be held to retain stderr until `runtime_restart` drops it.
    pub(super) fn should_auto_restart_now(&self) -> bool {
        self.runtime.exited && (self.client.is_none() || !self.runtime.alive)
    }

    /// Handle the active process exiting: respawn it on its own, or — once the
    /// retry budget is spent — raise the banner that points at the Reconnect
    /// button (issue #76).
    ///
    /// One death can arrive as two events (the writer reports a dead stdin, the
    /// reader its EOF), so an exit that finds a respawn already queued is
    /// ignored: it must neither spend a second attempt nor raise a banner over
    /// a recovery that is already on its way.
    pub(super) fn on_process_exited(&mut self, cx: &mut Context<Self>) {
        if self.auto_restart_scheduled {
            return;
        }
        if !self.take_auto_restart() {
            if self.error_source.as_deref() != Some(REWIND_INTERRUPTED_ERROR_SOURCE) {
                self.set_error(self.process_exited_banner());
            }
            return;
        }
        self.auto_restart_scheduled = true;
        cx.spawn(async move |this, cx| {
            Timer::after(AUTO_RESTART_DELAY).await;
            let _ = this.update(cx, |app, cx| {
                app.auto_restart_scheduled = false;
                if app.should_auto_restart_now() {
                    app.runtime_restart(cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The banner for a dead process: pi's own last stderr line when it left
    /// one, so "process exited" is not a dead end. A bundled `.app` is the
    /// case that needs it most — a launch whose `PATH` cannot reach `node`
    /// dies on the shim's `env: node: No such file or directory`, which used
    /// to reach the user as nothing at all (issue #81).
    ///
    /// The line is redacted (MCP secret values never reach a banner) and
    /// clipped, so a stack trace cannot take over the bar.
    pub(super) fn process_exited_banner(&self) -> String {
        let detail = self
            .client
            .as_ref()
            .and_then(|client| {
                client
                    .recent_stderr(8)
                    .into_iter()
                    .rev()
                    .find(|line| !line.trim().is_empty())
            })
            .map(|line| clip_stderr_line(&self.mcp.redact_text(line.trim())));
        match detail {
            Some(detail) => tr!("events.process_exited_detail", error = detail),
            None => tr!("events.process_exited"),
        }
    }

    /// Register the active client under the session file pi reports. The
    /// startup process has no known path until pi's first state/stats
    /// response; a `new_session` re-keys it the same way (the handler clears
    /// `current_session_path` and the next response adopts the new file).
    /// An explicit switch never re-keys — its path is already claimed.
    pub(super) fn adopt_session_file(&mut self, file: PathBuf) {
        if self.current_session_path.is_none() {
            if self.remote.is_none() {
                let selection = self.provider_accounts.selection();
                if let Err(error) = self.provider_accounts.record_session(&file, &selection) {
                    self.drop_client();
                    self.set_error_from("account_profiles", error.to_string());
                }
            }
            self.current_session_path = Some(file);
        }
    }

    /// Park a background session, evicting the least-recently parked idle one
    /// if over the cap. Running sessions are never evicted.
    pub(super) fn park(&mut self, path: PathBuf, mut parked: ParkedSession) {
        if let Err(error) = self
            .provider_accounts
            .record_session(&path, &parked.accounts)
        {
            self.set_error_from("account_profiles", error.to_string());
            self.stash_interrupted_queue(Some(path), parked.queue);
            return;
        }
        parked.parked_at = Instant::now();
        if self.lives.len() >= MAX_LIVE_SESSIONS {
            let victim = self
                .lives
                .iter()
                .filter(|(_, p)| !p.busy && !p.queue.has_pending_work())
                .min_by_key(|(_, p)| p.parked_at)
                .map(|(k, _)| k.clone());
            if let Some(victim) = victim {
                self.lives.remove(&victim);
            }
        }
        self.lives.insert(path, parked);
    }

    /// Reap idle parked processes past [`PARKED_IDLE_TTL`]. Running sessions
    /// stay regardless of age. Called from the heartbeat; a no-op when nothing
    /// is parked.
    pub(super) fn reap_idle_parked(&mut self) {
        if self.lives.is_empty() && self.pending_parks.is_empty() {
            return;
        }
        let now = Instant::now();
        let alive = |parked: &ParkedSession| {
            parked.busy || parked.queue.has_pending_work()
                || now.duration_since(parked.parked_at) < PARKED_IDLE_TTL
        };
        self.lives.retain(|_, parked| alive(parked));
        self.pending_parks.retain(alive);
    }
}

/// One stderr line, capped so a multi-kilobyte stack trace cannot take over
/// the error banner.
fn clip_stderr_line(line: &str) -> String {
    const MAX_CHARS: usize = 200;
    if line.chars().count() <= MAX_CHARS {
        return line.to_string();
    }
    let mut out: String = line.chars().take(MAX_CHARS).collect();
    out.push('…');
    out
}
