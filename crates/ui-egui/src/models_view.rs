//! Passive Models catalog view: Installed / Loaded / Available browsing, search & filter,
//! streaming pull progress + pause/resume/cancel, confirmed deletion, load/unload, and
//! per-model Options Drawer using server-discovered open backends.

use egui::{
    Align, Button, Color32, ComboBox, CornerRadius, Frame, Layout, Margin, ProgressBar, RichText,
    Role, Stroke, TextEdit, Ui, WidgetInfo,
};
use kestrel_core::domain::{
    CapabilitySupport, DownloadAction, LoadOptions, ModelInfo, ModelListFilter, ModelLoadState,
    ProviderId, ProviderKind, PullRequest, build_pull_request_from_variant,
    parse_huggingface_pull_request, parse_huggingface_repo_id,
};
use kestrel_core::events::AppCommand;

use crate::state::{ModelPullUiState, ModelsFilterTab, UiViewState};
use crate::theme::ThemeTokens;

/// Renders the M4 Models catalog, pull progress controls, and per-model Options Drawer.
pub fn render_models_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let dark_mode = ui.visuals().dark_mode;
    let provider_id = state.models_active_provider_id();
    let is_lemonade = state
        .providers
        .get(&provider_id)
        .is_none_or(|p| p.config.kind == ProviderKind::Lemonade);

    ui.horizontal_wrapped(|ui| {
        ui.heading(RichText::new("Models").color(tokens.text_primary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let refresh_label = if is_lemonade {
                "Refresh Catalog"
            } else {
                "Refresh Models"
            };
            let refresh_btn = ui.add(
                Button::new(RichText::new(refresh_label).color(tokens.text_primary))
                    .fill(tokens.bg_elevated)
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(8)),
            );
            refresh_btn
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Refresh models catalog"));
            if refresh_btn.clicked() {
                on_command(AppCommand::RefreshModels {
                    provider_id: provider_id.clone(),
                    filter: if is_lemonade {
                        ModelListFilter::AllCatalog
                    } else {
                        ModelListFilter::InstalledOnly
                    },
                });
                if is_lemonade {
                    on_command(AppCommand::FetchSystemInfo {
                        provider_id: provider_id.clone(),
                    });
                }
            }
            if is_lemonade {
                ui.add_space(6.0);
                let hf_btn = ui.add(
                    Button::new(RichText::new("Install from Hugging Face").color(
                        if state.hf_install_open {
                            tokens.accent_text
                        } else {
                            tokens.text_primary
                        },
                    ))
                    .fill(if state.hf_install_open {
                        tokens.accent_primary
                    } else {
                        tokens.bg_elevated
                    })
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(8)),
                );
                hf_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        "Install custom GGUF model from Hugging Face",
                    )
                });
                if hf_btn.clicked() {
                    state.hf_install_open = !state.hf_install_open;
                    state.hf_install_error = None;
                }
            }
        });
    });
    ui.add_space(4.0);
    ui.label(
        RichText::new(if is_lemonade {
            "Browse local and catalog models, download with live progress, and tune per-model runtime options."
        } else {
            "Browse discovered and manual models for this provider and configure per-model context, sampling, and capability overrides."
        })
        .color(tokens.text_secondary),
    );
    ui.add_space(10.0);

    // Multi-provider switcher strip when more than 1 enabled provider exists.
    let mut enabled_providers: Vec<(ProviderId, String, ProviderKind)> = state
        .providers
        .values()
        .filter(|p| p.config.enabled)
        .map(|p| {
            (
                p.config.id.clone(),
                p.config.display_name.clone(),
                p.config.kind,
            )
        })
        .collect();
    if enabled_providers.len() > 1 {
        enabled_providers
            .sort_by_key(|(id, _, kind)| (*kind != ProviderKind::Lemonade, id.as_str().to_owned()));
        ui.horizontal_wrapped(|ui| {
            for (pid, name, kind) in enabled_providers {
                let selected = pid == provider_id;
                let btn = ui.add(
                    Button::new(RichText::new(&name).color(if selected {
                        tokens.text_primary
                    } else {
                        tokens.text_secondary
                    }))
                    .fill(if selected {
                        ThemeTokens::surface_selected(dark_mode)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(8)),
                );
                btn.widget_info(|| {
                    WidgetInfo::selected(
                        Role::Tab,
                        true,
                        selected,
                        format!("Models provider: {name}"),
                    )
                });
                if btn.clicked() && !selected {
                    state.models_selected_provider_id = Some(pid.clone());
                    on_command(AppCommand::RefreshModels {
                        provider_id: pid,
                        filter: if kind == ProviderKind::Lemonade {
                            ModelListFilter::AllCatalog
                        } else {
                            ModelListFilter::InstalledOnly
                        },
                    });
                }
            }
        });
        ui.add_space(10.0);
    }

    // Filter tabs (Lemonade catalog only) + Search bar.
    ui.horizontal_wrapped(|ui| {
        if is_lemonade {
            for (tab, label) in [
                (ModelsFilterTab::All, "All"),
                (ModelsFilterTab::Installed, "Installed"),
                (ModelsFilterTab::Loaded, "Loaded"),
            ] {
                let selected = state.models_filter == tab;
                let btn = ui.add(
                    Button::new(RichText::new(label).color(if selected {
                        tokens.text_primary
                    } else {
                        tokens.text_secondary
                    }))
                    .fill(if selected {
                        tokens.accent_tint(dark_mode)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(Stroke::new(
                        if selected { 1.5 } else { 1.0 },
                        if selected {
                            tokens.accent_primary
                        } else {
                            tokens.border_subtle
                        },
                    ))
                    .corner_radius(CornerRadius::same(8)),
                );
                btn.widget_info(|| {
                    WidgetInfo::selected(
                        Role::Tab,
                        true,
                        selected,
                        format!("Filter models: {label}"),
                    )
                });
                if btn.clicked() {
                    state.models_filter = tab;
                }
            }

            ui.add_space(8.0);
        }
        let search = ui.add(
            TextEdit::singleline(&mut state.models_search_query)
                .id_salt("kestrel_models_search")
                .desired_width(
                    ui.available_width()
                        .clamp(120.0, 420.0)
                        .min(ui.available_width()),
                )
                .hint_text("Search models, recipes, labels…"),
        );
        search.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Search models"));
    });

    ui.add_space(12.0);

    // Optional Install from Hugging Face card for custom GGUF models (`user.*` namespace).
    if is_lemonade && state.hf_install_open {
        render_huggingface_install_card(ui, state, tokens, &provider_id, on_command);
        ui.add_space(12.0);
    }

    // Active pulls for custom models not yet listed in provider.models (e.g. fresh Hugging Face downloads).
    if is_lemonade {
        let orphan_pulls: Vec<(kestrel_core::domain::ModelId, ModelPullUiState)> = state
            .active_pulls
            .iter()
            .filter(|((pid, mid), _)| {
                pid == &provider_id
                    && !state
                        .providers
                        .get(&provider_id)
                        .is_some_and(|p| p.models.iter().any(|m| &m.id == mid))
            })
            .map(|((_, mid), st)| (mid.clone(), st.clone()))
            .collect();
        for (mid, pull) in orphan_pulls {
            render_custom_pull_progress_card(ui, tokens, &provider_id, &mid, &pull, on_command);
            ui.add_space(8.0);
        }
    }

    // Optional per-model Options Drawer above the catalog list when opened.
    if state.model_options_drawer.is_some() {
        render_model_options_drawer(ui, state, tokens, on_command);
        ui.add_space(12.0);
    }

    // Offline hint if selected provider is unreachable.
    if let Some(provider) = state.providers.get(&provider_id)
        && let Some(hint) = provider.unreachable_hint()
    {
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.status_warn))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(if is_lemonade {
                        "Lemonade Server is offline"
                    } else {
                        "Remote provider is unreachable"
                    })
                    .strong()
                    .color(tokens.status_warn),
                );
                ui.add_space(4.0);
                ui.label(RichText::new(hint).small().color(tokens.text_secondary));
            });
        ui.add_space(12.0);
    }

    // Collect filtered models snapshot (zero borrow conflicts while mutating state on clicks).
    let query = state.models_search_query.trim().to_ascii_lowercase();
    let rows: Vec<CatalogRow> = state
        .providers
        .get(&provider_id)
        .map(|provider| {
            provider
                .models
                .iter()
                .filter_map(|model| {
                    let is_loaded = is_lemonade && provider.is_model_loaded(&model.id);
                    let is_installed = !is_lemonade || model.downloaded || is_loaded;
                    let matches_tab = if !is_lemonade {
                        true
                    } else {
                        match state.models_filter {
                            ModelsFilterTab::All => true,
                            ModelsFilterTab::Installed => is_installed,
                            ModelsFilterTab::Loaded => is_loaded,
                        }
                    };
                    if !matches_tab {
                        return None;
                    }
                    if !query.is_empty() && !model_matches_query(model, &query) {
                        return None;
                    }
                    let key = (provider_id.clone(), model.id.clone());
                    Some(CatalogRow {
                        provider_id: provider_id.clone(),
                        is_lemonade,
                        model: model.clone(),
                        is_loaded,
                        is_installed,
                        is_busy: is_lemonade && provider.is_model_busy(&model.id),
                        load_state: if is_lemonade {
                            provider.model_load_state(&model.id).cloned()
                        } else {
                            None
                        },
                        pull_state: if is_lemonade {
                            state.active_pulls.get(&key).cloned()
                        } else {
                            None
                        },
                        reload_required: is_lemonade && state.reload_required_models.contains(&key),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    if rows.is_empty() {
        let has_active_filter = state.models_filter != ModelsFilterTab::All
            || !state.models_search_query.trim().is_empty();
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(if has_active_filter {
                        "No models match the current search or filter."
                    } else {
                        "No models listed yet. Click Refresh Catalog to fetch available models."
                    })
                    .color(tokens.text_secondary),
                );
                if has_active_filter {
                    ui.add_space(8.0);
                    let clear_btn = ui.add(fastframe_ui::Button::new("Clear filters").small());
                    clear_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Clear model search and filters")
                    });
                    if clear_btn.clicked() {
                        state.models_filter = ModelsFilterTab::All;
                        state.models_search_query.clear();
                    }
                }
            });
        return;
    }

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let total = rows.len();
            for (idx, row) in rows.iter().enumerate() {
                render_catalog_row(ui, state, tokens, row, on_command);
                if idx + 1 < total {
                    ui.separator();
                }
            }
        });
}

