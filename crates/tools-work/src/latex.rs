//! Deterministic LaTeX `.tex` generation and optional capability-detected isolated compilation
//! (`M11 §12.10`).
//!
//! Always distinguishes `.tex` source generation from optional PDF compilation, never executes
//! shell-escape commands (`-no-shell-escape`), and enforces strict timeouts.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::artifacts::{ContentBlock, StructuredArtifactSpec};
use crate::error::WorkToolError;

/// Explicit compilation outcome distinguishing `.tex` source generation from PDF compilation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LatexCompileOutcome {
    SourceGeneratedOnly {
        reason: String,
    },
    CompiledPdf {
        compiler: String,
        pdf_bytes_len: usize,
    },
    CompilationFailed {
        compiler: String,
        log_excerpt: String,
    },
}

/// Renders a validated [`StructuredArtifactSpec`] into clean, deterministic `.tex` source.
#[must_use]
pub fn render_latex_source(spec: &StructuredArtifactSpec) -> String {
    let mut out = String::new();
    out.push_str("\\documentclass[11pt]{article}\n");
    out.push_str("\\usepackage[utf8]{inputenc}\n");
    out.push_str("\\usepackage{amsmath,amssymb}\n");
    out.push_str("\\usepackage{booktabs}\n");
    out.push_str("\\usepackage{hyperref}\n");
    out.push_str(&format!("\\title{{{}}}\n", escape_latex(&spec.title)));
    if let Some(ref author) = spec.author {
        out.push_str(&format!("\\author{{{}}}\n", escape_latex(author)));
    }
    out.push_str("\\date{}\n\n\\begin{document}\n\\maketitle\n\n");

    if let Some(ref summary) = spec.summary {
        out.push_str("\\begin{abstract}\n");
        out.push_str(&escape_latex(summary));
        out.push_str("\n\\end{abstract}\n\n");
    }

    for sec in &spec.sections {
        let cmd = match sec.level {
            1 => "\\section",
            2 => "\\subsection",
            _ => "\\subsubsection",
        };
        out.push_str(&format!("{cmd}{{{}}}\n\n", escape_latex(&sec.heading)));
        for block in &sec.blocks {
            match block {
                ContentBlock::Heading { level, text } => {
                    let c = match level {
                        1 => "\\section",
                        2 => "\\subsection",
                        _ => "\\subsubsection",
                    };
                    out.push_str(&format!("{c}{{{}}}\n\n", escape_latex(text)));
                }
                ContentBlock::Paragraph { text } => {
                    out.push_str(&escape_latex(text));
                    out.push_str("\n\n");
                }
                ContentBlock::List { ordered, items } => {
                    let env = if *ordered { "enumerate" } else { "itemize" };
                    out.push_str(&format!("\\begin{{{env}}}\n"));
                    for item in items {
                        out.push_str(&format!("  \\item {}\n", escape_latex(item)));
                    }
                    out.push_str(&format!("\\end{{{env}}}\n\n"));
                }
                ContentBlock::Table {
                    title,
                    headers,
                    rows,
                    ..
                } => {
                    if let Some(t) = title {
                        out.push_str(&format!("\\paragraph{{{}}}\n", escape_latex(t)));
                    }
                    let cols = "l".repeat(headers.len().max(1));
                    out.push_str(&format!("\\begin{{tabular}}{{{cols}}}\n\\toprule\n"));
                    let hdr_line: Vec<String> = headers.iter().map(|h| escape_latex(h)).collect();
                    out.push_str(&hdr_line.join(" & "));
                    out.push_str(" \\\\\n\\midrule\n");
                    for row in rows {
                        let cells: Vec<String> = row.iter().map(|c| escape_latex(c)).collect();
                        out.push_str(&cells.join(" & "));
                        out.push_str(" \\\\\n");
                    }
                    out.push_str("\\bottomrule\n\\end{tabular}\n\n");
                }
                ContentBlock::Equation { latex, display } => {
                    if *display {
                        out.push_str("\\begin{equation}\n");
                        out.push_str(latex.trim());
                        out.push_str("\n\\end{equation}\n\n");
                    } else {
                        out.push_str(&format!("${}$\n\n", latex.trim()));
                    }
                }
                ContentBlock::CodeBlock { code, .. } => {
                    out.push_str("\\begin{verbatim}\n");
                    out.push_str(code);
                    out.push_str("\n\\end{verbatim}\n\n");
                }
                ContentBlock::Citation { key, text, .. } => {
                    out.push_str(&format!(
                        "% Citation [{}]: {}\n\\cite{{{}}}\n\n",
                        escape_latex(key),
                        escape_latex(text),
                        sanitize_latex_key(key)
                    ));
                }
                ContentBlock::Callout { title, body, .. } => {
                    out.push_str(&format!(
                        "\\textbf{{{}}}: {}\n\n",
                        escape_latex(title),
                        escape_latex(body)
                    ));
                }
                ContentBlock::Link { label, url } => {
                    out.push_str(&format!(
                        "\\href{{{}}}{{{}}}\n\n",
                        escape_latex(url),
                        escape_latex(label)
                    ));
                }
                ContentBlock::ImageRef { alt, caption, .. } => {
                    out.push_str(&format!(
                        "% Figure: {} ({})\n\n",
                        escape_latex(alt),
                        escape_latex(caption.as_deref().unwrap_or(""))
                    ));
                }
                ContentBlock::ChartRef { title, .. }
                | ContentBlock::DiagramRef { title, .. }
                | ContentBlock::EmbeddedArtifactRef { label: title, .. } => {
                    out.push_str(&format!(
                        "\\emph{{[Embedded visual: {}]}}\n\n",
                        escape_latex(title)
                    ));
                }
            }
        }
    }

    if !spec.sources.is_empty() {
        out.push_str("\\begin{thebibliography}{99}\n");
        for (idx, src) in spec.sources.iter().enumerate() {
            let loc = src
                .location
                .as_deref()
                .map(|l| format!(" ({})", escape_latex(l)))
                .unwrap_or_default();
            out.push_str(&format!(
                "\\bibitem{{src{}}} {}{}.\n",
                idx + 1,
                escape_latex(&src.label),
                loc
            ));
        }
        out.push_str("\\end{thebibliography}\n\n");
    }

    out.push_str("\\end{document}\n");
    out
}

