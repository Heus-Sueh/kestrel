//! Persistence and secret-management port traits implemented by `kestrel-storage`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use tokio_util::sync::CancellationToken;

use crate::activity::{AgentEvent, AgentTaskId};
use crate::domain::{
    AppSettings, AssistantId, AssistantProfile, BackgroundJobRecord, ClipboardAttachment,
    ConversationId, ConversationRecord, ConversationSummary, ImageAttachment, ImportSummary,
    McpServerConfig, McpServerId, Message, MessageBranchInfo, MessageFinalize, MessageId, ModelId,
    ModelUserSettings, ProjectChunkHit, ProjectFileId, ProjectFileRecord, ProjectId, ProjectRecord,
    PromptTemplateId, PromptTemplateRecord, ProviderConfig, ProviderId, SearchHit, SecretRef,
    SkillId, SkillRecord, SkillScope, SkillWriteRequest, StagedEdit, StagedEditId, StoredBlob,
    truncate_document_text,
};
use crate::error::StorageError;
use crate::goal_integrity::{GoalContract, GoalContractId};
use crate::learn::{Flashcard, LearnNodeMeta, SourceScope};
use crate::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MemoryId, MemoryObservation, MemoryRecord,
    MemoryScopeFilter, ObservationStatus,
};
use crate::permissions::PermissionAuditEvent;
use crate::plan_mode::{ExecutionPlan, PlanId};
use crate::ports::BoxFuture;
use crate::research::{
    ResearchClaimRecord, ResearchSessionId, ResearchSessionRecord, ResearchSourceId,
    ResearchSourceRecord,
};
use crate::resources::{
    ArtifactAcceptanceStatus, ArtifactLifecycleStage, ArtifactValidationStatus, ArtifactVersionId,
    ArtifactVersionRecord, MessageResourceLink, Resource, ResourceId,
};
use crate::retrieval::{VectorEntry, VectorSearchHit};
use crate::small_model::{
    ExecutionPatternRecord, FailurePatternRecord, SkillHistoricalStats, SkillMetadataManifest,
    StructuredWorkingMemory,
};

/// Repository port for conversations, branched message trees, and FTS5 search.
pub trait ConversationRepository: Send + Sync {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>>;

    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>>;

    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>>;

    /// Persists an in-progress streaming checkpoint (`content` and `reasoning`)
    /// without altering `status` or mutating `search_fts`.
    fn checkpoint_message<'a>(
        &'a self,
        message_id: &'a MessageId,
        content: &'a str,
        reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Atomically commits terminal message state (`completed`, `stopped`, or `error`),
    /// updates conversation `updated_at`, and synchronizes `search_fts`.
    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>>;

    /// Atomically transitions a `stopped` assistant message back to `streaming` for
    /// capability-gated continuation and sets `active_leaf_message_id` to `message_id`.
    fn reopen_stopped_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>>;

    fn list_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>>;

    /// Reconstructs the root-to-`message_id` branch within `conversation_id`.
    fn list_branch_to_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>>;

    /// Deletes `message_id` and its downstream subtree, returning the updated
    /// `active_leaf_message_id` for the conversation.
    fn delete_message_subtree<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>>;

    fn search_fts<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>>;

