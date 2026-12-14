//! Structured Diagram & Mermaid Generation Engine (`M11 §15`).
//!
//! Validates Mermaid syntax, blocks unsafe directives (local resource access, JS `click`
//! callbacks, untrusted `%%{init:...}` URLs), preserves Mermaid source, and renders
//! deterministic structured SVG diagrams without requiring the model to calculate coordinates.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::design::{ArtifactThemeMode, DesignTokens};
use crate::error::WorkToolError;
use crate::rendering::xml_escape;
use crate::web_artifacts::sanitize_svg;

/// Maximum nodes rendered in a single diagram to enforce bounded layouts.
pub const MAX_DIAGRAM_NODES: usize = 120;
/// Maximum edges rendered in a single diagram.
pub const MAX_DIAGRAM_EDGES: usize = 300;

/// Supported diagram categories (`M11 §15`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagramKind {
    Flowchart,
    Sequence,
    Class,
    EntityRelationship,
    Architecture,
    Process,
    State,
    Dependency,
    DataFlow,
    Org,
}

impl DiagramKind {
    #[must_use]
    pub const fn mermaid_header(self) -> &'static str {
        match self {
            Self::Flowchart
            | Self::Architecture
            | Self::Process
            | Self::Dependency
            | Self::DataFlow
            | Self::Org => "flowchart TD",
            Self::Sequence => "sequenceDiagram",
            Self::Class => "classDiagram",
            Self::EntityRelationship => "erDiagram",
            Self::State => "stateDiagram-v2",
        }
    }
}

/// One node in a structured [`DiagramSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramNode {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
}

/// One directed relationship between two nodes in a [`DiagramSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramEdge {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Structured diagram specification supplied by the Work Agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagramSpec {
    pub title: String,
    pub kind: DiagramKind,
    pub nodes: Vec<DiagramNode>,
    pub edges: Vec<DiagramEdge>,
    #[serde(default)]
    pub theme: ArtifactThemeMode,
}

/// Validated diagram output containing both preserved Mermaid source and sanitized SVG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedDiagram {
    pub title: String,
    pub kind: DiagramKind,
    pub mermaid_source: String,
    pub svg: String,
    pub node_count: usize,
    pub edge_count: usize,
}

/// Validates raw Mermaid syntax and blocks unsafe directives (`M11 §15`).
pub fn validate_mermaid_source(source: &str) -> Result<DiagramKind, WorkToolError> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "Mermaid diagram source must not be empty".to_owned(),
        ));
    }
    if trimmed.len() > 64 * 1024 {
        return Err(WorkToolError::SchemaValidation(
            "Mermaid diagram exceeds 64 KiB rendering bound".to_owned(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    for forbidden in [
        "javascript:",
        "file://",
        "<script",
        "onerror=",
        "onload=",
        "click ",
        "%%{init:",
    ] {
        if lower.contains(forbidden) {
            return Err(WorkToolError::SecurityViolation(format!(
                "Mermaid directive '{forbidden}' is blocked by Kestrel's controlled diagram sandbox"
            )));
        }
    }

    let first_line = trimmed
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("%%"))
        .ok_or_else(|| {
            WorkToolError::SchemaValidation("Mermaid diagram has no valid header".to_owned())
        })?;
    let fl = first_line.to_ascii_lowercase();
    if fl.starts_with("flowchart ") || fl.starts_with("graph ") {
        Ok(DiagramKind::Flowchart)
    } else if fl.starts_with("sequencediagram") {
        Ok(DiagramKind::Sequence)
    } else if fl.starts_with("classdiagram") {
        Ok(DiagramKind::Class)
    } else if fl.starts_with("erdiagram") {
        Ok(DiagramKind::EntityRelationship)
    } else if fl.starts_with("statediagram") {
        Ok(DiagramKind::State)
    } else {
        Err(WorkToolError::SchemaValidation(format!(
            "unsupported or invalid Mermaid diagram header '{first_line}'"
        )))
    }
}

/// Validates a [`DiagramSpec`], emits canonical Mermaid source, and renders deterministic SVG.
pub fn render_structured_diagram(spec: &DiagramSpec) -> Result<RenderedDiagram, WorkToolError> {
    if spec.title.trim().is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "diagram title must not be empty".to_owned(),
        ));
    }
    if spec.nodes.is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "diagram must contain at least one node".to_owned(),
        ));
    }
    if spec.nodes.len() > MAX_DIAGRAM_NODES {
        return Err(WorkToolError::SchemaValidation(format!(
            "diagram node count ({}) exceeds safety limit ({MAX_DIAGRAM_NODES})",
            spec.nodes.len()
        )));
    }
    if spec.edges.len() > MAX_DIAGRAM_EDGES {
        return Err(WorkToolError::SchemaValidation(format!(
            "diagram edge count ({}) exceeds safety limit ({MAX_DIAGRAM_EDGES})",
            spec.edges.len()
        )));
    }

    let mut node_ids = BTreeSet::new();
    for node in &spec.nodes {
        if node.id.trim().is_empty() {
            return Err(WorkToolError::SchemaValidation(
                "diagram node id must not be empty".to_owned(),
            ));
        }
        if !node_ids.insert(node.id.clone()) {
            return Err(WorkToolError::SchemaValidation(format!(
                "duplicate diagram node id '{}'",
                node.id
            )));
        }
    }
    for edge in &spec.edges {
        if !node_ids.contains(&edge.from) {
            return Err(WorkToolError::SchemaValidation(format!(
                "diagram edge references unknown source node '{}'",
                edge.from
            )));
        }
        if !node_ids.contains(&edge.to) {
            return Err(WorkToolError::SchemaValidation(format!(
                "diagram edge references unknown target node '{}'",
                edge.to
            )));
        }
    }

    let mermaid_source = build_mermaid_from_spec(spec);
    let _ = validate_mermaid_source(&mermaid_source)?;

    let tokens = DesignTokens::for_mode(spec.theme);
    let raw_svg = build_diagram_svg(spec, &tokens);
    let sanitized = sanitize_svg(&raw_svg)?;

    Ok(RenderedDiagram {
        title: spec.title.clone(),
        kind: spec.kind,
        mermaid_source,
        svg: sanitized.sanitized_svg,
        node_count: spec.nodes.len(),
        edge_count: spec.edges.len(),
    })
}

