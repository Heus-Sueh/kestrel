//! Native WCAG AA color tokens, `fastframe-fonts` / `fastframe-text` / `fastframe-emoji`
//! typography & platform rendering, and idempotent theme application.

use std::sync::Arc;

use egui::style::{Selection, Spacing, TextCursorStyle, WidgetVisuals, Widgets};
use egui::{Color32, CornerRadius, FontData, FontFamily, FontId, Id, Stroke, TextStyle, Visuals};
use fastframe_fonts::{FontSetup, Monospace, Primary, Weight};
use fastframe_ui::{BaseColors, Colors, Look, Theme as FastframeTheme, TypeScale};
use kestrel_core::domain::{AppSettings, ThemePreference};

/// Default desktop body font size (logical points at `font_scale = 1.0`).
pub const BASE_BODY_FONT_SIZE: f32 = 15.0;

/// Minimum supported UI scale factor in Appearance settings.
pub const MIN_FONT_SCALE: f32 = 0.85;

/// Maximum supported UI scale factor in Appearance settings (supports >=150% accessibility zoom).
pub const MAX_FONT_SCALE: f32 = 1.60;

const VISUALS_INSTALLED_KEY: &str = "kestrel_theme_visuals_installed";
const FONTS_INSTALLED_KEY: &str = "kestrel_fonts_installed";
const LAST_FONT_SCALE_KEY: &str = "kestrel_last_applied_font_scale";

/// Primary monospace font key (`JetBrains Mono`, SIL OFL 1.1).
pub const FONT_KEY_JETBRAINS_MONO: &str = "kestrel_jetbrains_mono";

static JETBRAINS_MONO_FONT_BYTES: &[u8] =
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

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
    /// Default WCAG 2.2 AA Obsidian Dark theme tokens (Jan-inspired neutral charcoal + warm terracotta accent).
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            bg_canvas: Color32::from_rgb(18, 18, 18),
            bg_sidebar: Color32::from_rgb(23, 23, 23),
            bg_elevated: Color32::from_rgb(30, 30, 30),
            bg_input: Color32::from_rgb(24, 24, 24),
            text_primary: Color32::from_rgb(240, 240, 240),
            text_secondary: Color32::from_rgb(176, 176, 176),
            text_muted: Color32::from_rgb(154, 154, 154),
            accent_primary: Color32::from_rgb(184, 78, 52),
            accent_text: Color32::from_rgb(255, 255, 255),
            status_ok: Color32::from_rgb(74, 222, 128),
            status_warn: Color32::from_rgb(245, 185, 94),
            status_error: Color32::from_rgb(240, 120, 120),
            border_subtle: Color32::from_rgb(46, 46, 46),
            border_control: Color32::from_rgb(112, 112, 112),
            border_focus: Color32::from_rgb(212, 102, 72),
            focus_ring: Color32::from_rgb(255, 255, 255),
        }
    }

    /// WCAG 2.2 AA Warm Neutral Light theme tokens (studio white canvas + quiet neutral rail + warm terracotta accent).
    #[must_use]
    pub const fn light() -> Self {
        Self {
            bg_canvas: Color32::from_rgb(255, 255, 255),
            bg_sidebar: Color32::from_rgb(245, 245, 244),
            bg_elevated: Color32::from_rgb(255, 255, 255),
            bg_input: Color32::from_rgb(246, 246, 245),
            text_primary: Color32::from_rgb(23, 23, 23),
            text_secondary: Color32::from_rgb(82, 82, 82),
            text_muted: Color32::from_rgb(102, 102, 102),
            accent_primary: Color32::from_rgb(176, 68, 42),
            accent_text: Color32::from_rgb(255, 255, 255),
            status_ok: Color32::from_rgb(19, 115, 68),
            status_warn: Color32::from_rgb(150, 74, 12),
            status_error: Color32::from_rgb(186, 40, 46),
            border_subtle: Color32::from_rgb(224, 224, 221),
            border_control: Color32::from_rgb(138, 138, 136),
            border_focus: Color32::from_rgb(176, 68, 42),
            focus_ring: Color32::from_rgb(23, 23, 23),
        }
    }

    /// Subtle neutral surface fill for user chat message bubbles.
    #[must_use]
    pub const fn user_bubble_fill(dark_mode: bool) -> Color32 {
        if dark_mode {
            Color32::from_rgb(38, 38, 38)
        } else {
            Color32::from_rgb(242, 242, 240)
        }
    }

    /// Subtle surface fill for selected sidebar rows, active tabs, and quiet pills.
    #[must_use]
    pub const fn surface_selected(dark_mode: bool) -> Color32 {
        if dark_mode {
            Color32::from_rgb(42, 42, 42)
        } else {
            Color32::from_rgb(235, 235, 232)
        }
    }

    /// Quiet tinted callout surface for informational guidance banners inside dialogs and cards.
    #[must_use]
    pub const fn callout_fill(dark_mode: bool) -> Color32 {
        if dark_mode {
            Color32::from_rgb(36, 30, 28)
        } else {
            Color32::from_rgb(250, 243, 240)
        }
    }

    /// Translucent overlay scrim used during drag-and-drop file staging.
    #[must_use]
    pub fn drop_scrim(dark_mode: bool) -> Color32 {
        if dark_mode {
            Color32::from_rgba_unmultiplied(14, 14, 14, 204)
        } else {
            Color32::from_rgba_unmultiplied(250, 250, 249, 212)
        }
    }

    /// Standard Kestrel card surface (`16 pt` padding, `12 pt` corners, hairline border).
    pub fn card_frame(&self) -> egui::Frame {
        egui::Frame::NONE
            .fill(self.bg_elevated)
            .stroke(Stroke::new(1.0, self.border_subtle))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(egui::Margin::same(16))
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
                Color32::from_rgb(37, 37, 37),
                Color32::from_rgb(48, 48, 48),
                Color32::from_rgb(34, 34, 34),
                Color32::from_rgb(92, 43, 32),
                Color32::from_rgb(235, 134, 108),
            )
        } else {
            (
                Color32::from_rgb(238, 238, 236),
                Color32::from_rgb(228, 228, 225),
                Color32::from_rgb(242, 242, 240),
                Color32::from_rgb(250, 226, 219),
                Color32::from_rgb(166, 60, 35),
            )
        };

        visuals.dark_mode = dark_mode;
        visuals.override_text_color = None;
        visuals.weak_text_color = Some(self.text_secondary);
        visuals.hyperlink_color = hyperlink;
        visuals.faint_bg_color = self.bg_sidebar;
        visuals.extreme_bg_color = self.bg_input;
        visuals.text_edit_bg_color = Some(self.bg_input);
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

