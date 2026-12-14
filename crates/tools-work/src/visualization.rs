//! Data Visualization & Infographic Engine (`M11 §13`).
//!
//! Converts validated datasets + structured chart specifications into deterministic accessible
//! SVG (and optional PNG via `resvg`), never inventing missing values and explicitly tagging
//! data origin (`Measured`, `Calculated`, `Illustrative`).

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::design::{ArtifactThemeMode, DesignTokens};
use crate::error::WorkToolError;
use crate::rendering::{rasterize_svg_to_png, xml_escape};
use crate::spreadsheet::{InferredColumnType, TabularDataset};
use crate::web_artifacts::sanitize_svg;

/// Explicit provenance distinguishing real data from illustrative examples (`M11 §13.1`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataOrigin {
    #[default]
    Measured,
    Calculated,
    Illustrative,
}

impl DataOrigin {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Measured => "Measured dataset",
            Self::Calculated => "Calculated query result",
            Self::Illustrative => "Illustrative (model-generated)",
        }
    }
}

/// Supported chart types (`M11 §13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartKind {
    Bar,
    HorizontalBar,
    Line,
    Area,
    Pie,
    Donut,
    Scatter,
    Histogram,
    StackedBar,
    Comparison,
}

/// One validated data series mapped explicitly from a dataset column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartSeriesSpec {
    pub label: String,
    pub value_column: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// Structured chart configuration submitted by the Work Agent (`M11 §13`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartSpec {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub kind: ChartKind,
    pub table_name: String,
    pub category_column: String,
    pub series: Vec<ChartSeriesSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x_axis_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y_axis_label: Option<String>,
    #[serde(default)]
    pub data_origin: DataOrigin,
    #[serde(default)]
    pub theme: ArtifactThemeMode,
    #[serde(default = "default_chart_width")]
    pub width: u32,
    #[serde(default = "default_chart_height")]
    pub height: u32,
}

const fn default_chart_width() -> u32 {
    760
}
const fn default_chart_height() -> u32 {
    440
}

/// Resolved numeric point preserving explicit missing-value skips (never fabricated!).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedSeries {
    pub label: String,
    pub values: Vec<Option<f64>>,
    pub missing_count: usize,
}

