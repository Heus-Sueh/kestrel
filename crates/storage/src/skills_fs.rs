//! Filesystem-backed open Agent Skills (`SKILL.md`) discovery, atomic creation/editing,
//! external directory installation, and bounded traversal-safe reference file reading.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use kestrel_core::domain::{
    ProjectId, SkillRecord, SkillReferenceCategory, SkillReferenceFile, SkillScope,
    SkillWriteRequest,
};
use kestrel_core::error::StorageError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::SkillStore;
use kestrel_core::skills::{format_skill_markdown, normalize_skill_slug, parse_skill_markdown};
use kestrel_core::small_model::{SkillMetadataManifest, parse_skill_manifest_yaml};

const MAX_SKILL_MD_BYTES: u64 = 512 * 1024;
const MAX_REFERENCE_FILES_PER_SKILL: usize = 128;
const MAX_REFERENCE_WALK_DEPTH: usize = 4;

/// Local disk adapter for [`SkillStore`] backed by `<data_dir>/skills/` (global) and
/// `<project_root>/.kestrel/skills/` + `<project_root>/.agents/skills/` (project-scoped).
#[derive(Debug, Clone)]
pub struct LocalSkillStore {
    global_skills_dir: PathBuf,
    user_agents_skills_dir: Option<PathBuf>,
}

impl LocalSkillStore {
    /// Creates a skill store rooted at `global_skills_dir` (typically `<data_dir>/skills`).
    #[must_use]
    pub fn new(global_skills_dir: PathBuf) -> Self {
        Self {
            global_skills_dir,
            user_agents_skills_dir: None,
        }
    }

    /// Creates a store that also discovers the current user's `~/.agents/skills` directory.
    #[must_use]
    pub fn for_user(global_skills_dir: PathBuf) -> Self {
        Self {
            global_skills_dir,
            user_agents_skills_dir: dirs::home_dir().map(|home| home.join(".agents/skills")),
        }
    }

    /// Adds an explicit user-level Agent Skills root (useful for isolated hosts and tests).
    #[must_use]
    pub fn with_user_agents_skills_dir(mut self, path: PathBuf) -> Self {
        self.user_agents_skills_dir = Some(path);
        self
    }

    /// Returns the configured global skills directory path.
    #[must_use]
    pub fn global_skills_dir(&self) -> &Path {
        &self.global_skills_dir
    }
}

impl SkillStore for LocalSkillStore {
    fn discover_skills<'a>(
        &'a self,
        active_project: Option<(&'a ProjectId, &'a Path)>,
    ) -> BoxFuture<'a, Result<Vec<SkillRecord>, StorageError>> {
        let global_dir = self.global_skills_dir.clone();
        let user_agents_dir = self.user_agents_skills_dir.clone();
        let project_pair = active_project.map(|(pid, root)| (pid.clone(), root.to_path_buf()));
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                discover_skills_blocking(
                    &global_dir,
                    user_agents_dir.as_deref(),
                    project_pair.as_ref(),
                )
            })
            .await
            .map_err(|err| StorageError::Io(format!("skill discovery task failed: {err}")))?
        })
    }

    fn save_skill<'a>(
        &'a self,
        request: SkillWriteRequest,
        project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<SkillRecord, StorageError>> {
        let global_dir = self.global_skills_dir.clone();
        let project_root = project_root.map(Path::to_path_buf);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                save_skill_blocking(&global_dir, request, project_root.as_deref())
            })
            .await
            .map_err(|err| StorageError::Io(format!("save skill task failed: {err}")))?
        })
    }

    fn install_skill_from_dir<'a>(
        &'a self,
        source_dir: &'a Path,
        scope: SkillScope,
        project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<SkillRecord, StorageError>> {
        let global_dir = self.global_skills_dir.clone();
        let source_dir = source_dir.to_path_buf();
        let project_root = project_root.map(Path::to_path_buf);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                install_skill_blocking(&global_dir, &source_dir, scope, project_root.as_deref())
            })
            .await
            .map_err(|err| StorageError::Io(format!("install skill task failed: {err}")))?
        })
    }

    fn delete_skill<'a>(
        &'a self,
        scope: SkillScope,
        slug: &'a str,
        project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let global_dir = self.global_skills_dir.clone();
        let slug = slug.to_owned();
        let project_root = project_root.map(Path::to_path_buf);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                delete_skill_blocking(&global_dir, scope, &slug, project_root.as_deref())
            })
            .await
            .map_err(|err| StorageError::Io(format!("delete skill task failed: {err}")))?
        })
    }

    fn read_skill_reference<'a>(
        &'a self,
        source_dir: &'a Path,
        rel_path: &'a str,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        let source_dir = source_dir.to_path_buf();
        let rel_path = rel_path.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                read_skill_reference_blocking(&source_dir, &rel_path, max_bytes)
            })
            .await
            .map_err(|err| StorageError::Io(format!("read skill reference task failed: {err}")))?
        })
    }

    fn discover_skill_manifests<'a>(
        &'a self,
        skills: &'a [SkillRecord],
    ) -> BoxFuture<'a, Result<std::collections::HashMap<String, SkillMetadataManifest>, StorageError>>
    {
        let pairs: Vec<(String, PathBuf)> = skills
            .iter()
            .filter(|s| !s.source_dir.is_empty())
            .map(|s| (s.slug.to_ascii_lowercase(), PathBuf::from(&s.source_dir)))
            .collect();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let mut map = std::collections::HashMap::new();
                for (slug, dir) in pairs {
                    let manifest_path = dir.join("kestrel-skill.yaml");
                    if !manifest_path.is_file() {
                        continue;
                    }
                    let Ok(meta) = fs::metadata(&manifest_path) else {
                        continue;
                    };
                    if meta.len() > 64 * 1024 {
                        continue;
                    }
                    if let Ok(raw) = fs::read_to_string(&manifest_path)
                        && let Ok(parsed) = parse_skill_manifest_yaml(&raw, &slug)
                    {
                        map.insert(slug, parsed);
                    }
                }
                Ok(map)
            })
            .await
            .map_err(|err| StorageError::Io(format!("manifest discovery task failed: {err}")))?
        })
    }
}

