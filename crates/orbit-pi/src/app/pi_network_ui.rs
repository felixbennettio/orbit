//! Settings → Runtime: edit Pi's user-level provider network defaults.

use super::*;
use crate::pi_network::{self, Fields, FIELD_COUNT};
use crate::theme::tokens::{ButtonSize, DynamicSpacing};
use crate::ui::button::{Button, ButtonVariant};
use crate::ui::field::TextField;

pub(super) enum EditorState {
    Closed,
    Loading,
    Editing {
        initial: Fields,
        inputs: [Entity<ComposerInput>; FIELD_COUNT],
        saving: bool,
    },
}

fn field_labels() -> Fields {
    [
        tr!("runtime.network_transport"),
        tr!("runtime.network_http_idle"),
        tr!("runtime.network_ws_connect"),
        tr!("runtime.network_retry_attempts"),
        tr!("runtime.network_retry_base_delay"),
        tr!("runtime.network_retry_max_delay"),
    ]
}

impl OrbitApp {
    pub(super) fn pi_network_section(&self, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let title = tr!("runtime.network");
        if self.remote.is_some() {
            return self.settings_section_desc(
                theme,
                &title,
                Some(&tr!("runtime.network_remote")),
                vec![],
            );
        }

        let mut rows = Vec::new();
        match &self.pi_network_editor {
            EditorState::Closed | EditorState::Loading => {
                let loading = matches!(self.pi_network_editor, EditorState::Loading);
                let configure = Button::new("pi-network-configure", ButtonVariant::Secondary)
                    .size(ButtonSize::Medium)
                    .label(if loading {
                        tr!("explorer.loading")
                    } else {
                        tr!("settings.configure")
                    })
                    .focus(&self.pi_network_action_focus)
                    .disabled(loading)
                    .on_click(&theme, cx.listener(|app, _, _, cx| app.open_pi_network(cx)));
                rows.push(self.setting_row(
                    theme,
                    &tr!("runtime.network_defaults"),
                    None,
                    None,
                    Some(configure.into_any_element()),
                ));
            }
            EditorState::Editing { inputs, saving, .. } => {
                let labels = field_labels();
                let descriptions = [
                    tr!("runtime.network_transport_hint"),
                    tr!("runtime.network_http_hint"),
                    tr!("runtime.network_ws_hint"),
                    tr!("runtime.network_retry_attempts_hint"),
                    tr!("runtime.network_retry_base_delay_hint"),
                    tr!("runtime.network_retry_max_delay_hint"),
                ];
                for ((input, label), description) in inputs.iter().zip(labels).zip(descriptions) {
                    rows.push(
                        self.setting_row(
                            theme,
                            &label,
                            Some(&description),
                            None,
                            Some(
                                div()
                                    .w(DynamicSpacing::Base48.px(&theme) * 4.)
                                    .child(
                                        TextField::new(input.clone(), theme.background)
                                            .render(&theme),
                                    )
                                    .into_any_element(),
                            ),
                        ),
                    );
                }
                let save = Button::new("pi-network-save", ButtonVariant::Primary)
                    .size(ButtonSize::Medium)
                    .label(if *saving {
                        tr!("explorer.saving")
                    } else {
                        tr!("settings.save_changes")
                    })
                    .focus(&self.pi_network_action_focus)
                    .disabled(*saving)
                    .on_click(&theme, cx.listener(|app, _, _, cx| app.save_pi_network(cx)));
                let cancel = Button::new("pi-network-cancel", ButtonVariant::Secondary)
                    .size(ButtonSize::Medium)
                    .label(tr!("settings.cancel"))
                    .focus(&self.pi_network_cancel_focus)
                    .disabled(*saving)
                    .on_click(
                        &theme,
                        cx.listener(|app, _, window, cx| {
                            app.pi_network_editor = EditorState::Closed;
                            window.focus(&app.pi_network_action_focus);
                            cx.notify();
                        }),
                    );
                rows.push(
                    self.setting_row(
                        theme,
                        &tr!("runtime.network_input_hint"),
                        None,
                        None,
                        Some(
                            div()
                                .flex()
                                .gap(DynamicSpacing::Base08.px(&theme))
                                .child(cancel)
                                .child(save)
                                .into_any_element(),
                        ),
                    ),
                );
            }
        }
        self.settings_section_desc(theme, &title, Some(&tr!("runtime.network_scope")), rows)
    }

    fn open_pi_network(&mut self, cx: &mut Context<Self>) {
        if self.remote.is_some() || !matches!(self.pi_network_editor, EditorState::Closed) {
            return;
        }
        self.pi_network_editor = EditorState::Loading;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { pi_network::load(&pi_network::path()) })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.pi_network_editor = match result {
                    Ok(initial) => {
                        let ids = [
                            "pi-network-transport",
                            "pi-network-http-idle",
                            "pi-network-ws-connect",
                            "pi-network-retry-attempts",
                            "pi-network-retry-base-delay",
                            "pi-network-retry-max-delay",
                        ];
                        let placeholders = [
                            "runtime.network_default_transport",
                            "runtime.network_default_http",
                            "runtime.network_default_ws",
                            "runtime.network_default_retry_attempts",
                            "runtime.network_default_retry_base_delay",
                            "runtime.network_default_retry_max_delay",
                        ];
                        let inputs = std::array::from_fn(|index| {
                            let input = cx.new(|cx| {
                                ComposerInput::new(cx)
                                    .with_element_id(ids[index])
                                    .with_key_context("Composer Picker")
                                    .with_max_lines(1)
                                    .with_wrap(false)
                                    .with_placeholder_key(placeholders[index])
                                    .with_text(initial[index].clone())
                            });
                            input.read(cx).focus_handle(cx).tab_stop(true);
                            input
                        });
                        EditorState::Editing {
                            initial,
                            inputs,
                            saving: false,
                        }
                    }
                    Err(error) => {
                        app.toast_error(tr!("runtime.network_read_failed", error = error));
                        EditorState::Closed
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn save_pi_network(&mut self, cx: &mut Context<Self>) {
        if self.remote.is_some() {
            return;
        }
        let EditorState::Editing {
            initial,
            inputs,
            saving,
        } = &mut self.pi_network_editor
        else {
            return;
        };
        if *saving {
            return;
        }
        let after = std::array::from_fn(|index| inputs[index].read(cx).text());
        if initial == &after {
            self.pi_network_editor = EditorState::Closed;
            cx.notify();
            return;
        }
        if let Err(index) = pi_network::validate(initial, &after) {
            let field = &field_labels()[index];
            self.toast_error(if pi_network::is_retry_field(index) {
                tr!("runtime.network_invalid_retry_field", field = field)
            } else {
                tr!("runtime.network_invalid_field", field = field)
            });
            cx.notify();
            return;
        }
        let initial = initial.clone();
        *saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { pi_network::save(&pi_network::path(), &initial, &after) })
                .await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(()) => {
                        app.pi_network_editor = EditorState::Closed;
                        app.toast_success(tr!("runtime.network_saved"));
                    }
                    Err(error) => {
                        if let EditorState::Editing { saving, .. } = &mut app.pi_network_editor {
                            *saving = false;
                        }
                        app.toast_error(tr!("runtime.network_write_failed", error = error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
