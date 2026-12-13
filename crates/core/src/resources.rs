//! Unified Message Resource References, Resource Registry, and Integrated Preview Controller.
//!
//! Provides stable [`ResourceId`] identities for project files, attachments, generated
//! artifacts, modified files, documents, and images — independent of display names or raw
//! filesystem paths — plus structured [`MessageBlock`] support and read-only preview selection
//! enforced against workspace security boundaries.

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::activity::AgentTaskId;
use crate::chat_service::unix_timestamp_secs;
use crate::domain::{ConversationId, Message, MessageId, ProjectId, StagedEditId, new_ulid};

/// Maximum UTF-8 bytes returned for an integrated read-only text/code preview.
pub const MAX_RESOURCE_PREVIEW_BYTES: usize = 256 * 1024;

/// Maximum tabular rows parsed for integrated CSV preview.
pub const MAX_TABULAR_PREVIEW_ROWS: usize = 200;

/// Stable, unique identifier for a registered workspace or session resource (ULID).
///
/// Never a physical filesystem path or mutable display name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceId(pub String);

impl ResourceId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Canonical resource category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceType {
    File,
    Attachment,
    GeneratedArtifact,
    Image,
    Document,
    Directory,
    Other,
}

impl ResourceType {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Attachment => "Attachment",
            Self::GeneratedArtifact => "Generated artifact",
            Self::Image => "Image",
            Self::Document => "Document",
            Self::Directory => "Directory",
            Self::Other => "Resource",
        }
    }
}

/// Authoritative provenance of a [`Resource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceOrigin {
    UserProvided,
    AgentGenerated,
    ProjectExisting,
    ToolProduced,
    Imported,
}

impl ResourceOrigin {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::UserProvided => "Uploaded",
            Self::AgentGenerated => "Generated",
            Self::ProjectExisting => "Project file",
            Self::ToolProduced => "Tool output",
            Self::Imported => "Imported",
        }
    }
}

/// Shared resource lifecycle across Chat, Coding Agent, Work Agent, and Plan Mode.
///
/// Explicitly distinguishes predicted planned files from real created/modified/existing files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceLifecycleState {
    Existing,
    Planned,
    Created,
    Modified,
    Deleted,
    Unavailable,
}

impl ResourceLifecycleState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Existing => "Existing",
            Self::Planned => "Planned",
            Self::Created => "Created",
            Self::Modified => "Modified",
            Self::Deleted => "Deleted",
            Self::Unavailable => "Unavailable",
        }
    }

    #[must_use]
    pub const fn is_previewable_on_disk(self) -> bool {
        matches!(self, Self::Existing | Self::Created | Self::Modified)
    }
}

/// Presentation hint for rendering a [`MessageBlock::FileReference`] in Chat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilePresentation {
    #[default]
    InlineChip,
    AttachmentCard,
    GeneratedArtifactCard,
    ModifiedFileCard,
    PlanExpectedCard,
}

/// Typed structured content block persisted inside a message without requiring text regex parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageBlock {
    Text {
        content: String,
    },
    FileReference {
        resource_id: ResourceId,
        #[serde(default)]
        presentation: FilePresentation,
    },
    CodeBlock {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        content: String,
    },
    ImageReference {
        resource_id: ResourceId,
    },
}

/// Authoritative metadata record stored in the unified Resource Registry (SQLite `resources`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    pub id: ResourceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<ConversationId>,
    pub name: String,
    /// Project-relative POSIX display path when workspace-backed (never an arbitrary host path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    /// Internal storage key (e.g. blob `rel_path` or staged edit ID); kept internal to storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    pub resource_type: ResourceType,
    pub origin: ResourceOrigin,
    pub lifecycle: ResourceLifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_edit_id: Option<StagedEditId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<AgentTaskId>,
    #[serde(default = "default_resource_version")]
    pub version: u32,
    pub created_at: i64,
    pub updated_at: i64,
}

const fn default_resource_version() -> u32 {
    1
}