fn target_skills_base_dir(
    global_dir: &Path,
    scope: &SkillScope,
    project_root: Option<&Path>,
) -> Result<PathBuf, StorageError> {
    match scope {
        SkillScope::Global => Ok(global_dir.to_path_buf()),
        SkillScope::Project(_) => {
            let root = project_root.ok_or_else(|| {
                StorageError::Io(
                    "project-scoped skill requires the active project to have a root directory"
                        .to_owned(),
                )
            })?;
            Ok(root.join(".kestrel").join("skills"))
        }
    }
}

fn discover_skills_blocking(
    global_dir: &Path,
    user_agents_dir: Option<&Path>,
    active_project: Option<&(ProjectId, PathBuf)>,
) -> Result<Vec<SkillRecord>, StorageError> {
    let mut records: Vec<SkillRecord> = Vec::new();
    let mut seen_ids: BTreeMap<String, usize> = BTreeMap::new();

    // User-owned Agent Skills are read in place. Kestrel's own global skills override
    // duplicate slugs so edits made in Kestrel remain predictable and local to Kestrel.
    for dir in user_agents_dir
        .into_iter()
        .chain(std::iter::once(global_dir))
    {
        for rec in scan_skills_directory(dir, &SkillScope::Global)? {
            let key = rec.id.as_str().to_owned();
            if let Some(&idx) = seen_ids.get(&key) {
                records[idx] = rec;
            } else {
                seen_ids.insert(key, records.len());
                records.push(rec);
            }
        }
    }

    // 2. Active project skills (`.agents/skills/` first, then `.kestrel/skills/` overriding same slug).
    if let Some((pid, root)) = active_project {
        let scope = SkillScope::Project(pid.clone());
        let project_dirs = [
            root.join(".agents").join("skills"),
            root.join(".kestrel").join("skills"),
        ];
        for dir in project_dirs {
            for rec in scan_skills_directory(&dir, &scope)? {
                let key = rec.id.as_str().to_owned();
                if let Some(&idx) = seen_ids.get(&key) {
                    records[idx] = rec;
                } else {
                    seen_ids.insert(key, records.len());
                    records.push(rec);
                }
            }
        }
    }

    records.sort_by(|a, b| {
        let scope_rank = |s: &SkillScope| match s {
            SkillScope::Project(_) => 0u8,
            SkillScope::Global => 1u8,
        };
        scope_rank(&a.scope)
            .cmp(&scope_rank(&b.scope))
            .then_with(|| a.slug.cmp(&b.slug))
    });
    Ok(records)
}

fn scan_skills_directory(
    base_dir: &Path,
    scope: &SkillScope,
) -> Result<Vec<SkillRecord>, StorageError> {
    if !base_dir.is_dir() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(base_dir).map_err(|err| {
        StorageError::Io(format!(
            "failed to read skills dir '{}': {err}",
            base_dir.display()
        ))
    })?;
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(folder_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(slug) = normalize_skill_slug(folder_name) else {
            continue;
        };
        if let Some(rec) = load_skill_from_folder(&path, &slug, scope)? {
            out.push(rec);
        }
    }
    Ok(out)
}