/// Validated & rendered chart output with accessible alt-text and provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderedChart {
    pub title: String,
    pub kind: ChartKind,
    pub data_origin: DataOrigin,
    pub source_filename: String,
    pub source_table: String,
    pub categories: Vec<String>,
    pub series: Vec<ResolvedSeries>,
    pub alt_description: String,
    pub svg: String,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Validates `spec` against `dataset` strictly (rejecting missing columns, incompatible types,
/// and empty data without ever fabricating missing values) and renders deterministic SVG.
pub fn render_chart(
    spec: &ChartSpec,
    dataset: &TabularDataset,
) -> Result<RenderedChart, WorkToolError> {
    if spec.title.trim().is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "chart title must not be empty".to_owned(),
        ));
    }
    if spec.series.is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "chart must define at least one series".to_owned(),
        ));
    }
    let table = dataset.find_table(&spec.table_name).ok_or_else(|| {
        WorkToolError::SchemaValidation(format!(
            "referenced table '{}' not found in dataset '{}'",
            spec.table_name, dataset.source_filename
        ))
    })?;

    let cat_idx = table
        .columns
        .iter()
        .position(|c| {
            c.name.eq_ignore_ascii_case(&spec.category_column)
                || c.sql_name.eq_ignore_ascii_case(&spec.category_column)
        })
        .ok_or_else(|| {
            WorkToolError::SchemaValidation(format!(
                "category column '{}' not found in table '{}'",
                spec.category_column, table.name
            ))
        })?;

    if matches!(spec.kind, ChartKind::Scatter) {
        let cat_type = table.columns[cat_idx].data_type;
        if !matches!(
            cat_type,
            InferredColumnType::Integer | InferredColumnType::Float
        ) {
            return Err(WorkToolError::SchemaValidation(format!(
                "scatter plot x-axis column '{}' must be numeric (got {:?})",
                spec.category_column, cat_type
            )));
        }
    }

    let mut series_indices = Vec::with_capacity(spec.series.len());
    for s in &spec.series {
        let idx = table
            .columns
            .iter()
            .position(|c| {
                c.name.eq_ignore_ascii_case(&s.value_column)
                    || c.sql_name.eq_ignore_ascii_case(&s.value_column)
            })
            .ok_or_else(|| {
                WorkToolError::SchemaValidation(format!(
                    "series column '{}' not found in table '{}'",
                    s.value_column, table.name
                ))
            })?;
        let col_type = table.columns[idx].data_type;
        if !matches!(
            col_type,
            InferredColumnType::Integer | InferredColumnType::Float
        ) {
            return Err(WorkToolError::SchemaValidation(format!(
                "series column '{}' must contain numeric data for chart rendering (inferred type: {:?})",
                s.value_column, col_type
            )));
        }
        series_indices.push((s, idx));
    }

    let mut categories = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        categories.push(row.get(cat_idx).cloned().unwrap_or_default());
    }

    let mut warnings = Vec::new();
    let mut resolved_series = Vec::with_capacity(series_indices.len());
    let mut any_valid_point = false;

    for (s_spec, col_idx) in series_indices {
        let mut values = Vec::with_capacity(table.rows.len());
        let mut missing_count = 0usize;
        for row in &table.rows {
            let raw = row.get(col_idx).map(String::as_str).unwrap_or("").trim();
            if raw.is_empty() {
                values.push(None);
                missing_count += 1;
            } else if let Ok(v) = raw.replace(',', "").parse::<f64>()
                && v.is_finite()
            {
                values.push(Some(v));
                any_valid_point = true;
            } else {
                values.push(None);
                missing_count += 1;
            }
        }
        if missing_count > 0 {
            warnings.push(format!(
                "Series '{}' has {missing_count} missing or non-numeric cell(s); skipped without fabricating values.",
                s_spec.label
            ));
        }
        resolved_series.push(ResolvedSeries {
            label: s_spec.label.clone(),
            values,
            missing_count,
        });
    }

    if !any_valid_point || categories.is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "chart contains zero valid numeric data points".to_owned(),
        ));
    }

    let tokens = DesignTokens::for_mode(spec.theme);
    let raw_svg = build_chart_svg(spec, &categories, &resolved_series, &tokens);
    let sanitized = sanitize_svg(&raw_svg)?;

    let alt_description = format!(
        "{} ({:?} chart, {} categories, {} series, origin: {}).",
        spec.title,
        spec.kind,
        categories.len(),
        resolved_series.len(),
        spec.data_origin.label()
    );

    Ok(RenderedChart {
        title: spec.title.clone(),
        kind: spec.kind,
        data_origin: spec.data_origin,
        source_filename: dataset.source_filename.clone(),
        source_table: table.name.clone(),
        categories,
        series: resolved_series,
        alt_description,
        svg: sanitized.sanitized_svg,
        warnings,
    })
}

