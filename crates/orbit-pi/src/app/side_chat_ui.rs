//! A separate local Pi conversation in the right dock. A workspace owns its
//! draft, attachments, access/workflow modes, model & thinking level,
//! transcript, process, and approval requests — matching the main chat's
//! controls and visual language while keeping its session independent.

use super::*;
use crate::composer_send::SendMode;
use crate::model_selector::{provider_icon, thinking_display};
use crate::right_dock::DockTab;
use crate::theme::tokens::{
    button, context_menu, input, picker, ButtonSize, DynamicSpacing, IconSize, TextSize,
};
use crate::ui::button::{Button, ButtonVariant, IconButton, IconButtonVariant};
use crate::ui::chip::{ChipButton, ChipStyle, FileChip};
use crate::ui::popover::{column_menu, popover_list, PopoverExt};
use crate::ui::prelude::*;
use crate::ui::row::option_row;
use crate::ui::style::surface::SurfaceExt;

const SIDE_POPUP_W: f32 = 264.;
const SIDE_MODEL_POPUP_W: f32 = 300.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidePopup {
    None,
    Access,
    Workflow,
    Model,
    Thinking,
}

pub(super) struct SideChats {
    sessions: HashMap<PathBuf, SideChat>,
}

impl SideChats {
    pub(super) fn new(_cx: &mut Context<OrbitApp>) -> Self {
        Self {
            sessions: HashMap::new(),
        }
    }
}

struct SideChat {
    input: Entity<ComposerInput>,
    model_search: Entity<ComposerInput>,
    model_scroll: UniformListScrollHandle,
    popup_focus: FocusHandle,
    send_focus: FocusHandle,
    transcript: Transcript,
    client: Option<PiClient>,
    session_id: Option<String>,
    access_mode: AccessMode,
    access_pending: Option<AccessMode>,
    workflow_mode: WorkflowMode,
    workflow_pending: Option<WorkflowMode>,
    model_provider: String,
    model_id: String,
    model_label: String,
    thinking_label: String,
    available_thinking_levels: Vec<String>,
    attachments: Vec<Attachment>,
    attached_files: Vec<AttachedFile>,
    popup: SidePopup,
    loading: bool,
    busy: bool,
    stopping: bool,
    error: Option<String>,
    approval: Option<SideApproval>,
}

struct SideApproval {
    request: ApprovalRequest,
    focus: FocusHandle,
    highlight: usize,
}

impl SideChat {
    fn new(
        model_provider: String,
        model_id: String,
        model_label: String,
        thinking_label: String,
        cx: &mut Context<OrbitApp>,
    ) -> Self {
        Self {
            input: cx.new(|cx| {
                ComposerInput::new(cx)
                    .with_element_id("side-chat-composer")
                    .with_placeholder_key("composer.placeholder")
                    .with_attachments(true)
                    .with_max_lines(6)
            }),
            model_search: cx.new(|cx| {
                ComposerInput::new(cx)
                    .with_element_id("side-chat-model-search")
                    .with_key_context("Composer Picker")
                    .with_max_lines(1)
                    .with_wrap(false)
                    .with_placeholder_key("model_selector.search_models")
            }),
            model_scroll: UniformListScrollHandle::new(),
            popup_focus: cx.focus_handle().tab_stop(false),
            send_focus: cx.focus_handle().tab_stop(true),
            transcript: Transcript::new(),
            client: None,
            session_id: None,
            access_mode: AccessMode::default(),
            access_pending: None,
            workflow_mode: WorkflowMode::default(),
            workflow_pending: None,
            model_provider,
            model_id,
            model_label,
            thinking_label,
            available_thinking_levels: Vec::new(),
            attachments: Vec::new(),
            attached_files: Vec::new(),
            popup: SidePopup::None,
            loading: false,
            busy: false,
            stopping: false,
            error: None,
            approval: None,
        }
    }

    fn drain_pasted(&mut self, cx: &mut Context<OrbitApp>) -> bool {
        let mut changed = false;
        let paths = self
            .input
            .update(cx, |input, _| std::mem::take(&mut input.pasted_files));
        for path in paths {
            if self.attachments.len() + self.attached_files.len() >= MAX_ATTACHMENTS {
                break;
            }
            if let Some(att) = Attachment::from_path(&path) {
                self.attachments.push(att);
                changed = true;
            } else if let Some(file) = AttachedFile::from_path(&path) {
                self.attached_files.push(file);
                changed = true;
            }
        }
        if self.input.read(cx).has_pasted_images() {
            let pasted = self
                .input
                .update(cx, |input, _| std::mem::take(&mut input.pasted_images));
            for image in &pasted {
                if self.attachments.len() + self.attached_files.len() >= MAX_ATTACHMENTS {
                    break;
                }
                let ix = self.attachments.len();
                self.attachments.push(Attachment::from_image(image, ix));
                changed = true;
            }
        }
        changed
    }

    fn has_payload(&self, cx: &App) -> bool {
        !self.input.read(cx).text().trim().is_empty()
            || !self.attachments.is_empty()
            || !self.attached_files.is_empty()
    }

    fn can_choose_thinking(&self, models: &[ModelEntry]) -> bool {
        if self.available_thinking_levels.iter().any(|l| l != "off") {
            return true;
        }
        models
            .iter()
            .find(|m| m.provider == self.model_provider && m.id == self.model_id)
            .is_some_and(|m| m.thinking_levels.iter().any(|l| l != "off"))
    }

    fn thinking_options(&self, models: &[ModelEntry]) -> Vec<String> {
        if self.available_thinking_levels.iter().any(|l| l != "off") {
            return self.available_thinking_levels.clone();
        }
        models
            .iter()
            .find(|m| m.provider == self.model_provider && m.id == self.model_id)
            .map(|m| m.thinking_levels.clone())
            .unwrap_or_default()
    }