fn render_huggingface_install_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    provider_id: &ProviderId,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let _dark_mode = ui.visuals().dark_mode;
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Install from Hugging Face")
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(fastframe_ui::Button::new("Close").small()).clicked() {
                        state.hf_install_open = false;
                        state.hf_install_error = None;
                    }
                });
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Paste a Hugging Face repository URL or owner/repo (e.g. nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF or LiquidAI/LFM3-Omni-2B).",
                )
                .small()
                .color(tokens.text_secondary),
            );
            ui.add_space(10.0);

            let mut trigger_inspect = false;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Repository / URL").small().color(tokens.text_secondary));
                let repo_edit = ui.add(
                    TextEdit::singleline(&mut state.hf_repo_input)
                        .id_salt("kestrel_hf_repo_input")
                        .desired_width(ui.available_width().clamp(220.0, 440.0))
                        .hint_text("https://huggingface.co/nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF"),
                );
                repo_edit.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Hugging Face repository or URL")
                });
                if repo_edit.changed() {
                    // Clear stale inspection when the user edits the URL to a different repo.
                    let matches_inspected = state
                        .hf_variants_info
                        .as_ref()
                        .zip(parse_huggingface_repo_id(&state.hf_repo_input).ok())
                        .is_some_and(|(info, norm)| info.checkpoint.eq_ignore_ascii_case(&norm));
                    if !matches_inspected {
                        state.hf_variants_info = None;
                        state.hf_selected_variant_idx = 0;
                    }
                }
                if repo_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    trigger_inspect = true;
                }
                let inspect_label = if state.hf_inspecting {
                    "Inspecting…"
                } else {
                    "Inspect files"
                };
                let inspect_btn = ui.add_enabled(
                    !state.hf_inspecting && !state.hf_repo_input.trim().is_empty(),
                    Button::new(RichText::new(inspect_label).small().color(tokens.text_primary))
                        .fill(tokens.bg_input)
                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                        .corner_radius(CornerRadius::same(8)),
                );
                inspect_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        !state.hf_inspecting && !state.hf_repo_input.trim().is_empty(),
                        "Inspect repository variants and compatibility",
                    )
                });
                if inspect_btn.clicked() {
                    trigger_inspect = true;
                }
            });
            if trigger_inspect {
                match parse_huggingface_repo_id(&state.hf_repo_input) {
                    Ok(norm) => {
                        state.hf_inspecting = true;
                        state.hf_install_error = None;
                        on_command(AppCommand::InspectPullVariants {
                            provider_id: provider_id.clone(),
                            repo_or_url: norm,
                            source: None,
                        });
                    }
                    Err(msg) => {
                        state.hf_install_error = Some(msg);
                    }
                }
            }
            ui.add_space(8.0);

            // Discovered variants selector from live `GET /v1/pull/variants` (supports BF16, F16,
            // sharded GGUF, community quants, ONNX RyzenAI, Omni collections, and mmproj files).
            let mut inspected_preview: Option<PullRequest> = None;
            if let Some(info) = state.hf_variants_info.clone() {
                if !info.variants.is_empty() {
                    if state.hf_selected_variant_idx >= info.variants.len() {
                        state.hf_selected_variant_idx = 0;
                    }
                    let current = &info.variants[state.hf_selected_variant_idx];
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Discovered variant")
                                .small()
                                .color(tokens.text_secondary),
                        );
                        let selected_text = format!(
                            "{} ({}{})",
                            current.name,
                            format_bytes_human(current.size_bytes),
                            if current.sharded { ", sharded" } else { "" }
                        );
                        let combo = ComboBox::from_id_salt("kestrel_hf_discovered_variant_combo")
                            .selected_text(selected_text)
                            .width(280.0)
                            .show_ui(ui, |ui| {
                                for (idx, var) in info.variants.iter().enumerate() {
                                    let label = format!(
                                        "{} — {}{}",
                                        var.name,
                                        format_bytes_human(var.size_bytes),
                                        if var.sharded { " (sharded)" } else { "" }
                                    );
                                    if ui
                                        .selectable_label(
                                            idx == state.hf_selected_variant_idx,
                                            label,
                                        )
                                        .clicked()
                                    {
                                        state.hf_selected_variant_idx = idx;
                                        state.hf_quant_input = var.name.clone();
                                    }
                                }
                            });
                        combo.response.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::ComboBox,
                                true,
                                "Select discovered model variant",
                            )
                        });
                    });
                    if let Some(sel) = info.variants.get(state.hf_selected_variant_idx) {
                        // Warn cleanly when a BF16/large variant approaches or exceeds detected VRAM.
                        if let Some(vram_bytes) = state
                            .hardware
                            .system_info
                            .as_ref()
                            .and_then(|s| s.gpus.first())
                            .and_then(|g| g.vram_bytes)
                        {
                            let vram_gb = vram_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                            let file_gb = sel.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                            if file_gb > vram_gb * 0.88 {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Note: {} is {:.1} GiB vs. {:.1} GiB GPU VRAM; expect partial CPU offload or pick a smaller quant if available.",
                                        sel.name, file_gb, vram_gb
                                    ))
                                    .small()
                                    .color(tokens.status_warn),
                                );
                            }
                        }
                    }
                    if !info.mmproj_files.is_empty() {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("Vision projector (mmproj)")
                                    .small()
                                    .color(tokens.text_secondary),
                            );
                            let selected_mmproj = if state.hf_mmproj_input.trim().is_empty() {
                                "None"
                            } else {
                                state.hf_mmproj_input.trim()
                            };
                            ComboBox::from_id_salt("kestrel_hf_mmproj_combo")
                                .selected_text(selected_mmproj)
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_label(
                                            state.hf_mmproj_input.trim().is_empty(),
                                            "None",
                                        )
                                        .clicked()
                                    {
                                        state.hf_mmproj_input.clear();
                                    }
                                    for mm in &info.mmproj_files {
                                        if ui
                                            .selectable_label(state.hf_mmproj_input == *mm, mm)
                                            .clicked()
                                        {
                                            state.hf_mmproj_input = mm.clone();
                                        }
                                    }
                                });
                        });
                    }
                    ui.add_space(6.0);
                }
                let chosen = info.variants.get(state.hf_selected_variant_idx);
                inspected_preview = Some(build_pull_request_from_variant(
                    &info,
                    chosen,
                    &state.hf_custom_name_input,
                    (!state.hf_mmproj_input.trim().is_empty())
                        .then_some(state.hf_mmproj_input.as_str()),
                    &state.hf_recipe_input,
                ));
            }

            // Recipe selector (open strings from live `/system-info` + Auto detection).
            let mut recipe_presets: Vec<String> = state
                .hardware
                .system_info
                .as_ref()
                .map(|info| {
                    info.recipes
                        .iter()
                        .map(|r| r.recipe.as_str().to_owned())
                        .collect()
                })
                .unwrap_or_default();
            if recipe_presets.is_empty() {
                recipe_presets = vec![
                    "llamacpp".to_owned(),
                    "transformers".to_owned(),
                    "flm".to_owned(),
                ];
            }

            let preview = if let Some(req) = inspected_preview.clone() {
                Ok(req)
            } else {
                parse_huggingface_pull_request(
                    &state.hf_repo_input,
                    &state.hf_quant_input,
                    &state.hf_custom_name_input,
                    &state.hf_recipe_input,
                )
                .map(|mut req| {
                    let mm = state.hf_mmproj_input.trim();
                    if !mm.is_empty() {
                        req.mmproj = Some(mm.to_owned());
                    }
                    req
                })
            };
            let resolved_is_llamacpp = preview
                .as_ref()
                .ok()
                .and_then(|req| req.recipe.as_ref())
                .is_none_or(|r| r.as_str().eq_ignore_ascii_case("llamacpp"));

            egui::CollapsingHeader::new(
                RichText::new("Advanced options")
                    .small()
                    .color(tokens.text_secondary),
            )
            .id_salt("kestrel_hf_advanced_options")
            .default_open(state.settings.advanced_mode)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Recipe").small().color(tokens.text_secondary));
                    let selected_recipe = if state.hf_recipe_input.trim().is_empty() {
                        "Auto".to_owned()
                    } else {
                        state.hf_recipe_input.trim().to_owned()
                    };
                    egui::ComboBox::from_id_salt("kestrel_hf_recipe_combo")
                        .selected_text(&selected_recipe)
                        .width(160.0)
                        .show_ui(ui, |ui| {
                            let auto_active = state.hf_recipe_input.trim().is_empty();
                            if ui.selectable_label(auto_active, "Auto").clicked() {
                                state.hf_recipe_input.clear();
                            }
                            for preset in &recipe_presets {
                                let active = state.hf_recipe_input.trim().eq_ignore_ascii_case(preset);
                                if ui.selectable_label(active, preset).clicked() {
                                    state.hf_recipe_input = preset.clone();
                                }
                            }
                        });
                    let recipe_edit = ui.add(
                        TextEdit::singleline(&mut state.hf_recipe_input)
                            .id_salt("kestrel_hf_recipe_input")
                            .desired_width(120.0)
                            .hint_text("Auto"),
                    );
                    recipe_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Lemonade recipe override")
                    });
                });
                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(if resolved_is_llamacpp {
                            "Quantization"
                        } else {
                            "Variant (optional)"
                        })
                        .small()
                        .color(tokens.text_secondary),
                    );
                    let quant_edit = ui.add(
                        TextEdit::singleline(&mut state.hf_quant_input)
                            .id_salt("kestrel_hf_quant_input")
                            .desired_width(120.0)
                            .hint_text(if resolved_is_llamacpp {
                                "Q4_K_M"
                            } else {
                                "None"
                            }),
                    );
                    quant_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Model variant or quantization")
                    });
                    if resolved_is_llamacpp {
                        egui::ComboBox::from_id_salt("kestrel_hf_quant_combo")
                            .selected_text(if state.hf_quant_input.trim().is_empty() {
                                "Preset"
                            } else {
                                state.hf_quant_input.trim()
                            })
                            .width(110.0)
                            .show_ui(ui, |ui| {
                                for preset in [
                                    "Q4_K_M",
                                    "UD-Q4_K_XL",
                                    "Q4_K_XL",
                                    "Q4_0",
                                    "IQ4_XS",
                                    "Q5_K_M",
                                    "Q6_K",
                                    "Q8_0",
                                    "BF16",
                                    "F16",
                                    "F32",
                                ] {
                                    let active =
                                        state.hf_quant_input.trim().eq_ignore_ascii_case(preset);
                                    if ui.selectable_label(active, preset).clicked() {
                                        state.hf_quant_input = preset.to_owned();
                                    }
                                }
                            });
                    }
                });
                ui.add_space(6.0);

                if resolved_is_llamacpp {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("mmproj file (optional)")
                                .small()
                                .color(tokens.text_secondary),
                        );
                        let mmproj_edit = ui.add(
                            TextEdit::singleline(&mut state.hf_mmproj_input)
                                .id_salt("kestrel_hf_mmproj_input")
                                .desired_width(220.0)
                                .hint_text("mmproj-model-f16.gguf"),
                        );
                        mmproj_edit.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::TextInput,
                                true,
                                "Optional multimodal projector GGUF filename",
                            )
                        });
                    });
                    ui.add_space(6.0);
                }

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Custom name (optional)")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let name_edit = ui.add(
                        TextEdit::singleline(&mut state.hf_custom_name_input)
                            .id_salt("kestrel_hf_custom_name_input")
                            .desired_width(220.0)
                            .hint_text("Auto (user.<repo>)"),
                    );
                    name_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Custom model name")
                    });
                });
            });
            ui.add_space(8.0);

            let preview = if let Some(req) = inspected_preview {
                Ok(req)
            } else {
                parse_huggingface_pull_request(
                    &state.hf_repo_input,
                    &state.hf_quant_input,
                    &state.hf_custom_name_input,
                    &state.hf_recipe_input,
                )
                .map(|mut req| {
                    let mm = state.hf_mmproj_input.trim();
                    if !mm.is_empty() {
                        req.mmproj = Some(mm.to_owned());
                    }
                    req
                })
            };
            if let Ok(ref req) = preview {
                let recipe_lbl = req
                    .recipe
                    .as_ref()
                    .map(|r| r.as_str())
                    .unwrap_or("auto");
                let summary = if state.settings.advanced_mode {
                    format!(
                        "Registers as {} (checkpoint {}, recipe {recipe_lbl})",
                        req.model_id,
                        req.checkpoint.as_deref().unwrap_or("")
                    )
                } else {
                    format!("Will install as {}", req.model_id)
                };
                ui.label(RichText::new(summary).small().color(tokens.text_muted));
                let repo_lower = state.hf_repo_input.to_ascii_lowercase();
                if recipe_lbl.eq_ignore_ascii_case("llamacpp")
                    && !repo_lower.contains("gguf")
                {
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "Note: repo name does not mention GGUF. For Safetensors repos switch Recipe to transformers (or use a -GGUF repo for llamacpp).",
                        )
                        .small()
                        .color(tokens.status_warn),
                    );
                }
                ui.add_space(8.0);
            }
            if let Some(ref err) = state.hf_install_error {
                ui.label(RichText::new(err).small().color(tokens.status_error));
                ui.add_space(6.0);
            }

            ui.horizontal(|ui| {
                let dl_btn = ui.add(
                    Button::new(
                        RichText::new("Download from Hugging Face")
                            .small()
                            .strong()
                            .color(tokens.accent_text),
                    )
                    .fill(tokens.accent_primary)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(8)),
                );
                dl_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Download Hugging Face model")
                });
                if dl_btn.clicked() {
                    match preview {
                        Ok(req) => {
                            let model_id = req.model_id.clone();
                            state.hf_install_error = None;
                            state.hf_install_open = false;
                            state.active_pulls.insert(
                                (provider_id.clone(), model_id),
                                ModelPullUiState {
                                    status: "starting".to_owned(),
                                    download_id: None,
                                    file: req.checkpoint.clone(),
                                    downloaded_bytes: None,
                                    total_bytes: None,
                                    percent: None,
                                    paused: false,
                                },
                            );
                            on_command(AppCommand::PullModel {
                                provider_id: provider_id.clone(),
                                request: req,
                            });
                        }
                        Err(msg) => {
                            state.hf_install_error = Some(msg);
                        }
                    }
                }
            });
        });
}