fn load_skill_from_folder(
    folder: &Path,
    slug: &str,
    scope: &SkillScope,
) -> Result<Option<SkillRecord>, StorageError> {
    let skill_md = folder.join("SKILL.md");
    if !skill_md.is_file() {
        return Ok(None);
    }
    let meta = fs::metadata(&skill_md)
        .map_err(|err| StorageError::Io(format!("stat '{}': {err}", skill_md.display())))?;
    if meta.len() > MAX_SKILL_MD_BYTES {
        return Err(StorageError::Io(format!(
            "SKILL.md '{}' exceeds {} byte limit",
            skill_md.display(),
            MAX_SKILL_MD_BYTES
        )));
    }
    let raw = fs::read_to_string(&skill_md)
        .map_err(|err| StorageError::Io(format!("read '{}': {err}", skill_md.display())))?;
    let parsed = parse_skill_markdown(slug, &raw);
    let references = discover_auxiliary_files(folder);
    let updated_at = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);

    Ok(Some(SkillRecord {
        id: SkillRecord::scoped_id(scope, slug),
        slug: slug.to_owned(),
        name: parsed.name,
        description: parsed.description,
        scope: scope.clone(),
        source_dir: folder.to_string_lossy().into_owned(),
        body: parsed.body,
        tags: parsed.tags,
        references,
        enabled: true,
        updated_at,
    }))
}

fn discover_auxiliary_files(skill_root: &Path) -> Vec<SkillReferenceFile> {
    let Ok(canon_root) = fs::canonicalize(skill_root) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for category in [
        SkillReferenceCategory::References,
        SkillReferenceCategory::Scripts,
        SkillReferenceCategory::Assets,
    ] {
        let sub = skill_root.join(category.dir_name());
        if sub.is_dir() {
            walk_aux_dir(&canon_root, &sub, category, 0, &mut files);
        }
    }
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    files
}

fn walk_aux_dir(
    canon_root: &Path,
    dir: &Path,
    category: SkillReferenceCategory,
    depth: usize,
    out: &mut Vec<SkillReferenceFile>,
) {
    if depth > MAX_REFERENCE_WALK_DEPTH || out.len() >= MAX_REFERENCE_FILES_PER_SKILL {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_REFERENCE_FILES_PER_SKILL {
            break;
        }
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        let Ok(canon_path) = fs::canonicalize(&path) else {
            continue;
        };
        if !canon_path.starts_with(canon_root) {
            continue;
        }
        if canon_path.is_dir() {
            walk_aux_dir(canon_root, &canon_path, category, depth + 1, out);
        } else if canon_path.is_file()
            && let Ok(rel) = canon_path.strip_prefix(canon_root)
            && let Ok(meta) = fs::metadata(&canon_path)
        {
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push(SkillReferenceFile {
                rel_path: rel_str,
                category,
                size_bytes: meta.len(),
            });
        }
    }
}

fn save_skill_blocking(
    global_dir: &Path,
    request: SkillWriteRequest,
    project_root: Option<&Path>,
) -> Result<SkillRecord, StorageError> {
    let slug =
        normalize_skill_slug(&request.slug).map_err(|err| StorageError::Io(err.to_string()))?;
    if request.name.trim().is_empty() {
        return Err(StorageError::Io("skill name must not be empty".to_owned()));
    }
    if request.body.trim().is_empty() {
        return Err(StorageError::Io("skill body must not be empty".to_owned()));
    }

    let base = target_skills_base_dir(global_dir, &request.scope, project_root)?;
    let skill_dir = base.join(&slug);
    fs::create_dir_all(&skill_dir).map_err(|err| {
        StorageError::Io(format!(
            "failed to create skill directory '{}': {err}",
            skill_dir.display()
        ))
    })?;

    let content = format_skill_markdown(
        &request.name,
        &request.description,
        &request.tags,
        &request.body,
    );
    let target = skill_dir.join("SKILL.md");
    let tmp = skill_dir.join(format!(".SKILL.md.{}.tmp", std::process::id()));
    fs::write(&tmp, content.as_bytes()).map_err(|err| {
        StorageError::Io(format!(
            "failed to write temp SKILL.md '{}': {err}",
            tmp.display()
        ))
    })?;
    fs::rename(&tmp, &target).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        StorageError::Io(format!(
            "failed to commit SKILL.md '{}': {err}",
            target.display()
        ))
    })?;

    load_skill_from_folder(&skill_dir, &slug, &request.scope)?
        .ok_or_else(|| StorageError::Io("saved SKILL.md could not be reloaded".to_owned()))
}