    /// Computes sibling-version metadata for every message on `branch` that has more than one
    /// sibling sharing the same `parent_id` (including root `parent_id IS NULL` messages).
    fn list_branch_siblings<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _branch: &'a [Message],
    ) -> BoxFuture<'a, Result<BTreeMap<MessageId, MessageBranchInfo>, StorageError>> {
        Box::pin(async { Ok(BTreeMap::new()) })
    }

    /// Switches `conversations.active_leaf_message_id` to the latest descendant leaf under
    /// `target_message_id` (or `target_message_id` itself when it is a leaf) and returns the new leaf ID.
    fn switch_active_branch<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _target_message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<MessageId, StorageError>> {
        Box::pin(async {
            Err(StorageError::Database(
                "switch_active_branch is not supported by this repository".to_owned(),
            ))
        })
    }

    /// Lists every persisted message in `conversation_id` across all branches (ordered by
    /// `created_at ASC, id ASC`) for lossless JSON export and backup.
    fn list_all_messages<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        self.list_active_branch(conversation_id)
    }

    /// Atomically imports validated assistants and conversations (with full message trees)
    /// and indexes all imported messages in `search_fts`.
    fn import_bundle(
        &self,
        _assistants: Vec<AssistantProfile>,
        _conversations: Vec<(ConversationRecord, Vec<Message>)>,
    ) -> BoxFuture<'_, Result<ImportSummary, StorageError>> {
        Box::pin(async {
            Err(StorageError::Database(
                "import_bundle is not supported by this repository".to_owned(),
            ))
        })
    }

    /// Persists image attachment metadata rows referencing `blobs/<sha256>` for a message.
    fn attach_images(
        &self,
        _attachments: Vec<ImageAttachment>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    /// Lists persisted image attachments grouped by `message_id` for `conversation_id`.
    fn list_conversation_attachments<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<BTreeMap<MessageId, Vec<ImageAttachment>>, StorageError>> {
        Box::pin(async { Ok(BTreeMap::new()) })
    }
}

/// Content-addressed blob storage port (`<data_dir>/blobs/<sha256>`) for multimodal attachments.
pub trait BlobStore: Send + Sync {
    /// Validates image bytes, hashes via SHA-256, deduplicates, and writes atomically to `blobs/<sha256>`.
    fn store_image_bytes(&self, bytes: Vec<u8>) -> BoxFuture<'_, Result<StoredBlob, StorageError>>;

    /// Validates any supported attachment (image, PDF, or UTF-8 text/code document), hashes via
    /// SHA-256, deduplicates, and writes atomically to `blobs/<sha256>`.
    fn store_attachment_bytes(
        &self,
        _filename: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        self.store_image_bytes(bytes)
    }

