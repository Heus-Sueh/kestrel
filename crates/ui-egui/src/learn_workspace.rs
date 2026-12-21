//! `Learn Workspace` (`ActiveView::Learn`, `LearnViewMode::Workspace`) — Task 97210.
//!
//! Streamlined grounded study workspace:
//! - Top strip: `← Voltar para Learn`, notebook title, `Fontes (N)` drawer trigger, `Gerar Material`.
//! - Left/center pane: Grounded Socratic Tutor with clickable `[src-xx]` citation chips,
//!   subtle `Modo Socrático` badge, starter prompts, and contextual hint bar (only during an active lesson).
//! - Right sidebar: 3 focused, real tabs (`Guia`, `Flashcards`, `Quiz`) with `Mapa conceitual` collapsed inside `Guia`.

use egui::accesskit::Role;
use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Pos2,
    ProgressBar, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2,
    WidgetInfo,
};
use fastframe_fonts::Weight;
use fastframe_ui::{
    Button as FfButton, ResizablePanel, ResizablePanelGroup, Tab, TabBar, tab_bar_styles,
};
use kestrel_core::domain::MessageRole;
use kestrel_core::events::AppCommand;
use kestrel_core::learn::{
    HintLevel, LearnNodeKind, MasteryState, ReviewQuality, SourceRef, SourceScope,
    build_quiz_from_flashcards, grade_fill_in_blank, grade_multiple_choice, parse_source_citations,
    schedule_next_review, unlock_ready_learn_nodes,
};
use kestrel_core::plan_mode::PlanId;

use crate::components::{resource_card_frame, status_badge};
use crate::icons::Icon;
use crate::markdown::{MarkdownBlockCache, MarkdownRenderStyle};
use crate::state::{LearnSidebarTab, UiViewState};
use crate::theme::ThemeTokens;

/// Renders a compact language selector controlling the output language of generated Study Packs
/// and guided tutor replies (`Auto`, `Português (BR)`, `English`, `Español`, `Français`).
pub(crate) fn render_learn_language_picker(ui: &mut Ui, state: &mut UiViewState, id_salt: &str) {
    use kestrel_core::learn::LearnLanguage;
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(state.learn_output_language.label())
        .width(126.0)
        .show_ui(ui, |ui| {
            for lang in LearnLanguage::ALL {
                let selected = state.learn_output_language == lang;
                if ui.selectable_label(selected, lang.label()).clicked() {
                    state.learn_output_language = lang;
                }
            }
        });
}

/// Renders a compact model picker listing installed chat/text-generation models.
/// Selection is lazy: the chosen model loads automatically on the first message sent.
pub(crate) fn render_learn_model_picker(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    id_salt: &str,
) {
    let entries: Vec<(
        kestrel_core::domain::ProviderId,
        kestrel_core::domain::ModelId,
        String,
        bool,
    )> = state
        .installed_chat_models()
        .into_iter()
        .map(|(provider, model)| {
            let label = if model.display_name.trim().is_empty() {
                model.id.as_str().to_owned()
            } else {
                model.display_name.clone()
            };
            let loaded = provider.is_model_loaded(&model.id);
            (provider.config.id.clone(), model.id.clone(), label, loaded)
        })
        .collect();

    let selected_text = state
        .selected_model
        .as_ref()
        .and_then(|(sp, sm)| {
            entries
                .iter()
                .find(|(p, m, _, _)| p == sp && m == sm)
                .map(|(_, _, lbl, loaded)| {
                    if *loaded {
                        format!("{lbl} (Carregado)")
                    } else {
                        lbl.clone()
                    }
                })
        })
        .unwrap_or_else(|| {
            if entries.is_empty() {
                "Nenhum modelo instalado".to_owned()
            } else {
                "Selecionar modelo…".to_owned()
            }
        });

    let mut picked: Option<(
        kestrel_core::domain::ProviderId,
        kestrel_core::domain::ModelId,
    )> = None;
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(
            RichText::new(selected_text)
                .small()
                .color(tokens.text_primary),
        )
        .width(190.0)
        .show_ui(ui, |ui| {
            if entries.is_empty() {
                ui.label(
                    RichText::new("Instale um modelo em Models.")
                        .small()
                        .color(tokens.text_muted),
                );
            } else {
                for (pid, mid, lbl, loaded) in &entries {
                    let is_sel = state
                        .selected_model
                        .as_ref()
                        .is_some_and(|(sp, sm)| sp == pid && sm == mid);
                    let row_lbl = if *loaded {
                        format!("{lbl} [Carregado]")
                    } else {
                        lbl.clone()
                    };
                    if ui.selectable_label(is_sel, row_lbl).clicked() {
                        picked = Some((pid.clone(), mid.clone()));
                    }
                }
            }
        });
    if let Some((pid, mid)) = picked {
        state.select_model(pid, mid);
    }
}