    fn build_payload(&mut self, cx: &mut Context<OrbitApp>) -> Option<(String, Option<Vec<Value>>)> {
        self.drain_pasted(cx);
        if crate::composer::any_composing(cx, &[&self.input]) {
            return None;
        }
        let typed = self.input.read(cx).text();
        let trimmed = typed.trim();
        if trimmed.is_empty() && self.attachments.is_empty() && self.attached_files.is_empty() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        for file in &self.attached_files {
            parts.push(format!("@{}", file.path.display()));
        }
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
        let message = parts.join("\n\n");
        let images = (!self.attachments.is_empty()).then(|| {
            self.attachments
                .iter()
                .map(|att| {
                    serde_json::json!({
                        "type": "image",
                        "mimeType": att.mime,
                        "data": att.data,
                    })
                })
                .collect::<Vec<_>>()
        });
        Some((message, images))
    }

    fn clear_draft(&mut self, cx: &mut Context<OrbitApp>) {
        self.attachments.clear();
        self.attached_files.clear();
        self.input.update(cx, |input, cx| input.set_text("", cx));
    }

    fn submit_as(&mut self, lane: Option<SendMode>, cx: &mut Context<OrbitApp>) {
        if self.loading || self.approval.is_some() || self.client.is_none() {
            return;
        }
        let Some((message, images)) = self.build_payload(cx) else {
            return;
        };
        let Some(client) = &self.client else {
            return;
        };
        let result = if self.busy {
            match lane.unwrap_or(SendMode::FollowUp) {
                SendMode::Steer => client.send(CommandBody::Steer { message, images }),
                SendMode::FollowUp => client.send(CommandBody::FollowUp { message, images }),
            }
        } else {
            client.send(CommandBody::Prompt {
                message,
                images,
                streaming_behavior: None,
            })
        };
        match result {
            Ok(_) => {
                if !self.busy {
                    self.busy = true;
                    self.transcript.expect_reply();
                }
                self.error = None;
                self.popup = SidePopup::None;
                self.clear_draft(cx);
            }
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<OrbitApp>) {
        if !self.busy || self.stopping {
            return;
        }
        let Some(client) = &self.client else { return };
        match client.send(CommandBody::Abort) {
            Ok(_) => {
                self.stopping = true;
                if let Some(approval) = self.approval.take() {
                    let _ = client.cancel_dialog(&approval.request.id);
                }
            }
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn set_access(&mut self, mode: AccessMode, cx: &mut Context<OrbitApp>) {
        if let Some(id) = self.session_id.as_deref() {
            if let Err(error) = mode.persist_for(id) {
                self.error = Some(error);
                cx.notify();
                return;
            }
        } else {
            self.access_pending = Some(mode);
        }
        self.access_mode = mode;
        self.popup = SidePopup::None;
        cx.notify();
    }

    fn set_workflow(&mut self, mode: WorkflowMode, cx: &mut Context<OrbitApp>) {
        self.workflow_mode = mode;
        if let Some(id) = self.session_id.as_deref() {
            crate::workflow::persist_for(id, mode);
        } else {
            self.workflow_pending = Some(mode);
        }
        self.popup = SidePopup::None;
        cx.notify();
    }

    fn set_model(&mut self, provider: String, model_id: String, label: String, cx: &mut Context<OrbitApp>) {
        self.popup = SidePopup::None;
        if self.busy {
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        self.model_provider = provider.clone();
        self.model_id = model_id.clone();
        self.model_label = label;
        if let Err(error) = client.send(CommandBody::SetModel { model_id, provider }) {
            self.error = Some(error.to_string());
        }
        cx.notify();
    }

    fn set_thinking(&mut self, level: String, cx: &mut Context<OrbitApp>) {
        self.popup = SidePopup::None;
        if self.busy {
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        self.thinking_label = level.clone();
        if let Err(error) = client.send(CommandBody::SetThinkingLevel { level }) {
            self.error = Some(error.to_string());
        }
        cx.notify();
    }

    fn respond(&mut self, id: &str, choice: usize, cx: &mut Context<OrbitApp>) -> bool {
        let (Some(client), Some(approval)) = (&self.client, &self.approval) else {
            return false;
        };
        if approval.request.id != id {
            return false;
        }
        let Some(option) = approval.request.options.get(choice) else {
            return false;
        };
        match client.send(CommandBody::Raw(serde_json::json!({
            "type": "extension_ui_response",
            "id": id,
            "value": option,
        }))) {
            Ok(_) => self.approval = None,
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
        self.approval.is_none()
    }

    fn apply(&mut self, event: &Event, cx: &mut Context<OrbitApp>) -> bool {
        let changed = self.transcript.apply_event(event);
        match event {
            Event::Response {
                command,
                success,
                data,
                error,
                ..
            } => match command.as_str() {
                "get_messages" => {
                    self.loading = false;
                    if let Some(data) = data.as_ref().filter(|_| *success) {
                        self.transcript.load_from(data);
                    } else {
                        self.error = Some(
                            error
                                .clone()
                                .unwrap_or_else(|| tr!("runtime.unspecified_error")),
                        );
                    }
                    true
                }
                "get_state" if *success => {
                    if let Some(data) = data.as_ref() {
                        if let Some(model) = data.get("model") {
                            if let Some(name) = model.get("name").and_then(Value::as_str) {
                                self.model_label = name.to_owned();
                            }
                            if let Some(id) = model.get("id").and_then(Value::as_str) {
                                self.model_id = id.to_owned();
                            }
                            if let Some(provider) = model.get("provider").and_then(Value::as_str) {
                                self.model_provider = provider.to_owned();
                            }
                        }
                        if let Some(level) = data.get("thinkingLevel").and_then(Value::as_str) {
                            self.thinking_label = level.to_owned();
                        }
                        if let Some(id) = data.get("sessionId").and_then(Value::as_str) {
                            if self.session_id.as_deref() != Some(id) {
                                self.session_id = Some(id.to_owned());
                                let stored_access = AccessMode::load_for(id);
                                self.access_mode = match self.access_pending.take() {
                                    Some(mode) if mode.persist_for(id).is_ok() => mode,
                                    _ => stored_access,
                                };
                                let stored_workflow = crate::workflow::load_for(id);
                                self.workflow_mode = match self.workflow_pending.take() {
                                    Some(mode) => {
                                        crate::workflow::persist_for(id, mode);
                                        mode
                                    }
                                    None => stored_workflow,
                                };
                            }
                        }
                        let is_streaming = data
                            .get("isStreaming")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let is_compacting = data
                            .get("isCompacting")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        self.busy = is_streaming || is_compacting;
                    }
                    true
                }
                "get_available_thinking_levels" if *success => {
                    if let Some(data) = data.as_ref() {
                        self.available_thinking_levels = data
                            .get("levels")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(str::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default();
                    }
                    true
                }
                "set_model" => {
                    if let Some(client) = &self.client {
                        let _ = client.send(CommandBody::GetState);
                        let _ = client.send(CommandBody::GetAvailableThinkingLevels);
                    }
                    if !success {
                        self.error = Some(
                            error
                                .clone()
                                .unwrap_or_else(|| tr!("runtime.unspecified_error")),
                        );
                    }
                    true
                }
                "set_thinking_level" => {
                    if let Some(client) = &self.client {
                        let _ = client.send(CommandBody::GetState);
                    }
                    if !success {
                        self.error = Some(
                            error
                                .clone()
                                .unwrap_or_else(|| tr!("runtime.unspecified_error")),
                        );
                    }
                    true
                }
                "prompt" if !success => {
                    self.busy = false;
                    self.stopping = false;
                    self.error = Some(
                        error
                            .clone()
                            .unwrap_or_else(|| tr!("runtime.unspecified_error")),
                    );
                    true
                }
                "prompt"
                    if data
                        .as_ref()
                        .and_then(|d| d.get("disposition"))
                        .and_then(Value::as_str)
                        == Some("handled") =>
                {
                    self.busy = false;
                    self.stopping = false;
                    true
                }
                "abort" if !success => {
                    self.stopping = false;
                    self.error = Some(
                        error
                            .clone()
                            .unwrap_or_else(|| tr!("runtime.unspecified_error")),
                    );
                    true
                }
                _ => changed,
            },
            Event::AgentStart => {
                self.busy = true;
                true
            }
            Event::AgentSettled { .. } => {
                self.busy = false;
                self.stopping = false;
                self.approval = None;
                true
            }
            Event::ExtensionUiRequest { id, method, value } => {
                if method == "setStatus" {
                    if let Some(title) = ApprovalRequest::cancelled_title(value) {
                        if self
                            .approval
                            .as_ref()
                            .is_some_and(|a| a.request.matches_title(title))
                        {
                            self.approval = None;
                            return true;
                        }
                    }
                }
                if !self.stopping && self.approval.is_none() {
                    if let Some(request) =
                        ApprovalRequest::from_event(id.clone(), method, value)
                    {
                        self.approval = Some(SideApproval {
                            request,
                            focus: cx.focus_handle().tab_stop(true),
                            highlight: 0,
                        });
                        return true;
                    }
                }
                if matches!(
                    method.as_str(),
                    "select" | "confirm" | "input" | "editor" | "custom"
                ) {
                    if let Some(client) = &self.client {
                        let _ = client.cancel_dialog(id);
                    }
                }
                changed
            }
            Event::ProcessExited => {
                self.loading = false;
                self.busy = false;
                self.stopping = false;
                self.approval = None;
                self.error = Some(tr!("runtime.pi_not_running"));
                true
            }
            _ => changed,
        }
    }
}

impl OrbitApp {
    pub(super) fn side_chat_selected(&self) -> bool {
        self.transcript.dock_tabs().active() == DockTab::SideChat
    }

    pub(super) fn has_side_chat(&self) -> bool {
        self.current_workspace
            .as_ref()
            .is_some_and(|workspace| self.side_chats.sessions.contains_key(workspace))
    }

    /// Top-bar Side Chat icon toggle — matches the adjacent Review, Terminal,
    /// and Explorer icon buttons (glyph only at rest, text on hover).
    pub(super) fn side_chat_control(
        &self,
        theme: Theme,
        pane_visible: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = "header-side-chat";
        let glyph = "icons/chat.svg";
        let visible = pane_visible && self.side_chat_selected();
        let pending = self
            .current_workspace
            .as_ref()
            .and_then(|workspace| self.side_chats.sessions.get(workspace))
            .is_some_and(|chat| chat.approval.is_some());
        let tooltip = if pending {
            format!("{} · {}", tr!("side_chat.title"), tr!("approval.permission_needed"))
        } else {
            tr!("side_chat.title")
        };
        if let Some(reason) = self.local_toolbar_unavailable().or_else(|| {
            (self.usage_open || self.approval_history_open).then(|| tr!("sidepane.back_to_chat"))
        }) {
            return super::view::disabled_toolbar_control(id, glyph, tooltip, reason, &theme)
                .into_any_element();
        }
        header_icon_button(
            id,
            &theme,
            visible,
            icon(
                glyph,
                ButtonSize::Medium.icon_size().px(&theme),
                if pending {
                    theme.accent_text
                } else if visible {
                    theme.text_primary
                } else {
                    theme.text_secondary
                },
            ),
        )
        .debug_selector(move || id.into())
        .tip(tooltip)
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|app, _, window, cx| {
                if app.side_chat_selected() && app.sidepane.read(cx).is_open() {
                    app.sidepane.update(cx, |pane, cx| pane.close(cx));
                    cx.notify();
                } else {
                    app.open_side_chat(window, cx);
                }
            }),
        )
        .into_any_element()
    }

    pub(super) fn open_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.current_workspace.clone().filter(|_| self.remote.is_none())
        else {
            return;
        };
        self.close_git_for_review(cx);
        self.session_details_open = false;
        self.transcript.dock_tabs_mut().activate(DockTab::SideChat);
        self.sidepane.update(cx, |pane, cx| pane.show_review(cx));
        let default_provider = self.model_provider.clone();
        let default_id = self.model_id.clone();
        let default_label = self.model_label.clone();
        let default_thinking = self.thinking_label.clone();
        let chat = self
            .side_chats
            .sessions
            .entry(workspace.clone())
            .or_insert_with(|| {
                SideChat::new(
                    default_provider,
                    default_id,
                    default_label,
                    default_thinking,
                    cx,
                )
            });
        chat.input.read(cx).focus(window);
        self.connect_side_chat(workspace, cx);
        cx.notify();
    }

    fn connect_side_chat(&mut self, workspace: PathBuf, cx: &mut Context<Self>) {
        let Some(chat) = self.side_chats.sessions.get_mut(&workspace) else {
            return;
        };
        if chat.loading || chat.client.is_some() || self.account_switching {
            return;
        }
        let routes = match self.provider_accounts.routes() {
            Ok(routes) => routes,
            Err(error) => {
                chat.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        chat.loading = true;
        chat.error = None;
        let extensions = self.extensions.clone();
        let trusted = self.project_trust_for(&workspace).is_trusted();
        let env = if trusted { self.mcp.secret_env() } else { Vec::new() };
        let store = super::workspace_store_dir().join("side-chat-sessions");
        cx.spawn(async move |app, cx| {
            let cwd = workspace.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let client = extensions.spawn_side_chat(&cwd, &store, &env, &routes, trusted)?;
                    client.send(CommandBody::GetMessages)?;
                    let _ = client.send(CommandBody::GetState);
                    let _ = client.send(CommandBody::GetAvailableThinkingLevels);
                    Ok::<_, anyhow::Error>(client)
                })
                .await;
            app.update(cx, |app, cx| {
                let Some(chat) = app.side_chats.sessions.get_mut(&workspace) else {
                    return;
                };
                match result {
                    Ok(client) => chat.client = Some(client),
                    Err(error) => {
                        chat.loading = false;
                        chat.error = Some(tr!("runtime.pi_spawn_failed", error = error.to_string()));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn side_chat_attach_files(&mut self, workspace: PathBuf, window: &Window, cx: &mut Context<Self>) {
        let dialog = rfd::AsyncFileDialog::new().set_title(tr!("composer_ops.attach_file_title"));
        cx.spawn_in(window, async move |this, cx| {
            let Some(handles) = dialog.pick_files().await else {
                return;
            };
            let paths: Vec<PathBuf> = handles.iter().map(|h| h.path().to_path_buf()).collect();
            let classified = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|p| {
                            if let Some(att) = Attachment::from_path(&p) {
                                (Some(att), None, None)
                            } else if let Some(file) = AttachedFile::from_path(&p) {
                                (None, Some(file), None)
                            } else {
                                (None, None, Some(p))
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update_in(cx, |app, window, cx| {
                if let Some(chat) = app.side_chats.sessions.get_mut(&workspace) {
                    for (att, file, reference) in classified {
                        if chat.attachments.len() + chat.attached_files.len() >= MAX_ATTACHMENTS {
                            break;
                        }
                        if let Some(att) = att {
                            chat.attachments.push(att);
                        } else if let Some(file) = file {
                            chat.attached_files.push(file);
                        } else if let Some(path) = reference {
                            let token = format!("@{} ", path.display());
                            chat.input.update(cx, |input, cx| input.insert_at_caret(&token, cx));
                        }
                    }
                    chat.input.read(cx).focus(window);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn tick_side_chats(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for chat in self.side_chats.sessions.values_mut() {
            changed |= chat.drain_pasted(cx);
            let Some(client) = &chat.client else { continue };
            for event in client.drain_events() {
                changed |= chat.apply(&event, cx);
                if matches!(event, Event::ProcessExited) {
                    if let Some(client) = chat.client.take() {
                        cx.background_spawn(async move { client.stop_process() }).detach();
                    }
                    break;
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    pub(super) fn render_side_chat(
        &self,
        theme: Theme,
        viewport_height: Pixels,
        cx: &Context<Self>,
    ) -> AnyElement {
        let width = self.sidepane.read(cx).width();
        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .overflow_hidden()
            .children(self.dock_tab_strip(&cx.entity(), theme, cx));
        if let Some((workspace, chat)) = self.current_workspace.as_ref().and_then(|workspace| {
            self.side_chats
                .sessions
                .get(workspace)
                .map(|chat| (workspace, chat))
        }) {
            let transcript = crate::transcript_view::with_file_link_handler(
                self.file_link_handler(Some(workspace.clone()), cx),
                || {
                    chat.transcript.render(
                        Some(workspace),
                        viewport_height,
                        width,
                        self.agent_calls,
                        None,
                        Some(self.image_opener(cx)),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        cx,
                    )
                },
            );
            body = body
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .w_full()
                        .overflow_hidden()
                        .child(transcript),
                )
                .child(self.side_chat_footer(workspace, chat, theme, cx));
        } else {
            body = body.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Button::new("open-side-chat", ButtonVariant::Secondary)
                            .label(tr!("side_chat.title"))
                            .on_click(
                                &theme,
                                cx.listener(|app, _, window, cx| app.open_side_chat(window, cx)),
                            ),
                    ),
            );
        }
        crate::sidepane::dock_shell("right-dock-side-chat", width, theme, body.into_any_element())
            .into_any_element()
    }

    fn side_chat_approval_bar(
        &self,
        workspace: &Path,
        approval: &SideApproval,
        theme: Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let request = &approval.request;
        let heading = if request.tool.trim().is_empty() {
            tr!("approval.permission_needed")
        } else {
            tr!("approval.allow_tool", tool = request.tool.clone())
        };
        let reason = request.reason.as_ref().map(|r| r.label());
        let reason_h = TextSize::Small.px(&theme) * 3.8;
        let mut buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(DynamicSpacing::Base06.px(&theme));
        for (ix, option) in request.options.iter().enumerate() {
            let is_deny = option.eq_ignore_ascii_case("deny");
            let is_primary = !is_deny && !option.to_ascii_lowercase().contains("always");
            let variant = if is_primary {
                ButtonVariant::Primary
            } else if is_deny {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Secondary
            };
            let id = ElementId::NamedInteger("side-chat-approval".into(), ix as u64);
            let target = workspace.to_owned();
            let req_id = request.id.clone();
            buttons = buttons.child(
                Button::keyed(id, variant)
                    .size(ButtonSize::Medium)
                    .label(option.clone())
                    .on_click(
                        &theme,
                        cx.listener(move |app, _, window, cx| {
                            if let Some(chat) = app.side_chats.sessions.get_mut(&target) {
                                if chat.respond(&req_id, ix, cx) {
                                    chat.input.read(cx).focus(window);
                                }
                            }
                        }),
                    ),
            );
        }

        div()
            .id("side-chat-approval-bar")
            .w_full()
            .min_w_0()
            .p(DynamicSpacing::Base08.px(&theme))
            .floating_card_surface(&theme, theme.accent.opacity(0.3), theme.surface_elevated)
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base06.px(&theme))
            .track_focus(&approval.focus)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(DynamicSpacing::Base08.px(&theme))
                    .child(
                        div()
                            .flex_none()
                            .size(px(26.))
                            .rounded(button::RADIUS.px(&theme))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(theme.accent.opacity(0.16))
                            .child(icon(
                                "icons/lock.svg",
                                IconSize::Small.px(&theme),
                                theme.accent_text,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(TextSize::Small.px(&theme))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_primary)
                                    .child(heading),
                            )
                            .when(!request.detail.trim().is_empty(), |col| {
                                col.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .mt(px(1.))
                                        .font_family(theme::code_font_family())
                                        .truncate()
                                        .text_size(TextSize::Small.px(&theme))
                                        .text_color(theme.text_muted)
                                        .child(request.detail.clone()),
                                )
                            })
                            .when_some(reason, |col, reason| {
                                col.child(
                                    div()
                                        .id("side-chat-approval-reason")
                                        .w_full()
                                        .min_w_0()
                                        .max_h(reason_h)
                                        .overflow_y_scroll()
                                        .occlude()
                                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                                        .whitespace_normal()
                                        .text_size(TextSize::Small.px(&theme))
                                        .text_color(theme.text_secondary)
                                        .child(reason),
                                )
                            }),
                    ),
            )
            .child(div().w_full().flex().justify_end().child(buttons))
            .into_any_element()
    }

    fn side_chat_access_popup(
        &self,
        workspace: &Path,
        chat: &SideChat,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if chat.popup != SidePopup::Access {
            return None;
        }
        let theme = theme::get(cx).for_floating();
        let mut list = div().w_full().flex().flex_col();
        for (ix, mode) in AccessMode::ALL.iter().enumerate() {
            let mode = *mode;
            let selected = mode == chat.access_mode;
            let target = workspace.to_owned();
            let entry = picker_entry(
                div().id(ElementId::NamedInteger("side-access-row".into(), ix as u64)),
                &theme,
            )
            .cursor_pointer()
            .when(selected, |row| row.bg(theme.selected_wash()))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |app, _, window, cx| {
                    if let Some(chat) = app.side_chats.sessions.get_mut(&target) {
                        chat.set_access(mode, cx);
                        chat.input.read(cx).focus(window);
                    }
                }),
            )
            .children(option_row(
                &theme,
                icon(
                    mode.icon(),
                    context_menu::ICON.px(&theme),
                    mode.icon_tint(&theme).unwrap_or(if selected {
                        theme.accent_text
                    } else {
                        theme.text_muted
                    }),
                ),
                mode.label(),
                mode.description(),
                selected,
                false,
            ));
            if selected {
                list = list.child(entry);
            } else {
                list = list.child(crate::motion::hover(
                    entry,
                    format!("side-access-hover-{ix}"),
                    &theme,
                    crate::motion::Hover::row(&theme),
                ));
            }
        }
        let close_target = workspace.to_owned();
        let popup = popover_list(div(), &theme)
            .w(px(SIDE_POPUP_W))
            .overflow_hidden()
            .track_focus(&chat.popup_focus)
            .dismiss_on_outside(cx.listener(move |app, _, _, cx| {
                if let Some(chat) = app.side_chats.sessions.get_mut(&close_target) {
                    chat.popup = SidePopup::None;
                    cx.notify();
                }
            }))
            .child(list);
        Some(column_menu(popup, "side-chat-access-in", &theme))
    }

    fn side_chat_workflow_popup(
        &self,
        workspace: &Path,
        chat: &SideChat,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if chat.popup != SidePopup::Workflow {
            return None;
        }
        let theme = theme::get(cx).for_floating();
        let mut list = div().w_full().flex().flex_col();
        for (ix, mode) in WorkflowMode::ALL.iter().enumerate() {
            let mode = *mode;
            let selected = mode == chat.workflow_mode;
            let target = workspace.to_owned();
            let entry = picker_entry(
                div().id(ElementId::NamedInteger("side-workflow-row".into(), ix as u64)),
                &theme,
            )
            .cursor_pointer()
            .when(selected, |row| row.bg(theme.selected_wash()))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |app, _, window, cx| {
                    if let Some(chat) = app.side_chats.sessions.get_mut(&target) {
                        chat.set_workflow(mode, cx);
                        chat.input.read(cx).focus(window);
                    }
                }),
            )
            .children(option_row(
                &theme,
                icon(
                    mode.icon(),
                    context_menu::ICON.px(&theme),
                    if selected {
                        theme.accent_text
                    } else {
                        theme.text_muted
                    },
                ),
                mode.label(),
                mode.description(),
                selected,
                false,
            ));
            if selected {
                list = list.child(entry);
            } else {
                list = list.child(crate::motion::hover(
                    entry,
                    format!("side-workflow-hover-{ix}"),
                    &theme,
                    crate::motion::Hover::row(&theme),
                ));
            }
        }
        let close_target = workspace.to_owned();
        let popup = popover_list(div(), &theme)
            .w(px(SIDE_POPUP_W))
            .overflow_hidden()
            .track_focus(&chat.popup_focus)
            .dismiss_on_outside(cx.listener(move |app, _, _, cx| {
                if let Some(chat) = app.side_chats.sessions.get_mut(&close_target) {
                    chat.popup = SidePopup::None;
                    cx.notify();
                }
            }))
            .child(list);
        Some(column_menu(popup, "side-chat-workflow-in", &theme))
    }

    fn side_chat_model_popup(
        &self,
        workspace: &Path,
        chat: &SideChat,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if chat.popup != SidePopup::Model {
            return None;
        }
        let theme = theme::get(cx).for_floating();
        let needle = chat.model_search.read(cx).text().trim().to_lowercase();
        let hidden = crate::hidden_models::all();
        let rows: Vec<ModelEntry> = self
            .available_models
            .iter()
            .filter(|m| {
                (!hidden.contains(&m.provider, &m.id)
                    || (m.provider == chat.model_provider && m.id == chat.model_id))
                    && (needle.is_empty()
                        || m.id.to_lowercase().contains(&needle)
                        || m.name.to_lowercase().contains(&needle)
                        || m.provider.to_lowercase().contains(&needle))
            })
            .cloned()
            .collect();
        let row_h = picker::entry_height(&theme);
        let pad_y = picker::list_padding_y(&theme);
        let list_h = (row_h * rows.len().max(1) as f32 + pad_y * 2.).min(px(240.));
        let active_provider = chat.model_provider.clone();
        let active_id = chat.model_id.clone();
        let target_ws = workspace.to_owned();
        let this = cx.entity();
        let list: AnyElement = if rows.is_empty() {
            div()
                .w_full()
                .py(pad_y)
                .child(
                    picker_entry(div(), &theme)
                        .text_color(theme.text_muted)
                        .child(tr!("settings.no_models_match")),
                )
                .into_any_element()
        } else {
            let list = uniform_list("side-chat-model-list", rows.len(), move |range, _, _| {
                range
                    .map(|ix| {
                        let model = &rows[ix];
                        let selected =
                            model.provider == active_provider && model.id == active_id;
                        let target = target_ws.clone();
                        let provider = model.provider.clone();
                        let model_id = model.id.clone();
                        let label = model.name.clone();
                        let this = this.clone();
                        let entry = picker_entry(
                            div().id(ElementId::NamedInteger(
                                "side-chat-model-row".into(),
                                ix as u64,
                            )),
                            &theme,
                        )
                        .h(row_h)
                        .justify_between()
                        .cursor_pointer()
                        .when(selected, |r| r.bg(theme.selected_wash()))
                        .text_color(if selected {
                            theme.text_primary
                        } else {
                            theme.text_secondary
                        })
                        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                            this.update(cx, |app, cx| {
                                if let Some(chat) = app.side_chats.sessions.get_mut(&target) {
                                    chat.set_model(provider.clone(), model_id.clone(), label.clone(), cx);
                                    chat.input.read(cx).focus(window);
                                }
                            });
                        })
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap(DynamicSpacing::Base06.px(&theme))
                                .child(icon_dyn(
                                    provider_icon(&model.provider),
                                    context_menu::ICON.px(&theme),
                                    provider_mark_color(&model.provider, &theme, theme.text_muted),
                                ))
                                .child(div().min_w_0().truncate().child(model.name.clone())),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(TextSize::XSmall.px(&theme))
                                .text_color(theme.text_muted)
                                .child(crate::providers::provider_display_name(&model.provider)),
                        );
                        if selected {
                            div().h(row_h).w_full().child(entry)
                        } else {
                            div().h(row_h).w_full().child(crate::motion::hover(
                                entry,
                                format!("side-model-hover-{ix}"),
                                &theme,
                                crate::motion::Hover::row(&theme),
                            ))
                        }
                    })
                    .collect()
            })
            .w_full()
            .h(list_h)
            .track_scroll(chat.model_scroll.clone())
            .py(pad_y);
            div()
                .id("side-chat-model-scroll")
                .w_full()
                .occlude()
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(list)
                .into_any_element()
        };

        let close_target = workspace.to_owned();
        let popup = popover_list(div(), &theme)
            .w(px(SIDE_MODEL_POPUP_W))
            .overflow_hidden()
            .dismiss_on_outside(cx.listener(move |app, _, _, cx| {
                if let Some(chat) = app.side_chats.sessions.get_mut(&close_target) {
                    chat.popup = SidePopup::None;
                    cx.notify();
                }
            }))
            .child(crate::ui::field::search_field(chat.model_search.clone(), &theme).w_full())
            .child(list);
        Some(column_menu(popup, "side-chat-model-in", &theme))
    }

    fn side_chat_thinking_popup(
        &self,
        workspace: &Path,
        chat: &SideChat,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if chat.popup != SidePopup::Thinking {
            return None;
        }
        let levels = chat.thinking_options(&self.available_models);
        if levels.is_empty() {
            return None;
        }
        let theme = theme::get(cx).for_floating();
        let mut list = div().w_full().flex().flex_col();
        for (ix, level) in levels.iter().enumerate() {
            let selected = level == &chat.thinking_label;
            let label = thinking_display(level);
            let level = level.clone();
            let target = workspace.to_owned();
            let entry = picker_entry(
                div().id(ElementId::NamedInteger("side-thinking-row".into(), ix as u64)),
                &theme,
            )
            .cursor_pointer()
            .justify_between()
            .when(selected, |r| r.bg(theme.selected_wash()))
            .text_color(if selected {
                theme.text_primary
            } else {
                theme.text_secondary
            })
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |app, _, window, cx| {
                    if let Some(chat) = app.side_chats.sessions.get_mut(&target) {
                        chat.set_thinking(level.clone(), cx);
                        chat.input.read(cx).focus(window);
                    }
                }),
            )
            .child(label);
            if selected {
                list = list.child(entry);
            } else {
                list = list.child(crate::motion::hover(
                    entry,
                    format!("side-thinking-hover-{ix}"),
                    &theme,
                    crate::motion::Hover::row(&theme),
                ));
            }
        }
        let close_target = workspace.to_owned();
        let popup = popover_list(div(), &theme)
            .w(px(160.))
            .overflow_hidden()
            .track_focus(&chat.popup_focus)
            .dismiss_on_outside(cx.listener(move |app, _, _, cx| {
                if let Some(chat) = app.side_chats.sessions.get_mut(&close_target) {
                    chat.popup = SidePopup::None;
                    cx.notify();
                }
            }))
            .child(list);
        Some(column_menu(popup, "side-chat-thinking-in", &theme))
    }

    fn side_chat_footer(
        &self,
        workspace: &Path,
        chat: &SideChat,
        theme: Theme,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let gap = DynamicSpacing::Base08.px(&theme);
        let mut footer = div()
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_col()
            .gap(gap)
            .p(gap);

        if let Some(approval) = &chat.approval {
            footer = footer.child(self.side_chat_approval_bar(workspace, approval, theme, cx));
        }
        if let Some(error) = &chat.error {
            footer = footer.child(
                div()
                    .id("side-chat-error")
                    .w_full()
                    .min_w_0()
                    .max_h(TextSize::Small.px(&theme) * 5.)
                    .overflow_y_scroll()
                    .occlude()
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                    .whitespace_normal()
                    .text_size(TextSize::Small.px(&theme))
                    .text_color(theme.error)
                    .child(error.clone()),
            );
        }

        let target = workspace.to_owned();
        let has_attachments = !chat.attachments.is_empty() || !chat.attached_files.is_empty();
        let tray = has_attachments.then(|| {
            let mut row = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(DynamicSpacing::Base04.px(&theme));
            let weak = cx.weak_entity();
            for (ix, att) in chat.attachments.iter().enumerate() {
                let target = target.clone();
                let weak = weak.clone();
                row = row.child(
                    FileChip::new(
                        ElementId::NamedInteger("side-chat-image-chip".into(), ix as u64),
                        icon(
                            "icons/image.svg",
                            IconSize::XSmall.px(&theme),
                            theme.text_muted,
                        ),
                        att.name.clone(),
                    )
                    .on_remove(
                        tr!("composer.remove_attachment"),
                        move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = weak.update(cx, |app, cx| {
                                if let Some(chat) = app.side_chats.sessions.get_mut(&target) {
                                    if ix < chat.attachments.len() {
                                        chat.attachments.remove(ix);
                                        cx.notify();
                                    }
                                }
                            });
                        },
                    )
                    .render(&theme),
                );
            }
            for (ix, file) in chat.attached_files.iter().enumerate() {
                let target = target.clone();
                let weak = weak.clone();
                row = row.child(
                    FileChip::new(
                        ElementId::NamedInteger("side-chat-file-chip".into(), ix as u64),
                        icon(
                            "icons/file.svg",
                            IconSize::XSmall.px(&theme),
                            theme.text_muted,
                        ),
                        file.name.clone(),
                    )
                    .on_remove(
                        tr!("composer.remove_attachment"),
                        move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = weak.update(cx, |app, cx| {
                                if let Some(chat) = app.side_chats.sessions.get_mut(&target) {
                                    if ix < chat.attached_files.len() {
                                        chat.attached_files.remove(ix);
                                        cx.notify();
                                    }
                                }
                            });
                        },
                    )
                    .render(&theme),
                );
            }
            row
        });

        // Mode & attachment chips (matching main composer_row).
        let attach_target = target.clone();
        let attach_btn = IconButton::new("side-chat-attach", "icons/plus.svg")
            .tip(tr!("composer.add"))
            .faded(&theme, move |el| {
                el.on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |app, _, window, cx| {
                        app.side_chat_attach_files(attach_target.clone(), window, cx);
                    }),
                )
            });

        let access_mode = chat.access_mode;
        let access_target = target.clone();
        let access_chip = {
            let chip = ChipButton::new("side-chat-access-chip", ChipStyle::Quiet)
                .open(chat.popup == SidePopup::Access)
                .label(access_mode.label())
                .caret(true);
            let chip = if let Some(tint) = access_mode.icon_tint(&theme) {
                chip.leading(icon(
                    access_mode.icon(),
                    ButtonSize::Default.icon_size().px(&theme),
                    tint,
                ))
            } else {
                chip.icon(access_mode.icon())
            };
            div()
                .flex()
                .flex_col()
                .items_start()
                .children(self.side_chat_access_popup(workspace, chat, cx))
                .child(chip.on_mouse_up(
                    &theme,
                    cx.listener(move |app, _, window, cx| {
                        if let Some(chat) = app.side_chats.sessions.get_mut(&access_target) {
                            chat.popup = if chat.popup == SidePopup::Access {
                                SidePopup::None
                            } else {
                                SidePopup::Access
                            };
                            window.focus(&chat.popup_focus);
                            cx.notify();
                        }
                    }),
                ))
        };

        let workflow_mode = chat.workflow_mode;
        let workflow_target = target.clone();
        let workflow_chip = {
            let chip = ChipButton::new("side-chat-workflow-chip", ChipStyle::Quiet)
                .icon(workflow_mode.icon())
                .label(workflow_mode.label())
                .open(chat.popup == SidePopup::Workflow);
            let chip = if workflow_mode.is_read_only() {
                chip.trailing(icon(
                    "icons/lock.svg",
                    IconSize::Indicator.px(&theme),
                    theme.text_muted,
                ))
            } else {
                chip
            };
            div()
                .flex()
                .flex_col()
                .items_start()
                .children(self.side_chat_workflow_popup(workspace, chat, cx))
                .child(chip.on_mouse_up(
                    &theme,
                    cx.listener(move |app, _, window, cx| {
                        if let Some(chat) = app.side_chats.sessions.get_mut(&workflow_target) {
                            chat.popup = if chat.popup == SidePopup::Workflow {
                                SidePopup::None
                            } else {
                                SidePopup::Workflow
                            };
                            window.focus(&chat.popup_focus);
                            cx.notify();
                        }
                    }),
                ))
        };

        let can_think = chat.can_choose_thinking(&self.available_models);
        let model_disabled = chat.busy || chat.loading || chat.client.is_none();
        let model_label = if chat.model_label.is_empty() {
            tr!("subagents_ui.use_session_model")
        } else {
            chat.model_label.clone()
        };
        let model_target = target.clone();
        let model_chip = div()
            .min_w_0()
            .flex()
            .flex_col()
            .items_start()
            .relative()
            .children(self.side_chat_model_popup(workspace, chat, cx))
            .child(
                ChipButton::new("side-chat-model-chip", ChipStyle::Quiet)
                    .caret(!can_think)
                    .size(ButtonSize::Medium)
                    .shrink()
                    .leading(icon_dyn(
                        provider_icon(&chat.model_provider),
                        ButtonSize::Medium.icon_size().px(&theme),
                        provider_mark_color(
                            &chat.model_provider,
                            &theme,
                            if model_disabled {
                                theme.text_disabled
                            } else {
                                theme.text_muted
                            },
                        ),
                    ))
                    .label(model_label.clone())
                    .label_max_w(px(150.))
                    .tip(model_label)
                    .disabled(model_disabled)
                    .open(!model_disabled && chat.popup == SidePopup::Model)
                    .on_mouse_up(
                        &theme,
                        cx.listener(move |app, _, window, cx| {
                            if let Some(chat) = app.side_chats.sessions.get_mut(&model_target) {
                                if chat.busy || chat.loading || chat.client.is_none() {
                                    return;
                                }
                                chat.popup = if chat.popup == SidePopup::Model {
                                    SidePopup::None
                                } else {
                                    chat.model_search.update(cx, |s, cx| s.clear(cx));
                                    window.focus(&chat.model_search.read(cx).focus_handle(cx));
                                    SidePopup::Model
                                };
                                cx.notify();
                            }
                        }),
                    ),
            );

        let thinking_target = target.clone();
        let thinking_chip = can_think.then(|| {
            div()
                .flex()
                .flex_col()
                .items_start()
                .children(self.side_chat_thinking_popup(workspace, chat, cx))
                .child(
                    ChipButton::new("side-chat-thinking-chip", ChipStyle::Quiet)
                        .size(ButtonSize::Medium)
                        .subdued()
                        .label(thinking_display(&chat.thinking_label))
                        .disabled(model_disabled)
                        .open(!model_disabled && chat.popup == SidePopup::Thinking)
                        .on_mouse_up(
                            &theme,
                            cx.listener(move |app, _, window, cx| {
                                if let Some(chat) = app.side_chats.sessions.get_mut(&thinking_target)
                                {
                                    if chat.busy || chat.loading || chat.client.is_none() {
                                        return;
                                    }
                                    chat.popup = if chat.popup == SidePopup::Thinking {
                                        SidePopup::None
                                    } else {
                                        window.focus(&chat.popup_focus);
                                        SidePopup::Thinking
                                    };
                                    cx.notify();
                                }
                            }),
                        ),
                )
        });

        // Send / Steer / Queue / Stop controls matching main send_controls.
        let has_payload = chat.has_payload(cx);
        let awaiting_approval = chat.approval.is_some();
        let mut send_row = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base04.px(&theme));
        if chat.loading {
            send_row = send_row.child(
                Button::new("side-chat-connecting", ButtonVariant::Secondary)
                    .size(ButtonSize::Medium)
                    .label(tr!("status.connecting"))
                    .disabled(true)
                    .render(&theme),
            );
        } else if chat.client.is_none() {
            let reconnect_target = target.clone();
            send_row = send_row.child(
                Button::new("side-chat-reconnect", ButtonVariant::Secondary)
                    .size(ButtonSize::Medium)
                    .label(tr!("view.reconnect"))
                    .disabled(self.account_switching)
                    .on_click(
                        &theme,
                        cx.listener(move |app, _, _, cx| {
                            app.connect_side_chat(reconnect_target.clone(), cx);
                        }),
                    ),
            );
        } else if chat.busy {
            if has_payload && !awaiting_approval {
                let steer_target = target.clone();
                let queue_target = target.clone();
                send_row = send_row
                    .child(
                        Button::new("side-chat-steer", ButtonVariant::Secondary)
                            .size(ButtonSize::Medium)
                            .icon("icons/arrow-up-right.svg")
                            .label(tr!("composer.steer"))
                            .on_click(
                                &theme,
                                cx.listener(move |app, _, _, cx| {
                                    if let Some(chat) =
                                        app.side_chats.sessions.get_mut(&steer_target)
                                    {
                                        chat.submit_as(Some(SendMode::Steer), cx);
                                    }
                                }),
                            ),
                    )
                    .child(
                        Button::new("side-chat-queue", ButtonVariant::Primary)
                            .size(ButtonSize::Medium)
                            .icon("icons/arrow-up.svg")
                            .label(tr!("composer.queue"))
                            .focus(&chat.send_focus)
                            .on_click(
                                &theme,
                                cx.listener(move |app, _, _, cx| {
                                    if let Some(chat) =
                                        app.side_chats.sessions.get_mut(&queue_target)
                                    {
                                        chat.submit_as(Some(SendMode::FollowUp), cx);
                                    }
                                }),
                            ),
                    );
            }
            let stop_target = target.clone();
            send_row = send_row.child(
                IconButton::new("side-chat-stop", "icons/stop.svg")
                    .size(ButtonSize::Medium)
                    .variant(IconButtonVariant::Glass)
                    .tip(tr!("shortcut.stop"))
                    .disabled(chat.stopping)
                    .on_click(
                        &theme,
                        cx.listener(move |app, _, _, cx| {
                            if let Some(chat) = app.side_chats.sessions.get_mut(&stop_target) {
                                chat.stop(cx);
                            }
                        }),
                    ),
            );
        } else {
            let send_target = target.clone();
            send_row = send_row.child(
                Button::new("side-chat-send", ButtonVariant::Primary)
                    .size(ButtonSize::Medium)
                    .icon("icons/send.svg")
                    .label(tr!("composer.send"))
                    .focus(&chat.send_focus)
                    .disabled(!has_payload || awaiting_approval)
                    .on_click(
                        &theme,
                        cx.listener(move |app, _, _, cx| {
                            if let Some(chat) = app.side_chats.sessions.get_mut(&send_target) {
                                chat.submit_as(None, cx);
                            }
                        }),
                    ),
            );
        }

        let default_running_mode = theme.ui.composer_send_mode;
        let submit_target = target.clone();
        let abort_target = target.clone();
        let modes_row = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(DynamicSpacing::Base04.px(&theme))
            .child(attach_btn)
            .child(access_chip)
            .child(workflow_chip);
        let bottom_row = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(DynamicSpacing::Base06.px(&theme))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(DynamicSpacing::Base02.px(&theme))
                    .child(model_chip)
                    .children(thinking_chip),
            )
            .child(send_row);

        footer.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(gap)
                .p(gap)
                .rounded(input::composer_radius(&theme))
                .bg(theme.surface_elevated)
                .border_1()
                .border_color(theme.hairline())
                .on_action(cx.listener(move |app, _: &crate::Submit, _, cx| {
                    if let Some(chat) = app.side_chats.sessions.get_mut(&submit_target) {
                        let lane = chat.busy.then_some(default_running_mode);
                        chat.submit_as(lane, cx);
                    }
                }))
                .on_action(cx.listener(move |app, _: &crate::AbortRun, _, cx| {
                    if let Some(chat) = app.side_chats.sessions.get_mut(&abort_target) {
                        chat.stop(cx);
                    }
                }))
                .children(tray)
                .child(chat.input.clone())
                .child(modes_row)
                .child(bottom_row),
        )
    }
}
