//! Native WCAG AA color tokens, typography scale, and idempotent theme application.

use egui::style::{Selection, Spacing, TextCursorStyle, WidgetVisuals, Widgets};
use egui::{Color32, CornerRadius, FontFamily, FontId, Id, Stroke, TextStyle, Visuals};
use kestrel_core::domain::{AppSettings, ThemePreference};

/// Minimum supported UI scale factor in Appearance settings.
pub const MIN_FONT_SCALE: f32 = 0.85;

/// Maximum supported UI scale factor in Appearance settings (supports >=150% accessibility zoom).
pub const MAX_FONT_SCALE: f32 = 1.60;

const VISUALS_INSTALLED_KEY: &str = "kestrel_theme_visuals_installed";
const LAST_FONT_SCALE_KEY: &str = "kestrel_last_applied_font_scale";

/// Semantic color tokens for Kestrel's Dark and Light palettes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeTokens {
    pub bg_canvas: Color32,
    pub bg_sidebar: Color32,
    pub bg_elevated: Color32,
    pub bg_input: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent_primary: Color32,
    pub accent_text: Color32,
    pub status_ok: Color32,
    pub status_warn: Color32,
    pub status_error: Color32,
    pub border_subtle: Color32,
    pub border_control: Color32,
    pub border_focus: Color32,
    pub focus_ring: Color32,
}