/// Renders Screen 2 (`Learn Workspace`) inside the full main canvas.
pub fn render_learn_workspace(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    plan_id: &PlanId,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);

    // Hydrate the active Study Pack from the persisted snapshot list if needed.
    if state.learn_study_pack.is_none()
        && let Some(nb) = state
            .learn_notebooks
            .iter()
            .find(|n| &n.summary.plan_id == plan_id)
            .cloned()
    {
        state.learn_topic_draft = nb.summary.title;
        state.learn_study_pack = Some(nb.pack);
        state.learn_audio_overview = nb.audio_overview;
    }

    let sources: Vec<SourceRef> = state
        .learn_notebooks
        .iter()
        .find(|n| &n.summary.plan_id == plan_id)
        .map(|n| n.scope.sources.clone())
        .unwrap_or_default();

    let notebook_title = state
        .learn_study_pack
        .as_ref()
        .map(|p| p.topic.clone())
        .or_else(|| {
            if state.learn_topic_draft.trim().is_empty() {
                None
            } else {
                Some(state.learn_topic_draft.trim().to_owned())
            }
        })
        .unwrap_or_else(|| "Caderno de Estudo".to_owned());

    // 1. Top strip: '← Voltar para Learn', notebook title, 'Fontes (N)', 'Gerar Material'.
    Frame::NONE
        .fill(tokens.bg_sidebar)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let back_btn = ui.add(
                    FfButton::ghost("Voltar para Learn")
                        .icon(Icon::ChevronLeft.image(tokens.text_secondary, 14.0))
                        .small(),
                );
                back_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Voltar para Learn Home")
                });
                if back_btn.clicked() {
                    state.open_learn();
                    on_command(AppCommand::LoadLearnNotebooks);
                }
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                ui.add(
                    egui::Label::new(
                        RichText::new(&notebook_title)
                            .font(Weight::SemiBold.font_id(14.5 * font_scale))
                            .color(tokens.text_primary),
                    )
                    .truncate(),
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let del_btn = ui.add(
                        FfButton::icon_only(Icon::Trash.image(tokens.text_muted, 14.0))
                            .small()
                            .accessibility_label("Apagar caderno")
                            .tooltip("Apagar caderno"),
                    );
                    if del_btn.clicked() {
                        state.learn_confirm_delete = Some(plan_id.clone());
                    }

                    let gen_label = if state.learn_generating_material {
                        "Gerando…"
                    } else {
                        "Gerar Material"
                    };
                    let gen_btn = ui.add_enabled(
                        !state.learn_generating_material,
                        FfButton::primary(gen_label).small(),
                    );
                    gen_btn.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            !state.learn_generating_material,
                            "Gerar guia, mapa conceitual, flashcards e trilha",
                        )
                    });
                    let auto_gen = std::mem::take(&mut state.learn_pending_auto_generate)
                        && !sources.is_empty()
                        && !state.learn_generating_material;
                    if gen_btn.clicked() || auto_gen {
                        if state.selected_model.is_none()
                            && let Some((pid, mid)) = state
                                .installed_chat_models()
                                .first()
                                .map(|(p, m)| (p.config.id.clone(), m.id.clone()))
                        {
                            state.select_model(pid, mid);
                        }
                        let (provider_id, model_id) = match state.selected_model.clone() {
                            Some((p, m)) => (Some(p), Some(m)),
                            None => (None, None),
                        };
                        let scope = SourceScope::new(plan_id.clone(), true, sources.clone());
                        state.learn_generating_material = true;
                        state.learn_status_notice = Some(if sources.is_empty() {
                            "Gerando material de estudo…".to_owned()
                        } else {
                            format!(
                                "Extraindo texto de {} fonte(s) e gerando material de estudo…",
                                sources.len()
                            )
                        });
                        on_command(AppCommand::GenerateLearnStudyPack {
                            plan_id: plan_id.clone(),
                            topic: notebook_title.clone(),
                            scope,
                            provider_id,
                            model_id,
                            language: state.learn_output_language,
                        });
                    }

                    let src_btn = ui.add(
                        FfButton::new(format!("Fontes ({})", sources.len()))
                            .small()
                            .selected(state.learn_sources_drawer_open),
                    );
                    src_btn.widget_info(|| {
                        WidgetInfo::selected(
                            Role::Button,
                            true,
                            state.learn_sources_drawer_open,
                            format!("Fontes ({})", sources.len()),
                        )
                    });
                    if src_btn.clicked() {
                        state.learn_sources_drawer_open = !state.learn_sources_drawer_open;
                    }

                    render_learn_language_picker(ui, state, "kestrel_learn_ws_lang_picker");
                    render_learn_model_picker(ui, state, tokens, "kestrel_learn_ws_model_picker");
                });
            });
        });

    if state.learn_confirm_delete.as_ref() == Some(plan_id) {
        Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(
                tokens.status_error.r(),
                tokens.status_error.g(),
                tokens.status_error.b(),
                24,
            ))
            .stroke(Stroke::new(1.0, tokens.status_error))
            .inner_margin(Margin::symmetric(14, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Apagar o caderno \"{notebook_title}\" e todos os flashcards/progresso?"
                        ))
                        .small()
                        .strong()
                        .color(tokens.text_primary),
                    );
                    let confirm = ui.add(FfButton::destructive("Apagar permanentemente").small());
                    confirm.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            true,
                            "Confirmar exclusão permanente do caderno",
                        )
                    });
                    if confirm.clicked() {
                        state.learn_confirm_delete = None;
                        on_command(AppCommand::DeleteLearnNotebook {
                            plan_id: plan_id.clone(),
                        });
                    }
                    if ui.add(FfButton::ghost("Cancelar").small()).clicked() {
                        state.learn_confirm_delete = None;
                    }
                });
            });
    }

    if let Some(notice) = state.learn_status_notice.clone() {
        Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(
                tokens.status_ok.r(),
                tokens.status_ok.g(),
                tokens.status_ok.b(),
                22,
            ))
            .stroke(Stroke::new(1.0, tokens.status_ok))
            .inner_margin(Margin::symmetric(14, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if state.learn_generating_material {
                        ui.spinner();
                    } else {
                        ui.add(Icon::CircleCheck.image(tokens.status_ok, 14.0));
                    }
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(RichText::new(notice).small().color(tokens.text_primary))
                            .wrap(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let dismiss = ui.add(
                            FfButton::icon_only(Icon::Close.image(tokens.text_secondary, 12.0))
                                .small()
                                .accessibility_label("Fechar aviso"),
                        );
                        if dismiss.clicked() {
                            state.learn_status_notice = None;
                        }
                    });
                });
            });
    }

    // Optional collapsible SourceScope drawer below the top strip.
    if state.learn_sources_drawer_open {
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Fontes bloqueadas (SourceScope)")
                            .small()
                            .strong()
                            .color(tokens.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let add_btn = ui.add(FfButton::new("Adicionar arquivo").small());
                        add_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                "Adicionar fonte ao caderno de estudo",
                            )
                        });
                        if add_btn.clicked() {
                            on_command(AppCommand::OpenLearnSourcePicker {
                                plan_id: plan_id.clone(),
                            });
                        }
                    });
                });
                ui.add_space(6.0);
                if sources.is_empty() {
                    ui.label(
                        RichText::new(
                            "Nenhuma fonte anexada ainda. Adicione PDFs, Markdown, CSVs ou código para fundamentar as citações [src-01].",
                        )
                        .small()
                        .color(tokens.text_secondary),
                    );
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                        for src in &sources {
                            status_badge(
                                ui,
                                &format!("[{}] {}", src.id, src.label),
                                tokens.accent_primary,
                                tokens,
                            );
                        }
                    });
                }
            });
    }

    // 2. Main Split: Grounded Socratic Tutor (left/center) + Tabbed Study Workspace (right).
    let avail_w = ui.available_width().max(320.0);
    let avail_h = ui.available_height().max(260.0);

    ui.allocate_ui_with_layout(
        Vec2::new(avail_w, avail_h),
        Layout::top_down(Align::Min),
        |ui| {
            if avail_w >= 680.0 {
                let right_default = (avail_w * 0.42).clamp(320.0, 460.0);
                ResizablePanelGroup::horizontal("kestrel_learn_workspace_split")
                    .panel(ResizablePanel::new().size_range(300.0..=f32::INFINITY))
                    .panel(
                        ResizablePanel::new()
                            .size(right_default)
                            .size_range(280.0..=(avail_w - 300.0).max(280.0)),
                    )
                    .show(ui, |ui, idx| {
                        if idx == 0 {
                            Frame::NONE
                                .inner_margin(Margin::symmetric(14, 12))
                                .show(ui, |ui| {
                                    render_socratic_tutor_pane(
                                        ui, state, &sources, tokens, md_cache, font_scale,
                                        on_command,
                                    );
                                });
                        } else {
                            Frame::NONE
                                .fill(tokens.bg_sidebar)
                                .inner_margin(Margin::symmetric(12, 12))
                                .show(ui, |ui| {
                                    render_study_sidebar(
                                        ui, state, plan_id, &sources, tokens, md_cache, font_scale,
                                        on_command,
                                    );
                                });
                        }
                    });
            } else {
                ScrollArea::vertical()
                    .id_salt("kestrel_learn_workspace_compact_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::NONE.inner_margin(Margin::same(12)).show(ui, |ui| {
                            render_socratic_tutor_pane(
                                ui, state, &sources, tokens, md_cache, font_scale, on_command,
                            );
                            ui.add_space(12.0);
                            ui.separator();
                            ui.add_space(10.0);
                            render_study_sidebar(
                                ui, state, plan_id, &sources, tokens, md_cache, font_scale,
                                on_command,
                            );
                        });
                    });
            }
        },
    );
}

