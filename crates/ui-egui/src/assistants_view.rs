//! Passive Assistants management view (`ActiveView::Assistants`):
//! create, edit, delete, and launch chats with reusable named assistant profiles.

use egui::{
    Align, ComboBox, CornerRadius, Frame, Layout, Margin, RichText, Role, Stroke, TextEdit, Ui,
    WidgetInfo,
};
use fastframe_fonts::Weight;
use fastframe_ui::{Button as FfButton, Tab, TabBar, Tag, tab_bar_styles};
use kestrel_core::domain::{AssistantProfile, ModelId, ProviderId};
use kestrel_core::events::AppCommand;

use crate::components::{info_callout, search_field};
use crate::icons::Icon;
use crate::models_view::render_models_view;
use crate::state::{AssistantsViewTab, UiViewState};
use crate::theme::ThemeTokens;

/// Renders the unified `Assistants & Models` Workspace view.
pub fn render_assistants_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let is_editing = state.assistant_draft.is_some();

    ui.horizontal_wrapped(|ui| {
        ui.heading(RichText::new("Assistants & Models").color(tokens.text_primary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let new_btn = ui
                .add(
                    FfButton::primary("New Assistant")
                        .icon(Icon::Plus.image(tokens.accent_text, 14.0))
                        .disabled(is_editing),
                )
                .on_disabled_hover_text("Finish or cancel the current assistant form first");
            new_btn.widget_info(|| WidgetInfo::labeled(Role::Button, !is_editing, "New Assistant"));
            if new_btn.clicked() {
                state.assistants_view_tab = AssistantsViewTab::Assistants;
                state.begin_new_assistant();
            }
        });
    });
    ui.add_space(4.0);
    ui.label(
        RichText::new(
            "Reusable assistant configuration presets wrapping any base model, paired with your local and remote model catalog.",
        )
        .color(tokens.text_secondary),
    );
    ui.add_space(10.0);

    let mut active_tab = match state.assistants_view_tab {
        AssistantsViewTab::Assistants => 0usize,
        AssistantsViewTab::Models => 1usize,
    };
    let tab_resp = TabBar::new("kestrel_assistants_models_tabs", &mut active_tab)
        .style(&tab_bar_styles::Segmented)
        .small()
        .tab(Tab::new(format!("Assistants ({})", state.assistants.len())))
        .tab(Tab::new("Base Models"))
        .show(ui);
    if tab_resp.changed {
        state.assistants_view_tab = if active_tab == 0 {
            AssistantsViewTab::Assistants
        } else {
            AssistantsViewTab::Models
        };
    }
    ui.add_space(12.0);

    if state.assistants_view_tab == AssistantsViewTab::Models {
        render_models_view(ui, state, tokens, on_command);
        return;
    }

    info_callout(
        ui,
        Icon::Info,
        "Preset, not fine-tuning",
        "Custom Assistants bundle instructions, preferred base model, and sampling parameters. They never alter model weights.",
        tokens.accent_primary,
        tokens,
    );
    ui.add_space(10.0);

    if !state.assistants.is_empty() && state.assistant_draft.is_none() {
        search_field(
            ui,
            &mut state.assistant_search_query,
            "Filter assistants by name, description, or prompt…",
            "Filter assistants",
            tokens,
        );
        ui.add_space(10.0);
    }

    // Collect known provider/model choices for the optional default model picker.
    let model_choices: Vec<(ProviderId, ModelId, String)> = state
        .providers
        .values()
        .filter(|p| p.config.enabled)
        .flat_map(|p| {
            let pid = p.config.id.clone();
            let pname = p.config.display_name.clone();
            p.models
                .iter()
                .filter(|m| m.is_text_generation_model())
                .map(move |m| {
                    (
                        pid.clone(),
                        m.id.clone(),
                        format!("{} ({pname})", m.display_name),
                    )
                })
        })
        .collect();

    if state.assistant_draft.is_some() {
        render_assistant_editor_card(ui, state, &model_choices, tokens, on_command);
        ui.add_space(16.0);
    }

    if state.assistants.is_empty() && state.assistant_draft.is_none() {
        card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("No assistant profiles yet.")
                    .font(Weight::SemiBold.font_id(16.0 * state.settings.font_scale.clamp(0.85, 1.60)))
                    .color(tokens.text_primary),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Create an assistant to save a reusable system prompt, preferred model, and sampling preset.",
                )
                .color(tokens.text_secondary),
            );
            ui.add_space(10.0);
            let create_btn = ui.add(FfButton::primary("Create First Assistant"));
            create_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Create First Assistant")
            });
            if create_btn.clicked() {
                state.begin_new_assistant();
            }
        });
        return;
    }

    let query = state.assistant_search_query.trim().to_ascii_lowercase();
    let snapshot: Vec<AssistantProfile> = state
        .assistants
        .iter()
        .filter(|a| {
            query.is_empty()
                || a.name.to_ascii_lowercase().contains(&query)
                || a.description.to_ascii_lowercase().contains(&query)
                || a.system_prompt.to_ascii_lowercase().contains(&query)
        })
        .cloned()
        .collect();
    let mut start_chat_for: Option<AssistantProfile> = None;
    let mut edit_for: Option<AssistantProfile> = None;
    let mut duplicate_for: Option<AssistantProfile> = None;
    let mut delete_for: Option<(kestrel_core::domain::AssistantId, String)> = None;

    for assistant in &snapshot {
        card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(&assistant.name)
                        .font(
                            Weight::SemiBold
                                .font_id(16.0 * state.settings.font_scale.clamp(0.85, 1.60)),
                        )
                        .color(tokens.text_primary),
                );
                if let Some(ref model) = assistant.default_model_id {
                    let chip = ui.add(
                        Tag::custom(
                            model.as_str(),
                            tokens.bg_sidebar,
                            tokens.text_secondary,
                            tokens.border_subtle,
                        )
                        .small(),
                    );
                    chip.widget_info(|| {
                        WidgetInfo::labeled(Role::Label, true, format!("Default model: {model}"))
                    });
                }
                if let Some(temp) = assistant.params.temperature {
                    let temp_lbl = format!("temp {temp:.2}");
                    let chip = ui.add(
                        Tag::custom(
                            &temp_lbl,
                            tokens.bg_sidebar,
                            tokens.text_muted,
                            tokens.border_subtle,
                        )
                        .small(),
                    );
                    chip.widget_info(|| WidgetInfo::labeled(Role::Label, true, temp_lbl.clone()));
                }
            });

            if !assistant.description.trim().is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(&assistant.description).color(tokens.text_secondary));
            }

            if !assistant.system_prompt.trim().is_empty() {
                ui.add_space(6.0);
                let preview: String = assistant.system_prompt.trim().chars().take(180).collect();
                let suffix = if assistant.system_prompt.trim().chars().count() > 180 {
                    "…"
                } else {
                    ""
                };
                ui.label(
                    RichText::new(format!("{preview}{suffix}"))
                        .small()
                        .color(tokens.text_muted),
                );
            }

            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                let chat_btn = ui.add(FfButton::primary("New Chat").small());
                chat_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Start chat with assistant {}", assistant.name),
                    )
                });
                if chat_btn.clicked() {
                    start_chat_for = Some(assistant.clone());
                }

                let edit_btn = ui.add(FfButton::new("Edit").small());
                edit_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Edit assistant {}", assistant.name),
                    )
                });
                if edit_btn.clicked() {
                    edit_for = Some(assistant.clone());
                }

                let dup_btn = ui.add(FfButton::ghost("Duplicate").small());
                dup_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Duplicate assistant {}", assistant.name),
                    )
                });
                if dup_btn.clicked() {
                    duplicate_for = Some(assistant.clone());
                }

                let del_btn = ui.add(
                    egui::Button::new(RichText::new("Delete").small().color(tokens.status_error))
                        .fill(egui::Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(egui::vec2(0.0, 26.0)),
                );
                del_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Delete assistant {}", assistant.name),
                    )
                });
                if del_btn.clicked() {
                    delete_for = Some((assistant.id.clone(), assistant.name.clone()));
                }
            });
        });
        ui.add_space(10.0);
    }

    if let Some(profile) = start_chat_for {
        let mut cmds = Vec::new();
        state.start_chat_with_assistant(&profile, &mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
    if let Some(profile) = edit_for {
        state.begin_edit_assistant(&profile);
    }
    if let Some(profile) = duplicate_for {
        state.begin_edit_assistant(&profile);
        if let Some(draft) = state.assistant_draft.as_mut() {
            draft.editing_id = None;
            draft.name = format!("{} (Copy)", profile.name);
        }
    }
    if let Some((id, name)) = delete_for {
        state.request_delete_assistant(id, name);
    }
}

fn render_assistant_editor_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    model_choices: &[(ProviderId, ModelId, String)],
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut trigger_save = false;
    let mut trigger_cancel = false;

    card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let Some(draft) = state.assistant_draft.as_mut() else {
            return;
        };

        let title = if draft.editing_id.is_some() {
            "Edit Assistant"
        } else {
            "New Assistant"
        };
        ui.label(
            RichText::new(title)
                .font(Weight::SemiBold.font_id(16.0 * state.settings.font_scale.clamp(0.85, 1.60)))
                .color(tokens.text_primary),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Identity, Model, Instructions, Knowledge, Skills, Tools, Behavior, Evaluation, History",
            )
            .small()
            .color(tokens.text_muted),
        );
        ui.add_space(10.0);

        ui.label(RichText::new("Name").small().color(tokens.text_secondary));
        let name_edit = ui.add(
            TextEdit::singleline(&mut draft.name)
                .id_salt("kestrel_assistant_name")
                .desired_width(f32::INFINITY)
                .hint_text("e.g. Rust Code Reviewer"),
        );
        name_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Assistant name"));

        ui.add_space(8.0);
        ui.label(
            RichText::new("Description (optional)")
                .small()
                .color(tokens.text_secondary),
        );
        let desc_edit = ui.add(
            TextEdit::singleline(&mut draft.description)
                .id_salt("kestrel_assistant_desc")
                .desired_width(f32::INFINITY)
                .hint_text("Short summary of when to use this assistant"),
        );
        desc_edit
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Assistant description"));

        ui.add_space(8.0);
        ui.label(
            RichText::new("System Prompt")
                .small()
                .color(tokens.text_secondary),
        );
        let sys_edit = ui.add(
            TextEdit::multiline(&mut draft.system_prompt)
                .id_salt("kestrel_assistant_sys_prompt")
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .hint_text("Instructions injected at the start of every chat using this assistant"),
        );
        sys_edit
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Assistant system prompt"));

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Default Model (optional)")
                    .small()
                    .color(tokens.text_secondary),
            );
            let selected_label = match (&draft.default_provider_id, &draft.default_model_id) {
                (Some(pid), Some(mid)) => model_choices
                    .iter()
                    .find(|(p, m, _)| p == pid && m == mid)
                    .map(|(_, _, lbl)| lbl.clone())
                    .unwrap_or_else(|| format!("{mid} · {pid}")),
                _ => "Inherit active model".to_owned(),
            };
            let combo = ComboBox::from_id_salt("kestrel_assistant_default_model")
                .selected_text(selected_label)
                .width(ui.available_width().clamp(140.0, 320.0))
                .show_ui(ui, |ui| {
                    let is_none = draft.default_model_id.is_none();
                    if ui
                        .selectable_label(is_none, "Inherit active model")
                        .clicked()
                    {
                        draft.default_provider_id = None;
                        draft.default_model_id = None;
                    }
                    for (pid, mid, lbl) in model_choices {
                        let is_selected = draft.default_provider_id.as_ref() == Some(pid)
                            && draft.default_model_id.as_ref() == Some(mid);
                        if ui.selectable_label(is_selected, lbl).clicked() {
                            draft.default_provider_id = Some(pid.clone());
                            draft.default_model_id = Some(mid.clone());
                        }
                    }
                });
            combo.response.widget_info(|| {
                WidgetInfo::labeled(Role::ComboBox, true, "Assistant default model")
            });
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Temperature")
                    .small()
                    .color(tokens.text_secondary),
            );
            let t_edit = ui.add(
                TextEdit::singleline(&mut draft.temperature)
                    .id_salt("kestrel_assistant_temp")
                    .desired_width(68.0)
                    .hint_text("inherit"),
            );
            t_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Assistant temperature")
            });

            ui.add_space(8.0);
            ui.label(RichText::new("Top-P").small().color(tokens.text_secondary));
            let p_edit = ui.add(
                TextEdit::singleline(&mut draft.top_p)
                    .id_salt("kestrel_assistant_top_p")
                    .desired_width(68.0)
                    .hint_text("inherit"),
            );
            p_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Assistant top_p"));

            ui.add_space(8.0);
            ui.label(
                RichText::new("Max Tokens")
                    .small()
                    .color(tokens.text_secondary),
            );
            let m_edit = ui.add(
                TextEdit::singleline(&mut draft.max_tokens)
                    .id_salt("kestrel_assistant_max_tokens")
                    .desired_width(80.0)
                    .hint_text("inherit"),
            );
            m_edit
                .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Assistant max tokens"));
        });

        if let Some(err) = draft.validation_error.as_deref() {
            ui.add_space(6.0);
            ui.label(RichText::new(err).small().color(tokens.status_error));
        }

        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            let save_btn = ui.add(FfButton::primary("Save Assistant"));
            save_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save Assistant"));
            if save_btn.clicked() {
                trigger_save = true;
            }

            let cancel_btn = ui.add(FfButton::new("Cancel"));
            cancel_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Cancel editing assistant")
            });
            if cancel_btn.clicked() {
                trigger_cancel = true;
            }
        });
    });

    if trigger_save {
        let mut cmds = Vec::new();
        state.save_assistant_draft(&mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
    if trigger_cancel {
        state.cancel_assistant_draft();
    }
}

fn card_frame(tokens: &ThemeTokens) -> Frame {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
}