fn render_custom_pull_progress_card(
    ui: &mut Ui,
    tokens: &ThemeTokens,
    provider_id: &ProviderId,
    model_id: &kestrel_core::domain::ModelId,
    pull: &ModelPullUiState,
    on_command: &mut dyn FnMut(AppCommand),
) {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Downloading {model_id}"))
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let cancel_btn = ui.add(fastframe_ui::Button::new("Cancel").small());
                    if cancel_btn.clicked() {
                        on_command(AppCommand::CancelPull {
                            provider_id: provider_id.clone(),
                            model_id: model_id.clone(),
                        });
                    }
                });
            });
            ui.add_space(6.0);
            let frac = pull
                .percent
                .map(|p| (p / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let file_label = pull.file.as_deref().unwrap_or(&pull.status).to_owned();
            let pct_label = pull
                .percent
                .map(|pct| format!("{pct:.1}%"))
                .unwrap_or_else(|| pull.status.clone());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(file_label)
                        .small()
                        .color(tokens.text_secondary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(pct_label)
                            .small()
                            .strong()
                            .color(tokens.text_primary),
                    );
                });
            });
            ui.add_space(4.0);
            ui.add(
                ProgressBar::new(frac)
                    .fill(tokens.accent_primary)
                    .animate(pull.percent.is_none() && !pull.paused)
                    .desired_height(6.0)
                    .corner_radius(CornerRadius::same(3)),
            );
        });
}