/// Parses safe Mermaid flowchart/sequence source into a [`RenderedDiagram`] with deterministic SVG.
pub fn render_mermaid_to_svg(
    title: &str,
    mermaid_source: &str,
    theme: ArtifactThemeMode,
) -> Result<RenderedDiagram, WorkToolError> {
    let kind = validate_mermaid_source(mermaid_source)?;
    let mut nodes: Vec<DiagramNode> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut edges: Vec<DiagramEdge> = Vec::new();

    for line in mermaid_source.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("%%") {
            continue;
        }
        let arrow = if trimmed.contains("-->") {
            Some("-->")
        } else if trimmed.contains("->>") {
            Some("->>")
        } else if trimmed.contains("->") {
            Some("->")
        } else {
            None
        };
        if let Some(sep) = arrow
            && let Some((lhs, rhs)) = trimmed.split_once(sep)
        {
            let (from_id, from_label) = parse_mermaid_node_token(lhs.trim());
            let (edge_label, rhs_node) = parse_mermaid_edge_label(rhs.trim());
            let (to_id, to_label) = parse_mermaid_node_token(rhs_node);
            if !from_id.is_empty() && !to_id.is_empty() {
                if seen.insert(from_id.clone()) {
                    nodes.push(DiagramNode {
                        id: from_id.clone(),
                        label: from_label,
                        group: None,
                        shape: None,
                    });
                }
                if seen.insert(to_id.clone()) {
                    nodes.push(DiagramNode {
                        id: to_id.clone(),
                        label: to_label,
                        group: None,
                        shape: None,
                    });
                }
                edges.push(DiagramEdge {
                    from: from_id,
                    to: to_id,
                    label: edge_label,
                });
            }
        }
    }

    if nodes.is_empty() {
        nodes.push(DiagramNode {
            id: "diagram".to_owned(),
            label: title.to_owned(),
            group: None,
            shape: None,
        });
    }

    let spec = DiagramSpec {
        title: title.to_owned(),
        kind,
        nodes,
        edges,
        theme,
    };
    let tokens = DesignTokens::for_mode(theme);
    let raw_svg = build_diagram_svg(&spec, &tokens);
    let sanitized = sanitize_svg(&raw_svg)?;

    Ok(RenderedDiagram {
        title: title.to_owned(),
        kind,
        mermaid_source: mermaid_source.trim().to_owned(),
        svg: sanitized.sanitized_svg,
        node_count: spec.nodes.len(),
        edge_count: spec.edges.len(),
    })
}

