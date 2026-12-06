//! Passive `Settings → Hardware` view: host summary, visible-only 5 s live telemetry meters,
//! discovered GPUs, and server-advertised open recipes & backends.

use egui::{
    Align, Button, CornerRadius, Frame, Layout, Margin, RichText, Role, Sense, Stroke, Ui,
    WidgetInfo,
};
use kestrel_core::events::AppCommand;

use crate::models_view::format_bytes_human;
use crate::state::UiViewState;
use crate::theme::ThemeTokens;

/// Renders the Hardware settings tab using cached `SystemInfo` and visible-only `SystemStats`.
pub fn render_hardware_settings(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let provider_id = state.active_provider_id_or_default();

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new("Hardware & Inference Backends")
                .strong()
                .color(tokens.text_primary),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let refresh_btn = ui.small_button("Refresh");
            refresh_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Refresh hardware information")
            });
            if refresh_btn.clicked() {
                on_command(AppCommand::FetchSystemInfo {
                    provider_id: provider_id.clone(),
                });
            }
        });
    });
    ui.add_space(4.0);
    ui.label(
        RichText::new(
            "Live telemetry polls every 5 s while this tab is visible and stops immediately when you leave.",
        )
        .small()
        .color(tokens.text_secondary),
    );
    ui.add_space(12.0);

    if let Some(ref err) = state.hardware.system_info_error {
        card_frame(tokens, tokens.status_warn).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Hardware discovery unavailable")
                    .strong()
                    .color(tokens.status_warn),
            );
            ui.add_space(4.0);
            ui.label(RichText::new(err).small().color(tokens.text_secondary));
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Start local Lemonade Server to inspect GPUs, VRAM, and inference backends.",
                )
                .small()
                .color(tokens.text_muted),
            );
        });
        ui.add_space(12.0);
    }

    // 1. Live utilization telemetry card.
    card_frame(tokens, tokens.border_subtle).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Live Telemetry")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(8.0);

        if let Some(ref err) = state.hardware.system_stats_error {
            ui.label(
                RichText::new(format!("Telemetry error: {err}"))
                    .small()
                    .color(tokens.status_warn),
            );
        }

        if let Some(ref stats) = state.hardware.system_stats {
            let total_ram = state
                .hardware
                .system_info
                .as_ref()
                .and_then(|i| i.total_ram_bytes);
            let total_vram = stats.vram_total_bytes.or_else(|| {
                state
                    .hardware
                    .system_info
                    .as_ref()
                    .and_then(|i| i.gpus.first())
                    .and_then(|g| g.vram_bytes)
            });

            if let Some(cpu) = stats.cpu_percent {
                meter_row(
                    ui,
                    "CPU",
                    (cpu / 100.0).clamp(0.0, 1.0),
                    format!("{cpu:.1}%"),
                    tokens,
                );
            }
            if let Some(gpu) = stats.gpu_percent {
                meter_row(
                    ui,
                    "GPU",
                    (gpu / 100.0).clamp(0.0, 1.0),
                    format!("{gpu:.1}%"),
                    tokens,
                );
            }
            if let Some(vram_used) = stats.vram_used_bytes {
                let (frac, text) = match total_vram {
                    Some(total) if total > 0 => (
                        (vram_used as f64 / total as f64).clamp(0.0, 1.0) as f32,
                        format!(
                            "{} / {}",
                            format_bytes_human(vram_used),
                            format_bytes_human(total)
                        ),
                    ),
                    _ => (0.0, format_bytes_human(vram_used)),
                };
                meter_row(ui, "VRAM", frac, text, tokens);
            }
            if let Some(ram_used) = stats.ram_used_bytes {
                let (frac, text) = match total_ram {
                    Some(total) if total > 0 => (
                        (ram_used as f64 / total as f64).clamp(0.0, 1.0) as f32,
                        format!(
                            "{} / {}",
                            format_bytes_human(ram_used),
                            format_bytes_human(total)
                        ),
                    ),
                    _ => (0.0, format_bytes_human(ram_used)),
                };
                meter_row(ui, "RAM", frac, text, tokens);
            }
        } else if state.hardware.system_info_error.is_none()
            && state.hardware.system_stats_error.is_none()
        {
            ui.label(
                RichText::new("Waiting for live hardware telemetry…")
                    .small()
                    .color(tokens.text_muted),
            );
        }
    });

    ui.add_space(12.0);

    // 2. Host summary, GPUs, and storage card.
    if let Some(ref sys) = state.hardware.system_info {
        card_frame(tokens, tokens.border_subtle).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Host & Accelerators")
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.add_space(6.0);

            if let Some(ref os) = sys.os {
                kv_row(ui, "OS", os, tokens);
            }
            if let Some(ref cpu) = sys.cpu {
                kv_row(ui, "Processor", cpu, tokens);
            }
            if let Some(ram) = sys.total_ram_bytes {
                kv_row(ui, "Memory", &format_bytes_human(ram), tokens);
            }
            for gpu in &sys.gpus {
                let detail = match (gpu.vram_bytes, gpu.family.as_deref()) {
                    (Some(vram), Some(fam)) => {
                        format!("{} · {} VRAM · {fam}", gpu.name, format_bytes_human(vram))
                    }
                    (Some(vram), None) => {
                        format!("{} · {} VRAM", gpu.name, format_bytes_human(vram))
                    }
                    (None, _) => gpu.name.clone(),
                };
                kv_row(ui, "GPU", &detail, tokens);
            }
            if let Some(ref storage) = sys.model_storage {
                let text = format!(
                    "{} free of {} ({})",
                    format_bytes_human(storage.free_bytes),
                    format_bytes_human(storage.total_bytes),
                    storage.path
                );
                kv_row(ui, "Model Storage", &text, tokens);
            }
        });

        ui.add_space(12.0);

        // 3. Server-advertised open recipes & backends.
        card_frame(tokens, tokens.border_subtle).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Discovered Recipes & Backends")
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.add_space(8.0);

            if sys.recipes.is_empty() {
                ui.label(
                    RichText::new("No recipes reported by server.")
                        .small()
                        .color(tokens.text_muted),
                );
                return;
            }

            for recipe in &sys.recipes {
                ui.label(
                    RichText::new(recipe.recipe.as_str())
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for backend in &recipe.backends {
                        let color = match backend.state.as_str() {
                            "installed" => tokens.status_ok,
                            "installable" => tokens.text_secondary,
                            _ => tokens.text_muted,
                        };
                        let text = if backend.devices.is_empty() {
                            format!("{}: {}", backend.backend, backend.state)
                        } else {
                            format!(
                                "{}: {} ({})",
                                backend.backend,
                                backend.state,
                                backend.devices.join(", ")
                            )
                        };
                        let chip = ui.add(
                            Button::new(RichText::new(&text).small().color(color))
                                .fill(tokens.bg_sidebar)
                                .stroke(Stroke::new(1.0, tokens.border_subtle))
                                .corner_radius(CornerRadius::same(6))
                                .sense(Sense::hover()),
                        );
                        chip.widget_info(|| WidgetInfo::labeled(Role::Label, true, text.clone()));
                    }
                });
                ui.add_space(10.0);
            }
        });
    }
}