fn render_socratic_tutor_pane(
    ui: &mut Ui,
    state: &mut UiViewState,
    sources: &[SourceRef],
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let active_lesson_title: Option<String> =
        state.learn_selected_lesson_id.as_deref().and_then(|sel| {
            state
                .learn_study_pack
                .as_ref()
                .and_then(|pack| pack.plan.steps.iter().find(|s| s.id == sel))
                .map(|s| s.title.clone())
        });
    let active_exercise = active_lesson_title.is_some();

    let avail_h = ui.available_height().max(180.0);
    let bottom_reserve = if active_exercise { 132.0 } else { 78.0 };
    let feed_h = (avail_h - bottom_reserve).max(90.0);
    let mut starter_prompt_to_send: Option<String> = None;

    // Chat / grounded tutor feed.
    ScrollArea::vertical()
        .id_salt("kestrel_learn_tutor_feed")
        .max_height(feed_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let msgs: Vec<_> = state
                .active_chat
                .messages
                .iter()
                .filter(|m| {
                    matches!(m.message.role, MessageRole::User | MessageRole::Assistant)
                        && !m.message.content.trim().is_empty()
                })
                .map(|m| {
                    (
                        m.message.id.clone(),
                        m.content_revision,
                        m.message.role,
                        m.message.content.clone(),
                    )
                })
                .collect();

            if msgs.is_empty() {
                resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add(Icon::BookOpen.image(tokens.accent_primary, 15.0));
                        status_badge(ui, "Modo Socrático", tokens.accent_primary, tokens);
                    });
                    ui.add_space(6.0);
                    let intro = if sources.is_empty() {
                        "Comece adicionando suas fontes (botão Fontes acima) e clique em Gerar Material para montar o guia, flashcards e quiz — ou pergunte algo direto ao tutor."
                    } else {
                        "Este tutor guia com dicas progressivas e responde com base nas fontes anexadas. Edições autônomas de arquivo permanecem desativadas aqui."
                    };
                    ui.label(RichText::new(intro).color(tokens.text_secondary));
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                        for (chip_lbl, prompt_text) in [
                            (
                                "Explique o essencial",
                                "Explique de forma clara e direta os conceitos essenciais deste assunto.",
                            ),
                            (
                                "Me faça 3 perguntas",
                                "Me faça 3 perguntas curtas para testar meu entendimento, uma de cada vez, sem dar a resposta.",
                            ),
                            (
                                "Compare os conceitos",
                                "Compare os principais conceitos e aponte diferenças e armadilhas comuns.",
                            ),
                        ] {
                            let chip = ui.add(FfButton::new(chip_lbl).small());
                            if chip.clicked() {
                                starter_prompt_to_send = Some(prompt_text.to_owned());
                            }
                        }
                    });
                });
            } else {
                let dark_mode = ui.visuals().dark_mode;
                for (msg_id, rev, role, content) in msgs {
                    let is_tutor = role == MessageRole::Assistant;
                    resource_card_frame(tokens).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let wrap_w = ui.available_width().max(160.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(if is_tutor { "Tutor" } else { "Você" })
                                    .small()
                                    .strong()
                                    .color(tokens.text_primary),
                            );
                            if is_tutor {
                                status_badge(ui, "Modo Socrático", tokens.accent_primary, tokens);
                            }
                        });
                        ui.add_space(4.0);
                        let md_style = MarkdownRenderStyle {
                            dark_mode,
                            font_scale,
                            wrap_width: wrap_w,
                        };
                        let md_resp = md_cache.render_message(
                            ui, tokens, &msg_id, rev, &content, md_style,
                        );
                        if let Some(url) = md_resp.opened_url {
                            on_command(AppCommand::OpenExternalUrl { url });
                        }
                        if is_tutor {
                            render_citation_chips(ui, state, &content, tokens);
                        }
                    });
                    ui.add_space(8.0);
                }
            }

            if let Some(ref hint_msg) = state.learn_hint_message {
                ui.add_space(6.0);
                resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let lbl = match state.learn_hint_level {
                        Some(HintLevel::L1Nudge) => "Dica leve (L1)",
                        Some(HintLevel::L2Concept) => "Conceito (L2)",
                        Some(HintLevel::L3PartialSnippet) => "Trecho parcial (L3)",
                        None => "Verificação",
                    };
                    status_badge(ui, lbl, tokens.status_warn, tokens);
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(RichText::new(hint_msg).small().color(tokens.text_primary))
                            .wrap(),
                    );
                });
            }
        });

    ui.add_space(8.0);

    // Progressive Hint Bar (shown strictly during active exercises).
    if active_exercise {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
            let nudge = ui.add(FfButton::new("Pedir dica leve").small());
            nudge.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Pedir dica leve (L1 Nudge)")
            });
            if nudge.clicked() {
                state.learn_hint_level = Some(HintLevel::L1Nudge);
                state.learn_hint_message = Some(
                    "L1 Nudge: Releia o trecho citado em [src-01] e identifique qual pré-requisito muda primeiro."
                        .to_owned(),
                );
            }

            let concept = ui.add(FfButton::new("Ver conceito").small());
            concept.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Ver conceito (L2 Concept)")
            });
            if concept.clicked() {
                state.learn_hint_level = Some(HintLevel::L2Concept);
                state.learn_hint_message = Some(
                    "L2 Concept: Divida o problema em entrada, regra de transformação e critério de verificação determinística."
                        .to_owned(),
                );
            }

            let check = ui.add(FfButton::primary("Testar minha resposta").small());
            check.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    true,
                    "Testar minha resposta deterministicamente",
                )
            });
            if check.clicked() {
                let candidate = if !state.learn_tutor_draft.trim().is_empty() {
                    state.learn_tutor_draft.trim()
                } else {
                    state.learn_exercise_answer_draft.trim()
                };
                // Derive keywords dynamically from the active lesson title and flashcards (no hardcoded trivia).
                let mut keywords: Vec<String> = Vec::new();
                if let Some(ref title) = active_lesson_title {
                    for w in title
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|w| w.len() >= 4)
                    {
                        keywords.push(w.to_ascii_lowercase());
                    }
                }
                if let Some(ref pack) = state.learn_study_pack {
                    for card in pack.flashcards.iter().take(4) {
                        for w in card
                            .back
                            .split(|c: char| !c.is_alphanumeric())
                            .filter(|w| w.len() >= 5)
                            .take(2)
                        {
                            let lower = w.to_ascii_lowercase();
                            if !keywords.contains(&lower) {
                                keywords.push(lower);
                            }
                        }
                    }
                }
                let kw_refs: Vec<&str> = keywords.iter().map(String::as_str).collect();
                let res = if kw_refs.is_empty() {
                    grade_fill_in_blank(candidate, &[candidate])
                } else {
                    grade_fill_in_blank(candidate, &kw_refs)
                };
                state.learn_hint_level = None;
                state.learn_hint_message = Some(if candidate.is_empty() {
                    "Escreva uma resposta antes de testar.".to_owned()
                } else if res.passed {
                    format!("Bom caminho ({}).", res.feedback)
                } else {
                    format!("Vale revisar ({}).", res.feedback)
                });
            }
        });
        ui.add_space(6.0);
    }

    if let Some(prompt) = starter_prompt_to_send {
        send_learn_tutor_prompt(state, prompt, on_command);
    }

    if let Some(loading_lbl) = state.active_loading_model_label() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(
                RichText::new(format!("Carregando {loading_lbl}…"))
                    .small()
                    .color(tokens.text_secondary),
            );
        });
        ui.add_space(4.0);
    }

    // Tutor composer.
    ui.horizontal(|ui| {
        let input = ui.add(
            TextEdit::singleline(&mut state.learn_tutor_draft)
                .id_salt("kestrel_learn_tutor_input")
                .hint_text("Pergunte ao tutor ou descreva seu raciocínio…")
                .desired_width((ui.available_width() - 88.0).max(120.0)),
        );
        input.widget_info(|| {
            WidgetInfo::labeled(Role::TextInput, true, "Mensagem para o tutor socrático")
        });
        let send_clicked = ui.add(FfButton::primary("Enviar").small()).clicked();
        let enter_send = input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if (send_clicked || enter_send) && !state.learn_tutor_draft.trim().is_empty() {
            let prompt = state.learn_tutor_draft.trim().to_owned();
            if send_learn_tutor_prompt(state, prompt, on_command) {
                state.learn_tutor_draft.clear();
            }
        }
    });
}

