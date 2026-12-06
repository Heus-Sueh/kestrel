//! Passive multi-provider configuration view supporting local Lemonade Server and arbitrary
//! OpenAI-compatible endpoints with zero-disk API key UX and non-loopback plain-HTTP guards.

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Layout, Margin, RichText, Role, Stroke, TextEdit,
    Ui, WidgetInfo,
};
use kestrel_core::domain::{
    ModelId, ModelLoadState, ProviderId, ProviderKind, SecretRef, is_non_loopback_plain_http,
};
use kestrel_core::events::AppCommand;

use crate::app::UiLaunchInfo;
use crate::state::{
    DEFAULT_LEMONADE_PROVIDER_ID, ProviderHealthState, ProviderPreset, ProviderSecretMode,
    ProviderUiState, UiViewState,
};
use crate::theme::ThemeTokens;

fn standard_card_frame(tokens: &ThemeTokens) -> Frame {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
}

fn clear_password_text_edit_undoer(ui: &Ui, id: egui::Id) {
    if let Some(mut text_state) = TextEdit::load_state(ui.ctx(), id) {
        text_state.clear_undoer();
        text_state.store(ui.ctx(), id);
    }
}

fn draw_focus_ring(ui: &Ui, rect: egui::Rect, radius: u8, tokens: &ThemeTokens) {
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(2.0, tokens.focus_ring),
        egui::StrokeKind::Outside,
    );
}