struct CatalogRow {
    provider_id: ProviderId,
    is_lemonade: bool,
    model: ModelInfo,
    is_loaded: bool,
    is_installed: bool,
    is_busy: bool,
    load_state: Option<ModelLoadState>,
    pull_state: Option<ModelPullUiState>,
    reload_required: bool,
}

fn render_catalog_row(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    row: &CatalogRow,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let model_id = &row.model.id;
    let display = if row.model.display_name.trim().is_empty() {
        model_id.to_string()
    } else {
        row.model.display_name.clone()
    };

    ui.vertical(|ui| {
        ui.set_width(ui.available_width());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            // Left: model title, quiet status tag, and compact size/metadata on one row.
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&display).strong().color(tokens.text_primary));

                if row.is_lemonade {
                    if row.is_loaded {
                        badge_pill(ui, "Loaded", tokens.status_ok, tokens);
                    } else if row.is_installed {
                        badge_pill(ui, "Installed", tokens.text_secondary, tokens);
                    } else {
                        badge_pill(ui, "Available", tokens.text_muted, tokens);
                    }
                    if row.reload_required {
                        badge_pill(ui, "Reload to apply", tokens.status_warn, tokens);
                    }
                } else {
                    if let Some(ctx_len) = row.model.capabilities.context_length {
                        badge_pill(ui, &format!("{ctx_len} ctx"), tokens.text_secondary, tokens);
                    }
                    if row.model.capabilities.supports_assistant_prefill
                        == CapabilitySupport::Supported
                    {
                        badge_pill(ui, "Prefill", tokens.status_ok, tokens);
                    }
                    if row.model.capabilities.supports_extended_samplers
                        == CapabilitySupport::Supported
                    {
                        badge_pill(ui, "Ext. Samplers", tokens.status_ok, tokens);
                    }
                }

                let mut meta_parts = Vec::new();
                if let Some(size) = row.model.size_bytes {
                    meta_parts.push(format_bytes_human(size));
                }
                if state.settings.advanced_mode {
                    if let Some(ref recipe) = row.model.recipe {
                        meta_parts.push(format!("Recipe: {recipe}"));
                    }
                    if !row.model.labels.is_empty() {
                        meta_parts.push(row.model.labels.join(", "));
                    }
                }
                if !meta_parts.is_empty() {
                    ui.label(
                        RichText::new(meta_parts.join("  "))
                            .small()
                            .color(tokens.text_muted),
                    );
                }
            });

            // Right: primary action right-aligned on the same compact row (hidden while pulling).
            if row.pull_state.is_none() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if !row.is_installed {
                        let dl_btn = ui.add(
                            Button::new(
                                RichText::new("Download")
                                    .small()
                                    .strong()
                                    .color(tokens.accent_text),
                            )
                            .fill(tokens.accent_primary)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(8))
                            .min_size(egui::vec2(0.0, 26.0)),
                        );
                        dl_btn.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, format!("Download {model_id}"))
                        });
                        if dl_btn.clicked() {
                            state.active_pulls.insert(
                                (row.provider_id.clone(), model_id.clone()),
                                ModelPullUiState {
                                    status: "starting".to_owned(),
                                    download_id: None,
                                    file: None,
                                    downloaded_bytes: None,
                                    total_bytes: None,
                                    percent: None,
                                    paused: false,
                                },
                            );
                            on_command(AppCommand::PullModel {
                                provider_id: row.provider_id.clone(),
                                request: PullRequest::catalog(model_id.clone()),
                            });
                        }
                    } else {
                        if row.is_lemonade {
                            let del_btn = ui
                                .add_enabled(
                                    !row.is_busy,
                                    Button::new(
                                        RichText::new("Delete").small().color(tokens.status_error),
                                    )
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                                    .corner_radius(CornerRadius::same(8))
                                    .min_size(egui::vec2(0.0, 26.0)),
                                )
                                .on_disabled_hover_text(
                                    "Wait for model operation to finish before deleting",
                                );
                            if del_btn.has_focus() {
                                ui.painter().rect_stroke(
                                    del_btn.rect,
                                    CornerRadius::same(8),
                                    Stroke::new(2.0, tokens.focus_ring),
                                    egui::StrokeKind::Outside,
                                );
                            }
                            del_btn.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::Button,
                                    !row.is_busy,
                                    format!("Delete {model_id}"),
                                )
                            });
                            if del_btn.clicked() {
                                state.request_delete_model(
                                    row.provider_id.clone(),
                                    model_id.clone(),
                                );
                            }
                        }

                        let opts_btn = ui.add(
                            Button::new(
                                RichText::new("Options").small().color(tokens.text_primary),
                            )
                            .fill(tokens.bg_input)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(egui::vec2(0.0, 26.0)),
                        );
                        opts_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Options for {model_id}"),
                            )
                        });
                        if opts_btn.clicked() {
                            let mut cmds = Vec::new();
                            state.open_model_options(
                                row.provider_id.clone(),
                                model_id.clone(),
                                &mut cmds,
                            );
                            for cmd in cmds {
                                on_command(cmd);
                            }
                        }

                        if row.is_lemonade {
                            if row.is_loaded {
                                let unload_text = match row.load_state {
                                    Some(ModelLoadState::Unloading) => "Unloading…",
                                    _ => "Unload",
                                };
                                let unload_btn = ui
                                    .add_enabled(
                                        !row.is_busy,
                                        Button::new(
                                            RichText::new(unload_text)
                                                .small()
                                                .color(tokens.text_primary),
                                        )
                                        .fill(tokens.bg_input)
                                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(egui::vec2(0.0, 26.0)),
                                    )
                                    .on_disabled_hover_text(
                                        "Model lifecycle operation in progress",
                                    );
                                unload_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        !row.is_busy,
                                        format!("Unload {model_id}"),
                                    )
                                });
                                if unload_btn.clicked() {
                                    on_command(AppCommand::UnloadModel {
                                        provider_id: row.provider_id.clone(),
                                        model_id: Some(model_id.clone()),
                                    });
                                }
                                if row.reload_required {
                                    let reload_btn = ui
                                        .add_enabled(
                                            !row.is_busy,
                                            Button::new(
                                                RichText::new("Reload Now")
                                                    .small()
                                                    .strong()
                                                    .color(tokens.accent_text),
                                            )
                                            .fill(tokens.accent_primary)
                                            .stroke(Stroke::NONE)
                                            .corner_radius(CornerRadius::same(8))
                                            .min_size(egui::vec2(0.0, 26.0)),
                                        )
                                        .on_disabled_hover_text(
                                            "Model lifecycle operation in progress",
                                        );
                                    if reload_btn.has_focus() {
                                        ui.painter().rect_stroke(
                                            reload_btn.rect,
                                            CornerRadius::same(8),
                                            Stroke::new(2.0, tokens.focus_ring),
                                            egui::StrokeKind::Outside,
                                        );
                                    }
                                    reload_btn.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::Button,
                                            !row.is_busy,
                                            format!("Reload {model_id} to apply options"),
                                        )
                                    });
                                    if reload_btn.clicked() {
                                        on_command(AppCommand::ReloadModel {
                                            provider_id: row.provider_id.clone(),
                                            model_id: model_id.clone(),
                                            options: LoadOptions::default(),
                                        });
                                    }
                                }
                            } else {
                                let load_text = match row.load_state {
                                    Some(ModelLoadState::Loading) => "Loading…",
                                    _ => "Load",
                                };
                                let load_btn = ui
                                    .add_enabled(
                                        !row.is_busy,
                                        Button::new(
                                            RichText::new(load_text)
                                                .small()
                                                .strong()
                                                .color(tokens.accent_text),
                                        )
                                        .fill(tokens.accent_primary)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(egui::vec2(0.0, 26.0)),
                                    )
                                    .on_disabled_hover_text(
                                        "Model lifecycle operation in progress",
                                    );
                                if load_btn.has_focus() {
                                    ui.painter().rect_stroke(
                                        load_btn.rect,
                                        CornerRadius::same(8),
                                        Stroke::new(2.0, tokens.focus_ring),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                                load_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        !row.is_busy,
                                        format!("Load {model_id}"),
                                    )
                                });
                                if load_btn.clicked() {
                                    on_command(AppCommand::LoadModel {
                                        provider_id: row.provider_id.clone(),
                                        model_id: model_id.clone(),
                                        options: LoadOptions::default(),
                                    });
                                }
                            }
                        }
                    }
                });
            }
        });

        if let Some(ModelLoadState::Failed(err)) = &row.load_state {
            ui.add_space(4.0);
            let err_text = format!("Lifecycle error: {err}");
            let err_lbl = ui.label(RichText::new(&err_text).small().color(tokens.status_error));
            err_lbl.widget_info(|| WidgetInfo::labeled(Role::Label, true, err_text.clone()));
        }

        // Live pull progress bar & pause/resume/cancel controls.
        if let Some(ref pull) = row.pull_state {
            ui.add_space(6.0);
            let frac = pull
                .percent
                .map(|p| (p / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let progress_text = format_pull_progress_text(pull);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(progress_text)
                        .small()
                        .color(tokens.text_secondary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let cancel_btn = ui.add(fastframe_ui::Button::destructive("Cancel").small());
                    cancel_btn.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            true,
                            format!("Cancel download {model_id}"),
                        )
                    });
                    if cancel_btn.clicked() {
                        on_command(AppCommand::CancelPull {
                            provider_id: row.provider_id.clone(),
                            model_id: model_id.clone(),
                        });
                    }
                    if let Some(ref dl_id) = pull.download_id {
                        let (action, action_text) = if pull.paused {
                            (DownloadAction::Resume, "Resume")
                        } else {
                            (DownloadAction::Pause, "Pause")
                        };
                        let pause_btn = ui.add(fastframe_ui::Button::new(action_text).small());
                        pause_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("{action_text} download {model_id}"),
                            )
                        });
                        if pause_btn.clicked() {
                            on_command(AppCommand::ControlDownload {
                                provider_id: row.provider_id.clone(),
                                download_id: dl_id.clone(),
                                action,
                            });
                        }
                    }
                });
            });
            ui.add_space(4.0);
            ui.add(
                ProgressBar::new(frac)
                    .fill(tokens.accent_primary)
                    .animate(pull.percent.is_none() && !pull.paused)
                    .desired_height(6.0)
                    .corner_radius(CornerRadius::same(3)),
            );
        }
        ui.add_space(8.0);
    });
}