fn build_chart_svg(
    spec: &ChartSpec,
    categories: &[String],
    series: &[ResolvedSeries],
    tokens: &DesignTokens,
) -> String {
    let w = spec.width.clamp(360, 1600) as f64;
    let h = spec.height.clamp(240, 1200) as f64;
    let margin_l = 74.0;
    let margin_r = 28.0;
    let margin_t = 68.0;
    let margin_b = 74.0;
    let plot_w = (w - margin_l - margin_r).max(120.0);
    let plot_h = (h - margin_t - margin_b).max(100.0);

    let mut max_val = 0.0f64;
    for s in series {
        for v in s.values.iter().flatten() {
            if *v > max_val {
                max_val = *v;
            }
        }
    }
    if matches!(spec.kind, ChartKind::StackedBar) {
        max_val = 0.0;
        for idx in 0..categories.len() {
            let sum: f64 = series
                .iter()
                .filter_map(|s| s.values.get(idx).copied().flatten())
                .filter(|v| *v > 0.0)
                .sum();
            if sum > max_val {
                max_val = sum;
            }
        }
    }
    if max_val <= 0.0 {
        max_val = 1.0;
    }

    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w:.0} {h:.0}\" width=\"{w:.0}\" height=\"{h:.0}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(&spec.title)
    );
    let _ = writeln!(&mut svg, "  <title>{}</title>", xml_escape(&spec.title));
    let _ = writeln!(
        &mut svg,
        "  <rect width=\"{w:.0}\" height=\"{h:.0}\" rx=\"10\" fill=\"{}\"/>",
        tokens.bg_page
    );
    let _ = writeln!(
        &mut svg,
        "  <text x=\"24\" y=\"32\" font-family=\"sans-serif\" font-size=\"18\" font-weight=\"bold\" fill=\"{}\">{}</text>",
        tokens.text_primary,
        xml_escape(&spec.title)
    );
    let subtitle_line = spec
        .subtitle
        .clone()
        .unwrap_or_else(|| format!("Origin: {}", spec.data_origin.label()));
    let _ = writeln!(
        &mut svg,
        "  <text x=\"24\" y=\"50\" font-family=\"sans-serif\" font-size=\"11\" fill=\"{}\">{}</text>",
        tokens.text_secondary,
        xml_escape(&subtitle_line)
    );

    match spec.kind {
        ChartKind::Pie | ChartKind::Donut => {
            let cx = w * 0.42;
            let cy = margin_t + plot_h * 0.5;
            let r = (plot_w.min(plot_h) * 0.42).max(40.0);
            let total: f64 = series[0]
                .values
                .iter()
                .flatten()
                .filter(|v| **v > 0.0)
                .sum();
            let total = total.max(1e-9);
            let mut angle = -std::f64::consts::FRAC_PI_2;
            for (idx, cat) in categories.iter().enumerate() {
                let Some(val) = series[0].values.get(idx).copied().flatten() else {
                    continue;
                };
                if val <= 0.0 {
                    continue;
                }
                let sweep = (val / total) * std::f64::consts::TAU;
                let end = angle + sweep;
                let x1 = cx + r * angle.cos();
                let y1 = cy + r * angle.sin();
                let x2 = cx + r * end.cos();
                let y2 = cy + r * end.sin();
                let large_arc = i32::from(sweep > std::f64::consts::PI);
                let color = &tokens.chart_palette[idx % tokens.chart_palette.len()];
                let _ = writeln!(
                    &mut svg,
                    "  <path d=\"M {cx:.1} {cy:.1} L {x1:.1} {y1:.1} A {r:.1} {r:.1} 0 {large_arc} 1 {x2:.1} {y2:.1} Z\" fill=\"{color}\"/>"
                );
                let ly = margin_t + 18.0 + (idx as f64) * 20.0;
                let lx = w * 0.72;
                if ly < h - 24.0 {
                    let _ = writeln!(
                        &mut svg,
                        "  <rect x=\"{lx:.1}\" y=\"{:.1}\" width=\"10\" height=\"10\" rx=\"2\" fill=\"{color}\"/>",
                        ly - 9.0
                    );
                    let pct = (val / total) * 100.0;
                    let _ = writeln!(
                        &mut svg,
                        "  <text x=\"{:.1}\" y=\"{ly:.1}\" font-family=\"sans-serif\" font-size=\"11\" fill=\"{}\">{} ({pct:.1}%)</text>",
                        lx + 16.0,
                        tokens.text_primary,
                        xml_escape(cat)
                    );
                }
                angle = end;
            }
            if spec.kind == ChartKind::Donut {
                let _ = writeln!(
                    &mut svg,
                    "  <circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{:.1}\" fill=\"{}\"/>",
                    r * 0.52,
                    tokens.bg_page
                );
            }
        }
        ChartKind::HorizontalBar => {
            let n = categories.len().max(1);
            let slot_h = plot_h / (n as f64);
            let bar_h = (slot_h * 0.62).clamp(6.0, 28.0);
            for (idx, cat) in categories.iter().enumerate() {
                let y = margin_t + (idx as f64) * slot_h + (slot_h - bar_h) * 0.5;
                let _ = writeln!(
                    &mut svg,
                    "  <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" font-family=\"sans-serif\" font-size=\"10\" fill=\"{}\">{}</text>",
                    margin_l - 8.0,
                    y + bar_h * 0.72,
                    tokens.text_secondary,
                    xml_escape(&truncate_label(cat, 14))
                );
                if let Some(val) = series[0].values.get(idx).copied().flatten() {
                    let bw = ((val / max_val) * plot_w).clamp(1.0, plot_w);
                    let color = &tokens.chart_palette[0];
                    let _ = writeln!(
                        &mut svg,
                        "  <rect x=\"{margin_l:.1}\" y=\"{y:.1}\" width=\"{bw:.1}\" height=\"{bar_h:.1}\" rx=\"3\" fill=\"{color}\"/>"
                    );
                }
            }
        }
        ChartKind::Line | ChartKind::Area | ChartKind::Scatter => {
            draw_axes_and_grid(
                &mut svg, margin_l, margin_t, plot_w, plot_h, max_val, tokens,
            );
            let n = categories.len().max(1);
            for (s_idx, s) in series.iter().enumerate() {
                let color = &tokens.chart_palette[s_idx % tokens.chart_palette.len()];
                let mut pts = Vec::new();
                for (i, val_opt) in s.values.iter().enumerate() {
                    if let Some(val) = val_opt {
                        let x = if n == 1 {
                            margin_l + plot_w * 0.5
                        } else {
                            margin_l + (i as f64 / (n - 1) as f64) * plot_w
                        };
                        let y = margin_t + plot_h - ((val / max_val) * plot_h).clamp(0.0, plot_h);
                        pts.push((x, y));
                    }
                }
                if spec.kind == ChartKind::Area && pts.len() >= 2 {
                    let mut d = format!("M {:.1} {:.1} ", pts[0].0, margin_t + plot_h);
                    for (x, y) in &pts {
                        let _ = write!(&mut d, "L {x:.1} {y:.1} ");
                    }
                    let last_x = pts.last().unwrap().0;
                    let _ = write!(&mut d, "L {last_x:.1} {:.1} Z", margin_t + plot_h);
                    let _ = writeln!(
                        &mut svg,
                        "  <path d=\"{d}\" fill=\"{color}\" fill-opacity=\"0.20\"/>"
                    );
                }
                if spec.kind != ChartKind::Scatter && pts.len() >= 2 {
                    let points_attr: String = pts
                        .iter()
                        .map(|(x, y)| format!("{x:.1},{y:.1}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let _ = writeln!(
                        &mut svg,
                        "  <polyline fill=\"none\" stroke=\"{color}\" stroke-width=\"2.2\" points=\"{points_attr}\"/>"
                    );
                }
                for (x, y) in pts {
                    let _ = writeln!(
                        &mut svg,
                        "  <circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"3.5\" fill=\"{color}\"/>"
                    );
                }
            }
            draw_category_labels(
                &mut svg,
                categories,
                margin_l,
                margin_t + plot_h,
                plot_w,
                tokens,
            );
        }
        ChartKind::Bar | ChartKind::Histogram | ChartKind::StackedBar | ChartKind::Comparison => {
            draw_axes_and_grid(
                &mut svg, margin_l, margin_t, plot_w, plot_h, max_val, tokens,
            );
            let n = categories.len().max(1);
            let group_w = plot_w / (n as f64);
            let s_count = series.len().max(1);
            for idx in 0..n {
                if spec.kind == ChartKind::StackedBar {
                    let bw = (group_w * 0.62).clamp(6.0, 48.0);
                    let x = margin_l + (idx as f64) * group_w + (group_w - bw) * 0.5;
                    let mut y_base = margin_t + plot_h;
                    for (s_idx, s) in series.iter().enumerate() {
                        if let Some(val) = s.values.get(idx).copied().flatten()
                            && val > 0.0
                        {
                            let bh = ((val / max_val) * plot_h).clamp(1.0, plot_h);
                            y_base -= bh;
                            let color = &tokens.chart_palette[s_idx % tokens.chart_palette.len()];
                            let _ = writeln!(
                                &mut svg,
                                "  <rect x=\"{x:.1}\" y=\"{y_base:.1}\" width=\"{bw:.1}\" height=\"{bh:.1}\" fill=\"{color}\"/>"
                            );
                        }
                    }
                } else {
                    let inner_w = group_w * 0.72;
                    let bw = (inner_w / s_count as f64).clamp(4.0, 36.0);
                    let start_x =
                        margin_l + (idx as f64) * group_w + (group_w - bw * s_count as f64) * 0.5;
                    for (s_idx, s) in series.iter().enumerate() {
                        if let Some(val) = s.values.get(idx).copied().flatten() {
                            let bh = ((val / max_val) * plot_h).clamp(1.0, plot_h);
                            let x = start_x + (s_idx as f64) * bw;
                            let y = margin_t + plot_h - bh;
                            let color = &tokens.chart_palette[s_idx % tokens.chart_palette.len()];
                            let _ = writeln!(
                                &mut svg,
                                "  <rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{bh:.1}\" rx=\"2\" fill=\"{color}\"/>",
                                (bw - 2.0).max(2.0)
                            );
                        }
                    }
                }
            }
            draw_category_labels(
                &mut svg,
                categories,
                margin_l,
                margin_t + plot_h,
                plot_w,
                tokens,
            );
        }
    }

    // Legend strip
    if series.len() > 1 && !matches!(spec.kind, ChartKind::Pie | ChartKind::Donut) {
        let mut lx = margin_l;
        let ly = h - 18.0;
        for (s_idx, s) in series.iter().enumerate() {
            let color = &tokens.chart_palette[s_idx % tokens.chart_palette.len()];
            let _ = writeln!(
                &mut svg,
                "  <rect x=\"{lx:.1}\" y=\"{:.1}\" width=\"10\" height=\"10\" rx=\"2\" fill=\"{color}\"/>",
                ly - 9.0
            );
            let _ = writeln!(
                &mut svg,
                "  <text x=\"{:.1}\" y=\"{ly:.1}\" font-family=\"sans-serif\" font-size=\"10\" fill=\"{}\">{}</text>",
                lx + 14.0,
                tokens.text_secondary,
                xml_escape(&s.label)
            );
            lx += (s.label.len() as f64) * 6.5 + 32.0;
        }
    }

    svg.push_str("</svg>\n");
    svg
}