/// Renders the multi-provider `Providers` workspace view (Approach 1: top selector strip +
/// active provider editor card + `+ Add Provider` flow).
pub fn render_providers_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let dark_mode = ui.visuals().dark_mode;
    let is_adding_new = state.new_provider_draft.is_some();

    ui.horizontal_wrapped(|ui| {
        ui.heading(RichText::new("Providers").color(tokens.text_primary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let add_btn = ui
                .add_enabled(
                    !is_adding_new,
                    Button::new(
                        RichText::new("+ Add Provider")
                            .strong()
                            .color(tokens.accent_text),
                    )
                    .fill(tokens.accent_primary)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(8)),
                )
                .on_disabled_hover_text("Finish or cancel the current new provider form first");
            if add_btn.has_focus() {
                draw_focus_ring(ui, add_btn.rect, 8, tokens);
            }
            add_btn
                .widget_info(|| WidgetInfo::labeled(Role::Button, !is_adding_new, "Add Provider"));
            if add_btn.clicked() {
                state.begin_add_provider(ProviderPreset::Custom);
            }
        });
    });
    ui.add_space(4.0);
    ui.label(
        RichText::new(
            "Configure local Lemonade Server and remote OpenAI-compatible endpoints with zero-disk credentials.",
        )
        .color(tokens.text_secondary),
    );
    ui.add_space(14.0);

    // Top provider selector strip (Lemonade first, then custom OpenAI-compatible providers).
    if !state.providers.is_empty() {
        let mut pills: Vec<(ProviderId, String, ProviderKind, bool, bool, Color32)> = state
            .providers
            .values()
            .map(|p| {
                (
                    p.config.id.clone(),
                    p.config.display_name.clone(),
                    p.config.kind,
                    p.config.enabled,
                    p.is_insecure_http_active(),
                    provider_status_color(p, tokens),
                )
            })
            .collect();
        pills.sort_by_key(|(id, _, kind, _, _, _)| {
            (
                *kind != ProviderKind::Lemonade,
                id.as_str() != DEFAULT_LEMONADE_PROVIDER_ID,
                id.as_str().to_owned(),
            )
        });

        let current_id = state.active_provider_id_or_default();
        ui.horizontal_wrapped(|ui| {
            for (pid, name, _kind, enabled, insecure_http, dot_color) in pills {
                let selected = !is_adding_new && pid == current_id;
                let mut label = name.clone();
                if !enabled {
                    label.push_str(" · Disabled");
                }
                if insecure_http {
                    label.push_str(" · Insecure HTTP");
                }
                let text_color = if insecure_http {
                    tokens.status_warn
                } else if selected {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                };
                let fill = if selected {
                    ThemeTokens::surface_selected(dark_mode)
                } else {
                    Color32::TRANSPARENT
                };
                let stroke_color = if insecure_http {
                    tokens.status_warn
                } else if selected {
                    tokens.border_control
                } else {
                    tokens.border_subtle
                };

                let dot = egui::Atom::paint(egui::Vec2::splat(8.0), move |ui, args| {
                    ui.painter()
                        .circle_filled(args.rect.center(), 3.5, dot_color);
                });
                let pill_text = if selected {
                    RichText::new(&label).strong().color(text_color)
                } else {
                    RichText::new(&label).color(text_color)
                };
                let resp = ui.add(
                    Button::new((dot, pill_text))
                        .fill(fill)
                        .stroke(Stroke::new(1.0, stroke_color))
                        .corner_radius(CornerRadius::same(8)),
                );
                if resp.has_focus() {
                    draw_focus_ring(ui, resp.rect, 8, tokens);
                }
                resp.widget_info(|| {
                    WidgetInfo::selected(
                        Role::Tab,
                        true,
                        selected,
                        format!("Select provider {label}"),
                    )
                });
                if resp.clicked() {
                    state.cancel_add_provider();
                    state.active_provider_id = Some(pid);
                }
            }
        });
        ui.add_space(10.0);
    }

    if state.new_provider_draft.is_some() {
        render_new_provider_card(ui, state, tokens, on_command);
        return;
    }

    let (
        provider_id,
        provider_kind,
        provider_title,
        provider_enabled,
        badge_text,
        badge_color,
        unreachable_hint,
        non_unreachable_error,
        model_rows,
        is_builtin_lemonade,
    ) = if let Some(provider) = state.active_provider() {
        let non_unreachable_err = match &provider.health {
            ProviderHealthState::Error {
                message,
                unreachable_hint: None,
            } => Some(message.clone()),
            _ => None,
        };
        let rows = collect_provider_model_rows(provider);
        let is_builtin = provider.config.id.as_str() == DEFAULT_LEMONADE_PROVIDER_ID
            || provider.config.kind == ProviderKind::Lemonade;
        (
            provider.config.id.clone(),
            provider.config.kind,
            provider.config.display_name.clone(),
            provider.config.enabled,
            provider.status_badge_text(),
            provider_status_color(provider, tokens),
            provider.unreachable_hint().map(str::to_owned),
            non_unreachable_err,
            rows,
            is_builtin,
        )
    } else {
        (
            state.active_provider_id_or_default(),
            ProviderKind::Lemonade,
            "Lemonade (Local)".to_owned(),
            true,
            "Not probed yet".to_owned(),
            tokens.text_secondary,
            None,
            None,
            Vec::new(),
            true,
        )
    };

    let mut request_delete = false;

    standard_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.push_id(provider_id.as_str(), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(&provider_title)
                        .strong()
                        .color(tokens.text_primary),
                );
                let (dot_rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 4.5, badge_color);
                ui.label(RichText::new(&badge_text).strong().color(badge_color));

                if let Some(provider) = state.active_provider()
                    && provider.is_insecure_http_active()
                {
                    let warn_lbl = ui.label(
                        RichText::new("Insecure HTTP")
                            .small()
                            .strong()
                            .color(tokens.status_warn),
                    );
                    warn_lbl
                        .widget_info(|| WidgetInfo::labeled(Role::Label, true, "Insecure HTTP"));
                }

                if let Some(provider) = state.active_provider_mut() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let cb = ui.checkbox(&mut provider.draft_enabled, "Enabled");
                        cb.widget_info(|| {
                            WidgetInfo::selected(
                                Role::CheckBox,
                                true,
                                provider.draft_enabled,
                                "Provider enabled",
                            )
                        });
                    });
                }
            });

            if let Some(provider) = state.active_provider_mut() {
                render_provider_form_fields(ui, provider, tokens);
            } else {
                render_unconfigured_lemonade_fields(ui, state, tokens);
            }

            if let Some(err) = non_unreachable_error.as_deref() {
                ui.add_space(6.0);
                ui.label(RichText::new(err).color(tokens.status_error));
            }

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                let save_btn = ui.add(
                    Button::new(RichText::new("Save & Test").color(tokens.accent_text))
                        .fill(tokens.accent_primary)
                        .corner_radius(CornerRadius::same(8)),
                );
                if save_btn.has_focus() {
                    draw_focus_ring(ui, save_btn.rect, 8, tokens);
                }
                save_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save & Test"));
                if save_btn.clicked()
                    && let Some(cmd) = state.save_active_provider_config()
                {
                    on_command(cmd);
                }

                let refresh_btn = ui
                    .add_enabled(provider_enabled, Button::new("Refresh"))
                    .on_disabled_hover_text("Enable this provider before refreshing models");
                refresh_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        provider_enabled,
                        "Refresh provider and models",
                    )
                });
                if refresh_btn.clicked() {
                    for cmd in state.refresh_active_provider() {
                        on_command(cmd);
                    }
                }

                if !is_builtin_lemonade {
                    let del_btn = ui.add(
                        Button::new(RichText::new("Delete Provider").color(tokens.status_error))
                            .frame(false),
                    );
                    if del_btn.has_focus() {
                        draw_focus_ring(ui, del_btn.rect, 6, tokens);
                    }
                    del_btn
                        .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Delete Provider"));
                    if del_btn.clicked() {
                        request_delete = true;
                    }
                }
            });
        });
    });

    if request_delete {
        state.request_delete_provider(provider_id.clone(), provider_title);
    }

    if let Some(hint) = unreachable_hint {
        ui.add_space(12.0);
        if provider_kind == ProviderKind::Lemonade {
            render_offline_guidance_card(ui, state, info, tokens, &hint, on_command);
        } else {
            render_remote_unreachable_card(ui, state, tokens, &hint, on_command);
        }
    }

    ui.add_space(12.0);
    if provider_kind == ProviderKind::Lemonade {
        render_lemonade_installed_models_card(
            ui,
            state,
            tokens,
            &provider_id,
            &model_rows,
            on_command,
        );
    } else {
        render_remote_models_summary_card(ui, state, tokens, &provider_id, &model_rows, on_command);
    }
}

