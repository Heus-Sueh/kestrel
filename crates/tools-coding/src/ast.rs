//! Pure-Rust multi-language structural AST / symbol outline parser & hierarchical file summarizer.
//!
//! Extracts structured syntax symbols (`fn`, `struct`, `enum`, `trait`, `impl`, `class`, `def`,
//! `interface`, `type`, `const`, `module`, Markdown headings) with exact 1-based line ranges
//! for Rust, Python, TypeScript/JavaScript, Go, C/C++, Java, TOML, and Markdown.

use serde::{Deserialize, Serialize};

/// Structural symbol extracted from source code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstSymbol {
    pub kind: String,
    pub name: String,
    pub signature: String,
    pub start_line: usize,
    pub end_line: usize,
    pub depth: usize,
}

/// Concise hierarchical summary of a source file suitable for small-model context windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHierarchySummary {
    pub rel_path: String,
    pub language: String,
    pub total_lines: usize,
    pub symbols: Vec<AstSymbol>,
}

/// Detects the source language identifier from a relative file path.
#[must_use]
pub fn detect_language(rel_path: &str) -> &'static str {
    let ext = rel_path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" => "javascript",
        "go" => "go",
        "c" | "h" | "cc" | "cpp" | "hpp" => "cpp",
        "java" => "java",
        "md" => "markdown",
        "toml" => "toml",
        "json" => "json",
        _ => "text",
    }
}

/// Parses structural symbols and their 1-based line spans from `content`.
#[must_use]
pub fn parse_source_symbols(rel_path: &str, content: &str) -> Vec<AstSymbol> {
    let lang = detect_language(rel_path);
    let lines: Vec<&str> = content.lines().collect();
    match lang {
        "rust" => parse_rust_symbols(&lines),
        "python" => parse_python_symbols(&lines),
        "typescript" | "javascript" | "java" | "go" | "cpp" => parse_brace_lang_symbols(&lines),
        "markdown" => parse_markdown_headings(&lines),
        "toml" => parse_toml_tables(&lines),
        _ => Vec::new(),
    }
}

/// Produces a compact [`FileHierarchySummary`] for repository-level hierarchical summarization.
#[must_use]
pub fn summarize_file_hierarchy(rel_path: &str, content: &str) -> FileHierarchySummary {
    FileHierarchySummary {
        rel_path: rel_path.to_owned(),
        language: detect_language(rel_path).to_owned(),
        total_lines: content.lines().count(),
        symbols: parse_source_symbols(rel_path, content),
    }
}

fn parse_rust_symbols(lines: &[&str]) -> Vec<AstSymbol> {
    let mut symbols = Vec::new();
    let mut brace_depth = 0usize;

    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        let depth_at_line = brace_depth;
        if !trimmed.starts_with("//")
            && !trimmed.starts_with('*')
            && let Some((kind, name)) = match_rust_decl(trimmed)
        {
            let end_line = find_brace_block_end(lines, idx);
            symbols.push(AstSymbol {
                kind: kind.to_owned(),
                name,
                signature: trimmed.chars().take(120).collect(),
                start_line: idx + 1,
                end_line,
                depth: depth_at_line,
            });
        }
        brace_depth = update_brace_depth(brace_depth, trimmed);
    }
    symbols
}

fn match_rust_decl(trimmed: &str) -> Option<(&'static str, String)> {
    let mut rest = trimmed;
    for prefix in [
        "pub(crate) ",
        "pub(super) ",
        "pub(self) ",
        "pub ",
        "async ",
        "const ",
        "unsafe ",
        "extern \"C\" ",
    ] {
        if let Some(after) = rest.strip_prefix(prefix) {
            rest = after.trim_start();
        }
    }
    // Re-strip `async ` after `pub ` or `const `.
    if let Some(after) = rest.strip_prefix("async ") {
        rest = after.trim_start();
    }

    for (kw, kind) in [
        ("fn ", "function"),
        ("struct ", "struct"),
        ("enum ", "enum"),
        ("trait ", "trait"),
        ("mod ", "module"),
        ("type ", "type"),
        ("const ", "const"),
        ("static ", "static"),
    ] {
        if let Some(after) = rest.strip_prefix(kw) {
            let name = take_ident(after);
            if !name.is_empty() {
                return Some((kind, name));
            }
        }
    }
    if let Some(after) = rest.strip_prefix("impl")
        && (after.starts_with(' ') || after.starts_with('<'))
    {
        let target: String = after
            .split('{')
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(64)
            .collect();
        if !target.is_empty() {
            return Some(("impl", target));
        }
    }
    None
}