impl Resource {
    /// Creates a normalized project-relative resource record after rejecting unsafe paths.
    pub fn new_workspace_file(
        project_id: Option<ProjectId>,
        session_id: Option<ConversationId>,
        rel_path: &str,
        origin: ResourceOrigin,
        lifecycle: ResourceLifecycleState,
    ) -> Result<Self, String> {
        let normalized = validate_safe_relative_path(rel_path)?;
        let name = Path::new(&normalized)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&normalized)
            .to_owned();
        let mime_type = infer_mime_from_filename(&name);
        let resource_type = infer_resource_type(&name, mime_type.as_deref(), origin);
        let now = unix_timestamp_secs();
        Ok(Self {
            id: ResourceId::new_ulid(),
            project_id,
            session_id,
            name,
            rel_path: Some(normalized),
            storage_key: None,
            mime_type,
            size_bytes: None,
            resource_type,
            origin,
            lifecycle,
            staged_edit_id: None,
            task_id: None,
            version: 1,
            created_at: now,
            updated_at: now,
        })
    }
}

/// Durable join record linking one message block to a stable [`ResourceId`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageResourceLink {
    pub message_id: MessageId,
    pub resource_id: ResourceId,
    pub presentation: FilePresentation,
    pub block_index: usize,
}

/// Preview renderer selection returned by the unified Preview Controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewKind {
    Code { language: String },
    Markdown,
    PlainText,
    Pdf,
    Image,
    Tabular,
    DocumentSummary,
    Unavailable { reason: String },
}

/// Read-only resolved preview state rendered inside Kestrel's Workspace Panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourcePreviewPayload {
    pub resource: Resource,
    pub preview_kind: PreviewKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tabular_rows: Option<Vec<Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<MessageId>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Extracts typed [`MessageBlock`]s from `Message::metadata["blocks"]` with full backward
/// compatibility for historical messages that only stored plain `content`.
#[must_use]
pub fn extract_message_blocks(message: &Message) -> Vec<MessageBlock> {
    if let Some(raw_blocks) = message.metadata.get("blocks")
        && let Ok(blocks) = serde_json::from_value::<Vec<MessageBlock>>(raw_blocks.clone())
        && !blocks.is_empty()
    {
        return blocks;
    }
    if message.content.is_empty() {
        Vec::new()
    } else {
        vec![MessageBlock::Text {
            content: message.content.clone(),
        }]
    }
}

/// Attaches structured [`MessageBlock`]s onto a message metadata JSON object without discarding
/// existing metadata fields (such as `tool_calls`).
pub fn attach_message_blocks(metadata: &mut Value, blocks: &[MessageBlock]) {
    if blocks.is_empty() {
        return;
    }
    if !metadata.is_object() {
        *metadata = json!({});
    }
    if let Some(obj) = metadata.as_object_mut()
        && let Ok(encoded) = serde_json::to_value(blocks)
    {
        obj.insert("blocks".to_owned(), encoded);
    }
}

/// Extracts all referenced [`MessageResourceLink`]s from structured blocks in a message.
#[must_use]
pub fn extract_resource_links(
    message_id: &MessageId,
    blocks: &[MessageBlock],
) -> Vec<MessageResourceLink> {
    let mut links = Vec::new();
    for (idx, block) in blocks.iter().enumerate() {
        match block {
            MessageBlock::FileReference {
                resource_id,
                presentation,
            } => links.push(MessageResourceLink {
                message_id: message_id.clone(),
                resource_id: resource_id.clone(),
                presentation: *presentation,
                block_index: idx,
            }),
            MessageBlock::ImageReference { resource_id } => links.push(MessageResourceLink {
                message_id: message_id.clone(),
                resource_id: resource_id.clone(),
                presentation: FilePresentation::AttachmentCard,
                block_index: idx,
            }),
            MessageBlock::Text { .. } | MessageBlock::CodeBlock { .. } => {}
        }
    }
    links
}

/// Strict workspace-boundary path validator preventing absolute paths, path traversal (`..`),
/// NUL bytes, and access to sensitive credential files.
pub fn validate_safe_relative_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err("resource path must not be empty".to_owned());
    }
    if trimmed.contains('\0') {
        return Err("resource path contains invalid NUL byte".to_owned());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('~') {
        return Err(
            "absolute or home-relative paths are not allowed as resource references".to_owned(),
        );
    }
    // Reject Windows drive prefixes (e.g. C:/...)
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        return Err("drive-qualified paths are not allowed as resource references".to_owned());
    }

    let mut clean_parts: Vec<&str> = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err("path traversal ('..') is forbidden".to_owned());
        }
        clean_parts.push(part);
    }
    if clean_parts.is_empty() {
        return Err("resource path must identify a file or directory".to_owned());
    }

    let normalized = clean_parts.join("/");
    if is_sensitive_resource_path(&normalized) {
        return Err(format!(
            "access to sensitive resource path '{normalized}' is blocked by security policy"
        ));
    }
    Ok(normalized)
}