fn render_new_provider_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut chosen_preset: Option<ProviderPreset> = None;
    let mut trigger_save = false;
    let mut trigger_cancel = false;

    let draft_scope_id = state
        .new_provider_draft
        .as_ref()
        .map(|d| d.config.id.as_str().to_owned())
        .unwrap_or_else(|| "kestrel_new_provider_draft".to_owned());

    standard_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.push_id(
            ("kestrel_new_provider_draft", draft_scope_id.as_str()),
            |ui| {
                ui.label(
                    RichText::new("New OpenAI-Compatible Provider")
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add_space(4.0);
                ui.label(
                RichText::new(
                    "Quick presets prefill endpoint fields only — you can edit any value below.",
                )
                .small()
                .color(tokens.text_secondary),
            );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    for (preset, label) in [
                        (ProviderPreset::Custom, "Custom"),
                        (ProviderPreset::OpenAi, "OpenAI"),
                        (ProviderPreset::OpenRouter, "OpenRouter"),
                        (ProviderPreset::Groq, "Groq"),
                        (ProviderPreset::OllamaLocal, "Ollama Local"),
                    ] {
                        let btn = ui.small_button(label);
                        btn.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, format!("Preset {label}"))
                        });
                        if btn.clicked() {
                            chosen_preset = Some(preset);
                        }
                    }
                });

                if let Some(draft) = state.new_provider_draft.as_mut() {
                    render_provider_form_fields(ui, draft, tokens);
                }

                ui.add_space(12.0);
                ui.horizontal_wrapped(|ui| {
                    let save_btn = ui.add(
                        Button::new(RichText::new("Save & Test").color(tokens.accent_text))
                            .fill(tokens.accent_primary)
                            .corner_radius(CornerRadius::same(8)),
                    );
                    if save_btn.has_focus() {
                        draw_focus_ring(ui, save_btn.rect, 8, tokens);
                    }
                    save_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save & Test"));
                    if save_btn.clicked() {
                        trigger_save = true;
                    }

                    let cancel_btn = ui.button("Cancel");
                    cancel_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Cancel adding provider")
                    });
                    if cancel_btn.clicked() {
                        trigger_cancel = true;
                    }
                });
            },
        );
    });

    if let Some(preset) = chosen_preset {
        state.apply_new_provider_preset(preset);
    }
    if trigger_save && let Some(cmd) = state.save_active_provider_config() {
        on_command(cmd);
    }
    if trigger_cancel {
        state.cancel_add_provider();
    }
}