fn draw_axes_and_grid(
    svg: &mut String,
    x0: f64,
    y0: f64,
    w: f64,
    h: f64,
    max_val: f64,
    tokens: &DesignTokens,
) {
    for step in 0..=4 {
        let frac = step as f64 / 4.0;
        let y = y0 + h - frac * h;
        let label_val = max_val * frac;
        let _ = writeln!(
            svg,
            "  <line x1=\"{x0:.1}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" stroke=\"{}\" stroke-width=\"1\"/>",
            x0 + w,
            tokens.border_subtle
        );
        let _ = writeln!(
            svg,
            "  <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" font-family=\"sans-serif\" font-size=\"10\" fill=\"{}\">{label_val:.1}</text>",
            x0 - 8.0,
            y + 3.0,
            tokens.text_secondary
        );
    }
}

fn draw_category_labels(
    svg: &mut String,
    categories: &[String],
    x0: f64,
    y_axis: f64,
    w: f64,
    tokens: &DesignTokens,
) {
    let n = categories.len().max(1);
    let step = (n / 10).max(1);
    let group_w = w / (n as f64);
    for (idx, cat) in categories.iter().enumerate() {
        if idx % step != 0 {
            continue;
        }
        let cx = x0 + (idx as f64 + 0.5) * group_w;
        let _ = writeln!(
            svg,
            "  <text x=\"{cx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"10\" fill=\"{}\">{}</text>",
            y_axis + 18.0,
            tokens.text_secondary,
            xml_escape(&truncate_label(cat, 12))
        );
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

// ---------------------------------------------------------------------------
// Infographic Generation (`M11 §13.2`)
// ---------------------------------------------------------------------------

/// One KPI highlight card inside a structured [`InfographicSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfographicStatCard {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<String>,
    #[serde(default)]
    pub data_origin: DataOrigin,
}

/// One narrative section inside a structured [`InfographicSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfographicSection {
    pub heading: String,
    pub body: String,
}