/// Checks whether a normalized relative path targets sensitive credentials or private keys.
#[must_use]
pub fn is_sensitive_resource_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    let filename = lower.rsplit('/').next().unwrap_or(&lower);
    filename == ".env"
        || filename.starts_with(".env.")
        || filename == "id_rsa"
        || filename == "id_ed25519"
        || filename.ends_with(".pem")
        || filename.ends_with(".key")
        || lower.contains("/.ssh/")
        || lower.starts_with(".ssh/")
        || lower.contains("/.aws/")
        || lower.starts_with(".aws/")
}

/// Validates that `resource` may be opened in the given `active_project_id` and `active_session_id`.
pub fn validate_resource_access(
    resource: &Resource,
    active_project_id: Option<&ProjectId>,
    active_session_id: Option<&ConversationId>,
) -> Result<(), String> {
    if let Some(ref rel) = resource.rel_path {
        validate_safe_relative_path(rel)?;
    }
    if let Some(ref res_proj) = resource.project_id {
        match active_project_id {
            Some(act_proj) if act_proj != res_proj => {
                return Err("resource belongs to a different project workspace".to_owned());
            }
            None if active_session_id.is_some() => {
                return Err(
                    "project resource cannot be accessed from a chat outside that project"
                        .to_owned(),
                );
            }
            _ => {}
        }
    }
    if resource.project_id.is_none()
        && let Some(ref res_sess) = resource.session_id
        && let Some(act_sess) = active_session_id
        && res_sess != act_sess
    {
        return Err(
            "session-scoped resource cannot be opened from another conversation".to_owned(),
        );
    }
    match resource.lifecycle {
        ResourceLifecycleState::Deleted => Err(format!(
            "'{}' has been deleted and is no longer available",
            resource.name
        )),
        ResourceLifecycleState::Unavailable => Err(format!(
            "'{}' is currently unavailable or inaccessible",
            resource.name
        )),
        ResourceLifecycleState::Planned => Err(format!(
            "'{}' is a planned file and has not been created yet",
            resource.name
        )),
        ResourceLifecycleState::Existing
        | ResourceLifecycleState::Created
        | ResourceLifecycleState::Modified => Ok(()),
    }
}