impl ThemeTokens {
    /// Default WCAG AA dark theme tokens (warm Claude/ChatGPT charcoal + terracotta accent).
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            bg_canvas: Color32::from_rgb(33, 33, 32),
            bg_sidebar: Color32::from_rgb(24, 24, 23),
            bg_elevated: Color32::from_rgb(45, 45, 43),
            bg_input: Color32::from_rgb(28, 28, 26),
            text_primary: Color32::from_rgb(238, 237, 233),
            text_secondary: Color32::from_rgb(184, 182, 174),
            text_muted: Color32::from_rgb(160, 158, 150),
            accent_primary: Color32::from_rgb(217, 119, 87),
            accent_text: Color32::from_rgb(24, 24, 23),
            status_ok: Color32::from_rgb(110, 214, 150),
            status_warn: Color32::from_rgb(245, 194, 107),
            status_error: Color32::from_rgb(242, 129, 129),
            border_subtle: Color32::from_rgb(82, 82, 76),
            border_control: Color32::from_rgb(122, 120, 112),
            border_focus: Color32::from_rgb(217, 119, 87),
            focus_ring: Color32::from_rgb(255, 255, 255),
        }
    }

    /// WCAG AA light theme tokens (warm Claude alabaster + terracotta accent).
    #[must_use]
    pub const fn light() -> Self {
        Self {
            bg_canvas: Color32::from_rgb(250, 249, 245),
            bg_sidebar: Color32::from_rgb(243, 242, 236),
            bg_elevated: Color32::from_rgb(255, 255, 255),
            bg_input: Color32::from_rgb(238, 236, 228),
            text_primary: Color32::from_rgb(31, 30, 28),
            text_secondary: Color32::from_rgb(88, 85, 78),
            text_muted: Color32::from_rgb(108, 104, 96),
            accent_primary: Color32::from_rgb(184, 83, 48),
            accent_text: Color32::from_rgb(255, 255, 255),
            status_ok: Color32::from_rgb(21, 115, 66),
            status_warn: Color32::from_rgb(154, 74, 12),
            status_error: Color32::from_rgb(185, 45, 45),
            border_subtle: Color32::from_rgb(210, 206, 196),
            border_control: Color32::from_rgb(142, 138, 128),
            border_focus: Color32::from_rgb(184, 83, 48),
            focus_ring: Color32::from_rgb(31, 30, 28),
        }
    }

    /// Subtle warm fill for user chat message bubbles (Claude/ChatGPT pill style).
    #[must_use]
    pub const fn user_bubble_fill(dark_mode: bool) -> Color32 {
        if dark_mode {
            Color32::from_rgb(47, 47, 44)
        } else {
            Color32::from_rgb(240, 238, 231)
        }
    }

    /// Subtle neutral surface fill for selected sidebar rows and quiet pills.
    #[must_use]
    pub const fn surface_selected(dark_mode: bool) -> Color32 {
        if dark_mode {
            Color32::from_rgb(56, 56, 52)
        } else {
            Color32::from_rgb(224, 221, 211)
        }
    }

    /// Returns the palette matching an active resolved `egui::Theme`.
    #[must_use]
    pub const fn for_theme(theme: egui::Theme) -> Self {
        match theme {
            egui::Theme::Dark => Self::dark(),
            egui::Theme::Light => Self::light(),
        }
    }

    /// Builds an [`egui::Visuals`] theme configured from these semantic tokens.
    #[must_use]
    pub fn visuals(&self, dark_mode: bool) -> Visuals {
        let mut visuals = if dark_mode {
            Visuals::dark()
        } else {
            Visuals::light()
        };

        let (hover_bg, active_bg, open_bg, selection_bg, hyperlink) = if dark_mode {
            (
                Color32::from_rgb(56, 56, 52),
                Color32::from_rgb(66, 66, 61),
                Color32::from_rgb(50, 50, 47),
                Color32::from_rgb(92, 54, 41),
                Color32::from_rgb(238, 158, 128),
            )
        } else {
            (
                Color32::from_rgb(232, 230, 222),
                Color32::from_rgb(222, 219, 209),
                Color32::from_rgb(238, 236, 228),
                Color32::from_rgb(245, 224, 214),
                Color32::from_rgb(164, 68, 35),
            )
        };

        visuals.dark_mode = dark_mode;
        visuals.override_text_color = None;
        visuals.weak_text_color = Some(self.text_secondary);
        visuals.hyperlink_color = hyperlink;
        visuals.faint_bg_color = self.bg_sidebar;
        visuals.extreme_bg_color = self.bg_input;
        visuals.text_edit_bg_color = Some(self.bg_input);
        visuals.code_bg_color = self.bg_elevated;
        visuals.warn_fg_color = self.status_warn;
        visuals.error_fg_color = self.status_error;
        visuals.panel_fill = self.bg_canvas;
        visuals.window_fill = self.bg_elevated;
        visuals.window_stroke = Stroke::new(1.0, self.border_subtle);
        visuals.window_corner_radius = CornerRadius::same(14);
        visuals.menu_corner_radius = CornerRadius::same(10);
        visuals.button_frame = true;

        visuals.selection = Selection {
            bg_fill: selection_bg,
            stroke: Stroke::new(1.5, self.text_primary),
        };
        visuals.text_cursor = TextCursorStyle {
            stroke: Stroke::new(2.0, self.border_focus),
            ..Default::default()
        };

        visuals.widgets = Widgets {
            noninteractive: WidgetVisuals {
                weak_bg_fill: self.bg_canvas,
                bg_fill: self.bg_canvas,
                bg_stroke: Stroke::new(1.0, self.border_subtle),
                fg_stroke: Stroke::new(1.0, self.text_primary),
                corner_radius: CornerRadius::same(8),
                expansion: 0.0,
            },
            inactive: WidgetVisuals {
                weak_bg_fill: self.bg_input,
                bg_fill: self.bg_input,
                bg_stroke: Stroke::new(1.0, self.border_control),
                fg_stroke: Stroke::new(1.0, self.text_primary),
                corner_radius: CornerRadius::same(8),
                expansion: 0.0,
            },
            hovered: WidgetVisuals {
                weak_bg_fill: hover_bg,
                bg_fill: hover_bg,
                bg_stroke: Stroke::new(1.0, self.border_control),
                fg_stroke: Stroke::new(1.0, self.text_primary),
                corner_radius: CornerRadius::same(8),
                expansion: 0.0,
            },
            active: WidgetVisuals {
                weak_bg_fill: active_bg,
                bg_fill: active_bg,
                bg_stroke: Stroke::new(2.0, self.focus_ring),
                fg_stroke: Stroke::new(1.0, self.text_primary),
                corner_radius: CornerRadius::same(8),
                expansion: 0.0,
            },
            open: WidgetVisuals {
                weak_bg_fill: open_bg,
                bg_fill: open_bg,
                bg_stroke: Stroke::new(1.0, self.border_control),
                fg_stroke: Stroke::new(1.0, self.text_primary),
                corner_radius: CornerRadius::same(8),
                expansion: 0.0,
            },
        };

        visuals
    }
}

/// Returns Kestrel's default Dark [`egui::Visuals`].
#[must_use]
pub fn dark_visuals() -> Visuals {
    ThemeTokens::dark().visuals(true)
}

/// Returns Kestrel's Light [`egui::Visuals`].
#[must_use]
pub fn light_visuals() -> Visuals {
    ThemeTokens::light().visuals(false)
}

/// Clamps a user-configured font scale to the supported UI bounds (`0.85..=1.40`).
#[must_use]
pub fn clamp_font_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        return 1.0;
    }
    scale.clamp(MIN_FONT_SCALE, MAX_FONT_SCALE)
}

