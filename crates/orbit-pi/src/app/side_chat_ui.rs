//! A separate local Pi conversation in the right dock. A workspace owns its
//! draft, transcript, process, and approval requests. The main session never
//! drains this client's events or sends replies on its behalf.

use super::*;
use crate::right_dock::DockTab;
use crate::theme::tokens::{input, ButtonSize, DynamicSpacing, TextSize};
use crate::ui::button::{Button, ButtonVariant};

pub(super) struct SideChats {
    launch_focus: FocusHandle,
    sessions: HashMap<PathBuf, SideChat>,
}

impl SideChats {
    pub(super) fn new(cx: &mut Context<OrbitApp>) -> Self {
        Self {
            launch_focus: cx.focus_handle().tab_stop(true),
            sessions: HashMap::new(),
        }
    }
}

struct SideChat {
    input: Entity<ComposerInput>,
    send_focus: FocusHandle,
    transcript: Transcript,
    client: Option<PiClient>,
    loading: bool,
    busy: bool,
    stopping: bool,
    error: Option<String>,
    approval: Option<SideApproval>,
}

struct SideApproval {
    request: ApprovalRequest,
    focus: Vec<FocusHandle>,
}

impl SideChat {
    fn new(cx: &mut Context<OrbitApp>) -> Self {
        Self {
            input: cx.new(|cx| {
                ComposerInput::new(cx)
                    .with_element_id("side-chat-composer")
                    .with_placeholder_key("composer.placeholder")
                    .with_max_lines(5)
            }),
            send_focus: cx.focus_handle().tab_stop(true),
            transcript: Transcript::new(),
            client: None,
            loading: false,
            busy: false,
            stopping: false,
            error: None,
            approval: None,
        }
    }