fn render_unconfigured_lemonade_fields(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    ui.add_space(10.0);
    ui.label(
        RichText::new("Base URL")
            .small()
            .color(tokens.text_secondary),
    );
    let base_url_resp = ui.add(
        TextEdit::singleline(&mut state.unconfigured_base_url)
            .id_salt("provider_base_url")
            .desired_width(f32::INFINITY)
            .hint_text("http://127.0.0.1:13305"),
    );
    base_url_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Provider Base URL"));
    if base_url_resp.changed() {
        state.unconfigured_validation_error = None;
    }

    ui.add_space(8.0);
    ui.label(
        RichText::new("API Prefix")
            .small()
            .color(tokens.text_secondary),
    );
    let prefix_resp = ui.add(
        TextEdit::singleline(&mut state.unconfigured_api_prefix)
            .id_salt("provider_api_prefix")
            .desired_width(f32::INFINITY)
            .hint_text("/v1"),
    );
    prefix_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Provider API Prefix"));
    if prefix_resp.changed() {
        state.unconfigured_validation_error = None;
    }

    if let Some(err) = state.unconfigured_validation_error.as_deref() {
        ui.add_space(6.0);
        ui.label(RichText::new(err).color(tokens.status_error));
    }
}

fn render_provider_form_fields(ui: &mut Ui, provider: &mut ProviderUiState, tokens: &ThemeTokens) {
    let is_openai = provider.config.kind == ProviderKind::OpenAiCompatible;

    if is_openai {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Display Name")
                    .small()
                    .color(tokens.text_secondary),
            );
            let name_resp = ui.add(
                TextEdit::singleline(&mut provider.draft_display_name)
                    .id_salt("provider_display_name")
                    .desired_width(220.0)
                    .hint_text("e.g. OpenAI, OpenRouter"),
            );
            name_resp.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Provider Display Name")
            });
            if name_resp.changed() {
                provider.validation_error = None;
            }

            ui.add_space(8.0);
            ui.label(
                RichText::new("Timeout (s)")
                    .small()
                    .color(tokens.text_secondary),
            );
            let timeout_resp = ui.add(
                TextEdit::singleline(&mut provider.draft_timeout_secs)
                    .id_salt("provider_timeout_secs")
                    .desired_width(72.0)
                    .hint_text("120"),
            );
            timeout_resp.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Provider request timeout seconds")
            });
            if timeout_resp.changed() {
                provider.validation_error = None;
            }
        });
    }

    ui.add_space(6.0);
    ui.label(
        RichText::new("Base URL")
            .small()
            .color(tokens.text_secondary),
    );
    let base_hint = if is_openai {
        "https://api.openai.com"
    } else {
        "http://127.0.0.1:13305"
    };
    let base_url_resp = ui.add(
        TextEdit::singleline(&mut provider.draft_base_url)
            .id_salt("provider_base_url")
            .desired_width(f32::INFINITY)
            .hint_text(base_hint),
    );
    base_url_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Provider Base URL"));
    if base_url_resp.changed() {
        provider.validation_error = None;
    }

    ui.add_space(6.0);
    ui.label(
        RichText::new("API Prefix")
            .small()
            .color(tokens.text_secondary),
    );
    let prefix_resp = ui.add(
        TextEdit::singleline(&mut provider.draft_api_prefix)
            .id_salt("provider_api_prefix")
            .desired_width(f32::INFINITY)
            .hint_text("/v1"),
    );
    prefix_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Provider API Prefix"));
    if prefix_resp.changed() {
        provider.validation_error = None;
    }

    // Non-loopback plain HTTP explicit warning + confirmation guard.
    if is_non_loopback_plain_http(&provider.draft_base_url) {
        ui.add_space(6.0);
        Frame::NONE
            .fill(tokens.bg_sidebar)
            .stroke(Stroke::new(1.0, tokens.status_warn))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(
                        "Warning: Unencrypted HTTP on a non-loopback host blocks credentials unless explicitly confirmed below.",
                    )
                    .small()
                    .color(tokens.status_warn),
                );
                let cb = ui.checkbox(
                    &mut provider.draft_allow_insecure_http,
                    "Allow sending credentials over unencrypted HTTP for this endpoint",
                );
                cb.widget_info(|| {
                    WidgetInfo::selected(
                        Role::CheckBox,
                        true,
                        provider.draft_allow_insecure_http,
                        "Allow sending credentials over unencrypted HTTP for this endpoint",
                    )
                });
                if cb.changed() {
                    provider.validation_error = None;
                }
            });
    }

    if is_openai {
        // Zero-Disk API Key section.
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);
        let status_note = match &provider.config.api_key_ref {
            Some(SecretRef::Keyring(k)) => format!("Stored in OS keyring (keyring:{k})"),
            Some(SecretRef::EnvVar(v)) => format!("Using env:{v}"),
            Some(SecretRef::SessionOnly) => "Active in session memory (cleared on exit)".to_owned(),
            None => "Zero-disk: never written to SQLite or TOML".to_owned(),
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("API Key")
                    .strong()
                    .small()
                    .color(tokens.text_primary),
            );
            ui.label(
                RichText::new(format!("· {status_note}"))
                    .small()
                    .color(tokens.text_muted),
            );
        });
        ui.add_space(4.0);

        ui.horizontal_wrapped(|ui| {
            for (mode, label) in [
                (ProviderSecretMode::None, "None"),
                (ProviderSecretMode::Keyring, "OS Keyring"),
                (ProviderSecretMode::EnvVar, "Env Variable"),
                (ProviderSecretMode::SessionOnly, "Session Only"),
            ] {
                let selected = provider.draft_secret_mode == mode;
                let btn = ui.add(Button::selectable(selected, label));
                btn.widget_info(|| {
                    WidgetInfo::selected(
                        Role::RadioButton,
                        true,
                        selected,
                        format!("API key mode: {label}"),
                    )
                });
                if btn.clicked() {
                    provider.draft_secret_mode = mode;
                    provider.validation_error = None;
                }
            }
        });

        ui.add_space(6.0);
        match provider.draft_secret_mode {
            ProviderSecretMode::None => {}
            ProviderSecretMode::Keyring => {
                let hint = if matches!(provider.config.api_key_ref, Some(SecretRef::Keyring(_))) {
                    "Leave blank to keep existing keyring secret, or enter new key"
                } else {
                    "Enter API key (stored in OS keyring, never in files)"
                };
                let key_resp = ui.add(
                    TextEdit::singleline(&mut provider.draft_secret_input)
                        .id_salt("provider_secret_keyring")
                        .password(true)
                        .desired_width(f32::INFINITY)
                        .hint_text(hint),
                );
                clear_password_text_edit_undoer(ui, key_resp.id);
                key_resp.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "OS keyring API key")
                });
                if key_resp.changed() {
                    provider.validation_error = None;
                }
            }
            ProviderSecretMode::EnvVar => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("env:")
                            .monospace()
                            .color(tokens.text_secondary),
                    );
                    let env_resp = ui.add(
                        TextEdit::singleline(&mut provider.draft_env_var)
                            .id_salt("provider_secret_env_var")
                            .desired_width(240.0)
                            .hint_text("OPENAI_API_KEY"),
                    );
                    env_resp.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::TextInput,
                            true,
                            "Environment variable name for API key",
                        )
                    });
                    if env_resp.changed() {
                        provider.validation_error = None;
                    }
                });
            }
            ProviderSecretMode::SessionOnly => {
                let hint = if provider.has_session_secret {
                    "Leave blank to keep current session key, or enter replacement"
                } else {
                    "Enter API key (kept in memory only; cleared on exit)"
                };
                let sess_resp = ui.add(
                    TextEdit::singleline(&mut provider.draft_secret_input)
                        .id_salt("provider_secret_session")
                        .password(true)
                        .desired_width(f32::INFINITY)
                        .hint_text(hint),
                );
                clear_password_text_edit_undoer(ui, sess_resp.id);
                sess_resp.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Session-only API key")
                });
                if sess_resp.changed() {
                    provider.validation_error = None;
                }
            }
        }

        // Manual Model IDs.
        ui.add_space(10.0);
        ui.label(
            RichText::new("Manual Model IDs (optional)")
                .small()
                .color(tokens.text_secondary),
        );
        let models_resp = ui.add(
            TextEdit::singleline(&mut provider.draft_custom_models)
                .id_salt("provider_custom_models")
                .desired_width(f32::INFINITY)
                .hint_text("Comma-separated model IDs (e.g. gpt-4o-mini, deepseek-chat)"),
        );
        models_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Manual model IDs"));
        if models_resp.changed() {
            provider.validation_error = None;
        }

        // Non-secret Custom Headers.
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Custom Headers (non-secret metadata only)")
                    .small()
                    .color(tokens.text_secondary),
            );
            let add_hdr_btn = ui.small_button("+ Add Header");
            add_hdr_btn
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Add custom header"));
            if add_hdr_btn.clicked() {
                provider
                    .draft_custom_headers
                    .push((String::new(), String::new()));
            }
        });
        let mut remove_idx: Option<usize> = None;
        for (idx, (key, val)) in provider.draft_custom_headers.iter_mut().enumerate() {
            ui.push_id(idx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let k = ui.add(
                        TextEdit::singleline(key)
                            .id_salt("hdr_key")
                            .desired_width(140.0)
                            .hint_text("X-Title"),
                    );
                    k.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, format!("Header name {idx}"))
                    });
                    let v = ui.add(
                        TextEdit::singleline(val)
                            .id_salt("hdr_val")
                            .desired_width(180.0)
                            .hint_text("Kestrel"),
                    );
                    v.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, format!("Header value {idx}"))
                    });
                    if k.changed() || v.changed() {
                        provider.validation_error = None;
                    }
                    let rm = ui.small_button("Remove");
                    rm.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, format!("Remove header {idx}"))
                    });
                    if rm.clicked() {
                        remove_idx = Some(idx);
                    }
                });
            });
        }
        if let Some(idx) = remove_idx {
            provider.draft_custom_headers.remove(idx);
            provider.validation_error = None;
        }
    }

    if let Some(err) = provider.validation_error.as_deref() {
        ui.add_space(6.0);
        ui.label(RichText::new(err).color(tokens.status_error));
    }
}