fn parse_python_symbols(lines: &[&str]) -> Vec<AstSymbol> {
    let mut symbols = Vec::new();
    for (idx, raw) in lines.iter().enumerate() {
        let indent = raw.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        let trimmed = raw.trim();
        let (kind, rest) = if let Some(r) = trimmed.strip_prefix("async def ") {
            ("function", r)
        } else if let Some(r) = trimmed.strip_prefix("def ") {
            ("function", r)
        } else if let Some(r) = trimmed.strip_prefix("class ") {
            ("class", r)
        } else {
            continue;
        };
        let name = take_ident(rest);
        if name.is_empty() {
            continue;
        }
        let mut end = idx + 1;
        for (j, next_raw) in lines.iter().enumerate().skip(idx + 1) {
            let nt = next_raw.trim();
            if nt.is_empty() || nt.starts_with('#') {
                continue;
            }
            let next_indent = next_raw
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .count();
            if next_indent <= indent {
                break;
            }
            end = j + 1;
        }
        symbols.push(AstSymbol {
            kind: kind.to_owned(),
            name,
            signature: trimmed.chars().take(120).collect(),
            start_line: idx + 1,
            end_line: end,
            depth: indent / 4,
        });
    }
    symbols
}

fn parse_brace_lang_symbols(lines: &[&str]) -> Vec<AstSymbol> {
    let mut symbols = Vec::new();
    let mut brace_depth = 0usize;
    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        let depth_at_line = brace_depth;
        if !trimmed.starts_with("//") && !trimmed.starts_with('*') {
            let mut rest = trimmed;
            for prefix in [
                "export ",
                "default ",
                "public ",
                "private ",
                "protected ",
                "async ",
            ] {
                if let Some(after) = rest.strip_prefix(prefix) {
                    rest = after.trim_start();
                }
            }
            for (kw, kind) in [
                ("function ", "function"),
                ("func ", "function"),
                ("class ", "class"),
                ("interface ", "interface"),
                ("type ", "type"),
                ("struct ", "struct"),
                ("enum ", "enum"),
            ] {
                if let Some(after) = rest.strip_prefix(kw) {
                    let name = take_ident(after);
                    if !name.is_empty() {
                        let end_line = find_brace_block_end(lines, idx);
                        symbols.push(AstSymbol {
                            kind: kind.to_owned(),
                            name,
                            signature: trimmed.chars().take(120).collect(),
                            start_line: idx + 1,
                            end_line,
                            depth: depth_at_line,
                        });
                        break;
                    }
                }
            }
        }
        brace_depth = update_brace_depth(brace_depth, trimmed);
    }
    symbols
}

fn parse_markdown_headings(lines: &[&str]) -> Vec<AstSymbol> {
    let mut symbols = Vec::new();
    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            let title = trimmed[hashes..].trim();
            if !title.is_empty() {
                symbols.push(AstSymbol {
                    kind: format!("h{hashes}"),
                    name: title.to_owned(),
                    signature: trimmed.to_owned(),
                    start_line: idx + 1,
                    end_line: idx + 1,
                    depth: hashes.saturating_sub(1),
                });
            }
        }
    }
    symbols
}

fn parse_toml_tables(lines: &[&str]) -> Vec<AstSymbol> {
    let mut symbols = Vec::new();
    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let name = trimmed.trim_matches(|c| c == '[' || c == ']').trim();
            if !name.is_empty() {
                symbols.push(AstSymbol {
                    kind: "table".to_owned(),
                    name: name.to_owned(),
                    signature: trimmed.to_owned(),
                    start_line: idx + 1,
                    end_line: idx + 1,
                    depth: 0,
                });
            }
        }
    }
    symbols
}

fn take_ident(s: &str) -> String {
    s.trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect()
}

fn update_brace_depth(mut depth: usize, line: &str) -> usize {
    let mut in_str = false;
    let mut prev_escape = false;
    for ch in line.chars() {
        if in_str {
            if prev_escape {
                prev_escape = false;
            } else if ch == '\\' {
                prev_escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth
}

fn find_brace_block_end(lines: &[&str], start_idx: usize) -> usize {
    let mut depth = 0isize;
    let mut saw_open = false;
    for (offset, raw) in lines[start_idx..].iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        for ch in trimmed.chars() {
            if ch == '{' {
                depth += 1;
                saw_open = true;
            } else if ch == '}' {
                depth -= 1;
            }
        }
        if saw_open && depth <= 0 {
            return start_idx + offset + 1;
        }
        if !saw_open && trimmed.ends_with(';') {
            return start_idx + offset + 1;
        }
    }
    start_idx + 1
}
