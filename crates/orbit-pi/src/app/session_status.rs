//! Execution state shared by the foreground and parked event pumps. Read/unread
//! state is deliberately separate: reading a result does not undo completion.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use orbit_rpc::{Event, SessionState, StatePulse};
use serde_json::Value;

use crate::dialog::{ApprovalRequest, DialogRequest};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SessionStatus {
    #[default]
    Idle,
    Running,
    Finalizing,
    Stalled,
    Unresponsive,
    WaitingApproval,
    WaitingInput,
    Retrying,
    Compacting,
    Completed,
    Failed,
    Stopped,
    Disconnected,
}

impl SessionStatus {
    pub(crate) fn is_in_progress(self) -> bool {
        matches!(
            self,
            Self::Running
                | Self::Finalizing
                | Self::Stalled
                | Self::Unresponsive
                | Self::WaitingApproval
                | Self::WaitingInput
                | Self::Retrying
                | Self::Compacting
        )
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Idle => tr!("sidebar.status_idle"),
            Self::Running => tr!("sidebar.status_running"),
            Self::Finalizing => tr!("sidebar.status_finalizing"),
            Self::Stalled => tr!("sidebar.status_stalled"),
            Self::Unresponsive => tr!("sidebar.status_unresponsive"),
            Self::WaitingApproval => tr!("sidebar.status_approval"),
            Self::WaitingInput => tr!("sidebar.status_input"),
            Self::Retrying => tr!("sidebar.status_retrying"),
            Self::Compacting => tr!("sidebar.status_compacting"),
            Self::Completed => tr!("sidebar.status_completed"),
            Self::Failed => tr!("sidebar.status_failed"),
            Self::Stopped => tr!("sidebar.status_stopped"),
            Self::Disconnected => tr!("sidebar.status_disconnected"),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PendingSessionRequest {
    pub id: String,
    pub method: String,
    pub value: Value,
    approval: bool,
}

#[derive(Clone, Debug)]
pub(super) struct RetryFailure {
    attempt: Option<u64>,
    final_error: Option<String>,
    settled: bool,
}

impl RetryFailure {
    pub(super) fn final_error(&self) -> Option<&str> {
        self.final_error.as_deref()
    }

    pub(super) fn diagnostics(&self) -> String {
        // Allowlist numeric metadata. Provider errors can contain secrets,
        // request bodies, or workspace data and must never be copied here.
        let mut text = String::from("Orbit: auto_retry_end\nOutcome: failed (settled)");
        if let Some(attempt) = self.attempt {
            text.push_str(&format!("\nRetry attempts: {attempt}"));
        }
        text
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct SessionExecution {
    running: bool,
    retry_failure: Option<RetryFailure>,
    pub retrying: bool,
    pub compacting: bool,
    outcome: SessionStatus,
    pub pending_request: Option<PendingSessionRequest>,
    pub prompt_id: Option<String>,
    pub parked_stop_at: Option<Instant>,
    last_progress: Option<Instant>,
    last_snapshot: Option<Instant>,
    phase_finalizing: bool,
    terminal_message: bool,
    terminal_end: bool,
    tools: HashSet<String>,
    unidentified_tool: bool,
    health: Option<SessionStatus>,
}

impl SessionExecution {
    pub fn from_status(outcome: SessionStatus) -> Self {
        Self {
            outcome,
            ..Self::default()
        }
    }

    pub fn status(&self) -> SessionStatus {
        if self.health == Some(SessionStatus::Unresponsive) {
            SessionStatus::Unresponsive
        } else if let Some(request) = &self.pending_request {
            if request.approval {
                SessionStatus::WaitingApproval
            } else {
                SessionStatus::WaitingInput
            }
        } else if self.retrying {
            SessionStatus::Retrying
        } else if self.compacting {
            SessionStatus::Compacting
        } else if self.running {
            self.health.unwrap_or(SessionStatus::Running)
        } else {
            self.outcome
        }
    }

    pub(super) fn retry_failure(&self) -> Option<&RetryFailure> {
        self.retry_failure
            .as_ref()
            .filter(|failure| failure.settled && self.status() == SessionStatus::Failed)
    }

    pub(super) fn dismiss_retry_failure(&mut self) {
        self.retry_failure = None;
    }

    pub fn start(&mut self) {
        if !self.running {
            self.retry_failure = None;
            self.running = true;
            self.outcome = SessionStatus::Idle;
            self.progress();
        }
    }

    fn progress(&mut self) {
        self.last_progress = Some(Instant::now());
        self.health = None;
    }

    /// This runs after the entire event batch. A real settle, later turn, or
    /// newly blocked tool observed in that batch takes precedence over a probe.
    pub fn observe_pulse(
        &mut self,
        pulse: StatePulse,
        queue_pending: bool,
        other_wait: bool,
        matches_session: impl FnOnce(&Value) -> bool,
    ) -> Option<Event> {
        if pulse.resumed {
            if let Some(sent) = &mut self.parked_stop_at {
                *sent = Instant::now();
            }
            self.last_snapshot = None;
            if self.status().is_in_progress() {
                self.progress();
            }
        }
        self.health = None;
        if !self.status().is_in_progress() {
            return None;
        }
        if let Some((sent, snapshot)) = pulse.snapshot.filter(|(_, data)| matches_session(data)) {
            self.last_snapshot = Some(Instant::now());
            self.phase_finalizing =
                snapshot.get("orbitRunPhaseV1").and_then(Value::as_str) == Some("finalizing");
            if let Some(event) = self.missed_settle(sent, &snapshot, queue_pending || other_wait) {
                return Some(event);
            }
        }
        let quiet = self.last_progress.map_or(Duration::ZERO, |at| at.elapsed());
        if pulse.unresponsive && quiet >= Duration::from_secs(8) {
            self.health = Some(SessionStatus::Unresponsive);
        } else if self
            .last_snapshot
            .is_some_and(|at| at.elapsed() < Duration::from_secs(16))
            && self.running
            && !queue_pending
            && !other_wait
            && self.pending_request.is_none()
            && !self.retrying
            && !self.compacting
        {
            if self.phase_finalizing && quiet >= Duration::from_secs(15) {
                self.health = Some(SessionStatus::Finalizing);
            } else if (self.terminal_end && quiet >= Duration::from_secs(15))
                || quiet >= Duration::from_secs(120)
            {
                self.health = Some(SessionStatus::Stalled);
            }
        }
        None
    }

    fn missed_settle(&self, sent: Instant, snapshot: &Value, blocked: bool) -> Option<Event> {
        // Pi 1.6.1 sets isIdle (and clears isStreaming) *before* awaiting
        // agent_settled hooks. Only the explicit, versioned probe capability
        // asserts that those hooks and the RPC prompt have finished.
        (self.running
            && self.terminal_message
            && self.terminal_end
            && self.last_progress.is_some_and(|at| sent > at)
            && self.prompt_id.is_none()
            && self.pending_request.is_none()
            && !self.retrying
            && !self.compacting
            && self.tools.is_empty()
            && !self.unidentified_tool
            && !blocked
            && snapshot.get("orbitRunPhaseV1").and_then(Value::as_str) == Some("settled")
            && snapshot.get("isStreaming").and_then(Value::as_bool) == Some(false)
            && snapshot.get("isCompacting").and_then(Value::as_bool) == Some(false)
            && snapshot.get("pendingMessageCount").and_then(Value::as_u64) == Some(0))
        .then_some(Event::AgentSettled {
            aborted: self.outcome == SessionStatus::Stopped,
        })
    }

    pub fn respond(&mut self, id: &str) {
        if self
            .pending_request
            .as_ref()
            .is_some_and(|request| request.id == id)
        {
            self.pending_request = None;
            self.progress();
        }
    }

    pub fn fail(&mut self) {
        *self = Self::from_status(SessionStatus::Failed);
    }

    pub fn stop(&mut self) {
        *self = Self::from_status(SessionStatus::Stopped);
    }

    pub fn reconcile(&mut self, state: &SessionState) {
        if state.is_streaming {
            self.start();
        }
        self.compacting = state.is_compacting;
        // isStreaming can be false between low-level runs or while a dialog
        // blocks a tool. Only agent_settled can complete known active work.
    }

    pub fn apply_event(&mut self, event: &Event) {
        if matches!(
            event,
            Event::AgentStart
                | Event::AgentEnd { .. }
                | Event::TurnStart
                | Event::MessageStart { .. }
                | Event::MessageUpdate { .. }
                | Event::MessageEnd { .. }
                | Event::ToolExecutionStart { .. }
                | Event::ToolExecutionUpdate { .. }
                | Event::ToolExecutionEnd { .. }
                | Event::QueueUpdate { .. }
                | Event::AutoRetryStart { .. }
                | Event::AutoRetryEnd { .. }
                | Event::CompactionStart { .. }
                | Event::CompactionEnd { .. }
        ) {
            self.progress();
        }
        match event {
            Event::AgentStart => {
                self.start();
                self.terminal_message = false;
                self.terminal_end = false;
            }
            Event::TurnStart => {
                // A new turn retires timed-out requests and the prior turn's terminal evidence.
                self.pending_request = None;
                self.terminal_message = false;
                self.terminal_end = false;
                // A queued turn may start within the same run.
                if self.retry_failure.take().is_some() {
                    self.outcome = SessionStatus::Idle;
                }
            }
            Event::AgentEnd { will_retry } => self.terminal_end = !will_retry,
            Event::ToolExecutionStart { value } => {
                self.terminal_message = false;
                if let Some(id) = value.get("toolCallId").and_then(Value::as_str) {
                    self.tools.insert(id.to_owned());
                } else {
                    self.unidentified_tool = true;
                }
            }
            Event::ToolExecutionEnd { value } => {
                if let Some(id) = value.get("toolCallId").and_then(Value::as_str) {
                    self.tools.remove(id);
                }
            }
            Event::Response {
                id,
                command,
                success,
                data,
                ..
            } if command == "prompt" && self.prompt_id.as_deref() == Some(id) => {
                self.prompt_id = None;
                if !success {
                    self.fail();
                } else if data
                    .as_ref()
                    .and_then(|value| value.get("disposition"))
                    .and_then(Value::as_str)
                    == Some("handled")
                {
                    *self = Self::default();
                }
            }
            Event::MessageEnd { value } => {
                let message = value.get("message").unwrap_or(value);
                if message.get("role").and_then(Value::as_str) == Some("assistant") {
                    let reason = message.get("stopReason").and_then(Value::as_str);
                    self.terminal_message =
                        matches!(reason, Some("stop" | "length" | "aborted" | "error"));
                    self.outcome = match reason {
                        Some("error") => SessionStatus::Failed,
                        Some("aborted") => SessionStatus::Stopped,
                        Some("stop" | "length" | "toolUse") => SessionStatus::Completed,
                        _ => self.outcome,
                    };
                }
            }
            Event::AgentSettled { aborted } => {
                let had_work = self.status().is_in_progress();
                let outcome = if *aborted || self.outcome == SessionStatus::Stopped {
                    SessionStatus::Stopped
                } else if self.outcome == SessionStatus::Failed {
                    SessionStatus::Failed
                } else if had_work {
                    SessionStatus::Completed
                } else {
                    self.outcome
                };
                let retry_failure = self.retry_failure.clone();
                *self = Self::from_status(outcome);
                if outcome == SessionStatus::Failed {
                    self.retry_failure = retry_failure.map(|failure| RetryFailure {
                        settled: true,
                        ..failure
                    });
                }
            }
            Event::AutoRetryStart { .. } => {
                self.retry_failure = None;
                self.retrying = true;
                self.terminal_end = false;
                self.terminal_message = false;
            }
            Event::AutoRetryEnd { value } => {
                self.retrying = false;
                self.retry_failure = None;
                if value.get("success").and_then(Value::as_bool) == Some(false) {
                    if retry_cancelled(value) {
                        self.outcome = SessionStatus::Stopped;
                    } else {
                        self.outcome = SessionStatus::Failed;
                        self.retry_failure = Some(RetryFailure {
                            attempt: value.get("attempt").and_then(Value::as_u64),
                            final_error: value
                                .get("finalError")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|text| !text.is_empty())
                                .map(str::to_owned),
                            settled: false,
                        });
                    }
                }
            }
            Event::CompactionStart { .. } => self.compacting = true,
            Event::CompactionEnd { value } => {
                self.compacting = false;
                if value.get("errorMessage").and_then(Value::as_str).is_some() {
                    self.outcome = SessionStatus::Failed;
                }
            }
            Event::ExtensionUiRequest { id, method, value } => {
                if method == "setStatus" {
                    if let Some(title) = ApprovalRequest::cancelled_title(value) {
                        if self.pending_request.as_ref().is_some_and(|request| {
                            request.approval
                                && request.value.get("title").and_then(Value::as_str) == Some(title)
                        }) {
                            self.pending_request = None;
                        }
                    }
                }
                if self.pending_request.is_none()
                    && DialogRequest::from_event(id.clone(), method, value).is_some()
                {
                    self.progress();
                    self.pending_request = Some(PendingSessionRequest {
                        id: id.clone(),
                        method: method.clone(),
                        value: value.clone(),
                        approval: ApprovalRequest::from_event(id.clone(), method, value).is_some(),
                    });
                }
            }
            Event::ProcessExited => {
                let status = self.status();
                *self = Self::from_status(
                    if status.is_in_progress() || status == SessionStatus::Idle {
                        SessionStatus::Disconnected
                    } else {
                        status
                    },
                );
            }
            _ => {}
        }
    }
}

/// Pi 1.6.1 identifies intentional retry cancellation on the wire. A Stop
/// request can race a genuine retry failure, so a local stop flag is not proof.
pub(super) fn retry_cancelled(value: &Value) -> bool {
    value.get("success").and_then(Value::as_bool) == Some(false)
        && value.get("finalError").and_then(Value::as_str) == Some("Retry cancelled")
}

impl super::OrbitApp {
    pub(super) fn remember_session_outcome(
        &mut self,
        path: std::path::PathBuf,
        status: SessionStatus,
    ) {
        if !status.is_in_progress() {
            self.session_outcomes.insert(path, status);
        }
    }

    pub(super) fn sidebar_session_statuses(
        &self,
    ) -> std::collections::HashMap<std::path::PathBuf, SessionStatus> {
        let mut statuses = self.session_outcomes.clone();
        for (path, parked) in &self.lives {
            statuses.insert(path.clone(), parked.execution.status());
        }
        if let Some(path) = &self.current_session_path {
            statuses.insert(path.clone(), self.execution.status());
        }
        statuses
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missed_settle_requires_a_fresh_authoritative_idle_after_terminal_evidence() {
        let mut execution = SessionExecution::default();
        execution.start();
        let before_terminal = Instant::now();
        execution.apply_event(&Event::MessageEnd {
            value: json!({"message": {"role": "assistant", "stopReason": "stop"}}),
        });
        execution.apply_event(&Event::AgentEnd { will_retry: false });
        let after_terminal = Instant::now() + Duration::from_millis(1);
        let mut snapshot = json!({"isStreaming": false, "isCompacting": false,
            "pendingMessageCount": 0, "isIdle": true});
        assert!(execution
            .missed_settle(after_terminal, &snapshot, false)
            .is_none());
        snapshot["orbitRunPhaseV1"] = json!("finalizing");
        assert!(execution
            .missed_settle(after_terminal, &snapshot, false)
            .is_none());
        snapshot["orbitRunPhaseV1"] = json!("settled");
        assert!(execution
            .missed_settle(before_terminal, &snapshot, false)
            .is_none());
        assert!(execution
            .missed_settle(after_terminal, &snapshot, true)
            .is_none());
        assert!(matches!(
            execution.missed_settle(after_terminal, &snapshot, false),
            Some(Event::AgentSettled { aborted: false })
        ));
        execution.apply_event(&Event::TurnStart);
        assert!(execution
            .missed_settle(after_terminal, &snapshot, false)
            .is_none());
    }

    #[test]
    fn tool_waits_and_retry_cancel_block_a_false_completion() {
        let mut execution = SessionExecution::default();
        execution.start();
        execution.apply_event(&Event::ToolExecutionStart {
            value: json!({"toolCallId": "a"}),
        });
        execution.apply_event(&Event::MessageEnd {
            value: json!({"message": {"role": "assistant", "stopReason": "aborted"}}),
        });
        execution.apply_event(&Event::AgentEnd { will_retry: false });
        let sent = Instant::now() + Duration::from_millis(1);
        let snapshot = json!({"orbitRunPhaseV1": "settled", "isStreaming": false,
            "isCompacting": false, "pendingMessageCount": 0});
        assert!(execution.missed_settle(sent, &snapshot, false).is_none());
        execution.apply_event(&Event::ToolExecutionEnd {
            value: json!({"toolCallId": "a"}),
        });
        execution.apply_event(&Event::AutoRetryStart { value: json!({}) });
        execution.apply_event(&Event::AutoRetryEnd {
            value: json!({"success": false, "finalError": "Retry cancelled"}),
        });
        execution.apply_event(&Event::AgentSettled { aborted: false });
        assert_eq!(execution.status(), SessionStatus::Stopped);
    }

    #[test]
    fn fresh_phase_distinguishes_finalizing_from_stall_and_wake_clears_both() {
        let mut execution = SessionExecution::default();
        execution.start();
        execution.last_progress = Some(Instant::now() - Duration::from_secs(130));
        let phase = |phase| StatePulse {
            snapshot: Some((Instant::now(), json!({"orbitRunPhaseV1": phase}))),
            ..StatePulse::default()
        };
        execution.observe_pulse(phase("finalizing"), false, false, |_| true);
        assert_eq!(execution.status(), SessionStatus::Finalizing);
        execution.observe_pulse(phase("busy"), false, false, |_| true);
        assert_eq!(execution.status(), SessionStatus::Stalled);
        execution.observe_pulse(
            StatePulse {
                unresponsive: true,
                ..StatePulse::default()
            },
            false,
            false,
            |_| true,
        );
        assert_eq!(execution.status(), SessionStatus::Unresponsive);
        execution.observe_pulse(
            StatePulse {
                resumed: true,
                ..StatePulse::default()
            },
            false,
            false,
            |_| true,
        );
        assert_eq!(execution.status(), SessionStatus::Running);
    }

    #[test]
    fn agent_end_does_not_complete_queued_or_retrying_work() {
        let mut state = SessionExecution::default();
        state.apply_event(&Event::AgentStart);
        state.apply_event(&Event::AgentEnd { will_retry: false });
        assert_eq!(state.status(), SessionStatus::Running);
        state.apply_event(&Event::AgentSettled { aborted: false });
        assert_eq!(state.status(), SessionStatus::Completed);
        state.reconcile(&SessionState::default());
        assert_eq!(state.status(), SessionStatus::Completed);
    }

    #[test]
    fn settled_failure_and_abort_are_distinct_from_completion() {
        let mut state = SessionExecution::default();
        state.start();
        state.apply_event(&Event::MessageEnd {
            value: json!({"message": {
                "role": "assistant", "stopReason": "error", "errorMessage": "unavailable"
            }}),
        });
        state.apply_event(&Event::AgentSettled { aborted: false });
        assert_eq!(state.status(), SessionStatus::Failed);
        state.start();
        state.apply_event(&Event::AgentSettled { aborted: true });
        assert_eq!(state.status(), SessionStatus::Stopped);
    }

    #[test]
    fn retry_recovery_requires_settlement_and_copies_only_allowlisted_fields() {
        let mut state = SessionExecution::default();
        state.apply_event(&Event::AgentStart);
        state.apply_event(&Event::AutoRetryStart {
            value: json!({"errorMessage": "secret"}),
        });
        assert!(state.retry_failure().is_none());
        state.apply_event(&Event::AutoRetryEnd {
            value: json!({"success": false, "attempt": 3, "finalError": "private response body"}),
        });
        assert!(state.retry_failure().is_none());
        state.apply_event(&Event::AgentSettled { aborted: false });
        assert_eq!(state.status(), SessionStatus::Failed);
        assert_eq!(
            state.retry_failure().unwrap().diagnostics(),
            "Orbit: auto_retry_end\nOutcome: failed (settled)\nRetry attempts: 3"
        );
        state.apply_event(&Event::AgentStart);
        assert!(state.retry_failure().is_none());
    }

    #[test]
    fn later_queued_turn_clears_the_earlier_retry_failure() {
        let mut state = SessionExecution::default();
        state.start();
        state.apply_event(&Event::AutoRetryEnd {
            value: json!({"success": false}),
        });
        state.apply_event(&Event::TurnStart);
        state.apply_event(&Event::AgentSettled { aborted: false });
        assert_eq!(state.status(), SessionStatus::Completed);
        assert!(state.retry_failure().is_none());
    }

    #[test]
    fn stopped_retry_and_other_failures_offer_no_retry_recovery() {
        for (wire_error, aborted, expected) in [
            ("Retry cancelled", false, SessionStatus::Stopped),
            ("provider error", true, SessionStatus::Stopped),
            ("provider error", false, SessionStatus::Failed),
        ] {
            let mut state = SessionExecution::default();
            state.start();
            if expected == SessionStatus::Stopped {
                state.apply_event(&Event::AutoRetryEnd {
                    value: json!({"success": false, "finalError": wire_error}),
                });
            } else {
                state.apply_event(&Event::MessageEnd {
                    value: json!({"message": {"role": "assistant", "stopReason": "error"}}),
                });
            }
            state.apply_event(&Event::AgentSettled { aborted });
            assert_eq!(state.status(), expected);
            assert!(state.retry_failure().is_none());
        }
    }

    #[test]
    fn successful_retry_replaces_the_failed_attempt() {
        let mut state = SessionExecution::default();
        state.start();
        state.apply_event(&Event::MessageEnd {
            value: json!({"message": {
                "role": "assistant", "stopReason": "error"
            }}),
        });
        state.apply_event(&Event::AutoRetryStart { value: json!({}) });
        assert_eq!(state.status(), SessionStatus::Retrying);
        state.apply_event(&Event::AgentStart);
        assert_eq!(state.status(), SessionStatus::Retrying);
        state.apply_event(&Event::MessageEnd {
            value: json!({"message": {
                "role": "assistant", "stopReason": "stop"
            }}),
        });
        state.apply_event(&Event::AutoRetryEnd {
            value: json!({"success": true}),
        });
        state.apply_event(&Event::AgentSettled { aborted: false });
        assert_eq!(state.status(), SessionStatus::Completed);
    }

    #[test]
    fn compaction_temporarily_overrides_running_and_completed() {
        for initial in [SessionStatus::Running, SessionStatus::Completed] {
            let mut state = SessionExecution::from_status(initial);
            if initial == SessionStatus::Running {
                state.start();
            }
            state.apply_event(&Event::CompactionStart { value: json!({}) });
            assert_eq!(state.status(), SessionStatus::Compacting);
            state.apply_event(&Event::CompactionEnd { value: json!({}) });
            assert_eq!(state.status(), initial);
        }
    }

    #[test]
    fn only_a_matching_response_clears_a_waiting_request() {
        let mut state = SessionExecution::default();
        state.start();
        state.apply_event(&Event::ExtensionUiRequest {
            id: "approval".into(),
            method: "select".into(),
            value: json!({"title": "[orbit-guard] bash\trm file", "options": ["Allow", "Deny"]}),
        });
        assert_eq!(state.status(), SessionStatus::WaitingApproval);
        state.reconcile(&SessionState::default());
        state.respond("other");
        assert_eq!(state.status(), SessionStatus::WaitingApproval);
        state.respond("approval");
        assert_eq!(state.status(), SessionStatus::Running);
    }

    #[test]
    fn input_waits_but_status_widgets_do_not() {
        let mut state = SessionExecution::default();
        state.start();
        state.apply_event(&Event::ExtensionUiRequest {
            id: "widget".into(),
            method: "setStatus".into(),
            value: json!({}),
        });
        assert_eq!(state.status(), SessionStatus::Running);
        state.apply_event(&Event::ExtensionUiRequest {
            id: "question".into(),
            method: "input".into(),
            value: json!({"title": "Which file?"}),
        });
        assert_eq!(state.status(), SessionStatus::WaitingInput);
        state.apply_event(&Event::TurnStart);
        assert_eq!(state.status(), SessionStatus::Running);
    }

    #[test]
    fn process_exit_cannot_turn_active_work_into_completed() {
        let mut state = SessionExecution::default();
        state.start();
        state.apply_event(&Event::ProcessExited);
        assert_eq!(state.status(), SessionStatus::Disconnected);
        state.reconcile(&SessionState::default());
        assert_eq!(state.status(), SessionStatus::Disconnected);
    }

    #[test]
    fn an_idle_snapshot_and_child_exit_do_not_erase_a_result() {
        for outcome in [
            SessionStatus::Completed,
            SessionStatus::Failed,
            SessionStatus::Stopped,
        ] {
            let mut state = SessionExecution::from_status(outcome);
            state.reconcile(&SessionState::default());
            state.apply_event(&Event::ProcessExited);
            assert_eq!(state.status(), outcome);
        }
    }

    #[test]
    fn an_extension_command_cannot_leave_an_optimistic_run_spinning() {
        let mut state = SessionExecution::default();
        state.start();
        state.prompt_id = Some("send-1".into());
        state.apply_event(&Event::Response {
            id: "other-command".into(),
            command: "prompt".into(),
            success: true,
            data: Some(json!({"disposition": "handled"})),
            error: None,
        });
        assert_eq!(state.status(), SessionStatus::Running);
        state.apply_event(&Event::Response {
            id: "send-1".into(),
            command: "prompt".into(),
            success: true,
            data: Some(json!({"disposition": "handled"})),
            error: None,
        });
        assert_eq!(state.status(), SessionStatus::Idle);
    }

    #[test]
    fn rejected_prompts_and_exhausted_retries_are_failed_not_completed() {
        let mut state = SessionExecution::default();
        state.start();
        state.prompt_id = Some("send-1".into());
        state.apply_event(&Event::Response {
            id: "send-1".into(),
            command: "prompt".into(),
            success: false,
            data: None,
            error: Some("invalid model".into()),
        });
        assert_eq!(state.status(), SessionStatus::Failed);
        state.start();
        state.apply_event(&Event::AutoRetryStart { value: json!({}) });
        state.apply_event(&Event::AutoRetryEnd {
            value: json!({"success": false}),
        });
        state.apply_event(&Event::AgentSettled { aborted: false });
        assert_eq!(state.status(), SessionStatus::Failed);
    }

    #[test]
    fn tool_failure_is_not_session_failure() {
        let mut state = SessionExecution::default();
        state.start();
        state.apply_event(&Event::ToolExecutionEnd {
            value: json!({"isError": true}),
        });
        assert_eq!(state.status(), SessionStatus::Running);
        state.apply_event(&Event::AgentSettled { aborted: false });
        assert_eq!(state.status(), SessionStatus::Completed);
    }
}