/// Structured Infographic specification rendered deterministically into SVG + optional PNG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfographicSpec {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub stats: Vec<InfographicStatCard>,
    pub sections: Vec<InfographicSection>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub theme: ArtifactThemeMode,
}

/// Rendered Infographic containing validated SVG and optional PNG bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedInfographic {
    pub title: String,
    pub svg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png_bytes: Option<Vec<u8>>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Validates layout constraints and renders a structured [`InfographicSpec`] deterministically.
pub fn render_infographic(
    spec: &InfographicSpec,
    include_png: bool,
) -> Result<RenderedInfographic, WorkToolError> {
    if spec.title.trim().is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "infographic title must not be empty".to_owned(),
        ));
    }
    if spec.stats.is_empty() && spec.sections.is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "infographic must include at least one stat card or narrative section".to_owned(),
        ));
    }
    let mut warnings = Vec::new();
    if spec.stats.len() > 6 {
        warnings.push("Infographic capped stat cards at 6 to prevent layout overflow".to_owned());
    }

    let tokens = DesignTokens::for_mode(spec.theme);
    let stats_shown = &spec.stats[..spec.stats.len().min(6)];
    let stat_rows = stats_shown.len().div_ceil(3);
    let height = 140 + stat_rows * 106 + spec.sections.len() * 88 + 64;

    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 840 {height}\" width=\"840\" height=\"{height}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(&spec.title)
    );
    let _ = writeln!(
        &mut svg,
        "  <rect width=\"840\" height=\"{height}\" rx=\"14\" fill=\"{}\"/>",
        tokens.bg_page
    );
    let _ = writeln!(
        &mut svg,
        "  <rect x=\"0\" y=\"0\" width=\"840\" height=\"86\" rx=\"14\" fill=\"{}\"/>",
        tokens.accent_primary
    );
    let _ = writeln!(
        &mut svg,
        "  <text x=\"32\" y=\"42\" font-family=\"sans-serif\" font-size=\"22\" font-weight=\"bold\" fill=\"#FFFFFF\">{}</text>",
        xml_escape(&truncate_label(&spec.title, 54))
    );
    if let Some(ref sub) = spec.subtitle {
        let _ = writeln!(
            &mut svg,
            "  <text x=\"32\" y=\"66\" font-family=\"sans-serif\" font-size=\"12\" fill=\"#E0F2FE\">{}</text>",
            xml_escape(&truncate_label(sub, 84))
        );
    }

    let mut y = 108usize;
    for (idx, card) in stats_shown.iter().enumerate() {
        let col = idx % 3;
        let row = idx / 3;
        let cx = 32 + col * 264;
        let cy = y + row * 100;
        let _ = writeln!(
            &mut svg,
            "  <rect x=\"{cx}\" y=\"{cy}\" width=\"248\" height=\"86\" rx=\"10\" fill=\"{}\" stroke=\"{}\"/>",
            tokens.bg_surface, tokens.border_subtle
        );
        let _ = writeln!(
            &mut svg,
            "  <text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"11\" fill=\"{}\">{}</text>",
            cx + 16,
            cy + 24,
            tokens.text_secondary,
            xml_escape(&truncate_label(&card.label, 28))
        );
        let _ = writeln!(
            &mut svg,
            "  <text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"24\" font-weight=\"bold\" fill=\"{}\">{}</text>",
            cx + 16,
            cy + 56,
            tokens.accent_primary,
            xml_escape(&truncate_label(&card.value, 18))
        );
        let meta = card
            .delta
            .clone()
            .unwrap_or_else(|| card.data_origin.label().to_owned());
        let _ = writeln!(
            &mut svg,
            "  <text x=\"{}\" y=\"{}\" font-family=\"sans-serif\" font-size=\"10\" fill=\"{}\">{}</text>",
            cx + 16,
            cy + 75,
            tokens.text_secondary,
            xml_escape(&truncate_label(&meta, 32))
        );
    }
    y += stat_rows * 104 + 12;

    for sec in &spec.sections {
        let _ = writeln!(
            &mut svg,
            "  <rect x=\"32\" y=\"{y}\" width=\"776\" height=\"74\" rx=\"10\" fill=\"{}\" stroke=\"{}\"/>",
            tokens.bg_surface, tokens.border_subtle
        );
        let _ = writeln!(
            &mut svg,
            "  <text x=\"48\" y=\"{}\" font-family=\"sans-serif\" font-size=\"14\" font-weight=\"bold\" fill=\"{}\">{}</text>",
            y + 24,
            tokens.text_primary,
            xml_escape(&truncate_label(&sec.heading, 70))
        );
        let _ = writeln!(
            &mut svg,
            "  <text x=\"48\" y=\"{}\" font-family=\"sans-serif\" font-size=\"11\" fill=\"{}\">{}</text>",
            y + 48,
            tokens.text_secondary,
            xml_escape(&truncate_label(&sec.body, 108))
        );
        y += 86;
    }

    let src_footer = if spec.sources.is_empty() {
        "Generated by Kestrel Work Agent".to_owned()
    } else {
        format!("Sources: {}", spec.sources.join(" · "))
    };
    let _ = writeln!(
        &mut svg,
        "  <text x=\"32\" y=\"{}\" font-family=\"sans-serif\" font-size=\"10\" fill=\"{}\">{}</text>",
        height.saturating_sub(20),
        tokens.text_secondary,
        xml_escape(&truncate_label(&src_footer, 110))
    );
    svg.push_str("</svg>\n");

    let sanitized = sanitize_svg(&svg)?;
    let png_bytes = if include_png {
        Some(rasterize_svg_to_png(&sanitized.sanitized_svg)?)
    } else {
        None
    };

    Ok(RenderedInfographic {
        title: spec.title.clone(),
        svg: sanitized.sanitized_svg,
        png_bytes,
        warnings,
    })
}