fn render_offline_guidance_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
    unreachable_hint: &str,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let offline_frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.status_warn))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16));

    offline_frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let heading = if info.lemonade_binary_detected {
            "Lemonade Server is offline (`lemond` detected)"
        } else {
            "Lemonade Server is offline (`lemond` not detected on PATH)"
        };
        ui.label(RichText::new(heading).strong().color(tokens.status_warn));
        ui.add_space(6.0);
        ui.label(RichText::new(unreachable_hint).color(tokens.text_primary));
        ui.add_space(6.0);

        if info.lemonade_binary_detected {
            ui.label(
                RichText::new(
                    "Start local Lemonade Server with `lemond` (or `lemonade-server serve`), verify with `lemonade status`, and stop later with `lemonade stop`.",
                )
                .color(tokens.text_secondary),
            );
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(
                    RichText::new("Install Lemonade Server from").color(tokens.text_secondary),
                );
                ui.hyperlink_to(
                    "https://lemonade-server.ai/docs/",
                    "https://lemonade-server.ai/docs/",
                );
                ui.label(
                    RichText::new(
                        "and run `lemond` (or verify with `lemonade status`), or set a reachable Base URL above.",
                    )
                    .color(tokens.text_secondary),
                );
            });
        }

        ui.add_space(10.0);
        let retry_btn = ui.button("Retry");
        retry_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Retry connection"));
        if retry_btn.clicked() {
            on_command(state.probe_active_provider());
        }
    });
}