fn send_learn_tutor_prompt(
    state: &mut UiViewState,
    prompt: String,
    on_command: &mut dyn FnMut(AppCommand),
) -> bool {
    if state.selected_model.is_none()
        && let Some((pid, mid)) = state
            .installed_chat_models()
            .first()
            .map(|(p, m)| (p.config.id.clone(), m.id.clone()))
    {
        state.select_model(pid, mid);
    }
    if state.selected_model.is_none()
        && state
            .active_chat
            .conversation
            .as_ref()
            .and_then(|c| c.model_id.as_ref())
            .is_none()
    {
        state.learn_hint_message = Some(
            "Nenhum modelo de chat instalado. Baixe ou selecione um modelo em Models para conversar."
                .to_owned(),
        );
        return false;
    }
    if let Some(conv_id) = state
        .active_chat
        .conversation
        .as_ref()
        .map(|c| c.id.clone())
    {
        on_command(AppCommand::SetHarnessMode {
            conversation_id: conv_id,
            harness: Some(kestrel_core::harness::HarnessId::Learn),
        });
    }
    let full_prompt = match state.learn_output_language.tutor_directive() {
        Some(dir) => format!("{prompt}\n\n{dir}"),
        None => prompt,
    };
    let mut cmds = Vec::new();
    state.active_chat.composer_text = full_prompt;
    state.submit_composer(&mut cmds);
    for cmd in cmds {
        on_command(cmd);
    }
    true
}