/// Builds a [`fastframe_ui::Theme`] matching Kestrel's WCAG AA Obsidian Dark & Warm Neutral
/// Light palettes so all `fastframe-ui` and `fastframe-ui-editor` components match Kestrel's design system.
#[must_use]
pub fn kestrel_fastframe_theme() -> FastframeTheme {
    let dark_tokens = ThemeTokens::dark();
    let light_tokens = ThemeTokens::light();

    let mut dark = Colors::from_base(
        "Kestrel Dark",
        true,
        &BaseColors {
            window: dark_tokens.bg_canvas,
            panel: dark_tokens.bg_sidebar,
            surface: dark_tokens.bg_input,
            surface_hover: Color32::from_rgb(37, 37, 37),
            surface_active: Color32::from_rgb(48, 48, 48),
            outline: dark_tokens.border_control,
            text: dark_tokens.text_primary,
            secondary: dark_tokens.text_secondary,
            accent: dark_tokens.accent_primary,
            accent_hover: Color32::from_rgb(204, 92, 63),
            on_accent: dark_tokens.accent_text,
            danger: Color32::from_rgb(196, 54, 60),
            warning: dark_tokens.status_warn,
            popover: dark_tokens.bg_elevated,
            scrim: Color32::from_black_alpha(165),
        },
    );
    dark.border = dark_tokens.border_subtle;
    dark.ring = dark_tokens.focus_ring;

    let mut light = Colors::from_base(
        "Kestrel Light",
        false,
        &BaseColors {
            window: light_tokens.bg_canvas,
            panel: light_tokens.bg_sidebar,
            surface: light_tokens.bg_input,
            surface_hover: Color32::from_rgb(238, 238, 236),
            surface_active: Color32::from_rgb(228, 228, 225),
            outline: light_tokens.border_control,
            text: light_tokens.text_primary,
            secondary: light_tokens.text_secondary,
            accent: light_tokens.accent_primary,
            accent_hover: Color32::from_rgb(156, 56, 32),
            on_accent: light_tokens.accent_text,
            danger: light_tokens.status_error,
            warning: light_tokens.status_warn,
            popover: light_tokens.bg_elevated,
            scrim: Color32::from_black_alpha(110),
        },
    );
    light.border = light_tokens.border_subtle;
    light.ring = light_tokens.focus_ring;

    FastframeTheme::new("Kestrel", light, dark)
}

/// Builds Kestrel's [`fastframe_ui::Look`] scaled to `font_scale`, keeping Kestrel's own
/// `egui::Visuals` (with `fastframe-text` coverage/hinting) intact.
#[must_use]
pub fn kestrel_fastframe_look(scale: f32) -> Look {
    let clamped = clamp_font_scale(scale);
    Look::fastframe()
        .named("Kestrel")
        .with_theme(kestrel_fastframe_theme())
        .with_shape(|shape| {
            shape.radius = 8.0;
            shape.radius_lg = 14.0;
            shape.type_scale = TypeScale::for_base_size(BASE_BODY_FONT_SIZE * clamped);
        })
        .egui_visuals(false)
}

/// Kestrel's themed [`fastframe_ui_editor::CodeEditorStyle`]: recessed code surface,
/// subtle line-number gutter, hairline borders, and theme-matched syntax colours.
#[derive(Debug, Clone, Copy, Default)]
pub struct KestrelCodeEditorStyle;

