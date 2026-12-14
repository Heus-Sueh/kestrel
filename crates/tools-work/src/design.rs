//! Reusable versioned Design System & visual tokens shared across all generated artifacts
//! (`M11 §16`).

use serde::{Deserialize, Serialize};

/// Visual color theme applied consistently across compatible artifact formats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactThemeMode {
    #[default]
    Light,
    Dark,
}

/// Versioned visual design tokens shared across HTML, SVG, charts, diagrams, PDF, DOCX, PPTX.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignTokens {
    pub version: String,
    pub id: String,
    pub mode: ArtifactThemeMode,
    pub font_sans: String,
    pub font_mono: String,
    pub bg_page: String,
    pub bg_surface: String,
    pub border_subtle: String,
    pub text_primary: String,
    pub text_secondary: String,
    pub accent_primary: String,
    pub accent_secondary: String,
    pub chart_palette: Vec<String>,
    pub spacing_unit_px: u16,
    pub content_max_width_px: u16,
}

impl DesignTokens {
    /// Clean publication-ready light design tokens (default for documents, reports, charts).
    #[must_use]
    pub fn kestrel_light() -> Self {
        Self {
            version: "1.0.0".to_owned(),
            id: "kestrel-light".to_owned(),
            mode: ArtifactThemeMode::Light,
            font_sans: "Inter, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif"
                .to_owned(),
            font_mono: "'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, monospace"
                .to_owned(),
            bg_page: "#FFFFFF".to_owned(),
            bg_surface: "#F8FAFC".to_owned(),
            border_subtle: "#E2E8F0".to_owned(),
            text_primary: "#0F172A".to_owned(),
            text_secondary: "#475569".to_owned(),
            accent_primary: "#0284C7".to_owned(),
            accent_secondary: "#0D9488".to_owned(),
            chart_palette: vec![
                "#0284C7".to_owned(),
                "#0D9488".to_owned(),
                "#6366F1".to_owned(),
                "#D97706".to_owned(),
                "#DC2626".to_owned(),
                "#7C3AED".to_owned(),
            ],
            spacing_unit_px: 8,
            content_max_width_px: 960,
        }
    }

    /// High-contrast dark design tokens aligned with Kestrel's desktop dark theme.
    #[must_use]
    pub fn kestrel_dark() -> Self {
        Self {
            version: "1.0.0".to_owned(),
            id: "kestrel-dark".to_owned(),
            mode: ArtifactThemeMode::Dark,
            font_sans: "Inter, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif"
                .to_owned(),
            font_mono: "'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, monospace"
                .to_owned(),
            bg_page: "#121212".to_owned(),
            bg_surface: "#1B1B1B".to_owned(),
            border_subtle: "#2E2E2E".to_owned(),
            text_primary: "#F3F4F6".to_owned(),
            text_secondary: "#A1A1AA".to_owned(),
            accent_primary: "#38BDF8".to_owned(),
            accent_secondary: "#2DD4BF".to_owned(),
            chart_palette: vec![
                "#38BDF8".to_owned(),
                "#2DD4BF".to_owned(),
                "#818CF8".to_owned(),
                "#FBBF24".to_owned(),
                "#F87171".to_owned(),
                "#A78BFA".to_owned(),
            ],
            spacing_unit_px: 8,
            content_max_width_px: 960,
        }
    }

    #[must_use]
    pub fn for_mode(mode: ArtifactThemeMode) -> Self {
        match mode {
            ArtifactThemeMode::Light => Self::kestrel_light(),
            ArtifactThemeMode::Dark => Self::kestrel_dark(),
        }
    }

    /// Emits deterministic CSS custom properties derived from this token set.
    #[must_use]
    pub fn to_css_variables(&self) -> String {
        format!(
            ":root {{\n  --font-sans: {};\n  --font-mono: {};\n  --bg-page: {};\n  --bg-surface: {};\n  --border-subtle: {};\n  --text-primary: {};\n  --text-secondary: {};\n  --accent-primary: {};\n  --accent-secondary: {};\n  --space-unit: {}px;\n  --max-width: {}px;\n}}",
            self.font_sans,
            self.font_mono,
            self.bg_page,
            self.bg_surface,
            self.border_subtle,
            self.text_primary,
            self.text_secondary,
            self.accent_primary,
            self.accent_secondary,
            self.spacing_unit_px,
            self.content_max_width_px,
        )
    }
}