fn render_citation_chips(ui: &mut Ui, state: &mut UiViewState, text: &str, tokens: &ThemeTokens) {
    let citations = parse_source_citations(text);
    if citations.is_empty() {
        return;
    }
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        for cite in citations {
            let chip = ui.add(
                Button::new(
                    RichText::new(&cite.raw)
                        .small()
                        .color(tokens.accent_primary),
                )
                .fill(Color32::from_rgba_unmultiplied(
                    tokens.accent_primary.r(),
                    tokens.accent_primary.g(),
                    tokens.accent_primary.b(),
                    24,
                ))
                .stroke(Stroke::new(1.0, tokens.accent_primary))
                .corner_radius(CornerRadius::same(10)),
            );
            chip.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, format!("Abrir fonte {}", cite.raw))
            });
            if chip.clicked() {
                state.learn_sources_drawer_open = true;
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_study_sidebar(
    ui: &mut Ui,
    state: &mut UiViewState,
    plan_id: &PlanId,
    sources: &[SourceRef],
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut tab_idx = match state.learn_sidebar_tab {
        LearnSidebarTab::Guide => 0usize,
        LearnSidebarTab::Flashcards => 1usize,
        LearnSidebarTab::Quiz => 2usize,
    };
    let tab_resp = TabBar::new("kestrel_learn_ws_tabs", &mut tab_idx)
        .style(&tab_bar_styles::Segmented)
        .small()
        .fill()
        .tab(Tab::new("Guia"))
        .tab(Tab::new("Flashcards"))
        .tab(Tab::new("Quiz"))
        .show(ui);
    if tab_resp.changed {
        state.learn_sidebar_tab = match tab_idx {
            0 => LearnSidebarTab::Guide,
            1 => LearnSidebarTab::Flashcards,
            _ => LearnSidebarTab::Quiz,
        };
    }
    ui.add_space(10.0);

    ScrollArea::vertical()
        .id_salt("kestrel_learn_ws_sidebar_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| match state.learn_sidebar_tab {
            LearnSidebarTab::Guide => {
                render_trilha_tab(
                    ui, state, plan_id, sources, tokens, md_cache, font_scale, on_command,
                );
            }
            LearnSidebarTab::Flashcards => {
                render_flashcards_tab(ui, state, tokens, on_command);
            }
            LearnSidebarTab::Quiz => {
                render_quiz_tab(ui, state, tokens);
            }
        });
}