fn build_mermaid_from_spec(spec: &DiagramSpec) -> String {
    let mut out = format!("{}\n", spec.kind.mermaid_header());
    match spec.kind {
        DiagramKind::Sequence => {
            for node in &spec.nodes {
                let _ = writeln!(
                    &mut out,
                    "  participant {} as {}",
                    sanitize_mermaid_id(&node.id),
                    node.label.replace('\n', " ")
                );
            }
            for edge in &spec.edges {
                let lbl = edge.label.as_deref().unwrap_or("message");
                let _ = writeln!(
                    &mut out,
                    "  {}->>{}: {}",
                    sanitize_mermaid_id(&edge.from),
                    sanitize_mermaid_id(&edge.to),
                    lbl
                );
            }
        }
        DiagramKind::State => {
            for node in &spec.nodes {
                let _ = writeln!(
                    &mut out,
                    "  state \"{}\" as {}",
                    node.label.replace('"', "'"),
                    sanitize_mermaid_id(&node.id)
                );
            }
            for edge in &spec.edges {
                if let Some(ref lbl) = edge.label {
                    let _ = writeln!(
                        &mut out,
                        "  {} --> {}: {lbl}",
                        sanitize_mermaid_id(&edge.from),
                        sanitize_mermaid_id(&edge.to)
                    );
                } else {
                    let _ = writeln!(
                        &mut out,
                        "  {} --> {}",
                        sanitize_mermaid_id(&edge.from),
                        sanitize_mermaid_id(&edge.to)
                    );
                }
            }
        }
        _ => {
            for node in &spec.nodes {
                let _ = writeln!(
                    &mut out,
                    "  {}[\"{}\"]",
                    sanitize_mermaid_id(&node.id),
                    node.label.replace('"', "'")
                );
            }
            for edge in &spec.edges {
                if let Some(ref lbl) = edge.label {
                    let _ = writeln!(
                        &mut out,
                        "  {} -->|{}| {}",
                        sanitize_mermaid_id(&edge.from),
                        lbl.replace('|', "/"),
                        sanitize_mermaid_id(&edge.to)
                    );
                } else {
                    let _ = writeln!(
                        &mut out,
                        "  {} --> {}",
                        sanitize_mermaid_id(&edge.from),
                        sanitize_mermaid_id(&edge.to)
                    );
                }
            }
        }
    }
    out
}