/// Selects the appropriate read-only [`PreviewKind`] from resource metadata without ever
/// treating untrusted file content as executable code.
#[must_use]
pub fn select_preview_kind(resource: &Resource) -> PreviewKind {
    match resource.lifecycle {
        ResourceLifecycleState::Planned => {
            return PreviewKind::Unavailable {
                reason: "Planned resource — not created yet".to_owned(),
            };
        }
        ResourceLifecycleState::Deleted => {
            return PreviewKind::Unavailable {
                reason: "File was deleted".to_owned(),
            };
        }
        ResourceLifecycleState::Unavailable => {
            return PreviewKind::Unavailable {
                reason: "File is missing or inaccessible".to_owned(),
            };
        }
        ResourceLifecycleState::Existing
        | ResourceLifecycleState::Created
        | ResourceLifecycleState::Modified => {}
    }

    if let Some(ref mime) = resource.mime_type {
        let m = mime.to_ascii_lowercase();
        if m.starts_with("image/") {
            return PreviewKind::Image;
        }
        if m == "application/pdf" {
            return PreviewKind::Pdf;
        }
        if m == "text/csv" || m == "text/tab-separated-values" {
            return PreviewKind::Tabular;
        }
        if m == "text/markdown" {
            return PreviewKind::Markdown;
        }
    }

    let ext = Path::new(&resource.name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    match ext.as_str() {
        "md" | "markdown" | "mdx" => PreviewKind::Markdown,
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" => PreviewKind::Image,
        "pdf" => PreviewKind::Pdf,
        "csv" | "tsv" => PreviewKind::Tabular,
        "docx" | "xlsx" | "pptx" => PreviewKind::DocumentSummary,
        "rs" => PreviewKind::Code {
            language: "rust".to_owned(),
        },
        "py" => PreviewKind::Code {
            language: "python".to_owned(),
        },
        "ts" | "tsx" => PreviewKind::Code {
            language: "typescript".to_owned(),
        },
        "js" | "jsx" | "mjs" => PreviewKind::Code {
            language: "javascript".to_owned(),
        },
        "html" | "htm" => PreviewKind::Code {
            language: "html".to_owned(),
        },
        "css" | "scss" => PreviewKind::Code {
            language: "css".to_owned(),
        },
        "json" => PreviewKind::Code {
            language: "json".to_owned(),
        },
        "toml" => PreviewKind::Code {
            language: "toml".to_owned(),
        },
        "yaml" | "yml" => PreviewKind::Code {
            language: "yaml".to_owned(),
        },
        "sql" => PreviewKind::Code {
            language: "sql".to_owned(),
        },
        "sh" | "bash" => PreviewKind::Code {
            language: "shell".to_owned(),
        },
        "c" | "h" | "cpp" | "hpp" => PreviewKind::Code {
            language: "cpp".to_owned(),
        },
        "go" => PreviewKind::Code {
            language: "go".to_owned(),
        },
        "java" => PreviewKind::Code {
            language: "java".to_owned(),
        },
        _ => PreviewKind::PlainText,
    }
}

/// Parses bounded read-only CSV/TSV preview rows cleanly without external dependencies.
#[must_use]
pub fn parse_tabular_preview(raw: &str, delimiter: char) -> Vec<Vec<String>> {
    raw.lines()
        .take(MAX_TABULAR_PREVIEW_ROWS)
        .map(|line| {
            line.split(delimiter)
                .map(|cell| cell.trim().trim_matches('"').to_owned())
                .collect()
        })
        .collect()
}

fn infer_mime_from_filename(name: &str) -> Option<String> {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    let mime = match ext.as_str() {
        "md" | "markdown" => "text/markdown",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "json" => "application/json",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "rs" | "py" | "ts" | "js" | "toml" | "yaml" | "yml" | "sql" | "sh" => "text/plain",
        _ => return None,
    };
    Some(mime.to_owned())
}

fn infer_resource_type(name: &str, mime: Option<&str>, origin: ResourceOrigin) -> ResourceType {
    if mime.is_some_and(|m| m.starts_with("image/")) {
        return ResourceType::Image;
    }
    if matches!(origin, ResourceOrigin::AgentGenerated) {
        return ResourceType::GeneratedArtifact;
    }
    if matches!(origin, ResourceOrigin::UserProvided) {
        return ResourceType::Attachment;
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if matches!(ext.as_str(), "pdf" | "docx" | "xlsx" | "pptx" | "md") {
        ResourceType::Document
    } else {
        ResourceType::File
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_validation_blocks_traversal_absolute_and_sensitive_files() {
        assert_eq!(
            validate_safe_relative_path("src/auth_service.rs").unwrap(),
            "src/auth_service.rs"
        );
        assert!(validate_safe_relative_path("../secrets.txt").is_err());
        assert!(validate_safe_relative_path("/etc/passwd").is_err());
        assert!(validate_safe_relative_path("~/.ssh/id_rsa").is_err());
        assert!(validate_safe_relative_path(".env.local").is_err());
        assert!(validate_safe_relative_path("certs/private.pem").is_err());
    }

    #[test]
    fn preview_kind_distinguishes_planned_deleted_and_formats() {
        let mut res = Resource::new_workspace_file(
            None,
            None,
            "src/lib.rs",
            ResourceOrigin::ProjectExisting,
            ResourceLifecycleState::Existing,
        )
        .unwrap();
        assert_eq!(
            select_preview_kind(&res),
            PreviewKind::Code {
                language: "rust".to_owned()
            }
        );

        res.lifecycle = ResourceLifecycleState::Planned;
        assert!(matches!(
            select_preview_kind(&res),
            PreviewKind::Unavailable { .. }
        ));
    }
}