/// Computes the WCAG 2.1 contrast ratio (`1.0..=21.0`) between two opaque sRGB colors.
#[must_use]
pub fn contrast_ratio(foreground: Color32, background: Color32) -> f64 {
    let l1 = relative_luminance(foreground);
    let l2 = relative_luminance(background);
    let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (lighter + 0.05) / (darker + 0.05)
}

fn relative_luminance(color: Color32) -> f64 {
    let r = channel_linear(color.r());
    let g = channel_linear(color.g());
    let b = channel_linear(color.b());
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn channel_linear(channel: u8) -> f64 {
    let srgb = f64::from(channel) / 255.0;
    if srgb <= 0.04045 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    }
}

/// Applies Kestrel's Dark/Light styles, theme preference, and font scale idempotently.
///
/// Scales typography and spacing in the installed styles instead of changing `egui`'s
/// global `zoom_factor` so `viewport().inner_rect` remains in OS logical pixels and
/// `window_size` is never distorted across restarts.
pub fn apply_theme(ctx: &egui::Context, settings: &AppSettings) {
    let marker_id = Id::unique(VISUALS_INSTALLED_KEY);
    let already_installed = ctx.data(|d| d.get_temp::<bool>(marker_id).unwrap_or(false));
    if !already_installed {
        // Keep zoom_factor locked to 1.0 so viewport inner_rect matches OS logical points.
        ctx.options_mut(|opt| opt.zoom_with_keyboard = false);
        ctx.set_visuals_of(egui::Theme::Dark, dark_visuals());
        ctx.set_visuals_of(egui::Theme::Light, light_visuals());
        ctx.data_mut(|d| d.insert_temp(marker_id, true));
    }
    if (ctx.zoom_factor() - 1.0).abs() > 1e-4 {
        ctx.set_zoom_factor(1.0);
    }

    let target_pref = to_egui_theme_preference(settings.theme);
    if ctx.options(|opt| opt.theme_preference != target_pref) {
        ctx.set_theme(target_pref);
    }

    let target_scale = clamp_font_scale(settings.font_scale);
    let scale_key = Id::unique(LAST_FONT_SCALE_KEY);
    let last_applied = ctx.data(|d| d.get_temp::<f32>(scale_key));
    if last_applied.is_none_or(|prev| (prev - target_scale).abs() > 1e-4) {
        ctx.data_mut(|d| d.insert_temp(scale_key, target_scale));
        ctx.all_styles_mut(|style| {
            style.text_styles = scaled_text_styles(target_scale);
            style.spacing = scaled_spacing(target_scale);
        });
    }
}

fn scaled_text_styles(scale: f32) -> std::collections::BTreeMap<TextStyle, FontId> {
    [
        (
            TextStyle::Small,
            FontId::new(12.0 * scale, FontFamily::Proportional),
        ),
        (
            TextStyle::Body,
            FontId::new(14.0 * scale, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(14.0 * scale, FontFamily::Proportional),
        ),
        (
            TextStyle::Heading,
            FontId::new(18.0 * scale, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(13.0 * scale, FontFamily::Monospace),
        ),
    ]
    .into()
}

fn scaled_spacing(scale: f32) -> Spacing {
    let base = Spacing::default();
    Spacing {
        item_spacing: egui::vec2(8.0, 8.0) * scale,
        button_padding: egui::vec2(10.0, 6.0) * scale,
        interact_size: base.interact_size * scale,
        indent: base.indent * scale,
        slider_width: base.slider_width * scale,
        icon_width: base.icon_width * scale,
        icon_width_inner: base.icon_width_inner * scale,
        icon_spacing: base.icon_spacing * scale,
        ..base
    }
}

/// Converts Kestrel's domain [`ThemePreference`] to [`egui::ThemePreference`].
#[must_use]
pub const fn to_egui_theme_preference(pref: ThemePreference) -> egui::ThemePreference {
    match pref {
        ThemePreference::System => egui::ThemePreference::System,
        ThemePreference::Dark => egui::ThemePreference::Dark,
        ThemePreference::Light => egui::ThemePreference::Light,
    }
}

/// Human-readable label for a [`ThemePreference`].
#[must_use]
pub const fn theme_label(pref: ThemePreference) -> &'static str {
    match pref {
        ThemePreference::System => "System",
        ThemePreference::Dark => "Dark",
        ThemePreference::Light => "Light",
    }
}