fn build_diagram_svg(spec: &DiagramSpec, tokens: &DesignTokens) -> String {
    // Deterministic layered grid layout: assign topological layer based on incoming edges.
    let mut layer: BTreeMap<String, usize> = BTreeMap::new();
    for node in &spec.nodes {
        layer.insert(node.id.clone(), 0);
    }
    for _ in 0..spec.nodes.len() {
        let mut changed = false;
        for edge in &spec.edges {
            let from_l = *layer.get(&edge.from).unwrap_or(&0);
            let to_l = *layer.get(&edge.to).unwrap_or(&0);
            if to_l <= from_l && from_l + 1 < spec.nodes.len() {
                layer.insert(edge.to.clone(), from_l + 1);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut by_layer: BTreeMap<usize, Vec<&DiagramNode>> = BTreeMap::new();
    for node in &spec.nodes {
        let l = *layer.get(&node.id).unwrap_or(&0);
        by_layer.entry(l).or_default().push(node);
    }

    let max_cols = by_layer.values().map(Vec::len).max().unwrap_or(1);
    let layer_count = by_layer.len().max(1);
    let node_w = 180.0;
    let node_h = 52.0;
    let gap_x = 44.0;
    let gap_y = 66.0;
    let width = ((max_cols as f64) * (node_w + gap_x) + 80.0).max(520.0);
    let height = ((layer_count as f64) * (node_h + gap_y) + 110.0).max(260.0);

    let mut coords: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for (row_idx, nodes_in_row) in by_layer.values().enumerate() {
        let row_w = (nodes_in_row.len() as f64) * node_w
            + (nodes_in_row.len().saturating_sub(1) as f64) * gap_x;
        let start_x = (width - row_w) * 0.5;
        let y = 76.0 + (row_idx as f64) * (node_h + gap_y);
        for (col_idx, node) in nodes_in_row.iter().enumerate() {
            let x = start_x + (col_idx as f64) * (node_w + gap_x);
            coords.insert(node.id.clone(), (x, y));
        }
    }

    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width:.0} {height:.0}\" width=\"{width:.0}\" height=\"{height:.0}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(&spec.title)
    );
    let _ = writeln!(
        &mut svg,
        "  <defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"7\" markerHeight=\"7\" orient=\"auto-start-reverse\"><path d=\"M 0 0 L 10 5 L 0 10 z\" fill=\"{}\"/></marker></defs>",
        tokens.accent_primary
    );
    let _ = writeln!(
        &mut svg,
        "  <rect width=\"{width:.0}\" height=\"{height:.0}\" rx=\"12\" fill=\"{}\"/>",
        tokens.bg_page
    );
    let _ = writeln!(
        &mut svg,
        "  <text x=\"28\" y=\"38\" font-family=\"sans-serif\" font-size=\"17\" font-weight=\"bold\" fill=\"{}\">{}</text>",
        tokens.text_primary,
        xml_escape(&spec.title)
    );

    // Draw edges first so nodes sit cleanly on top.
    for edge in &spec.edges {
        if let (Some(&(fx, fy)), Some(&(tx, ty))) = (coords.get(&edge.from), coords.get(&edge.to)) {
            let x1 = fx + node_w * 0.5;
            let y1 = fy + node_h;
            let x2 = tx + node_w * 0.5;
            let y2 = ty;
            let _ = writeln!(
                &mut svg,
                "  <line x1=\"{x1:.1}\" y1=\"{y1:.1}\" x2=\"{x2:.1}\" y2=\"{y2:.1}\" stroke=\"{}\" stroke-width=\"1.8\" marker-end=\"url(#arrow)\"/>",
                tokens.accent_primary
            );
            if let Some(ref lbl) = edge.label {
                let mx = (x1 + x2) * 0.5;
                let my = (y1 + y2) * 0.5 - 4.0;
                let _ = writeln!(
                    &mut svg,
                    "  <text x=\"{mx:.1}\" y=\"{my:.1}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"10\" fill=\"{}\">{}</text>",
                    tokens.text_secondary,
                    xml_escape(lbl)
                );
            }
        }
    }

    for node in &spec.nodes {
        if let Some(&(x, y)) = coords.get(&node.id) {
            let _ = writeln!(
                &mut svg,
                "  <rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{node_w:.0}\" height=\"{node_h:.0}\" rx=\"8\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1.5\"/>",
                tokens.bg_surface, tokens.accent_primary
            );
            let _ = writeln!(
                &mut svg,
                "  <text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"12\" font-weight=\"bold\" fill=\"{}\">{}</text>",
                x + node_w * 0.5,
                y + node_h * 0.58,
                tokens.text_primary,
                xml_escape(&node.label)
            );
        }
    }

    svg.push_str("</svg>\n");
    svg
}

fn sanitize_mermaid_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "n".to_owned()
    } else {
        cleaned
    }
}

fn parse_mermaid_node_token(raw: &str) -> (String, String) {
    let clean = raw.trim().trim_end_matches(';');
    if let Some((id, rest)) = clean.split_once('[') {
        let lbl = rest
            .trim_end_matches(']')
            .trim_matches('"')
            .trim_matches('\'')
            .to_owned();
        (
            sanitize_mermaid_id(id),
            if lbl.is_empty() {
                id.trim().to_owned()
            } else {
                lbl
            },
        )
    } else if let Some((id, rest)) = clean.split_once('(') {
        let lbl = rest
            .trim_end_matches(')')
            .trim_matches('"')
            .trim_matches('\'')
            .to_owned();
        (
            sanitize_mermaid_id(id),
            if lbl.is_empty() {
                id.trim().to_owned()
            } else {
                lbl
            },
        )
    } else {
        let id = clean.split(':').next().unwrap_or(clean).trim();
        (sanitize_mermaid_id(id), id.to_owned())
    }
}

fn parse_mermaid_edge_label(rhs: &str) -> (Option<String>, &str) {
    if let Some(rest) = rhs.strip_prefix('|')
        && let Some((lbl, after)) = rest.split_once('|')
    {
        return (Some(lbl.trim().to_owned()), after.trim());
    }
    if let Some((node_part, msg)) = rhs.split_once(':') {
        return (Some(msg.trim().to_owned()), node_part.trim());
    }
    (None, rhs)
}