#[expect(clippy::too_many_arguments)]
fn render_trilha_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    plan_id: &PlanId,
    sources: &[SourceRef],
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    if sources.is_empty() {
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Como começar")
                    .small()
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "1. Adicione fontes (PDF, MD, TXT ou código).\n2. Clique em Gerar Material.\n3. Estude no chat, revise nos Flashcards e teste no Quiz.",
                )
                .small()
                .color(tokens.text_secondary),
            );
            ui.add_space(8.0);
            if ui
                .add(FfButton::primary("Adicionar fontes").small())
                .clicked()
            {
                on_command(AppCommand::OpenLearnSourcePicker {
                    plan_id: plan_id.clone(),
                });
            }
        });
        ui.add_space(10.0);
    }

    let Some(ref mut pack) = state.learn_study_pack else {
        ui.label(
            RichText::new("Clique em \"Gerar Material\" no topo para montar o guia e as lições.")
                .small()
                .color(tokens.text_secondary),
        );
        return;
    };

    if !pack.study_guide_markdown.trim().is_empty() {
        let dark_mode = ui.visuals().dark_mode;
        let guide_id =
            kestrel_core::domain::MessageId::new(format!("learn-guide-{}", plan_id.as_str()));
        let guide_rev = u64::from(pack.plan.revision.max(1));
        let header_resp = egui::CollapsingHeader::new(
            RichText::new("Guia de estudo")
                .small()
                .strong()
                .color(tokens.text_primary),
        )
        .id_salt(("kestrel_learn_guide", plan_id.as_str()))
        .open(Some(state.learn_guide_expanded))
        .show(ui, |ui| {
            let wrap_w = ui.available_width().max(160.0);
            let md_style = MarkdownRenderStyle {
                dark_mode,
                font_scale: (font_scale * 0.92).clamp(0.8, 1.4),
                wrap_width: wrap_w,
            };
            let md_resp = md_cache.render_message(
                ui,
                tokens,
                &guide_id,
                guide_rev,
                &pack.study_guide_markdown,
                md_style,
            );
            if let Some(url) = md_resp.opened_url {
                on_command(AppCommand::OpenExternalUrl { url });
            }
        });
        if header_resp.header_response.clicked() {
            state.learn_guide_expanded = !state.learn_guide_expanded;
        }
        ui.add_space(8.0);
    }

    let total = pack.plan.steps.len().max(1);
    let mastered = pack
        .node_meta
        .iter()
        .filter(|m| m.mastery_state == MasteryState::Mastered)
        .count();
    let current = (mastered + 1).min(total);
    let progress_label = if mastered == total && total > 0 {
        format!("Todas as {total} lições concluídas")
    } else {
        format!(
            "Lição {current} de {} ({mastered} concluídas)",
            pack.plan.steps.len()
        )
    };
    ui.label(
        RichText::new(progress_label)
            .small()
            .strong()
            .color(tokens.text_primary),
    );
    ui.add_space(4.0);
    ui.add(
        ProgressBar::new(mastered as f32 / total as f32)
            .desired_height(6.0)
            .fill(tokens.accent_primary),
    );
    ui.add_space(10.0);

    let mut mark_done_id: Option<String> = None;
    let mut study_prompt: Option<(String, String)> = None;
    for step in &pack.plan.steps {
        let meta = pack.node_meta.iter().find(|m| m.task_id == step.id);
        let (kind_lbl, mastery, color) = match meta {
            Some(m) => {
                let c = match m.mastery_state {
                    MasteryState::Mastered => tokens.status_ok,
                    MasteryState::InProgress => tokens.status_warn,
                    MasteryState::Available => tokens.accent_primary,
                    MasteryState::Locked => tokens.text_muted,
                };
                (m.node_kind.label(), m.mastery_state, c)
            }
            None => (
                LearnNodeKind::Concept.label(),
                MasteryState::Locked,
                tokens.text_muted,
            ),
        };
        let is_selected = state.learn_selected_lesson_id.as_deref() == Some(step.id.as_str());
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(is_selected, format!("{}. {}", step.order, step.title))
                    .clicked()
                {
                    state.learn_selected_lesson_id = Some(step.id.clone());
                }
                status_badge(ui, mastery.label(), color, tokens);
            });
            ui.label(RichText::new(kind_lbl).small().color(tokens.text_muted));
            // Raw DAG IDs & deps remain hidden unless Advanced Mode is enabled.
            if state.settings.advanced_mode {
                ui.label(
                    RichText::new(format!("id={} deps={:?}", step.id, step.depends_on))
                        .small()
                        .monospace()
                        .color(tokens.text_muted),
                );
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                if ui
                    .add(FfButton::new("Estudar esta lição").small())
                    .clicked()
                {
                    study_prompt = Some((step.id.clone(), step.title.clone()));
                }
                if mastery != MasteryState::Mastered
                    && ui
                        .add(FfButton::ghost("Marcar concluída").small())
                        .clicked()
                {
                    mark_done_id = Some(step.id.clone());
                }
            });
        });
        ui.add_space(6.0);
    }

    if let Some(id) = mark_done_id {
        if let Some(m) = pack.node_meta.iter_mut().find(|m| m.task_id == id) {
            m.mastery_state = MasteryState::Mastered;
            m.attempts = m.attempts.saturating_add(1);
            m.last_verified_at = Some(now_unix_secs());
        }
        unlock_ready_learn_nodes(&pack.plan, &mut pack.node_meta);
        on_command(AppCommand::UpdateLearnProgress {
            plan_id: plan_id.clone(),
            node_meta: pack.node_meta.clone(),
        });
    }

    let mastered_after = pack
        .node_meta
        .iter()
        .filter(|m| m.mastery_state == MasteryState::Mastered)
        .count();
    let mut trigger_regenerate = false;
    let mut deep_dive_prompt: Option<String> = None;
    if !pack.plan.steps.is_empty() && mastered_after == pack.plan.steps.len() {
        ui.add_space(6.0);
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Trilha concluída!")
                    .strong()
                    .color(tokens.status_ok),
            );
            ui.label(
                RichText::new(
                    "Você concluiu todas as lições deste caderno. Escolha como continuar:",
                )
                .small()
                .color(tokens.text_secondary),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                if ui
                    .add(FfButton::primary("Revisar Flashcards").small())
                    .clicked()
                {
                    state.learn_sidebar_tab = LearnSidebarTab::Flashcards;
                }
                if ui.add(FfButton::new("Fazer Quiz").small()).clicked() {
                    state.learn_sidebar_tab = LearnSidebarTab::Quiz;
                }
                if ui
                    .add(FfButton::ghost("Aprofundar no tutor").small())
                    .clicked()
                {
                    deep_dive_prompt = Some(format!(
                        "Concluí todas as lições do caderno \"{}\". Monte uma revisão integradora com os conceitos mais difíceis e um desafio prático avançado baseado nas fontes anexadas.",
                        pack.plan.title
                    ));
                }
                if ui
                    .add(FfButton::ghost("Gerar novo material").small())
                    .clicked()
                {
                    trigger_regenerate = true;
                }
            });
        });
    }
    if trigger_regenerate {
        let (provider_id, model_id) = match state.selected_model.clone() {
            Some((p, m)) => (Some(p), Some(m)),
            None => (None, None),
        };
        let scope = SourceScope::new(plan_id.clone(), true, sources.to_vec());
        state.learn_generating_material = true;
        state.learn_status_notice = Some("Gerando novo material de estudo…".to_owned());
        on_command(AppCommand::GenerateLearnStudyPack {
            plan_id: plan_id.clone(),
            topic: pack.plan.title.clone(),
            scope,
            provider_id,
            model_id,
            language: state.learn_output_language,
        });
    }
    if let Some(prompt) = deep_dive_prompt {
        send_learn_tutor_prompt(state, prompt, on_command);
    }

    ui.add_space(8.0);
    egui::CollapsingHeader::new(
        RichText::new("Mapa conceitual")
            .small()
            .color(tokens.text_secondary),
    )
    .id_salt(("kestrel_learn_guide_map", plan_id.as_str()))
    .default_open(false)
    .show(ui, |ui| {
        render_mapa_tab(ui, state, sources, tokens, font_scale);
    });

    if let Some((lesson_id, lesson_title)) = study_prompt {
        state.learn_selected_lesson_id = Some(lesson_id);
        let prompt = format!(
            "Quero estudar a lição \"{lesson_title}\". Explique de forma guiada e me faça uma pergunta rápida para verificar se entendi."
        );
        send_learn_tutor_prompt(state, prompt, on_command);
    }
}