fn card_frame(tokens: &ThemeTokens, border: egui::Color32) -> Frame {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
}

fn meter_row(ui: &mut Ui, label: &str, frac: f32, text: String, tokens: &ThemeTokens) {
    let clamped = frac.clamp(0.0, 1.0);
    let label_h = ui.text_style_height(&egui::TextStyle::Small).max(16.0);
    let label_w = (label_h * 3.4).max(48.0);
    ui.horizontal_wrapped(|ui| {
        ui.add_sized(
            [label_w, label_h],
            egui::Label::new(
                RichText::new(label)
                    .small()
                    .strong()
                    .color(tokens.text_secondary),
            ),
        );

        let bar_w = (ui.available_width() - 165.0)
            .clamp(80.0, 360.0)
            .min(ui.available_width().max(40.0));
        let (bar_rect, bar_resp) = ui.allocate_exact_size(egui::vec2(bar_w, 10.0), Sense::hover());
        bar_resp.widget_info(|| {
            WidgetInfo::labeled(Role::ProgressIndicator, true, format!("{label}: {text}"))
        });
        let painter = ui.painter();
        painter.rect(
            bar_rect,
            CornerRadius::same(5),
            tokens.bg_input,
            Stroke::new(1.0, tokens.border_control),
            egui::StrokeKind::Inside,
        );
        if clamped > 0.005 {
            let fill_w = (bar_rect.width() * clamped).max(6.0).min(bar_rect.width());
            let fill_rect =
                egui::Rect::from_min_size(bar_rect.min, egui::vec2(fill_w, bar_rect.height()));
            painter.rect_filled(fill_rect, CornerRadius::same(5), tokens.accent_primary);
        }

        ui.add_space(8.0);
        let val_lbl = ui.label(
            RichText::new(&text)
                .small()
                .monospace()
                .color(tokens.text_primary),
        );
        val_lbl.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{label} {text}")));
    });
    ui.add_space(6.0);
}

fn kv_row(ui: &mut Ui, key: &str, value: &str, tokens: &ThemeTokens) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("{key}:"))
                .small()
                .strong()
                .color(tokens.text_secondary),
        );
        let lbl = ui.label(RichText::new(value).small().color(tokens.text_primary));
        lbl.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{key}: {value}")));
    });
}
