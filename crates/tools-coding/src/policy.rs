//! Strict workspace confinement (`project.root_dir`), sensitive-path denylist,
//! and `.gitignore`-aware filtering for the Coding Agent (`unsafe_code = "forbid"`).

use std::fs;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

/// Maximum UTF-8 bytes returned by a single `read_file` call (256 KiB).
pub const MAX_READ_FILE_BYTES: usize = 256 * 1024;
/// Maximum combined stdout/stderr bytes captured per command invocation (64 KiB).
pub const MAX_COMMAND_OUTPUT_BYTES: usize = 64 * 1024;

/// Typed errors returned by `kestrel-tools-coding`.
#[derive(Debug, Error)]
pub enum CodingToolError {
    #[error("access denied outside workspace root '{root}': '{requested}'")]
    OutsideWorkspace { root: String, requested: String },
    #[error("access denied to sensitive path '{path}': {reason}")]
    SensitivePathBlocked { path: String, reason: &'static str },
    #[error("stale staged edit for '{path}': file changed on disk since diff was staged")]
    StaleStagedEdit { path: String },
    #[error("invalid argument '{field}': {message}")]
    InvalidArgument {
        field: &'static str,
        message: String,
    },
    #[error("command timed out after {timeout_secs}s")]
    CommandTimedOut { timeout_secs: u64 },
    #[error("operation cancelled")]
    Cancelled,
    #[error("I/O error: {0}")]
    Io(String),
    #[error("LSP protocol error: {0}")]
    Lsp(String),
}

/// Enforces `project.root_dir` confinement and sensitive-path protection for all coding tools.
#[derive(Debug, Clone)]
pub struct WorkspacePolicy {
    canon_root: PathBuf,
    gitignore_rules: Vec<GitIgnoreRule>,
}

#[derive(Debug, Clone)]
struct GitIgnoreRule {
    pattern: String,
    dir_only: bool,
    negated: bool,
    anchored: bool,
}

impl WorkspacePolicy {
    /// Creates a policy confined strictly to `root_dir`, loading root `.gitignore` rules if present.
    pub fn new(root_dir: &Path) -> Result<Self, CodingToolError> {
        let canon_root = fs::canonicalize(root_dir).map_err(|err| {
            CodingToolError::Io(format!(
                "workspace root '{}' is not accessible: {err}",
                root_dir.display()
            ))
        })?;
        if !canon_root.is_dir() {
            return Err(CodingToolError::Io(format!(
                "workspace root '{}' is not a directory",
                canon_root.display()
            )));
        }
        let gitignore_rules = load_gitignore_rules(&canon_root);
        Ok(Self {
            canon_root,
            gitignore_rules,
        })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.canon_root
    }

    /// Resolves an existing file or directory strictly inside `project.root_dir` for reading.
    pub fn resolve_read_path(&self, raw_rel: &str) -> Result<(PathBuf, String), CodingToolError> {
        let cleaned = sanitize_relative_path(raw_rel, &self.canon_root)?;
        check_sensitive_path(&cleaned, false)?;

        let candidate = self.canon_root.join(&cleaned);
        let canon = fs::canonicalize(&candidate)
            .map_err(|err| CodingToolError::Io(format!("path '{}' not found: {err}", raw_rel)))?;
        if !canon.starts_with(&self.canon_root) {
            return Err(CodingToolError::OutsideWorkspace {
                root: self.canon_root.display().to_string(),
                requested: raw_rel.to_owned(),
            });
        }
        let rel_posix = path_to_posix(canon.strip_prefix(&self.canon_root).unwrap_or(&cleaned));
        check_sensitive_path(Path::new(&rel_posix), false)?;
        Ok((canon, rel_posix))
    }

    /// Resolves a target path strictly inside `project.root_dir` for creating or modifying a file.
    pub fn resolve_write_path(&self, raw_rel: &str) -> Result<(PathBuf, String), CodingToolError> {
        let cleaned = sanitize_relative_path(raw_rel, &self.canon_root)?;
        check_sensitive_path(&cleaned, true)?;

        let target = self.canon_root.join(&cleaned);
        // Walk up to the nearest existing ancestor and verify it canonicalizes within root.
        let mut ancestor = target.as_path();
        while !ancestor.exists() {
            match ancestor.parent() {
                Some(p) if !p.as_os_str().is_empty() => ancestor = p,
                _ => break,
            }
        }
        let canon_ancestor = fs::canonicalize(ancestor).map_err(|err| {
            CodingToolError::Io(format!(
                "unable to verify parent directory for '{}': {err}",
                raw_rel
            ))
        })?;
        if !canon_ancestor.starts_with(&self.canon_root) {
            return Err(CodingToolError::OutsideWorkspace {
                root: self.canon_root.display().to_string(),
                requested: raw_rel.to_owned(),
            });
        }
        if target.exists() {
            let canon_target = fs::canonicalize(&target).map_err(|err| {
                CodingToolError::Io(format!("unable to verify target '{}': {err}", raw_rel))
            })?;
            if !canon_target.starts_with(&self.canon_root) {
                return Err(CodingToolError::OutsideWorkspace {
                    root: self.canon_root.display().to_string(),
                    requested: raw_rel.to_owned(),
                });
            }
        }
        let rel_posix = path_to_posix(&cleaned);
        Ok((target, rel_posix))
    }