/// Detects an optional local LaTeX compiler (`tectonic` or `pdflatex`) on `PATH`.
#[must_use]
pub fn detect_latex_compiler() -> Option<(String, PathBuf)> {
    for name in ["tectonic", "pdflatex"] {
        if let Some(path) = find_binary(name) {
            return Some((name.to_owned(), path));
        }
    }
    None
}

/// Optionally compiles `.tex` source inside an isolated temporary directory with shell-escape
/// strictly disabled (`-no-shell-escape`) and bounded timeout.
pub async fn compile_latex_isolated(
    tex_source: &str,
    timeout_secs: u64,
    cancel: CancellationToken,
) -> Result<(LatexCompileOutcome, Option<Vec<u8>>), WorkToolError> {
    if cancel.is_cancelled() {
        return Err(WorkToolError::Cancelled);
    }
    // Reject dangerous shell-escape primitives before invoking any compiler.
    if tex_source.contains("\\write18") || tex_source.contains("\\immediate\\write") {
        return Err(WorkToolError::SecurityViolation(
            "LaTeX source contains prohibited shell-escape commands (\\write18)".to_owned(),
        ));
    }
    let Some((compiler_name, compiler_bin)) = detect_latex_compiler() else {
        return Ok((
            LatexCompileOutcome::SourceGeneratedOnly {
                reason: "No local LaTeX compiler (tectonic or pdflatex) is installed; .tex source generated cleanly."
                    .to_owned(),
            },
            None,
        ));
    };

    let tmp_dir = tempfile::tempdir()
        .map_err(|e| WorkToolError::Io(format!("failed creating isolated LaTeX dir: {e}")))?;
    let tex_path = tmp_dir.path().join("document.tex");
    std::fs::write(&tex_path, tex_source.as_bytes())
        .map_err(|e| WorkToolError::Io(format!("failed writing temp .tex: {e}")))?;

    let mut cmd = Command::new(&compiler_bin);
    cmd.current_dir(tmp_dir.path())
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if compiler_name == "pdflatex" {
        cmd.args([
            "-no-shell-escape",
            "-interaction=nonstopmode",
            "-halt-on-error",
            "document.tex",
        ]);
    } else {
        cmd.args(["--keep-logs", "document.tex"]);
    }

    let timeout = Duration::from_secs(timeout_secs.clamp(5, 60));
    let output = tokio::select! {
        _ = cancel.cancelled() => return Err(WorkToolError::Cancelled),
        res = tokio::time::timeout(timeout, cmd.output()) => match res {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                return Ok((
                    LatexCompileOutcome::CompilationFailed {
                        compiler: compiler_name,
                        log_excerpt: format!("failed running compiler: {e}"),
                    },
                    None,
                ));
            }
            Err(_) => {
                return Ok((
                    LatexCompileOutcome::CompilationFailed {
                        compiler: compiler_name,
                        log_excerpt: "LaTeX compilation timed out".to_owned(),
                    },
                    None,
                ));
            }
        }
    };

    let pdf_path = tmp_dir.path().join("document.pdf");
    if output.status.success() && pdf_path.is_file() {
        let pdf_bytes = std::fs::read(&pdf_path)
            .map_err(|e| WorkToolError::Io(format!("failed reading compiled PDF: {e}")))?;
        let len = pdf_bytes.len();
        Ok((
            LatexCompileOutcome::CompiledPdf {
                compiler: compiler_name,
                pdf_bytes_len: len,
            },
            Some(pdf_bytes),
        ))
    } else {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let excerpt: String = combined.chars().take(1200).collect();
        Ok((
            LatexCompileOutcome::CompilationFailed {
                compiler: compiler_name,
                log_excerpt: excerpt,
            },
            None,
        ))
    }
}

fn find_binary(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let p = Path::new(&dir).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn sanitize_latex_key(key: &str) -> String {
    let cleaned: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':'))
        .collect();
    if cleaned.is_empty() {
        "ref".to_owned()
    } else {
        cleaned
    }
}

fn escape_latex(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\textbackslash{}"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '$' => out.push_str("\\$"),
            '&' => out.push_str("\\&"),
            '#' => out.push_str("\\#"),
            '%' => out.push_str("\\%"),
            '_' => out.push_str("\\_"),
            '^' => out.push_str("\\textasciicircum{}"),
            '~' => out.push_str("\\textasciitilde{}"),
            other => out.push(other),
        }
    }
    out
}