fn render_remote_unreachable_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    unreachable_hint: &str,
    on_command: &mut dyn FnMut(AppCommand),
) {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.status_warn))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Remote Endpoint Unreachable")
                    .strong()
                    .color(tokens.status_warn),
            );
            ui.add_space(6.0);
            ui.label(RichText::new(unreachable_hint).color(tokens.text_primary));
            ui.add_space(10.0);
            let retry_btn = ui.button("Retry");
            retry_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Retry connection"));
            if retry_btn.clicked() {
                on_command(state.probe_active_provider());
            }
        });
}

fn render_lemonade_installed_models_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    provider_id: &ProviderId,
    model_rows: &[ProviderModelRow],
    on_command: &mut dyn FnMut(AppCommand),
) {
    standard_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Installed Models")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(8.0);

        if model_rows.is_empty() {
            ui.label(
                RichText::new(
                    "No installed models listed yet. Connect Lemonade Server and click Refresh.",
                )
                .color(tokens.text_muted),
            );
            return;
        }

        for (index, row) in model_rows.iter().enumerate() {
            if index > 0 {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
            }

            ui.push_id(row.model_id.as_str(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(&row.display_name)
                            .strong()
                            .color(tokens.text_primary),
                    );
                    if row.display_name != row.model_id.as_str() {
                        ui.label(
                            RichText::new(row.model_id.as_str())
                                .monospace()
                                .small()
                                .color(tokens.text_muted),
                        );
                    }
                    if row.is_loaded {
                        ui.label(
                            RichText::new("Loaded")
                                .small()
                                .strong()
                                .color(tokens.status_ok),
                        );
                    }
                });

                if let Some(meta) = format_model_metadata(row) {
                    ui.label(RichText::new(meta).small().color(tokens.text_secondary));
                }

                if let Some(ModelLoadState::Failed(err)) = &row.load_state {
                    ui.label(
                        RichText::new(format!("Lifecycle error: {err}"))
                            .small()
                            .color(tokens.status_error),
                    );
                }

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if row.is_busy {
                        let is_unloading =
                            matches!(row.load_state, Some(ModelLoadState::Unloading))
                                || row.unloading_all;
                        let text = if is_unloading {
                            "Unloading…"
                        } else {
                            "Loading…"
                        };
                        let access_prefix = if is_unloading { "Unloading" } else { "Loading" };
                        let busy_btn = ui
                            .add_enabled(false, Button::new(text))
                            .on_disabled_hover_text("Model lifecycle operation in progress");
                        busy_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                false,
                                format!("{access_prefix} {}", row.model_id),
                            )
                        });
                    } else if row.is_loaded {
                        let unload_btn = ui.button("Unload");
                        unload_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Unload {}", row.model_id),
                            )
                        });
                        if unload_btn.clicked() {
                            on_command(
                                state.unload_model(provider_id.clone(), row.model_id.clone()),
                            );
                        }
                    } else {
                        let load_btn = ui.button("Load");
                        load_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Load {}", row.model_id),
                            )
                        });
                        if load_btn.clicked() {
                            on_command(state.load_model(provider_id.clone(), row.model_id.clone()));
                        }
                    }
                });
            });
        }
    });
}