impl fastframe_ui_editor::CodeEditorStyle for KestrelCodeEditorStyle {
    fn token_color(
        &self,
        theme: &fastframe_ui::Tokens,
        kind: fastframe_ui_editor::TokenKind,
    ) -> Color32 {
        fastframe_ui_editor::code_editor_styles::Themed.token_color(theme, kind)
    }

    fn colors(&self, theme: &fastframe_ui::Tokens) -> fastframe_ui_editor::EditorColors {
        let tokens = if theme.dark {
            ThemeTokens::dark()
        } else {
            ThemeTokens::light()
        };
        fastframe_ui_editor::EditorColors {
            background: tokens.bg_sidebar,
            border: tokens.border_subtle,
            focused_border: tokens.border_focus,
            gutter: tokens.bg_input,
            line_number: tokens.text_muted,
            current_line_number: tokens.text_primary,
            current_line: ThemeTokens::surface_selected(theme.dark).gamma_multiply(0.55),
            ..fastframe_ui_editor::EditorColors::from_theme(theme)
        }
    }
}

/// Clamps a user-configured font scale to the supported UI bounds (`0.85..=1.60`).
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

/// Installs `fastframe-fonts` (`Inter` 4.001 at 400/500/600/700 weights + OS script fallbacks +
/// bundled `JetBrains Mono`), `fastframe-text` desktop hinting, `fastframe-icons` Lucide SVG
/// loader, and `fastframe-emoji`'s off-thread colour emoji plugin idempotently on `ctx`.
pub fn install_fonts(ctx: &egui::Context) {
    let marker_id = Id::unique(FONTS_INSTALLED_KEY);
    if ctx.data(|d| d.get_temp::<bool>(marker_id).unwrap_or(false)) {
        return;
    }

    let mut fonts = FontSetup::default()
        .primary(Primary::Inter)
        .weights(&[Weight::Medium, Weight::SemiBold, Weight::Bold])
        .monospace(Monospace::Font {
            name: FONT_KEY_JETBRAINS_MONO.to_owned(),
            data: Arc::new(FontData::from_static(JETBRAINS_MONO_FONT_BYTES)),
        })
        .system_fallbacks(true)
        .definitions();

    let rendering = fastframe_text::detect();
    rendering.apply_to(&mut fonts);
    // epaint ships its monochrome emoji fallbacks shrunk (0.81 / 0.90), which narrows
    // glyph advances and makes fastframe-emoji's EmojiPlugin fit colour emoji smaller
    // than surrounding text. Restore full inline emoji room.
    for key in ["NotoEmoji-Regular", "emoji-icon-font"] {
        if let Some(data) = fonts.font_data.get_mut(key) {
            Arc::make_mut(data).tweak.scale = 1.15;
        }
    }
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|style| rendering.apply_to_visuals(&mut style.visuals));

    crate::icons::install_icons(ctx);
    ctx.add_plugin(fastframe_emoji::EmojiPlugin::default());
    ctx.data_mut(|d| d.insert_temp(marker_id, true));
}

/// Applies Kestrel's `fastframe` fonts/icons/emoji, Dark/Light styles, theme preference, and font
/// scale idempotently.
///
/// Scales typography and spacing in the installed styles instead of changing `egui`'s
/// global `zoom_factor` so `viewport().inner_rect` remains in OS logical pixels and
/// `window_size` is never distorted across restarts.
pub fn apply_theme(ctx: &egui::Context, settings: &AppSettings) {
    install_fonts(ctx);
    let marker_id = Id::unique(VISUALS_INSTALLED_KEY);
    let already_installed = ctx.data(|d| d.get_temp::<bool>(marker_id).unwrap_or(false));
    if !already_installed {
        // Keep zoom_factor locked to 1.0 so viewport inner_rect matches OS logical points.
        ctx.options_mut(|opt| opt.zoom_with_keyboard = false);
        let rendering = fastframe_text::detect();
        let mut dark = dark_visuals();
        let mut light = light_visuals();
        rendering.apply_to_visuals(&mut dark);
        rendering.apply_to_visuals(&mut light);
        ctx.set_visuals_of(egui::Theme::Dark, dark);
        ctx.set_visuals_of(egui::Theme::Light, light);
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
        fastframe_ui::set_look(ctx, kestrel_fastframe_look(target_scale));
        ctx.all_styles_mut(|style| {
            style.text_styles = scaled_text_styles(target_scale);
            style.spacing = scaled_spacing(target_scale);
            // Enforce Kestrel's event-driven zero-idle-animation policy across both egui
            // areas and fastframe-ui transitions (see fastframe_ui::motion).
            style.animation_time = 0.0;
        });
    }
}

fn scaled_text_styles(scale: f32) -> std::collections::BTreeMap<TextStyle, FontId> {
    [
        (
            TextStyle::Small,
            FontId::new(13.0 * scale, FontFamily::Proportional),
        ),
        (
            TextStyle::Body,
            FontId::new(BASE_BODY_FONT_SIZE * scale, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(14.5 * scale, FontFamily::Proportional),
        ),
        (TextStyle::Heading, Weight::SemiBold.font_id(20.0 * scale)),
        (
            TextStyle::Monospace,
            FontId::new(14.0 * scale, FontFamily::Monospace),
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