fn render_model_options_drawer(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let (drawer_provider_id, drawer_model_id, drawer_recipe_from_server) = {
        let Some(drawer) = state.model_options_drawer.as_ref() else {
            return;
        };
        (
            drawer.provider_id.clone(),
            drawer.model_id.clone(),
            drawer
                .server_options
                .as_ref()
                .and_then(|o| o.recipe.as_ref())
                .map(|r| r.as_str().to_owned()),
        )
    };
    let is_lemonade_drawer = state
        .providers
        .get(&drawer_provider_id)
        .is_none_or(|p| p.config.kind == ProviderKind::Lemonade);
    let base_ext_supported = state
        .providers
        .get(&drawer_provider_id)
        .and_then(|p| p.models.iter().find(|m| m.id == drawer_model_id))
        .is_some_and(|m| m.capabilities.supports_extended_samplers == CapabilitySupport::Supported);

    let recipe_name = drawer_recipe_from_server
        .or_else(|| {
            state
                .providers
                .get(&drawer_provider_id)
                .and_then(|p| p.models.iter().find(|m| m.id == drawer_model_id))
                .and_then(|m| m.recipe.as_ref())
                .map(|r| r.as_str().to_owned())
        })
        .unwrap_or_else(|| "llamacpp".to_owned());

    // Discover open backend descriptors strictly from live `/system-info` (never hardcoded!).
    let discovered_backends: Vec<(String, String, Vec<String>)> = state
        .hardware
        .system_info
        .as_ref()
        .and_then(|info| {
            info.recipes
                .iter()
                .find(|r| r.recipe.as_str() == recipe_name)
        })
        .map(|recipe| {
            recipe
                .backends
                .iter()
                .map(|b| {
                    (
                        b.backend.as_str().to_owned(),
                        b.state.clone(),
                        b.devices.clone(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    let mut close_drawer = false;
    let mut trigger_save = false;

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_focus))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let Some(drawer) = state.model_options_drawer.as_mut() else {
                return;
            };
            let drawer_scope_id = (drawer.provider_id.clone(), drawer.model_id.clone());
            ui.push_id(drawer_scope_id, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Model Options · {}", drawer.model_id))
                            .strong()
                            .color(tokens.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let close_btn = ui.add(fastframe_ui::Button::new("Close").small());
                        close_btn.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, "Close model options drawer")
                        });
                        if close_btn.clicked() {
                            close_drawer = true;
                        }
                    });
                });

                if drawer.loading {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Loading server and saved options…")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    return;
                }

                ui.add_space(10.0);

                if is_lemonade_drawer {
                    // Server-advertised open backend selector.
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Backend")
                                .small()
                                .color(tokens.text_secondary),
                        );
                        let selected_label = if drawer.backend_draft.trim().is_empty() {
                            "Server default".to_owned()
                        } else {
                            drawer.backend_draft.clone()
                        };
                        let combo = ComboBox::from_id_salt("kestrel_model_opts_backend")
                            .selected_text(selected_label)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        drawer.backend_draft.trim().is_empty(),
                                        "Server default",
                                    )
                                    .clicked()
                                {
                                    drawer.backend_draft.clear();
                                }
                                for (backend_id, state_str, devices) in &discovered_backends {
                                    let label = if devices.is_empty() {
                                        format!("{backend_id} ({state_str})")
                                    } else {
                                        format!(
                                            "{backend_id} ({state_str} · {})",
                                            devices.join(", ")
                                        )
                                    };
                                    if ui
                                        .selectable_label(
                                            drawer.backend_draft == *backend_id,
                                            &label,
                                        )
                                        .clicked()
                                    {
                                        drawer.backend_draft.clone_from(backend_id);
                                    }
                                }
                            });
                        combo.response.widget_info(|| {
                            WidgetInfo::labeled(Role::ComboBox, true, "Model backend")
                        });

                        // Also show open backend status tags visibly for quick inspection & AccessKit discoverability.
                        for (backend_id, state_str, _) in &discovered_backends {
                            let color = match state_str.as_str() {
                                "installed" => tokens.status_ok,
                                "installable" => tokens.text_secondary,
                                _ => tokens.text_muted,
                            };
                            let tag_text = format!("{backend_id}: {state_str}");
                            let lbl =
                                ui.label(RichText::new(tag_text.clone()).small().color(color));
                            lbl.widget_info(|| {
                                WidgetInfo::labeled(Role::Label, true, tag_text.clone())
                            });
                        }
                    });

                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        let ctx_hint = drawer
                            .server_options
                            .as_ref()
                            .and_then(|o| o.resolved_ctx_size)
                            .map(|c| format!("auto ({c})"))
                            .unwrap_or_else(|| "auto".to_owned());
                        ui.label(
                            RichText::new("Context Size")
                                .small()
                                .color(tokens.text_secondary),
                        );
                        let ctx_edit = ui.add(
                            TextEdit::singleline(&mut drawer.ctx_size_draft)
                                .id_salt("model_opts_ctx_size")
                                .desired_width(90.0)
                                .hint_text(ctx_hint),
                        );
                        ctx_edit.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, true, "Model context size")
                        });

                        ui.add_space(8.0);
                        ui.label(RichText::new("Device").small().color(tokens.text_secondary));
                        let dev_edit = ui.add(
                            TextEdit::singleline(&mut drawer.device_draft)
                                .id_salt("model_opts_device")
                                .desired_width(120.0)
                                .hint_text("e.g. Vulkan0"),
                        );
                        dev_edit.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, true, "Model device")
                        });

                        ui.checkbox(&mut drawer.merge_args_draft, "Merge extra args");
                    });

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Extra llama.cpp Args")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let args_edit = ui.add(
                        TextEdit::singleline(&mut drawer.extra_args_draft)
                            .id_salt("model_opts_extra_args")
                            .desired_width(f32::INFINITY)
                            .hint_text("--temp 1.0 --parallel 1"),
                    );
                    args_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Extra llama.cpp args")
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Context Length Override")
                                .small()
                                .color(tokens.text_secondary),
                        );
                        let ctx_edit = ui.add(
                            TextEdit::singleline(&mut drawer.ctx_size_draft)
                                .id_salt("model_opts_ctx_size")
                                .desired_width(110.0)
                                .hint_text("server default"),
                        );
                        ctx_edit.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::TextInput,
                                true,
                                "Model context length override",
                            )
                        });
                    });
                }

                ui.add_space(8.0);
                ui.label(
                    RichText::new("Per-Model Sampling Defaults (saved in SQLite)")
                        .small()
                        .color(tokens.text_secondary),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Temp").small().color(tokens.text_secondary));
                    let t = ui.add(
                        TextEdit::singleline(&mut drawer.temperature_draft)
                            .id_salt("model_opts_temp")
                            .desired_width(60.0)
                            .hint_text("default"),
                    );
                    t.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Per-model temperature")
                    });

                    ui.label(RichText::new("Top-P").small().color(tokens.text_secondary));
                    let p = ui.add(
                        TextEdit::singleline(&mut drawer.top_p_draft)
                            .id_salt("model_opts_top_p")
                            .desired_width(60.0)
                            .hint_text("default"),
                    );
                    p.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Per-model top_p"));

                    ui.label(
                        RichText::new("Max Tokens")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let m = ui.add(
                        TextEdit::singleline(&mut drawer.max_tokens_draft)
                            .id_salt("model_opts_max_tokens")
                            .desired_width(72.0)
                            .hint_text("default"),
                    );
                    m.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Per-model max tokens")
                    });
                });

                // Wired per-model capability overrides (only capabilities backed by active runtime behavior).
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Capability Overrides")
                        .small()
                        .color(tokens.text_secondary),
                );
                ui.horizontal_wrapped(|ui| {
                    render_capability_override_combo(
                        ui,
                        "Assistant Prefill (Continue)",
                        "kestrel_model_opts_prefill",
                        &mut drawer.capability_overrides.supports_assistant_prefill,
                        tokens,
                    );
                    ui.add_space(8.0);
                    render_capability_override_combo(
                        ui,
                        "Extended Samplers",
                        "kestrel_model_opts_ext_samplers",
                        &mut drawer.capability_overrides.supports_extended_samplers,
                        tokens,
                    );
                    ui.add_space(8.0);
                    render_capability_override_combo(
                        ui,
                        "Vision (Images)",
                        "kestrel_model_opts_vision",
                        &mut drawer.capability_overrides.supports_vision,
                        tokens,
                    );
                    ui.add_space(8.0);
                    render_capability_override_combo(
                        ui,
                        "Tools (Function Calling)",
                        "kestrel_model_opts_tools",
                        &mut drawer.capability_overrides.supports_tools,
                        tokens,
                    );
                });

                let extended_enabled = match drawer.capability_overrides.supports_extended_samplers
                {
                    Some(CapabilitySupport::Supported) => true,
                    Some(CapabilitySupport::Unsupported) => false,
                    Some(CapabilitySupport::Unknown) | None => base_ext_supported,
                };
                if extended_enabled {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Top-K").small().color(tokens.text_secondary));
                        let tk = ui.add(
                            TextEdit::singleline(&mut drawer.top_k_draft)
                                .id_salt("model_opts_top_k")
                                .desired_width(60.0)
                                .hint_text("default"),
                        );
                        tk.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, true, "Per-model top_k")
                        });

                        ui.label(RichText::new("Min-P").small().color(tokens.text_secondary));
                        let mp = ui.add(
                            TextEdit::singleline(&mut drawer.min_p_draft)
                                .id_salt("model_opts_min_p")
                                .desired_width(60.0)
                                .hint_text("default"),
                        );
                        mp.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, true, "Per-model min_p")
                        });

                        ui.label(
                            RichText::new("Repeat Penalty")
                                .small()
                                .color(tokens.text_secondary),
                        );
                        let rp = ui.add(
                            TextEdit::singleline(&mut drawer.repeat_penalty_draft)
                                .id_salt("model_opts_repeat_penalty")
                                .desired_width(64.0)
                                .hint_text("default"),
                        );
                        rp.widget_info(|| {
                            WidgetInfo::labeled(Role::TextInput, true, "Per-model repeat_penalty")
                        });
                    });
                }

                if let Some(ref err) = drawer.validation_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).small().color(tokens.status_error));
                }
                if let Some(ref ok_msg) = drawer.saved_notice {
                    ui.add_space(6.0);
                    ui.label(RichText::new(ok_msg).small().color(tokens.status_ok));
                }

                ui.add_space(10.0);
                let save_btn = ui
                    .add(
                        fastframe_ui::Button::primary(if drawer.saving {
                            "Saving…"
                        } else {
                            "Save Options"
                        })
                        .disabled(drawer.saving),
                    )
                    .on_disabled_hover_text("Saving model options…");
                save_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, !drawer.saving, "Save model options")
                });
                if save_btn.clicked() {
                    trigger_save = true;
                }
            });
        });

    if trigger_save {
        let mut cmds = Vec::new();
        state.save_model_options_draft(&mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
    if close_drawer {
        state.model_options_drawer = None;
    }
}

fn render_capability_override_combo(
    ui: &mut Ui,
    label: &str,
    salt: &str,
    value: &mut Option<CapabilitySupport>,
    tokens: &ThemeTokens,
) {
    ui.label(RichText::new(label).small().color(tokens.text_secondary));
    let selected_text = match value {
        None => "Default",
        Some(CapabilitySupport::Supported) => "Supported",
        Some(CapabilitySupport::Unsupported) => "Unsupported",
        Some(CapabilitySupport::Unknown) => "Unknown",
    };
    let combo = ComboBox::from_id_salt(salt)
        .selected_text(selected_text)
        .width(110.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, None, "Default");
            ui.selectable_value(value, Some(CapabilitySupport::Supported), "Supported");
            ui.selectable_value(value, Some(CapabilitySupport::Unsupported), "Unsupported");
        });
    combo
        .response
        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, label.to_owned()));
}