fn render_remote_models_summary_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    provider_id: &ProviderId,
    model_rows: &[ProviderModelRow],
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut open_options_for: Option<ModelId> = None;

    standard_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Available Models")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(8.0);

        if model_rows.is_empty() {
            ui.label(
                RichText::new("No models listed yet. Click Refresh or add manual model IDs above.")
                    .color(tokens.text_muted),
            );
            return;
        }

        for (index, row) in model_rows.iter().enumerate() {
            if index > 0 {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
            }
            ui.push_id(row.model_id.as_str(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(&row.display_name)
                            .strong()
                            .color(tokens.text_primary),
                    );
                    if row.display_name != row.model_id.as_str() {
                        ui.label(
                            RichText::new(row.model_id.as_str())
                                .monospace()
                                .small()
                                .color(tokens.text_muted),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let cfg_btn = ui.small_button("Options");
                        cfg_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Configure remote model {}", row.model_id),
                            )
                        });
                        if cfg_btn.clicked() {
                            open_options_for = Some(row.model_id.clone());
                        }
                    });
                });
            });
        }
    });

    if let Some(model_id) = open_options_for {
        state.models_selected_provider_id = Some(provider_id.clone());
        state.active_view = crate::state::ActiveView::Models;
        let mut cmds = Vec::new();
        state.open_model_options(provider_id.clone(), model_id, &mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
}

struct ProviderModelRow {
    model_id: ModelId,
    display_name: String,
    recipe: Option<String>,
    backend: Option<String>,
    size_bytes: Option<u64>,
    is_loaded: bool,
    is_busy: bool,
    unloading_all: bool,
    load_state: Option<ModelLoadState>,
}

fn collect_provider_model_rows(provider: &ProviderUiState) -> Vec<ProviderModelRow> {
    provider
        .models
        .iter()
        .filter(|model| model.downloaded || provider.is_model_loaded(&model.id))
        .map(|model| {
            let display_name = if model.display_name.trim().is_empty() {
                model.id.to_string()
            } else {
                model.display_name.clone()
            };
            ProviderModelRow {
                model_id: model.id.clone(),
                display_name,
                recipe: model.recipe.as_ref().map(ToString::to_string),
                backend: model.backend.as_ref().map(ToString::to_string),
                size_bytes: model.size_bytes,
                is_loaded: provider.is_model_loaded(&model.id),
                is_busy: provider.is_model_busy(&model.id),
                unloading_all: provider.unloading_all,
                load_state: provider.model_load_state(&model.id).cloned(),
            }
        })
        .collect()
}

fn format_model_metadata(row: &ProviderModelRow) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(recipe) = &row.recipe {
        parts.push(format!("recipe: {recipe}"));
    }
    if let Some(backend) = &row.backend {
        parts.push(format!("backend: {backend}"));
    }
    if let Some(bytes) = row.size_bytes {
        let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        parts.push(format!("{gib:.1} GiB"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn provider_status_color(provider: &ProviderUiState, tokens: &ThemeTokens) -> Color32 {
    if !provider.config.enabled {
        return tokens.text_muted;
    }
    if provider.probing {
        return tokens.status_warn;
    }
    match &provider.health {
        ProviderHealthState::NotProbed => tokens.text_muted,
        ProviderHealthState::Connected(_) => tokens.status_ok,
        ProviderHealthState::Error {
            unreachable_hint, ..
        } => {
            if unreachable_hint.is_some() {
                tokens.status_warn
            } else {
                tokens.status_error
            }
        }
    }
}