fn render_mapa_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    sources: &[SourceRef],
    tokens: &ThemeTokens,
    font_scale: f32,
) {
    let Some(ref pack) = state.learn_study_pack else {
        ui.label(
            RichText::new("Gere o material para visualizar o mapa conceitual.")
                .small()
                .color(tokens.text_secondary),
        );
        return;
    };

    ui.horizontal(|ui| {
        if ui.add(FfButton::ghost("−").small()).clicked() {
            state.learn_map_zoom = (state.learn_map_zoom - 0.15).clamp(0.65, 1.8);
        }
        ui.label(
            RichText::new(format!("{:.0}%", state.learn_map_zoom * 100.0))
                .small()
                .color(tokens.text_secondary),
        );
        if ui.add(FfButton::ghost("+").small()).clicked() {
            state.learn_map_zoom = (state.learn_map_zoom + 0.15).clamp(0.65, 1.8);
        }
        if ui.add(FfButton::ghost("Reset").small()).clicked() {
            state.learn_map_zoom = 1.0;
            state.learn_map_pan = [0.0, 0.0];
        }
    });
    ui.add_space(6.0);

    resource_card_frame(tokens).show(ui, |ui| {
        let zoom = state.learn_map_zoom.clamp(0.65, 1.8);
        let node_w = ((ui.available_width() - 16.0) * zoom).clamp(140.0, 340.0);
        let node_h = 38.0 * zoom;
        let gap_y = 22.0 * zoom;
        let total_h = (pack.plan.steps.len() as f32 * node_h
            + pack.plan.steps.len().saturating_sub(1) as f32 * gap_y
            + 20.0)
            .max(120.0);

        let (canvas_rect, drag_resp) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), total_h),
            Sense::click_and_drag(),
        );
        if drag_resp.dragged() {
            let d = drag_resp.drag_delta();
            state.learn_map_pan[0] = (state.learn_map_pan[0] + d.x).clamp(-160.0, 160.0);
            state.learn_map_pan[1] = (state.learn_map_pan[1] + d.y).clamp(-160.0, 160.0);
        }

        let painter = ui.painter_at(canvas_rect);
        let center_x = canvas_rect.center().x + state.learn_map_pan[0];
        let click_pos = drag_resp
            .clicked()
            .then(|| drag_resp.interact_pointer_pos())
            .flatten();

        for (i, step) in pack.plan.steps.iter().enumerate() {
            let mastery = pack
                .node_meta
                .iter()
                .find(|m| m.task_id == step.id)
                .map_or(MasteryState::Locked, |m| m.mastery_state);
            let y = canvas_rect.top() + 10.0 + state.learn_map_pan[1] + i as f32 * (node_h + gap_y);
            let rect = Rect::from_center_size(
                Pos2::new(center_x, y + node_h * 0.5),
                Vec2::new(node_w, node_h),
            );
            if let Some(pos) = click_pos
                && rect.contains(pos)
            {
                state.learn_selected_lesson_id = Some(step.id.clone());
            }
            let selected = state.learn_selected_lesson_id.as_deref() == Some(step.id.as_str());
            let (fill, stroke_col) = match (selected, mastery) {
                (true, _) => (
                    ThemeTokens::surface_selected(ui.visuals().dark_mode),
                    tokens.accent_primary,
                ),
                (_, MasteryState::Mastered) => (
                    Color32::from_rgba_unmultiplied(
                        tokens.status_ok.r(),
                        tokens.status_ok.g(),
                        tokens.status_ok.b(),
                        28,
                    ),
                    tokens.status_ok,
                ),
                (_, MasteryState::Available) => (
                    Color32::from_rgba_unmultiplied(
                        tokens.accent_primary.r(),
                        tokens.accent_primary.g(),
                        tokens.accent_primary.b(),
                        28,
                    ),
                    tokens.accent_primary,
                ),
                _ => (tokens.bg_input, tokens.border_subtle),
            };
            painter.rect(
                rect,
                CornerRadius::same(9),
                fill,
                Stroke::new(if selected { 1.8 } else { 1.2 }, stroke_col),
                StrokeKind::Inside,
            );
            let short = if step.title.chars().count() > 28 {
                format!("{}…", step.title.chars().take(27).collect::<String>())
            } else {
                step.title.clone()
            };
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                short,
                FontId::proportional((12.0 * font_scale * zoom).clamp(9.0, 20.0)),
                tokens.text_primary,
            );
            if i + 1 < pack.plan.steps.len() {
                let p0 = Pos2::new(center_x, rect.bottom());
                let p1 = Pos2::new(center_x, rect.bottom() + gap_y);
                painter.line_segment([p0, p1], Stroke::new(1.4, tokens.border_control));
            }
        }
    });

    if !sources.is_empty() {
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "Fontes: {}",
                sources
                    .iter()
                    .map(|s| s.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .small()
            .color(tokens.text_muted),
        );
    }

    ui.add_space(6.0);
    egui::CollapsingHeader::new(
        RichText::new("Mostrar código Mermaid")
            .small()
            .color(tokens.text_muted),
    )
    .id_salt("kestrel_learn_ws_mermaid")
    .show(ui, |ui| {
        ui.label(
            RichText::new(&pack.concept_map_mermaid)
                .small()
                .monospace()
                .color(tokens.text_secondary),
        );
    });
}