fn badge_pill(ui: &mut Ui, text: &str, color: Color32, tokens: &ThemeTokens) {
    let chip = ui.add(
        fastframe_ui::Tag::custom(text, tokens.bg_sidebar, color, tokens.border_subtle).small(),
    );
    chip.widget_info(|| WidgetInfo::labeled(Role::Label, true, text.to_owned()));
}

fn contains_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(n.len())
        .any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

fn model_matches_query(model: &ModelInfo, query_lower: &str) -> bool {
    contains_ascii_case_insensitive(model.id.as_str(), query_lower)
        || contains_ascii_case_insensitive(&model.display_name, query_lower)
        || model
            .recipe
            .as_ref()
            .is_some_and(|r| contains_ascii_case_insensitive(r.as_str(), query_lower))
        || model
            .labels
            .iter()
            .any(|l| contains_ascii_case_insensitive(l, query_lower))
}

fn format_pull_progress_text(pull: &ModelPullUiState) -> String {
    let pct = pull
        .percent
        .map(|p| format!("{p:.0}%"))
        .unwrap_or_else(|| pull.status.clone());
    match (pull.downloaded_bytes, pull.total_bytes, &pull.file) {
        (Some(d), Some(t), Some(file)) if t > 0 => {
            format!(
                "{pct} · {} / {} · {file}",
                format_bytes_human(d),
                format_bytes_human(t)
            )
        }
        (Some(d), Some(t), None) if t > 0 => {
            format!(
                "{pct} · {} / {}",
                format_bytes_human(d),
                format_bytes_human(t)
            )
        }
        (_, _, Some(file)) => format!("{pct} · {file}"),
        _ => pct,
    }
}

pub(crate) fn format_bytes_human(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}