    fn submit(&mut self, cx: &mut Context<OrbitApp>) {
        if self.loading || self.busy {
            return;
        }
        let Some(client) = &self.client else { return };
        let draft = self.input.read(cx).text();
        let message = draft.trim();
        if message.is_empty() {
            return;
        }
        match client.send(CommandBody::Prompt {
            message: message.to_owned(),
            images: None,
            streaming_behavior: None,
        }) {
            Ok(_) => {
                self.busy = true;
                self.error = None;
                self.input.update(cx, |input, cx| input.set_text("", cx));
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
            Event::Response { command, success, data, error, .. } => match command.as_str() {
                "get_messages" => {
                    self.loading = false;
                    if let Some(data) = data.as_ref().filter(|_| *success) {
                        self.transcript.load_from(data);
                    } else {
                        self.error = Some(error.clone().unwrap_or_else(|| tr!("runtime.unspecified_error")));
                    }
                    true
                }
                "prompt" if !success => {
                    self.busy = false;
                    self.stopping = false;
                    self.error = Some(error.clone().unwrap_or_else(|| tr!("runtime.unspecified_error")));
                    true
                }
                "prompt" if data.as_ref().and_then(|d| d.get("disposition")).and_then(Value::as_str) == Some("handled") => {
                    self.busy = false;
                    self.stopping = false;
                    true
                }
                "abort" if !success => {
                    self.stopping = false;
                    self.error = Some(error.clone().unwrap_or_else(|| tr!("runtime.unspecified_error")));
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
                        if self.approval.as_ref().is_some_and(|a| a.request.matches_title(title)) {
                            self.approval = None;
                            return true;
                        }
                    }
                }
                if !self.stopping && self.approval.is_none() {
                    if let Some(request) = ApprovalRequest::from_event(id.clone(), method, value) {
                        let focus = request.options.iter().map(|_| cx.focus_handle().tab_stop(true)).collect();
                        self.approval = Some(SideApproval { request, focus });
                        return true;
                    }
                }
                // Never let an unsupported extension dialog block this child,
                // and never pass it to the main session's modal or approval.
                if matches!(method.as_str(), "select" | "confirm" | "input" | "editor" | "custom") {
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
        self.current_workspace.as_ref().is_some_and(|workspace| self.side_chats.sessions.contains_key(workspace))
    }

    pub(super) fn side_chat_control(&self, theme: Theme, pane_visible: bool, cx: &Context<Self>) -> AnyElement {
        let visible = pane_visible && self.side_chat_selected();
        let available = self.remote.is_none() && self.current_workspace.is_some()
            && !self.settings_open && !self.usage_open && !self.approval_history_open
            && self.dependencies_ready();
        let pending = self.current_workspace.as_ref()
            .and_then(|workspace| self.side_chats.sessions.get(workspace))
            .is_some_and(|chat| chat.approval.is_some());
        Button::new("header-side-chat", if visible { ButtonVariant::Secondary } else { ButtonVariant::Ghost })
            .size(ButtonSize::Medium)
            .icon("icons/chat.svg")
            .label(tr!("side_chat.title"))
            .focus(&self.side_chats.launch_focus)
            .disabled(!available)
            .tip(if pending { tr!("approval.permission_needed") } else { tr!("side_chat.title") })
            .on_click(&theme, cx.listener(|app, _, window, cx| {
                if app.side_chat_selected() && app.sidepane.read(cx).is_open() {
                    app.sidepane.update(cx, |pane, cx| pane.close(cx));
                    app.input.read(cx).focus(window);
                    cx.notify();
                } else {
                    app.open_side_chat(window, cx);
                }
            }))
            .into_any_element()
    }

    pub(super) fn open_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.current_workspace.clone().filter(|_| self.remote.is_none()) else { return };
        self.close_git_for_review(cx);
        self.session_details_open = false;
        self.transcript.dock_tabs_mut().activate(DockTab::SideChat);
        self.sidepane.update(cx, |pane, cx| pane.show_review(cx));
        let chat = self.side_chats.sessions.entry(workspace.clone()).or_insert_with(|| SideChat::new(cx));
        chat.input.read(cx).focus(window);
        self.connect_side_chat(workspace, cx);
        cx.notify();
    }

    fn connect_side_chat(&mut self, workspace: PathBuf, cx: &mut Context<Self>) {
        let Some(chat) = self.side_chats.sessions.get_mut(&workspace) else { return };
        if chat.loading || chat.client.is_some() {
            return;
        }
        if self.account_switching {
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
            let result = cx.background_executor().spawn(async move {
                let client = extensions.spawn_side_chat(&cwd, &store, &env, &routes, trusted)?;
                client.send(CommandBody::GetMessages)?;
                Ok::<_, anyhow::Error>(client)
            }).await;
            app.update(cx, |app, cx| {
                let Some(chat) = app.side_chats.sessions.get_mut(&workspace) else { return };
                match result {
                    Ok(client) => chat.client = Some(client),
                    Err(error) => {
                        chat.loading = false;
                        chat.error = Some(tr!("runtime.pi_spawn_failed", error = error.to_string()));
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    pub(super) fn tick_side_chats(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for chat in self.side_chats.sessions.values_mut() {
            let Some(client) = &chat.client else { continue };
            for event in client.drain_events() {
                changed |= chat.apply(&event, cx);
                if matches!(event, Event::ProcessExited) {
                    // Killing/reaping a process must not block the heartbeat.
                    let client = chat.client.take();
                    cx.background_spawn(async move { drop(client) }).detach();
                    break;
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    pub(super) fn render_side_chat(&self, theme: Theme, viewport_height: Pixels, cx: &Context<Self>) -> AnyElement {
        let width = self.sidepane.read(cx).width();
        let mut body = div().flex().flex_col().flex_1().min_h_0().w_full()
            .children(self.dock_tab_strip(&cx.entity(), theme, cx));
        if let Some((workspace, chat)) = self.current_workspace.as_ref().and_then(|workspace| {
            self.side_chats.sessions.get(workspace).map(|chat| (workspace, chat))
        }) {
            let transcript = crate::transcript_view::with_file_link_handler(
                self.file_link_handler(Some(workspace.clone()), cx),
                || chat.transcript.render(None, viewport_height, width, self.agent_calls,
                    None, Some(self.image_opener(cx)), None, None, None, None, None, None, cx),
            );
            body = body.child(div().relative().flex_1().min_h_0().w_full().child(transcript))
                .child(self.side_chat_footer(workspace, chat, theme, cx));
        } else {
            body = body.child(Button::new("open-side-chat", ButtonVariant::Secondary)
                .label(tr!("side_chat.title"))
                .on_click(&theme, cx.listener(|app, _, window, cx| app.open_side_chat(window, cx))));
        }
        crate::sidepane::dock_shell("right-dock-side-chat", width, theme, body.into_any_element()).into_any_element()
    }

    fn side_chat_footer(&self, workspace: &Path, chat: &SideChat, theme: Theme, cx: &Context<Self>) -> impl IntoElement {
        let gap = DynamicSpacing::Base08.px(&theme);
        let mut footer = div().flex().flex_col().gap(gap).p(gap).min_w_0().flex_none();
        if let Some(approval) = &chat.approval {
            let request = &approval.request;
            let heading = if request.tool.trim().is_empty() {
                tr!("approval.permission_needed")
            } else {
                tr!("approval.allow_tool", tool = request.tool)
            };
            let mut choices = div().flex().flex_wrap().gap(gap);
            for (choice, (option, focus)) in request.options.iter().zip(&approval.focus).enumerate() {
                let target = workspace.to_owned();
                let id = request.id.clone();
                let variant = if option.eq_ignore_ascii_case("deny") { ButtonVariant::Danger } else { ButtonVariant::Secondary };
                choices = choices.child(Button::keyed(ElementId::NamedInteger("side-chat-approval".into(), choice as u64), variant)
                    .label(option.clone()).focus(focus).size(ButtonSize::Default)
                    .on_click(&theme, cx.listener(move |app, _, window, cx| {
                        if let Some(chat) = app.side_chats.sessions.get_mut(&target) {
                            if chat.respond(&id, choice, cx) {
                                chat.input.read(cx).focus(window);
                            }
                        }
                    })));
            }
            footer = footer.child(div().flex().flex_col().gap(gap).text_size(TextSize::Small.px(&theme))
                .child(div().font_weight(FontWeight::MEDIUM).child(heading))
                .child(div().id("side-chat-approval-detail").max_h(TextSize::Small.px(&theme) * 6.)
                    .overflow_y_scroll().whitespace_normal().text_color(theme.text_secondary)
                    .child(request.detail.clone())
                    .children(request.reason.as_ref().map(|reason| div().child(reason.label()))))
                .child(choices));
        }
        if let Some(error) = &chat.error {
            footer = footer.child(div().id("side-chat-error").max_h(TextSize::Small.px(&theme) * 6.)
                .overflow_y_scroll().text_size(TextSize::Small.px(&theme)).text_color(theme.error).child(error.clone()));
        }
        let target = workspace.to_owned();
        let (action, unavailable) = if chat.loading {
            (tr!("status.connecting"), true)
        } else if chat.client.is_none() {
            (tr!("view.reconnect"), self.account_switching)
        } else if chat.stopping {
            (tr!("runtime.stopping_pi"), true)
        } else if chat.busy {
            (tr!("shortcut.stop"), false)
        } else {
            (tr!("composer.send"), chat.input.read(cx).text().trim().is_empty())
        };
        let submit_target = target.clone();
        let abort_target = target.clone();
        footer.child(div().flex().flex_col().gap(gap).p(gap)
            .rounded(input::composer_radius(&theme)).border_1().border_color(theme.hairline())
            .on_action(cx.listener(move |app, _: &crate::Submit, _, cx| {
                if let Some(chat) = app.side_chats.sessions.get_mut(&submit_target) { chat.submit(cx); }
            }))
            .on_action(cx.listener(move |app, _: &crate::AbortRun, _, cx| {
                if let Some(chat) = app.side_chats.sessions.get_mut(&abort_target) { chat.stop(cx); }
            }))
            .child(chat.input.clone())
            .child(div().flex().justify_end().child(Button::new("side-chat-send", ButtonVariant::Primary)
                .label(action).focus(&chat.send_focus).disabled(unavailable)
                .on_click(&theme, cx.listener(move |app, _, _, cx| {
                    let Some(chat) = app.side_chats.sessions.get_mut(&target) else { return };
                    if chat.client.is_none() {
                        app.connect_side_chat(target.clone(), cx);
                    } else if chat.busy {
                        chat.stop(cx);
                    } else {
                        chat.submit(cx);
                    }
                })))))
    }
}