    /// Returns true if a workspace-relative path should be skipped during repository indexing.
    #[must_use]
    pub fn is_ignored(&self, rel_path: &Path, is_dir: bool) -> bool {
        let posix = path_to_posix(rel_path);
        if posix.is_empty() {
            return false;
        }
        // Always skip `.git` internals and blocked sensitive paths during indexing.
        if posix == ".git" || posix.starts_with(".git/") {
            return true;
        }
        if check_sensitive_path(rel_path, false).is_err() {
            return true;
        }

        let mut ignored = false;
        for rule in &self.gitignore_rules {
            if rule.dir_only && !is_dir {
                // Also ignore descendants of ignored directories.
                if let Some(prefix) = posix.strip_prefix(&format!("{}/", rule.pattern))
                    && !prefix.is_empty()
                {
                    ignored = !rule.negated;
                }
                continue;
            }
            if matches_gitignore_rule(rule, &posix) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

fn sanitize_relative_path(raw: &str, canon_root: &Path) -> Result<PathBuf, CodingToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Ok(PathBuf::new());
    }
    if trimmed.contains('\0') {
        return Err(CodingToolError::InvalidArgument {
            field: "path",
            message: "path must not contain NUL bytes".to_owned(),
        });
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        // Allow absolute paths ONLY if they canonicalize strictly inside `canon_root`.
        if let Ok(canon) = fs::canonicalize(p)
            && let Ok(rel) = canon.strip_prefix(canon_root)
        {
            return Ok(rel.to_path_buf());
        }
        return Err(CodingToolError::OutsideWorkspace {
            root: canon_root.display().to_string(),
            requested: raw.to_owned(),
        });
    }
    let mut normalized = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CodingToolError::OutsideWorkspace {
                    root: canon_root.display().to_string(),
                    requested: raw.to_owned(),
                });
            }
        }
    }
    Ok(normalized)
}

fn check_sensitive_path(rel: &Path, is_write: bool) -> Result<(), CodingToolError> {
    let posix = path_to_posix(rel);
    if posix.is_empty() {
        return Ok(());
    }
    let lower = posix.to_ascii_lowercase();
    let filename = rel
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    // Environment secret files (`.env`, `.env.local`, `.env.production`, etc.; allow `.env.example`).
    if (filename == ".env" || filename.starts_with(".env."))
        && !filename.ends_with(".example")
        && !filename.ends_with(".sample")
        && !filename.ends_with(".template")
    {
        return Err(CodingToolError::SensitivePathBlocked {
            path: posix,
            reason: "environment secret file (.env) is blocked by WorkspacePolicy",
        });
    }

    // SSH / TLS private keys and credential stores.
    const BLOCKED_EXACT: &[&str] = &[
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
        "id_dsa",
        ".npmrc",
        ".pypirc",
        ".netrc",
        "credentials",
        "secrets.json",
        "secrets.yaml",
        "secrets.yml",
    ];
    if BLOCKED_EXACT.contains(&filename.as_str())
        || filename.ends_with(".pem")
        || filename.ends_with(".key")
        || filename.ends_with(".p12")
        || filename.ends_with(".pfx")
        || lower.starts_with(".ssh/")
        || lower.contains("/.ssh/")
        || lower.starts_with(".aws/")
        || lower.contains("/.aws/")
    {
        return Err(CodingToolError::SensitivePathBlocked {
            path: posix,
            reason: "private key or credential store is blocked by WorkspacePolicy",
        });
    }

    if is_write && (lower == ".git" || lower.starts_with(".git/")) {
        return Err(CodingToolError::SensitivePathBlocked {
            path: posix,
            reason: "direct writes inside .git/ are blocked; use explicit Git tools",
        });
    }

    Ok(())
}

fn load_gitignore_rules(root: &Path) -> Vec<GitIgnoreRule> {
    let Ok(raw) = fs::read_to_string(root.join(".gitignore")) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, rest) = match trimmed.strip_prefix('!') {
            Some(r) => (true, r),
            None => (false, trimmed),
        };
        let (anchored, rest) = match rest.strip_prefix('/') {
            Some(r) => (true, r),
            None => (false, rest),
        };
        let (dir_only, pattern) = match rest.strip_suffix('/') {
            Some(r) => (true, r),
            None => (false, rest),
        };
        if !pattern.is_empty() {
            rules.push(GitIgnoreRule {
                pattern: pattern.to_owned(),
                dir_only,
                negated,
                anchored: anchored || pattern.contains('/'),
            });
        }
    }
    rules
}

fn matches_gitignore_rule(rule: &GitIgnoreRule, posix: &str) -> bool {
    if rule.anchored {
        glob_match(&rule.pattern, posix)
    } else {
        let filename = posix.rsplit('/').next().unwrap_or(posix);
        glob_match(&rule.pattern, filename)
            || glob_match(&rule.pattern, posix)
            || posix
                .split('/')
                .any(|segment| glob_match(&rule.pattern, segment))
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub(crate) fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}