    /// Extracts prompt-ready UTF-8 text from a stored document blob (`text/*`, `application/json`,
    /// `application/pdf`, etc.).
    fn extract_document_text(
        &self,
        mime_type: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<String, StorageError>> {
        Box::pin(async move {
            if mime_type == "application/pdf" {
                return Err(StorageError::InvalidConfig(
                    "PDF text extraction is not configured for this blob store".to_owned(),
                ));
            }
            let text = String::from_utf8(bytes).map_err(|_| {
                StorageError::InvalidConfig("document attachment is not valid UTF-8".to_owned())
            })?;
            Ok(truncate_document_text(&text))
        })
    }

    /// Reads raw bytes for a previously stored relative blob path (`blobs/<sha256>`), rejecting traversal.
    fn read_blob<'a>(&'a self, rel_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, StorageError>>;

    /// Reads raw bytes from an external user-selected file path up to `max_bytes`.
    fn read_file_bounded<'a>(
        &'a self,
        path: &'a Path,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>, StorageError>>;
}

/// Non-blocking native OS multi-file picker & clipboard attachment port implemented by the host.
pub trait FilePicker: Send + Sync {
    /// Opens a native OS dialog to select one or more attachment files (photos, PDFs, documents).
    /// Returns `Ok(Vec::new())` when the user cancels the dialog.
    fn pick_attachments(
        &self,
        allow_images: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<PathBuf>, StorageError>>;

    /// Reads copied file URIs (`text/uri-list`) or raster image bytes from the OS clipboard.
    /// Returns `Ok(ClipboardAttachment::Empty)` when the clipboard only holds plain text or is empty.
    fn read_clipboard_attachments(
        &self,
        _allow_images: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ClipboardAttachment, StorageError>> {
        Box::pin(async { Ok(ClipboardAttachment::Empty) })
    }

    /// Opens a native OS directory picker to choose a working folder (e.g., for a Project).
    /// Returns `Ok(None)` when the user cancels the dialog.
    fn pick_folder(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<PathBuf>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
}

/// Repository port for reusable named assistant profiles (`assistants` table).
pub trait AssistantRepository: Send + Sync {
    fn list_assistants(&self) -> BoxFuture<'_, Result<Vec<AssistantProfile>, StorageError>>;

    fn get_assistant<'a>(
        &'a self,
        assistant_id: &'a AssistantId,
    ) -> BoxFuture<'a, Result<Option<AssistantProfile>, StorageError>>;

    fn upsert_assistant(
        &self,
        assistant: AssistantProfile,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    /// Deletes `assistant_id` and detaches it from any referencing conversations (`assistant_id = NULL`)
    /// without deleting conversation history.
    fn delete_assistant<'a>(
        &'a self,
        assistant_id: &'a AssistantId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// Repository port for persisted MCP server configurations (`mcp_servers` table).
pub trait McpServerRepository: Send + Sync {
    fn list_mcp_servers(&self) -> BoxFuture<'_, Result<Vec<McpServerConfig>, StorageError>>;

    fn upsert_mcp_server(&self, server: McpServerConfig)
    -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_mcp_server<'a>(
        &'a self,
        server_id: &'a McpServerId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// Repository port for workspace projects, shared files, and FTS5 lexical project chunks.
pub trait ProjectRepository: Send + Sync {
    fn list_projects(
        &self,
        include_archived: bool,
    ) -> BoxFuture<'_, Result<Vec<ProjectRecord>, StorageError>>;

    fn get_project<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Option<ProjectRecord>, StorageError>>;

    fn upsert_project(&self, project: ProjectRecord) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_project<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn list_project_files<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<ProjectFileRecord>, StorageError>>;

    fn add_project_file(
        &self,
        file: ProjectFileRecord,
        chunks: Vec<String>,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_project_file<'a>(
        &'a self,
        project_id: &'a ProjectId,
        file_id: &'a ProjectFileId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn search_project_chunks<'a>(
        &'a self,
        project_id: &'a ProjectId,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ProjectChunkHit>, StorageError>>;
}

/// Repository port for persisted cancellable background jobs (`background_jobs` table).
pub trait BackgroundJobRepository: Send + Sync {
    fn list_jobs(
        &self,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<BackgroundJobRecord>, StorageError>>;

    fn upsert_job(&self, job: BackgroundJobRecord) -> BoxFuture<'_, Result<(), StorageError>>;
}

/// Port for discovering, installing, creating/editing, and reading auxiliary files of
/// open Agent Skills (`SKILL.md` + `references/`, `scripts/`, `assets/`).
pub trait SkillStore: Send + Sync {
    /// Discovers skills from global `<data_dir>/skills/` plus optional project roots
    /// (`<project_root>/.kestrel/skills/` and `<project_root>/.agents/skills/`).
    fn discover_skills<'a>(
        &'a self,
        active_project: Option<(&'a ProjectId, &'a Path)>,
    ) -> BoxFuture<'a, Result<Vec<SkillRecord>, StorageError>>;

    /// Atomically creates or updates `<scope_skills_dir>/<slug>/SKILL.md`.
    fn save_skill<'a>(
        &'a self,
        request: SkillWriteRequest,
        project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<SkillRecord, StorageError>>;

    /// Copies an external Agent Skill directory (containing `SKILL.md` and optional
    /// `references/`, `scripts/`, `assets/`) into the global or active-project skills directory.
    fn install_skill_from_dir<'a>(
        &'a self,
        source_dir: &'a Path,
        scope: SkillScope,
        project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<SkillRecord, StorageError>>;

    /// Deletes a skill directory on disk for the given `(scope, slug)`.
    fn delete_skill<'a>(
        &'a self,
        scope: SkillScope,
        slug: &'a str,
        project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Reads an auxiliary UTF-8 reference file inside `source_dir` (rejecting path traversal
    /// and bounding read size).
    fn read_skill_reference<'a>(
        &'a self,
        source_dir: &'a Path,
        rel_path: &'a str,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<String, StorageError>>;

    /// Optionally discovers and validates Kestrel-specific `kestrel-skill.yaml` metadata manifests
    /// alongside discovered `SKILL.md` directories (preserving full backward compatibility).
    fn discover_skill_manifests<'a>(
        &'a self,
        _skills: &'a [SkillRecord],
    ) -> BoxFuture<'a, Result<std::collections::HashMap<String, SkillMetadataManifest>, StorageError>>
    {
        Box::pin(async { Ok(std::collections::HashMap::new()) })
    }
}

/// Repository port for persisted skill enable/disable overrides and reusable Prompt Templates
/// (`skill_states` and `prompt_templates` tables in SQLite v4).
pub trait SkillAndTemplateRepository: Send + Sync {
    fn list_skill_enabled_overrides(
        &self,
    ) -> BoxFuture<'_, Result<std::collections::HashMap<SkillId, bool>, StorageError>>;

    fn set_skill_enabled<'a>(
        &'a self,
        skill_id: &'a SkillId,
        enabled: bool,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn list_prompt_templates(
        &self,
    ) -> BoxFuture<'_, Result<Vec<PromptTemplateRecord>, StorageError>>;

    fn upsert_prompt_template(
        &self,
        template: PromptTemplateRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_prompt_template<'a>(
        &'a self,
        template_id: &'a PromptTemplateId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// Repository port for durable [`GoalContract`] anchors & state checkpoints (`goal_contracts`
/// table in SQLite v5).
pub trait GoalContractRepository: Send + Sync {
    fn get_goal_for_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<GoalContract>, StorageError>>;

    fn list_goal_contracts<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
    ) -> BoxFuture<'a, Result<Vec<GoalContract>, StorageError>>;

    fn upsert_goal_contract(
        &self,
        contract: GoalContract,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_goal_contract<'a>(
        &'a self,
        goal_id: &'a GoalContractId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// Repository port for persisted real-time agent activity lifecycle events (`agent_activity_events`
/// table in SQLite v6). Never stores raw secrets or per-token `TextDelta` chunks.
pub trait AgentEventRepository: Send + Sync {
    /// Appends one sanitized lifecycle event and enforces per-session retention bounds.
    fn append_agent_event(&self, event: AgentEvent) -> BoxFuture<'_, Result<(), StorageError>>;

    /// Lists persisted lifecycle events for a conversation in deterministic `(timestamp, sequence)` order.
    fn list_session_agent_events<'a>(
        &'a self,
        session_id: &'a ConversationId,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<AgentEvent>, StorageError>>;

    /// Lists persisted lifecycle events for a single task in monotonic `sequence` order.
    fn list_task_agent_events<'a>(
        &'a self,
        task_id: &'a AgentTaskId,
    ) -> BoxFuture<'a, Result<Vec<AgentEvent>, StorageError>>;

    /// Deletes older completed activity events beyond `max_events_per_session`.
    fn prune_session_agent_events<'a>(
        &'a self,
        session_id: &'a ConversationId,
        max_events: usize,
    ) -> BoxFuture<'a, Result<usize, StorageError>>;
}

/// Repository port for the unified Resource Registry (`resources` & `message_resources` in SQLite v7).
pub trait ResourceRepository: Send + Sync {
    fn upsert_resource(&self, resource: Resource) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_resource<'a>(
        &'a self,
        resource_id: &'a ResourceId,
    ) -> BoxFuture<'a, Result<Option<Resource>, StorageError>>;

    fn list_session_resources<'a>(
        &'a self,
        session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Resource>, StorageError>>;

    fn list_project_resources<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<Resource>, StorageError>>;

    fn link_message_resources(
        &self,
        links: Vec<MessageResourceLink>,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn list_message_resources<'a>(
        &'a self,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<MessageResourceLink>, StorageError>>;
}

/// Repository port for persistent Plan Mode records and revision history (`execution_plans` &
/// `plan_revisions` in SQLite v7).
pub trait PlanRepository: Send + Sync {
    fn upsert_plan(&self, plan: ExecutionPlan) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_plan<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, StorageError>>;

    fn get_active_plan_for_session<'a>(
        &'a self,
        session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, StorageError>>;

    fn list_plan_revisions<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPlan>, StorageError>>;
}

/// Storage port for persistent Vector Retrieval & Content-Addressed Embedding Cache
/// (`vector_entries` & `embedding_cache` tables in SQLite v8).
pub trait VectorStore: Send + Sync {
    fn upsert_vector(&self, entry: VectorEntry) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_vector<'a>(
        &'a self,
        id: &'a str,
        scope_key: &'a str,
    ) -> BoxFuture<'a, Result<bool, StorageError>>;

    fn delete_vectors_for_scope<'a>(
        &'a self,
        scope_key: &'a str,
    ) -> BoxFuture<'a, Result<usize, StorageError>>;

    fn list_scope_vectors<'a>(
        &'a self,
        scope_key: &'a str,
        model_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<VectorEntry>, StorageError>>;

    fn search_similar<'a>(
        &'a self,
        scope_key: &'a str,
        model_id: &'a str,
        query_embedding: &'a [f32],
        top_k: usize,
    ) -> BoxFuture<'a, Result<Vec<VectorSearchHit>, StorageError>>;

    fn get_cached_embedding<'a>(
        &'a self,
        content_sha256: &'a str,
        model_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<f32>>, StorageError>>;

    fn put_cached_embedding<'a>(
        &'a self,
        content_sha256: &'a str,
        model_id: &'a str,
        embedding: Vec<f32>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn get_indexed_sha256<'a>(
        &'a self,
        doc_id: &'a str,
        model_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>>;
}

/// Repository port for runtime-owned Structured Working Memory, Skill historical evaluation
/// stats, and verified execution/failure patterns (`SQLite v9`, M9 Small-Model Optimization).
pub trait WorkingMemoryRepository: Send + Sync {
    fn upsert_working_memory(
        &self,
        memory: StructuredWorkingMemory,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_working_memory<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<StructuredWorkingMemory>, StorageError>>;

    fn record_skill_outcome<'a>(
        &'a self,
        skill_slug: &'a str,
        succeeded: bool,
        token_overhead: u32,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn list_skill_stats(
        &self,
    ) -> BoxFuture<'_, Result<std::collections::HashMap<String, SkillHistoricalStats>, StorageError>>;

    fn upsert_execution_pattern(
        &self,
        pattern: ExecutionPatternRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn list_execution_patterns<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPatternRecord>, StorageError>>;

    fn upsert_failure_pattern(
        &self,
        pattern: FailurePatternRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn list_failure_patterns<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        now_secs: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<FailurePatternRecord>, StorageError>>;
}

/// Repository port for persistent Artifact Library & Version History (`project_file_versions`,
/// SQLite `v10`, M11 Work Agent). Linked to the unified [`Resource`] registry.
pub trait ArtifactVersionRepository: Send + Sync {
    fn upsert_artifact_version(
        &self,
        record: ArtifactVersionRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_artifact_version<'a>(
        &'a self,
        version_id: &'a ArtifactVersionId,
    ) -> BoxFuture<'a, Result<Option<ArtifactVersionRecord>, StorageError>>;

    fn list_project_artifact_versions<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>>;

    fn list_resource_artifact_versions<'a>(
        &'a self,
        resource_id: &'a ResourceId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>>;

    fn list_session_artifact_versions<'a>(
        &'a self,
        session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>>;

    fn update_artifact_version_status<'a>(
        &'a self,
        version_id: &'a ArtifactVersionId,
        validation_status: Option<ArtifactValidationStatus>,
        acceptance_status: Option<ArtifactAcceptanceStatus>,
        lifecycle_stage: Option<ArtifactLifecycleStage>,
    ) -> BoxFuture<'a, Result<Option<ArtifactVersionRecord>, StorageError>>;
}

/// Repository port for durable unified permission audit history (`permission_audit_log`, SQLite `v11`).
pub trait PermissionAuditRepository: Send + Sync {
    fn record_permission_audit(
        &self,
        event: PermissionAuditEvent,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn list_permission_audits<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<PermissionAuditEvent>, StorageError>>;
}

/// Repository port for durable staged file edits (`staged_edits`, SQLite `v11`) so pending
/// workspace diff reviews survive application restarts cleanly.
pub trait StagedEditRepository: Send + Sync {
    fn upsert_staged_edit(&self, edit: StagedEdit) -> BoxFuture<'_, Result<(), StorageError>>;

    fn list_staged_edits(&self) -> BoxFuture<'_, Result<Vec<StagedEdit>, StorageError>>;

    fn delete_staged_edit<'a>(
        &'a self,
        edit_id: &'a StagedEditId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// `(source_id, url, title, content)` hit returned by `ResearchRepository::search_chunks_fts`.
pub type ResearchChunkHit = (ResearchSourceId, String, String, String);

/// Repository port for Deep Research sessions, fetched sources, verified claims,
/// and FTS5 lexical chunk search (`M14`, SQLite `v14`).
pub trait ResearchRepository: Send + Sync {
    fn upsert_session(
        &self,
        record: ResearchSessionRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_session<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Option<ResearchSessionRecord>, StorageError>>;

    fn list_sessions<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ResearchSessionRecord>, StorageError>>;

    fn delete_session<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<bool, StorageError>>;

    fn upsert_source(
        &self,
        record: ResearchSourceRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn list_sources<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Vec<ResearchSourceRecord>, StorageError>>;

    fn mark_source_claims_extracted<'a>(
        &'a self,
        source_id: &'a ResearchSourceId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn replace_claims<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
        claims: Vec<ResearchClaimRecord>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn list_claims<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Vec<ResearchClaimRecord>, StorageError>>;

    fn replace_source_chunks<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
        source_id: &'a ResearchSourceId,
        url: &'a str,
        title: &'a str,
        chunks: Vec<String>,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    /// Returns `(source_id, url, title, content)` hits strictly scoped to `session_id`.
    fn search_chunks_fts<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ResearchChunkHit>, StorageError>>;
}

/// Port for atomic UTF-8 export writes and size-bounded import reads outside `kestrel-core`.
pub trait ExportFileStore: Send + Sync {
    fn write_utf8_atomic<'a>(
        &'a self,
        path: &'a Path,
        contents: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn write_bytes_atomic<'a>(
        &'a self,
        path: &'a Path,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn read_utf8_bounded<'a>(
        &'a self,
        path: &'a Path,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<String, StorageError>>;
}

/// Repository port for configured AI providers.
pub trait ProviderRepository: Send + Sync {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>>;

    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_provider<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// Repository port for durable user-authored per-model overrides.
pub trait ModelSettingsRepository: Send + Sync {
    fn get_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>>;

    fn upsert_model_settings(
        &self,
        settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn delete_model_settings<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Port for atomic loading, saving, and resetting of `AppSettings`.
pub trait SettingsStore: Send + Sync {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>>;

    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>>;

    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>>;
}

/// Port for zero-disk credential resolution (`keyring:<id>`, `env:<VAR>`, session memory).
pub trait SecretStore: Send + Sync {
    fn resolve<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        secret_ref: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>>;

    fn store_keyring<'a>(
        &'a self,
        key: &'a str,
        secret: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn delete_keyring<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), StorageError>>;

    fn set_session_secret<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        secret: String,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn clear_session_secret<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;
}

/// Repository port for M12 / Learn Mode (`SourceScope`, `learn_progress`, `learn_flashcards` in SQLite v12).
pub trait LearnRepository: Send + Sync {
    fn save_source_scope(&self, scope: SourceScope) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_source_scope<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Option<SourceScope>, StorageError>>;

    fn list_source_scopes(&self) -> BoxFuture<'_, Result<Vec<SourceScope>, StorageError>>;

    fn delete_source_scope<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn upsert_learn_progress(
        &self,
        entries: Vec<LearnNodeMeta>,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn list_learn_progress<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<LearnNodeMeta>, StorageError>>;

    fn upsert_learn_flashcards(
        &self,
        cards: Vec<Flashcard>,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn list_learn_flashcards<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<Flashcard>, StorageError>>;
}

/// Repository port for M13 Persistent & Episodic Memory (`memories`, `memories_fts`,
/// `decision_history`, `decision_history_fts`, and `dismissed_memory_conflicts` in SQLite v13).
pub trait MemoryRepository: Send + Sync {
    fn upsert_memory(&self, record: MemoryRecord) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_memory<'a>(
        &'a self,
        id: &'a MemoryId,
    ) -> BoxFuture<'a, Result<Option<MemoryRecord>, StorageError>>;

    fn list_memories<'a>(
        &'a self,
        scope: &'a MemoryScopeFilter,
        query: Option<&'a str>,
        include_expired: bool,
        now: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>>;

    fn search_memories_fts<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        query: &'a str,
        now: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>>;

    fn delete_memory<'a>(&'a self, id: &'a MemoryId) -> BoxFuture<'a, Result<bool, StorageError>>;

    fn upsert_decision(&self, record: DecisionRecord) -> BoxFuture<'_, Result<(), StorageError>>;

    fn get_decision<'a>(
        &'a self,
        id: &'a DecisionId,
    ) -> BoxFuture<'a, Result<Option<DecisionRecord>, StorageError>>;

    fn list_decisions<'a>(
        &'a self,
        project_id: &'a ProjectId,
        status_filter: Option<DecisionStatus>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DecisionRecord>, StorageError>>;

    fn search_decisions_fts<'a>(
        &'a self,
        project_id: &'a ProjectId,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DecisionRecord>, StorageError>>;

    fn supersede_decision<'a>(
        &'a self,
        old_id: &'a DecisionId,
        new_decision: DecisionRecord,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn delete_decision<'a>(
        &'a self,
        id: &'a DecisionId,
    ) -> BoxFuture<'a, Result<bool, StorageError>>;

    fn record_memory_access(
        &self,
        ids: Vec<MemoryId>,
        now: i64,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn purge_expired_memories(&self, now: i64) -> BoxFuture<'_, Result<usize, StorageError>>;

    fn mark_conflict_group(
        &self,
        ids: Vec<MemoryId>,
        group_id: String,
    ) -> BoxFuture<'_, Result<(), StorageError>>;

    fn clear_conflict_group<'a>(
        &'a self,
        group_id: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn dismiss_conflict_pair<'a>(
        &'a self,
        pair_key: &'a str,
        now: i64,
    ) -> BoxFuture<'a, Result<(), StorageError>>;

    fn list_dismissed_conflicts(&self) -> BoxFuture<'_, Result<Vec<String>, StorageError>>;

    /// Records a sanitized lifecycle observation idempotently (`Ok(true)` if inserted, `Ok(false)`
    /// if already recorded for the same `(event_type, session_id, content_sha256)`).
    fn record_observation(
        &self,
        _observation: MemoryObservation,
    ) -> BoxFuture<'_, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }

    /// Lists observations in `scope` (strictly isolated by project) optionally filtered by status.
    fn list_observations<'a>(
        &'a self,
        _scope: &'a MemoryScopeFilter,
        _status: Option<ObservationStatus>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryObservation>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Atomically recovers expired `processing` leases (`lease_expires_at <= now`) and claims up
    /// to `limit` pending observations for `worker_id` with lease duration `lease_secs`.
    fn claim_pending_observations<'a>(
        &'a self,
        _scope: &'a MemoryScopeFilter,
        _worker_id: &'a str,
        _now: i64,
        _lease_secs: i64,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryObservation>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Marks a claimed observation `processed` if still owned by `worker_id`.
    fn complete_observation<'a>(
        &'a self,
        _id: &'a str,
        _worker_id: &'a str,
        _now: i64,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }

    /// Releases a claimed observation back to `pending` (`retryable == true`) or marks it `failed`.
    fn fail_observation<'a>(
        &'a self,
        _id: &'a str,
        _worker_id: &'a str,
        _error: &'a str,
        _retryable: bool,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }

    /// Counts pending observations (including expired leases eligible for recovery) in `scope`.
    fn count_pending_observations<'a>(
        &'a self,
        _scope: &'a MemoryScopeFilter,
        _now: i64,
    ) -> BoxFuture<'a, Result<usize, StorageError>> {
        Box::pin(async { Ok(0) })
    }

    /// Applies consolidation upserts, deletions, conflict markings, and observation completions in
    /// one atomic database transaction.
    fn apply_consolidation_batch<'a>(
        &'a self,
        _worker_id: &'a str,
        _now: i64,
        _batch: crate::memory_consolidation::ConsolidationBatchMutation,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    /// Rebuilds FTS5 search indexes (`memories_fts` and `decision_history_fts`) from canonical
    /// SQLite tables, returning the total number of indexed records.
    fn rebuild_memory_indexes(&self) -> BoxFuture<'_, Result<usize, StorageError>> {
        Box::pin(async { Ok(0) })
    }
}