fn render_flashcards_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let Some(ref mut pack) = state.learn_study_pack else {
        ui.label(
            RichText::new("Gere o material para revisar flashcards.")
                .small()
                .color(tokens.text_secondary),
        );
        return;
    };
    if pack.flashcards.is_empty() {
        ui.label(
            RichText::new("Sem flashcards neste caderno.")
                .small()
                .color(tokens.text_muted),
        );
        return;
    }
    if ui.input(|i| i.key_pressed(Key::Space)) && !ui.ctx().egui_wants_keyboard_input() {
        state.learn_flashcard_flipped = !state.learn_flashcard_flipped;
    }
    let idx = state
        .learn_active_flashcard_idx
        .min(pack.flashcards.len() - 1);
    let total = pack.flashcards.len();
    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("Cartão {} de {total}", idx + 1))
                    .strong()
                    .color(tokens.text_primary),
            );
            status_badge(
                ui,
                &pack.flashcards[idx].source_ref,
                tokens.accent_primary,
                tokens,
            );
        });
        ui.add_space(8.0);
        let body = if state.learn_flashcard_flipped {
            &pack.flashcards[idx].back
        } else {
            &pack.flashcards[idx].front
        };
        ui.label(RichText::new(body).color(tokens.text_primary));
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(
                    FfButton::new(if state.learn_flashcard_flipped {
                        "Ver pergunta"
                    } else {
                        "Ver resposta (Espaço)"
                    })
                    .small(),
                )
                .clicked()
            {
                state.learn_flashcard_flipped = !state.learn_flashcard_flipped;
            }
            if state.learn_flashcard_flipped {
                let now = now_unix_secs();
                for (lbl, q) in [
                    ("Again", ReviewQuality::Again),
                    ("Hard", ReviewQuality::Hard),
                    ("Good", ReviewQuality::Good),
                    ("Easy", ReviewQuality::Easy),
                ] {
                    if ui.add(FfButton::ghost(lbl).small()).clicked() {
                        schedule_next_review(&mut pack.flashcards[idx], q, now);
                        on_command(AppCommand::ReviewLearnFlashcard {
                            card: pack.flashcards[idx].clone(),
                        });
                        state.learn_active_flashcard_idx = (idx + 1) % total;
                        state.learn_flashcard_flipped = false;
                    }
                }
            }
        });
    });
}

fn render_quiz_tab(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    let questions = state
        .learn_study_pack
        .as_ref()
        .map(|pack| build_quiz_from_flashcards(&pack.flashcards))
        .unwrap_or_default();

    if questions.is_empty() {
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Quiz ainda não disponível")
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Adicione suas fontes e clique em \"Gerar Material\" para criar perguntas reais a partir do conteúdo do caderno.",
                )
                .small()
                .color(tokens.text_secondary),
            );
        });
        return;
    }

    let total = questions.len();
    let idx = state.learn_quiz_idx.min(total - 1);
    let q = &questions[idx];

    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("Pergunta {} de {total}", idx + 1))
                    .small()
                    .strong()
                    .color(tokens.text_secondary),
            );
            if !q.source_ref.trim().is_empty() {
                status_badge(ui, &q.source_ref, tokens.accent_primary, tokens);
            }
            if state.learn_quiz_score > 0 {
                ui.label(
                    RichText::new(format!("Acertos: {}", state.learn_quiz_score))
                        .small()
                        .color(tokens.status_ok),
                );
            }
        });
        ui.add_space(8.0);
        ui.label(RichText::new(&q.prompt).strong().color(tokens.text_primary));
        ui.add_space(8.0);
        for (opt_idx, opt) in q.options.iter().enumerate() {
            let letter = (b'A' + opt_idx as u8) as char;
            let chosen = state.learn_quiz_selected == Some(opt_idx);
            if ui.radio(chosen, format!("{letter}) {opt}")).clicked() {
                state.learn_quiz_selected = Some(opt_idx);
                state.learn_quiz_feedback = None;
            }
        }
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
            if state.learn_quiz_feedback.is_none() {
                let verify = ui.add_enabled(
                    state.learn_quiz_selected.is_some(),
                    FfButton::primary("Verificar").small(),
                );
                if verify.clicked()
                    && let Some(sel) = state.learn_quiz_selected
                {
                    let res = grade_multiple_choice(sel, q.correct_index);
                    if res.passed {
                        state.learn_quiz_score = state.learn_quiz_score.saturating_add(1);
                    }
                    state.learn_quiz_feedback = Some((res.passed, res.feedback));
                }
            } else {
                let next_lbl = if idx + 1 < total {
                    "Próxima pergunta"
                } else {
                    "Refazer quiz"
                };
                if ui.add(FfButton::primary(next_lbl).small()).clicked() {
                    if idx + 1 < total {
                        state.learn_quiz_idx = idx + 1;
                    } else {
                        state.learn_quiz_idx = 0;
                        state.learn_quiz_score = 0;
                    }
                    state.learn_quiz_selected = None;
                    state.learn_quiz_feedback = None;
                }
            }
        });
        if let Some((ok, ref fb)) = state.learn_quiz_feedback {
            ui.add_space(8.0);
            status_badge(
                ui,
                if ok { "Correto" } else { "Revise" },
                if ok {
                    tokens.status_ok
                } else {
                    tokens.status_error
                },
                tokens,
            );
            ui.label(RichText::new(fb).small().color(tokens.text_secondary));
        }
    });
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}
