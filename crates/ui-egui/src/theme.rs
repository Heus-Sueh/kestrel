//! Native WCAG AA color tokens, typography scale, and idempotent theme application.

use egui::style::{Selection, Spacing, TextCursorStyle, WidgetVisuals, Widgets};
use egui::{Color32, CornerRadius, FontFamily, FontId, Id, Stroke, TextStyle, Visuals};
use kestrel_core::domain::{AppSettings, ThemePreference};

/// Minimum supported UI scale factor in Appearance settings.
pub const MIN_FONT_SCALE: f32 = 0.85;

/// Maximum supported UI scale factor in Appearance settings.
pub const MAX_FONT_SCALE: f32 = 1.40;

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
    pub border_focus: Color32,
}

impl ThemeTokens {
    /// Default WCAG AA dark theme tokens.
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            bg_canvas: Color32::from_rgb(18, 20, 23),
            bg_sidebar: Color32::from_rgb(24, 27, 32),
            bg_elevated: Color32::from_rgb(31, 36, 43),
            bg_input: Color32::from_rgb(14, 16, 19),
            text_primary: Color32::from_rgb(241, 244, 248),
            text_secondary: Color32::from_rgb(182, 192, 204),
            text_muted: Color32::from_rgb(148, 160, 176),
            accent_primary: Color32::from_rgb(37, 99, 235),
            accent_text: Color32::from_rgb(255, 255, 255),
            status_ok: Color32::from_rgb(74, 222, 128),
            status_warn: Color32::from_rgb(251, 191, 36),
            status_error: Color32::from_rgb(248, 113, 113),
            border_subtle: Color32::from_rgb(46, 53, 64),
            border_focus: Color32::from_rgb(122, 184, 255),
        }
    }

    /// WCAG AA light theme tokens.
    #[must_use]
    pub const fn light() -> Self {
        Self {
            bg_canvas: Color32::from_rgb(248, 250, 252),
            bg_sidebar: Color32::from_rgb(239, 243, 248),
            bg_elevated: Color32::from_rgb(255, 255, 255),
            bg_input: Color32::from_rgb(255, 255, 255),
            text_primary: Color32::from_rgb(17, 24, 39),
            text_secondary: Color32::from_rgb(55, 65, 81),
            text_muted: Color32::from_rgb(75, 85, 99),
            accent_primary: Color32::from_rgb(29, 78, 216),
            accent_text: Color32::from_rgb(255, 255, 255),
            status_ok: Color32::from_rgb(21, 128, 61),
            status_warn: Color32::from_rgb(154, 52, 18),
            status_error: Color32::from_rgb(185, 28, 28),
            border_subtle: Color32::from_rgb(203, 213, 225),
            border_focus: Color32::from_rgb(29, 78, 216),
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
                Color32::from_rgb(43, 50, 61),
                Color32::from_rgb(52, 62, 77),
                Color32::from_rgb(38, 44, 53),
                Color32::from_rgb(30, 58, 138),
                Color32::from_rgb(122, 184, 255),
            )
        } else {
            (
                Color32::from_rgb(226, 232, 240),
                Color32::from_rgb(203, 213, 225),
                Color32::from_rgb(226, 232, 240),
                Color32::from_rgb(219, 234, 254),
                Color32::from_rgb(29, 78, 216),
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
        visuals.window_corner_radius = CornerRadius::same(12);
        visuals.menu_corner_radius = CornerRadius::same(8);
        visuals.button_frame = true;

        visuals.selection = Selection {
            bg_fill: selection_bg,
            stroke: Stroke::new(1.5, self.border_focus),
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
                corner_radius: CornerRadius::same(6),
                expansion: 0.0,
            },
            inactive: WidgetVisuals {
                weak_bg_fill: self.bg_elevated,
                bg_fill: self.bg_elevated,
                bg_stroke: Stroke::new(1.0, self.border_subtle),
                fg_stroke: Stroke::new(1.0, self.text_primary),
                corner_radius: CornerRadius::same(6),
                expansion: 0.0,
            },
            hovered: WidgetVisuals {
                weak_bg_fill: hover_bg,
                bg_fill: hover_bg,
                bg_stroke: Stroke::new(1.0, self.border_focus),
                fg_stroke: Stroke::new(1.5, self.text_primary),
                corner_radius: CornerRadius::same(6),
                expansion: 0.0,
            },
            active: WidgetVisuals {
                weak_bg_fill: active_bg,
                bg_fill: active_bg,
                bg_stroke: Stroke::new(1.5, self.border_focus),
                fg_stroke: Stroke::new(1.5, self.text_primary),
                corner_radius: CornerRadius::same(6),
                expansion: 0.0,
            },
            open: WidgetVisuals {
                weak_bg_fill: open_bg,
                bg_fill: open_bg,
                bg_stroke: Stroke::new(1.0, self.border_subtle),
                fg_stroke: Stroke::new(1.0, self.text_primary),
                corner_radius: CornerRadius::same(6),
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