fn install_skill_blocking(
    global_dir: &Path,
    source_dir: &Path,
    scope: SkillScope,
    project_root: Option<&Path>,
) -> Result<SkillRecord, StorageError> {
    let canon_src = fs::canonicalize(source_dir).map_err(|err| {
        StorageError::Io(format!(
            "external skill directory '{}' not found: {err}",
            source_dir.display()
        ))
    })?;
    if !canon_src.is_dir() {
        return Err(StorageError::Io(format!(
            "external skill path '{}' is not a directory",
            source_dir.display()
        )));
    }
    let src_md = canon_src.join("SKILL.md");
    if !src_md.is_file() {
        return Err(StorageError::Io(format!(
            "external skill directory '{}' does not contain SKILL.md",
            source_dir.display()
        )));
    }

    let raw_folder_name = canon_src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("imported-skill");
    let sanitized: String = raw_folder_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = normalize_skill_slug(sanitized.trim_matches('-'))
        .map_err(|err| StorageError::Io(err.to_string()))?;

    let base = target_skills_base_dir(global_dir, &scope, project_root)?;
    let dest_dir = base.join(&slug);
    fs::create_dir_all(&dest_dir).map_err(|err| {
        StorageError::Io(format!(
            "failed to create install target '{}': {err}",
            dest_dir.display()
        ))
    })?;

    fs::copy(&src_md, dest_dir.join("SKILL.md"))
        .map_err(|err| StorageError::Io(format!("failed to copy SKILL.md: {err}")))?;

    for sub in ["references", "scripts", "assets"] {
        let src_sub = canon_src.join(sub);
        if src_sub.is_dir() {
            copy_dir_bounded(&canon_src, &src_sub, &dest_dir.join(sub), 0)?;
        }
    }

    load_skill_from_folder(&dest_dir, &slug, &scope)?
        .ok_or_else(|| StorageError::Io("installed SKILL.md could not be loaded".to_owned()))
}

fn copy_dir_bounded(
    canon_root: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    depth: usize,
) -> Result<(), StorageError> {
    if depth > MAX_REFERENCE_WALK_DEPTH {
        return Ok(());
    }
    fs::create_dir_all(dst_dir).map_err(|err| {
        StorageError::Io(format!("failed to create '{}': {err}", dst_dir.display()))
    })?;
    for entry in fs::read_dir(src_dir)
        .map_err(|err| StorageError::Io(format!("read '{}': {err}", src_dir.display())))?
        .flatten()
    {
        let src_path = entry.path();
        let Some(name) = src_path.file_name() else {
            continue;
        };
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(canon_entry) = fs::canonicalize(&src_path) else {
            continue;
        };
        if !canon_entry.starts_with(canon_root) {
            return Err(StorageError::Io(format!(
                "refusing to copy symlink escaping skill package: '{}'",
                src_path.display()
            )));
        }
        let dst_path = dst_dir.join(name);
        if canon_entry.is_dir() {
            copy_dir_bounded(canon_root, &canon_entry, &dst_path, depth + 1)?;
        } else if canon_entry.is_file() {
            fs::copy(&canon_entry, &dst_path).map_err(|err| {
                StorageError::Io(format!("copy '{}': {err}", canon_entry.display()))
            })?;
        }
    }
    Ok(())
}

fn delete_skill_blocking(
    global_dir: &Path,
    scope: SkillScope,
    slug: &str,
    project_root: Option<&Path>,
) -> Result<(), StorageError> {
    let clean_slug = normalize_skill_slug(slug).map_err(|err| StorageError::Io(err.to_string()))?;
    let base = target_skills_base_dir(global_dir, &scope, project_root)?;
    let target = base.join(&clean_slug);
    if target.is_dir() {
        fs::remove_dir_all(&target).map_err(|err| {
            StorageError::Io(format!(
                "failed to remove skill dir '{}': {err}",
                target.display()
            ))
        })?;
    }
    Ok(())
}

fn read_skill_reference_blocking(
    source_dir: &Path,
    rel_path: &str,
    max_bytes: usize,
) -> Result<String, StorageError> {
    let rel = Path::new(rel_path);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(StorageError::Io(format!(
            "rejected unsafe skill reference path '{rel_path}'"
        )));
    }

    let canon_root = fs::canonicalize(source_dir).map_err(|err| {
        StorageError::Io(format!(
            "skill source directory '{}' unavailable: {err}",
            source_dir.display()
        ))
    })?;
    let candidate = canon_root.join(rel);
    let canon_target = fs::canonicalize(&candidate)
        .map_err(|err| StorageError::NotFound(format!("skill reference '{rel_path}': {err}")))?;
    if !canon_target.starts_with(&canon_root) {
        return Err(StorageError::Io(format!(
            "rejected skill reference escaping skill root: '{rel_path}'"
        )));
    }

    let bytes = fs::read(&canon_target).map_err(|err| {
        StorageError::Io(format!(
            "failed to read skill reference '{rel_path}': {err}"
        ))
    })?;
    let truncated = if bytes.len() > max_bytes {
        &bytes[..max_bytes]
    } else {
        &bytes
    };
    Ok(String::from_utf8_lossy(truncated).into_owned())
}
