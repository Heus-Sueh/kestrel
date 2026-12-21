//! Reusable native UI primitives for Kestrel's Workspace, Chat, and Project redesign.
//!
//! Strictly passive presentation helpers over [`ThemeTokens`] and `fastframe-ui` —
//! zero domain state, zero I/O, consistent radii/spacing/typography, and WCAG 2.2 AA
//! accessible labels and focus feedback.

use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Role, Stroke, TextEdit, Ui,
    Vec2, WidgetInfo,
};
use fastframe_fonts::Weight;
use fastframe_ui::{Button as FfButton, Tag};

use crate::icons::{Icon, icon_atom};
use crate::theme::ThemeTokens;

/// Renders a consistent Workspace / page header with title, optional subtitle, and right-aligned actions.
pub fn page_header(
    ui: &mut Ui,
    title: &str,
    subtitle: &str,
    tokens: &ThemeTokens,
    actions: impl FnOnce(&mut Ui),
) {
    ui.horizontal_wrapped(|ui| {
        ui.heading(RichText::new(title).color(tokens.text_primary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            actions(ui);
        });
    });
    if !subtitle.trim().is_empty() {
        ui.add_space(4.0);
        ui.label(RichText::new(subtitle).color(tokens.text_secondary));
    }
    ui.add_space(14.0);
}

/// Renders a quiet rounded card container matching Kestrel's 12 px card hierarchy.
pub fn resource_card_frame(tokens: &ThemeTokens) -> Frame {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(16, 14))
}

/// Renders a tinted informational or warning callout banner (icon + message, never color alone).
pub fn info_callout(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    body: &str,
    accent: Color32,
    tokens: &ThemeTokens,
) {
    let fill = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 26);
    let border = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 90);
    Frame::NONE
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.add(icon.image(accent, 15.0));
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(title)
                            .font(Weight::SemiBold.font_id(13.0))
                            .color(tokens.text_primary),
                    );
                    if !body.trim().is_empty() {
                        ui.label(RichText::new(body).small().color(tokens.text_secondary));
                    }
                });
            });
        });
}

/// Renders a standardized status pill pairing a concise text label with a semantic color tint.
pub fn status_badge(ui: &mut Ui, label: &str, color: Color32, tokens: &ThemeTokens) {
    let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 28);
    ui.add(
        Tag::custom(label, bg, color, tokens.border_subtle)
            .small()
            .rounded_full(),
    );
}

/// Renders a compact single-line search input with an embedded search icon and clear affordance.
pub fn search_field(
    ui: &mut Ui,
    query: &mut String,
    hint: &str,
    access_label: &str,
    tokens: &ThemeTokens,
) -> bool {
    let mut changed = false;
    Frame::NONE
        .fill(tokens.bg_input)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(9, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add(Icon::Search.image(tokens.text_muted, 14.0));
                let edit_w = (ui.available_width() - 22.0).clamp(110.0, 320.0);
                let resp = ui.add(
                    TextEdit::singleline(query)
                        .frame(Frame::NONE)
                        .hint_text(hint)
                        .desired_width(edit_w),
                );
                resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, access_label));
                changed = resp.changed();
                if !query.is_empty() {
                    let clear = ui.add(
                        egui::Button::new(icon_atom(Icon::Close, 12.0, tokens.text_muted))
                            .frame(false)
                            .min_size(Vec2::splat(18.0)),
                    );
                    clear.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, format!("Clear {access_label}"))
                    });
                    if clear.clicked() {
                        query.clear();
                        changed = true;
                    }
                }
            });
        });
    changed
}

/// Standardized empty state card with icon, explanation, and optional primary action button.
pub fn empty_state_card(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    description: &str,
    cta_label: Option<&str>,
    tokens: &ThemeTokens,
    font_scale: f32,
) -> bool {
    let mut clicked = false;
    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.add(icon.image(tokens.text_secondary, 18.0));
            ui.add_space(4.0);
            ui.label(
                RichText::new(title)
                    .font(Weight::SemiBold.font_id(15.0 * font_scale))
                    .color(tokens.text_primary),
            );
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(description)
                .small()
                .color(tokens.text_secondary),
        );
        if let Some(label) = cta_label {
            ui.add_space(10.0);
            let btn =
                ui.add(FfButton::primary(label).icon(Icon::Plus.image(tokens.accent_text, 14.0)));
            btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
            clicked = btn.clicked();
        }
    });
    clicked
}

/// Standardized inline error state card describing *what failed* and a recovery action.
pub fn error_state_card(
    ui: &mut Ui,
    title: &str,
    detail: &str,
    retry_label: Option<&str>,
    tokens: &ThemeTokens,
) -> bool {
    let mut retry = false;
    let fill = Color32::from_rgba_unmultiplied(
        tokens.status_error.r(),
        tokens.status_error.g(),
        tokens.status_error.b(),
        22,
    );
    Frame::NONE
        .fill(fill)
        .stroke(Stroke::new(1.0, tokens.status_error))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(Icon::CircleAlert.image(tokens.status_error, 16.0));
                ui.label(RichText::new(title).strong().color(tokens.text_primary));
            });
            ui.add_space(4.0);
            ui.label(RichText::new(detail).small().color(tokens.text_secondary));
            if let Some(lbl) = retry_label {
                ui.add_space(8.0);
                let btn = ui.add(FfButton::new(lbl));
                btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, lbl));
                retry = btn.clicked();
            }
        });
    retry
}
