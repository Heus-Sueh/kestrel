//! Headless core runtime loop, UI handle, provider orchestration, and validated settings service.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio::sync::{RwLock as AsyncRwLock, mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::activity::{
    ActivityState, AgentEvent, AgentEventDispatcher, AgentEventPayload, AgentKind, AgentTaskId,
    ArtifactKind, MAX_PERSISTED_EVENTS_PER_SESSION, ProgressIndicator, StatusSource, WaitingReason,
    deterministic_status_for_tool, partial_result_for_tool,
};
use crate::chat_service::{
    CheckpointPolicy, DEFAULT_CONVERSATION_TITLE, StreamCheckpointTracker, auto_title_from_prompt,
    build_chat_messages_with_attachments, error_code_for_provider_error,
    resolve_model_capabilities, resolve_sampling_params, unix_timestamp_secs,
};
use crate::context::{
    ContextAssemblyReport, ContextBudgetConfig, ContextItemDisposition, ContextTraceEntry,
    assemble_context_adaptive, bound_tool_output_for_budget, chunk_document_text, estimate_tokens,
    evaluate_context_quality, ingest_document_adaptively, is_context_overflow_error,
    sort_tools_deterministically,
};
use crate::decision::{
    DecisionContextBuilder, DecisionResourceScheduler, HybridDecisionConfig,
    HybridDecisionCoordinator, build_reranker_decision_model_for_provider,
};
use crate::domain::{
    AppSettings, AssistantId, AssistantProfile, AttachmentId, AttachmentKind, BackgroundJobId,
    BackgroundJobRecord, BackgroundJobStatus, CapabilitySupport, ChatMessage, ChatRequest,
    ChatStreamEvent, ClipboardAttachment, ConversationId, ConversationRecord, ConversationSummary,
    DocumentPart, DownloadAction, ExportFormat, ExportedConversation, ImageAttachment, ImagePart,
    InferenceStats, LoadOptions, MAX_IMAGE_ATTACHMENT_BYTES, MAX_IMAGES_PER_MESSAGE,
    MAX_TOOL_ROUNDS, McpServerConfig, McpServerId, McpServerStatus, Message, MessageFinalize,
    MessageId, MessageRole, MessageStatus, ModelCapabilities, ModelId, ModelInfo, ModelListFilter,
    ModelLoadOptions, ModelLoadState, ModelUserSettings, PendingToolApproval, ProjectChunkHit,
    ProjectFileId, ProjectFileRecord, ProjectId, ProjectRecord, PromptTemplateId,
    PromptTemplateRecord, ProviderConfig, ProviderId, ProviderKind, PullRequest, SamplingParams,
    SecretRef, SkillId, SkillRecord, SkillScope, SkillWriteRequest, StagedEdit, StagedEditId,
    StagedEditStatus, StagedImageInput, StagedImageSource, StoredBlob, TokenUsage,
    ToolApprovalDecision, ToolApprovalMode, ToolCall, ToolDefinition, ToolExecutionContext,
    ToolExecutionResult, ToolSafetyClass, classify_attachment_bytes, is_image_mime,
    is_sensitive_custom_header, new_ulid, validate_image_bytes,
};
use crate::error::{CoreError, ProviderError, StorageError};
use crate::events::{
    AgentEventBroadcastBus, AppCommand, COMMAND_CHANNEL_CAPACITY, CONTROL_CHANNEL_CAPACITY,
    ControlEvent, LifecycleHookEvent, ProviderSecretUpdate, RepaintSignal, StreamDelta,
    StreamDeltaCoalescer, ToolActivityPhase, emit_control_event,
};
use crate::export::{
    MAX_IMPORT_BYTES, exporter_for, parse_and_validate_backup, prepare_backup_for_import,
    serialize_backup,
};
use crate::goal_integrity::{
    ExecutedActionRecord, ExecutionPlanProposal, GoalContract, GoalContractId, GoalScope,
    InstructionAuthority, PolicyDecision, PolicyGate, ProposedPlanStep, ToolGateRequest,
    TrustSource, detect_goal_drift, detect_omissions, extract_argument_paths,
    wrap_untrusted_content,
};
use crate::harness::{
    HarnessId, HarnessProfile, filter_tools_for_harness, select_harness_deterministic,
};
use crate::learn::{LearnNotebookStore, LearnToolProvider};
use crate::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MAX_INJECTED_MEMORIES, MEMORY_PROMPT_TOKEN_BUDGET,
    MemoryCandidate, MemoryCapturePolicy, MemoryConsolidationReport, MemoryId, MemoryKind,
    MemoryRecord, MemoryScopeFilter, decision_vector_id, format_memory_context_block,
    memory_scope_key, memory_vector_id, normalize_content_sha256,
};
use crate::model_service::{ModelEnsureOutcome, ModelService, ModelSwitchError};
use crate::permissions::{
    ApprovalMode, ApprovalSource, DeniedOperationLedger, OperationCategory, PermissionAuditEvent,
    PermissionDecision, PermissionManager, PermissionRequest, RiskLevel, sha256_hex,
};
use crate::plan_mode::{
    ExecutionPlan, PlanFileImpact, PlanId, PlanItemStatus, PlanLifecycleState, PlanManager,
    PlanOperationClass, PlanStepItem, PlanValidator, PlannedFileAction,
};
use crate::ports::BoxFuture;
use crate::ports::provider::{
    AiProvider, ManagedRuntimeController, McpClient, ProviderFactory, ProviderRegistry,
    ResearchPdfExporter, UnsupportedProviderFactory, WebSearchProvider, WebSearchProviderFactory,
};
use crate::ports::storage::{
    AgentEventRepository, ArtifactVersionRepository, AssistantRepository, BackgroundJobRepository,
    BlobStore, ConversationRepository, ExportFileStore, FilePicker, GoalContractRepository,
    LearnRepository, McpServerRepository, MemoryRepository, ModelSettingsRepository,
    PermissionAuditRepository, PlanRepository, ProjectRepository, ProviderRepository,
    ResearchRepository, ResourceRepository, SecretStore, SettingsStore, SkillAndTemplateRepository,
    SkillStore, StagedEditRepository, VectorStore, WorkingMemoryRepository,
};
use crate::protocol::{ModelCompatibilityProfileRegistry, normalize_assistant_output};
use crate::research::{
    DeepResearchDeps, DeepResearchRequest, DeepResearchRunner, ResearchBudget,
    ResearchExportFormat, ResearchReport, ResearchSessionId, ResearchSessionRecord,
    ResearchSessionStatus, ResearchSourceId, ResearchSourceRecord, ResearchStage, ResearchSummary,
    RetrievalMode, export_research_report,
};
use crate::resources::{
    ArtifactAcceptanceStatus, ArtifactLifecycleStage, ArtifactValidationStatus, ArtifactVersionId,
    ArtifactVersionRecord, FilePresentation, MAX_RESOURCE_PREVIEW_BYTES, MessageBlock,
    MessageResourceLink, PreviewKind, Resource, ResourceId, ResourceLifecycleState, ResourceOrigin,
    ResourcePreviewPayload, ResourceType, attach_message_blocks, extract_resource_links,
    parse_tabular_preview, select_preview_kind, validate_resource_access,
    validate_safe_relative_path,
};
use crate::retrieval::{
    HybridRetriever, IncrementalVectorIndexer, IndexableDocument, VectorEntry, VectorSearchHit,
    select_best_installed_embedding_model, select_best_installed_rerank_model,
};
use crate::skills::extract_template_variables;
use crate::small_model::{
    AdaptivePromptInput, ExecutionPatternRecord, ExecutionPhase, FailurePatternRecord,
    ModelProfileRegistry, ProgressiveSkillLoader, SkillHistoricalStats, SkillSelectionPolicy,
    StructuredWorkingMemory, classify_task, compose_adaptive_prompt, compose_skills,
    select_and_resolve_skills,
};
use crate::state_store::{ExecutionStateEngine, ExecutionStateToolProvider, SessionEvidenceLedger};
use crate::tool_reliability::{
    BackendToolCapabilities, IntentDetectionContext, RecoveryDirective, RecoveryPolicy,
    RecoveryStrategyKind, StreamingToolCallTracker, StructuralToolCallValidator,
    ToolCallRecoveryController, ToolChoiceMode, ToolIntentDetector, ToolIntentMismatchDetector,
};
use crate::tools::{NativeToolProvider, ToolRegistry};

const STATS_FETCH_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_TELEMETRY_POLL_INTERVAL: Duration = Duration::from_secs(5);
const BUILTIN_LEMONADE_PROVIDER_ID: &str = "lemonade-local";

struct NoopModelSettingsRepository;

impl ModelSettingsRepository for NoopModelSettingsRepository {
    fn get_model_settings<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn upsert_model_settings(
        &self,
        _settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct NoopAssistantRepository;

impl AssistantRepository for NoopAssistantRepository {
    fn list_assistants(&self) -> BoxFuture<'_, Result<Vec<AssistantProfile>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get_assistant<'a>(
        &'a self,
        _assistant_id: &'a AssistantId,
    ) -> BoxFuture<'a, Result<Option<AssistantProfile>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn upsert_assistant(
        &self,
        _assistant: AssistantProfile,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async {
            Err(StorageError::Database(
                "assistant repository is not configured".to_owned(),
            ))
        })
    }

    fn delete_assistant<'a>(
        &'a self,
        _assistant_id: &'a AssistantId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async {
            Err(StorageError::Database(
                "assistant repository is not configured".to_owned(),
            ))
        })
    }
}

struct NoopExportFileStore;

impl ExportFileStore for NoopExportFileStore {
    fn write_utf8_atomic<'a>(
        &'a self,
        _path: &'a Path,
        _contents: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "export file store is not configured".to_owned(),
            ))
        })
    }

    fn write_bytes_atomic<'a>(
        &'a self,
        _path: &'a Path,
        _bytes: &'a [u8],
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "export file store is not configured".to_owned(),
            ))
        })
    }

    fn read_utf8_bounded<'a>(
        &'a self,
        _path: &'a Path,
        _max_bytes: usize,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "export file store is not configured".to_owned(),
            ))
        })
    }
}

struct NoopBlobStore;

impl BlobStore for NoopBlobStore {
    fn store_image_bytes(
        &self,
        _bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "attachment blob store is not configured".to_owned(),
            ))
        })
    }

    fn read_blob<'a>(&'a self, _rel_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "attachment blob store is not configured".to_owned(),
            ))
        })
    }

    fn read_file_bounded<'a>(
        &'a self,
        _path: &'a Path,
        _max_bytes: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "attachment blob store is not configured".to_owned(),
            ))
        })
    }
}

struct NoopFilePicker;

impl FilePicker for NoopFilePicker {
    fn pick_attachments(
        &self,
        _allow_images: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<PathBuf>, StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "native file picker is not configured on this host".to_owned(),
            ))
        })
    }
}

struct NoopMcpServerRepository;

impl McpServerRepository for NoopMcpServerRepository {
    fn list_mcp_servers(&self) -> BoxFuture<'_, Result<Vec<McpServerConfig>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn upsert_mcp_server(
        &self,
        _server: McpServerConfig,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async {
            Err(StorageError::Database(
                "MCP server repository is not configured".to_owned(),
            ))
        })
    }

    fn delete_mcp_server<'a>(
        &'a self,
        _server_id: &'a McpServerId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async {
            Err(StorageError::Database(
                "MCP server repository is not configured".to_owned(),
            ))
        })
    }
}

struct NoopMcpClient;

impl McpClient for NoopMcpClient {
    fn connect_and_list_tools(
        &self,
        _config: McpServerConfig,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ToolDefinition>, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::Unsupported {
                capability: "MCP client",
            })
        })
    }

    fn call_tool(
        &self,
        _config: McpServerConfig,
        _tool_call_id: String,
        _tool_name: String,
        _arguments: serde_json::Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolExecutionResult, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::Unsupported {
                capability: "MCP tool execution",
            })
        })
    }

    fn disconnect_server<'a>(&'a self, _server_id: &'a McpServerId) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn disconnect_all(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct NoopProjectRepository;

impl ProjectRepository for NoopProjectRepository {
    fn list_projects(
        &self,
        _include_archived: bool,
    ) -> BoxFuture<'_, Result<Vec<ProjectRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get_project<'a>(
        &'a self,
        _project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Option<ProjectRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn upsert_project(&self, _project: ProjectRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_project<'a>(
        &'a self,
        _project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_project_files<'a>(
        &'a self,
        _project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<ProjectFileRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn add_project_file(
        &self,
        _file: ProjectFileRecord,
        _chunks: Vec<String>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_project_file<'a>(
        &'a self,
        _project_id: &'a ProjectId,
        _file_id: &'a ProjectFileId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn search_project_chunks<'a>(
        &'a self,
        _project_id: &'a ProjectId,
        _query: &'a str,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ProjectChunkHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct NoopBackgroundJobRepository;

impl BackgroundJobRepository for NoopBackgroundJobRepository {
    fn list_jobs(
        &self,
        _limit: usize,
    ) -> BoxFuture<'_, Result<Vec<BackgroundJobRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn upsert_job(&self, _job: BackgroundJobRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct NoopSkillStore;

impl SkillStore for NoopSkillStore {
    fn discover_skills<'a>(
        &'a self,
        _active_project: Option<(&'a ProjectId, &'a Path)>,
    ) -> BoxFuture<'a, Result<Vec<SkillRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn save_skill<'a>(
        &'a self,
        _request: SkillWriteRequest,
        _project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<SkillRecord, StorageError>> {
        Box::pin(async { Err(StorageError::Io("skill store not configured".to_owned())) })
    }

    fn install_skill_from_dir<'a>(
        &'a self,
        _source_dir: &'a Path,
        _scope: SkillScope,
        _project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<SkillRecord, StorageError>> {
        Box::pin(async { Err(StorageError::Io("skill store not configured".to_owned())) })
    }

    fn delete_skill<'a>(
        &'a self,
        _scope: SkillScope,
        _slug: &'a str,
        _project_root: Option<&'a Path>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn read_skill_reference<'a>(
        &'a self,
        _source_dir: &'a Path,
        rel_path: &'a str,
        _max_bytes: usize,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        let rel = rel_path.to_owned();
        Box::pin(async move { Err(StorageError::NotFound(rel)) })
    }
}

struct NoopSkillAndTemplateRepository;

impl SkillAndTemplateRepository for NoopSkillAndTemplateRepository {
    fn list_skill_enabled_overrides(
        &self,
    ) -> BoxFuture<'_, Result<HashMap<SkillId, bool>, StorageError>> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    fn set_skill_enabled<'a>(
        &'a self,
        _skill_id: &'a SkillId,
        _enabled: bool,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_prompt_templates(
        &self,
    ) -> BoxFuture<'_, Result<Vec<PromptTemplateRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn upsert_prompt_template(
        &self,
        _template: PromptTemplateRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_prompt_template<'a>(
        &'a self,
        _template_id: &'a PromptTemplateId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct NoopGoalContractRepository;

impl GoalContractRepository for NoopGoalContractRepository {
    fn get_goal_for_conversation<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<GoalContract>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn list_goal_contracts<'a>(
        &'a self,
        _project_id: Option<&'a ProjectId>,
    ) -> BoxFuture<'a, Result<Vec<GoalContract>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn upsert_goal_contract(
        &self,
        _contract: GoalContract,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_goal_contract<'a>(
        &'a self,
        _goal_id: &'a GoalContractId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct NoopAgentEventRepository;

impl AgentEventRepository for NoopAgentEventRepository {
    fn append_agent_event(&self, _event: AgentEvent) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_session_agent_events<'a>(
        &'a self,
        _session_id: &'a ConversationId,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<AgentEvent>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_task_agent_events<'a>(
        &'a self,
        _task_id: &'a AgentTaskId,
    ) -> BoxFuture<'a, Result<Vec<AgentEvent>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn prune_session_agent_events<'a>(
        &'a self,
        _session_id: &'a ConversationId,
        _max_events: usize,
    ) -> BoxFuture<'a, Result<usize, StorageError>> {
        Box::pin(async { Ok(0) })
    }
}

struct NoopResourceRepository;

impl ResourceRepository for NoopResourceRepository {
    fn upsert_resource(&self, _resource: Resource) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn get_resource<'a>(
        &'a self,
        _resource_id: &'a ResourceId,
    ) -> BoxFuture<'a, Result<Option<Resource>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn list_session_resources<'a>(
        &'a self,
        _session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Resource>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_project_resources<'a>(
        &'a self,
        _project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<Resource>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn link_message_resources(
        &self,
        _links: Vec<MessageResourceLink>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_message_resources<'a>(
        &'a self,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<MessageResourceLink>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct NoopPlanRepository;

impl PlanRepository for NoopPlanRepository {
    fn upsert_plan(&self, _plan: ExecutionPlan) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn get_plan<'a>(
        &'a self,
        _plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn get_active_plan_for_session<'a>(
        &'a self,
        _session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn list_plan_revisions<'a>(
        &'a self,
        _plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPlan>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct NoopLearnRepository;

impl LearnRepository for NoopLearnRepository {
    fn save_source_scope(
        &self,
        _scope: crate::learn::SourceScope,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn get_source_scope<'a>(
        &'a self,
        _plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Option<crate::learn::SourceScope>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn list_source_scopes(
        &self,
    ) -> BoxFuture<'_, Result<Vec<crate::learn::SourceScope>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn delete_source_scope<'a>(
        &'a self,
        _plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn upsert_learn_progress(
        &self,
        _entries: Vec<crate::learn::LearnNodeMeta>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_learn_progress<'a>(
        &'a self,
        _plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<crate::learn::LearnNodeMeta>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn upsert_learn_flashcards(
        &self,
        _cards: Vec<crate::learn::Flashcard>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_learn_flashcards<'a>(
        &'a self,
        _plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<crate::learn::Flashcard>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct NoopResearchRepository;

impl ResearchRepository for NoopResearchRepository {
    fn upsert_session(
        &self,
        _record: ResearchSessionRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn get_session<'a>(
        &'a self,
        _session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Option<ResearchSessionRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn list_sessions<'a>(
        &'a self,
        _project_id: Option<&'a ProjectId>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ResearchSessionRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn delete_session<'a>(
        &'a self,
        _session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }
    fn upsert_source(
        &self,
        _record: ResearchSourceRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_sources<'a>(
        &'a self,
        _session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Vec<ResearchSourceRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn mark_source_claims_extracted<'a>(
        &'a self,
        _source_id: &'a ResearchSourceId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn replace_claims<'a>(
        &'a self,
        _session_id: &'a ResearchSessionId,
        _claims: Vec<crate::research::ResearchClaimRecord>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_claims<'a>(
        &'a self,
        _session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Vec<crate::research::ResearchClaimRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn replace_source_chunks<'a>(
        &'a self,
        _session_id: &'a ResearchSessionId,
        _source_id: &'a ResearchSourceId,
        _url: &'a str,
        _title: &'a str,
        _chunks: Vec<String>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn search_chunks_fts<'a>(
        &'a self,
        _session_id: &'a ResearchSessionId,
        _query: &'a str,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(ResearchSourceId, String, String, String)>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct NoopMemoryRepository;

impl MemoryRepository for NoopMemoryRepository {
    fn upsert_memory(&self, _record: MemoryRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn get_memory<'a>(
        &'a self,
        _id: &'a MemoryId,
    ) -> BoxFuture<'a, Result<Option<MemoryRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn list_memories<'a>(
        &'a self,
        _scope: &'a MemoryScopeFilter,
        _query: Option<&'a str>,
        _include_expired: bool,
        _now: i64,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn search_memories_fts<'a>(
        &'a self,
        _project_id: Option<&'a ProjectId>,
        _query: &'a str,
        _now: i64,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn delete_memory<'a>(&'a self, _id: &'a MemoryId) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }
    fn upsert_decision(&self, _record: DecisionRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn get_decision<'a>(
        &'a self,
        _id: &'a DecisionId,
    ) -> BoxFuture<'a, Result<Option<DecisionRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn list_decisions<'a>(
        &'a self,
        _project_id: &'a ProjectId,
        _status_filter: Option<DecisionStatus>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DecisionRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn search_decisions_fts<'a>(
        &'a self,
        _project_id: &'a ProjectId,
        _query: &'a str,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DecisionRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn supersede_decision<'a>(
        &'a self,
        _old_id: &'a DecisionId,
        _new_decision: DecisionRecord,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_decision<'a>(
        &'a self,
        _id: &'a DecisionId,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }
    fn record_memory_access(
        &self,
        _ids: Vec<MemoryId>,
        _now: i64,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn purge_expired_memories(&self, _now: i64) -> BoxFuture<'_, Result<usize, StorageError>> {
        Box::pin(async { Ok(0) })
    }
    fn mark_conflict_group(
        &self,
        _ids: Vec<MemoryId>,
        _group_id: String,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_conflict_group<'a>(
        &'a self,
        _group_id: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn dismiss_conflict_pair<'a>(
        &'a self,
        _pair_key: &'a str,
        _now: i64,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_dismissed_conflicts(&self) -> BoxFuture<'_, Result<Vec<String>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct NoopVectorStore;

impl VectorStore for NoopVectorStore {
    fn upsert_vector(&self, _entry: VectorEntry) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_vector<'a>(
        &'a self,
        _id: &'a str,
        _scope_key: &'a str,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }

    fn delete_vectors_for_scope<'a>(
        &'a self,
        _scope_key: &'a str,
    ) -> BoxFuture<'a, Result<usize, StorageError>> {
        Box::pin(async { Ok(0) })
    }

    fn list_scope_vectors<'a>(
        &'a self,
        _scope_key: &'a str,
        _model_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<VectorEntry>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn search_similar<'a>(
        &'a self,
        _scope_key: &'a str,
        _model_id: &'a str,
        _query_embedding: &'a [f32],
        _top_k: usize,
    ) -> BoxFuture<'a, Result<Vec<VectorSearchHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get_cached_embedding<'a>(
        &'a self,
        _content_sha256: &'a str,
        _model_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<f32>>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn put_cached_embedding<'a>(
        &'a self,
        _content_sha256: &'a str,
        _model_id: &'a str,
        _embedding: Vec<f32>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn get_indexed_sha256<'a>(
        &'a self,
        _doc_id: &'a str,
        _model_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
}

struct NoopWorkingMemoryRepository;

impl WorkingMemoryRepository for NoopWorkingMemoryRepository {
    fn upsert_working_memory(
        &self,
        _memory: StructuredWorkingMemory,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn get_working_memory<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<StructuredWorkingMemory>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn record_skill_outcome<'a>(
        &'a self,
        _skill_slug: &'a str,
        _succeeded: bool,
        _token_overhead: u32,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_skill_stats(
        &self,
    ) -> BoxFuture<'_, Result<HashMap<String, SkillHistoricalStats>, StorageError>> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    fn upsert_execution_pattern(
        &self,
        _pattern: ExecutionPatternRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_execution_patterns<'a>(
        &'a self,
        _project_id: Option<&'a ProjectId>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPatternRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn upsert_failure_pattern(
        &self,
        _pattern: FailurePatternRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_failure_patterns<'a>(
        &'a self,
        _project_id: Option<&'a ProjectId>,
        _now_secs: i64,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<FailurePatternRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct NoopArtifactVersionRepository;

impl ArtifactVersionRepository for NoopArtifactVersionRepository {
    fn upsert_artifact_version(
        &self,
        _record: ArtifactVersionRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn get_artifact_version<'a>(
        &'a self,
        _version_id: &'a ArtifactVersionId,
    ) -> BoxFuture<'a, Result<Option<ArtifactVersionRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn list_project_artifact_versions<'a>(
        &'a self,
        _project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_resource_artifact_versions<'a>(
        &'a self,
        _resource_id: &'a ResourceId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_session_artifact_versions<'a>(
        &'a self,
        _session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn update_artifact_version_status<'a>(
        &'a self,
        _version_id: &'a ArtifactVersionId,
        _validation_status: Option<ArtifactValidationStatus>,
        _acceptance_status: Option<ArtifactAcceptanceStatus>,
        _lifecycle_stage: Option<ArtifactLifecycleStage>,
    ) -> BoxFuture<'a, Result<Option<ArtifactVersionRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
}

struct NoopPermissionAuditRepository;

impl PermissionAuditRepository for NoopPermissionAuditRepository {
    fn record_permission_audit(
        &self,
        _event: PermissionAuditEvent,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_permission_audits<'a>(
        &'a self,
        _project_id: Option<&'a ProjectId>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<PermissionAuditEvent>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct NoopStagedEditRepository;

impl StagedEditRepository for NoopStagedEditRepository {
    fn upsert_staged_edit(&self, _edit: StagedEdit) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_staged_edits(&self) -> BoxFuture<'_, Result<Vec<StagedEdit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn delete_staged_edit<'a>(
        &'a self,
        _edit_id: &'a StagedEditId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Port dependencies injected into [`AppCore::spawn`] by the composition root.
#[derive(Clone)]
pub struct CoreDependencies {
    pub settings: Arc<dyn SettingsStore>,
    pub conversations: Arc<dyn ConversationRepository>,
    pub providers: Arc<dyn ProviderRepository>,
    pub model_settings: Arc<dyn ModelSettingsRepository>,
    pub assistants: Arc<dyn AssistantRepository>,
    pub projects: Arc<dyn ProjectRepository>,
    pub goal_contracts: Arc<dyn GoalContractRepository>,
    pub agent_events: Arc<dyn AgentEventRepository>,
    pub resources: Arc<dyn ResourceRepository>,
    pub plans: Arc<dyn PlanRepository>,
    pub learn: Arc<dyn LearnRepository>,
    pub memory_repo: Arc<dyn MemoryRepository>,
    pub research_repo: Arc<dyn ResearchRepository>,
    pub web_search_provider: Option<Arc<dyn WebSearchProvider>>,
    pub web_search_slot: Option<crate::web_tools::DynamicWebSearchProvider>,
    pub web_search_factory: Option<Arc<dyn WebSearchProviderFactory>>,
    pub research_pdf_exporter: Option<Arc<dyn ResearchPdfExporter>>,
    pub data_dir: Option<PathBuf>,
    pub vector_store: Arc<dyn VectorStore>,
    pub working_memory: Arc<dyn WorkingMemoryRepository>,
    pub artifact_versions: Arc<dyn ArtifactVersionRepository>,
    pub permission_audit: Arc<dyn PermissionAuditRepository>,
    pub staged_edits_repo: Arc<dyn StagedEditRepository>,
    pub jobs: Arc<dyn BackgroundJobRepository>,
    pub skill_store: Arc<dyn SkillStore>,
    pub skills_repo: Arc<dyn SkillAndTemplateRepository>,
    pub export_files: Arc<dyn ExportFileStore>,
    pub blobs: Arc<dyn BlobStore>,
    pub file_picker: Arc<dyn FilePicker>,
    pub mcp_servers: Arc<dyn McpServerRepository>,
    pub mcp_client: Arc<dyn McpClient>,
    pub tool_registry: ToolRegistry,
    pub default_workspaces_dir: Option<PathBuf>,
    pub managed_runtime: Option<Arc<dyn ManagedRuntimeController>>,
    pub secrets: Arc<dyn SecretStore>,
    pub provider_factory: Arc<dyn ProviderFactory>,
    pub checkpoint_policy: CheckpointPolicy,
    pub telemetry_poll_interval: Duration,
}

impl CoreDependencies {
    /// Creates [`CoreDependencies`] with [`UnsupportedProviderFactory`] until a concrete factory is wired.
    #[must_use]
    pub fn new(
        settings: Arc<dyn SettingsStore>,
        conversations: Arc<dyn ConversationRepository>,
        providers: Arc<dyn ProviderRepository>,
        secrets: Arc<dyn SecretStore>,
    ) -> Self {
        Self {
            settings,
            conversations,
            providers,
            model_settings: Arc::new(NoopModelSettingsRepository),
            assistants: Arc::new(NoopAssistantRepository),
            projects: Arc::new(NoopProjectRepository),
            goal_contracts: Arc::new(NoopGoalContractRepository),
            agent_events: Arc::new(NoopAgentEventRepository),
            resources: Arc::new(NoopResourceRepository),
            plans: Arc::new(NoopPlanRepository),
            learn: Arc::new(NoopLearnRepository),
            memory_repo: Arc::new(NoopMemoryRepository),
            research_repo: Arc::new(NoopResearchRepository),
            web_search_provider: None,
            web_search_slot: None,
            web_search_factory: None,
            research_pdf_exporter: None,
            data_dir: None,
            vector_store: Arc::new(NoopVectorStore),
            working_memory: Arc::new(NoopWorkingMemoryRepository),
            artifact_versions: Arc::new(NoopArtifactVersionRepository),
            permission_audit: Arc::new(NoopPermissionAuditRepository),
            staged_edits_repo: Arc::new(NoopStagedEditRepository),
            jobs: Arc::new(NoopBackgroundJobRepository),
            skill_store: Arc::new(NoopSkillStore),
            skills_repo: Arc::new(NoopSkillAndTemplateRepository),
            export_files: Arc::new(NoopExportFileStore),
            blobs: Arc::new(NoopBlobStore),
            file_picker: Arc::new(NoopFilePicker),
            mcp_servers: Arc::new(NoopMcpServerRepository),
            mcp_client: Arc::new(NoopMcpClient),
            tool_registry: ToolRegistry::new(),
            default_workspaces_dir: None,
            managed_runtime: None,
            secrets,
            provider_factory: Arc::new(UnsupportedProviderFactory),
            checkpoint_policy: CheckpointPolicy::default(),
            telemetry_poll_interval: DEFAULT_TELEMETRY_POLL_INTERVAL,
        }
    }

    /// Replaces the [`SkillStore`] used for Agent Skills (`SKILL.md`) discovery and installation.
    #[must_use]
    pub fn with_skill_store(mut self, skill_store: Arc<dyn SkillStore>) -> Self {
        self.skill_store = skill_store;
        self
    }

    /// Replaces the [`SkillAndTemplateRepository`] used for skill toggles and Prompt Templates.
    #[must_use]
    pub fn with_skills_repo(mut self, skills_repo: Arc<dyn SkillAndTemplateRepository>) -> Self {
        self.skills_repo = skills_repo;
        self
    }

    /// Registers a built-in native tool provider (e.g. `CodingToolProvider`) into the unified [`ToolRegistry`].
    #[must_use]
    pub fn with_native_tool_provider(mut self, provider: Arc<dyn NativeToolProvider>) -> Self {
        self.tool_registry.register(provider);
        self
    }

    /// Configures a root directory where per-conversation isolated agent workspaces are created
    /// for normal chats not explicitly bound to a Project folder.
    #[must_use]
    pub fn with_default_workspaces_dir(mut self, dir: PathBuf) -> Self {
        self.default_workspaces_dir = Some(dir);
        self
    }

    /// Attaches a [`ManagedRuntimeController`] for Zero-Configuration local runtime supervision.
    #[must_use]
    pub fn with_managed_runtime(
        mut self,
        managed_runtime: Arc<dyn ManagedRuntimeController>,
    ) -> Self {
        self.managed_runtime = Some(managed_runtime);
        self
    }

    /// Replaces the [`ProjectRepository`] used for workspace projects and lexical project RAG.
    #[must_use]
    pub fn with_projects(mut self, projects: Arc<dyn ProjectRepository>) -> Self {
        self.projects = projects;
        self
    }

    /// Replaces the [`GoalContractRepository`] used for persistent Goal Contracts (`M10.6a`).
    #[must_use]
    pub fn with_goal_contracts(mut self, goal_contracts: Arc<dyn GoalContractRepository>) -> Self {
        self.goal_contracts = goal_contracts;
        self
    }

    /// Replaces the [`AgentEventRepository`] used for durable real-time agent activity history.
    #[must_use]
    pub fn with_agent_events(mut self, agent_events: Arc<dyn AgentEventRepository>) -> Self {
        self.agent_events = agent_events;
        self
    }

    /// Replaces the [`ResourceRepository`] used for the unified Message Resource Registry.
    #[must_use]
    pub fn with_resources(mut self, resources: Arc<dyn ResourceRepository>) -> Self {
        self.resources = resources;
        self
    }

    /// Replaces the [`PlanRepository`] used for persistent Plan Mode records and revisions.
    #[must_use]
    pub fn with_plans(mut self, plans: Arc<dyn PlanRepository>) -> Self {
        self.plans = plans;
        self
    }

    /// Replaces the [`LearnRepository`] used for persistent M12/M17 Study Notebooks (`Task 97210`).
    #[must_use]
    pub fn with_learn(mut self, learn: Arc<dyn LearnRepository>) -> Self {
        self.learn = learn;
        self
    }

    /// Replaces the [`MemoryRepository`] used for persistent M13 Global/Project/Episodic memories & decisions.
    #[must_use]
    pub fn with_memory_repo(mut self, memory_repo: Arc<dyn MemoryRepository>) -> Self {
        self.memory_repo = memory_repo;
        self
    }

    /// Replaces the [`VectorStore`] used for persistent dense vectors and embedding cache.
    #[must_use]
    pub fn with_vector_store(mut self, vector_store: Arc<dyn VectorStore>) -> Self {
        self.vector_store = vector_store;
        self
    }

    /// Replaces the [`WorkingMemoryRepository`] used for Structured Working Memory & Skill stats.
    #[must_use]
    pub fn with_working_memory(mut self, working_memory: Arc<dyn WorkingMemoryRepository>) -> Self {
        self.working_memory = working_memory;
        self
    }

    /// Replaces the [`ArtifactVersionRepository`] used for M11 Artifact Library & Version History.
    #[must_use]
    pub fn with_artifact_versions(
        mut self,
        artifact_versions: Arc<dyn ArtifactVersionRepository>,
    ) -> Self {
        self.artifact_versions = artifact_versions;
        self
    }

    /// Replaces the [`PermissionAuditRepository`] used for persistent unified permission audits.
    #[must_use]
    pub fn with_permission_audit(
        mut self,
        permission_audit: Arc<dyn PermissionAuditRepository>,
    ) -> Self {
        self.permission_audit = permission_audit;
        self
    }

    /// Replaces the [`StagedEditRepository`] used to persist pending workspace diff reviews.
    #[must_use]
    pub fn with_staged_edits_repo(
        mut self,
        staged_edits_repo: Arc<dyn StagedEditRepository>,
    ) -> Self {
        self.staged_edits_repo = staged_edits_repo;
        self
    }

    /// Replaces the [`BackgroundJobRepository`] used for persisted background jobs.
    #[must_use]
    pub fn with_jobs(mut self, jobs: Arc<dyn BackgroundJobRepository>) -> Self {
        self.jobs = jobs;
        self
    }

    /// Replaces the [`ResearchRepository`] used for `M14 — Deep Research Agent` persistence.
    #[must_use]
    pub fn with_research_repo(mut self, repo: Arc<dyn ResearchRepository>) -> Self {
        self.research_repo = repo;
        self
    }

    /// Wires a structured [`WebSearchProvider`] directly for `M14 — Deep Research Agent`.
    #[must_use]
    pub fn with_web_search_provider(mut self, provider: Arc<dyn WebSearchProvider>) -> Self {
        self.web_search_provider = Some(provider);
        self
    }

    /// Wires a shared live-swappable [`DynamicWebSearchProvider`] slot updated on Settings changes.
    #[must_use]
    pub fn with_web_search_slot(
        mut self,
        slot: crate::web_tools::DynamicWebSearchProvider,
    ) -> Self {
        self.web_search_slot = Some(slot);
        self
    }

    /// Wires a [`WebSearchProviderFactory`] used to build/rebuild search providers from Settings.
    #[must_use]
    pub fn with_web_search_factory(mut self, factory: Arc<dyn WebSearchProviderFactory>) -> Self {
        self.web_search_factory = Some(factory);
        self
    }

    /// Wires an optional [`ResearchPdfExporter`] (backed by `kestrel-tools-work` in desktop/CLI).
    #[must_use]
    pub fn with_research_pdf_exporter(mut self, exporter: Arc<dyn ResearchPdfExporter>) -> Self {
        self.research_pdf_exporter = Some(exporter);
        self
    }

    /// Configures the app data directory used to store reports when no project `root_dir` is set.
    #[must_use]
    pub fn with_data_dir(mut self, dir: PathBuf) -> Self {
        self.data_dir = Some(dir);
        self
    }

    /// Replaces the [`ProviderFactory`] used to build concrete [`AiProvider`] adapters.
    #[must_use]
    pub fn with_provider_factory(mut self, provider_factory: Arc<dyn ProviderFactory>) -> Self {
        self.provider_factory = provider_factory;
        self
    }

    /// Replaces the [`ModelSettingsRepository`] used to resolve per-model overrides.
    #[must_use]
    pub fn with_model_settings(mut self, model_settings: Arc<dyn ModelSettingsRepository>) -> Self {
        self.model_settings = model_settings;
        self
    }

    /// Replaces the [`AssistantRepository`] used for reusable assistant profiles.
    #[must_use]
    pub fn with_assistants(mut self, assistants: Arc<dyn AssistantRepository>) -> Self {
        self.assistants = assistants;
        self
    }

    /// Replaces the [`ExportFileStore`] used for atomic disk exports and bounded backup imports.
    #[must_use]
    pub fn with_export_files(mut self, export_files: Arc<dyn ExportFileStore>) -> Self {
        self.export_files = export_files;
        self
    }

    /// Replaces the [`BlobStore`] used for content-addressed attachment storage.
    #[must_use]
    pub fn with_blobs(mut self, blobs: Arc<dyn BlobStore>) -> Self {
        self.blobs = blobs;
        self
    }

    /// Replaces the [`FilePicker`] used to open native OS multi-file selection dialogs.
    #[must_use]
    pub fn with_file_picker(mut self, file_picker: Arc<dyn FilePicker>) -> Self {
        self.file_picker = file_picker;
        self
    }

    /// Replaces the [`McpServerRepository`] used to persist MCP stdio server configs.
    #[must_use]
    pub fn with_mcp_servers(mut self, mcp_servers: Arc<dyn McpServerRepository>) -> Self {
        self.mcp_servers = mcp_servers;
        self
    }

    /// Replaces the [`McpClient`] transport used for MCP `tools/list` and `tools/call`.
    #[must_use]
    pub fn with_mcp_client(mut self, mcp_client: Arc<dyn McpClient>) -> Self {
        self.mcp_client = mcp_client;
        self
    }

    /// Overrides the streaming SQLite checkpoint policy (defaults to 2 s / 2 KiB).
    #[must_use]
    pub fn with_checkpoint_policy(mut self, policy: CheckpointPolicy) -> Self {
        self.checkpoint_policy = policy;
        self
    }

    /// Overrides the visible-only hardware telemetry polling interval (defaults to 5 s).
    #[must_use]
    pub fn with_telemetry_poll_interval(mut self, interval: Duration) -> Self {
        self.telemetry_poll_interval = interval.max(Duration::from_millis(10));
        self
    }
}

impl fmt::Debug for CoreDependencies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreDependencies").finish_non_exhaustive()
    }
}

/// Headless application service enforcing validation before persisting [`AppSettings`].
#[derive(Clone)]
pub struct SettingsService {
    store: Arc<dyn SettingsStore>,
}

impl SettingsService {
    /// Creates a [`SettingsService`] backed by the provided [`SettingsStore`] port.
    #[must_use]
    pub fn new(store: Arc<dyn SettingsStore>) -> Self {
        Self { store }
    }

    /// Loads settings from storage and validates schema version and field bounds.
    pub async fn load(&self) -> Result<AppSettings, CoreError> {
        let settings = self.store.load().await?;
        settings.validate()?;
        Ok(settings)
    }

    /// Validates `settings` before delegating atomic persistence to [`SettingsStore::save`].
    pub async fn update(&self, settings: AppSettings) -> Result<AppSettings, CoreError> {
        settings.validate()?;
        self.store.save(&settings).await?;
        Ok(settings)
    }

    /// Resets `settings.toml` to validated defaults without deleting SQLite data.
    pub async fn reset(&self) -> Result<AppSettings, CoreError> {
        let defaults = self.store.reset().await?;
        defaults.validate()?;
        Ok(defaults)
    }
}

impl fmt::Debug for SettingsService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsService").finish_non_exhaustive()
    }
}

/// UI-facing handle for sending commands and draining reliable control events and stream deltas.
#[derive(Debug)]
pub struct CoreHandle {
    command_tx: mpsc::Sender<AppCommand>,
    control_rx: mpsc::Receiver<ControlEvent>,
    coalescer: StreamDeltaCoalescer,
    shutdown_token: CancellationToken,
}

impl CoreHandle {
    /// Enqueues an [`AppCommand`] without blocking the caller thread.
    pub fn send_command(&self, cmd: AppCommand) -> Result<(), CoreError> {
        self.command_tx.try_send(cmd).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => CoreError::ChannelFull,
            mpsc::error::TrySendError::Closed(_) => CoreError::ChannelClosed,
        })
    }

    /// Non-blocking poll for the next mandatory [`ControlEvent`].
    ///
    /// **Consumer ordering contract:** Always drain all pending control events
    /// *before* calling [`Self::drain_stream_deltas`] (or prefer
    /// [`Self::poll_frame_updates`]), then apply deltas before control events.
    /// Because background producers call `StreamDeltaCoalescer::flush_stream`
    /// before sending terminal `ControlEvent`s, polling controls first establishes
    /// a happens-before barrier guaranteeing every delta for an observed terminal
    /// event is already included in the subsequent delta drain.
    pub fn try_recv_control(&mut self) -> Option<ControlEvent> {
        self.control_rx.try_recv().ok()
    }

    /// Async receive for the next mandatory [`ControlEvent`].
    pub async fn recv_control(&mut self) -> Option<ControlEvent> {
        self.control_rx.recv().await
    }

    /// Drains all buffered coalesced [`StreamDelta`] items in deterministic stream order.
    ///
    /// Callers polling manually must drain [`Self::try_recv_control`] *before*
    /// calling this method (or use [`Self::poll_frame_updates`]) so no terminal
    /// control event is observed ahead of its pre-flush deltas.
    #[must_use]
    pub fn drain_stream_deltas(&self) -> Vec<StreamDelta> {
        self.coalescer.drain_ready()
    }

    /// Polls all currently queued frame updates in race-free order.
    ///
    /// Drains all pending [`ControlEvent`]s first and then drains coalesced
    /// [`StreamDelta`]s, returning `(deltas, controls)` so the UI applies all
    /// deltas before folding terminal control events without risking a race
    /// between `push_* + flush_stream` and `emit_control_event`.
    #[must_use]
    pub fn poll_frame_updates(&mut self) -> (Vec<StreamDelta>, Vec<ControlEvent>) {
        let mut controls = Vec::new();
        while let Some(evt) = self.try_recv_control() {
            controls.push(evt);
        }
        let deltas = self.drain_stream_deltas();
        (deltas, controls)
    }

    /// Borrows the shared [`StreamDeltaCoalescer`] for background streaming tasks.
    #[must_use]
    pub fn coalescer(&self) -> &StreamDeltaCoalescer {
        &self.coalescer
    }

    /// Returns a cloned bounded command sender for lifecycle/shutdown coordination.
    #[must_use]
    pub fn command_sender(&self) -> mpsc::Sender<AppCommand> {
        self.command_tx.clone()
    }

    /// Returns a cloned [`CancellationToken`] cancelled when the core shuts down.
    #[must_use]
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown_token.clone()
    }
}

/// Background runtime coordinating commands, validated services, and clean shutdown.
#[derive(Debug, Clone, Copy)]
pub struct AppCore;

impl AppCore {
    /// Spawns the `AppCore` background command loop on the active Tokio runtime.
    #[must_use]
    pub fn spawn(
        deps: CoreDependencies,
        repaint: Arc<dyn RepaintSignal>,
    ) -> (CoreHandle, JoinHandle<()>) {
        let coalescer = StreamDeltaCoalescer::new(Arc::clone(&repaint));
        Self::spawn_with_coalescer(deps, repaint, coalescer)
    }

    /// Spawns `AppCore` using a caller-provided [`StreamDeltaCoalescer`].
    #[must_use]
    pub fn spawn_with_coalescer(
        deps: CoreDependencies,
        repaint: Arc<dyn RepaintSignal>,
        coalescer: StreamDeltaCoalescer,
    ) -> (CoreHandle, JoinHandle<()>) {
        let (command_tx, command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (control_tx, control_rx) = mpsc::channel(CONTROL_CHANNEL_CAPACITY);
        let shutdown_token = CancellationToken::new();

        let task_shutdown = shutdown_token.clone();
        let task_coalescer = coalescer.clone();
        let join_handle = tokio::spawn(run_event_loop(
            deps,
            repaint,
            task_coalescer,
            command_rx,
            control_tx,
            task_shutdown,
        ));

        let handle = CoreHandle {
            command_tx,
            control_rx,
            coalescer,
            shutdown_token,
        };

        (handle, join_handle)
    }
}

#[derive(Clone, Debug)]
struct LiveStreamSnapshot {
    message_id: MessageId,
    content: String,
    reasoning: String,
}

#[derive(Clone)]
struct ActiveStreamEntry {
    provider_id: ProviderId,
    model_id: ModelId,
    cancel: CancellationToken,
    live_snapshot: Arc<StdMutex<Option<LiveStreamSnapshot>>>,
}

struct ActiveStreamGuard {
    conversation_id: ConversationId,
    active_streams: Arc<StdMutex<HashMap<ConversationId, ActiveStreamEntry>>>,
    released: bool,
}

impl ActiveStreamGuard {
    fn release(&mut self) {
        if !self.released {
            self.released = true;
            let mut guard = self
                .active_streams
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.remove(&self.conversation_id);
        }
    }
}

impl Drop for ActiveStreamGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Clone)]
struct ActivePullEntry {
    cancel: CancellationToken,
    download_id: Arc<StdMutex<Option<String>>>,
}

struct ActivePullGuard {
    key: (ProviderId, ModelId),
    active_pulls: Arc<StdMutex<HashMap<(ProviderId, ModelId), ActivePullEntry>>>,
    released: bool,
}

impl ActivePullGuard {
    fn release(&mut self) {
        if !self.released {
            self.released = true;
            let mut guard = self
                .active_pulls
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.remove(&self.key);
        }
    }
}

impl Drop for ActivePullGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Clone)]
struct RuntimeCtx {
    deps: CoreDependencies,
    settings_service: SettingsService,
    model_service: ModelService,
    registry: Arc<AsyncRwLock<ProviderRegistry>>,
    hydration_errors: Arc<StdMutex<HashMap<ProviderId, String>>>,
    model_cache: Arc<StdMutex<HashMap<(ProviderId, ModelId), ModelInfo>>>,
    active_streams: Arc<StdMutex<HashMap<ConversationId, ActiveStreamEntry>>>,
    active_pulls: Arc<StdMutex<HashMap<(ProviderId, ModelId), ActivePullEntry>>>,
    mcp_tools: Arc<StdMutex<HashMap<McpServerId, Vec<ToolDefinition>>>>,
    pending_approvals: Arc<StdMutex<HashMap<String, oneshot::Sender<ToolApprovalDecision>>>>,
    active_jobs: Arc<StdMutex<HashMap<BackgroundJobId, CancellationToken>>>,
    staged_edits: Arc<StdMutex<Vec<StagedEdit>>>,
    executed_actions: Arc<StdMutex<HashMap<ConversationId, Vec<ExecutedActionRecord>>>>,
    skills_cache: Arc<StdMutex<Vec<SkillRecord>>>,
    last_skills_project_id: Arc<StdMutex<Option<ProjectId>>>,
    telemetry_poller: Arc<StdMutex<Option<CancellationToken>>>,
    pending_new_chat_plan_mode: Arc<AtomicBool>,
    /// Single GPU execution lock serializing local LLM inference on <= 8 GiB VRAM (Task 96410).
    gpu_inference_lock: Arc<tokio::sync::Mutex<()>>,
    /// In-memory `tokio::sync::broadcast` bus for typed lifecycle hooks (Task 96410 §3D).
    event_bus: AgentEventBroadcastBus,
    /// Verified session evidence ledger backing `task.complete` checks (Task 96410 §3C).
    evidence_ledger: Arc<SessionEvidenceLedger>,
    learn_store: Arc<LearnNotebookStore>,
    /// M13: In-memory `Ask`-mode candidate queue tagged with `(project_id, conversation_id)`.
    /// Never persisted to SQLite and dropped cleanly on restart.
    pending_memory_candidates: Arc<StdMutex<Vec<MemoryCandidate>>>,
    /// Task 59317: Count of automatic/inferred memory candidates queued per session (explicit
    /// requests bypass this cap).
    auto_memory_candidates_per_session: Arc<StdMutex<HashMap<ConversationId, usize>>>,
    /// M13: Last failed tool call per conversation (`(qualified_name, short_error)`) for
    /// deterministic `erro -> correção` verified episodic capture.
    last_failed_tool_by_conv: Arc<StdMutex<HashMap<ConversationId, (String, String)>>>,
    /// Explicit per-conversation execution harness mode overrides (`None` = deterministic auto-routing).
    harness_overrides: Arc<StdMutex<HashMap<ConversationId, HarnessId>>>,
    /// Compiled-in + optional disk-overridden model compatibility profiles (`config/model_profiles/*.toml`).
    model_compat_registry: Arc<ModelCompatibilityProfileRegistry>,
    coalescer: StreamDeltaCoalescer,
    control_tx: mpsc::Sender<ControlEvent>,
    repaint: Arc<dyn RepaintSignal>,
    activity: AgentEventDispatcher,
    shutdown_token: CancellationToken,
}

async fn run_event_loop(
    mut deps: CoreDependencies,
    repaint: Arc<dyn RepaintSignal>,
    coalescer: StreamDeltaCoalescer,
    mut command_rx: mpsc::Receiver<AppCommand>,
    control_tx: mpsc::Sender<ControlEvent>,
    shutdown_token: CancellationToken,
) {
    let evidence_ledger = Arc::new(SessionEvidenceLedger::new());
    let learn_store = Arc::new(LearnNotebookStore::new());
    deps.tool_registry
        .register(Arc::new(ExecutionStateToolProvider::new(
            Arc::clone(&deps.plans),
            Arc::clone(&evidence_ledger),
        )));
    deps.tool_registry.register(Arc::new(
        LearnToolProvider::new(Arc::clone(&deps.plans), Arc::clone(&learn_store))
            .with_learn_repo(Arc::clone(&deps.learn)),
    ));
    let activity = AgentEventDispatcher::new()
        .with_runtime_bridge(control_tx.clone(), Arc::clone(&repaint), coalescer.clone())
        .with_repository(Arc::clone(&deps.agent_events));
    let ctx = RuntimeCtx {
        settings_service: SettingsService::new(Arc::clone(&deps.settings)),
        model_service: ModelService::new(),
        registry: Arc::new(AsyncRwLock::new(ProviderRegistry::new())),
        hydration_errors: Arc::new(StdMutex::new(HashMap::new())),
        model_cache: Arc::new(StdMutex::new(HashMap::new())),
        active_streams: Arc::new(StdMutex::new(HashMap::new())),
        active_pulls: Arc::new(StdMutex::new(HashMap::new())),
        mcp_tools: Arc::new(StdMutex::new(HashMap::new())),
        pending_approvals: Arc::new(StdMutex::new(HashMap::new())),
        active_jobs: Arc::new(StdMutex::new(HashMap::new())),
        staged_edits: Arc::new(StdMutex::new(Vec::new())),
        executed_actions: Arc::new(StdMutex::new(HashMap::new())),
        skills_cache: Arc::new(StdMutex::new(Vec::new())),
        last_skills_project_id: Arc::new(StdMutex::new(None)),
        telemetry_poller: Arc::new(StdMutex::new(None)),
        pending_new_chat_plan_mode: Arc::new(AtomicBool::new(false)),
        gpu_inference_lock: Arc::new(tokio::sync::Mutex::new(())),
        event_bus: AgentEventBroadcastBus::default(),
        evidence_ledger,
        learn_store,
        pending_memory_candidates: Arc::new(StdMutex::new(Vec::new())),
        auto_memory_candidates_per_session: Arc::new(StdMutex::new(HashMap::new())),
        last_failed_tool_by_conv: Arc::new(StdMutex::new(HashMap::new())),
        harness_overrides: Arc::new(StdMutex::new(HashMap::new())),
        model_compat_registry: Arc::new({
            let mut reg = ModelCompatibilityProfileRegistry::with_builtin_profiles();
            let overrides_dir = std::path::Path::new("config/model_profiles");
            if overrides_dir.is_dir()
                && let Err(err) = reg.load_overrides_from_dir(overrides_dir)
            {
                tracing::warn!(
                    path = %overrides_dir.display(),
                    error = %err,
                    "failed to load model profile overrides; continuing with embedded defaults"
                );
            }
            reg
        }),
        deps,
        coalescer,
        control_tx,
        repaint,
        activity,
        shutdown_token,
    };

    let mut registry_hydrated = false;
    let mut tasks = JoinSet::new();

    loop {
        tokio::select! {
            biased;
            () = ctx.shutdown_token.cancelled() => {
                tracing::debug!("AppCore shutting down via cancellation token");
                drain_active_streams_and_tasks(&ctx, &mut tasks).await;
                let _ = emit_control_event(&ctx.control_tx, ctx.repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                break;
            }
            Some(join_res) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(err) = join_res {
                    tracing::warn!(error = %err, "background core task panicked or aborted");
                }
            }
            maybe_cmd = command_rx.recv() => {
                match maybe_cmd {
                    Some(AppCommand::Shutdown) => {
                        tracing::debug!("AppCore received Shutdown command");
                        ctx.shutdown_token.cancel();
                        drain_active_streams_and_tasks(&ctx, &mut tasks).await;
                        let _ = emit_control_event(&ctx.control_tx, ctx.repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                        break;
                    }
                    Some(cmd) => {
                        dispatch_command(cmd, &ctx, &mut registry_hydrated, &mut tasks).await;
                    }
                    None => {
                        tracing::debug!("AppCommand senders dropped; shutting down AppCore");
                        ctx.shutdown_token.cancel();
                        drain_active_streams_and_tasks(&ctx, &mut tasks).await;
                        let _ = emit_control_event(&ctx.control_tx, ctx.repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn drain_active_streams_and_tasks(ctx: &RuntimeCtx, tasks: &mut JoinSet<()>) {
    let stream_tokens: Vec<CancellationToken> = {
        let guard = ctx
            .active_streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.values().map(|entry| entry.cancel.clone()).collect()
    };
    for token in stream_tokens {
        token.cancel();
    }

    let pull_tokens: Vec<CancellationToken> = {
        let guard = ctx
            .active_pulls
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.values().map(|entry| entry.cancel.clone()).collect()
    };
    for token in pull_tokens {
        token.cancel();
    }

    if let Some(token) = ctx
        .telemetry_poller
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        token.cancel();
    }

    ctx.pending_approvals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();

    let job_tokens: Vec<CancellationToken> = {
        let mut guard = ctx
            .active_jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.drain().map(|(_, token)| token).collect()
    };
    for token in job_tokens {
        token.cancel();
    }

    while let Some(res) = tasks.join_next().await {
        if let Err(err) = res {
            tracing::warn!(error = %err, "background core task failed while draining shutdown");
        }
    }

    ctx.deps.mcp_client.disconnect_all().await;
    if let Some(ref rt) = ctx.deps.managed_runtime {
        rt.shutdown().await;
    }
}

async fn dispatch_command(
    cmd: AppCommand,
    ctx: &RuntimeCtx,
    registry_hydrated: &mut bool,
    tasks: &mut JoinSet<()>,
) {
    match cmd {
        AppCommand::LoadInitialState => match load_initial_state(ctx, registry_hydrated).await {
            Ok((settings, conversations, providers, startup_issues)) => {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::InitialStateLoaded {
                        settings,
                        conversations,
                        providers,
                    },
                )
                .await;
                if let Ok(assistants) = ctx.deps.assistants.list_assistants().await
                    && !assistants.is_empty()
                {
                    emit_ignoring_closed(ctx, ControlEvent::AssistantsUpdated(assistants)).await;
                }
                if let Ok(mcp_servers) = ctx.deps.mcp_servers.list_mcp_servers().await
                    && !mcp_servers.is_empty()
                {
                    emit_ignoring_closed(ctx, ControlEvent::McpServersUpdated(mcp_servers)).await;
                }
                if let Ok(projects) = ctx.deps.projects.list_projects(true).await
                    && !projects.is_empty()
                {
                    emit_ignoring_closed(ctx, ControlEvent::ProjectsUpdated(projects)).await;
                }
                if let Ok(jobs) = ctx.deps.jobs.list_jobs(32).await
                    && !jobs.is_empty()
                {
                    emit_ignoring_closed(ctx, ControlEvent::BackgroundJobsUpdated(jobs)).await;
                }
                if let Ok(sessions) = ctx.deps.research_repo.list_sessions(None, 32).await
                    && !sessions.is_empty()
                {
                    emit_ignoring_closed(ctx, ControlEvent::ResearchSessionsLoaded(sessions)).await;
                }
                if let Ok(skills) = load_resolved_skills(ctx, None).await
                    && !skills.is_empty()
                {
                    *ctx.skills_cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = skills.clone();
                    emit_ignoring_closed(ctx, ControlEvent::SkillsUpdated(skills)).await;
                }
                if let Ok(templates) = ctx.deps.skills_repo.list_prompt_templates().await
                    && !templates.is_empty()
                {
                    emit_ignoring_closed(ctx, ControlEvent::PromptTemplatesUpdated(templates))
                        .await;
                }
                if let Ok(persisted_edits) = ctx.deps.staged_edits_repo.list_staged_edits().await
                    && !persisted_edits.is_empty()
                {
                    *ctx.staged_edits
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = persisted_edits.clone();
                    emit_ignoring_closed(ctx, ControlEvent::StagedEditsUpdated(persisted_edits))
                        .await;
                }
                if let Ok(audit_events) = ctx
                    .deps
                    .permission_audit
                    .list_permission_audits(None, 50)
                    .await
                    && !audit_events.is_empty()
                {
                    emit_ignoring_closed(
                        ctx,
                        ControlEvent::PermissionAuditLoaded {
                            project_id: None,
                            events: audit_events,
                        },
                    )
                    .await;
                }
                handle_load_learn_notebooks_cmd(ctx).await;
                if let Ok(loaded) = ctx.settings_service.load().await
                    && let Some(cfg) = loaded.web_search_config
                {
                    hydrate_web_search_from_config(ctx, &cfg).await;
                }
                for (provider_id, reason) in startup_issues {
                    emit_ignoring_closed(
                        ctx,
                        ControlEvent::ProviderHealthUpdated {
                            provider_id,
                            status: Err(reason),
                            unreachable_hint: None,
                        },
                    )
                    .await;
                }
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to load initial state");
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            }
        },
        AppCommand::UpdateSettings(next) => {
            let event = match ctx.settings_service.update(next).await {
                Ok(saved) => ControlEvent::SettingsUpdated(saved),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to update settings");
                    ControlEvent::ErrorBanner(err.to_string())
                }
            };
            emit_ignoring_closed(ctx, event).await;
        }
        AppCommand::ResetSettings => {
            let event = match ctx.settings_service.reset().await {
                Ok(defaults) => ControlEvent::SettingsUpdated(defaults),
                Err(err) => {
                    tracing::error!(error = %err, "failed to reset settings");
                    ControlEvent::ErrorBanner(err.to_string())
                }
            };
            emit_ignoring_closed(ctx, event).await;
        }
        AppCommand::SaveWebSearchConfig { config, secret } => {
            handle_save_web_search_config_cmd(ctx, config, secret).await;
        }
        AppCommand::ResetWebSearchConfig => {
            handle_reset_web_search_config_cmd(ctx).await;
        }
        AppCommand::ProbeProvider { provider_id } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_probe_provider(task_ctx, provider_id, provider).await;
            });
        }
        AppCommand::RefreshModels {
            provider_id,
            filter,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_refresh_models(task_ctx, provider_id, provider, filter).await;
            });
        }
        AppCommand::LoadModel {
            provider_id,
            model_id,
            options,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_load_model(task_ctx, provider_id, provider, model_id, options).await;
            });
        }
        AppCommand::UnloadModel {
            provider_id,
            model_id,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_unload_model(task_ctx, provider_id, provider, model_id).await;
            });
        }
        AppCommand::ReloadModel {
            provider_id,
            model_id,
            options,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_reload_model(task_ctx, provider_id, provider, model_id, options).await;
            });
        }
        AppCommand::SendQuickPrompt {
            conversation_id,
            provider_id,
            model_id,
            prompt,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let stream_cancel = ctx.shutdown_token.child_token();
            let already_active = {
                let mut guard = ctx
                    .active_streams
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if guard.contains_key(&conversation_id) {
                    true
                } else {
                    guard.insert(
                        conversation_id.clone(),
                        ActiveStreamEntry {
                            provider_id: provider_id.clone(),
                            model_id: model_id.clone(),
                            cancel: stream_cancel.clone(),
                            live_snapshot: Arc::new(StdMutex::new(None)),
                        },
                    );
                    false
                }
            };

            if already_active {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "generation already in progress for conversation '{conversation_id}'"
                    )),
                )
                .await;
                return;
            }

            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_quick_prompt(
                    task_ctx,
                    conversation_id,
                    provider_id,
                    provider,
                    model_id,
                    prompt,
                    stream_cancel,
                )
                .await;
            });
        }
        AppCommand::CreateConversation {
            provider_id,
            model_id,
        } => {
            handle_create_conversation_cmd(ctx, provider_id, model_id).await;
        }
        AppCommand::LoadConversation { conversation_id } => {
            handle_load_conversation_cmd(ctx, conversation_id).await;
        }
        AppCommand::RenameConversation {
            conversation_id,
            title,
        } => {
            handle_rename_conversation_cmd(ctx, conversation_id, title).await;
        }
        AppCommand::DeleteConversation { conversation_id } => {
            handle_delete_conversation_cmd(ctx, conversation_id).await;
        }
        AppCommand::UpdateConversationConfig {
            conversation_id,
            provider_id,
            model_id,
            system_prompt,
            params,
        } => {
            handle_update_conversation_config_cmd(
                ctx,
                conversation_id,
                provider_id,
                model_id,
                system_prompt,
                params,
            )
            .await;
        }
        AppCommand::SendMessage {
            conversation_id,
            provider_id,
            model_id,
            content,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_send_message_cmd(ctx, conversation_id, provider_id, model_id, content, tasks)
                .await;
        }
        AppCommand::SendMessageWithImages {
            conversation_id,
            provider_id,
            model_id,
            assistant_id,
            project_id,
            content,
            images,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_send_message_with_images_cmd(
                ctx,
                conversation_id,
                provider_id,
                model_id,
                assistant_id,
                project_id,
                content,
                images,
                tasks,
            )
            .await;
        }
        AppCommand::OpenAttachmentPicker { allow_images } => {
            let task_ctx = ctx.clone();
            let cancel = ctx.shutdown_token.child_token();
            tasks.spawn(async move {
                match task_ctx
                    .deps
                    .file_picker
                    .pick_attachments(allow_images, cancel)
                    .await
                {
                    Ok(paths) if !paths.is_empty() => {
                        emit_ignoring_closed(&task_ctx, ControlEvent::AttachmentsPicked { paths })
                            .await;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        emit_ignoring_closed(
                            &task_ctx,
                            ControlEvent::ErrorBanner(format!("failed to open file picker: {err}")),
                        )
                        .await;
                    }
                }
            });
        }
        AppCommand::PasteClipboardAttachments { allow_images } => {
            let task_ctx = ctx.clone();
            let cancel = ctx.shutdown_token.child_token();
            tasks.spawn(async move {
                match task_ctx
                    .deps
                    .file_picker
                    .read_clipboard_attachments(allow_images, cancel)
                    .await
                {
                    Ok(ClipboardAttachment::FilePaths(paths)) if !paths.is_empty() => {
                        emit_ignoring_closed(&task_ctx, ControlEvent::AttachmentsPicked { paths })
                            .await;
                    }
                    Ok(ClipboardAttachment::Image { filename, bytes }) if !bytes.is_empty() => {
                        emit_ignoring_closed(
                            &task_ctx,
                            ControlEvent::ClipboardImagePasted { filename, bytes },
                        )
                        .await;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::debug!(error = %err, "clipboard attachment read skipped");
                    }
                }
            });
        }
        AppCommand::EditMessage {
            conversation_id,
            message_id,
            new_content,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_edit_message_cmd(ctx, conversation_id, message_id, new_content, tasks).await;
        }
        AppCommand::RegenerateMessage {
            conversation_id,
            message_id,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_regenerate_message_cmd(ctx, conversation_id, message_id, tasks).await;
        }
        AppCommand::DeleteMessage {
            conversation_id,
            message_id,
        } => {
            handle_delete_message_cmd(ctx, conversation_id, message_id).await;
        }
        AppCommand::ContinueMessage {
            conversation_id,
            message_id,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_continue_message_cmd(ctx, conversation_id, message_id, tasks).await;
        }
        AppCommand::SwitchMessageBranch {
            conversation_id,
            target_message_id,
        } => {
            handle_switch_message_branch_cmd(ctx, conversation_id, target_message_id).await;
        }
        AppCommand::SearchConversations {
            request_id,
            query,
            limit,
        } => {
            handle_search_conversations_cmd(ctx, request_id, query, limit).await;
        }
        AppCommand::SendEphemeralMessage {
            conversation_id,
            assistant_message_id,
            provider_id,
            model_id,
            history,
            system_prompt,
            params,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_send_ephemeral_message_cmd(
                ctx,
                conversation_id,
                assistant_message_id,
                provider_id,
                model_id,
                history,
                system_prompt,
                params,
                tasks,
            )
            .await;
        }
        AppCommand::CancelGeneration { conversation_id } => {
            let cancel = {
                let guard = ctx
                    .active_streams
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard
                    .get(&conversation_id)
                    .map(|entry| entry.cancel.clone())
            };
            if let Some(token) = cancel {
                token.cancel();
            }
        }
        AppCommand::UpdateProviderConfig(config) => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_save_provider(ctx, config, ProviderSecretUpdate::Unchanged, tasks).await;
        }
        AppCommand::SaveProvider {
            config,
            secret_update,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_save_provider(ctx, config, secret_update, tasks).await;
        }
        AppCommand::DeleteProvider { provider_id } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_delete_provider(ctx, provider_id).await;
        }
        AppCommand::PullModel {
            provider_id,
            request,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_pull_model_cmd(ctx, provider_id, request, tasks).await;
        }
        AppCommand::InspectPullVariants {
            provider_id,
            repo_or_url,
            source,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_inspect_pull_variants_cmd(ctx, provider_id, repo_or_url, source, tasks).await;
        }
        AppCommand::CancelPull {
            provider_id,
            model_id,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_cancel_pull_cmd(ctx, provider_id, model_id, tasks).await;
        }
        AppCommand::ControlDownload {
            provider_id,
            download_id,
            action,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_control_download_cmd(ctx, provider_id, download_id, action, tasks).await;
        }
        AppCommand::DeleteModel {
            provider_id,
            model_id,
            confirm,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_delete_model_cmd(ctx, provider_id, model_id, confirm, tasks).await;
        }
        AppCommand::LoadModelOptions {
            provider_id,
            model_id,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_load_model_options_cmd(ctx, provider_id, model_id, tasks).await;
        }
        AppCommand::SaveModelOptions {
            provider_id,
            model_id,
            server_options,
            user_settings,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_save_model_options_cmd(
                ctx,
                provider_id,
                model_id,
                server_options,
                user_settings,
                tasks,
            )
            .await;
        }
        AppCommand::FetchSystemInfo { provider_id } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_fetch_system_info_cmd(ctx, provider_id, tasks).await;
        }
        AppCommand::SetHardwareTelemetryVisible {
            provider_id,
            visible,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_set_hardware_telemetry_visible_cmd(ctx, provider_id, visible, tasks).await;
        }
        AppCommand::UpsertAssistant(assistant) => {
            handle_upsert_assistant_cmd(ctx, assistant).await;
        }
        AppCommand::DeleteAssistant { assistant_id } => {
            handle_delete_assistant_cmd(ctx, assistant_id).await;
        }
        AppCommand::CreateConversationWithAssistant {
            assistant_id,
            provider_id,
            model_id,
        } => {
            handle_create_conversation_with_assistant_cmd(ctx, assistant_id, provider_id, model_id)
                .await;
        }
        AppCommand::SetConversationAssistant {
            conversation_id,
            assistant_id,
        } => {
            handle_set_conversation_assistant_cmd(ctx, conversation_id, assistant_id).await;
        }
        AppCommand::ExportConversation {
            conversation_id,
            format,
            target_path,
        } => {
            handle_export_conversation_cmd(ctx, conversation_id, format, target_path).await;
        }
        AppCommand::ExportAllBackup { target_path } => {
            handle_export_all_backup_cmd(ctx, target_path).await;
        }
        AppCommand::ImportBackupFromPath { path } => {
            handle_import_backup_from_path_cmd(ctx, path).await;
        }
        AppCommand::ImportBackupJson { json } => {
            handle_import_backup_json_cmd(ctx, json).await;
        }
        AppCommand::UpsertMcpServer(server) => {
            handle_upsert_mcp_server_cmd(ctx, server).await;
        }
        AppCommand::DeleteMcpServer { server_id } => {
            handle_delete_mcp_server_cmd(ctx, server_id).await;
        }
        AppCommand::ConnectMcpServer { server_id } => {
            handle_connect_mcp_server_cmd(ctx, server_id, tasks).await;
        }
        AppCommand::DisconnectMcpServer { server_id } => {
            handle_disconnect_mcp_server_cmd(ctx, server_id).await;
        }
        AppCommand::RespondToolApproval {
            approval_id,
            decision,
        } => {
            let sender = ctx
                .pending_approvals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&approval_id);
            if let Some(tx) = sender {
                let _ = tx.send(decision);
            }
            emit_ignoring_closed(ctx, ControlEvent::ToolApprovalResolved { approval_id }).await;
        }
        AppCommand::UpsertProject(project) => {
            handle_upsert_project_cmd(ctx, project).await;
        }
        AppCommand::ArchiveProject {
            project_id,
            archived,
        } => {
            handle_archive_project_cmd(ctx, project_id, archived).await;
        }
        AppCommand::DeleteProject { project_id } => {
            handle_delete_project_cmd(ctx, project_id).await;
        }
        AppCommand::CreateConversationInProject {
            project_id,
            provider_id,
            model_id,
        } => {
            handle_create_conversation_in_project_cmd(ctx, project_id, provider_id, model_id).await;
        }
        AppCommand::AssignConversationProject {
            conversation_id,
            project_id,
        } => {
            handle_assign_conversation_project_cmd(ctx, conversation_id, project_id).await;
        }
        AppCommand::ArchiveConversation {
            conversation_id,
            archived,
        } => {
            handle_archive_conversation_cmd(ctx, conversation_id, archived).await;
        }
        AppCommand::ForkConversationFromMessage {
            conversation_id,
            message_id,
        } => {
            handle_fork_conversation_from_message_cmd(ctx, conversation_id, message_id).await;
        }
        AppCommand::LoadProjectFiles { project_id } => {
            handle_load_project_files_cmd(ctx, project_id).await;
        }
        AppCommand::BrowseWorkspace {
            project_id,
            relative_path,
        } => {
            handle_browse_workspace_cmd(ctx, project_id, relative_path).await;
        }
        AppCommand::ReadWorkspaceFile {
            project_id,
            relative_path,
        } => {
            handle_read_workspace_file_cmd(ctx, project_id, relative_path).await;
        }
        AppCommand::AddProjectFile { project_id, file } => {
            handle_add_project_file_cmd(ctx, project_id, file, tasks).await;
        }
        AppCommand::DeleteProjectFile {
            project_id,
            file_id,
        } => {
            handle_delete_project_file_cmd(ctx, project_id, file_id).await;
        }
        AppCommand::CancelBackgroundJob { job_id } => {
            handle_cancel_background_job_cmd(ctx, job_id).await;
        }
        AppCommand::ReloadSkills { project_id } => {
            handle_reload_skills_cmd(ctx, project_id).await;
        }
        AppCommand::SaveSkill(request) => {
            handle_save_skill_cmd(ctx, request).await;
        }
        AppCommand::InstallSkillFromDir { source_dir, scope } => {
            handle_install_skill_from_dir_cmd(ctx, source_dir, scope).await;
        }
        AppCommand::SetSkillEnabled { skill_id, enabled } => {
            handle_set_skill_enabled_cmd(ctx, skill_id, enabled).await;
        }
        AppCommand::DeleteSkill { scope, slug } => {
            handle_delete_skill_cmd(ctx, scope, slug).await;
        }
        AppCommand::LoadSkillReference { skill_id, rel_path } => {
            handle_load_skill_reference_cmd(ctx, skill_id, rel_path).await;
        }
        AppCommand::UpsertPromptTemplate(template) => {
            handle_upsert_prompt_template_cmd(ctx, template).await;
        }
        AppCommand::DeletePromptTemplate { template_id } => {
            handle_delete_prompt_template_cmd(ctx, template_id).await;
        }
        AppCommand::ApplyStagedEdit { edit_id } => {
            handle_apply_staged_edit_cmd(ctx, edit_id).await;
        }
        AppCommand::RejectStagedEdit { edit_id } => {
            handle_reject_staged_edit_cmd(ctx, edit_id).await;
        }
        AppCommand::ApplyStagedHunk {
            edit_id,
            hunk_index,
            accept,
        } => {
            handle_apply_staged_hunk_cmd(ctx, edit_id, hunk_index, accept).await;
        }
        AppCommand::AcceptAllStagedEdits { project_id } => {
            handle_accept_all_staged_edits_cmd(ctx, project_id).await;
        }
        AppCommand::RejectAllStagedEdits { project_id } => {
            handle_reject_all_staged_edits_cmd(ctx, project_id).await;
        }
        AppCommand::RollbackStagedEdit { edit_id } => {
            handle_rollback_staged_edit_cmd(ctx, edit_id).await;
        }
        AppCommand::SetApprovalMode {
            project_id,
            mode,
            confirmed_full_access,
        } => {
            handle_set_approval_mode_cmd(ctx, project_id, mode, confirmed_full_access).await;
        }
        AppCommand::SetHarnessMode {
            conversation_id,
            harness,
        } => {
            {
                let mut guard = ctx
                    .harness_overrides
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match harness {
                    Some(id) => {
                        guard.insert(conversation_id.clone(), id);
                    }
                    None => {
                        guard.remove(&conversation_id);
                    }
                }
            }
            if let Some(id) = harness {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::HarnessSelected {
                        conversation_id,
                        harness: id,
                        explicit: true,
                    },
                )
                .await;
            }
        }
        AppCommand::LoadPermissionAudit { project_id, limit } => {
            handle_load_permission_audit_cmd(ctx, project_id, limit).await;
        }
        AppCommand::OpenProjectFolderPicker => {
            let task_ctx = ctx.clone();
            let cancel = ctx.shutdown_token.child_token();
            tasks.spawn(async move {
                match task_ctx.deps.file_picker.pick_folder(cancel).await {
                    Ok(Some(path)) => {
                        emit_ignoring_closed(&task_ctx, ControlEvent::ProjectFolderPicked { path })
                            .await;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        emit_ignoring_closed(&task_ctx, ControlEvent::ErrorBanner(err.to_string()))
                            .await;
                    }
                }
            });
        }
        AppCommand::OpenExternalUrl { url } => {
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                let res = tokio::task::spawn_blocking(move || open_external_url_sync(&url)).await;
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        emit_ignoring_closed(&task_ctx, ControlEvent::ErrorBanner(err)).await;
                    }
                    Err(err) => {
                        emit_ignoring_closed(
                            &task_ctx,
                            ControlEvent::ErrorBanner(format!("Failed to open link: {err}")),
                        )
                        .await;
                    }
                }
            });
        }
        AppCommand::OpenResourceExternal { resource_id } => {
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                handle_open_resource_external_cmd(&task_ctx, resource_id).await;
            });
        }
        AppCommand::OpenWorkspaceFileExternal {
            project_id,
            conversation_id,
            rel_path,
        } => {
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                handle_open_workspace_file_external_cmd(
                    &task_ctx,
                    project_id,
                    conversation_id,
                    rel_path,
                )
                .await;
            });
        }
        AppCommand::EnsureManagedRuntime => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_managed_runtime_cmd(ctx, false, tasks).await;
        }
        AppCommand::RestartManagedRuntime => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_managed_runtime_cmd(ctx, true, tasks).await;
        }
        AppCommand::InstallStarterModel {
            provider_id,
            model_id,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_install_starter_model_cmd(ctx, provider_id, model_id, tasks).await;
        }
        AppCommand::SetGoalContract(contract) => {
            handle_set_goal_contract_cmd(ctx, contract).await;
        }
        AppCommand::SetGoalPlanMode {
            conversation_id,
            enabled,
        } => {
            handle_set_goal_plan_mode_cmd(ctx, conversation_id, enabled).await;
        }
        AppCommand::SetPendingPlanMode { enabled } => {
            ctx.pending_new_chat_plan_mode
                .store(enabled, Ordering::SeqCst);
        }
        AppCommand::ProposeGoalPlan {
            conversation_id,
            plan,
        } => {
            handle_propose_goal_plan_cmd(ctx, conversation_id, plan).await;
        }
        AppCommand::ApproveGoalPlan { conversation_id } => {
            handle_approve_goal_plan_cmd(ctx, conversation_id).await;
        }
        AppCommand::RejectGoalPlan {
            conversation_id,
            reason,
        } => {
            handle_reject_goal_plan_cmd(ctx, conversation_id, reason).await;
        }
        AppCommand::SwitchGoalSubGoal {
            conversation_id,
            title,
            return_condition,
        } => {
            handle_switch_goal_subgoal_cmd(ctx, conversation_id, title, return_condition).await;
        }
        AppCommand::ReturnGoalSubGoal {
            conversation_id,
            evidence,
        } => {
            handle_return_goal_subgoal_cmd(ctx, conversation_id, evidence).await;
        }
        AppCommand::CompleteGoalContract { conversation_id } => {
            handle_complete_goal_contract_cmd(ctx, conversation_id).await;
        }
        AppCommand::ClearGoalContract { conversation_id } => {
            handle_clear_goal_contract_cmd(ctx, conversation_id).await;
        }
        AppCommand::OpenResourcePreview {
            resource_id,
            source_message_id,
        } => {
            handle_open_resource_preview_cmd(ctx, resource_id, source_message_id).await;
        }
        AppCommand::UpsertExecutionPlan { plan } => {
            handle_upsert_execution_plan_cmd(ctx, plan).await;
        }
        AppCommand::EditPlanStep {
            plan_id,
            step_id,
            title,
            short_description,
            operation_class,
        } => {
            handle_edit_plan_step_cmd(
                ctx,
                plan_id,
                step_id,
                title,
                short_description,
                operation_class,
            )
            .await;
        }
        AppCommand::AddPlanStep { plan_id, step } => {
            handle_add_plan_step_cmd(ctx, plan_id, step).await;
        }
        AppCommand::RemovePlanStep { plan_id, step_id } => {
            handle_remove_plan_step_cmd(ctx, plan_id, step_id).await;
        }
        AppCommand::ReorderPlanStep {
            plan_id,
            step_id,
            new_index,
        } => {
            handle_reorder_plan_step_cmd(ctx, plan_id, step_id, new_index).await;
        }
        AppCommand::AnswerPlanClarification {
            plan_id,
            question_id,
            answer,
        } => {
            handle_answer_plan_clarification_cmd(ctx, plan_id, question_id, answer).await;
        }
        AppCommand::AddPlanRequirement {
            plan_id,
            requirement,
        } => {
            handle_add_plan_requirement_cmd(ctx, plan_id, requirement).await;
        }
        AppCommand::ApproveExecutionPlan {
            plan_id,
            expected_revision,
        } => {
            handle_approve_execution_plan_cmd(ctx, plan_id, expected_revision).await;
        }
        AppCommand::RejectExecutionPlan { plan_id, reason } => {
            handle_reject_execution_plan_cmd(ctx, plan_id, reason).await;
        }
        AppCommand::PauseExecutionPlan { plan_id } => {
            handle_pause_execution_plan_cmd(ctx, plan_id).await;
        }
        AppCommand::ResumeExecutionPlan { plan_id } => {
            handle_resume_execution_plan_cmd(ctx, plan_id).await;
        }
        AppCommand::ListProjectArtifactVersions { project_id } => {
            handle_list_project_artifact_versions_cmd(ctx, project_id).await;
        }
        AppCommand::AcceptArtifactVersion { version_id } => {
            handle_update_artifact_acceptance_cmd(
                ctx,
                version_id,
                ArtifactAcceptanceStatus::Accepted,
                ArtifactLifecycleStage::Accepted,
            )
            .await;
        }
        AppCommand::RejectArtifactVersion { version_id } => {
            handle_update_artifact_acceptance_cmd(
                ctx,
                version_id,
                ArtifactAcceptanceStatus::Rejected,
                ArtifactLifecycleStage::Rejected,
            )
            .await;
        }
        AppCommand::CompareArtifactVersions {
            project_id,
            base_version_id,
            target_version_id,
        } => {
            handle_compare_artifact_versions_cmd(
                ctx,
                project_id,
                base_version_id,
                target_version_id,
            )
            .await;
        }
        AppCommand::ExportArtifactVersion {
            version_id,
            target_rel_path,
            target_format,
        } => {
            handle_export_artifact_version_cmd(ctx, version_id, target_rel_path, target_format)
                .await;
        }
        AppCommand::LoadLearnNotebooks => {
            handle_load_learn_notebooks_cmd(ctx).await;
        }
        AppCommand::DispatchLearnHomeAction(action) => {
            handle_dispatch_learn_home_action_cmd(ctx, action).await;
        }
        AppCommand::SaveLearnNotebook {
            scope,
            node_meta,
            flashcards,
            plan,
        } => {
            handle_save_learn_notebook_cmd(ctx, scope, node_meta, flashcards, plan).await;
        }
        AppCommand::ReviewLearnFlashcard { card } => {
            if let Err(err) = ctx.deps.learn.upsert_learn_flashcards(vec![card]).await {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!("Failed to save flashcard review: {err}")),
                )
                .await;
            } else {
                handle_load_learn_notebooks_cmd(ctx).await;
            }
        }
        AppCommand::UpdateLearnProgress { plan_id, node_meta } => {
            if let Err(err) = ctx.deps.learn.upsert_learn_progress(node_meta).await {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "Failed to update lesson progress for {}: {err}",
                        plan_id.as_str()
                    )),
                )
                .await;
            } else {
                handle_load_learn_notebooks_cmd(ctx).await;
            }
        }
        AppCommand::OpenLearnCreateSourcePicker => {
            let task_ctx = ctx.clone();
            let cancel = ctx.shutdown_token.child_token();
            tasks.spawn(async move {
                if let Ok(paths) = task_ctx
                    .deps
                    .file_picker
                    .pick_attachments(false, cancel)
                    .await
                    && !paths.is_empty()
                {
                    emit_ignoring_closed(
                        &task_ctx,
                        ControlEvent::LearnCreateSourcesPicked { paths },
                    )
                    .await;
                }
            });
        }
        AppCommand::OpenLearnSourcePicker { plan_id } => {
            let task_ctx = ctx.clone();
            let cancel = ctx.shutdown_token.child_token();
            tasks.spawn(async move {
                match task_ctx
                    .deps
                    .file_picker
                    .pick_attachments(false, cancel)
                    .await
                {
                    Ok(paths) if !paths.is_empty() => {
                        let mut scope = match task_ctx.deps.learn.get_source_scope(&plan_id).await {
                            Ok(Some(existing)) => existing,
                            Ok(None) => {
                                crate::learn::SourceScope::new(plan_id.clone(), true, Vec::new())
                            }
                            Err(err) => {
                                emit_ignoring_closed(
                                    &task_ctx,
                                    ControlEvent::ErrorBanner(format!(
                                        "Failed to load notebook sources: {err}"
                                    )),
                                )
                                .await;
                                return;
                            }
                        };

                        let computed = tokio::task::spawn_blocking(move || {
                            const MAX_HASH_BYTES: usize = 32 * 1024 * 1024;
                            let mut items = Vec::with_capacity(paths.len());
                            for path in paths {
                                let label = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or("source")
                                    .to_owned();
                                let hash = match std::fs::metadata(&path) {
                                    Ok(meta) if meta.len() <= MAX_HASH_BYTES as u64 => {
                                        match std::fs::read(&path) {
                                            Ok(bytes) => {
                                                crate::learn::source_digest_hex(&path, &bytes)
                                            }
                                            Err(_) => crate::learn::source_digest_hex(&path, &[]),
                                        }
                                    }
                                    _ => crate::learn::source_digest_hex(&path, &[]),
                                };
                                items.push((path, label, hash));
                            }
                            items
                        })
                        .await
                        .unwrap_or_default();

                        let mut changed = false;
                        for (path, label, content_hash) in computed {
                            if scope.sources.iter().any(|s| s.path == path) {
                                continue;
                            }
                            let id = scope.next_source_id();
                            scope.sources.push(crate::learn::SourceRef {
                                id,
                                path,
                                content_hash,
                                label,
                            });
                            changed = true;
                        }

                        if changed {
                            if let Err(err) = task_ctx.deps.learn.save_source_scope(scope).await {
                                emit_ignoring_closed(
                                    &task_ctx,
                                    ControlEvent::ErrorBanner(format!(
                                        "Failed to save notebook sources: {err}"
                                    )),
                                )
                                .await;
                                return;
                            }
                            handle_load_learn_notebooks_cmd(&task_ctx).await;
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        emit_ignoring_closed(&task_ctx, ControlEvent::ErrorBanner(err.to_string()))
                            .await;
                    }
                }
            });
        }
        AppCommand::DeleteLearnNotebook { plan_id } => {
            let linked_conv_id = ctx
                .deps
                .plans
                .get_plan(&plan_id)
                .await
                .ok()
                .flatten()
                .and_then(|p| p.session_id);
            if let Err(err) = ctx.deps.learn.delete_source_scope(&plan_id).await {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "Failed to delete study notebook {}: {err}",
                        plan_id.as_str()
                    )),
                )
                .await;
            } else {
                if let Some(conv_id) = linked_conv_id {
                    let _ = ctx.deps.conversations.delete_conversation(&conv_id).await;
                }
                emit_ignoring_closed(ctx, ControlEvent::LearnNotebookDeleted { plan_id }).await;
                handle_load_learn_notebooks_cmd(ctx).await;
            }
        }
        AppCommand::GenerateLearnStudyPack {
            plan_id,
            topic,
            scope,
            provider_id,
            model_id,
            language,
        } => {
            let task_ctx = ctx.clone();
            let cancel = ctx.shutdown_token.child_token();
            tasks.spawn(async move {
                handle_generate_learn_study_pack_cmd(
                    &task_ctx,
                    plan_id,
                    topic,
                    scope,
                    provider_id,
                    model_id,
                    language,
                    cancel,
                )
                .await;
            });
        }
        AppCommand::GenerateLearnAudioOverview {
            plan_id,
            topic,
            scope,
        } => {
            let task_ctx = ctx.clone();
            let audio_dir = std::env::temp_dir().join("kestrel-learn-audio");
            tasks.spawn(async move {
                let result = tokio::task::spawn_blocking(move || {
                    crate::learn::synthesize_cpu_tts_audio_overview(&topic, &scope, &audio_dir)
                })
                .await;
                if let Ok(res) = result {
                    emit_ignoring_closed(
                        &task_ctx,
                        ControlEvent::LearnAudioOverviewReady {
                            plan_id,
                            result: res,
                        },
                    )
                    .await;
                }
            });
        }
        AppCommand::ListMemories {
            scope,
            query,
            include_expired,
        } => {
            handle_list_memories_cmd(ctx, scope, query, include_expired).await;
        }
        AppCommand::SaveMemory { record } => {
            handle_save_memory_cmd(ctx, record).await;
        }
        AppCommand::DeleteMemory { id } => {
            handle_delete_memory_cmd(ctx, id).await;
        }
        AppCommand::TogglePinMemory { id, pinned } => {
            handle_toggle_pin_memory_cmd(ctx, id, pinned).await;
        }
        AppCommand::ListDecisions {
            project_id,
            status_filter,
        } => {
            handle_list_decisions_cmd(ctx, project_id, status_filter).await;
        }
        AppCommand::SaveDecision { record } => {
            handle_save_decision_cmd(ctx, record).await;
        }
        AppCommand::SupersedeDecision {
            old_id,
            new_decision,
        } => {
            handle_supersede_decision_cmd(ctx, old_id, new_decision).await;
        }
        AppCommand::DeleteDecision { id } => {
            handle_delete_decision_cmd(ctx, id).await;
        }
        AppCommand::ApproveMemoryCandidate {
            candidate_id,
            active_project_id,
        } => {
            handle_approve_memory_candidate_cmd(ctx, candidate_id, active_project_id).await;
        }
        AppCommand::DismissMemoryCandidate { candidate_id } => {
            if let Ok(mut queue) = ctx.pending_memory_candidates.lock() {
                queue.retain(|c| c.id != candidate_id);
            }
            emit_ignoring_closed(ctx, ControlEvent::MemoryCandidateResolved { candidate_id }).await;
        }
        AppCommand::DismissMemoryConflict { group_id, pair_key } => {
            handle_dismiss_memory_conflict_cmd(ctx, group_id, pair_key).await;
        }
        AppCommand::ConsolidateMemories { scope } => {
            handle_consolidate_memories_cmd(ctx, scope).await;
        }
        AppCommand::FinalizeSessionObservations {
            conversation_id,
            project_id,
        } => {
            let settings = ctx.settings_service.load().await.unwrap_or_default();
            spawn_lifecycle_observation(
                ctx,
                settings.memory_capture_policy,
                &settings.memory_settings,
                crate::memory::ObservationEventType::SessionCompleted,
                project_id.clone(),
                Some(conversation_id.clone()),
                format!("conv:{conversation_id}:session_end"),
                format!("Session {conversation_id} completed"),
                serde_json::json!({ "event": "session_completed" }).to_string(),
            );
            if settings.memory_settings.auto_consolidation_enabled
                && settings.memory_capture_policy != MemoryCapturePolicy::Off
            {
                let scope = match project_id {
                    Some(pid) => MemoryScopeFilter::GlobalAndProject(pid),
                    None => MemoryScopeFilter::GlobalOnly,
                };
                let task_ctx = ctx.clone();
                tasks.spawn(async move {
                    handle_consolidate_memories_cmd(&task_ctx, scope).await;
                });
            }
        }
        AppCommand::AuditMemories { scope } => {
            handle_audit_memories_cmd(ctx, scope).await;
        }
        AppCommand::ExportMemoriesMarkdown { scope, base_dir } => {
            handle_export_memories_markdown_cmd(ctx, scope, base_dir).await;
        }
        AppCommand::ImportMemoriesMarkdown {
            base_dir,
            overwrite_conflicts,
        } => {
            handle_import_memories_markdown_cmd(ctx, base_dir, overwrite_conflicts).await;
        }
        AppCommand::RebuildMemoryIndexes => {
            handle_rebuild_memory_indexes_cmd(ctx).await;
        }
        AppCommand::SetMemoryCapturePolicy { policy } => {
            handle_set_memory_capture_policy_cmd(ctx, policy).await;
        }
        AppCommand::UpdateMemoryRuntimeSettings { settings } => {
            handle_update_memory_runtime_settings_cmd(ctx, settings).await;
        }
        AppCommand::SaveMessageToMemory {
            project_id,
            conversation_id,
            title,
            content,
            source_ref,
        } => {
            handle_save_message_to_memory_cmd(
                ctx,
                project_id,
                conversation_id,
                title,
                content,
                source_ref,
            )
            .await;
        }
        AppCommand::StartDeepResearch {
            conversation_id,
            project_id,
            provider_id,
            model_id,
            topic,
            budget,
        } => {
            handle_start_deep_research_cmd(
                ctx,
                conversation_id,
                project_id,
                provider_id,
                model_id,
                topic,
                budget,
            )
            .await;
        }
        AppCommand::ResumeDeepResearch {
            session_id,
            additional_query,
            extra_budget,
        } => {
            handle_resume_deep_research_cmd(ctx, session_id, additional_query, extra_budget).await;
        }
        AppCommand::ExportResearchReport {
            session_id,
            format,
            destination_path,
        } => {
            handle_export_research_report_cmd(ctx, session_id, format, destination_path).await;
        }
        AppCommand::Shutdown => {}
    }
}

async fn emit_ignoring_closed(ctx: &RuntimeCtx, event: ControlEvent) {
    if emit_control_event(&ctx.control_tx, ctx.repaint.as_ref(), event)
        .await
        .is_err()
    {
        tracing::debug!("ControlEvent receiver closed before delivery");
    }
}

fn is_loopback_endpoint_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or(&lower);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if auth.starts_with('[') {
        auth.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        auth.split(':').next().unwrap_or("")
    };
    host == "localhost" || host == "127.0.0.1" || host == "::1"
}

async fn request_research_run_approval(
    ctx: &RuntimeCtx,
    conversation_id: Option<&ConversationId>,
    project_id: Option<&ProjectId>,
    topic: &str,
    budget: &ResearchBudget,
    reason_label: &str,
) -> bool {
    let approval_id = format!("research-{}", crate::domain::new_ulid());
    let binding_hash = format!(
        "research:{}:{}:{}",
        budget.max_sub_queries, budget.max_searches, budget.max_pages
    );
    let args_pretty = serde_json::to_string_pretty(&serde_json::json!({
        "topic": topic,
        "max_sub_queries": budget.max_sub_queries,
        "max_searches": budget.max_searches,
        "max_pages": budget.max_pages,
        "max_concurrency_http": budget.max_concurrency_http,
        "network_policy": "read-only HTTPS (SSRF blocked)",
    }))
    .unwrap_or_else(|_| budget.summary_label());

    let (tx, rx) = oneshot::channel();
    ctx.pending_approvals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(approval_id.clone(), tx);

    let conv_id = conversation_id
        .cloned()
        .unwrap_or_else(|| ConversationId::new("deep-research"));
    emit_ignoring_closed(
        ctx,
        ControlEvent::ToolApprovalRequested(PendingToolApproval {
            approval_id: approval_id.clone(),
            conversation_id: conv_id.clone(),
            tool_call_id: approval_id.clone(),
            server_id: McpServerId::new("native-research"),
            server_name: "Deep Research".to_owned(),
            tool_name: "deep_research".to_owned(),
            qualified_name: "research__run".to_owned(),
            arguments_pretty: args_pretty,
            operation_category: Some("external".to_owned()),
            target_resource: Some(topic.to_owned()),
            project_label: project_id.map(|p| p.as_str().to_owned()),
            risk_level: Some("medium".to_owned()),
            reversible: Some(true),
            binding_hash: Some(binding_hash.clone()),
            preview_excerpt: Some(format!("{reason_label}\n{}", budget.summary_label())),
        }),
    )
    .await;

    let decision = tokio::select! {
        biased;
        () = ctx.shutdown_token.cancelled() => None,
        res = rx => res.ok(),
    };
    ctx.pending_approvals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&approval_id);
    emit_ignoring_closed(ctx, ControlEvent::ToolApprovalResolved { approval_id }).await;

    let approved = matches!(decision, Some(ToolApprovalDecision::Approve));
    let audit = PermissionAuditEvent::new(
        project_id.cloned(),
        conversation_id.cloned(),
        ApprovalMode::AskForApproval,
        OperationCategory::External,
        "research__run".to_owned(),
        Some(topic.to_owned()),
        if approved { "allow" } else { "deny" },
        ApprovalSource::UserExplicit,
        crate::permissions::RiskLevel::Medium,
        binding_hash,
        if approved {
            "User approved Deep Research web budget for this run."
        } else {
            "User denied Deep Research run."
        },
    );
    record_and_emit_permission_audit(ctx, audit).await;
    approved
}

async fn hydrate_web_search_from_config(
    ctx: &RuntimeCtx,
    config: &crate::web_tools::WebSearchConfig,
) {
    let (Some(slot), Some(factory)) = (&ctx.deps.web_search_slot, &ctx.deps.web_search_factory)
    else {
        return;
    };
    let sentinel = ProviderId::from("web_search");
    let api_key = match &config.api_key_ref {
        Some(secret_ref) => match ctx.deps.secrets.resolve(&sentinel, secret_ref).await {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(error = %err, "failed to resolve web search API key");
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "Web search API key could not be resolved: {err}"
                    )),
                )
                .await;
                return;
            }
        },
        None => None,
    };
    match factory.build(config, api_key) {
        Ok(provider) => slot.swap(Some(provider)),
        Err(err) => {
            tracing::warn!(error = %err, "failed to initialize configured web search backend");
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!(
                    "Failed to initialize web search backend: {err}"
                )),
            )
            .await;
        }
    }
}

async fn handle_save_web_search_config_cmd(
    ctx: &RuntimeCtx,
    mut config: crate::web_tools::WebSearchConfig,
    secret: crate::events::ProviderSecretUpdate,
) {
    config.endpoint_url = config.endpoint_url.trim().to_owned();
    if let Err(err) =
        crate::web_tools::validate_web_url(&config.endpoint_url, config.allow_insecure_http)
    {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Invalid web search URL: {err}")),
        )
        .await;
        return;
    }

    let mut next = match ctx.settings_service.load().await {
        Ok(s) => s,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };
    let prev_keyring_key = next
        .web_search_config
        .as_ref()
        .and_then(|c| match &c.api_key_ref {
            Some(SecretRef::Keyring(k)) => Some(k.clone()),
            _ => None,
        });
    let sentinel = ProviderId::from("web_search");
    let mut session_key: Option<String> = None;

    match secret {
        crate::events::ProviderSecretUpdate::Unchanged => {
            config.api_key_ref = next
                .web_search_config
                .as_ref()
                .and_then(|c| c.api_key_ref.clone());
        }
        crate::events::ProviderSecretUpdate::StoreKeyring { key, secret } => {
            if secret.trim().is_empty() {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(
                        "API key cannot be empty when saving to OS keyring.".to_owned(),
                    ),
                )
                .await;
                return;
            }
            if let Err(err) = SecretRef::parse(&format!("keyring:{key}")) {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
            if let Err(err) = ctx.deps.secrets.store_keyring(&key, secret.trim()).await {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "OS keyring unavailable ({err}). Use env:VAR_NAME or Session Only instead — API keys are never written to disk."
                    )),
                )
                .await;
                return;
            }
            if let Some(old_key) = prev_keyring_key.as_deref()
                && old_key != key
            {
                let _ = ctx.deps.secrets.delete_keyring(old_key).await;
            }
            config.api_key_ref = Some(SecretRef::Keyring(key));
        }
        crate::events::ProviderSecretUpdate::SetEnvVar(var_name) => {
            let trimmed = var_name.trim();
            let parsed = match SecretRef::parse(&format!("env:{trimmed}")) {
                Ok(r) => r,
                Err(err) => {
                    emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                    return;
                }
            };
            if let Some(old_key) = prev_keyring_key.as_deref() {
                let _ = ctx.deps.secrets.delete_keyring(old_key).await;
            }
            config.api_key_ref = Some(parsed);
        }
        crate::events::ProviderSecretUpdate::SetSessionOnly(secret) => {
            if let Some(old_key) = prev_keyring_key.as_deref() {
                let _ = ctx.deps.secrets.delete_keyring(old_key).await;
            }
            let trimmed = secret.trim().to_owned();
            if !trimmed.is_empty() {
                let _ = ctx
                    .deps
                    .secrets
                    .set_session_secret(&sentinel, trimmed.clone())
                    .await;
                session_key = Some(trimmed);
            }
            config.api_key_ref = None;
        }
        crate::events::ProviderSecretUpdate::Clear => {
            if let Some(old_key) = prev_keyring_key.as_deref() {
                let _ = ctx.deps.secrets.delete_keyring(old_key).await;
            }
            let _ = ctx.deps.secrets.clear_session_secret(&sentinel).await;
            config.api_key_ref = None;
        }
    }

    let resolved_key = if session_key.is_some() {
        session_key
    } else if let Some(ref secret_ref) = config.api_key_ref {
        match ctx.deps.secrets.resolve(&sentinel, secret_ref).await {
            Ok(v) => v,
            Err(err) => {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "Saved web search reference, but key could not be resolved: {err}"
                    )),
                )
                .await;
                None
            }
        }
    } else {
        None
    };

    next.web_search_config = Some(config.clone());
    match ctx.settings_service.update(next).await {
        Ok(saved) => {
            if let (Some(slot), Some(factory)) =
                (&ctx.deps.web_search_slot, &ctx.deps.web_search_factory)
            {
                match factory.build(&config, resolved_key) {
                    Ok(provider) => slot.swap(Some(provider)),
                    Err(err) => {
                        emit_ignoring_closed(
                            ctx,
                            ControlEvent::ErrorBanner(format!(
                                "Settings saved, but web search backend failed to initialize: {err}"
                            )),
                        )
                        .await;
                    }
                }
            }
            emit_ignoring_closed(ctx, ControlEvent::SettingsUpdated(saved)).await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_reset_web_search_config_cmd(ctx: &RuntimeCtx) {
    let mut next = match ctx.settings_service.load().await {
        Ok(s) => s,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };
    if let Some(SecretRef::Keyring(old_key)) = next
        .web_search_config
        .as_ref()
        .and_then(|c| c.api_key_ref.as_ref())
    {
        let _ = ctx.deps.secrets.delete_keyring(old_key).await;
    }
    let sentinel = ProviderId::from("web_search");
    let _ = ctx.deps.secrets.clear_session_secret(&sentinel).await;
    next.web_search_config = None;
    match ctx.settings_service.update(next).await {
        Ok(saved) => {
            if let (Some(slot), Some(factory)) =
                (&ctx.deps.web_search_slot, &ctx.deps.web_search_factory)
            {
                slot.swap(factory.build_default().ok());
            }
            emit_ignoring_closed(ctx, ControlEvent::SettingsUpdated(saved)).await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

#[expect(clippy::too_many_arguments)]
async fn spawn_deep_research_run(
    ctx: &RuntimeCtx,
    session_id: ResearchSessionId,
    project_id: Option<ProjectId>,
    conversation_id: Option<ConversationId>,
    provider_id: ProviderId,
    model_id: ModelId,
    topic: String,
    budget: ResearchBudget,
    additional_query: Option<String>,
    extra_budget: Option<ResearchBudget>,
) {
    let Some(web_search) = ctx.deps.web_search_provider.clone() else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Web search provider is not configured for Deep Research.".to_owned(),
            ),
        )
        .await;
        return;
    };
    let ai_provider = ctx.registry.read().await.get(&provider_id).cloned();
    let Some(ai_provider) = ai_provider else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "Provider '{provider_id}' is not available for Deep Research."
            )),
        )
        .await;
        return;
    };

    // Serialize local providers behind gpu_inference_lock to protect <= 8 GiB VRAM.
    let needs_gpu_lock = match ai_provider.kind() {
        ProviderKind::Lemonade => true,
        ProviderKind::OpenAiCompatible => ctx
            .deps
            .providers
            .list_providers()
            .await
            .ok()
            .and_then(|list| {
                list.into_iter()
                    .find(|p| p.id == provider_id)
                    .map(|p| is_loopback_endpoint_url(&p.base_url))
            })
            .unwrap_or(false),
    };
    let project_root = if let Some(ref pid) = project_id {
        ctx.deps
            .projects
            .list_projects(true)
            .await
            .ok()
            .and_then(|list| list.into_iter().find(|p| &p.id == pid))
            .and_then(|p| p.root_dir)
    } else {
        None
    };

    let job_id = BackgroundJobId::new_ulid();
    let cancel = ctx.shutdown_token.child_token();
    ctx.active_jobs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(job_id.clone(), cancel.clone());

    let ctx_bg = ctx.clone();
    let job_id_bg = job_id.clone();
    let update_tx = ctx.control_tx.clone();
    let update_repaint = Arc::clone(&ctx.repaint);
    let on_session_update: crate::research::SessionUpdateHook = Arc::new(move |rec| {
        let tx = update_tx.clone();
        let rep = Arc::clone(&update_repaint);
        tokio::spawn(async move {
            let _ =
                emit_control_event(&tx, rep.as_ref(), ControlEvent::ResearchSessionUpdated(rec))
                    .await;
        });
    });

    tokio::spawn(async move {
        let deps = DeepResearchDeps {
            ai_provider,
            web_search,
            research_repo: Arc::clone(&ctx_bg.deps.research_repo),
            jobs_repo: Arc::clone(&ctx_bg.deps.jobs),
            artifact_versions: Some(Arc::clone(&ctx_bg.deps.artifact_versions)),
            export_files: Arc::clone(&ctx_bg.deps.export_files),
            vector_store: Some(Arc::clone(&ctx_bg.deps.vector_store)),
            embedder: None,
            embedding_model: None,
            pdf_exporter: ctx_bg.deps.research_pdf_exporter.clone(),
            activity: Some(Arc::new(ctx_bg.activity.clone())),
            gpu_inference_lock: needs_gpu_lock.then(|| Arc::clone(&ctx_bg.gpu_inference_lock)),
            on_session_update: Some(on_session_update),
        };
        let runner = DeepResearchRunner::new(deps);
        let req = DeepResearchRequest {
            session_id,
            job_id: job_id_bg.clone(),
            project_id,
            project_root: project_root.map(PathBuf::from),
            conversation_id,
            provider_id,
            model_id,
            topic,
            budget: budget.for_production(),
            data_dir: ctx_bg.deps.data_dir.clone(),
            additional_query,
            extra_budget: extra_budget.map(ResearchBudget::for_production),
        };
        if let Err(err) = runner.run(req, cancel).await {
            tracing::info!(error = %err, "deep research run ended without completion");
        }
        ctx_bg
            .active_jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&job_id_bg);
        if let Ok(jobs) = ctx_bg.deps.jobs.list_jobs(32).await {
            emit_ignoring_closed(&ctx_bg, ControlEvent::BackgroundJobsUpdated(jobs)).await;
        }
    });
}

async fn handle_start_deep_research_cmd(
    ctx: &RuntimeCtx,
    conversation_id: Option<ConversationId>,
    project_id: Option<ProjectId>,
    provider_id: ProviderId,
    model_id: ModelId,
    topic: String,
    budget: ResearchBudget,
) {
    let trimmed = topic.trim().to_owned();
    if trimmed.is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("Enter a topic for Deep Research.".to_owned()),
        )
        .await;
        return;
    }
    let prod_budget = budget.for_production();
    let session_id = ResearchSessionId::new_ulid();
    let now = crate::chat_service::unix_timestamp_secs();
    let mut initial = ResearchSessionRecord {
        id: session_id.clone(),
        project_id: project_id.clone(),
        conversation_id: conversation_id.clone(),
        job_id: None,
        provider_id: provider_id.clone(),
        model_id: model_id.clone(),
        topic: trimmed.clone(),
        status: ResearchSessionStatus::PendingApproval,
        current_stage: ResearchStage::Decompose,
        retrieval_mode: RetrievalMode::Fts5Only,
        sub_queries: Vec::new(),
        executed_queries: Vec::new(),
        pending_urls: Vec::new(),
        budget: prod_budget,
        budget_used: Default::default(),
        report_markdown: String::new(),
        report_artifact_version_id: None,
        summary: ResearchSummary::default(),
        error_message: None,
        created_at: now,
        updated_at: now,
        completed_at: None,
    };
    let _ = ctx.deps.research_repo.upsert_session(initial.clone()).await;
    emit_ignoring_closed(ctx, ControlEvent::ResearchSessionUpdated(initial.clone())).await;

    let ctx_bg = ctx.clone();
    tokio::spawn(async move {
        let approved = request_research_run_approval(
            &ctx_bg,
            conversation_id.as_ref(),
            project_id.as_ref(),
            &trimmed,
            &prod_budget,
            "Approve read-only web research budget for this run:",
        )
        .await;
        if !approved {
            initial.status = ResearchSessionStatus::Cancelled;
            initial.error_message = Some("Denied by user".to_owned());
            initial.updated_at = crate::chat_service::unix_timestamp_secs();
            let _ = ctx_bg
                .deps
                .research_repo
                .upsert_session(initial.clone())
                .await;
            emit_ignoring_closed(&ctx_bg, ControlEvent::ResearchSessionUpdated(initial)).await;
            return;
        }

        spawn_deep_research_run(
            &ctx_bg,
            session_id,
            project_id,
            conversation_id,
            provider_id,
            model_id,
            trimmed,
            prod_budget,
            None,
            None,
        )
        .await;
    });
}

async fn handle_resume_deep_research_cmd(
    ctx: &RuntimeCtx,
    session_id: ResearchSessionId,
    additional_query: Option<String>,
    extra_budget: Option<ResearchBudget>,
) {
    let Ok(Some(session)) = ctx.deps.research_repo.get_session(&session_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("Research session not found.".to_owned()),
        )
        .await;
        return;
    };
    let expands_scope = additional_query
        .as_deref()
        .is_some_and(|q| !q.trim().is_empty())
        || extra_budget.is_some();
    let effective_budget = match extra_budget {
        Some(ref extra) => session.budget.for_production().extended_by(extra),
        None => session.budget.for_production(),
    };
    let ctx_bg = ctx.clone();
    tokio::spawn(async move {
        if expands_scope {
            let approved = request_research_run_approval(
                &ctx_bg,
                session.conversation_id.as_ref(),
                session.project_id.as_ref(),
                &session.topic,
                &effective_budget,
                "Approve expanded Deep Research scope/budget:",
            )
            .await;
            if !approved {
                return;
            }
        }
        spawn_deep_research_run(
            &ctx_bg,
            session.id,
            session.project_id,
            session.conversation_id,
            session.provider_id,
            session.model_id,
            session.topic,
            session.budget.for_production(),
            additional_query,
            extra_budget.map(ResearchBudget::for_production),
        )
        .await;
    });
}

async fn handle_export_research_report_cmd(
    ctx: &RuntimeCtx,
    session_id: ResearchSessionId,
    format: ResearchExportFormat,
    destination_path: PathBuf,
) {
    let Ok(Some(session)) = ctx.deps.research_repo.get_session(&session_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("Research session not found for export.".to_owned()),
        )
        .await;
        return;
    };
    let sources = ctx
        .deps
        .research_repo
        .list_sources(&session_id)
        .await
        .unwrap_or_default();
    let claims = ctx
        .deps
        .research_repo
        .list_claims(&session_id)
        .await
        .unwrap_or_default();
    let report = ResearchReport {
        schema_version: ResearchReport::CURRENT_SCHEMA_VERSION,
        markdown: session.report_markdown.clone(),
        narrative: String::new(),
        session,
        sources,
        claims,
    };
    match export_research_report(
        &report,
        format,
        &destination_path,
        ctx.deps.export_files.as_ref(),
        ctx.deps.research_pdf_exporter.as_deref(),
    )
    .await
    {
        Ok(()) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ResearchReportExported {
                    session_id,
                    format,
                    destination_path: destination_path.display().to_string(),
                },
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("Failed to export research report: {err}")),
            )
            .await;
        }
    }
}

fn is_safe_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.is_empty()
}

fn launch_os_default_app_sync(target: &str, kind_label: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(target);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", target]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(target);
        c
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Could not open {kind_label} '{target}': {err}"))
}

fn open_external_url_sync(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !is_safe_http_url(trimmed) {
        return Err(format!(
            "Blocked unsafe URL scheme (only http:// and https:// are allowed): {trimmed}"
        ));
    }
    launch_os_default_app_sync(trimmed, "browser link")
}

async fn resolve_workspace_file_canonical(
    ctx: &RuntimeCtx,
    project_id: Option<&ProjectId>,
    conversation_id: Option<&ConversationId>,
    rel_path: &str,
    display_name: &str,
) -> Result<std::path::PathBuf, String> {
    let root_dir = if let Some(pid) = project_id {
        resolve_project_root_dir(ctx, pid).await
    } else {
        None
    }
    .or_else(|| resolve_conversation_workspace_dir(ctx, conversation_id));

    match root_dir {
        Some(root) => {
            if let Err(err) = crate::resources::validate_safe_relative_path(rel_path) {
                Err(format!("Blocked unsafe artifact path: {err}"))
            } else {
                let candidate = root.join(rel_path);
                match (root.canonicalize(), candidate.canonicalize()) {
                    (Ok(root_canon), Ok(abs_canon)) => {
                        if !abs_canon.starts_with(&root_canon) {
                            Err("Blocked path escaping workspace root.".to_owned())
                        } else if !abs_canon.is_file() {
                            Err(format!(
                                "Artifact file '{display_name}' does not exist on disk yet."
                            ))
                        } else {
                            Ok(abs_canon)
                        }
                    }
                    (_, Err(_)) => Err(format!(
                        "Artifact file '{display_name}' does not exist on disk yet (apply any pending diff first)."
                    )),
                    (Err(err), _) => Err(format!("Workspace root unavailable: {err}")),
                }
            }
        }
        None => Err(format!(
            "No workspace folder is attached for '{display_name}'."
        )),
    }
}

async fn handle_open_workspace_file_external_cmd(
    ctx: &RuntimeCtx,
    project_id: Option<ProjectId>,
    conversation_id: Option<ConversationId>,
    rel_path: String,
) {
    let display = std::path::Path::new(&rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&rel_path);
    match resolve_workspace_file_canonical(
        ctx,
        project_id.as_ref(),
        conversation_id.as_ref(),
        &rel_path,
        display,
    )
    .await
    {
        Ok(path) => {
            let path_str = path.to_string_lossy().into_owned();
            let res =
                tokio::task::spawn_blocking(move || launch_os_default_app_sync(&path_str, "file"))
                    .await;
            match res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
                }
                Err(err) => {
                    emit_ignoring_closed(
                        ctx,
                        ControlEvent::ErrorBanner(format!("Failed to open file: {err}")),
                    )
                    .await;
                }
            }
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        }
    }
}

async fn handle_open_resource_external_cmd(ctx: &RuntimeCtx, resource_id: ResourceId) {
    let resource = match ctx.deps.resources.get_resource(&resource_id).await {
        Ok(Some(res)) => res,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!(
                    "Could not open artifact '{resource_id}': resource not found."
                )),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    if let Err(reason) = validate_resource_access(
        &resource,
        resource.project_id.as_ref(),
        resource.session_id.as_ref(),
    ) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(reason)).await;
        return;
    }

    let resolved_path: Result<std::path::PathBuf, String> =
        if let Some(ref rel_path) = resource.rel_path {
            resolve_workspace_file_canonical(
                ctx,
                resource.project_id.as_ref(),
                resource.session_id.as_ref(),
                rel_path,
                &resource.name,
            )
            .await
        } else if let Some(ref storage_key) = resource.storage_key {
            match ctx.deps.blobs.read_blob(storage_key).await {
                Ok(bytes) => {
                    let open_dir = std::env::temp_dir().join("kestrel-open");
                    let safe_name: String = resource
                        .name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    let target = open_dir.join(format!("{}_{safe_name}", resource.id.as_str()));
                    tokio::task::spawn_blocking(move || {
                        std::fs::create_dir_all(&open_dir)
                            .and_then(|()| std::fs::write(&target, &bytes))
                            .map(|()| target)
                            .map_err(|e| format!("Failed to stage artifact for external app: {e}"))
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("Failed to stage artifact: {e}")))
                }
                Err(err) => Err(format!("Unable to read stored artifact: {err}")),
            }
        } else {
            Err(format!(
                "Artifact '{}' has no file path or stored content to open.",
                resource.name
            ))
        };

    match resolved_path {
        Ok(path) => {
            let path_str = path.to_string_lossy().into_owned();
            let res =
                tokio::task::spawn_blocking(move || launch_os_default_app_sync(&path_str, "file"))
                    .await;
            match res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
                }
                Err(err) => {
                    emit_ignoring_closed(
                        ctx,
                        ControlEvent::ErrorBanner(format!("Failed to open file: {err}")),
                    )
                    .await;
                }
            }
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        }
    }
}

async fn load_learn_notebook_snapshots(
    ctx: &RuntimeCtx,
) -> Result<(Vec<crate::learn::LearnNotebookSnapshot>, usize), StorageError> {
    let now = unix_timestamp_secs();
    let scopes = ctx.deps.learn.list_source_scopes().await?;
    let mut notebooks = Vec::with_capacity(scopes.len());
    let mut total_due = 0usize;

    for scope in scopes {
        let progress = ctx.deps.learn.list_learn_progress(&scope.plan_id).await?;
        let flashcards = ctx.deps.learn.list_learn_flashcards(&scope.plan_id).await?;
        let stored_plan = ctx.deps.plans.get_plan(&scope.plan_id).await?;

        let topic = stored_plan
            .as_ref()
            .map(|p| crate::learn::strip_learn_prefix(&p.title).to_owned())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| scope.sources.first().map(|s| s.label.clone()))
            .unwrap_or_else(|| scope.plan_id.as_str().to_owned());

        let mut pack = crate::learn::generate_study_pack(&topic, &scope, now);
        if let Some(plan) = stored_plan {
            pack.plan = plan;
        }
        if !progress.is_empty() {
            pack.node_meta = progress;
        }
        if !flashcards.is_empty() {
            pack.flashcards = flashcards;
        }
        let conv_id = pack.plan.session_id.clone();
        let proj_id = pack.plan.project_id.clone();
        let summary = crate::learn::derive_notebook_summary(&scope, &pack, conv_id, proj_id, now);
        total_due = total_due.saturating_add(summary.due_flashcards);
        notebooks.push(crate::learn::LearnNotebookSnapshot {
            summary,
            scope,
            pack,
            audio_overview: None,
        });
    }
    notebooks.sort_by_key(|n| std::cmp::Reverse(n.summary.updated_at));
    Ok((notebooks, total_due))
}

async fn handle_load_learn_notebooks_cmd(ctx: &RuntimeCtx) {
    match load_learn_notebook_snapshots(ctx).await {
        Ok((notebooks, total_due_flashcards)) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::LearnNotebooksLoaded {
                    notebooks,
                    total_due_flashcards,
                },
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("Failed to load study notebooks: {err}")),
            )
            .await;
        }
    }
}

#[expect(clippy::too_many_arguments)]
async fn handle_generate_learn_study_pack_cmd(
    ctx: &RuntimeCtx,
    plan_id: PlanId,
    topic: String,
    scope: crate::learn::SourceScope,
    provider_id: Option<ProviderId>,
    model_id: Option<ModelId>,
    language: crate::learn::LearnLanguage,
    cancel: CancellationToken,
) {
    const MAX_SOURCE_READ_BYTES: usize = 32 * 1024 * 1024;
    let now = unix_timestamp_secs();

    // 1. Extract real UTF-8 text from every attached SourceRef (PDF via `pdftotext`, MD, TXT, CSV, code).
    let mut extracted_docs = Vec::new();
    let mut warnings = Vec::new();
    for src in &scope.sources {
        let raw_bytes = match ctx
            .deps
            .blobs
            .read_file_bounded(&src.path, MAX_SOURCE_READ_BYTES)
            .await
        {
            Ok(bytes) => bytes,
            Err(err) => {
                warnings.push(format!("{}: {err}", src.label));
                continue;
            }
        };
        let mime = match classify_attachment_bytes(&src.label, &raw_bytes) {
            Ok((_kind, m)) => m,
            Err(_) => "text/plain",
        };
        match ctx
            .deps
            .blobs
            .extract_document_text(mime.to_owned(), raw_bytes)
            .await
        {
            Ok(text) if !text.trim().is_empty() => {
                extracted_docs.push(crate::learn::ExtractedSourceDoc {
                    source_id: src.id.clone(),
                    label: src.label.clone(),
                    text,
                });
            }
            Ok(_) => warnings.push(format!("{}: sem texto extraível", src.label)),
            Err(err) => warnings.push(format!("{}: {err}", src.label)),
        }
    }

    let extracted_sources = extracted_docs.len();
    ctx.learn_store.set_active_plan_id(Some(plan_id.clone()));
    ctx.learn_store.set_scope(scope.clone());
    ctx.learn_store
        .set_extracted_docs(&plan_id, &extracted_docs);
    let mut generated_pack: Option<crate::learn::StudyPack> = None;
    let mut used_model = false;

    // 2. If a chat model is selected & registered, lazily load it and request a grounded JSON StudyPack.
    if let (Some(pid), Some(mid)) = (provider_id.as_ref(), model_id.as_ref())
        && let Some(provider) = ctx.registry.read().await.get(pid).cloned()
    {
        let settings = ctx.deps.settings.load().await.unwrap_or_default();
        let active_other_models = Vec::new();
        let load_opts =
            resolve_effective_load_options(ctx, pid, &provider, mid, LoadOptions::default()).await;
        let load_res = ctx
            .model_service
            .ensure_model_loaded_with_hook(
                &provider,
                mid,
                load_opts,
                settings.model_load_policy,
                settings.auto_unload_on_switch,
                &active_other_models,
                cancel.clone(),
                || notify_model_loading(ctx, pid, mid),
            )
            .await;

        let load_ok = load_res.is_ok();
        let load_err = load_res.as_ref().err().map(ToString::to_string);
        // Always emit terminal ModelLoadStateChanged (Loaded / Unloaded) so the UI spinner stops.
        emit_model_switch_events(ctx, pid, mid, load_res).await;

        if load_ok {
            let clean_topic = crate::learn::strip_learn_prefix(&topic).to_owned();
            let prompt = crate::learn::build_study_pack_prompt_with_language(
                &clean_topic,
                &extracted_docs,
                language,
            );
            let schema_fmt = crate::domain::ResponseFormat::JsonSchema {
                name: "kestrel_study_pack".to_owned(),
                description: Some("Structured Study Pack grounded in notebook sources".to_owned()),
                schema: crate::learn::study_pack_json_schema(),
                strict: true,
            };
            let messages = vec![
                ChatMessage::text(MessageRole::System, crate::learn::STUDY_PACK_SKILL_PROMPT),
                ChatMessage::text(MessageRole::User, prompt),
            ];
            let mut acc = stream_collect_text(
                provider.as_ref(),
                mid,
                messages.clone(),
                Some(schema_fmt),
                cancel.clone(),
                &mut warnings,
            )
            .await;

            // If provider rejected JSON Schema grammar mode, retry once with plain JsonObject mode.
            if acc.trim().is_empty() {
                acc = stream_collect_text(
                    provider.as_ref(),
                    mid,
                    messages,
                    Some(crate::domain::ResponseFormat::JsonObject),
                    cancel.clone(),
                    &mut warnings,
                )
                .await;
            }

            if let Some(pack) =
                crate::learn::parse_generated_study_pack_json(&acc, &clean_topic, &scope, now)
            {
                generated_pack = Some(pack);
                used_model = true;
            } else if !acc.trim().is_empty() {
                // Single bounded JSON-repair pass for small local models.
                let repair_msgs = vec![
                    ChatMessage::text(MessageRole::System, crate::learn::STUDY_PACK_SKILL_PROMPT),
                    ChatMessage::text(
                        MessageRole::User,
                        crate::learn::build_study_pack_repair_prompt(&acc),
                    ),
                ];
                let repaired = stream_collect_text(
                    provider.as_ref(),
                    mid,
                    repair_msgs,
                    Some(crate::domain::ResponseFormat::JsonObject),
                    cancel.clone(),
                    &mut warnings,
                )
                .await;
                if let Some(pack) = crate::learn::parse_generated_study_pack_json(
                    &repaired,
                    &clean_topic,
                    &scope,
                    now,
                ) {
                    generated_pack = Some(pack);
                    used_model = true;
                } else {
                    warnings.push(
                        "Resposta do modelo não pôde ser interpretada como JSON; usado resumo local das fontes."
                            .to_owned(),
                    );
                }
            }
        } else if let Some(err) = load_err {
            warnings.push(format!("falha ao carregar modelo: {err}"));
        }
    }

    // 3. Clean deterministic fallback grounded in the real extracted document excerpts.
    let mut pack = generated_pack.unwrap_or_else(|| {
        crate::learn::generate_study_pack_from_extracted_docs(&topic, &scope, &extracted_docs, now)
    });
    pack.plan.id = plan_id.clone();
    let prev_plan = ctx.deps.plans.get_plan(&plan_id).await.ok().flatten();
    let prev_rev = prev_plan.as_ref().map_or(0, |p| p.revision);
    pack.plan.revision = prev_rev.saturating_add(1);
    if let Some(prev) = prev_plan {
        if pack.plan.session_id.is_none() {
            pack.plan.session_id = prev.session_id;
        }
        if pack.plan.project_id.is_none() {
            pack.plan.project_id = prev.project_id;
        }
    }

    let _ = ctx.deps.plans.upsert_plan(pack.plan.clone()).await;
    let _ = ctx.deps.learn.save_source_scope(scope.clone()).await;
    let _ = ctx
        .deps
        .learn
        .upsert_learn_progress(pack.node_meta.clone())
        .await;
    let _ = ctx
        .deps
        .learn
        .upsert_learn_flashcards(pack.flashcards.clone())
        .await;

    let summary = crate::learn::derive_notebook_summary(
        &scope,
        &pack,
        pack.plan.session_id.clone(),
        pack.plan.project_id.clone(),
        now,
    );
    let notebook = crate::learn::LearnNotebookSnapshot {
        summary,
        scope,
        pack,
        audio_overview: None,
    };
    let warning = (!warnings.is_empty()).then(|| warnings.join(" · "));
    emit_ignoring_closed(
        ctx,
        ControlEvent::LearnStudyPackGenerated {
            plan_id,
            notebook: Box::new(notebook.clone()),
            used_model,
            extracted_sources,
            warning,
        },
    )
    .await;
    emit_learn_notebook_conversation(ctx, &notebook).await;
    handle_load_learn_notebooks_cmd(ctx).await;
}

async fn stream_collect_text(
    provider: &dyn AiProvider,
    model_id: &ModelId,
    messages: Vec<ChatMessage>,
    response_format: Option<crate::domain::ResponseFormat>,
    cancel: CancellationToken,
    warnings: &mut Vec<String>,
) -> String {
    let request = ChatRequest {
        model: model_id.clone(),
        messages,
        params: SamplingParams {
            temperature: Some(0.15),
            max_tokens: Some(1800),
            ..SamplingParams::default()
        },
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format,
    };
    let Ok(mut stream) = provider.chat_stream(request, cancel).await else {
        return String::new();
    };
    let mut acc = String::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(ChatStreamEvent::ContentDelta(chunk)) => acc.push_str(&chunk),
            Ok(ChatStreamEvent::Finished { .. }) => break,
            Ok(_) => {}
            Err(err) => {
                warnings.push(format!("modelo interrompido: {err}"));
                break;
            }
        }
    }
    acc
}

async fn handle_save_learn_notebook_cmd(
    ctx: &RuntimeCtx,
    scope: crate::learn::SourceScope,
    node_meta: Vec<crate::learn::LearnNodeMeta>,
    flashcards: Vec<crate::learn::Flashcard>,
    mut plan: ExecutionPlan,
) {
    let plan_id = scope.plan_id.clone();
    if (plan.session_id.is_none() || plan.project_id.is_none())
        && let Ok(Some(prev)) = ctx.deps.plans.get_plan(&plan_id).await
    {
        if plan.session_id.is_none() {
            plan.session_id = prev.session_id;
        }
        if plan.project_id.is_none() {
            plan.project_id = prev.project_id;
        }
    }
    if let Err(err) = ctx.deps.plans.upsert_plan(plan).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Failed to save study plan: {err}")),
        )
        .await;
        return;
    }
    if let Err(err) = ctx.deps.learn.save_source_scope(scope).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Failed to save source scope: {err}")),
        )
        .await;
        return;
    }
    if let Err(err) = ctx.deps.learn.upsert_learn_progress(node_meta).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Failed to save learn progress: {err}")),
        )
        .await;
        return;
    }
    if let Err(err) = ctx.deps.learn.upsert_learn_flashcards(flashcards).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Failed to save flashcards: {err}")),
        )
        .await;
        return;
    }
    emit_ignoring_closed(ctx, ControlEvent::LearnNotebookSaved { plan_id }).await;
    handle_load_learn_notebooks_cmd(ctx).await;
}

async fn handle_dispatch_learn_home_action_cmd(
    ctx: &RuntimeCtx,
    action: crate::learn::LearnHomeAction,
) {
    let now = unix_timestamp_secs();
    match action {
        crate::learn::LearnHomeAction::OpenNotebook { plan_id } => {
            if let Ok((notebooks, total_due_flashcards)) = load_learn_notebook_snapshots(ctx).await
                && let Some(nb) = notebooks
                    .iter()
                    .find(|n| n.summary.plan_id == plan_id)
                    .cloned()
            {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::LearnNotebooksLoaded {
                        notebooks,
                        total_due_flashcards,
                    },
                )
                .await;
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::LearnNotebookOpened {
                        notebook: Box::new(nb.clone()),
                    },
                )
                .await;
                ctx.learn_store
                    .set_active_plan_id(Some(nb.summary.plan_id.clone()));
                ctx.learn_store.set_scope(nb.scope.clone());
                emit_learn_notebook_conversation(ctx, &nb).await;
            }
        }
        crate::learn::LearnHomeAction::StartDailyReview => {
            if let Ok((notebooks, total_due_flashcards)) = load_learn_notebook_snapshots(ctx).await
            {
                let target = notebooks
                    .iter()
                    .find(|n| n.summary.due_flashcards > 0)
                    .or_else(|| notebooks.first())
                    .cloned();
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::LearnNotebooksLoaded {
                        notebooks,
                        total_due_flashcards,
                    },
                )
                .await;
                if let Some(nb) = target {
                    emit_ignoring_closed(
                        ctx,
                        ControlEvent::LearnNotebookOpened {
                            notebook: Box::new(nb.clone()),
                        },
                    )
                    .await;
                    emit_learn_notebook_conversation(ctx, &nb).await;
                }
            }
        }
        crate::learn::LearnHomeAction::CreateSourceNotebook {
            topic,
            project_id,
            source_paths,
        } => {
            create_learn_notebook_cmd(ctx, topic, project_id, source_paths, now).await;
        }
        crate::learn::LearnHomeAction::CreateProjectPath { topic, project_id }
        | crate::learn::LearnHomeAction::LearnFromWorkspace {
            topic, project_id, ..
        } => {
            create_learn_notebook_cmd(ctx, topic, project_id, Vec::new(), now).await;
        }
    }
}

async fn create_learn_notebook_cmd(
    ctx: &RuntimeCtx,
    topic: String,
    project_id: Option<ProjectId>,
    source_paths: Vec<PathBuf>,
    now: i64,
) {
    let clean_topic = if topic.trim().is_empty() {
        "New Study Notebook".to_owned()
    } else {
        topic.trim().to_owned()
    };
    let plan_id = PlanId::new(format!("learn-{}", ulid::Ulid::new()));
    let mut sources = Vec::new();
    if !source_paths.is_empty() {
        let computed = tokio::task::spawn_blocking(move || {
            const MAX_HASH_BYTES: usize = 32 * 1024 * 1024;
            let mut items = Vec::with_capacity(source_paths.len());
            for path in source_paths {
                let label = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("source")
                    .to_owned();
                let hash = match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() <= MAX_HASH_BYTES as u64 => match std::fs::read(&path) {
                        Ok(bytes) => crate::learn::source_digest_hex(&path, &bytes),
                        Err(_) => crate::learn::source_digest_hex(&path, &[]),
                    },
                    _ => crate::learn::source_digest_hex(&path, &[]),
                };
                items.push((path, label, hash));
            }
            items
        })
        .await
        .unwrap_or_default();
        for (idx, (path, label, content_hash)) in computed.into_iter().take(12).enumerate() {
            sources.push(crate::learn::SourceRef {
                id: format!("src-{:02}", idx + 1),
                path,
                content_hash,
                label,
            });
        }
    } else if let Some(ref pid) = project_id
        && let Ok(files) = ctx.deps.projects.list_project_files(pid).await
    {
        for (idx, f) in files.into_iter().take(12).enumerate() {
            sources.push(crate::learn::SourceRef {
                id: format!("src-{:02}", idx + 1),
                path: PathBuf::from(f.rel_path),
                content_hash: f.sha256,
                label: f.filename,
            });
        }
    }
    let scope = crate::learn::SourceScope::new(plan_id.clone(), true, sources);
    let mut pack = crate::learn::generate_study_pack(&clean_topic, &scope, now);
    pack.plan.id = plan_id.clone();
    pack.plan.project_id = project_id.clone();
    let learn_conv = ConversationRecord {
        id: ConversationId::new_ulid(),
        title: clean_topic.clone(),
        project_id: project_id.clone(),
        provider_id: None,
        model_id: None,
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: now,
        updated_at: now,
    };
    if ctx
        .deps
        .conversations
        .create_conversation(learn_conv.clone())
        .await
        .is_ok()
    {
        pack.plan.session_id = Some(learn_conv.id.clone());
        ctx.harness_overrides
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(learn_conv.id, crate::harness::HarnessId::Learn);
    }
    let summary = crate::learn::derive_notebook_summary(
        &scope,
        &pack,
        pack.plan.session_id.clone(),
        project_id,
        now,
    );
    let _ = ctx.deps.plans.upsert_plan(pack.plan.clone()).await;
    let _ = ctx.deps.learn.save_source_scope(scope.clone()).await;
    let _ = ctx
        .deps
        .learn
        .upsert_learn_progress(pack.node_meta.clone())
        .await;
    let _ = ctx
        .deps
        .learn
        .upsert_learn_flashcards(pack.flashcards.clone())
        .await;
    let snapshot = crate::learn::LearnNotebookSnapshot {
        summary,
        scope,
        pack,
        audio_overview: None,
    };
    handle_load_learn_notebooks_cmd(ctx).await;
    ctx.learn_store
        .set_active_plan_id(Some(snapshot.summary.plan_id.clone()));
    ctx.learn_store.set_scope(snapshot.scope.clone());
    emit_ignoring_closed(
        ctx,
        ControlEvent::LearnNotebookOpened {
            notebook: Box::new(snapshot.clone()),
        },
    )
    .await;
    emit_learn_notebook_conversation(ctx, &snapshot).await;
}

async fn emit_learn_notebook_conversation(
    ctx: &RuntimeCtx,
    notebook: &crate::learn::LearnNotebookSnapshot,
) {
    let Some(conv_id) = notebook.summary.conversation_id.as_ref().or(notebook
        .pack
        .plan
        .session_id
        .as_ref())
    else {
        return;
    };
    ctx.harness_overrides
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(conv_id.clone(), crate::harness::HarnessId::Learn);
    if let Ok(Some(conversation)) = ctx.deps.conversations.get_conversation(conv_id).await {
        let messages = ctx
            .deps
            .conversations
            .list_all_messages(conv_id)
            .await
            .unwrap_or_default();
        emit_ignoring_closed(
            ctx,
            ControlEvent::ConversationLoaded {
                conversation,
                messages,
            },
        )
        .await;
    }
}

fn notify_model_loading(ctx: &RuntimeCtx, provider_id: &ProviderId, model_id: &ModelId) {
    let event = ControlEvent::ModelLoadStateChanged {
        provider_id: provider_id.clone(),
        model_id: Some(model_id.clone()),
        state: ModelLoadState::Loading,
    };
    match ctx.control_tx.try_send(event) {
        Ok(()) => ctx.repaint.request_repaint(),
        Err(tokio::sync::mpsc::error::TrySendError::Full(ev)) => {
            let tx = ctx.control_tx.clone();
            let repaint = Arc::clone(&ctx.repaint);
            tokio::spawn(async move {
                let _ = emit_control_event(&tx, repaint.as_ref(), ev).await;
            });
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {}
    }
}

type InitialStatePayload = (
    AppSettings,
    Vec<ConversationSummary>,
    Vec<ProviderConfig>,
    Vec<(ProviderId, String)>,
);

async fn load_initial_state(
    ctx: &RuntimeCtx,
    registry_hydrated: &mut bool,
) -> Result<InitialStatePayload, CoreError> {
    let settings = ctx.settings_service.load().await?;
    let conversations = ctx.deps.conversations.list_conversations().await?;
    let providers = ctx.deps.providers.list_providers().await?;

    let startup_issues = if !*registry_hydrated {
        *registry_hydrated = true;
        hydrate_registry_from_configs(ctx, &providers).await
    } else {
        Vec::new()
    };

    Ok((settings, conversations, providers, startup_issues))
}

async fn ensure_registry_hydrated(ctx: &RuntimeCtx, registry_hydrated: &mut bool) {
    if *registry_hydrated {
        return;
    }

    match ctx.deps.providers.list_providers().await {
        Ok(providers) => {
            let _ = hydrate_registry_from_configs(ctx, &providers).await;
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to list providers during registry hydration");
        }
    }
    *registry_hydrated = true;
}

async fn hydrate_registry_from_configs(
    ctx: &RuntimeCtx,
    configs: &[ProviderConfig],
) -> Vec<(ProviderId, String)> {
    let mut built = Vec::new();
    let mut issues = Vec::new();

    for cfg in configs {
        if !cfg.enabled {
            continue;
        }

        let secret = match cfg.api_key_ref.as_ref() {
            Some(secret_ref @ SecretRef::Keyring(key)) => {
                match ctx.deps.secrets.resolve(&cfg.id, secret_ref).await {
                    Ok(Some(secret)) => Some(secret),
                    Ok(None) => {
                        issues.push((
                            cfg.id.clone(),
                            format!(
                                "Keyring secret 'keyring:{key}' was not found. Re-enter the API key or switch to env:VAR_NAME / Session Only."
                            ),
                        ));
                        continue;
                    }
                    Err(err) => {
                        tracing::warn!(
                            provider_id = %cfg.id,
                            error = %err,
                            "failed to resolve keyring secret during startup hydration"
                        );
                        issues.push((
                            cfg.id.clone(),
                            format!(
                                "OS keyring unavailable for 'keyring:{key}': {err}. Use env:VAR_NAME or Session Only (Memory) instead."
                            ),
                        ));
                        continue;
                    }
                }
            }
            Some(secret_ref @ SecretRef::EnvVar(var)) => {
                match ctx.deps.secrets.resolve(&cfg.id, secret_ref).await {
                    Ok(Some(secret)) => Some(secret),
                    Ok(None) => {
                        issues.push((
                            cfg.id.clone(),
                            format!(
                                "Environment variable '{var}' is not set or empty. Export {var} and refresh."
                            ),
                        ));
                        continue;
                    }
                    Err(err) => {
                        issues.push((cfg.id.clone(), err.to_string()));
                        continue;
                    }
                }
            }
            Some(secret_ref @ SecretRef::SessionOnly) => {
                match ctx.deps.secrets.resolve(&cfg.id, secret_ref).await {
                    Ok(Some(secret)) => Some(secret),
                    Ok(None) => {
                        issues.push((
                            cfg.id.clone(),
                            "Session-only API key is not loaded for this session. Re-enter the API key or switch to OS Keyring / env:VAR_NAME."
                                .to_owned(),
                        ));
                        continue;
                    }
                    Err(err) => {
                        issues.push((cfg.id.clone(), err.to_string()));
                        continue;
                    }
                }
            }
            None => None,
        };

        match ctx.deps.provider_factory.build(cfg, secret) {
            Ok(provider) => built.push(provider),
            Err(ProviderError::Unsupported { capability }) => {
                tracing::debug!(
                    provider_id = %cfg.id,
                    capability,
                    "skipping provider build for unsupported factory capability"
                );
            }
            Err(err) => {
                tracing::warn!(
                    provider_id = %cfg.id,
                    error = %err,
                    "failed to build provider during startup hydration"
                );
                issues.push((cfg.id.clone(), err.to_string()));
            }
        }
    }

    let mut registry = ctx.registry.write().await;
    for provider in built {
        registry.register(provider);
    }

    {
        let mut guard = ctx
            .hydration_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.clear();
        for (pid, reason) in &issues {
            guard.insert(pid.clone(), reason.clone());
        }
    }

    issues
}

async fn handle_save_provider(
    ctx: &RuntimeCtx,
    mut config: ProviderConfig,
    secret_update: ProviderSecretUpdate,
    tasks: &mut JoinSet<()>,
) {
    config.display_name = config.display_name.trim().to_owned();
    config.base_url = config.base_url.trim().to_owned();
    config.api_prefix = config.api_prefix.trim().to_owned();

    if config.display_name.is_empty() || config.base_url.is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "provider display_name and base_url must not be empty".to_owned(),
            ),
        )
        .await;
        return;
    }

    if config.id.as_str().trim().is_empty() {
        config.id = ProviderId::new_ulid();
    }

    // Deduplicate and trim custom models preserving order.
    let mut cleaned_models = Vec::new();
    for raw in config.custom_models {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && !cleaned_models
                .iter()
                .any(|existing: &String| existing == trimmed)
        {
            cleaned_models.push(trimmed.to_owned());
        }
    }
    config.custom_models = cleaned_models;

    // Validate custom headers: reject empty keys and credential-bearing headers (zero-disk rule).
    let mut cleaned_headers = std::collections::BTreeMap::new();
    for (raw_key, raw_val) in config.custom_headers {
        let key = raw_key.trim().to_owned();
        if key.is_empty() {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner("custom header name must not be empty".to_owned()),
            )
            .await;
            return;
        }
        if is_sensitive_custom_header(&key) {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!(
                    "Custom header '{key}' carries credentials and cannot be persisted in plaintext. Configure credentials using the zero-disk API Key field instead."
                )),
            )
            .await;
            return;
        }
        cleaned_headers.insert(key, raw_val.trim().to_owned());
    }
    config.custom_headers = cleaned_headers;

    // Refuse disabling a provider with an active chat stream.
    if !config.enabled
        && !active_models_for_provider(&ctx.active_streams, &config.id, None).is_empty()
    {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Stop active generation on this provider before disabling it.".to_owned(),
            ),
        )
        .await;
        return;
    }

    let existing_config = ctx
        .deps
        .providers
        .list_providers()
        .await
        .ok()
        .and_then(|list| list.into_iter().find(|p| p.id == config.id));
    let previous_keyring_key = existing_config.as_ref().and_then(|p| match &p.api_key_ref {
        Some(SecretRef::Keyring(key)) => Some(key.clone()),
        _ => None,
    });

    // Resolve prospective secret ref and credential value BEFORE mutating secrets or SQLite.
    let mut env_unset_error: Option<String> = None;
    let (prospective_ref, prospective_secret) = match &secret_update {
        ProviderSecretUpdate::Unchanged => {
            let current_ref = config.api_key_ref.clone();
            let resolved = match current_ref.as_ref() {
                Some(secret_ref @ SecretRef::Keyring(key)) => {
                    match ctx.deps.secrets.resolve(&config.id, secret_ref).await {
                        Ok(Some(secret)) => Some(secret),
                        Ok(None) if config.enabled => {
                            emit_ignoring_closed(
                                ctx,
                                ControlEvent::ErrorBanner(format!(
                                    "Keyring secret 'keyring:{key}' was not found. Re-enter the API key or switch to env:VAR_NAME / Session Only."
                                )),
                            )
                            .await;
                            return;
                        }
                        Ok(None) => None,
                        Err(err) if config.enabled => {
                            emit_ignoring_closed(
                                ctx,
                                ControlEvent::ErrorBanner(format!(
                                    "OS keyring unavailable ({err}). Switch to env:VAR_NAME or Session Only (Memory) instead."
                                )),
                            )
                            .await;
                            return;
                        }
                        Err(_) => None,
                    }
                }
                Some(secret_ref @ SecretRef::EnvVar(var)) => {
                    match ctx.deps.secrets.resolve(&config.id, secret_ref).await {
                        Ok(Some(secret)) => Some(secret),
                        Ok(None) => {
                            if config.enabled {
                                env_unset_error = Some(format!(
                                    "Environment variable '{var}' is not set or empty. Export {var} and refresh."
                                ));
                            }
                            None
                        }
                        Err(err) => {
                            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string()))
                                .await;
                            return;
                        }
                    }
                }
                Some(secret_ref @ SecretRef::SessionOnly) => {
                    match ctx.deps.secrets.resolve(&config.id, secret_ref).await {
                        Ok(Some(secret)) => Some(secret),
                        Ok(None) if config.enabled => {
                            emit_ignoring_closed(
                                ctx,
                                ControlEvent::ErrorBanner(
                                    "Session-only API key is not loaded for this session. Enter the API key again or switch to OS Keyring / env:VAR_NAME."
                                        .to_owned(),
                                ),
                            )
                            .await;
                            return;
                        }
                        Ok(None) => None,
                        Err(err) => {
                            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string()))
                                .await;
                            return;
                        }
                    }
                }
                None => None,
            };
            (current_ref, resolved)
        }
        ProviderSecretUpdate::StoreKeyring { key, secret } => {
            if let Err(err) = SecretRef::parse(&format!("keyring:{key}")) {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
            if secret.trim().is_empty() {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(
                        "API key cannot be empty when storing in OS keyring.".to_owned(),
                    ),
                )
                .await;
                return;
            }
            (Some(SecretRef::Keyring(key.clone())), Some(secret.clone()))
        }
        ProviderSecretUpdate::SetEnvVar(var) => {
            let parsed = match SecretRef::parse(&format!("env:{var}")) {
                Ok(parsed) => parsed,
                Err(err) => {
                    emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                    return;
                }
            };
            let resolved = match ctx.deps.secrets.resolve(&config.id, &parsed).await {
                Ok(Some(secret)) => Some(secret),
                Ok(None) => {
                    if config.enabled {
                        env_unset_error = Some(format!(
                            "Environment variable '{var}' is not set or empty. Export {var} and refresh."
                        ));
                    }
                    None
                }
                Err(err) => {
                    emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                    return;
                }
            };
            (Some(parsed), resolved)
        }
        ProviderSecretUpdate::SetSessionOnly(secret) => {
            if secret.trim().is_empty() {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(
                        "API key cannot be empty for Session Only mode.".to_owned(),
                    ),
                )
                .await;
                return;
            }
            (Some(SecretRef::SessionOnly), Some(secret.clone()))
        }
        ProviderSecretUpdate::Clear => (None, None),
    };

    config.api_key_ref = prospective_ref;

    // Pre-validate URL, headers, and HTTPS transport security BEFORE mutating secrets or SQLite.
    let built_provider = if config.enabled {
        match ctx.deps.provider_factory.build(&config, prospective_secret) {
            Ok(provider) => {
                if env_unset_error.is_some() {
                    None
                } else {
                    Some(provider)
                }
            }
            Err(ProviderError::Unsupported { .. }) => None,
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        }
    } else {
        None
    };

    // Commit zero-disk secret mutations only after validation and transport security pass.
    match secret_update {
        ProviderSecretUpdate::Unchanged => {}
        ProviderSecretUpdate::StoreKeyring { key, secret } => {
            if let Err(err) = ctx.deps.secrets.store_keyring(&key, &secret).await {
                let message = match err {
                    StorageError::KeyringUnavailable(detail) => format!(
                        "OS keyring unavailable ({detail}). Use an environment variable (env:VAR_NAME) or Session Only (Memory) instead — API keys are never written to disk."
                    ),
                    other => other.to_string(),
                };
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(message)).await;
                return;
            }
            if let Some(old_key) = previous_keyring_key.as_deref()
                && old_key != key
            {
                let _ = ctx.deps.secrets.delete_keyring(old_key).await;
            }
            let _ = ctx.deps.secrets.clear_session_secret(&config.id).await;
        }
        ProviderSecretUpdate::SetEnvVar(_) => {
            if let Some(old_key) = previous_keyring_key.as_deref() {
                let _ = ctx.deps.secrets.delete_keyring(old_key).await;
            }
            let _ = ctx.deps.secrets.clear_session_secret(&config.id).await;
        }
        ProviderSecretUpdate::SetSessionOnly(secret) => {
            if let Err(err) = ctx
                .deps
                .secrets
                .set_session_secret(&config.id, secret)
                .await
            {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
            if let Some(old_key) = previous_keyring_key.as_deref() {
                let _ = ctx.deps.secrets.delete_keyring(old_key).await;
            }
        }
        ProviderSecretUpdate::Clear => {
            if let Some(old_key) = previous_keyring_key.as_deref() {
                let _ = ctx.deps.secrets.delete_keyring(old_key).await;
            }
            let _ = ctx.deps.secrets.clear_session_secret(&config.id).await;
        }
    }

    let now = unix_timestamp_secs();
    config.created_at = existing_config.as_ref().map_or(
        if config.created_at > 0 {
            config.created_at
        } else {
            now
        },
        |p| p.created_at,
    );
    if config.updated_at <= 0 {
        config.updated_at = now;
    }

    if let Err(err) = ctx.deps.providers.upsert_provider(config.clone()).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    {
        let mut registry = ctx.registry.write().await;
        if let Some(provider) = built_provider.as_ref() {
            registry.register(Arc::clone(provider));
        } else {
            registry.remove(&config.id);
        }
    }

    {
        let mut guard = ctx
            .hydration_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(ref reason) = env_unset_error {
            guard.insert(config.id.clone(), reason.clone());
        } else {
            guard.remove(&config.id);
        }
    }

    emit_ignoring_closed(ctx, ControlEvent::ProviderConfigSaved(config.clone())).await;

    if let Some(reason) = env_unset_error {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ProviderHealthUpdated {
                provider_id: config.id,
                status: Err(reason),
                unreachable_hint: None,
            },
        )
        .await;
    } else if let Some(provider) = built_provider {
        let task_ctx = ctx.clone();
        let provider_id = config.id;
        let is_lemonade = config.kind == ProviderKind::Lemonade;
        tasks.spawn(async move {
            let healthy = run_probe_provider(
                task_ctx.clone(),
                provider_id.clone(),
                Some(Arc::clone(&provider)),
            )
            .await;
            if healthy {
                let filter = if is_lemonade {
                    ModelListFilter::AllCatalog
                } else {
                    ModelListFilter::InstalledOnly
                };
                run_refresh_models(task_ctx, provider_id, Some(provider), filter).await;
            }
        });
    }
}

async fn handle_delete_provider(ctx: &RuntimeCtx, provider_id: ProviderId) {
    if provider_id.as_str() == BUILTIN_LEMONADE_PROVIDER_ID {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "The built-in local Lemonade provider cannot be deleted; disable it instead."
                    .to_owned(),
            ),
        )
        .await;
        return;
    }

    if !active_models_for_provider(&ctx.active_streams, &provider_id, None).is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Stop active generation on this provider before deleting it.".to_owned(),
            ),
        )
        .await;
        return;
    }

    let existing = ctx
        .deps
        .providers
        .list_providers()
        .await
        .ok()
        .and_then(|list| list.into_iter().find(|p| p.id == provider_id));

    if let Some(SecretRef::Keyring(key)) = existing.as_ref().and_then(|p| p.api_key_ref.as_ref()) {
        let _ = ctx.deps.secrets.delete_keyring(key).await;
    }
    let _ = ctx.deps.secrets.clear_session_secret(&provider_id).await;

    {
        let mut registry = ctx.registry.write().await;
        registry.remove(&provider_id);
    }
    {
        let mut cache = ctx
            .model_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.retain(|(pid, _), _| pid != &provider_id);
    }
    {
        ctx.hydration_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&provider_id);
    }

    if let Err(err) = ctx.deps.providers.delete_provider(&provider_id).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_ignoring_closed(ctx, ControlEvent::ProviderDeleted { provider_id }).await;
}

async fn run_probe_provider(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
) -> bool {
    let Some(provider) = provider else {
        let message = ctx
            .hydration_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&provider_id)
            .cloned()
            .unwrap_or_else(|| "provider is not configured or is disabled".to_owned());
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ProviderHealthUpdated {
                provider_id,
                status: Err(message),
                unreachable_hint: None,
            },
        )
        .await;
        return false;
    };

    let cancel = ctx.shutdown_token.child_token();
    let res = provider.health_check(cancel).await;
    if matches!(res, Err(ProviderError::Cancelled)) && ctx.shutdown_token.is_cancelled() {
        return false;
    }

    let ok = res.is_ok();
    let unreachable_hint = match &res {
        Err(ProviderError::Unreachable { endpoint, .. }) => {
            Some(unreachable_guidance(provider.kind(), endpoint))
        }
        _ => None,
    };

    emit_ignoring_closed(
        &ctx,
        ControlEvent::ProviderHealthUpdated {
            provider_id,
            status: res.map_err(|err| err.to_string()),
            unreachable_hint,
        },
    )
    .await;
    ok
}

fn unreachable_guidance(kind: ProviderKind, endpoint: &str) -> String {
    match kind {
        ProviderKind::Lemonade => format!(
            "Unable to reach Lemonade Server at {endpoint}. Start local `lemond` / `lemonade-server serve` or verify the Base URL and API prefix."
        ),
        ProviderKind::OpenAiCompatible => format!(
            "Unable to reach OpenAI-compatible endpoint at {endpoint}. Verify the Base URL, network connectivity, and TLS/firewall settings."
        ),
    }
}

async fn run_refresh_models(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    filter: ModelListFilter,
) {
    let Some(provider) = provider else {
        let has_hydration_err = ctx
            .hydration_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&provider_id);
        if !has_hydration_err {
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ErrorBanner(format!(
                    "provider '{provider_id}' is not configured or is disabled"
                )),
            )
            .await;
        }
        return;
    };

    let cancel = ctx.shutdown_token.child_token();
    match provider.list_models(filter, cancel).await {
        Ok(models) => {
            {
                let mut cache = ctx
                    .model_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for model in &models {
                    cache.insert((provider_id.clone(), model.id.clone()), model.clone());
                }
            }
            let mut hydrated_models = Vec::with_capacity(models.len());
            for mut model in models {
                if let Ok(Some(user_settings)) = ctx
                    .deps
                    .model_settings
                    .get_model_settings(&provider_id, &model.id)
                    .await
                {
                    model.capabilities = resolve_model_capabilities(
                        model.capabilities,
                        Some(&user_settings.capability_overrides),
                        user_settings.context_length_override,
                    );
                }
                hydrated_models.push(model);
            }
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelsListed {
                    provider_id,
                    models: hydrated_models,
                },
            )
            .await;
        }
        Err(ProviderError::Cancelled) if ctx.shutdown_token.is_cancelled() => {}
        Err(err) => {
            emit_ignoring_closed(&ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn run_load_model(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    model_id: ModelId,
    options: LoadOptions,
) {
    emit_ignoring_closed(
        &ctx,
        ControlEvent::ModelLoadStateChanged {
            provider_id: provider_id.clone(),
            model_id: Some(model_id.clone()),
            state: ModelLoadState::Loading,
        },
    )
    .await;

    let Some(provider) = provider else {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelLoadStateChanged {
                provider_id,
                model_id: Some(model_id),
                state: ModelLoadState::Failed(
                    "provider is not configured or is disabled".to_owned(),
                ),
            },
        )
        .await;
        return;
    };

    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let active_other_models = active_models_for_provider(&ctx.active_streams, &provider_id, None);
    let cancel = ctx.shutdown_token.child_token();
    let effective_options =
        resolve_effective_load_options(&ctx, &provider_id, &provider, &model_id, options).await;

    let result = ctx
        .model_service
        .load_model(
            &provider,
            &model_id,
            effective_options,
            settings.model_load_policy,
            settings.auto_unload_on_switch,
            &active_other_models,
            cancel,
        )
        .await;

    if ctx.shutdown_token.is_cancelled()
        && matches!(
            result,
            Err(ModelSwitchError::Provider(ProviderError::Cancelled))
        )
    {
        return;
    }

    emit_model_switch_events(&ctx, &provider_id, &model_id, result).await;
}

async fn run_unload_model(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    model_id: Option<ModelId>,
) {
    emit_ignoring_closed(
        &ctx,
        ControlEvent::ModelLoadStateChanged {
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            state: ModelLoadState::Unloading,
        },
    )
    .await;

    let Some(provider) = provider else {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelLoadStateChanged {
                provider_id,
                model_id,
                state: ModelLoadState::Failed(
                    "provider is not configured or is disabled".to_owned(),
                ),
            },
        )
        .await;
        return;
    };

    let active_models = active_models_for_provider(&ctx.active_streams, &provider_id, None);
    let cancel = ctx.shutdown_token.child_token();

    match ctx
        .model_service
        .unload_model(&provider, model_id.as_ref(), &active_models, cancel)
        .await
    {
        Ok(()) => {
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id,
                    model_id,
                    state: ModelLoadState::Unloaded,
                },
            )
            .await;
        }
        Err(ModelSwitchError::Provider(ProviderError::Cancelled))
            if ctx.shutdown_token.is_cancelled() => {}
        Err(err) => {
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id,
                    model_id,
                    state: ModelLoadState::Failed(err.to_string()),
                },
            )
            .await;
        }
    }
}

async fn run_reload_model(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    model_id: ModelId,
    options: LoadOptions,
) {
    emit_ignoring_closed(
        &ctx,
        ControlEvent::ModelLoadStateChanged {
            provider_id: provider_id.clone(),
            model_id: Some(model_id.clone()),
            state: ModelLoadState::Loading,
        },
    )
    .await;

    let Some(provider) = provider else {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelLoadStateChanged {
                provider_id,
                model_id: Some(model_id),
                state: ModelLoadState::Failed(
                    "provider is not configured or is disabled".to_owned(),
                ),
            },
        )
        .await;
        return;
    };

    let active_models = active_models_for_provider(&ctx.active_streams, &provider_id, None);
    let cancel = ctx.shutdown_token.child_token();

    let result = ctx
        .model_service
        .reload_model(&provider, &model_id, options, &active_models, cancel)
        .await;

    if ctx.shutdown_token.is_cancelled()
        && matches!(
            result,
            Err(ModelSwitchError::Provider(ProviderError::Cancelled))
        )
    {
        return;
    }

    emit_model_switch_events(&ctx, &provider_id, &model_id, result).await;
}

enum StreamTermination {
    Completed,
    Stopped,
    Failed(String),
}

enum PersistedStreamOutcome {
    Completed,
    Stopped,
    Failed { code: &'static str, message: String },
}

fn is_conversation_streaming(ctx: &RuntimeCtx, conversation_id: &ConversationId) -> bool {
    ctx.active_streams
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(conversation_id)
}

fn try_register_active_stream(
    ctx: &RuntimeCtx,
    conversation_id: &ConversationId,
    provider_id: &ProviderId,
    model_id: &ModelId,
) -> Option<CancellationToken> {
    let cancel = ctx.shutdown_token.child_token();
    let mut guard = ctx
        .active_streams
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if guard.contains_key(conversation_id) {
        return None;
    }
    guard.insert(
        conversation_id.clone(),
        ActiveStreamEntry {
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            cancel: cancel.clone(),
            live_snapshot: Arc::new(StdMutex::new(None)),
        },
    );
    Some(cancel)
}

fn live_snapshot_handle(
    ctx: &RuntimeCtx,
    conversation_id: &ConversationId,
) -> Option<Arc<StdMutex<Option<LiveStreamSnapshot>>>> {
    ctx.active_streams
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(conversation_id)
        .map(|entry| Arc::clone(&entry.live_snapshot))
}

fn overlay_live_stream_snapshot(
    ctx: &RuntimeCtx,
    conversation_id: &ConversationId,
    messages: &mut [Message],
) {
    let snapshot = {
        let streams = ctx
            .active_streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        streams.get(conversation_id).and_then(|entry| {
            entry
                .live_snapshot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
    };

    if let Some(snap) = snapshot
        && let Some(msg) = messages.iter_mut().find(|m| m.id == snap.message_id)
    {
        if snap.content.len() >= msg.content.len() {
            msg.content = snap.content;
        }
        if !snap.reasoning.is_empty()
            && msg
                .reasoning
                .as_ref()
                .is_none_or(|existing| snap.reasoning.len() >= existing.len())
        {
            msg.reasoning = Some(snap.reasoning);
        }
    }
}

async fn emit_conversations_list(ctx: &RuntimeCtx) {
    match ctx.deps.conversations.list_conversations().await {
        Ok(list) => emit_ignoring_closed(ctx, ControlEvent::ConversationsUpdated(list)).await,
        Err(err) => {
            tracing::warn!(error = %err, "failed to refresh conversation summaries");
        }
    }
}

async fn resolve_effective_model_context(
    ctx: &RuntimeCtx,
    provider_id: &ProviderId,
    model_id: &ModelId,
) -> (ModelCapabilities, Option<SamplingParams>) {
    let base_caps = ctx
        .model_cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(provider_id.clone(), model_id.clone()))
        .map(|m| m.capabilities)
        .unwrap_or_default();

    let user_settings = match ctx
        .deps
        .model_settings
        .get_model_settings(provider_id, model_id)
        .await
    {
        Ok(settings) => settings,
        Err(err) => {
            tracing::warn!(
                provider_id = %provider_id,
                model_id = %model_id,
                error = %err,
                "failed to load model user settings; using defaults"
            );
            None
        }
    };

    let caps = resolve_model_capabilities(
        base_caps,
        user_settings.as_ref().map(|s| &s.capability_overrides),
        user_settings
            .as_ref()
            .and_then(|s| s.context_length_override),
    );
    let per_model_sampling = user_settings.map(|s| s.sampling_params);
    (caps, per_model_sampling)
}

async fn handle_create_conversation_cmd(
    ctx: &RuntimeCtx,
    provider_id: Option<ProviderId>,
    model_id: Option<ModelId>,
) {
    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let now = unix_timestamp_secs();
    let conv = ConversationRecord {
        id: ConversationId::new_ulid(),
        title: DEFAULT_CONVERSATION_TITLE.to_owned(),
        project_id: None,
        provider_id,
        model_id,
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: settings.default_system_prompt,
        params: SamplingParams::default(),
        archived: false,
        created_at: now,
        updated_at: now,
    };

    if let Err(err) = ctx
        .deps
        .conversations
        .create_conversation(conv.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationLoaded {
            conversation: conv,
            messages: Vec::new(),
        },
    )
    .await;
    emit_conversations_list(ctx).await;
}

async fn handle_load_conversation_cmd(ctx: &RuntimeCtx, conversation_id: ConversationId) {
    let conv = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(conv)) => conv,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("conversation '{conversation_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    match ctx
        .deps
        .conversations
        .list_active_branch(&conversation_id)
        .await
    {
        Ok(mut messages) => {
            overlay_live_stream_snapshot(ctx, &conversation_id, &mut messages);
            let branch_for_siblings = messages.clone();
            emit_ignoring_closed(
                ctx,
                ControlEvent::ConversationLoaded {
                    conversation: conv,
                    messages,
                },
            )
            .await;
            emit_branch_siblings_if_any(ctx, &conversation_id, &branch_for_siblings).await;
            emit_conversation_attachments_if_any(ctx, &conversation_id).await;
            emit_goal_contract_if_any(ctx, &conversation_id).await;
            if let Ok(events) = ctx
                .deps
                .agent_events
                .list_session_agent_events(&conversation_id, MAX_PERSISTED_EVENTS_PER_SESSION)
                .await
                && !events.is_empty()
            {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::AgentActivityLoaded {
                        conversation_id: conversation_id.clone(),
                        events,
                    },
                )
                .await;
            }
            if let Ok(resources) = ctx
                .deps
                .resources
                .list_session_resources(&conversation_id)
                .await
                && !resources.is_empty()
            {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::SessionResourcesLoaded {
                        conversation_id: conversation_id.clone(),
                        resources,
                    },
                )
                .await;
            }
            if let Ok(plan) = ctx
                .deps
                .plans
                .get_active_plan_for_session(&conversation_id)
                .await
            {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ExecutionPlanUpdated {
                        conversation_id: conversation_id.clone(),
                        plan,
                    },
                )
                .await;
            }
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_rename_conversation_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    title: String,
) {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("conversation title must not be empty".to_owned()),
        )
        .await;
        return;
    }

    let mut conv = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(conv)) => conv,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("conversation '{conversation_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    conv.title = trimmed.to_owned();
    conv.updated_at = unix_timestamp_secs().max(conv.updated_at);

    if let Err(err) = ctx
        .deps
        .conversations
        .update_conversation(conv.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_conversations_list(ctx).await;
    if let Ok(mut messages) = ctx
        .deps
        .conversations
        .list_active_branch(&conversation_id)
        .await
    {
        overlay_live_stream_snapshot(ctx, &conversation_id, &mut messages);
        let branch_for_siblings = messages.clone();
        emit_ignoring_closed(
            ctx,
            ControlEvent::ConversationLoaded {
                conversation: conv,
                messages,
            },
        )
        .await;
        emit_branch_siblings_if_any(ctx, &conversation_id, &branch_for_siblings).await;
        emit_conversation_attachments_if_any(ctx, &conversation_id).await;
    }
}

async fn handle_delete_conversation_cmd(ctx: &RuntimeCtx, conversation_id: ConversationId) {
    if is_conversation_streaming(ctx, &conversation_id) {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "stop active generation before deleting this conversation".to_owned(),
            ),
        )
        .await;
        return;
    }

    if let Err(err) = ctx
        .deps
        .conversations
        .delete_conversation(&conversation_id)
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_ignoring_closed(ctx, ControlEvent::ConversationDeleted { conversation_id }).await;
    emit_conversations_list(ctx).await;
}

async fn handle_update_conversation_config_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    provider_id: Option<ProviderId>,
    model_id: Option<ModelId>,
    system_prompt: String,
    params: SamplingParams,
) {
    if let Err(err) = params.validate() {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    let mut conv = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(conv)) => conv,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("conversation '{conversation_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    conv.provider_id = provider_id;
    conv.model_id = model_id;
    conv.system_prompt = system_prompt;
    conv.params = params;
    conv.updated_at = unix_timestamp_secs().max(conv.updated_at);

    if let Err(err) = ctx
        .deps
        .conversations
        .update_conversation(conv.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_conversations_list(ctx).await;
    if let Ok(mut messages) = ctx
        .deps
        .conversations
        .list_active_branch(&conversation_id)
        .await
    {
        overlay_live_stream_snapshot(ctx, &conversation_id, &mut messages);
        let branch_for_siblings = messages.clone();
        emit_ignoring_closed(
            ctx,
            ControlEvent::ConversationLoaded {
                conversation: conv,
                messages,
            },
        )
        .await;
        emit_branch_siblings_if_any(ctx, &conversation_id, &branch_for_siblings).await;
        emit_conversation_attachments_if_any(ctx, &conversation_id).await;
    }
}

async fn handle_delete_message_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    message_id: MessageId,
) {
    if is_conversation_streaming(ctx, &conversation_id) {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "stop active generation before deleting messages in this conversation".to_owned(),
            ),
        )
        .await;
        return;
    }

    if let Err(err) = ctx
        .deps
        .conversations
        .delete_message_subtree(&conversation_id, &message_id)
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    handle_load_conversation_cmd(ctx, conversation_id).await;
    emit_conversations_list(ctx).await;
}

async fn handle_send_message_cmd(
    ctx: &RuntimeCtx,
    conversation_id: Option<ConversationId>,
    provider_id: ProviderId,
    model_id: ModelId,
    content: String,
    tasks: &mut JoinSet<()>,
) {
    handle_send_message_with_images_cmd(
        ctx,
        conversation_id,
        provider_id,
        model_id,
        None,
        None,
        content,
        Vec::new(),
        tasks,
    )
    .await;
}

fn vision_unsupported_message(model_id: &ModelId) -> String {
    format!(
        "model '{model_id}' does not report vision support. Choose a vision-capable model, or set Vision -> Supported in Models -> Options."
    )
}

fn classify_provider_locality(cfg: &ProviderConfig) -> crate::routing::RoutingLocality {
    if cfg.kind == ProviderKind::Lemonade {
        return crate::routing::RoutingLocality::Local;
    }
    let low = cfg.base_url.to_ascii_lowercase();
    if low.contains("://127.0.0.1") || low.contains("://localhost") || low.contains("://[::1]") {
        crate::routing::RoutingLocality::Local
    } else if low.contains("://192.168.")
        || low.contains("://10.")
        || low.contains("://172.16.")
        || low.contains("://172.17.")
        || low.contains("://172.18.")
        || low.contains("://172.19.")
        || low.contains("://172.2")
        || low.contains("://172.30.")
        || low.contains("://172.31.")
    {
        crate::routing::RoutingLocality::LanRemote
    } else {
        crate::routing::RoutingLocality::Cloud
    }
}

async fn resolve_auto_routed_model(
    ctx: &RuntimeCtx,
    settings: &AppSettings,
    fallback_provider: &ProviderId,
    fallback_model: &ModelId,
    prompt: &str,
    has_images: bool,
) -> (ProviderId, ModelId, Option<String>) {
    use crate::routing::{ModelRole, RoutingCandidate, RoutingPolicy, RoutingRequest, route_model};

    let providers = ctx
        .deps
        .providers
        .list_providers()
        .await
        .unwrap_or_default();
    let provider_meta: HashMap<ProviderId, (bool, crate::routing::RoutingLocality)> = providers
        .iter()
        .map(|p| (p.id.clone(), (p.enabled, classify_provider_locality(p))))
        .collect();

    let cached: Vec<ModelInfo> = ctx
        .model_cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .cloned()
        .collect();
    if cached.is_empty() {
        return (fallback_provider.clone(), fallback_model.clone(), None);
    }

    let candidates: Vec<RoutingCandidate> = cached
        .iter()
        .filter(|m| m.downloaded)
        .filter_map(|m| {
            let (enabled, locality) = provider_meta.get(&m.provider_id).copied()?;
            Some(RoutingCandidate::from_model_info(m, locality, enabled))
        })
        .collect();

    let low = prompt.to_ascii_lowercase();
    let role = if has_images {
        ModelRole::Vision
    } else if [
        "rust", "python", "cargo", "bug", "refator", "refactor", "html", "css", "js", "git",
        "código", "codigo", "code", "teste",
    ]
    .iter()
    .any(|k| low.contains(k))
    {
        ModelRole::Coder
    } else if [
        "sql",
        "xlsx",
        "csv",
        "docx",
        "planilha",
        "relatório",
        "relatorio",
    ]
    .iter()
    .any(|k| low.contains(k))
    {
        ModelRole::Tools
    } else {
        ModelRole::Chat
    };

    let req = RoutingRequest {
        role,
        prompt: prompt.to_owned(),
        requires_tools: role == ModelRole::Tools || role == ModelRole::Coder,
        requires_vision: has_images,
        requires_structured_output: false,
        estimated_context_tokens: ((prompt.chars().count() / 4) as u32).saturating_add(1_024),
    };
    let policy = RoutingPolicy {
        strategy: settings.auto_routing_strategy,
        ..RoutingPolicy::default()
    };

    match route_model(&req, &candidates, &policy) {
        Some(decision) => (
            decision.selected_provider_id,
            decision.selected_model_id,
            Some(decision.rationale),
        ),
        None => (fallback_provider.clone(), fallback_model.clone(), None),
    }
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "bin",
    }
}

#[expect(clippy::too_many_arguments)]
async fn handle_send_message_with_images_cmd(
    ctx: &RuntimeCtx,
    conversation_id: Option<ConversationId>,
    provider_id: ProviderId,
    model_id: ModelId,
    assistant_id: Option<AssistantId>,
    project_id: Option<ProjectId>,
    content: String,
    images: Vec<StagedImageInput>,
    tasks: &mut JoinSet<()>,
) {
    let trimmed = content.trim();
    if trimmed.is_empty() && images.is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("message content must not be empty".to_owned()),
        )
        .await;
        return;
    }

    if images.len() > MAX_IMAGES_PER_MESSAGE {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "at most {MAX_IMAGES_PER_MESSAGE} images can be attached to a single message"
            )),
        )
        .await;
        return;
    }

    if let Some(ref cid) = conversation_id
        && is_conversation_streaming(ctx, cid)
    {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "generation already in progress for conversation '{cid}'"
            )),
        )
        .await;
        return;
    }

    // Validate attachments, check vision capability ONLY if any image is attached, and
    // materialize all blobs BEFORE mutating SQLite.
    let mut stored_attachments: Vec<(String, StoredBlob)> = Vec::with_capacity(images.len());
    if !images.is_empty() {
        let mut prepared: Vec<(String, AttachmentKind, &'static str, Vec<u8>)> =
            Vec::with_capacity(images.len());
        let mut has_any_image = false;

        for item in images {
            let (raw_bytes, fallback_name) = match item.source {
                StagedImageSource::Bytes(bytes) => (bytes, None),
                StagedImageSource::FilePath(path) => {
                    let derived = path.file_name().and_then(|n| n.to_str()).map(str::to_owned);
                    match ctx
                        .deps
                        .blobs
                        .read_file_bounded(&path, MAX_IMAGE_ATTACHMENT_BYTES)
                        .await
                    {
                        Ok(bytes) => (bytes, derived),
                        Err(err) => {
                            emit_ignoring_closed(
                                ctx,
                                ControlEvent::ErrorBanner(format!(
                                    "failed to read attachment '{}': {err}",
                                    path.display()
                                )),
                            )
                            .await;
                            return;
                        }
                    }
                }
            };

            let provisional_name = if !item.filename.trim().is_empty() {
                item.filename.trim().to_owned()
            } else if let Some(name) = fallback_name.filter(|s| !s.trim().is_empty()) {
                name
            } else {
                "attachment".to_owned()
            };

            let (kind, mime) = match classify_attachment_bytes(&provisional_name, &raw_bytes) {
                Ok(classified) => classified,
                Err(err) => {
                    emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                    return;
                }
            };
            if kind == AttachmentKind::Image {
                has_any_image = true;
            }
            let filename = if provisional_name == "attachment" {
                format!("attachment.{}", extension_for_mime(mime))
            } else {
                provisional_name
            };
            prepared.push((filename, kind, mime, raw_bytes));
        }

        if has_any_image {
            let (caps, _) = resolve_effective_model_context(ctx, &provider_id, &model_id).await;
            if caps.supports_vision != CapabilitySupport::Supported {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(vision_unsupported_message(&model_id)),
                )
                .await;
                return;
            }
        }

        for (filename, kind, mime, raw_bytes) in prepared {
            if kind == AttachmentKind::Document
                && let Err(err) = ctx
                    .deps
                    .blobs
                    .extract_document_text(mime.to_owned(), raw_bytes.clone())
                    .await
            {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "failed to extract text from '{filename}': {err}"
                    )),
                )
                .await;
                return;
            }

            let stored = match ctx
                .deps
                .blobs
                .store_attachment_bytes(filename.clone(), raw_bytes)
                .await
            {
                Ok(stored) => stored,
                Err(err) => {
                    emit_ignoring_closed(
                        ctx,
                        ControlEvent::ErrorBanner(format!(
                            "failed to store attachment '{filename}': {err}"
                        )),
                    )
                    .await;
                    return;
                }
            };
            stored_attachments.push((filename, stored));
        }
    }

    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let has_image_attachment = stored_attachments
        .iter()
        .any(|(_, b)| is_image_mime(&b.mime_type));
    let (provider_id, model_id, auto_routing_note) = if settings.auto_model_routing {
        resolve_auto_routed_model(
            ctx,
            &settings,
            &provider_id,
            &model_id,
            trimmed,
            has_image_attachment,
        )
        .await
    } else {
        (provider_id, model_id, None)
    };
    if let Some(ref note) = auto_routing_note {
        tracing::info!(
            provider_id = %provider_id,
            model_id = %model_id,
            routing = %note,
            "M12 auto-routing selected model for turn"
        );
    }
    let now = unix_timestamp_secs();
    let title_seed = if !trimmed.is_empty() {
        trimmed.to_owned()
    } else if let Some((first_name, blob)) = stored_attachments.first() {
        if is_image_mime(&blob.mime_type) {
            format!("Image: {first_name}")
        } else {
            format!("File: {first_name}")
        }
    } else {
        DEFAULT_CONVERSATION_TITLE.to_owned()
    };

    let (mut conv, created_new) = match conversation_id {
        None => {
            let bound_assistant_id = if let Some(ref aid) = assistant_id {
                match ctx.deps.assistants.get_assistant(aid).await {
                    Ok(Some(profile)) => Some(profile.id.as_str().to_owned()),
                    _ => None,
                }
            } else {
                None
            };
            let bound_project_id = if let Some(ref pid) = project_id {
                match ctx.deps.projects.get_project(pid).await {
                    Ok(Some(_)) => Some(pid.clone()),
                    _ => None,
                }
            } else {
                None
            };
            let new_conv = ConversationRecord {
                id: ConversationId::new_ulid(),
                title: auto_title_from_prompt(&title_seed),
                project_id: bound_project_id.clone(),
                provider_id: Some(provider_id.clone()),
                model_id: Some(model_id.clone()),
                assistant_id: bound_assistant_id,
                active_leaf_message_id: None,
                system_prompt: if bound_project_id.is_some() {
                    String::new()
                } else {
                    settings.default_system_prompt.clone()
                },
                params: SamplingParams::default(),
                archived: false,
                created_at: now,
                updated_at: now,
            };
            if let Err(err) = ctx
                .deps
                .conversations
                .create_conversation(new_conv.clone())
                .await
            {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
            if ctx.pending_new_chat_plan_mode.swap(false, Ordering::SeqCst) {
                handle_set_goal_plan_mode_cmd(ctx, new_conv.id.clone(), true).await;
            }
            (new_conv, true)
        }
        Some(cid) => match ctx.deps.conversations.get_conversation(&cid).await {
            Ok(Some(mut existing)) => {
                let mut changed = false;
                if existing.title == DEFAULT_CONVERSATION_TITLE
                    && existing.active_leaf_message_id.is_none()
                {
                    existing.title = auto_title_from_prompt(&title_seed);
                    changed = true;
                }
                if existing.provider_id.as_ref() != Some(&provider_id)
                    || existing.model_id.as_ref() != Some(&model_id)
                {
                    existing.provider_id = Some(provider_id.clone());
                    existing.model_id = Some(model_id.clone());
                    changed = true;
                }
                if changed {
                    existing.updated_at = now.max(existing.updated_at);
                    if let Err(err) = ctx
                        .deps
                        .conversations
                        .update_conversation(existing.clone())
                        .await
                    {
                        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                        return;
                    }
                }
                (existing, false)
            }
            Ok(None) => {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!("conversation '{cid}' not found")),
                )
                .await;
                return;
            }
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        },
    };

    let Some(cancel) = try_register_active_stream(ctx, &conv.id, &provider_id, &model_id) else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "generation already in progress for conversation '{}'",
                conv.id
            )),
        )
        .await;
        return;
    };

    let user_msg = Message {
        id: MessageId::new_ulid(),
        conversation_id: conv.id.clone(),
        parent_id: conv.active_leaf_message_id.clone(),
        role: MessageRole::User,
        content: trimmed.to_owned(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: now,
        completed_at: Some(now),
    };

    if let Err(err) = ctx
        .deps
        .conversations
        .append_message(user_msg.clone())
        .await
    {
        ctx.active_streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&conv.id);
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    conv.active_leaf_message_id = Some(user_msg.id.clone());

    // Task 59317 Phase 1: deterministic utterance classifier (no LLM call; semantic extraction
    // stays off until Phase 3). Persisted chats only: Temporary Chat uses ephemeral handler.
    maybe_capture_explicit_utterances(
        ctx,
        settings.memory_capture_policy,
        &settings.memory_settings,
        conv.project_id.clone(),
        &conv.id,
        &user_msg.id,
        trimmed,
    )
    .await;

    // Task 59317 Phase 2: non-blocking lifecycle observation capture (sanitized, zero LLM calls).
    {
        let analyses = crate::memory::classify_memory_utterance(trimmed);
        let has_correction = analyses
            .iter()
            .any(|a| a.class == crate::memory::UtteranceClass::Correction);
        spawn_lifecycle_observation(
            ctx,
            settings.memory_capture_policy,
            &settings.memory_settings,
            if has_correction {
                crate::memory::ObservationEventType::UserCorrectionDetected
            } else {
                crate::memory::ObservationEventType::UserMessageReceived
            },
            conv.project_id.clone(),
            Some(conv.id.clone()),
            format!("conv:{}:msg:{}", conv.id, user_msg.id),
            trimmed.to_owned(),
            serde_json::json!({ "role": "user" }).to_string(),
        );
    }

    if !stored_attachments.is_empty() {
        let attachment_rows: Vec<ImageAttachment> = stored_attachments
            .into_iter()
            .map(|(filename, blob)| ImageAttachment {
                id: AttachmentId::new_ulid(),
                message_id: user_msg.id.clone(),
                filename,
                mime_type: blob.mime_type,
                size_bytes: blob.size_bytes,
                sha256: blob.sha256,
                rel_path: blob.rel_path,
                created_at: now,
            })
            .collect();
        if let Err(err) = ctx
            .deps
            .conversations
            .attach_images(attachment_rows.clone())
            .await
        {
            ctx.active_streams
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&conv.id);
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
        let mut resource_links = Vec::with_capacity(attachment_rows.len());
        for (idx, att) in attachment_rows.iter().enumerate() {
            let res_type = if is_image_mime(&att.mime_type) {
                ResourceType::Image
            } else {
                ResourceType::Attachment
            };
            let res = Resource {
                id: ResourceId::new(att.id.as_str()),
                project_id: conv.project_id.clone(),
                session_id: Some(conv.id.clone()),
                name: att.filename.clone(),
                rel_path: None,
                storage_key: Some(att.rel_path.clone()),
                mime_type: Some(att.mime_type.clone()),
                size_bytes: Some(att.size_bytes),
                resource_type: res_type,
                origin: ResourceOrigin::UserProvided,
                lifecycle: ResourceLifecycleState::Existing,
                staged_edit_id: None,
                task_id: None,
                version: 1,
                created_at: att.created_at,
                updated_at: att.created_at,
            };
            if ctx
                .deps
                .resources
                .upsert_resource(res.clone())
                .await
                .is_ok()
            {
                resource_links.push(MessageResourceLink {
                    message_id: user_msg.id.clone(),
                    resource_id: res.id.clone(),
                    presentation: FilePresentation::AttachmentCard,
                    block_index: idx,
                });
                emit_ignoring_closed(ctx, ControlEvent::ResourceUpdated(res)).await;
            }
        }
        if !resource_links.is_empty() {
            let _ = ctx
                .deps
                .resources
                .link_message_resources(resource_links)
                .await;
        }
    }

    if created_new {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ConversationLoaded {
                conversation: conv.clone(),
                messages: vec![user_msg.clone()],
            },
        )
        .await;
    } else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MessagePersisted {
                conversation_id: conv.id.clone(),
                message: user_msg.clone(),
            },
        )
        .await;
    }
    emit_conversation_attachments_if_any(ctx, &conv.id).await;
    emit_conversations_list(ctx).await;

    let branch = match ctx.deps.conversations.list_active_branch(&conv.id).await {
        Ok(branch) => branch,
        Err(err) => {
            ctx.active_streams
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&conv.id);
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    spawn_persisted_assistant_turn(
        ctx,
        PersistedTurnPlan {
            conversation: conv,
            provider_id,
            model_id,
            parent_id: Some(user_msg.id),
            prompt_branch: branch,
            reopen_existing: None,
            cancel,
        },
        tasks,
    )
    .await;
}

async fn handle_edit_message_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    message_id: MessageId,
    new_content: String,
    tasks: &mut JoinSet<()>,
) {
    let trimmed = new_content.trim();
    if trimmed.is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("edited message content must not be empty".to_owned()),
        )
        .await;
        return;
    }

    if is_conversation_streaming(ctx, &conversation_id) {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "stop active generation before editing messages in this conversation".to_owned(),
            ),
        )
        .await;
        return;
    }

    let conv = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("conversation '{conversation_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let branch_to_target = match ctx
        .deps
        .conversations
        .list_branch_to_message(&conversation_id, &message_id)
        .await
    {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("message '{message_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let target = branch_to_target.last().expect("non-empty branch").clone();
    let prefix_before_target = branch_to_target[..branch_to_target.len() - 1].to_vec();
    let now = unix_timestamp_secs();

    match target.role {
        MessageRole::Assistant => {
            let sibling = Message {
                id: MessageId::new_ulid(),
                conversation_id: conversation_id.clone(),
                parent_id: target.parent_id,
                role: MessageRole::Assistant,
                content: trimmed.to_owned(),
                reasoning: target.reasoning,
                status: MessageStatus::Completed,
                provider_id: target.provider_id,
                model_id: target.model_id,
                error_code: None,
                error_message: None,
                usage: target.usage,
                metadata: serde_json::json!({"edited_from": target.id.as_str()}),
                created_at: now,
                completed_at: Some(now),
            };

            if let Err(err) = ctx.deps.conversations.append_message(sibling.clone()).await {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }

            emit_ignoring_closed(
                ctx,
                ControlEvent::MessagePersisted {
                    conversation_id: conversation_id.clone(),
                    message: sibling,
                },
            )
            .await;
            handle_load_conversation_cmd(ctx, conversation_id).await;
            emit_conversations_list(ctx).await;
        }
        MessageRole::User => {
            let (Some(provider_id), Some(model_id)) =
                (conv.provider_id.clone(), conv.model_id.clone())
            else {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(
                        "select a provider and model before re-running an edited user message"
                            .to_owned(),
                    ),
                )
                .await;
                return;
            };

            let Some(cancel) =
                try_register_active_stream(ctx, &conversation_id, &provider_id, &model_id)
            else {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "generation already in progress for conversation '{conversation_id}'"
                    )),
                )
                .await;
                return;
            };

            let sibling_user = Message {
                id: MessageId::new_ulid(),
                conversation_id: conversation_id.clone(),
                parent_id: target.parent_id,
                role: MessageRole::User,
                content: trimmed.to_owned(),
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: None,
                model_id: None,
                error_code: None,
                error_message: None,
                usage: None,
                metadata: serde_json::json!({"edited_from": target.id.as_str()}),
                created_at: now,
                completed_at: Some(now),
            };

            if let Err(err) = ctx
                .deps
                .conversations
                .append_message(sibling_user.clone())
                .await
            {
                ctx.active_streams
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&conversation_id);
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }

            let mut prompt_branch = prefix_before_target;
            prompt_branch.push(sibling_user.clone());

            emit_ignoring_closed(
                ctx,
                ControlEvent::ConversationLoaded {
                    conversation: ConversationRecord {
                        active_leaf_message_id: Some(sibling_user.id.clone()),
                        ..conv.clone()
                    },
                    messages: prompt_branch.clone(),
                },
            )
            .await;
            emit_branch_siblings_if_any(ctx, &conversation_id, &prompt_branch).await;
            emit_conversation_attachments_if_any(ctx, &conversation_id).await;
            emit_conversations_list(ctx).await;

            spawn_persisted_assistant_turn(
                ctx,
                PersistedTurnPlan {
                    conversation: conv,
                    provider_id,
                    model_id,
                    parent_id: Some(sibling_user.id),
                    prompt_branch,
                    reopen_existing: None,
                    cancel,
                },
                tasks,
            )
            .await;
        }
        other => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("editing '{other}' messages is not supported")),
            )
            .await;
        }
    }
}

async fn handle_regenerate_message_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    message_id: MessageId,
    tasks: &mut JoinSet<()>,
) {
    if is_conversation_streaming(ctx, &conversation_id) {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "stop active generation before regenerating in this conversation".to_owned(),
            ),
        )
        .await;
        return;
    }

    let conv = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("conversation '{conversation_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let branch_to_target = match ctx
        .deps
        .conversations
        .list_branch_to_message(&conversation_id, &message_id)
        .await
    {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("message '{message_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let target = branch_to_target.last().expect("non-empty branch").clone();
    if target.role != MessageRole::Assistant {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("only assistant messages can be regenerated".to_owned()),
        )
        .await;
        return;
    }

    let provider_id = conv.provider_id.clone().or(target.provider_id.clone());
    let model_id = conv.model_id.clone().or(target.model_id.clone());
    let (Some(provider_id), Some(model_id)) = (provider_id, model_id) else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("select a provider and model before regenerating".to_owned()),
        )
        .await;
        return;
    };

    let Some(cancel) = try_register_active_stream(ctx, &conversation_id, &provider_id, &model_id)
    else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "generation already in progress for conversation '{conversation_id}'"
            )),
        )
        .await;
        return;
    };

    let prompt_branch = branch_to_target[..branch_to_target.len() - 1].to_vec();
    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationLoaded {
            conversation: ConversationRecord {
                active_leaf_message_id: target.parent_id.clone(),
                ..conv.clone()
            },
            messages: prompt_branch.clone(),
        },
    )
    .await;
    emit_branch_siblings_if_any(ctx, &conversation_id, &prompt_branch).await;
    emit_conversation_attachments_if_any(ctx, &conversation_id).await;

    spawn_persisted_assistant_turn(
        ctx,
        PersistedTurnPlan {
            conversation: conv,
            provider_id,
            model_id,
            parent_id: target.parent_id,
            prompt_branch,
            reopen_existing: None,
            cancel,
        },
        tasks,
    )
    .await;
}

async fn handle_continue_message_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    message_id: MessageId,
    tasks: &mut JoinSet<()>,
) {
    if is_conversation_streaming(ctx, &conversation_id) {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "stop active generation before continuing a message in this conversation"
                    .to_owned(),
            ),
        )
        .await;
        return;
    }

    let conv = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("conversation '{conversation_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let branch_to_target = match ctx
        .deps
        .conversations
        .list_branch_to_message(&conversation_id, &message_id)
        .await
    {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("message '{message_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let target = branch_to_target.last().expect("non-empty branch").clone();
    if target.role != MessageRole::Assistant || target.status != MessageStatus::Stopped {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Continue is only available for stopped assistant messages".to_owned(),
            ),
        )
        .await;
        return;
    }

    if conv.active_leaf_message_id.as_ref() != Some(&message_id) {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Continue is only available for the latest leaf message in the conversation"
                    .to_owned(),
            ),
        )
        .await;
        return;
    }

    let provider_id = conv.provider_id.clone().or(target.provider_id.clone());
    let model_id = conv.model_id.clone().or(target.model_id.clone());
    let (Some(provider_id), Some(model_id)) = (provider_id, model_id) else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("select a provider and model before continuing".to_owned()),
        )
        .await;
        return;
    };

    let (caps, _) = resolve_effective_model_context(ctx, &provider_id, &model_id).await;
    if caps.supports_assistant_prefill != CapabilitySupport::Supported {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Continue is unavailable: this model does not advertise assistant prefill support"
                    .to_owned(),
            ),
        )
        .await;
        return;
    }

    let Some(cancel) = try_register_active_stream(ctx, &conversation_id, &provider_id, &model_id)
    else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "generation already in progress for conversation '{conversation_id}'"
            )),
        )
        .await;
        return;
    };

    let reopened = match ctx
        .deps
        .conversations
        .reopen_stopped_message(&conversation_id, &message_id)
        .await
    {
        Ok(msg) => msg,
        Err(err) => {
            ctx.active_streams
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&conversation_id);
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let prompt_branch = branch_to_target[..branch_to_target.len() - 1].to_vec();
    emit_ignoring_closed(
        ctx,
        ControlEvent::MessageUpdated {
            conversation_id: conversation_id.clone(),
            message: reopened.clone(),
        },
    )
    .await;

    spawn_persisted_assistant_turn(
        ctx,
        PersistedTurnPlan {
            conversation: conv,
            provider_id,
            model_id,
            parent_id: reopened.parent_id.clone(),
            prompt_branch,
            reopen_existing: Some(reopened),
            cancel,
        },
        tasks,
    )
    .await;
}

async fn emit_branch_siblings_if_any(
    ctx: &RuntimeCtx,
    conversation_id: &ConversationId,
    branch: &[Message],
) {
    if branch.is_empty() {
        return;
    }
    match ctx
        .deps
        .conversations
        .list_branch_siblings(conversation_id, branch)
        .await
    {
        Ok(branch_siblings) if !branch_siblings.is_empty() => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ConversationBranchInfo {
                    conversation_id: conversation_id.clone(),
                    branch_siblings,
                },
            )
            .await;
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(
                conversation_id = %conversation_id,
                error = %err,
                "failed to load branch sibling metadata"
            );
        }
    }
}

async fn emit_conversation_attachments_if_any(ctx: &RuntimeCtx, conversation_id: &ConversationId) {
    match ctx
        .deps
        .conversations
        .list_conversation_attachments(conversation_id)
        .await
    {
        Ok(attachments) if !attachments.is_empty() => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ConversationAttachments {
                    conversation_id: conversation_id.clone(),
                    attachments,
                },
            )
            .await;
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(
                conversation_id = %conversation_id,
                error = %err,
                "failed to load conversation attachments"
            );
        }
    }
}

async fn handle_switch_message_branch_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    target_message_id: MessageId,
) {
    if is_conversation_streaming(ctx, &conversation_id) {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "stop active generation before switching message branches".to_owned(),
            ),
        )
        .await;
        return;
    }

    if let Err(err) = ctx
        .deps
        .conversations
        .switch_active_branch(&conversation_id, &target_message_id)
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    handle_load_conversation_cmd(ctx, conversation_id).await;
}

async fn handle_search_conversations_cmd(
    ctx: &RuntimeCtx,
    request_id: u64,
    query: String,
    limit: usize,
) {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::SearchResults {
                request_id,
                query,
                hits: Vec::new(),
            },
        )
        .await;
        return;
    }

    let capped_limit = limit.clamp(1, 50);
    match ctx
        .deps
        .conversations
        .search_fts(trimmed, capped_limit)
        .await
    {
        Ok(hits) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::SearchResults {
                    request_id,
                    query,
                    hits,
                },
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

#[expect(clippy::too_many_arguments)]
async fn handle_send_ephemeral_message_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    assistant_message_id: MessageId,
    provider_id: ProviderId,
    model_id: ModelId,
    history: Vec<ChatMessage>,
    system_prompt: String,
    params: SamplingParams,
    tasks: &mut JoinSet<()>,
) {
    if history.is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::GenerationFailed {
                conversation_id,
                message_id: assistant_message_id,
                error: "message content must not be empty".to_owned(),
            },
        )
        .await;
        return;
    }

    if let Err(err) = params.validate() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::GenerationFailed {
                conversation_id,
                message_id: assistant_message_id,
                error: err.to_string(),
            },
        )
        .await;
        return;
    }

    let Some(cancel) = try_register_active_stream(ctx, &conversation_id, &provider_id, &model_id)
    else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::GenerationFailed {
                conversation_id: conversation_id.clone(),
                message_id: assistant_message_id,
                error: format!(
                    "generation already in progress for conversation '{conversation_id}'"
                ),
            },
        )
        .await;
        return;
    };

    let provider = ctx.registry.read().await.get(&provider_id).cloned();
    let task_ctx = ctx.clone();
    tasks.spawn(async move {
        run_ephemeral_chat_turn(
            task_ctx,
            conversation_id,
            assistant_message_id,
            provider_id,
            model_id,
            history,
            system_prompt,
            params,
            cancel,
            provider,
        )
        .await;
    });
}

#[expect(clippy::too_many_arguments)]
async fn run_ephemeral_chat_turn(
    ctx: RuntimeCtx,
    conversation_id: ConversationId,
    message_id: MessageId,
    provider_id: ProviderId,
    model_id: ModelId,
    history: Vec<ChatMessage>,
    system_prompt: String,
    params: SamplingParams,
    cancel: CancellationToken,
    provider: Option<Arc<dyn AiProvider>>,
) {
    let mut guard = ActiveStreamGuard {
        conversation_id: conversation_id.clone(),
        active_streams: Arc::clone(&ctx.active_streams),
        released: false,
    };

    if emit_control_event(
        &ctx.control_tx,
        ctx.repaint.as_ref(),
        ControlEvent::GenerationStarted {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
        },
    )
    .await
    .is_err()
    {
        return;
    }

    let mut sse_usage: Option<TokenUsage> = None;
    let outcome = match provider.as_ref() {
        None => PersistedStreamOutcome::Failed {
            code: "provider_unavailable",
            message: format!("provider '{provider_id}' is not configured or is disabled"),
        },
        Some(provider) => {
            run_ephemeral_chat_turn_inner(
                &ctx,
                &conversation_id,
                &message_id,
                &provider_id,
                provider,
                &model_id,
                &history,
                &system_prompt,
                &params,
                &cancel,
                &mut sse_usage,
            )
            .await
        }
    };

    ctx.coalescer.flush_stream(&conversation_id, &message_id);

    let is_completed = matches!(outcome, PersistedStreamOutcome::Completed);
    let completion_stats = if is_completed {
        match provider.as_ref() {
            Some(provider) => {
                collect_completion_stats(provider, sse_usage, &ctx.shutdown_token).await
            }
            None => None,
        }
    } else {
        merge_inference_stats(None, sse_usage)
    };

    let terminal_event = match outcome {
        PersistedStreamOutcome::Completed => ControlEvent::GenerationCompleted {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
        },
        PersistedStreamOutcome::Stopped => ControlEvent::GenerationStopped {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
        },
        PersistedStreamOutcome::Failed { message, .. } => ControlEvent::GenerationFailed {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
            error: message,
        },
    };

    let emitted_ok = match ctx.control_tx.reserve().await {
        Ok(permit) => {
            guard.release();
            permit.send(terminal_event);
            ctx.repaint.request_repaint();
            true
        }
        Err(_) => {
            guard.release();
            false
        }
    };

    if emitted_ok && let Some(stats) = completion_stats {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::GenerationStatsUpdated {
                conversation_id,
                message_id,
                stats,
            },
        )
        .await;
    }
}

#[expect(clippy::too_many_arguments)]
async fn run_ephemeral_chat_turn_inner(
    ctx: &RuntimeCtx,
    conversation_id: &ConversationId,
    message_id: &MessageId,
    provider_id: &ProviderId,
    provider: &Arc<dyn AiProvider>,
    model_id: &ModelId,
    history: &[ChatMessage],
    system_prompt: &str,
    conversation_params: &SamplingParams,
    cancel: &CancellationToken,
    sse_usage: &mut Option<TokenUsage>,
) -> PersistedStreamOutcome {
    if cancel.is_cancelled() {
        return PersistedStreamOutcome::Stopped;
    }

    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let active_other_models =
        active_models_for_provider(&ctx.active_streams, provider_id, Some(conversation_id));

    let load_options = resolve_effective_load_options(
        ctx,
        provider_id,
        provider,
        model_id,
        LoadOptions::default(),
    )
    .await;

    let ensure_res = ctx
        .model_service
        .ensure_model_loaded_with_hook(
            provider,
            model_id,
            load_options.clone(),
            settings.model_load_policy,
            settings.auto_unload_on_switch,
            &active_other_models,
            cancel.clone(),
            || notify_model_loading(ctx, provider_id, model_id),
        )
        .await;

    match ensure_res {
        Ok(ModelEnsureOutcome::AlreadyReady) => {}
        Ok(ModelEnsureOutcome::Loaded { unloaded_models }) => {
            emit_model_switch_events(
                ctx,
                provider_id,
                model_id,
                Ok(ModelEnsureOutcome::Loaded { unloaded_models }),
            )
            .await;
        }
        Err(err) => {
            if cancel.is_cancelled()
                || matches!(err, ModelSwitchError::Provider(ProviderError::Cancelled))
            {
                return PersistedStreamOutcome::Stopped;
            }
            let code = match &err {
                ModelSwitchError::Provider(p) => error_code_for_provider_error(p),
                ModelSwitchError::LoadFailed { cause, .. } => error_code_for_provider_error(cause),
                ModelSwitchError::UnloadFailed(p) => error_code_for_provider_error(p),
                ModelSwitchError::ActiveStreamConflict { .. }
                | ModelSwitchError::UnloadConflict { .. } => "active_stream_conflict",
                ModelSwitchError::ManualLoadRequired { .. } => "manual_load_required",
            };
            let message = err.to_string();
            emit_model_switch_events(ctx, provider_id, model_id, Err(err)).await;
            return PersistedStreamOutcome::Failed { code, message };
        }
    }

    if cancel.is_cancelled() {
        return PersistedStreamOutcome::Stopped;
    }

    let (mut caps, per_model_sampling) =
        resolve_effective_model_context(ctx, provider_id, model_id).await;
    clamp_capabilities_to_loaded_context(&mut caps, load_options.ctx_size);

    let has_images = history.iter().any(|m| !m.images.is_empty());
    if has_images {
        if caps.supports_vision != CapabilitySupport::Supported {
            return PersistedStreamOutcome::Failed {
                code: "vision_unsupported",
                message: vision_unsupported_message(model_id),
            };
        }
        for msg in history {
            if msg.images.len() > MAX_IMAGES_PER_MESSAGE {
                return PersistedStreamOutcome::Failed {
                    code: "invalid_attachment",
                    message: format!(
                        "at most {MAX_IMAGES_PER_MESSAGE} images can be attached to a single message"
                    ),
                };
            }
            for img in &msg.images {
                if let Err(err) = validate_image_bytes(&img.bytes) {
                    return PersistedStreamOutcome::Failed {
                        code: "invalid_attachment",
                        message: err.to_string(),
                    };
                }
            }
        }
    }

    let mut params = resolve_sampling_params(
        conversation_params,
        None,
        per_model_sampling.as_ref(),
        &settings.default_sampling,
        caps,
    );
    let output_reserve = u32::try_from(
        ContextBudgetConfig::for_context_length(caps.context_length, params.max_tokens)
            .output_reserve_tokens,
    )
    .unwrap_or(u32::MAX)
    .max(1);
    params.max_tokens = Some(
        params
            .max_tokens
            .map_or(output_reserve, |configured| configured.min(output_reserve))
            .max(1),
    );

    let effective_system = if system_prompt.trim().is_empty() {
        settings.default_system_prompt.as_str()
    } else {
        system_prompt
    };
    let mut messages = Vec::with_capacity(history.len() + 1);
    if !effective_system.trim().is_empty() {
        messages.push(ChatMessage::text(
            MessageRole::System,
            effective_system.to_owned(),
        ));
    }
    messages.extend(history.iter().cloned());

    let request = ChatRequest {
        model: model_id.clone(),
        messages,
        params,
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };

    let mut stream = match provider.chat_stream(request, cancel.clone()).await {
        Ok(stream) => stream,
        Err(ProviderError::Cancelled) => return PersistedStreamOutcome::Stopped,
        Err(_) if cancel.is_cancelled() => return PersistedStreamOutcome::Stopped,
        Err(err) => {
            return PersistedStreamOutcome::Failed {
                code: error_code_for_provider_error(&err),
                message: err.to_string(),
            };
        }
    };

    loop {
        let next_item = tokio::select! {
            biased;
            () = cancel.cancelled() => return PersistedStreamOutcome::Stopped,
            item = stream.next() => item,
        };

        if cancel.is_cancelled() {
            return PersistedStreamOutcome::Stopped;
        }

        match next_item {
            Some(Ok(ChatStreamEvent::ContentDelta(chunk))) => {
                ctx.coalescer
                    .push_content(conversation_id, message_id, &chunk);
            }
            Some(Ok(ChatStreamEvent::ReasoningDelta(chunk))) => {
                ctx.coalescer
                    .push_reasoning(conversation_id, message_id, &chunk);
            }
            Some(Ok(ChatStreamEvent::ToolCallDelta { .. })) => {}
            Some(Ok(ChatStreamEvent::Usage(usage))) => {
                *sse_usage = Some(usage);
            }
            Some(Ok(ChatStreamEvent::Finished { .. })) | None => {
                return PersistedStreamOutcome::Completed;
            }
            Some(Err(ProviderError::Cancelled)) => return PersistedStreamOutcome::Stopped,
            Some(Err(err)) => {
                return PersistedStreamOutcome::Failed {
                    code: error_code_for_provider_error(&err),
                    message: err.to_string(),
                };
            }
        }
    }
}

struct PersistedTurnPlan {
    conversation: ConversationRecord,
    provider_id: ProviderId,
    model_id: ModelId,
    parent_id: Option<MessageId>,
    prompt_branch: Vec<Message>,
    reopen_existing: Option<Message>,
    cancel: CancellationToken,
}

async fn spawn_persisted_assistant_turn(
    ctx: &RuntimeCtx,
    plan: PersistedTurnPlan,
    tasks: &mut JoinSet<()>,
) {
    let provider = ctx.registry.read().await.get(&plan.provider_id).cloned();
    let task_ctx = ctx.clone();
    tasks.spawn(async move {
        run_persisted_chat_turn(task_ctx, plan, provider).await;
    });
}

async fn handle_upsert_mcp_server_cmd(ctx: &RuntimeCtx, server: McpServerConfig) {
    if let Err(err) = server.validate() {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    let server_id = server.id.clone();
    if let Err(err) = ctx.deps.mcp_servers.upsert_mcp_server(server).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    ctx.deps.mcp_client.disconnect_server(&server_id).await;
    ctx.mcp_tools
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&server_id);
    emit_ignoring_closed(
        ctx,
        ControlEvent::McpServerStatusUpdated {
            server_id,
            status: McpServerStatus::Disconnected,
        },
    )
    .await;
    if let Ok(list) = ctx.deps.mcp_servers.list_mcp_servers().await {
        emit_ignoring_closed(ctx, ControlEvent::McpServersUpdated(list)).await;
    }
}

async fn handle_delete_mcp_server_cmd(ctx: &RuntimeCtx, server_id: McpServerId) {
    ctx.deps.mcp_client.disconnect_server(&server_id).await;
    ctx.mcp_tools
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&server_id);
    if let Err(err) = ctx.deps.mcp_servers.delete_mcp_server(&server_id).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_ignoring_closed(
        ctx,
        ControlEvent::McpServerStatusUpdated {
            server_id,
            status: McpServerStatus::Disconnected,
        },
    )
    .await;
    if let Ok(list) = ctx.deps.mcp_servers.list_mcp_servers().await {
        emit_ignoring_closed(ctx, ControlEvent::McpServersUpdated(list)).await;
    }
}

async fn handle_disconnect_mcp_server_cmd(ctx: &RuntimeCtx, server_id: McpServerId) {
    ctx.deps.mcp_client.disconnect_server(&server_id).await;
    ctx.mcp_tools
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&server_id);
    emit_ignoring_closed(
        ctx,
        ControlEvent::McpServerStatusUpdated {
            server_id,
            status: McpServerStatus::Disconnected,
        },
    )
    .await;
}

async fn handle_connect_mcp_server_cmd(
    ctx: &RuntimeCtx,
    server_id: McpServerId,
    tasks: &mut JoinSet<()>,
) {
    let server = match ctx.deps.mcp_servers.list_mcp_servers().await {
        Ok(list) => list.into_iter().find(|s| s.id == server_id),
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };
    let Some(config) = server else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("MCP server '{server_id}' not found")),
        )
        .await;
        return;
    };
    if !config.enabled {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("MCP server '{}' is disabled", config.name)),
        )
        .await;
        return;
    }

    emit_ignoring_closed(
        ctx,
        ControlEvent::McpServerStatusUpdated {
            server_id: server_id.clone(),
            status: McpServerStatus::Connecting,
        },
    )
    .await;

    let task_ctx = ctx.clone();
    let cancel = ctx.shutdown_token.child_token();
    tasks.spawn(async move {
        match task_ctx
            .deps
            .mcp_client
            .connect_and_list_tools(config, cancel)
            .await
        {
            Ok(tools) => {
                task_ctx
                    .mcp_tools
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(server_id.clone(), tools.clone());
                emit_ignoring_closed(
                    &task_ctx,
                    ControlEvent::McpServerStatusUpdated {
                        server_id,
                        status: McpServerStatus::Connected { tools },
                    },
                )
                .await;
            }
            Err(err) => {
                task_ctx
                    .mcp_tools
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&server_id);
                emit_ignoring_closed(
                    &task_ctx,
                    ControlEvent::McpServerStatusUpdated {
                        server_id,
                        status: McpServerStatus::Error(err.to_string()),
                    },
                )
                .await;
            }
        }
    });
}

async fn active_mcp_tools_for_turn(ctx: &RuntimeCtx) -> Vec<ToolDefinition> {
    let enabled_ids: HashSet<McpServerId> = ctx
        .deps
        .mcp_servers
        .list_mcp_servers()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.enabled)
        .map(|s| s.id)
        .collect();
    if enabled_ids.is_empty() {
        return Vec::new();
    }
    let guard = ctx.mcp_tools.lock().unwrap_or_else(PoisonError::into_inner);
    let mut tools = Vec::new();
    for (sid, list) in guard.iter() {
        if enabled_ids.contains(sid) {
            tools.extend(list.iter().cloned());
        }
    }
    tools.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    tools
}

async fn run_persisted_chat_turn(
    ctx: RuntimeCtx,
    plan: PersistedTurnPlan,
    provider: Option<Arc<dyn AiProvider>>,
) {
    let conversation_id = plan.conversation.id.clone();
    let provider_id = plan.provider_id.clone();
    let model_id = plan.model_id.clone();

    let mut guard = ActiveStreamGuard {
        conversation_id: conversation_id.clone(),
        active_streams: Arc::clone(&ctx.active_streams),
        released: false,
    };

    let mut current_branch = plan.prompt_branch;
    let mut next_parent_id = plan.parent_id;
    let mut pending_reopen = plan.reopen_existing;
    let mut last_message_id: Option<MessageId> = None;
    let mut last_completion_stats: Option<InferenceStats> = None;
    let mut final_terminal_event: Option<ControlEvent> = None;
    let task_id = AgentTaskId::new_ulid();
    let turn_started_at = Instant::now();
    let mut activity_started = false;
    let mut total_tools_executed: usize = 0;
    let model_reliability_profile = ModelProfileRegistry::with_builtin_defaults()
        .resolve(model_id.as_str(), None)
        .tool_reliability;
    let intent_detector = ToolIntentDetector::default()
        .with_threshold(model_reliability_profile.intent_detection_threshold);
    let mut recovery_controller = ToolCallRecoveryController::new(RecoveryPolicy {
        max_attempts_per_step: model_reliability_profile.max_recovery_attempts_per_step,
        allow_forced_tool_choice: model_reliability_profile.use_forced_tool_choice_when_supported,
        allow_grammar_constraints: model_reliability_profile.use_grammar_constraints_when_supported,
        ..RecoveryPolicy::default()
    });
    let mut accepted_tool_tracker = StreamingToolCallTracker::new();
    let mut staged_edit_counts: HashMap<String, usize> = HashMap::new();
    let mut prior_tool_names: Vec<String> = Vec::new();
    let mut pending_tool_choice: Option<ToolChoiceMode> = None;
    let mut turn_reliability_traces: Vec<ContextTraceEntry> = Vec::new();
    let turn_load_policy = ctx
        .settings_service
        .load()
        .await
        .map(|s| s.model_load_policy)
        .unwrap_or(crate::domain::ModelLoadPolicy::SingleActiveAutoUnload);
    let mut decision_coordinator = if let Some(ref prov) = provider
        && !(prov.kind() == ProviderKind::Lemonade
            && turn_load_policy == crate::domain::ModelLoadPolicy::SingleActiveAutoUnload)
        && let Some((rerank_model_id, est_mem_mib)) =
            resolve_installed_rerank_model(&ctx, &provider_id)
        && let Some(model) = build_reranker_decision_model_for_provider(
            Arc::clone(prov),
            rerank_model_id,
            est_mem_mib,
        ) {
        HybridDecisionCoordinator::with_model(
            model,
            HybridDecisionConfig {
                model_timeout: Duration::from_millis(1_500),
                ..HybridDecisionConfig::default()
            },
            DecisionResourceScheduler::default(),
        )
    } else {
        HybridDecisionCoordinator::deterministic_only()
    };
    let agent_kind = if plan.conversation.project_id.is_some() {
        AgentKind::Coding
    } else {
        AgentKind::Chat
    };
    let latest_prompt_title: String = current_branch
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::User && !m.content.trim().is_empty())
        .map(|m| m.content.trim().chars().take(72).collect())
        .unwrap_or_else(|| "Working on your request".to_owned());

    let mut turn_resource_refs: Vec<(ResourceId, FilePresentation, Option<String>)> = Vec::new();
    let mut denied_ledger = DeniedOperationLedger::new();
    let active_project_label = if let Some(ref pid) = plan.conversation.project_id {
        ctx.deps
            .projects
            .get_project(pid)
            .await
            .ok()
            .flatten()
            .map(|p| p.name)
    } else {
        None
    };
    for round in 0..MAX_TOOL_ROUNDS {
        let now = unix_timestamp_secs();
        let (mut assistant_msg, assistant_prefill) = match pending_reopen.take() {
            Some(existing) => {
                let prefill = existing.content.clone();
                (existing, Some(prefill))
            }
            None => {
                let fresh = Message {
                    id: MessageId::new_ulid(),
                    conversation_id: conversation_id.clone(),
                    parent_id: next_parent_id.clone(),
                    role: MessageRole::Assistant,
                    content: String::new(),
                    reasoning: None,
                    status: MessageStatus::Streaming,
                    provider_id: Some(provider_id.clone()),
                    model_id: Some(model_id.clone()),
                    error_code: None,
                    error_message: None,
                    usage: None,
                    metadata: serde_json::json!({}),
                    created_at: now,
                    completed_at: None,
                };
                if let Err(err) = ctx.deps.conversations.append_message(fresh.clone()).await {
                    guard.release();
                    emit_ignoring_closed(&ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                    return;
                }
                emit_ignoring_closed(
                    &ctx,
                    ControlEvent::MessagePersisted {
                        conversation_id: conversation_id.clone(),
                        message: fresh.clone(),
                    },
                )
                .await;
                let mut active_branch = current_branch.clone();
                active_branch.push(fresh.clone());
                emit_branch_siblings_if_any(&ctx, &conversation_id, &active_branch).await;
                (fresh, None)
            }
        };

        let message_id = assistant_msg.id.clone();
        last_message_id = Some(message_id.clone());
        if emit_control_event(
            &ctx.control_tx,
            ctx.repaint.as_ref(),
            ControlEvent::GenerationStarted {
                conversation_id: conversation_id.clone(),
                message_id: message_id.clone(),
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
            },
        )
        .await
        .is_err()
        {
            return;
        }

        if !activity_started {
            activity_started = true;
            ctx.activity
                .emit(
                    &task_id,
                    Some(&conversation_id),
                    AgentEventPayload::AgentStarted {
                        agent_kind: agent_kind.clone(),
                        title: latest_prompt_title.clone(),
                        message_id: Some(message_id.clone()),
                        goal_summary: None,
                    },
                )
                .await;
            ctx.activity
                .emit(
                    &task_id,
                    Some(&conversation_id),
                    AgentEventPayload::StatusUpdated {
                        status_text: "Analyzing your request...".to_owned(),
                        state: ActivityState::Running,
                        source: StatusSource::Runtime,
                    },
                )
                .await;
        } else {
            ctx.activity
                .emit(
                    &task_id,
                    Some(&conversation_id),
                    AgentEventPayload::StatusUpdated {
                        status_text: "Preparing final response...".to_owned(),
                        state: ActivityState::Running,
                        source: StatusSource::Runtime,
                    },
                )
                .await;
        }

        let mut accumulated_content = assistant_msg.content.clone();
        let mut accumulated_reasoning = assistant_msg.reasoning.clone().unwrap_or_default();
        let mut accumulated_tool_calls: Vec<ToolCall> = Vec::new();
        let mut sse_usage: Option<TokenUsage> = None;

        let live_snapshot = live_snapshot_handle(&ctx, &conversation_id);
        if let Some(ref handle) = live_snapshot {
            *handle.lock().unwrap_or_else(PoisonError::into_inner) = Some(LiveStreamSnapshot {
                message_id: message_id.clone(),
                content: accumulated_content.clone(),
                reasoning: accumulated_reasoning.clone(),
            });
        }

        let round_tool_choice = pending_tool_choice.take();
        let mut outcome = match provider.as_ref() {
            None => PersistedStreamOutcome::Failed {
                code: "provider_unavailable",
                message: format!("provider '{provider_id}' is not configured or is disabled"),
            },
            Some(provider) => {
                // Task 96410: Serialize local GPU inference via single execution lock on <= 8 GiB VRAM.
                let _gpu_guard = if provider.kind() == ProviderKind::Lemonade {
                    Some(ctx.gpu_inference_lock.lock().await)
                } else {
                    None
                };
                run_persisted_chat_turn_inner(
                    &ctx,
                    &plan.conversation,
                    &message_id,
                    &provider_id,
                    provider,
                    &model_id,
                    &current_branch,
                    assistant_prefill.clone(),
                    round_tool_choice.clone(),
                    &turn_reliability_traces,
                    0,
                    &plan.cancel,
                    live_snapshot.as_ref(),
                    &mut accumulated_content,
                    &mut accumulated_reasoning,
                    &mut accumulated_tool_calls,
                    &mut sse_usage,
                )
                .await
            }
        };

        // M10.6b Context Overflow Detection & Recovery: automatically compact prompt while
        // preserving the anchored Goal Contract and retry up to 2 times when the prompt is
        // rejected before any response tokens have been streamed.
        if let Some(provider) = provider.as_ref()
            && !plan.cancel.is_cancelled()
            && accumulated_content.is_empty()
            && accumulated_reasoning.is_empty()
            && accumulated_tool_calls.is_empty()
        {
            for recovery_attempt in 1u8..=2u8 {
                let is_preflight_overflow = matches!(
                    &outcome,
                    PersistedStreamOutcome::Failed { code, message }
                        if *code == "context_limit" && message == CONTEXT_BUDGET_ERROR_MESSAGE
                );
                if is_preflight_overflow {
                    tracing::warn!(
                        conversation_id = %conversation_id,
                        message_id = %message_id,
                        "skipping context overflow retry: immutable prefix and latest message exceed model context budget"
                    );
                    break;
                }
                let is_overflow = matches!(
                    &outcome,
                    PersistedStreamOutcome::Failed { code, message }
                        if *code == "context_limit" || is_context_overflow_error(message)
                );
                if !is_overflow {
                    break;
                }
                tracing::warn!(
                    conversation_id = %conversation_id,
                    message_id = %message_id,
                    recovery_attempt,
                    "context overflow detected; compacting prompt with Goal Contract anchored and retrying"
                );
                let step_id = format!("ctx_overflow_retry_{recovery_attempt}_{message_id}");
                ctx.activity
                    .emit(
                        &task_id,
                        Some(&conversation_id),
                        AgentEventPayload::StepFailed {
                            step_id,
                            title: "Context budget check".to_owned(),
                            error: format!(
                                "Prompt exceeded model context window; compacting (attempt {recovery_attempt}/2)"
                            ),
                            will_retry: true,
                        },
                    )
                    .await;
                ctx.activity
                    .emit(
                        &task_id,
                        Some(&conversation_id),
                        AgentEventPayload::StatusUpdated {
                            status_text: "Compacting context to fit model window...".to_owned(),
                            state: ActivityState::Running,
                            source: StatusSource::Runtime,
                        },
                    )
                    .await;
                accumulated_content.clear();
                accumulated_reasoning.clear();
                accumulated_tool_calls.clear();
                sse_usage = None;
                if let Some(ref handle) = live_snapshot {
                    *handle.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(LiveStreamSnapshot {
                            message_id: message_id.clone(),
                            content: String::new(),
                            reasoning: String::new(),
                        });
                }
                outcome = run_persisted_chat_turn_inner(
                    &ctx,
                    &plan.conversation,
                    &message_id,
                    &provider_id,
                    provider,
                    &model_id,
                    &current_branch,
                    assistant_prefill.clone(),
                    round_tool_choice.clone(),
                    &turn_reliability_traces,
                    recovery_attempt,
                    &plan.cancel,
                    live_snapshot.as_ref(),
                    &mut accumulated_content,
                    &mut accumulated_reasoning,
                    &mut accumulated_tool_calls,
                    &mut sse_usage,
                )
                .await;
            }
        }

        // Single automatic recovery retry when llama-server / Lemonade rejects truncated or
        // malformed tool-call JSON arguments from a small model.
        if let Some(provider) = provider.as_ref()
            && !plan.cancel.is_cancelled()
            && matches!(
                &outcome,
                PersistedStreamOutcome::Failed {
                    code: "protocol_error",
                    message,
                } if is_tool_call_json_parse_error(message)
            )
        {
            tracing::warn!(
                conversation_id = %conversation_id,
                message_id = %message_id,
                "provider rejected malformed/truncated tool-call JSON; retrying once with split/escape repair guidance"
            );
            let retry_activity_id = format!("tool_json_retry_{}", message_id);
            ctx.activity
                .emit(
                    &task_id,
                    Some(&conversation_id),
                    AgentEventPayload::StepFailed {
                        step_id: retry_activity_id.clone(),
                        title: "Tool call JSON validation".to_owned(),
                        error: "Tool call arguments were truncated or invalid JSON".to_owned(),
                        will_retry: true,
                    },
                )
                .await;
            ctx.activity
                .emit(
                    &task_id,
                    Some(&conversation_id),
                    AgentEventPayload::StatusUpdated {
                        status_text: "Retrying with a smaller, valid change...".to_owned(),
                        state: ActivityState::Running,
                        source: StatusSource::Runtime,
                    },
                )
                .await;
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ToolActivityUpdated {
                    conversation_id: conversation_id.clone(),
                    tool_call_id: retry_activity_id.clone(),
                    server_name: "Agent".to_owned(),
                    tool_name: "repair_retry".to_owned(),
                    action_summary: "Retrying with a smaller, valid file edit…".to_owned(),
                    phase: ToolActivityPhase::Requested,
                },
            )
            .await;

            // Reset partial content from the failed attempt before retrying cleanly.
            accumulated_content.clear();
            accumulated_reasoning.clear();
            accumulated_tool_calls.clear();
            sse_usage = None;
            if let Some(ref handle) = live_snapshot {
                *handle.lock().unwrap_or_else(PoisonError::into_inner) = Some(LiveStreamSnapshot {
                    message_id: message_id.clone(),
                    content: String::new(),
                    reasoning: String::new(),
                });
            }
            let mut retry_branch = current_branch.clone();
            retry_branch.push(Message {
                id: MessageId::new_ulid(),
                conversation_id: conversation_id.clone(),
                parent_id: None,
                role: MessageRole::System,
                content: "Your previous tool call arguments were truncated or had invalid JSON syntax. Keep the file concise or split large output across separate smaller files (e.g. index.html and styles.css), and ensure every quote and newline inside JSON strings is properly escaped.".to_owned(),
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: None,
                model_id: None,
                error_code: None,
                error_message: None,
                usage: None,
                metadata: serde_json::Value::Null,
                created_at: unix_timestamp_secs(),
                completed_at: Some(unix_timestamp_secs()),
            });

            outcome = run_persisted_chat_turn_inner(
                &ctx,
                &plan.conversation,
                &message_id,
                &provider_id,
                provider,
                &model_id,
                &retry_branch,
                assistant_prefill,
                round_tool_choice,
                &turn_reliability_traces,
                0,
                &plan.cancel,
                live_snapshot.as_ref(),
                &mut accumulated_content,
                &mut accumulated_reasoning,
                &mut accumulated_tool_calls,
                &mut sse_usage,
            )
            .await;

            let retry_phase = if matches!(outcome, PersistedStreamOutcome::Completed) {
                ToolActivityPhase::Completed
            } else {
                ToolActivityPhase::Failed
            };
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ToolActivityUpdated {
                    conversation_id: conversation_id.clone(),
                    tool_call_id: retry_activity_id,
                    server_name: "Agent".to_owned(),
                    tool_name: "repair_retry".to_owned(),
                    action_summary: "Retried with a smaller, valid file edit".to_owned(),
                    phase: retry_phase,
                },
            )
            .await;
        }

        if let PersistedStreamOutcome::Failed {
            code: "protocol_error",
            message,
        } = &mut outcome
            && is_tool_call_json_parse_error(message)
        {
            *message = crate::onboarding::friendly_runtime_error(message);
        }

        // Strict ordering barrier: flush buffered deltas before committing & emitting terminal/tool events.
        ctx.coalescer.flush_stream(&conversation_id, &message_id);

        // Task 96410 Phase 2: Canonical protocol normalization (strip leaked control tokens & normalize
        // XML/PromptJson tool invocations into the single ToolCall contract before validation/runtime).
        let compat_profile = ctx.model_compat_registry.resolve(model_id.as_str());
        let normalized_output = normalize_assistant_output(
            &accumulated_content,
            std::mem::take(&mut accumulated_tool_calls),
            &compat_profile,
        );
        accumulated_content = normalized_output.content;
        accumulated_tool_calls = normalized_output.tool_calls;
        ctx.event_bus
            .publish(LifecycleHookEvent::AfterModelResponse {
                conversation_id: conversation_id.clone(),
                tool_call_count: accumulated_tool_calls.len(),
                stripped_markers: normalized_output.stripped_markers.len(),
            });

        let tool_ctx_post = resolve_tool_ctx_for_conversation(&ctx, &plan.conversation).await;
        let round_settings = ctx.settings_service.load().await.unwrap_or_default();
        let mut round_available_tools = active_unified_tools_for_turn(&ctx, &tool_ctx_post).await;
        if !round_settings.web_search_enabled {
            round_available_tools.retain(|t| !t.qualified_name.starts_with("web__"));
        }
        sort_tools_deterministically(&mut round_available_tools);

        let active_goal_post = ctx
            .deps
            .goal_contracts
            .get_goal_for_conversation(&conversation_id)
            .await
            .ok()
            .flatten();
        let active_plan_post = ctx
            .deps
            .plans
            .get_active_plan_for_session(&conversation_id)
            .await
            .ok()
            .flatten();
        let pending_step_post = active_plan_post.as_ref().and_then(|p| {
            p.steps
                .iter()
                .find(|s| matches!(s.status, PlanItemStatus::Running | PlanItemStatus::Pending))
        });
        let backend_tool_caps = provider
            .as_ref()
            .map_or_else(BackendToolCapabilities::conservative_default, |p| {
                p.tool_calling_capabilities(&model_id)
            });

        let stream_completed = matches!(outcome, PersistedStreamOutcome::Completed);
        let validation_report = StructuralToolCallValidator::validate_response(
            &accumulated_tool_calls,
            &accumulated_content,
            stream_completed,
            &round_available_tools,
            pending_step_post,
            Some(&accepted_tool_tracker),
        );

        let detected_intent = if stream_completed
            && accumulated_tool_calls.is_empty()
            && !round_available_tools.is_empty()
        {
            intent_detector.detect(
                &accumulated_content,
                &IntentDetectionContext {
                    available_tools: &round_available_tools,
                    pending_plan_step: pending_step_post,
                    goal_contract: active_goal_post.as_ref(),
                    prior_tool_names: &prior_tool_names,
                    already_emitted_tool_calls: false,
                },
            )
        } else {
            None
        };

        // Hybrid Decision Layer: evaluate structured execution state on agentic/tool turns
        // (zero overhead on plain conversational turns without tools, goals, or active plans).
        if stream_completed
            && (!round_available_tools.is_empty()
                || active_goal_post.is_some()
                || active_plan_post.is_some())
        {
            let decision_phase = if active_goal_post.as_ref().is_some_and(|g| g.plan_mode) {
                ExecutionPhase::Plan
            } else if !accumulated_tool_calls.is_empty() {
                ExecutionPhase::Execute
            } else {
                ExecutionPhase::Verify
            };
            let decision_ctx = DecisionContextBuilder::new(
                if plan.conversation.project_id.is_some() {
                    crate::small_model::TaskType::Coding
                } else {
                    crate::small_model::TaskType::Chat
                },
                decision_phase,
            )
            .with_goal_contract(active_goal_post.as_ref(), false)
            .with_execution_plan(active_plan_post.as_ref())
            .with_available_tools(&round_available_tools)
            .with_model_response(
                &validation_report,
                detected_intent.as_ref(),
                !accumulated_content.trim().is_empty(),
            )
            .with_recovery_state(
                recovery_controller.attempts_used(),
                model_reliability_profile.max_recovery_attempts_per_step,
                0,
            )
            .with_flags(
                false,
                false,
                plan.cancel.is_cancelled(),
                false,
                plan.conversation.project_id.is_some(),
                current_branch.len() > 8,
            )
            .build();
            let safety_fn = |tool: &ToolDefinition| {
                ctx.deps
                    .tool_registry
                    .safety_class(&tool_ctx_post, &tool.qualified_name)
            };
            let decision_outcome = decision_coordinator
                .decide(
                    &decision_ctx,
                    &round_available_tools,
                    active_goal_post.as_ref(),
                    &safety_fn,
                    plan.cancel.clone(),
                )
                .await;
            turn_reliability_traces.push(decision_outcome.to_context_trace_entry());
        }

        let mismatch_record = if stream_completed && round + 1 < MAX_TOOL_ROUNDS {
            ToolIntentMismatchDetector::detect(
                &validation_report,
                detected_intent.as_ref(),
                &round_available_tools,
                pending_step_post,
                active_goal_post.as_ref(),
                !round_available_tools.is_empty(),
            )
        } else {
            None
        };

        let recovery_directive: Option<RecoveryDirective> = if let Some(ref mismatch) =
            mismatch_record
        {
            if mismatch.recovery_eligible {
                match recovery_controller.plan_recovery(
                    mismatch,
                    &round_available_tools,
                    backend_tool_caps,
                    plan.cancel.is_cancelled(),
                ) {
                    Ok(dir) => {
                        turn_reliability_traces.push(ContextTraceEntry {
                            category: "tool_reliability".to_owned(),
                            label: format!(
                                "Recovery {}/{} ({})",
                                dir.attempt,
                                dir.max_attempts,
                                dir.strategy.as_str()
                            ),
                            tokens: estimate_tokens(&dir.recovery_prompt),
                            disposition: ContextItemDisposition::Included,
                            reason: format!(
                                "Detected {} (confidence {:.2}); forced_choice={}.",
                                mismatch.intent_category.as_str(),
                                mismatch.confidence,
                                dir.tool_choice.is_some()
                            ),
                        });
                        Some(dir)
                    }
                    Err(declined) => {
                        turn_reliability_traces.push(ContextTraceEntry {
                            category: "tool_reliability".to_owned(),
                            label: format!("Recovery declined ({:?})", mismatch.strategy),
                            tokens: 0,
                            disposition: ContextItemDisposition::Pruned,
                            reason: format!("Bounded controller stopped recovery: {declined:?}"),
                        });
                        None
                    }
                }
            } else {
                turn_reliability_traces.push(ContextTraceEntry {
                    category: "tool_reliability".to_owned(),
                    label: format!("Mismatch non-retryable ({})", mismatch.strategy.as_str()),
                    tokens: 0,
                    disposition: ContextItemDisposition::Pruned,
                    reason: format!(
                        "Classification {} is not eligible for blind retry.",
                        mismatch.response_classification.as_str()
                    ),
                });
                None
            }
        } else {
            None
        };

        let hit_tool_round_cap =
            stream_completed && !accumulated_tool_calls.is_empty() && round + 1 >= MAX_TOOL_ROUNDS;
        if hit_tool_round_cap {
            accumulated_content.push_str(&format!(
                "\n\n*(Reached the maximum of {MAX_TOOL_ROUNDS} automatic tool steps for this turn. Send \"continue\" to keep going.)*"
            ));
        }
        let wants_recovery_retry = recovery_directive.is_some();
        let wants_tool_round = stream_completed
            && !wants_recovery_retry
            && !accumulated_tool_calls.is_empty()
            && round + 1 < MAX_TOOL_ROUNDS;
        let will_continue_loop = wants_tool_round || wants_recovery_retry;

        let is_completed = matches!(outcome, PersistedStreamOutcome::Completed);
        let completion_stats = if is_completed && !will_continue_loop {
            match provider.as_ref() {
                Some(provider) => {
                    collect_completion_stats(provider, sse_usage, &ctx.shutdown_token).await
                }
                None => None,
            }
        } else {
            merge_inference_stats(None, sse_usage)
        };
        last_completion_stats = completion_stats;

        let final_usage = last_completion_stats.as_ref().map(|s| TokenUsage {
            prompt_tokens: s.prompt_tokens,
            completion_tokens: s.completion_tokens,
            total_tokens: match (s.prompt_tokens, s.completion_tokens) {
                (Some(p), Some(c)) => p.checked_add(c),
                _ => sse_usage.and_then(|u| u.total_tokens),
            },
            tokens_per_second: s.tokens_per_second,
        });

        let completed_at = unix_timestamp_secs();
        let reasoning_opt = (!accumulated_reasoning.is_empty()).then_some(accumulated_reasoning);
        if !accumulated_tool_calls.is_empty() {
            assistant_msg.metadata = serde_json::json!({
                "tool_calls": accumulated_tool_calls,
            });
        }
        let mut turn_links_to_persist: Vec<MessageResourceLink> = Vec::new();
        if !will_continue_loop && !turn_resource_refs.is_empty() {
            let mut blocks = Vec::with_capacity(turn_resource_refs.len() + 1);
            if !accumulated_content.is_empty() {
                blocks.push(MessageBlock::Text {
                    content: accumulated_content.clone(),
                });
            }
            for (rid, presentation, _) in &turn_resource_refs {
                blocks.push(MessageBlock::FileReference {
                    resource_id: rid.clone(),
                    presentation: *presentation,
                });
            }
            attach_message_blocks(&mut assistant_msg.metadata, &blocks);
            turn_links_to_persist = extract_resource_links(&message_id, &blocks);
        }

        let (status, error_code, error_message, terminal_event) = match outcome {
            PersistedStreamOutcome::Completed => (
                MessageStatus::Completed,
                None,
                None,
                ControlEvent::GenerationCompleted {
                    conversation_id: conversation_id.clone(),
                    message_id: message_id.clone(),
                },
            ),
            PersistedStreamOutcome::Stopped => (
                MessageStatus::Stopped,
                None,
                None,
                ControlEvent::GenerationStopped {
                    conversation_id: conversation_id.clone(),
                    message_id: message_id.clone(),
                },
            ),
            PersistedStreamOutcome::Failed { code, message } => (
                MessageStatus::Error,
                Some(code.to_owned()),
                Some(message.clone()),
                ControlEvent::GenerationFailed {
                    conversation_id: conversation_id.clone(),
                    message_id: message_id.clone(),
                    error: message,
                },
            ),
        };

        let finalize = MessageFinalize {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
            content: accumulated_content.clone(),
            reasoning: reasoning_opt.clone(),
            status,
            error_code: error_code.clone(),
            error_message: error_message.clone(),
            usage: final_usage,
            metadata: assistant_msg.metadata.clone(),
            completed_at,
        };

        if let Err(err) = ctx.deps.conversations.finalize_message(finalize).await {
            tracing::error!(
                conversation_id = %conversation_id,
                message_id = %message_id,
                error = %err,
                "failed to finalize assistant message in SQLite"
            );
        }
        if !turn_links_to_persist.is_empty() {
            let _ = ctx
                .deps
                .resources
                .link_message_resources(turn_links_to_persist)
                .await;
        }

        assistant_msg.content = accumulated_content;
        assistant_msg.reasoning = reasoning_opt;
        assistant_msg.status = status;
        assistant_msg.error_code = error_code;
        assistant_msg.error_message = error_message;
        assistant_msg.usage = final_usage;
        assistant_msg.completed_at = Some(completed_at);

        // Task 59317 Phase 2: record a concise, sanitized assistant-response summary observation
        // (never dumps full response; cannot feed personal preferences).
        if status == MessageStatus::Completed && !assistant_msg.content.trim().is_empty() {
            let obs_settings = ctx.settings_service.load().await.unwrap_or_default();
            let brief_summary: String = assistant_msg
                .content
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .take(2)
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(240)
                .collect();
            spawn_lifecycle_observation(
                &ctx,
                obs_settings.memory_capture_policy,
                &obs_settings.memory_settings,
                crate::memory::ObservationEventType::AssistantResponseCompleted,
                plan.conversation.project_id.clone(),
                Some(conversation_id.clone()),
                format!("conv:{conversation_id}:msg:{message_id}"),
                brief_summary,
                serde_json::json!({ "role": "assistant" }).to_string(),
            );
        }

        emit_ignoring_closed(
            &ctx,
            ControlEvent::MessageUpdated {
                conversation_id: conversation_id.clone(),
                message: assistant_msg.clone(),
            },
        )
        .await;

        if let Some(directive) = recovery_directive {
            let status_text = match directive.strategy {
                RecoveryStrategyKind::MissingToolCall => "Continuing next step…",
                RecoveryStrategyKind::MalformedToolCall
                | RecoveryStrategyKind::InvalidArguments => "Validating tool parameters…",
                RecoveryStrategyKind::IncompleteGeneration => "Resuming interrupted step…",
                RecoveryStrategyKind::UnavailableTool => "Adjusting plan…",
            };
            ctx.activity
                .emit(
                    &task_id,
                    Some(&conversation_id),
                    AgentEventPayload::StatusUpdated {
                        status_text: status_text.to_owned(),
                        source: StatusSource::Runtime,
                        state: ActivityState::Running,
                    },
                )
                .await;
            current_branch.push(assistant_msg.clone());
            // Trusted-schema in-memory recovery prompt (never persisted to SQLite).
            // All recovered tool calls still flow through PolicyGate and user approval.
            current_branch.push(Message {
                id: MessageId::new_ulid(),
                conversation_id: conversation_id.clone(),
                parent_id: Some(assistant_msg.id.clone()),
                role: MessageRole::User,
                content: directive.recovery_prompt,
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: None,
                model_id: None,
                error_code: None,
                error_message: None,
                usage: None,
                metadata: serde_json::json!({}),
                created_at: unix_timestamp_secs(),
                completed_at: Some(unix_timestamp_secs()),
            });
            pending_tool_choice = directive.tool_choice;
            next_parent_id = Some(assistant_msg.id.clone());
            continue;
        }

        if !wants_tool_round {
            final_terminal_event = Some(terminal_event);
            break;
        }

        current_branch.push(assistant_msg.clone());
        let mut chain_parent = Some(assistant_msg.id.clone());

        let tool_ctx = tool_ctx_post;
        let available_tools = round_available_tools;
        let server_configs: HashMap<McpServerId, McpServerConfig> = ctx
            .deps
            .mcp_servers
            .list_mcp_servers()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();

        let mut cancelled_during_tools = false;
        let round_parallel_group =
            (accumulated_tool_calls.len() > 1).then(|| format!("pg-round-{round}-{}", new_ulid()));
        for call in accumulated_tool_calls {
            let matched = available_tools
                .iter()
                .find(|t| t.qualified_name == call.name || t.name == call.name)
                .cloned();

            let (result, display_tool_name, display_server_name, display_action_summary) =
                match matched {
                    None => (
                        ToolExecutionResult {
                            tool_call_id: call.id.clone(),
                            content: format!(
                                "Tool '{}' is not currently connected or available.",
                                call.name
                            ),
                            is_error: true,
                        },
                        call.name.clone(),
                        "unknown".to_owned(),
                        format!("Tool {}", call.name),
                    ),
                    Some(tool_def) => {
                        let parsed_args = parse_tool_arguments_lenient(&call.arguments_json);
                        let staged_rewrite_key = (tool_def.name == "propose_edit")
                            .then(|| {
                                parsed_args
                                    .get("path")
                                    .and_then(|v| v.as_str())
                                    .map(|p| p.trim().trim_start_matches("./").replace('\\', "/"))
                            })
                            .flatten()
                            .filter(|p| !p.is_empty());
                        let staged_rewrite_count = staged_rewrite_key
                            .as_ref()
                            .and_then(|k| staged_edit_counts.get(k).copied())
                            .unwrap_or(0);
                        if let Some(ref rel_key) = staged_rewrite_key
                            && staged_rewrite_count >= 2
                        {
                            turn_reliability_traces.push(ContextTraceEntry {
                                category: "tool_reliability".to_owned(),
                                label: format!("Re-staging blocked ({rel_key})"),
                                tokens: 0,
                                disposition: ContextItemDisposition::Pruned,
                                reason:
                                    "Prevented repeated propose_edit rewrite loop on same path in one turn."
                                        .to_owned(),
                            });
                            (
                                ToolExecutionResult {
                                    tool_call_id: call.id.clone(),
                                    content: format!(
                                        "STOP: '{rel_key}' has already been staged {staged_rewrite_count} times in this turn and is saved in Kestrel's pending review queue. Do NOT rewrite '{rel_key}' again. Move on to another missing file, or finish your response summarizing all staged files for the user to click Accept & Apply."
                                    ),
                                    is_error: true,
                                },
                                tool_def.name.clone(),
                                tool_def.server_name.clone(),
                                format!("Blocked repeat staging {rel_key}"),
                            )
                        } else if accepted_tool_tracker.is_duplicate_execution(
                            &call.id,
                            &tool_def.qualified_name,
                            &parsed_args,
                        ) {
                            turn_reliability_traces.push(ContextTraceEntry {
                                category: "tool_reliability".to_owned(),
                                label: format!("Duplicate skipped ({})", tool_def.name),
                                tokens: 0,
                                disposition: ContextItemDisposition::Pruned,
                                reason:
                                    "Prevented duplicate execution of already-accepted tool call."
                                        .to_owned(),
                            });
                            (
                                ToolExecutionResult {
                                    tool_call_id: call.id.clone(),
                                    content: format!(
                                        "NOT executed: duplicate call to '{}'. This exact call already ran in this turn. Check the earlier result above — if it failed, change the arguments before retrying, and do NOT claim the action succeeded unless an earlier call actually succeeded.",
                                        tool_def.name
                                    ),
                                    is_error: true,
                                },
                                tool_def.name.clone(),
                                tool_def.server_name.clone(),
                                format!("Skipped duplicate {}", tool_def.name),
                            )
                        } else {
                            let arguments_pretty = serde_json::to_string_pretty(&parsed_args)
                                .unwrap_or_else(|_| call.arguments_json.clone());
                            let action_summary =
                                tool_activity_summary(&tool_def.name, &parsed_args);
                            let target_path_arg = parsed_args
                                .get("path")
                                .and_then(|v| v.as_str())
                                .map(ToOwned::to_owned);

                            let safety_class = ctx
                                .deps
                                .tool_registry
                                .safety_class(&tool_ctx, &tool_def.qualified_name);
                            let active_goal = ctx
                                .deps
                                .goal_contracts
                                .get_goal_for_conversation(&conversation_id)
                                .await
                                .ok()
                                .flatten();
                            let policy_decision = PolicyGate::evaluate(
                                active_goal.as_ref(),
                                &ToolGateRequest {
                                    tool_name: &tool_def.name,
                                    qualified_name: &tool_def.qualified_name,
                                    safety_class,
                                    arguments: &parsed_args,
                                    source_authority: InstructionAuthority::User,
                                },
                            );
                            let settings = ctx.settings_service.load().await.unwrap_or_default();
                            let perm_manager = PermissionManager::from_settings(
                                settings.tool_approval_mode,
                                &settings.project_approval_modes,
                            );
                            let effective_mode =
                                perm_manager.effective_mode(plan.conversation.project_id.as_ref());
                            let perm_req = PermissionRequest::from_tool_call(
                                Some(conversation_id.clone()),
                                plan.conversation.project_id.clone(),
                                active_project_label.clone(),
                                tool_ctx.project_root.as_deref(),
                                tool_def.server_id.as_str(),
                                &tool_def.server_name,
                                &tool_def.name,
                                &tool_def.qualified_name,
                                safety_class,
                                parsed_args.clone(),
                                settings.web_search_enabled,
                                InstructionAuthority::User,
                            );
                            let perm_decision =
                                perm_manager.evaluate(&perm_req, Some(&denied_ledger));

                            emit_ignoring_closed(
                                &ctx,
                                ControlEvent::ToolActivityUpdated {
                                    conversation_id: conversation_id.clone(),
                                    tool_call_id: call.id.clone(),
                                    server_name: tool_def.server_name.clone(),
                                    tool_name: tool_def.name.clone(),
                                    action_summary: action_summary.clone(),
                                    phase: ToolActivityPhase::Requested,
                                },
                            )
                            .await;
                            ctx.activity
                                .emit(
                                    &task_id,
                                    Some(&conversation_id),
                                    AgentEventPayload::ToolStarted {
                                        tool_call_id: call.id.clone(),
                                        step_id: None,
                                        tool_name: tool_def.name.clone(),
                                        server_name: tool_def.server_name.clone(),
                                        description: action_summary.clone(),
                                        parallel_group_id: round_parallel_group.clone(),
                                    },
                                )
                                .await;
                            let decision = match policy_decision {
                                PolicyDecision::Deny { reason, .. }
                                | PolicyDecision::RequirePlanApproval { reason } => {
                                    let audit = PermissionAuditEvent::new(
                                        plan.conversation.project_id.clone(),
                                        Some(conversation_id.clone()),
                                        effective_mode,
                                        perm_req.category,
                                        tool_def.qualified_name.clone(),
                                        perm_req.target_rel_path.clone(),
                                        "deny",
                                        ApprovalSource::DeniedPolicy,
                                        perm_req.risk_level(),
                                        String::new(),
                                        reason.clone(),
                                    );
                                    record_and_emit_permission_audit(&ctx, audit).await;
                                    Some(ToolApprovalDecision::Deny {
                                        reason: Some(reason),
                                    })
                                }
                                PolicyDecision::Allow => match perm_decision {
                                    PermissionDecision::Deny {
                                        reason,
                                        binding,
                                        risk_level,
                                        ..
                                    } => {
                                        let audit = PermissionAuditEvent::new(
                                            plan.conversation.project_id.clone(),
                                            Some(conversation_id.clone()),
                                            effective_mode,
                                            perm_req.category,
                                            tool_def.qualified_name.clone(),
                                            perm_req.target_rel_path.clone(),
                                            "deny",
                                            ApprovalSource::DeniedPolicy,
                                            risk_level,
                                            binding.hash,
                                            reason.clone(),
                                        );
                                        record_and_emit_permission_audit(&ctx, audit).await;
                                        Some(ToolApprovalDecision::Deny {
                                            reason: Some(reason),
                                        })
                                    }
                                    PermissionDecision::Allow {
                                        source,
                                        reason,
                                        binding,
                                        risk_level,
                                        ..
                                    } => {
                                        let audit = PermissionAuditEvent::new(
                                            plan.conversation.project_id.clone(),
                                            Some(conversation_id.clone()),
                                            effective_mode,
                                            perm_req.category,
                                            tool_def.qualified_name.clone(),
                                            perm_req.target_rel_path.clone(),
                                            "allow",
                                            source,
                                            risk_level,
                                            binding.hash,
                                            reason,
                                        );
                                        record_and_emit_permission_audit(&ctx, audit).await;
                                        Some(ToolApprovalDecision::Approve)
                                    }
                                    PermissionDecision::RequireApproval {
                                        reason,
                                        binding,
                                        risk_level,
                                        reversible,
                                    } => {
                                        emit_ignoring_closed(
                                            &ctx,
                                            ControlEvent::ToolActivityUpdated {
                                                conversation_id: conversation_id.clone(),
                                                tool_call_id: call.id.clone(),
                                                server_name: tool_def.server_name.clone(),
                                                tool_name: tool_def.name.clone(),
                                                action_summary: action_summary.clone(),
                                                phase: ToolActivityPhase::AwaitingApproval,
                                            },
                                        )
                                        .await;
                                        let approval_id = new_ulid();
                                        ctx.activity
                                            .emit(
                                                &task_id,
                                                Some(&conversation_id),
                                                AgentEventPayload::ApprovalRequired {
                                                    approval_id: approval_id.clone(),
                                                    tool_call_id: Some(call.id.clone()),
                                                    title: action_summary.clone(),
                                                    description: format!(
                                                        "{} requested {} ({})",
                                                        tool_def.server_name,
                                                        tool_def.name,
                                                        perm_req.category.label()
                                                    ),
                                                },
                                            )
                                            .await;
                                        ctx.activity
                                            .emit(
                                                &task_id,
                                                Some(&conversation_id),
                                                AgentEventPayload::AgentWaiting {
                                                    reason: WaitingReason::UserApproval,
                                                    message: "Waiting for approval...".to_owned(),
                                                },
                                            )
                                            .await;
                                        let (tx, rx) = oneshot::channel();
                                        ctx.pending_approvals
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner)
                                            .insert(approval_id.clone(), tx);

                                        emit_ignoring_closed(
                                            &ctx,
                                            ControlEvent::ToolApprovalRequested(
                                                PendingToolApproval {
                                                    approval_id: approval_id.clone(),
                                                    conversation_id: conversation_id.clone(),
                                                    tool_call_id: call.id.clone(),
                                                    server_id: tool_def.server_id.clone(),
                                                    server_name: tool_def.server_name.clone(),
                                                    tool_name: tool_def.name.clone(),
                                                    qualified_name: tool_def.qualified_name.clone(),
                                                    arguments_pretty,
                                                    operation_category: Some(
                                                        perm_req.category.label().to_owned(),
                                                    ),
                                                    target_resource: perm_req
                                                        .target_rel_path
                                                        .clone()
                                                        .or_else(|| {
                                                            perm_req.external_service.clone()
                                                        }),
                                                    project_label: active_project_label.clone(),
                                                    risk_level: Some(
                                                        risk_level.as_str().to_owned(),
                                                    ),
                                                    reversible: Some(reversible),
                                                    binding_hash: Some(binding.hash.clone()),
                                                    preview_excerpt: Some(reason.clone()),
                                                },
                                            ),
                                        )
                                        .await;

                                        let decision = tokio::select! {
                                            biased;
                                            () = plan.cancel.cancelled() => None,
                                            res = rx => res.ok(),
                                        };

                                        ctx.pending_approvals
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner)
                                            .remove(&approval_id);
                                        emit_ignoring_closed(
                                            &ctx,
                                            ControlEvent::ToolApprovalResolved { approval_id },
                                        )
                                        .await;
                                        match &decision {
                                            Some(ToolApprovalDecision::Approve) => {
                                                let audit = PermissionAuditEvent::new(
                                                    plan.conversation.project_id.clone(),
                                                    Some(conversation_id.clone()),
                                                    effective_mode,
                                                    perm_req.category,
                                                    tool_def.qualified_name.clone(),
                                                    perm_req.target_rel_path.clone(),
                                                    "allow",
                                                    ApprovalSource::UserExplicit,
                                                    risk_level,
                                                    binding.hash,
                                                    "Explicitly approved by user.",
                                                );
                                                record_and_emit_permission_audit(&ctx, audit).await;
                                                ctx.activity
                                                    .emit(
                                                        &task_id,
                                                        Some(&conversation_id),
                                                        AgentEventPayload::AgentResumed {
                                                            message: deterministic_status_for_tool(
                                                                &tool_def.name,
                                                            )
                                                            .to_owned(),
                                                        },
                                                    )
                                                    .await;
                                            }
                                            Some(ToolApprovalDecision::Deny { reason: deny_r }) => {
                                                denied_ledger.record_denial(&perm_req, &binding);
                                                let audit = PermissionAuditEvent::new(
                                                    plan.conversation.project_id.clone(),
                                                    Some(conversation_id.clone()),
                                                    effective_mode,
                                                    perm_req.category,
                                                    tool_def.qualified_name.clone(),
                                                    perm_req.target_rel_path.clone(),
                                                    "deny",
                                                    ApprovalSource::DeniedByUser,
                                                    risk_level,
                                                    binding.hash,
                                                    deny_r.clone().unwrap_or_else(|| {
                                                        "Denied by user.".to_owned()
                                                    }),
                                                );
                                                record_and_emit_permission_audit(&ctx, audit).await;
                                            }
                                            None => {}
                                        }
                                        decision
                                    }
                                },
                            };

                            let Some(decision) = decision else {
                                cancelled_during_tools = true;
                                break;
                            };
                            let was_denied = matches!(&decision, ToolApprovalDecision::Deny { .. });
                            if !was_denied {
                                ctx.event_bus
                                    .publish(LifecycleHookEvent::BeforeToolExecution {
                                        conversation_id: conversation_id.clone(),
                                        tool_call_id: call.id.clone(),
                                        tool_name: tool_def.qualified_name.clone(),
                                    });
                                emit_ignoring_closed(
                                    &ctx,
                                    ControlEvent::ToolActivityUpdated {
                                        conversation_id: conversation_id.clone(),
                                        tool_call_id: call.id.clone(),
                                        server_name: tool_def.server_name.clone(),
                                        tool_name: tool_def.name.clone(),
                                        action_summary: action_summary.clone(),
                                        phase: ToolActivityPhase::Running,
                                    },
                                )
                                .await;
                            }

                            let tool_started = Instant::now();
                            let mut created_artifact_path: Option<String> = None;
                            let mut created_artifact_summary: Option<String> = None;
                            let mut created_artifact_is_new = false;
                            let exec_res = match decision {
                                ToolApprovalDecision::Deny { reason } => ToolExecutionResult {
                                    tool_call_id: call.id.clone(),
                                    content: reason.unwrap_or_else(|| {
                                        "Tool execution denied by user.".to_owned()
                                    }),
                                    is_error: true,
                                },
                                ToolApprovalDecision::Approve => {
                                    let learn_blocked = ctx
                                        .harness_overrides
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .get(&conversation_id)
                                        .copied()
                                        == Some(HarnessId::Learn)
                                        && HarnessProfile::blocks_tool(
                                            HarnessId::Learn,
                                            &tool_def.qualified_name,
                                        );
                                    if learn_blocked {
                                        ToolExecutionResult {
                                            tool_call_id: call.id.clone(),
                                            content: format!(
                                                "Learn mode no-cheat policy blocked '{}'. Autonomous file mutations and destructive commands are disabled while learning — ask for a hint or switch out of Learn mode.",
                                                tool_def.qualified_name
                                            ),
                                            is_error: true,
                                        }
                                    } else if let Some(native_outcome) = ctx
                                        .deps
                                        .tool_registry
                                        .call_native(
                                            &tool_ctx,
                                            call.id.clone(),
                                            &tool_def.qualified_name,
                                            parsed_args.clone(),
                                            plan.cancel.clone(),
                                        )
                                        .await
                                    {
                                        match native_outcome {
                                            Ok(native_res) => {
                                                if let Some(edit) = native_res.staged_edit {
                                                    created_artifact_path =
                                                        Some(edit.rel_path.clone());
                                                    created_artifact_summary = Some(
                                                        if edit.description.trim().is_empty() {
                                                            "Staged for review".to_owned()
                                                        } else {
                                                            edit.description.clone()
                                                        },
                                                    );
                                                    created_artifact_is_new =
                                                        edit.original_content.is_empty();
                                                    ctx.activity
                                                        .emit(
                                                            &task_id,
                                                            Some(&conversation_id),
                                                            AgentEventPayload::ArtifactCreated {
                                                                artifact_id: edit
                                                                    .id
                                                                    .as_str()
                                                                    .to_owned(),
                                                                artifact_kind:
                                                                    ArtifactKind::StagedEdit,
                                                                title: edit.rel_path.clone(),
                                                                path: Some(edit.rel_path.clone()),
                                                                summary: edit.description.clone(),
                                                                is_partial: true,
                                                            },
                                                        )
                                                        .await;
                                                    if let Ok(mut res) =
                                                        Resource::new_workspace_file(
                                                            edit.project_id.clone(),
                                                            Some(conversation_id.clone()),
                                                            &edit.rel_path,
                                                            ResourceOrigin::AgentGenerated,
                                                            if edit.original_content.is_empty() {
                                                                ResourceLifecycleState::Created
                                                            } else {
                                                                ResourceLifecycleState::Modified
                                                            },
                                                        )
                                                    {
                                                        res.size_bytes = Some(
                                                            edit.proposed_content.len() as u64,
                                                        );
                                                        res.staged_edit_id = Some(edit.id.clone());
                                                        res.task_id = Some(task_id.clone());
                                                        if ctx
                                                            .deps
                                                            .resources
                                                            .upsert_resource(res.clone())
                                                            .await
                                                            .is_ok()
                                                        {
                                                            let presentation = if edit
                                                                .original_content
                                                                .is_empty()
                                                            {
                                                                FilePresentation::GeneratedArtifactCard
                                                            } else {
                                                                FilePresentation::ModifiedFileCard
                                                            };
                                                            let key = res
                                                                .rel_path
                                                                .clone()
                                                                .or_else(|| Some(res.name.clone()));
                                                            if let Some(existing) = turn_resource_refs
                                                                .iter_mut()
                                                                .find(|(id, pres, k)| {
                                                                    id == &res.id
                                                                        || (*pres
                                                                            != FilePresentation::InlineChip
                                                                            && k.is_some()
                                                                            && *k == key)
                                                                })
                                                            {
                                                                *existing = (
                                                                    res.id.clone(),
                                                                    presentation,
                                                                    key,
                                                                );
                                                            } else {
                                                                turn_resource_refs.push((
                                                                    res.id.clone(),
                                                                    presentation,
                                                                    key,
                                                                ));
                                                            }
                                                            emit_ignoring_closed(
                                                                &ctx,
                                                                ControlEvent::ResourceUpdated(res),
                                                            )
                                                            .await;
                                                        }
                                                    }
                                                    let norm_staged_key = edit
                                                        .rel_path
                                                        .trim()
                                                        .trim_start_matches("./")
                                                        .replace('\\', "/");
                                                    *staged_edit_counts
                                                        .entry(norm_staged_key.clone())
                                                        .or_insert(0) += 1;
                                                    let (superseded_ids, snapshot) = {
                                                        let mut edits =
                                                            ctx.staged_edits.lock().unwrap_or_else(
                                                                PoisonError::into_inner,
                                                            );
                                                        let mut removed = Vec::new();
                                                        edits.retain(|existing| {
                                                            let existing_key = existing
                                                                .rel_path
                                                                .trim()
                                                                .trim_start_matches("./")
                                                                .replace('\\', "/");
                                                            let supersede = existing.status
                                                                == StagedEditStatus::Pending
                                                                && existing.project_id
                                                                    == edit.project_id
                                                                && existing_key == norm_staged_key;
                                                            if supersede {
                                                                removed.push(existing.id.clone());
                                                            }
                                                            !supersede
                                                        });
                                                        edits.push(edit.clone());
                                                        (removed, edits.clone())
                                                    };
                                                    for old_id in &superseded_ids {
                                                        let _ = ctx
                                                            .deps
                                                            .staged_edits_repo
                                                            .delete_staged_edit(old_id)
                                                            .await;
                                                    }
                                                    let _ = ctx
                                                        .deps
                                                        .staged_edits_repo
                                                        .upsert_staged_edit(edit)
                                                        .await;
                                                    emit_ignoring_closed(
                                                        &ctx,
                                                        ControlEvent::StagedEditsUpdated(snapshot),
                                                    )
                                                    .await;
                                                } else if tool_def.name == "read_file"
                                                    && !native_res.result.is_error
                                                    && let Some(ref rel_path) = target_path_arg
                                                    && let Ok(res) = Resource::new_workspace_file(
                                                        plan.conversation.project_id.clone(),
                                                        Some(conversation_id.clone()),
                                                        rel_path,
                                                        ResourceOrigin::ProjectExisting,
                                                        ResourceLifecycleState::Existing,
                                                    )
                                                    && ctx
                                                        .deps
                                                        .resources
                                                        .upsert_resource(res.clone())
                                                        .await
                                                        .is_ok()
                                                {
                                                    let key = res
                                                        .rel_path
                                                        .clone()
                                                        .or_else(|| Some(res.name.clone()));
                                                    if !turn_resource_refs.iter().any(
                                                        |(id, pres, k)| {
                                                            id == &res.id
                                                                || (*pres
                                                                    == FilePresentation::InlineChip
                                                                    && k.is_some()
                                                                    && *k == key)
                                                        },
                                                    ) {
                                                        turn_resource_refs.push((
                                                            res.id.clone(),
                                                            FilePresentation::InlineChip,
                                                            key,
                                                        ));
                                                    }
                                                    emit_ignoring_closed(
                                                        &ctx,
                                                        ControlEvent::ResourceUpdated(res),
                                                    )
                                                    .await;
                                                }
                                                native_res.result
                                            }
                                            Err(ProviderError::Cancelled) => {
                                                cancelled_during_tools = true;
                                                break;
                                            }
                                            Err(err) => ToolExecutionResult {
                                                tool_call_id: call.id.clone(),
                                                content: format!("Native tool error: {err}"),
                                                is_error: true,
                                            },
                                        }
                                    } else if let Some(cfg) =
                                        server_configs.get(&tool_def.server_id).cloned()
                                    {
                                        match ctx
                                            .deps
                                            .mcp_client
                                            .call_tool(
                                                cfg,
                                                call.id.clone(),
                                                tool_def.name.clone(),
                                                parsed_args.clone(),
                                                plan.cancel.clone(),
                                            )
                                            .await
                                        {
                                            Ok(res) => res,
                                            Err(ProviderError::Cancelled) => {
                                                cancelled_during_tools = true;
                                                break;
                                            }
                                            Err(err) => ToolExecutionResult {
                                                tool_call_id: call.id.clone(),
                                                content: format!("Tool execution error: {err}"),
                                                is_error: true,
                                            },
                                        }
                                    } else {
                                        ToolExecutionResult {
                                            tool_call_id: call.id.clone(),
                                            content: format!(
                                                "MCP server '{}' is no longer configured.",
                                                tool_def.server_name
                                            ),
                                            is_error: true,
                                        }
                                    }
                                }
                            };
                            let tool_elapsed_ms = u64::try_from(tool_started.elapsed().as_millis())
                                .unwrap_or(u64::MAX);
                            total_tools_executed = total_tools_executed.saturating_add(1);
                            // Task 96410: Record verified tool & command outcomes in session evidence ledger
                            // and publish typed AfterToolExecution hook on the in-memory broadcast bus.
                            let tool_succeeded = !was_denied && !exec_res.is_error;
                            ctx.evidence_ledger
                                .record_tool_output(&call.id, tool_succeeded);
                            if tool_def.name == "run_command" && !was_denied {
                                let exit_code = if exec_res.is_error {
                                    exec_res
                                        .content
                                        .split("exit code ")
                                        .nth(1)
                                        .and_then(|s| {
                                            s.split(|c: char| !c.is_ascii_digit() && c != '-')
                                                .next()
                                        })
                                        .and_then(|n| n.parse::<i32>().ok())
                                        .unwrap_or(1)
                                } else {
                                    0
                                };
                                ctx.evidence_ledger
                                    .record_command_result(&call.id, exit_code);
                            }
                            // M13: Deterministic `erro -> correção` episodic candidate hook.
                            // Only fires when a previously failing tool recovers AND passes real
                            // `EvidenceVerifier::verify` against the workspace/ledger.
                            if !was_denied {
                                if !tool_succeeded {
                                    let short_err: String = exec_res
                                        .content
                                        .lines()
                                        .next()
                                        .unwrap_or("tool error")
                                        .chars()
                                        .take(160)
                                        .collect();
                                    if let Ok(mut map) = ctx.last_failed_tool_by_conv.lock() {
                                        map.insert(
                                            conversation_id.clone(),
                                            (tool_def.qualified_name.clone(), short_err),
                                        );
                                    }
                                } else {
                                    let prev_failure = ctx
                                        .last_failed_tool_by_conv
                                        .lock()
                                        .ok()
                                        .and_then(|mut map| map.remove(&conversation_id));
                                    if let Some((failed_tool, failed_err)) = prev_failure {
                                        let evidence = if tool_def.name == "run_command" {
                                            crate::state_store::EvidenceRef::CommandSuccess {
                                                command_id: call.id.clone(),
                                                exit_code: 0,
                                            }
                                        } else {
                                            crate::state_store::EvidenceRef::ToolOutput {
                                                tool_call_id: call.id.clone(),
                                            }
                                        };
                                        let verify_ctx =
                                            crate::state_store::EvidenceVerificationContext {
                                                project_root: tool_ctx.project_root.as_deref(),
                                                ledger: Some(ctx.evidence_ledger.as_ref()),
                                                task_id: conversation_id.as_str(),
                                            };
                                        if crate::state_store::EvidenceVerifier::verify(
                                            &evidence,
                                            &verify_ctx,
                                        )
                                        .is_ok()
                                        {
                                            let settings = ctx
                                                .settings_service
                                                .load()
                                                .await
                                                .unwrap_or_default();
                                            maybe_capture_verified_episodic(
                                                &ctx,
                                                settings.memory_capture_policy,
                                                plan.conversation.project_id.clone(),
                                                Some(conversation_id.clone()),
                                                &failed_tool,
                                                &failed_err,
                                                &tool_def.qualified_name,
                                                &call.id,
                                                evidence,
                                            )
                                            .await;
                                        }
                                    }
                                }
                            }
                            // Task 96410 §3E: Unify Work Agent artifact outputs into the same content-hashed
                            // staging/changes pipeline used by Coding Agent.
                            if tool_succeeded
                                && tool_def.qualified_name.starts_with("work__")
                                && (tool_def.name.starts_with("create_")
                                    || tool_def.name.starts_with("generate_")
                                    || tool_def.name == "export_artifact")
                                && created_artifact_path.is_none()
                                && let Some(out_path) = parsed_args
                                    .get("output_path")
                                    .or_else(|| parsed_args.get("target_rel_path"))
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            {
                                let content_hash = sha256_hex(exec_res.content.as_bytes());
                                let work_edit = StagedEdit {
                                    id: StagedEditId::new_ulid(),
                                    project_id: plan.conversation.project_id.clone(),
                                    conversation_id: Some(conversation_id.clone()),
                                    rel_path: out_path.to_owned(),
                                    description: format!(
                                        "Work artifact generated via {} (sha256: {}…)",
                                        tool_def.name,
                                        &content_hash[..12]
                                    ),
                                    original_sha256: None,
                                    original_content: String::new(),
                                    proposed_content: String::new(),
                                    unified_diff: String::new(),
                                    status: StagedEditStatus::Applied,
                                    created_at: unix_timestamp_secs(),
                                    backup_version_id: None,
                                    structural_diff_summary: Some(
                                        exec_res.content.chars().take(600).collect(),
                                    ),
                                };
                                let _ = ctx
                                    .deps
                                    .staged_edits_repo
                                    .upsert_staged_edit(work_edit.clone())
                                    .await;
                                let snapshot = {
                                    let mut edits = ctx
                                        .staged_edits
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    edits.push(work_edit);
                                    edits.clone()
                                };
                                emit_ignoring_closed(
                                    &ctx,
                                    ControlEvent::StagedEditsUpdated(snapshot),
                                )
                                .await;
                                created_artifact_path = Some(out_path.to_owned());
                                created_artifact_summary =
                                    Some(format!("Generated via {}", tool_def.name));
                                let artifact_rel = out_path.to_owned();
                                ctx.activity
                                    .emit(
                                        &task_id,
                                        Some(&conversation_id),
                                        AgentEventPayload::ArtifactCreated {
                                            artifact_id: new_ulid(),
                                            artifact_kind: ArtifactKind::Document,
                                            title: std::path::Path::new(&artifact_rel)
                                                .file_name()
                                                .and_then(|n| n.to_str())
                                                .unwrap_or(&artifact_rel)
                                                .to_owned(),
                                            path: Some(artifact_rel.clone()),
                                            summary: format!("Generated via {}", tool_def.name),
                                            is_partial: false,
                                        },
                                    )
                                    .await;
                                if let Ok(mut res) = Resource::new_workspace_file(
                                    plan.conversation.project_id.clone(),
                                    Some(conversation_id.clone()),
                                    &artifact_rel,
                                    ResourceOrigin::AgentGenerated,
                                    ResourceLifecycleState::Created,
                                ) {
                                    res.task_id = Some(task_id.clone());
                                    if ctx
                                        .deps
                                        .resources
                                        .upsert_resource(res.clone())
                                        .await
                                        .is_ok()
                                    {
                                        let key =
                                            res.rel_path.clone().or_else(|| Some(res.name.clone()));
                                        if let Some(existing) =
                                            turn_resource_refs.iter_mut().find(|(id, pres, k)| {
                                                id == &res.id
                                                    || (*pres != FilePresentation::InlineChip
                                                        && k.is_some()
                                                        && *k == key)
                                            })
                                        {
                                            *existing = (
                                                res.id.clone(),
                                                FilePresentation::GeneratedArtifactCard,
                                                key,
                                            );
                                        } else {
                                            turn_resource_refs.push((
                                                res.id.clone(),
                                                FilePresentation::GeneratedArtifactCard,
                                                key,
                                            ));
                                        }
                                        emit_ignoring_closed(
                                            &ctx,
                                            ControlEvent::ResourceUpdated(res),
                                        )
                                        .await;
                                    }
                                }
                            }
                            ctx.event_bus
                                .publish(LifecycleHookEvent::AfterToolExecution {
                                    conversation_id: conversation_id.clone(),
                                    tool_call_id: call.id.clone(),
                                    tool_name: tool_def.qualified_name.clone(),
                                    succeeded: tool_succeeded,
                                    elapsed_ms: tool_elapsed_ms,
                                });
                            // Task 59317 Phase 2: record concise sanitized tool/artifact observations
                            // (never dumps full tool payload; never interpreted as user preference).
                            {
                                let obs_settings =
                                    ctx.settings_service.load().await.unwrap_or_default();
                                if let Some(ref art_summary) = created_artifact_summary {
                                    spawn_lifecycle_observation(
                                        &ctx,
                                        obs_settings.memory_capture_policy,
                                        &obs_settings.memory_settings,
                                        crate::memory::ObservationEventType::ArtifactCreated,
                                        plan.conversation.project_id.clone(),
                                        Some(conversation_id.clone()),
                                        format!("conv:{conversation_id}:tool:{}", call.id),
                                        format!(
                                            "Artifact created via {}: {}",
                                            tool_def.qualified_name, art_summary
                                        ),
                                        serde_json::json!({ "tool": tool_def.qualified_name })
                                            .to_string(),
                                    );
                                }
                                let tool_summary = if was_denied || exec_res.is_error {
                                    let short_err: String =
                                        exec_res.content.chars().take(180).collect();
                                    format!(
                                        "Tool {} failed: {}",
                                        tool_def.qualified_name, short_err
                                    )
                                } else {
                                    format!(
                                        "Tool {} succeeded ({tool_elapsed_ms}ms)",
                                        tool_def.qualified_name
                                    )
                                };
                                spawn_lifecycle_observation(
                                    &ctx,
                                    obs_settings.memory_capture_policy,
                                    &obs_settings.memory_settings,
                                    if was_denied || exec_res.is_error {
                                        crate::memory::ObservationEventType::ToolExecutionFailed
                                    } else {
                                        crate::memory::ObservationEventType::ToolExecutionCompleted
                                    },
                                    plan.conversation.project_id.clone(),
                                    Some(conversation_id.clone()),
                                    format!("conv:{conversation_id}:tool:{}", call.id),
                                    tool_summary,
                                    serde_json::json!({
                                        "tool": tool_def.qualified_name,
                                        "succeeded": tool_succeeded
                                    })
                                    .to_string(),
                                );
                            }
                            if was_denied || exec_res.is_error {
                                ctx.activity
                                    .emit(
                                        &task_id,
                                        Some(&conversation_id),
                                        AgentEventPayload::ToolFailed {
                                            tool_call_id: call.id.clone(),
                                            tool_name: tool_def.name.clone(),
                                            error: exec_res.content.chars().take(240).collect(),
                                            duration_ms: Some(tool_elapsed_ms),
                                            recoverable: !was_denied,
                                        },
                                    )
                                    .await;
                            } else {
                                let result_summary: String = created_artifact_summary
                                    .unwrap_or_else(|| {
                                        exec_res
                                            .content
                                            .lines()
                                            .next()
                                            .unwrap_or_default()
                                            .chars()
                                            .take(140)
                                            .collect()
                                    });
                                let partial_result = partial_result_for_tool(
                                    &tool_def.name,
                                    &result_summary,
                                    created_artifact_path.or(target_path_arg),
                                    created_artifact_is_new,
                                );
                                ctx.activity
                                    .emit(
                                        &task_id,
                                        Some(&conversation_id),
                                        AgentEventPayload::ToolCompleted {
                                            tool_call_id: call.id.clone(),
                                            tool_name: tool_def.name.clone(),
                                            result_summary,
                                            duration_ms: Some(tool_elapsed_ms),
                                            partial_result,
                                        },
                                    )
                                    .await;
                            }
                            emit_ignoring_closed(
                                &ctx,
                                ControlEvent::ToolActivityUpdated {
                                    conversation_id: conversation_id.clone(),
                                    tool_call_id: call.id.clone(),
                                    server_name: tool_def.server_name.clone(),
                                    tool_name: tool_def.name.clone(),
                                    action_summary: action_summary.clone(),
                                    phase: if was_denied {
                                        ToolActivityPhase::Denied
                                    } else if exec_res.is_error {
                                        ToolActivityPhase::Failed
                                    } else {
                                        ToolActivityPhase::Completed
                                    },
                                },
                            )
                            .await;
                            if !was_denied {
                                decision_coordinator.adaptive.record_tool_outcome(
                                    &tool_def.qualified_name,
                                    !exec_res.is_error,
                                );
                                accepted_tool_tracker.record_accepted_execution(
                                    &call.id,
                                    &tool_def.qualified_name,
                                    &parsed_args,
                                );
                                prior_tool_names.push(tool_def.name.clone());
                                recovery_controller.reset_for_new_step();
                                let action_rec = ExecutedActionRecord {
                                    tool_name: tool_def.name.clone(),
                                    target_paths: extract_argument_paths(&parsed_args),
                                    mutating: !matches!(safety_class, ToolSafetyClass::ReadOnly),
                                    succeeded: !exec_res.is_error,
                                    plan_step_id: None,
                                };
                                {
                                    let mut actions_map = ctx
                                        .executed_actions
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    let list =
                                        actions_map.entry(conversation_id.clone()).or_default();
                                    list.push(action_rec);
                                    if list.len() > 128 {
                                        let excess = list.len() - 128;
                                        list.drain(0..excess);
                                    }
                                }
                                if let Some(mut goal) = active_goal {
                                    if let Some(sub) = goal.subgoal_stack.last_mut() {
                                        sub.steps_taken = sub.steps_taken.saturating_add(1);
                                        let _ = ctx
                                            .deps
                                            .goal_contracts
                                            .upsert_goal_contract(goal.clone())
                                            .await;
                                    }
                                    emit_goal_contract_snapshot(&ctx, &conversation_id, Some(goal))
                                        .await;
                                }
                            }
                            (
                                exec_res,
                                tool_def.name,
                                tool_def.server_name,
                                action_summary,
                            )
                        }
                    }
                };

            let tool_now = unix_timestamp_secs();
            let tool_msg = Message {
                id: MessageId::new_ulid(),
                conversation_id: conversation_id.clone(),
                parent_id: chain_parent.clone(),
                role: MessageRole::Tool,
                content: result.content,
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: None,
                model_id: None,
                error_code: None,
                error_message: None,
                usage: None,
                metadata: serde_json::json!({
                    "tool_call_id": result.tool_call_id,
                    "tool_name": display_tool_name,
                    "server_name": display_server_name,
                    "action_summary": display_action_summary,
                    "is_error": result.is_error,
                }),
                created_at: tool_now,
                completed_at: Some(tool_now),
            };
            if let Err(err) = ctx
                .deps
                .conversations
                .append_message(tool_msg.clone())
                .await
            {
                final_terminal_event = Some(ControlEvent::GenerationFailed {
                    conversation_id: conversation_id.clone(),
                    message_id: message_id.clone(),
                    error: err.to_string(),
                });
                cancelled_during_tools = true;
                break;
            }
            emit_ignoring_closed(
                &ctx,
                ControlEvent::MessagePersisted {
                    conversation_id: conversation_id.clone(),
                    message: tool_msg.clone(),
                },
            )
            .await;
            chain_parent = Some(tool_msg.id.clone());
            current_branch.push(tool_msg);
        }

        if cancelled_during_tools {
            if final_terminal_event.is_none() {
                final_terminal_event = Some(ControlEvent::GenerationStopped {
                    conversation_id: conversation_id.clone(),
                    message_id,
                });
            }
            break;
        }
        next_parent_id = chain_parent;
    }

    let Some(terminal_event) = final_terminal_event else {
        guard.release();
        return;
    };

    if activity_started {
        let elapsed_ms = u64::try_from(turn_started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let terminal_activity = match &terminal_event {
            ControlEvent::GenerationCompleted { .. } => AgentEventPayload::AgentCompleted {
                summary: if total_tools_executed > 0 {
                    format!(
                        "Completed ({} tool {})",
                        total_tools_executed,
                        if total_tools_executed == 1 {
                            "action"
                        } else {
                            "actions"
                        }
                    )
                } else {
                    "Completed".to_owned()
                },
                duration_ms: Some(elapsed_ms),
            },
            ControlEvent::GenerationStopped { .. } => AgentEventPayload::AgentCancelled {
                reason: "Stopped by user".to_owned(),
                interrupted_by_restart: false,
            },
            ControlEvent::GenerationFailed { error, .. } => AgentEventPayload::AgentFailed {
                error_code: Some("generation_failed".to_owned()),
                error: error.clone(),
                recoverable: true,
            },
            _ => AgentEventPayload::AgentCompleted {
                summary: "Completed".to_owned(),
                duration_ms: Some(elapsed_ms),
            },
        };
        ctx.activity
            .emit(&task_id, Some(&conversation_id), terminal_activity)
            .await;
    }

    let emitted_ok = match ctx.control_tx.reserve().await {
        Ok(permit) => {
            guard.release();
            permit.send(terminal_event);
            ctx.repaint.request_repaint();
            true
        }
        Err(_) => {
            guard.release();
            false
        }
    };

    if emitted_ok {
        if let (Some(message_id), Some(stats)) = (last_message_id, last_completion_stats) {
            emit_ignoring_closed(
                &ctx,
                ControlEvent::GenerationStatsUpdated {
                    conversation_id: conversation_id.clone(),
                    message_id,
                    stats,
                },
            )
            .await;
        }
        emit_conversations_list(&ctx).await;
    }
}

#[expect(clippy::too_many_arguments)]
async fn run_persisted_chat_turn_inner(
    ctx: &RuntimeCtx,
    conversation: &ConversationRecord,
    message_id: &MessageId,
    provider_id: &ProviderId,
    provider: &Arc<dyn AiProvider>,
    model_id: &ModelId,
    prompt_branch: &[Message],
    assistant_prefill: Option<String>,
    tool_choice_override: Option<ToolChoiceMode>,
    reliability_traces: &[ContextTraceEntry],
    recovery_attempt: u8,
    cancel: &CancellationToken,
    live_snapshot: Option<&Arc<StdMutex<Option<LiveStreamSnapshot>>>>,
    accumulated_content: &mut String,
    accumulated_reasoning: &mut String,
    accumulated_tool_calls: &mut Vec<ToolCall>,
    sse_usage: &mut Option<TokenUsage>,
) -> PersistedStreamOutcome {
    if cancel.is_cancelled() {
        return PersistedStreamOutcome::Stopped;
    }

    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let active_other_models =
        active_models_for_provider(&ctx.active_streams, provider_id, Some(&conversation.id));

    let load_options = resolve_effective_load_options(
        ctx,
        provider_id,
        provider,
        model_id,
        LoadOptions::default(),
    )
    .await;

    let ensure_res = ctx
        .model_service
        .ensure_model_loaded_with_hook(
            provider,
            model_id,
            load_options.clone(),
            settings.model_load_policy,
            settings.auto_unload_on_switch,
            &active_other_models,
            cancel.clone(),
            || notify_model_loading(ctx, provider_id, model_id),
        )
        .await;

    match ensure_res {
        Ok(ModelEnsureOutcome::AlreadyReady) => {}
        Ok(ModelEnsureOutcome::Loaded { unloaded_models }) => {
            emit_model_switch_events(
                ctx,
                provider_id,
                model_id,
                Ok(ModelEnsureOutcome::Loaded { unloaded_models }),
            )
            .await;
        }
        Err(err) => {
            if cancel.is_cancelled()
                || matches!(err, ModelSwitchError::Provider(ProviderError::Cancelled))
            {
                return PersistedStreamOutcome::Stopped;
            }
            let code = match &err {
                ModelSwitchError::Provider(p) => error_code_for_provider_error(p),
                ModelSwitchError::LoadFailed { cause, .. } => error_code_for_provider_error(cause),
                ModelSwitchError::UnloadFailed(p) => error_code_for_provider_error(p),
                ModelSwitchError::ActiveStreamConflict { .. }
                | ModelSwitchError::UnloadConflict { .. } => "active_stream_conflict",
                ModelSwitchError::ManualLoadRequired { .. } => "manual_load_required",
            };
            let message = err.to_string();
            emit_model_switch_events(ctx, provider_id, model_id, Err(err)).await;
            return PersistedStreamOutcome::Failed { code, message };
        }
    }

    if cancel.is_cancelled() {
        return PersistedStreamOutcome::Stopped;
    }

    let (mut caps, per_model_sampling) =
        resolve_effective_model_context(ctx, provider_id, model_id).await;
    clamp_capabilities_to_loaded_context(&mut caps, load_options.ctx_size);
    let bound_assistant = if let Some(ref aid) = conversation.assistant_id {
        ctx.deps
            .assistants
            .get_assistant(&AssistantId::new(aid.clone()))
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let mut params = resolve_sampling_params(
        &conversation.params,
        bound_assistant.as_ref().map(|a| &a.params),
        per_model_sampling.as_ref(),
        &settings.default_sampling,
        caps,
    );

    let bound_project = if let Some(ref pid) = conversation.project_id {
        ctx.deps.projects.get_project(pid).await.ok().flatten()
    } else {
        None
    };
    let project_system_prompt = bound_project
        .as_ref()
        .map(ProjectRecord::effective_system_prompt)
        .unwrap_or_default();

    let effective_system = if !conversation.system_prompt.trim().is_empty() {
        conversation.system_prompt.as_str()
    } else if !project_system_prompt.trim().is_empty() {
        project_system_prompt.as_str()
    } else if let Some(a) = bound_assistant
        .as_ref()
        .filter(|a| !a.system_prompt.trim().is_empty())
    {
        a.system_prompt.as_str()
    } else {
        settings.default_system_prompt.as_str()
    };
    let mut images_by_message: HashMap<MessageId, Vec<ImagePart>> = HashMap::new();
    let mut docs_by_message: HashMap<MessageId, Vec<DocumentPart>> = HashMap::new();
    match ctx
        .deps
        .conversations
        .list_conversation_attachments(&conversation.id)
        .await
    {
        Ok(attachments) if !attachments.is_empty() => {
            let branch_ids: HashSet<&MessageId> = prompt_branch.iter().map(|m| &m.id).collect();
            let active_attachments: Vec<ImageAttachment> = attachments
                .into_iter()
                .filter(|(mid, _)| branch_ids.contains(mid))
                .flat_map(|(_, list)| list)
                .collect();
            if !active_attachments.is_empty() {
                let has_images = active_attachments
                    .iter()
                    .any(|att| is_image_mime(&att.mime_type));
                if has_images && caps.supports_vision != CapabilitySupport::Supported {
                    return PersistedStreamOutcome::Failed {
                        code: "vision_unsupported",
                        message: vision_unsupported_message(model_id),
                    };
                }
                for att in active_attachments {
                    let bytes = match ctx.deps.blobs.read_blob(&att.rel_path).await {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            return PersistedStreamOutcome::Failed {
                                code: "attachment_read_failed",
                                message: format!(
                                    "failed to read attachment '{}': {err}",
                                    att.filename
                                ),
                            };
                        }
                    };
                    if is_image_mime(&att.mime_type) {
                        images_by_message
                            .entry(att.message_id)
                            .or_default()
                            .push(ImagePart {
                                mime_type: att.mime_type,
                                bytes,
                            });
                    } else {
                        match ctx
                            .deps
                            .blobs
                            .extract_document_text(att.mime_type.clone(), bytes)
                            .await
                        {
                            Ok(text) => {
                                docs_by_message.entry(att.message_id).or_default().push(
                                    DocumentPart {
                                        filename: att.filename,
                                        mime_type: att.mime_type,
                                        text,
                                    },
                                );
                            }
                            Err(err) => {
                                return PersistedStreamOutcome::Failed {
                                    code: "attachment_extract_failed",
                                    message: format!(
                                        "failed to extract text from '{}': {err}",
                                        att.filename
                                    ),
                                };
                            }
                        }
                    }
                }
            }
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(
                conversation_id = %conversation.id,
                error = %err,
                "failed to query conversation attachments"
            );
        }
    }

    let latest_user_query = prompt_branch
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::User && !m.content.trim().is_empty())
        .map(|m| m.content.as_str())
        .unwrap_or("");

    let mut context_cfg =
        ContextBudgetConfig::for_context_length(caps.context_length, params.max_tokens)
            .with_model_id(model_id.as_str());
    if recovery_attempt > 0 {
        context_cfg = context_cfg.compacted_for_recovery(recovery_attempt);
    }

    let tool_ctx = resolve_tool_ctx_for_conversation(ctx, conversation).await;
    let mut tools = if caps.supports_tools == CapabilitySupport::Supported {
        active_unified_tools_for_turn(ctx, &tool_ctx).await
    } else {
        Vec::new()
    };
    if !settings.web_search_enabled {
        tools.retain(|t| !t.qualified_name.starts_with("web__"));
    }

    // Task 96410 Phase 2: Deterministic Harness Routing & tool schema cap (<= 6–8 for <= 8B models).
    let explicit_harness = ctx
        .harness_overrides
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&conversation.id)
        .copied();
    let attachment_exts: Vec<String> = docs_by_message
        .values()
        .flat_map(|docs| docs.iter())
        .filter_map(|doc| {
            Path::new(&doc.filename)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
        })
        .collect();
    let active_harness_id = select_harness_deterministic(
        explicit_harness,
        latest_user_query,
        bound_project.is_some(),
        &attachment_exts,
        settings.web_search_enabled,
    );
    let active_harness = HarnessProfile::for_id(active_harness_id);
    let compat_profile = ctx.model_compat_registry.resolve(model_id.as_str());
    let active_plan_for_turn = ctx
        .deps
        .plans
        .get_active_plan_for_session(&conversation.id)
        .await
        .ok()
        .flatten();
    if !tools.is_empty() {
        if active_harness_id != HarnessId::Chat {
            tools = filter_tools_for_harness(
                &tools,
                &active_harness,
                compat_profile.recommended_max_tools,
                active_plan_for_turn.is_some(),
            );
        } else {
            // Avoid polluting casual Chat/MCP requests with Learn tools, or atomic DAG mutation
            // tools when no multi-step execution plan is active.
            tools.retain(|tool| {
                !tool.qualified_name.starts_with("learn__")
                    && (active_plan_for_turn.is_some()
                        || !tool.qualified_name.starts_with("task__"))
            });
        }
    }
    sort_tools_deterministically(&mut tools);
    emit_ignoring_closed(
        ctx,
        ControlEvent::HarnessSelected {
            conversation_id: conversation.id.clone(),
            harness: active_harness_id,
            explicit: explicit_harness.is_some(),
        },
    )
    .await;

    let has_coding_tools = tools
        .iter()
        .any(|t| t.qualified_name.starts_with("coding__"));
    let has_web_tools =
        settings.web_search_enabled && tools.iter().any(|t| t.qualified_name.starts_with("web__"));

    let active_goal = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation.id)
        .await
        .ok()
        .flatten();

    // Small-Model Optimization & Adaptive Skill Orchestration Engine (M9 Extension):
    // 1. Deterministic task classification & model-aware execution profile.
    let task_classification = classify_task(
        latest_user_query,
        bound_project.is_some(),
        !images_by_message.is_empty() || !docs_by_message.is_empty(),
        &tools,
    );
    let model_profile =
        ModelProfileRegistry::with_builtin_defaults().resolve(model_id.as_str(), Some(&caps));

    // 2. Adaptive Skill selection, dependency/conflict resolution, progressive loading & composition.
    let disk_skills = load_resolved_skills(ctx, bound_project.as_ref().map(|p| &p.id))
        .await
        .unwrap_or_default();
    let disk_manifests = ctx
        .deps
        .skill_store
        .discover_skill_manifests(&disk_skills)
        .await
        .unwrap_or_default();
    let (available_skills, skill_manifests) =
        crate::builtin_skills::merge_skills_with_builtins(disk_skills, disk_manifests);
    let historical_stats = ctx
        .deps
        .working_memory
        .list_skill_stats()
        .await
        .unwrap_or_default();
    let available_capabilities: HashSet<String> = tools
        .iter()
        .flat_map(|t| {
            [
                t.name.to_ascii_lowercase(),
                t.qualified_name.to_ascii_lowercase(),
            ]
        })
        .collect();
    let skill_token_budget = ((context_cfg.input_budget_tokens()
        * usize::from(model_profile.skill_context_share_pct))
        / 100)
        .clamp(400, 2_500);
    let mut skill_doc_formats = attachment_exts.clone();
    if skill_doc_formats.is_empty() {
        let lower_q = latest_user_query.to_ascii_lowercase();
        for ext in ["xlsx", "csv", "docx", "pptx", "pdf"] {
            let needle = format!(".{ext}");
            if lower_q.contains(&needle) {
                skill_doc_formats.push(ext.to_owned());
            }
        }
    }
    let selection_policy = SkillSelectionPolicy {
        max_active_skills: model_profile.max_active_skills,
        token_budget: skill_token_budget,
        pinned_slugs: settings.pinned_skills.clone(),
        harness_id: Some(active_harness_id.as_str().to_owned()),
        document_formats: skill_doc_formats,
        ..SkillSelectionPolicy::default()
    };
    let skill_selection = select_and_resolve_skills(
        &available_skills,
        &skill_manifests,
        bound_project.as_ref().map(|p| &p.id),
        latest_user_query,
        &task_classification,
        model_id.as_str(),
        &available_capabilities,
        &historical_stats,
        &selection_policy,
        context_cfg.tokenizer_profile,
    );
    let mut progressive_loader = ProgressiveSkillLoader::new();
    let ref_budget = (skill_token_budget / 2).max(256);
    let (loaded_skill_refs, _ref_notes) = progressive_loader
        .load_references_within_budget(
            ctx.deps.skill_store.as_ref(),
            &skill_selection.selected,
            ref_budget,
            4096,
            context_cfg.tokenizer_profile,
        )
        .await;
    let skill_composition = compose_skills(
        &skill_selection.selected,
        &loaded_skill_refs,
        skill_token_budget,
        context_cfg.tokenizer_profile,
    );

    // 3. Load optional persisted Structured Working Memory & compose adaptive prefix-stable prompt.
    let active_working_memory = ctx
        .deps
        .working_memory
        .get_working_memory(&conversation.id)
        .await
        .ok()
        .flatten();
    let active_phase = active_working_memory
        .as_ref()
        .map(|wm| wm.current_phase)
        .unwrap_or_else(|| {
            if active_goal.as_ref().is_some_and(|g| g.plan_mode) {
                ExecutionPhase::Plan
            } else {
                ExecutionPhase::Understand
            }
        });
    let workspace_root_str = tool_ctx
        .project_root
        .as_ref()
        .map(|p| p.display().to_string());
    // M13 / Task 59317: Recall bounded durable memories & active decisions (never called in TemporaryChat).
    // Uses optional non-evicting vector retrieval (same-provider embedding model only, bounded
    // 1.5s timeout) with transparent FTS5-only fallback, explicit authority precedence, and full
    // per-turn ContextTraceEntry observability.
    let (memory_context_block, memory_traces) = {
        let now_mem = unix_timestamp_secs();
        let mut mem_hits = ctx
            .deps
            .memory_repo
            .search_memories_fts(
                bound_project.as_ref().map(|p| &p.id),
                latest_user_query,
                now_mem,
                20,
            )
            .await
            .unwrap_or_default();
        // Always include standing Global preferences and pinned in-scope memories so durable
        // personal preferences (e.g., preferred name / response language) are recalled even when
        // the current user query shares no lexical FTS5 tokens with them.
        let recall_scope = match bound_project.as_ref() {
            Some(proj) => MemoryScopeFilter::GlobalAndProject(proj.id.clone()),
            None => MemoryScopeFilter::GlobalOnly,
        };
        let standing_memories = ctx
            .deps
            .memory_repo
            .list_memories(&recall_scope, None, false, now_mem, 20)
            .await
            .unwrap_or_default();
        let mut seen_mem_ids: std::collections::HashSet<MemoryId> =
            mem_hits.iter().map(|m| m.id.clone()).collect();
        for rec in standing_memories {
            if (rec.kind == MemoryKind::Global || rec.pinned) && seen_mem_ids.insert(rec.id.clone())
            {
                mem_hits.push(rec);
            }
        }
        let dec_hits = if let Some(ref proj) = bound_project {
            ctx.deps
                .memory_repo
                .search_decisions_fts(&proj.id, latest_user_query, 10)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if mem_hits.is_empty() && dec_hits.is_empty() {
            (None, Vec::new())
        } else {
            let mut lex_order: Vec<String> =
                mem_hits.iter().map(|m| memory_vector_id(&m.id)).collect();
            lex_order.extend(dec_hits.iter().map(|d| decision_vector_id(&d.id)));
            let installed_embed = resolve_installed_embedding_model(ctx, Some(provider_id))
                .filter(|(pid, _)| pid == provider_id)
                .map(|(_, mid)| mid);
            let vector_order =
                if installed_embed.is_some() && provider.as_embedding_provider().is_some() {
                    match tokio::time::timeout(
                        Duration::from_millis(1500),
                        crate::memory::search_memory_vector_order(
                            ctx.deps.vector_store.as_ref(),
                            provider.as_embedding_provider(),
                            installed_embed.as_ref(),
                            bound_project.as_ref().map(|p| &p.id),
                            latest_user_query,
                            10,
                            cancel.clone(),
                        ),
                    )
                    .await
                    {
                        Ok(Ok(order)) => order,
                        _ => Vec::new(),
                    }
                } else {
                    Vec::new()
                };
            let selected = crate::memory::fuse_and_select_memories_with_context(
                mem_hits,
                dec_hits,
                &lex_order,
                &vector_order,
                Some(latest_user_query),
                now_mem,
                MAX_INJECTED_MEMORIES,
            );
            let rendered = format_memory_context_block(
                &selected,
                MEMORY_PROMPT_TOKEN_BUDGET,
                context_cfg.tokenizer_profile,
            );
            if rendered.is_empty() {
                (None, Vec::new())
            } else {
                let mut traces = Vec::with_capacity(selected.len());
                let mut used_ids = Vec::new();
                for item in &selected {
                    match item {
                        crate::memory::MemoryRetrievalItem::Memory {
                            record,
                            rrf_score,
                            lexical_rank,
                            vector_rank,
                        } => {
                            used_ids.push(record.id.clone());
                            traces.push(ContextTraceEntry {
                                category: "memory".to_owned(),
                                label: format!(
                                    "mem:{} ({} · {} · {})",
                                    &record.id.as_str()[..record.id.as_str().len().min(8)],
                                    record.origin.as_str(),
                                    record.category.as_str(),
                                    record.title
                                ),
                                tokens: estimate_tokens(&record.content),
                                disposition: ContextItemDisposition::Included,
                                reason: format!(
                                    "tier={}, rrf={rrf_score:.4}, lex={lexical_rank:?}, vec={vector_rank:?}",
                                    item.authority_tier().as_str()
                                ),
                            });
                        }
                        crate::memory::MemoryRetrievalItem::Decision {
                            record,
                            rrf_score,
                            lexical_rank,
                            vector_rank,
                        } => {
                            traces.push(ContextTraceEntry {
                                category: "memory".to_owned(),
                                label: format!(
                                    "dec:{} (active · {})",
                                    &record.id.as_str()[..record.id.as_str().len().min(8)],
                                    record.title
                                ),
                                tokens: estimate_tokens(&record.summary),
                                disposition: ContextItemDisposition::Included,
                                reason: format!(
                                    "tier=active_decision, rrf={rrf_score:.4}, lex={lexical_rank:?}, vec={vector_rank:?}"
                                ),
                            });
                        }
                    }
                }
                let _ = ctx
                    .deps
                    .memory_repo
                    .record_memory_access(used_ids, now_mem)
                    .await;
                (Some(rendered), traces)
            }
        }
    };
    let prompt_bundle = compose_adaptive_prompt(&AdaptivePromptInput {
        base_system_prompt: effective_system,
        goal_contract: active_goal.as_ref(),
        skill_composition: if skill_composition.rendered_block.is_empty() {
            None
        } else {
            Some(&skill_composition)
        },
        classification: &task_classification,
        phase: active_phase,
        working_memory: active_working_memory.as_ref(),
        conciseness: model_profile.instruction_style,
        required_output_format: None,
        has_coding_tools,
        has_web_tools,
        workspace_root_label: workspace_root_str.as_deref(),
        prompt_token_budget: (context_cfg.input_budget_tokens() / 2).max(1_024),
        tokenizer: context_cfg.tokenizer_profile,
        memory_context_block: memory_context_block.as_deref(),
    });

    let is_agentic_or_structured_turn = has_coding_tools
        || has_web_tools
        || active_goal.is_some()
        || active_working_memory.is_some()
        || bound_project.is_some()
        || !skill_selection.selected.is_empty()
        || memory_context_block.is_some();
    let mut effective_system_final =
        if !is_agentic_or_structured_turn || prompt_bundle.task_volatile_block.is_empty() {
            prompt_bundle.persistent_prefix.clone()
        } else if prompt_bundle.persistent_prefix.is_empty() {
            prompt_bundle.task_volatile_block.clone()
        } else {
            format!(
                "{}\n\n{}",
                prompt_bundle.persistent_prefix, prompt_bundle.task_volatile_block
            )
        };
    // Task 96410: Inject compact Harness guidance & active ExecutionPlan DAG summary automatically
    // (eliminates `task.get_state` tool calls and keeps context tight for <= 8B models).
    if active_harness_id != HarnessId::Chat {
        if !effective_system_final.is_empty() {
            effective_system_final.push_str("\n\n");
        }
        effective_system_final.push_str(&active_harness.prompt_template);
    }
    if let Some(ref exec_plan) = active_plan_for_turn {
        let plan_summary = ExecutionStateEngine::render_plan_prompt_summary(
            exec_plan,
            320,
            context_cfg.tokenizer_profile,
        );
        if !effective_system_final.is_empty() {
            effective_system_final.push_str("\n\n");
        }
        effective_system_final.push_str(&plan_summary);
    }
    ctx.event_bus
        .publish(LifecycleHookEvent::BeforeModelRequest {
            conversation_id: conversation.id.clone(),
            harness: active_harness_id,
            active_tool_count: tools.len(),
            estimated_prompt_tokens: estimate_tokens(&effective_system_final),
        });

    // M10.6b Adaptive Attachment Ingestion: choose DirectInclusion, ExtractedText,
    // ChunkedSelectiveRetrieval, or SummaryOnly based on document size and remaining budget.
    let mut attachment_traces: Vec<ContextTraceEntry> = Vec::new();
    if !skill_composition.conflicts.is_empty() {
        attachment_traces.push(ContextTraceEntry {
            category: "skill_conflict".to_owned(),
            label: format!("{} conflict notice(s)", skill_composition.conflicts.len()),
            tokens: 0,
            disposition: ContextItemDisposition::Included,
            reason: "Resolved under SystemPolicy > GoalContract > User > Skill hierarchy."
                .to_owned(),
        });
    }
    if let Some(ref tpl_id) = prompt_bundle.template_used {
        attachment_traces.push(ContextTraceEntry {
            category: "small_model_profile".to_owned(),
            label: format!("{} · {}", model_profile.profile_id, tpl_id),
            tokens: prompt_bundle.total_estimated_tokens,
            disposition: ContextItemDisposition::Included,
            reason: format!(
                "Adaptive orchestration for {:?} ({:?} complexity).",
                task_classification.task_type, task_classification.complexity
            ),
        });
    }
    let doc_budget_hint = context_cfg.input_budget_tokens();
    for docs in docs_by_message.values_mut() {
        for doc in docs.iter_mut() {
            let adapted = ingest_document_adaptively(
                &doc.filename,
                &doc.text,
                latest_user_query,
                doc_budget_hint,
                context_cfg.tokenizer_profile,
            );
            doc.text = adapted.content;
            attachment_traces.push(ContextTraceEntry {
                category: "attachment".to_owned(),
                label: format!("{} ({})", doc.filename, adapted.strategy.label()),
                tokens: adapted.estimated_tokens,
                disposition: if matches!(
                    adapted.strategy,
                    crate::context::AttachmentIngestionStrategy::DirectInclusion
                        | crate::context::AttachmentIngestionStrategy::ExtractedText
                ) {
                    ContextItemDisposition::Included
                } else {
                    ContextItemDisposition::Compressed
                },
                reason: format!(
                    "Adaptive ingestion selected {} ({}/{} chunks).",
                    adapted.strategy.label(),
                    adapted.selected_chunks,
                    adapted.total_chunks
                ),
            });
        }
    }

    let mut raw_messages = build_chat_messages_with_attachments(
        &effective_system_final,
        prompt_branch,
        &images_by_message,
        &docs_by_message,
    );
    // M10.6b Context-Aware Tool Output Limits + M10.6a Trust Boundaries on outgoing tool outputs
    // (preserving full raw outputs inside SQLite).
    for msg in &mut raw_messages {
        if msg.role == MessageRole::Tool && !msg.content.trim().is_empty() {
            let (bounded, was_bounded) = bound_tool_output_for_budget(
                &msg.content,
                context_cfg.input_budget_tokens(),
                context_cfg.tokenizer_profile,
            );
            if was_bounded {
                msg.content = bounded;
            }
            let label = msg.tool_call_id.as_deref().unwrap_or("tool");
            let isolated = wrap_untrusted_content(TrustSource::ToolOutput, label, &msg.content);
            if active_goal.is_some() || !isolated.flagged_directives.is_empty() {
                msg.content = isolated.wrapped_content;
            }
        }
    }

    let rag_chunks = if let Some(ref project) = bound_project
        && !latest_user_query.trim().is_empty()
    {
        let lexical = ctx
            .deps
            .projects
            .search_project_chunks(&project.id, latest_user_query, 8)
            .await
            .unwrap_or_default();
        let installed_embed = resolve_installed_embedding_model(ctx, Some(provider_id))
            .filter(|(pid, _)| pid == provider_id)
            .map(|(_, mid)| mid);
        let installed_rerank = resolve_installed_rerank_model(ctx, provider_id).map(|(mid, _)| mid);
        let scope_key = format!("project:{}", project.id);
        let retriever = HybridRetriever::new(Arc::clone(&ctx.deps.vector_store));
        let retrieval_fut = retriever.retrieve_project_chunks_with_rerank(
            &scope_key,
            latest_user_query,
            lexical.clone(),
            provider.as_embedding_provider(),
            installed_embed.as_ref(),
            provider.as_rerank_provider(),
            installed_rerank.as_ref(),
            4,
            cancel.clone(),
        );
        match tokio::time::timeout(Duration::from_secs(3), retrieval_fut).await {
            Ok(hits) => hits,
            Err(_) => lexical.into_iter().take(4).collect(),
        }
    } else {
        Vec::new()
    };

    let (messages, mut context_report) = assemble_context_adaptive(
        raw_messages,
        &rag_chunks,
        &tools,
        latest_user_query,
        &context_cfg,
    );
    let mut critical_facts: Vec<String> = Vec::new();
    if let Some(ref goal) = active_goal {
        critical_facts.push(goal.objective.clone());
        critical_facts.extend(goal.constraints.iter().cloned());
    }
    let raw_for_quality = context_report
        .estimated_prompt_tokens
        .max(context_report.category_tokens.total_prompt_tokens());
    let mut quality = evaluate_context_quality(
        &messages,
        &critical_facts,
        raw_for_quality,
        context_report.estimated_prompt_tokens,
        context_report.quality.prefix_cache_stable,
        context_report.quality.prefix_fingerprint,
        context_report.category_tokens.output_reserve,
    );
    quality.overflow_recovery_attempts = recovery_attempt;
    context_report.quality = quality;
    context_report.trace.extend(attachment_traces);
    context_report.trace.extend(memory_traces);
    context_report
        .trace
        .extend(reliability_traces.iter().cloned());
    let output_reserve = u32::try_from(context_report.category_tokens.output_reserve)
        .unwrap_or(u32::MAX)
        .max(1);
    params.max_tokens = Some(
        params
            .max_tokens
            .map_or(output_reserve, |configured| configured.min(output_reserve))
            .max(1),
    );
    for item in &skill_selection.selected {
        context_report.trace.push(ContextTraceEntry {
            category: "skill".to_owned(),
            label: format!(
                "@{} ({}, {:?})",
                item.skill.slug,
                item.skill.scope.label(),
                item.load_level
            ),
            tokens: item
                .manifest
                .estimated_tokens
                .unwrap_or_else(|| estimate_tokens(&item.skill.body)),
            disposition: ContextItemDisposition::Included,
            reason: item.reason.clone(),
        });
    }
    let user_turns = prompt_branch
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .count()
        .max(1);
    context_report.turn_index = u32::try_from(user_turns).unwrap_or(u32::MAX);
    context_report.created_at = unix_timestamp_secs();
    let context_budget_failure = context_budget_error(&context_report);

    tracing::debug!(
        conversation_id = %conversation.id,
        turn = context_report.turn_index,
        profile = context_report.profile.label(),
        budget = context_report.budget_tokens,
        est_tokens = context_report.estimated_prompt_tokens,
        remaining = context_report.remaining_budget_tokens,
        tools_tokens = context_report.category_tokens.tools_schema,
        active_skills = skill_selection.selected.len(),
        pruned_tools = context_report.pruned_tool_messages,
        compressed = context_report.compressed_messages,
        retrieved = context_report.retrieved_historical_messages,
        rag_chunks = context_report.injected_rag_chunks,
        dedup_chunks = context_report.deduplicated_chunks,
        "context engine assembled prompt"
    );
    if context_budget_failure.is_some() {
        tracing::warn!(
            conversation_id = %conversation.id,
            budget = context_report.budget_tokens,
            est_tokens = context_report.estimated_prompt_tokens,
            system_tokens = context_report.category_tokens.system_and_project,
            tools_tokens = context_report.category_tokens.tools_schema,
            rag_tokens = context_report.category_tokens.rag_context,
            history_tokens = context_report.category_tokens.recent_history,
            output_reserve = context_report.category_tokens.output_reserve,
            "context preflight budget exceeded even after hard-fit compaction"
        );
    }
    let _ = emit_control_event(
        &ctx.control_tx,
        ctx.repaint.as_ref(),
        ControlEvent::ContextAssembled {
            conversation_id: conversation.id.clone(),
            report: context_report,
        },
    )
    .await;

    if let Some(message) = context_budget_failure {
        return PersistedStreamOutcome::Failed {
            code: "context_limit",
            message,
        };
    }

    let request = ChatRequest {
        model: model_id.clone(),
        messages,
        params,
        assistant_prefill,
        tools,
        tool_choice: tool_choice_override,
        response_format: None,
    };

    let mut stream = match provider.chat_stream(request, cancel.clone()).await {
        Ok(stream) => stream,
        Err(ProviderError::Cancelled) => return PersistedStreamOutcome::Stopped,
        Err(_) if cancel.is_cancelled() => return PersistedStreamOutcome::Stopped,
        Err(err) => {
            return PersistedStreamOutcome::Failed {
                code: error_code_for_provider_error(&err),
                message: err.to_string(),
            };
        }
    };

    let mut checkpoint_tracker =
        StreamCheckpointTracker::new(ctx.deps.checkpoint_policy, Instant::now());
    let mut tool_calls_by_index: BTreeMap<usize, ToolCall> = BTreeMap::new();

    loop {
        let next_item = tokio::select! {
            biased;
            () = cancel.cancelled() => return PersistedStreamOutcome::Stopped,
            item = stream.next() => item,
        };

        if cancel.is_cancelled() {
            return PersistedStreamOutcome::Stopped;
        }

        match next_item {
            Some(Ok(ChatStreamEvent::ContentDelta(chunk))) => {
                accumulated_content.push_str(&chunk);
                if let Some(handle) = live_snapshot
                    && let Some(snap) = handle
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_mut()
                {
                    snap.content.push_str(&chunk);
                }
                ctx.coalescer
                    .push_content(&conversation.id, message_id, &chunk);
                let now = Instant::now();
                if checkpoint_tracker.record_bytes(chunk.len(), now) {
                    let reasoning_ref = (!accumulated_reasoning.is_empty())
                        .then_some(accumulated_reasoning.as_str());
                    if let Err(err) = ctx
                        .deps
                        .conversations
                        .checkpoint_message(message_id, accumulated_content, reasoning_ref)
                        .await
                    {
                        tracing::warn!(
                            message_id = %message_id,
                            error = %err,
                            "streaming checkpoint failed"
                        );
                    } else {
                        checkpoint_tracker.mark_checkpointed(now);
                    }
                }
            }
            Some(Ok(ChatStreamEvent::ReasoningDelta(chunk))) => {
                accumulated_reasoning.push_str(&chunk);
                if let Some(handle) = live_snapshot
                    && let Some(snap) = handle
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_mut()
                {
                    snap.reasoning.push_str(&chunk);
                }
                ctx.coalescer
                    .push_reasoning(&conversation.id, message_id, &chunk);
                let now = Instant::now();
                if checkpoint_tracker.record_bytes(chunk.len(), now) {
                    let reasoning_ref = (!accumulated_reasoning.is_empty())
                        .then_some(accumulated_reasoning.as_str());
                    if let Err(err) = ctx
                        .deps
                        .conversations
                        .checkpoint_message(message_id, accumulated_content, reasoning_ref)
                        .await
                    {
                        tracing::warn!(
                            message_id = %message_id,
                            error = %err,
                            "streaming reasoning checkpoint failed"
                        );
                    } else {
                        checkpoint_tracker.mark_checkpointed(now);
                    }
                }
            }
            Some(Ok(ChatStreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            })) => {
                let entry = tool_calls_by_index
                    .entry(index)
                    .or_insert_with(|| ToolCall {
                        id: String::new(),
                        name: String::new(),
                        arguments_json: String::new(),
                    });
                if let Some(id_val) = id
                    && !id_val.is_empty()
                {
                    entry.id = id_val;
                }
                if let Some(name_val) = name
                    && !name_val.is_empty()
                {
                    entry.name.push_str(&name_val);
                }
                entry.arguments_json.push_str(&arguments_delta);
            }
            Some(Ok(ChatStreamEvent::Usage(usage))) => {
                *sse_usage = Some(usage);
            }
            Some(Ok(ChatStreamEvent::Finished { .. })) | None => {
                for (idx, mut tc) in tool_calls_by_index {
                    if tc.id.is_empty() {
                        tc.id = format!("call_{}_{idx}", new_ulid());
                    }
                    if !tc.name.is_empty() {
                        accumulated_tool_calls.push(tc);
                    }
                }
                return PersistedStreamOutcome::Completed;
            }
            Some(Err(ProviderError::Cancelled)) => return PersistedStreamOutcome::Stopped,
            Some(Err(err)) => {
                return PersistedStreamOutcome::Failed {
                    code: error_code_for_provider_error(&err),
                    message: err.to_string(),
                };
            }
        }
    }
}

async fn run_quick_prompt(
    ctx: RuntimeCtx,
    conversation_id: ConversationId,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    model_id: ModelId,
    prompt: String,
    cancel: CancellationToken,
) {
    let mut guard = ActiveStreamGuard {
        conversation_id: conversation_id.clone(),
        active_streams: Arc::clone(&ctx.active_streams),
        released: false,
    };

    let message_id = MessageId::new_ulid();
    if emit_control_event(
        &ctx.control_tx,
        ctx.repaint.as_ref(),
        ControlEvent::GenerationStarted {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
        },
    )
    .await
    .is_err()
    {
        return;
    }

    let mut sse_usage: Option<TokenUsage> = None;

    let termination = match provider.as_ref() {
        None => StreamTermination::Failed(format!(
            "provider '{provider_id}' is not configured or is disabled"
        )),
        Some(provider) => {
            run_quick_prompt_inner(
                &ctx,
                &conversation_id,
                &message_id,
                &provider_id,
                provider,
                &model_id,
                prompt,
                &cancel,
                &mut sse_usage,
            )
            .await
        }
    };

    // Strict ordering barrier: flush buffered deltas before emitting the single terminal event.
    ctx.coalescer.flush_stream(&conversation_id, &message_id);

    let is_completed = matches!(termination, StreamTermination::Completed);
    let terminal_event = match termination {
        StreamTermination::Completed => ControlEvent::GenerationCompleted {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
        },
        StreamTermination::Stopped => ControlEvent::GenerationStopped {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
        },
        StreamTermination::Failed(error) => ControlEvent::GenerationFailed {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
            error,
        },
    };

    let emitted_ok = match ctx.control_tx.reserve().await {
        Ok(permit) => {
            // Release active-stream tracking strictly before publishing the terminal event so callers
            // waking on that event can immediately issue SendQuickPrompt or UnloadModel without racing.
            guard.release();
            permit.send(terminal_event);
            ctx.repaint.request_repaint();
            true
        }
        Err(_) => {
            guard.release();
            false
        }
    };

    if emitted_ok
        && is_completed
        && let Some(provider) = provider.as_ref()
        && let Some(stats) =
            collect_completion_stats(provider, sse_usage, &ctx.shutdown_token).await
    {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::GenerationStatsUpdated {
                conversation_id,
                message_id,
                stats,
            },
        )
        .await;
    }
}

#[expect(clippy::too_many_arguments)]
async fn run_quick_prompt_inner(
    ctx: &RuntimeCtx,
    conversation_id: &ConversationId,
    message_id: &MessageId,
    provider_id: &ProviderId,
    provider: &Arc<dyn AiProvider>,
    model_id: &ModelId,
    prompt: String,
    cancel: &CancellationToken,
    sse_usage: &mut Option<TokenUsage>,
) -> StreamTermination {
    if cancel.is_cancelled() {
        return StreamTermination::Stopped;
    }

    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let active_other_models =
        active_models_for_provider(&ctx.active_streams, provider_id, Some(conversation_id));

    let load_options = resolve_effective_load_options(
        ctx,
        provider_id,
        provider,
        model_id,
        LoadOptions::default(),
    )
    .await;

    let ensure_res = ctx
        .model_service
        .ensure_model_loaded_with_hook(
            provider,
            model_id,
            load_options.clone(),
            settings.model_load_policy,
            settings.auto_unload_on_switch,
            &active_other_models,
            cancel.clone(),
            || notify_model_loading(ctx, provider_id, model_id),
        )
        .await;

    match ensure_res {
        Ok(ModelEnsureOutcome::AlreadyReady) => {}
        Ok(ModelEnsureOutcome::Loaded { unloaded_models }) => {
            emit_model_switch_events(
                ctx,
                provider_id,
                model_id,
                Ok(ModelEnsureOutcome::Loaded { unloaded_models }),
            )
            .await;
        }
        Err(err) => {
            if cancel.is_cancelled()
                || matches!(err, ModelSwitchError::Provider(ProviderError::Cancelled))
            {
                return StreamTermination::Stopped;
            }
            let message = err.to_string();
            emit_model_switch_events(ctx, provider_id, model_id, Err(err)).await;
            return StreamTermination::Failed(message);
        }
    }

    if cancel.is_cancelled() {
        return StreamTermination::Stopped;
    }

    let request = ChatRequest {
        model: model_id.clone(),
        messages: vec![ChatMessage::text(MessageRole::User, prompt)],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };

    let mut stream = match provider.chat_stream(request, cancel.clone()).await {
        Ok(stream) => stream,
        Err(ProviderError::Cancelled) => return StreamTermination::Stopped,
        Err(_) if cancel.is_cancelled() => return StreamTermination::Stopped,
        Err(err) => return StreamTermination::Failed(err.to_string()),
    };

    loop {
        let next_item = tokio::select! {
            biased;
            () = cancel.cancelled() => return StreamTermination::Stopped,
            item = stream.next() => item,
        };

        if cancel.is_cancelled() {
            return StreamTermination::Stopped;
        }

        match next_item {
            Some(Ok(ChatStreamEvent::ContentDelta(chunk))) => {
                ctx.coalescer
                    .push_content(conversation_id, message_id, &chunk);
            }
            Some(Ok(ChatStreamEvent::ReasoningDelta(chunk))) => {
                ctx.coalescer
                    .push_reasoning(conversation_id, message_id, &chunk);
            }
            Some(Ok(ChatStreamEvent::ToolCallDelta { .. })) => {}
            Some(Ok(ChatStreamEvent::Usage(usage))) => {
                *sse_usage = Some(usage);
            }
            Some(Ok(ChatStreamEvent::Finished { .. })) | None => {
                return StreamTermination::Completed;
            }
            Some(Err(ProviderError::Cancelled)) => return StreamTermination::Stopped,
            Some(Err(err)) => return StreamTermination::Failed(err.to_string()),
        }
    }
}

async fn emit_model_switch_events(
    ctx: &RuntimeCtx,
    provider_id: &ProviderId,
    target_model: &ModelId,
    result: Result<ModelEnsureOutcome, ModelSwitchError>,
) {
    match result {
        Ok(ModelEnsureOutcome::AlreadyReady) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id: provider_id.clone(),
                    model_id: Some(target_model.clone()),
                    state: ModelLoadState::Loaded,
                },
            )
            .await;
        }
        Ok(ModelEnsureOutcome::Loaded { unloaded_models }) => {
            for unloaded in unloaded_models {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ModelLoadStateChanged {
                        provider_id: provider_id.clone(),
                        model_id: Some(unloaded),
                        state: ModelLoadState::Unloaded,
                    },
                )
                .await;
            }
            emit_ignoring_closed(
                ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id: provider_id.clone(),
                    model_id: Some(target_model.clone()),
                    state: ModelLoadState::Loaded,
                },
            )
            .await;
        }
        Err(err) => {
            if let ModelSwitchError::LoadFailed {
                previous_model: Some(prev),
                previous_restored,
                ..
            } = &err
            {
                let prev_state = if *previous_restored {
                    ModelLoadState::Loaded
                } else {
                    ModelLoadState::Unloaded
                };
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ModelLoadStateChanged {
                        provider_id: provider_id.clone(),
                        model_id: Some(prev.clone()),
                        state: prev_state,
                    },
                )
                .await;
            }
            emit_ignoring_closed(
                ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id: provider_id.clone(),
                    model_id: Some(target_model.clone()),
                    state: ModelLoadState::Failed(err.to_string()),
                },
            )
            .await;
        }
    }
}

fn active_models_for_provider(
    active_streams: &StdMutex<HashMap<ConversationId, ActiveStreamEntry>>,
    provider_id: &ProviderId,
    exclude_conv: Option<&ConversationId>,
) -> Vec<ModelId> {
    let guard = active_streams
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut models = Vec::new();
    for (conv_id, entry) in guard.iter() {
        if &entry.provider_id == provider_id
            && exclude_conv != Some(conv_id)
            && !models.contains(&entry.model_id)
        {
            models.push(entry.model_id.clone());
        }
    }
    models
}

async fn collect_completion_stats(
    provider: &Arc<dyn AiProvider>,
    sse_usage: Option<TokenUsage>,
    shutdown: &CancellationToken,
) -> Option<InferenceStats> {
    let hw_stats = if shutdown.is_cancelled() {
        None
    } else if let Some(telemetry) = provider.as_hardware_telemetry() {
        match tokio::time::timeout(
            STATS_FETCH_TIMEOUT,
            telemetry.last_inference_stats(shutdown.child_token()),
        )
        .await
        {
            Ok(Ok(stats)) => stats,
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "best-effort last_inference_stats failed");
                None
            }
            Err(_) => {
                tracing::debug!("best-effort last_inference_stats timed out");
                None
            }
        }
    } else {
        None
    };

    merge_inference_stats(hw_stats, sse_usage)
}

fn merge_inference_stats(
    hw_stats: Option<InferenceStats>,
    sse_usage: Option<TokenUsage>,
) -> Option<InferenceStats> {
    let hw = hw_stats.unwrap_or_default();
    let usage = sse_usage.unwrap_or_default();
    let merged = InferenceStats {
        prompt_tokens: hw.prompt_tokens.or(usage.prompt_tokens),
        completion_tokens: hw.completion_tokens.or(usage.completion_tokens),
        tokens_per_second: hw.tokens_per_second.or(usage.tokens_per_second),
        time_to_first_token_ms: hw.time_to_first_token_ms,
    };

    let has_any = merged.prompt_tokens.is_some()
        || merged.completion_tokens.is_some()
        || merged.tokens_per_second.is_some()
        || merged.time_to_first_token_ms.is_some();

    has_any.then_some(merged)
}

async fn handle_pull_model_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    request: PullRequest,
    tasks: &mut JoinSet<()>,
) {
    let model_id = request.model_id.clone();
    let key = (provider_id.clone(), model_id.clone());
    let cancel = ctx.shutdown_token.child_token();
    let download_id_slot = Arc::new(StdMutex::new(None));

    let already_pulling = {
        let mut guard = ctx
            .active_pulls
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.contains_key(&key) {
            true
        } else {
            guard.insert(
                key.clone(),
                ActivePullEntry {
                    cancel: cancel.clone(),
                    download_id: Arc::clone(&download_id_slot),
                },
            );
            false
        }
    };

    if already_pulling {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "model '{model_id}' is already downloading on '{provider_id}'"
            )),
        )
        .await;
        return;
    }

    let provider = ctx.registry.read().await.get(&provider_id).cloned();
    let task_ctx = ctx.clone();
    tasks.spawn(async move {
        run_pull_model(
            task_ctx,
            provider_id,
            provider,
            request,
            cancel,
            download_id_slot,
        )
        .await;
    });
}

async fn handle_inspect_pull_variants_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    repo_or_url: String,
    source: Option<String>,
    tasks: &mut JoinSet<()>,
) {
    let normalized = match crate::domain::parse_huggingface_repo_id(&repo_or_url) {
        Ok(repo) => repo,
        Err(error) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::PullVariantsFailed {
                    provider_id,
                    repo_or_url,
                    error,
                },
            )
            .await;
            return;
        }
    };
    let provider = ctx.registry.read().await.get(&provider_id).cloned();
    let task_ctx = ctx.clone();
    let cancel = ctx.shutdown_token.child_token();
    tasks.spawn(async move {
        let Some(provider) = provider else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::PullVariantsFailed {
                    provider_id: provider_id.clone(),
                    repo_or_url,
                    error: format!("provider '{provider_id}' is not configured or is disabled"),
                },
            )
            .await;
            return;
        };
        let Some(catalog) = provider.as_model_catalog() else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::PullVariantsFailed {
                    provider_id: provider_id.clone(),
                    repo_or_url,
                    error: format!(
                        "provider '{provider_id}' does not support repository inspection"
                    ),
                },
            )
            .await;
            return;
        };
        match catalog
            .inspect_pull_variants(&normalized, source.as_deref(), cancel)
            .await
        {
            Ok(info) => {
                emit_ignoring_closed(
                    &task_ctx,
                    ControlEvent::PullVariantsLoaded {
                        provider_id,
                        repo_or_url,
                        info,
                    },
                )
                .await;
            }
            Err(ProviderError::Cancelled) => {}
            Err(err) => {
                emit_ignoring_closed(
                    &task_ctx,
                    ControlEvent::PullVariantsFailed {
                        provider_id,
                        repo_or_url,
                        error: err.to_string(),
                    },
                )
                .await;
            }
        }
    });
}

async fn run_pull_model(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    mut request: PullRequest,
    cancel: CancellationToken,
    download_id_slot: Arc<StdMutex<Option<String>>>,
) {
    let model_id = request.model_id.clone();
    let mut guard = ActivePullGuard {
        key: (provider_id.clone(), model_id.clone()),
        active_pulls: Arc::clone(&ctx.active_pulls),
        released: false,
    };

    let Some(provider) = provider else {
        guard.release();
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelPullFailed {
                provider_id: provider_id.clone(),
                model_id,
                error: format!("provider '{provider_id}' is not configured or is disabled"),
            },
        )
        .await;
        return;
    };

    let Some(catalog) = provider.as_model_catalog() else {
        guard.release();
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelPullFailed {
                provider_id: provider_id.clone(),
                model_id,
                error: format!("provider '{provider_id}' does not support model catalog downloads"),
            },
        )
        .await;
        return;
    };

    // For custom `llamacpp` pulls defaulting to `:Q4_K_M`, query `/v1/pull/variants` when supported
    // so repos that ship only `BF16` / `F16` / custom quants (like `NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF`)
    // automatically resolve their actual variant instead of failing with a bogus `:Q4_K_M` 404.
    if request.model_id.as_str().starts_with("user.")
        && let Some(ref ckpt) = request.checkpoint
        && let Some((repo_part, requested_var)) = ckpt.split_once(':')
        && requested_var.eq_ignore_ascii_case("Q4_K_M")
        && request
            .recipe
            .as_ref()
            .is_none_or(|r| r.as_str().eq_ignore_ascii_case("llamacpp"))
    {
        match catalog
            .inspect_pull_variants(repo_part, request.source.as_deref(), cancel.clone())
            .await
        {
            Ok(info) if !info.variants.is_empty() => {
                let has_exact = info
                    .variants
                    .iter()
                    .any(|v| v.name.eq_ignore_ascii_case(requested_var));
                if !has_exact {
                    let chosen = &info.variants[0];
                    request.checkpoint = Some(format!("{}:{}", info.checkpoint, chosen.name));
                    if request.mmproj.is_none() {
                        request.mmproj = info.mmproj_files.first().cloned();
                    }
                    if request.labels.is_empty() {
                        request.labels = info.suggested_labels;
                    }
                }
            }
            Ok(_) | Err(ProviderError::Unsupported { .. }) => {}
            Err(ProviderError::Cancelled) => {
                guard.release();
                emit_ignoring_closed(
                    &ctx,
                    ControlEvent::ModelPullCancelled {
                        provider_id,
                        model_id,
                    },
                )
                .await;
                return;
            }
            Err(err) => {
                guard.release();
                emit_ignoring_closed(
                    &ctx,
                    ControlEvent::ModelPullFailed {
                        provider_id,
                        model_id,
                        error: err.to_string(),
                    },
                )
                .await;
                return;
            }
        }
    }

    let mut stream = match catalog.pull_model(request, cancel.clone()).await {
        Ok(stream) => stream,
        Err(ProviderError::Cancelled) => {
            guard.release();
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelPullCancelled {
                    provider_id,
                    model_id,
                },
            )
            .await;
            return;
        }
        Err(_) if cancel.is_cancelled() => {
            guard.release();
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelPullCancelled {
                    provider_id,
                    model_id,
                },
            )
            .await;
            return;
        }
        Err(err) => {
            guard.release();
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelPullFailed {
                    provider_id,
                    model_id,
                    error: err.to_string(),
                },
            )
            .await;
            return;
        }
    };

    let mut failed: Option<String> = None;
    let mut cancelled = false;
    let mut saw_done = false;

    loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            item = stream.next() => item,
        };

        if cancel.is_cancelled() {
            cancelled = true;
            break;
        }

        match next {
            Some(Ok(event)) => {
                if let Some(ref dl_id) = event.download_id {
                    *download_id_slot
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(dl_id.clone());
                }
                let done = event.done;
                emit_ignoring_closed(
                    &ctx,
                    ControlEvent::ModelPullProgress {
                        provider_id: provider_id.clone(),
                        model_id: model_id.clone(),
                        event,
                    },
                )
                .await;
                if done {
                    saw_done = true;
                    break;
                }
            }
            Some(Err(ProviderError::Cancelled)) => {
                cancelled = true;
                break;
            }
            Some(Err(err)) => {
                failed = Some(err.to_string());
                break;
            }
            None => break,
        }
    }

    guard.release();

    if !cancelled && failed.is_none() && !saw_done {
        failed = Some("model download stream ended before completion".to_owned());
    }

    if cancelled {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelPullCancelled {
                provider_id,
                model_id,
            },
        )
        .await;
    } else if let Some(error) = failed {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelPullFailed {
                provider_id,
                model_id,
                error,
            },
        )
        .await;
    } else {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelPullCompleted {
                provider_id: provider_id.clone(),
                model_id,
            },
        )
        .await;
        run_refresh_models(
            ctx,
            provider_id,
            Some(provider),
            ModelListFilter::AllCatalog,
        )
        .await;
    }
}

async fn handle_cancel_pull_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    model_id: ModelId,
    tasks: &mut JoinSet<()>,
) {
    let entry = {
        let guard = ctx
            .active_pulls
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.get(&(provider_id.clone(), model_id)).cloned()
    };

    if let Some(entry) = entry {
        let known_download_id = entry
            .download_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        entry.cancel.cancel();

        if let Some(download_id) = known_download_id {
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let cancel = ctx.shutdown_token.child_token();
            tasks.spawn(async move {
                if let Some(provider) = provider
                    && let Some(catalog) = provider.as_model_catalog()
                {
                    let _ = catalog
                        .control_download(&download_id, DownloadAction::Cancel, cancel)
                        .await;
                }
            });
        }
    }
}

async fn handle_control_download_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    download_id: String,
    action: DownloadAction,
    tasks: &mut JoinSet<()>,
) {
    let provider = ctx.registry.read().await.get(&provider_id).cloned();
    let task_ctx = ctx.clone();
    tasks.spawn(async move {
        let Some(provider) = provider else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::ErrorBanner(format!(
                    "provider '{provider_id}' is not configured or is disabled"
                )),
            )
            .await;
            return;
        };
        let Some(catalog) = provider.as_model_catalog() else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::ErrorBanner(format!(
                    "provider '{provider_id}' does not support download control"
                )),
            )
            .await;
            return;
        };
        let cancel = task_ctx.shutdown_token.child_token();
        if let Err(err) = catalog
            .control_download(&download_id, action, cancel.clone())
            .await
        {
            if matches!(err, ProviderError::Cancelled) && task_ctx.shutdown_token.is_cancelled() {
                return;
            }
            emit_ignoring_closed(&task_ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
        if let Ok(downloads) = catalog.list_downloads(cancel).await {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::DownloadsListed {
                    provider_id,
                    downloads,
                },
            )
            .await;
        }
    });
}

async fn handle_delete_model_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    model_id: ModelId,
    confirm: bool,
    tasks: &mut JoinSet<()>,
) {
    if !confirm {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "explicit confirmation is required before deleting model '{model_id}'"
            )),
        )
        .await;
        return;
    }

    let in_use_by_stream = {
        let guard = ctx
            .active_streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .values()
            .any(|entry| entry.provider_id == provider_id && entry.model_id == model_id)
    };
    if in_use_by_stream {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "stop active generation using '{model_id}' before deleting it"
            )),
        )
        .await;
        return;
    }

    let is_pulling = {
        ctx.active_pulls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&(provider_id.clone(), model_id.clone()))
    };
    if is_pulling {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "cancel active download for '{model_id}' before deleting it"
            )),
        )
        .await;
        return;
    }

    let provider = ctx.registry.read().await.get(&provider_id).cloned();
    let task_ctx = ctx.clone();
    tasks.spawn(async move {
        let Some(provider) = provider else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::ErrorBanner(format!(
                    "provider '{provider_id}' is not configured or is disabled"
                )),
            )
            .await;
            return;
        };
        let Some(catalog) = provider.as_model_catalog() else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::ErrorBanner(format!(
                    "provider '{provider_id}' does not support deleting models"
                )),
            )
            .await;
            return;
        };

        let cancel = task_ctx.shutdown_token.child_token();

        // If the model is currently loaded and idle, unload it cleanly before deleting from disk.
        if let Ok(status) = provider.health_check(cancel.clone()).await
            && status.loaded_models.iter().any(|m| m.model_id == model_id)
        {
            let active_models =
                active_models_for_provider(&task_ctx.active_streams, &provider_id, None);
            if let Err(err) = task_ctx
                .model_service
                .unload_model(&provider, Some(&model_id), &active_models, cancel.clone())
                .await
            {
                emit_ignoring_closed(&task_ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id: provider_id.clone(),
                    model_id: Some(model_id.clone()),
                    state: ModelLoadState::Unloaded,
                },
            )
            .await;
        }

        if let Err(err) = catalog.delete_model(&model_id, true, cancel).await {
            if matches!(err, ProviderError::Cancelled) && task_ctx.shutdown_token.is_cancelled() {
                return;
            }
            emit_ignoring_closed(&task_ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }

        if let Err(err) = task_ctx
            .deps
            .model_settings
            .delete_model_settings(&provider_id, &model_id)
            .await
        {
            tracing::warn!(
                provider_id = %provider_id,
                model_id = %model_id,
                error = %err,
                "failed to remove model_user_settings after model deletion"
            );
        }

        emit_ignoring_closed(
            &task_ctx,
            ControlEvent::ModelDeleted {
                provider_id: provider_id.clone(),
                model_id,
            },
        )
        .await;
        run_refresh_models(
            task_ctx,
            provider_id,
            Some(provider),
            ModelListFilter::AllCatalog,
        )
        .await;
    });
}

async fn handle_load_model_options_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    model_id: ModelId,
    tasks: &mut JoinSet<()>,
) {
    let provider = ctx.registry.read().await.get(&provider_id).cloned();
    let task_ctx = ctx.clone();
    tasks.spawn(async move {
        let cancel = task_ctx.shutdown_token.child_token();
        let server_options = if let Some(ref provider) = provider
            && let Some(opts) = provider.as_model_options()
        {
            match opts.get_model_options(&model_id, cancel).await {
                Ok(found) => Some(found),
                Err(ProviderError::Unsupported { .. }) => None,
                Err(err) => {
                    tracing::warn!(
                        provider_id = %provider_id,
                        model_id = %model_id,
                        error = %err,
                        "failed to fetch server model options"
                    );
                    None
                }
            }
        } else {
            None
        };

        let user_settings = match task_ctx
            .deps
            .model_settings
            .get_model_settings(&provider_id, &model_id)
            .await
        {
            Ok(found) => found,
            Err(err) => {
                emit_ignoring_closed(
                    &task_ctx,
                    ControlEvent::ModelOptionsLoadFailed {
                        provider_id,
                        model_id,
                        error: err.to_string(),
                    },
                )
                .await;
                return;
            }
        };

        emit_ignoring_closed(
            &task_ctx,
            ControlEvent::ModelOptionsLoaded {
                provider_id,
                model_id,
                server_options,
                user_settings,
            },
        )
        .await;
    });
}

async fn handle_save_model_options_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    model_id: ModelId,
    server_options: Option<ModelLoadOptions>,
    mut user_settings: ModelUserSettings,
    tasks: &mut JoinSet<()>,
) {
    if let Err(err) = user_settings.sampling_params.validate() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ModelOptionsSaveFailed {
                provider_id,
                model_id,
                error: err.to_string(),
            },
        )
        .await;
        return;
    }

    user_settings.provider_id = provider_id.clone();
    user_settings.model_id = model_id.clone();
    if user_settings.updated_at <= 0 {
        user_settings.updated_at = unix_timestamp_secs();
    }

    let provider = ctx.registry.read().await.get(&provider_id).cloned();
    let task_ctx = ctx.clone();
    tasks.spawn(async move {
        let cancel = task_ctx.shutdown_token.child_token();
        let mut server_saved = false;

        if let Some(load_opts) = server_options {
            let Some(ref provider) = provider else {
                emit_ignoring_closed(
                    &task_ctx,
                    ControlEvent::ModelOptionsSaveFailed {
                        provider_id: provider_id.clone(),
                        model_id,
                        error: format!("provider '{provider_id}' is not configured or is disabled"),
                    },
                )
                .await;
                return;
            };
            let Some(opts_port) = provider.as_model_options() else {
                emit_ignoring_closed(
                    &task_ctx,
                    ControlEvent::ModelOptionsSaveFailed {
                        provider_id: provider_id.clone(),
                        model_id,
                        error: format!(
                            "provider '{provider_id}' does not support saving server model options"
                        ),
                    },
                )
                .await;
                return;
            };
            if let Err(err) = opts_port
                .save_model_options(&model_id, load_opts, cancel.clone())
                .await
            {
                if matches!(err, ProviderError::Cancelled) && task_ctx.shutdown_token.is_cancelled()
                {
                    return;
                }
                emit_ignoring_closed(
                    &task_ctx,
                    ControlEvent::ModelOptionsSaveFailed {
                        provider_id,
                        model_id,
                        error: err.to_string(),
                    },
                )
                .await;
                return;
            }
            server_saved = true;
        }

        if let Err(err) = task_ctx
            .deps
            .model_settings
            .upsert_model_settings(user_settings.clone())
            .await
        {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::ModelOptionsSaveFailed {
                    provider_id,
                    model_id,
                    error: err.to_string(),
                },
            )
            .await;
            return;
        }

        let reload_required = if server_saved
            && let Some(ref provider) = provider
            && let Ok(status) = provider.health_check(cancel).await
        {
            status.loaded_models.iter().any(|m| m.model_id == model_id)
        } else {
            false
        };

        emit_ignoring_closed(
            &task_ctx,
            ControlEvent::ModelOptionsSaved {
                provider_id: provider_id.clone(),
                model_id,
                reload_required,
                user_settings,
            },
        )
        .await;

        if let Some(provider) = provider {
            run_refresh_models(
                task_ctx,
                provider_id,
                Some(provider),
                ModelListFilter::AllCatalog,
            )
            .await;
        }
    });
}

async fn handle_fetch_system_info_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    tasks: &mut JoinSet<()>,
) {
    let provider = ctx.registry.read().await.get(&provider_id).cloned();
    let task_ctx = ctx.clone();
    tasks.spawn(async move {
        let Some(provider) = provider else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::SystemInfoUpdated {
                    provider_id: provider_id.clone(),
                    info: Err(format!(
                        "provider '{provider_id}' is not configured or is disabled"
                    )),
                },
            )
            .await;
            return;
        };
        let Some(telemetry) = provider.as_hardware_telemetry() else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::SystemInfoUpdated {
                    provider_id: provider_id.clone(),
                    info: Err(format!(
                        "provider '{provider_id}' does not expose hardware telemetry"
                    )),
                },
            )
            .await;
            return;
        };
        let cancel = task_ctx.shutdown_token.child_token();
        let res = telemetry
            .system_info(cancel)
            .await
            .map_err(|e| e.to_string());
        emit_ignoring_closed(
            &task_ctx,
            ControlEvent::SystemInfoUpdated {
                provider_id,
                info: res,
            },
        )
        .await;
    });
}

async fn handle_set_hardware_telemetry_visible_cmd(
    ctx: &RuntimeCtx,
    provider_id: Option<ProviderId>,
    visible: bool,
    tasks: &mut JoinSet<()>,
) {
    if let Some(prev) = ctx
        .telemetry_poller
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        prev.cancel();
    }

    if !visible {
        return;
    }

    let requested_pid = provider_id.clone();
    let resolved_provider: Option<(ProviderId, Arc<dyn AiProvider>)> = {
        let reg = ctx.registry.read().await;
        if let Some(pid) = provider_id {
            reg.get(&pid).cloned().map(|p| (pid, p))
        } else {
            reg.iter()
                .find(|p| p.as_hardware_telemetry().is_some())
                .map(|p| (p.id().clone(), Arc::clone(p)))
        }
    };

    let Some((pid, provider)) = resolved_provider else {
        let fallback_pid = requested_pid.unwrap_or_else(|| ProviderId::new("lemonade-local"));
        emit_ignoring_closed(
            ctx,
            ControlEvent::SystemInfoUpdated {
                provider_id: fallback_pid.clone(),
                info: Err(format!(
                    "provider '{fallback_pid}' is not configured or is disabled"
                )),
            },
        )
        .await;
        return;
    };

    let poller_cancel = ctx.shutdown_token.child_token();
    *ctx.telemetry_poller
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(poller_cancel.clone());

    let task_ctx = ctx.clone();
    let poll_interval = ctx.deps.telemetry_poll_interval;
    tasks.spawn(async move {
        let Some(telemetry) = provider.as_hardware_telemetry() else {
            emit_ignoring_closed(
                &task_ctx,
                ControlEvent::SystemInfoUpdated {
                    provider_id: pid.clone(),
                    info: Err("provider does not expose hardware telemetry".to_owned()),
                },
            )
            .await;
            return;
        };

        if poller_cancel.is_cancelled() {
            return;
        }
        let info_res = telemetry
            .system_info(poller_cancel.clone())
            .await
            .map_err(|e| e.to_string());
        if poller_cancel.is_cancelled() {
            return;
        }
        emit_ignoring_closed(
            &task_ctx,
            ControlEvent::SystemInfoUpdated {
                provider_id: pid.clone(),
                info: info_res,
            },
        )
        .await;

        let mut ticker = tokio::time::interval(poll_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = poller_cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }
            if poller_cancel.is_cancelled() {
                break;
            }
            match telemetry.system_stats(poller_cancel.clone()).await {
                Ok(stats) => {
                    if poller_cancel.is_cancelled() {
                        break;
                    }
                    emit_ignoring_closed(
                        &task_ctx,
                        ControlEvent::SystemStatsUpdated {
                            provider_id: pid.clone(),
                            stats: Ok(stats),
                        },
                    )
                    .await;
                }
                Err(ProviderError::Cancelled) => break,
                Err(err) => {
                    if poller_cancel.is_cancelled() {
                        break;
                    }
                    emit_ignoring_closed(
                        &task_ctx,
                        ControlEvent::SystemStatsUpdated {
                            provider_id: pid.clone(),
                            stats: Err(err.to_string()),
                        },
                    )
                    .await;
                }
            }
        }
    });
}

async fn emit_assistants_list(ctx: &RuntimeCtx) {
    match ctx.deps.assistants.list_assistants().await {
        Ok(list) => emit_ignoring_closed(ctx, ControlEvent::AssistantsUpdated(list)).await,
        Err(err) => {
            tracing::error!(error = %err, "failed to list assistants");
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_upsert_assistant_cmd(ctx: &RuntimeCtx, mut assistant: AssistantProfile) {
    let now = unix_timestamp_secs();
    if assistant.id.as_str().trim().is_empty() {
        assistant.id = AssistantId::new_ulid();
    }
    assistant.name = assistant.name.trim().to_owned();
    assistant.description = assistant.description.trim().to_owned();
    if assistant.created_at <= 0 {
        assistant.created_at = now;
    }
    assistant.updated_at = now;

    if let Err(err) = assistant.validate() {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    if let Err(err) = ctx.deps.assistants.upsert_assistant(assistant).await {
        tracing::error!(error = %err, "failed to upsert assistant");
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_assistants_list(ctx).await;
}

async fn handle_delete_assistant_cmd(ctx: &RuntimeCtx, assistant_id: AssistantId) {
    if let Err(err) = ctx.deps.assistants.delete_assistant(&assistant_id).await {
        tracing::error!(error = %err, assistant_id = %assistant_id, "failed to delete assistant");
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_assistants_list(ctx).await;
}

async fn handle_create_conversation_with_assistant_cmd(
    ctx: &RuntimeCtx,
    assistant_id: Option<AssistantId>,
    provider_id: Option<ProviderId>,
    model_id: Option<ModelId>,
) {
    let assistant = if let Some(ref aid) = assistant_id {
        match ctx.deps.assistants.get_assistant(aid).await {
            Ok(Some(a)) => Some(a),
            Ok(None) => {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!("assistant '{aid}' not found")),
                )
                .await;
                return;
            }
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        }
    } else {
        None
    };

    let settings = ctx
        .deps
        .settings
        .load()
        .await
        .unwrap_or_else(|_| AppSettings::default());
    let now = unix_timestamp_secs();

    let (eff_provider, eff_model) = match (provider_id, model_id, assistant.as_ref()) {
        (Some(p), Some(m), _) => (Some(p), Some(m)),
        (p, m, Some(a)) => (
            p.or_else(|| a.default_provider_id.clone()),
            m.or_else(|| a.default_model_id.clone()),
        ),
        (p, m, None) => (p, m),
    };

    let conv = ConversationRecord {
        id: ConversationId::new_ulid(),
        title: DEFAULT_CONVERSATION_TITLE.to_owned(),
        project_id: None,
        provider_id: eff_provider,
        model_id: eff_model,
        assistant_id: assistant.as_ref().map(|a| a.id.as_str().to_owned()),
        active_leaf_message_id: None,
        // Keep system_prompt empty when bound to an assistant so assistant updates apply
        // dynamically unless the user sets a per-conversation override.
        system_prompt: if assistant.is_some() {
            String::new()
        } else {
            settings.default_system_prompt
        },
        params: SamplingParams::default(),
        archived: false,
        created_at: now,
        updated_at: now,
    };

    if let Err(err) = ctx
        .deps
        .conversations
        .create_conversation(conv.clone())
        .await
    {
        tracing::error!(error = %err, "failed to create conversation with assistant");
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_conversations_list(ctx).await;
    let conv_id = conv.id.clone();
    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationLoaded {
            conversation: conv,
            messages: Vec::new(),
        },
    )
    .await;
    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationBranchInfo {
            conversation_id: conv_id,
            branch_siblings: std::collections::BTreeMap::new(),
        },
    )
    .await;
}

async fn handle_set_conversation_assistant_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    assistant_id: Option<AssistantId>,
) {
    let is_streaming = ctx
        .active_streams
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(&conversation_id);
    if is_streaming {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "stop the active generation before changing the assistant".to_owned(),
            ),
        )
        .await;
        return;
    }

    let assistant = if let Some(ref aid) = assistant_id {
        match ctx.deps.assistants.get_assistant(aid).await {
            Ok(Some(a)) => Some(a),
            Ok(None) => {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!("assistant '{aid}' not found")),
                )
                .await;
                return;
            }
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        }
    } else {
        None
    };

    let mut conv = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("conversation '{conversation_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    conv.assistant_id = assistant.as_ref().map(|a| a.id.as_str().to_owned());
    if let Some(a) = assistant.as_ref()
        && conv.model_id.is_none()
        && a.default_provider_id.is_some()
        && a.default_model_id.is_some()
    {
        conv.provider_id = a.default_provider_id.clone();
        conv.model_id = a.default_model_id.clone();
    }
    conv.updated_at = unix_timestamp_secs();

    if let Err(err) = ctx
        .deps
        .conversations
        .update_conversation(conv.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    let messages = ctx
        .deps
        .conversations
        .list_active_branch(&conversation_id)
        .await
        .unwrap_or_default();
    let branch_siblings = ctx
        .deps
        .conversations
        .list_branch_siblings(&conversation_id, &messages)
        .await
        .unwrap_or_default();
    emit_conversations_list(ctx).await;
    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationLoaded {
            conversation: conv,
            messages,
        },
    )
    .await;
    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationBranchInfo {
            conversation_id,
            branch_siblings,
        },
    )
    .await;
}

async fn handle_export_conversation_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    format: ExportFormat,
    target_path: Option<PathBuf>,
) {
    let conv = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("conversation '{conversation_id}' not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let active_branch = match ctx
        .deps
        .conversations
        .list_active_branch(&conversation_id)
        .await
    {
        Ok(b) => b,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let all_messages = match ctx
        .deps
        .conversations
        .list_all_messages(&conversation_id)
        .await
    {
        Ok(m) => m,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let assistant = if let Some(ref aid) = conv.assistant_id {
        ctx.deps
            .assistants
            .get_assistant(&AssistantId::new(aid.clone()))
            .await
            .ok()
            .flatten()
    } else {
        None
    };

    let exporter = exporter_for(format);
    let content = match exporter.export_conversation(
        &conv,
        &active_branch,
        &all_messages,
        assistant.as_ref(),
        unix_timestamp_secs(),
    ) {
        Ok(c) => c,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    if let Some(ref path) = target_path
        && let Err(err) = ctx
            .deps
            .export_files
            .write_utf8_atomic(path, &content)
            .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationExported {
            conversation_id,
            format,
            content,
            saved_path: target_path,
        },
    )
    .await;
}

async fn handle_export_all_backup_cmd(ctx: &RuntimeCtx, target_path: PathBuf) {
    let assistants = match ctx.deps.assistants.list_assistants().await {
        Ok(list) => list,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let summaries = match ctx.deps.conversations.list_conversations().await {
        Ok(list) => list,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let mut exported = Vec::with_capacity(summaries.len());
    let mut messages_count = 0usize;
    for summary in summaries {
        let Some(conv) = (match ctx.deps.conversations.get_conversation(&summary.id).await {
            Ok(c) => c,
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        }) else {
            continue;
        };
        let messages = match ctx.deps.conversations.list_all_messages(&summary.id).await {
            Ok(m) => m,
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        };
        messages_count += messages.len();
        exported.push(ExportedConversation {
            conversation: conv,
            messages,
        });
    }

    let assistants_count = assistants.len();
    let conversations_count = exported.len();
    let payload = match serialize_backup(assistants, exported, unix_timestamp_secs()) {
        Ok(json) => json,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    if let Err(err) = ctx
        .deps
        .export_files
        .write_utf8_atomic(&target_path, &payload)
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_ignoring_closed(
        ctx,
        ControlEvent::BackupExported {
            path: target_path,
            assistants_count,
            conversations_count,
            messages_count,
        },
    )
    .await;
}

async fn handle_import_backup_from_path_cmd(ctx: &RuntimeCtx, path: PathBuf) {
    let raw = match ctx
        .deps
        .export_files
        .read_utf8_bounded(&path, MAX_IMPORT_BYTES)
        .await
    {
        Ok(text) => text,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };
    handle_import_backup_json_cmd(ctx, raw).await;
}

async fn handle_import_backup_json_cmd(ctx: &RuntimeCtx, raw_json: String) {
    let backup = match parse_and_validate_backup(&raw_json) {
        Ok(b) => b,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let existing_assistant_ids: HashSet<String> = ctx
        .deps
        .assistants
        .list_assistants()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.id.into_inner())
        .collect();
    let existing_conversation_ids: HashSet<String> = ctx
        .deps
        .conversations
        .list_conversations()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.id.into_inner())
        .collect();

    let prepared =
        prepare_backup_for_import(backup, &existing_assistant_ids, &existing_conversation_ids);

    let mut summary = match ctx
        .deps
        .conversations
        .import_bundle(prepared.assistants, prepared.conversations)
        .await
    {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(error = %err, "failed to import backup bundle");
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };
    summary.remapped_ids = prepared.remapped_ids;

    emit_assistants_list(ctx).await;
    emit_conversations_list(ctx).await;
    emit_ignoring_closed(ctx, ControlEvent::BackupImported { summary }).await;
}

async fn emit_projects_list(ctx: &RuntimeCtx) {
    match ctx.deps.projects.list_projects(true).await {
        Ok(projects) => {
            emit_ignoring_closed(ctx, ControlEvent::ProjectsUpdated(projects)).await;
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to refresh projects list");
        }
    }
}

async fn emit_background_jobs_list(ctx: &RuntimeCtx) {
    match ctx.deps.jobs.list_jobs(32).await {
        Ok(jobs) => {
            emit_ignoring_closed(ctx, ControlEvent::BackgroundJobsUpdated(jobs)).await;
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to refresh background jobs list");
        }
    }
}

async fn handle_upsert_project_cmd(ctx: &RuntimeCtx, project: ProjectRecord) {
    if let Err(err) = project.validate() {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    if let Err(err) = ctx.deps.projects.upsert_project(project).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_projects_list(ctx).await;
}

async fn handle_archive_project_cmd(ctx: &RuntimeCtx, project_id: ProjectId, archived: bool) {
    match ctx.deps.projects.get_project(&project_id).await {
        Ok(Some(mut project)) => {
            project.archived = archived;
            project.updated_at = unix_timestamp_secs();
            if let Err(err) = ctx.deps.projects.upsert_project(project).await {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
            emit_projects_list(ctx).await;
        }
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("Project '{project_id}' not found.")),
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_delete_project_cmd(ctx: &RuntimeCtx, project_id: ProjectId) {
    if let Err(err) = ctx.deps.projects.delete_project(&project_id).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    let proj_mem_scope = memory_scope_key(Some(&project_id));
    let _ = ctx
        .deps
        .vector_store
        .delete_vectors_for_scope(&proj_mem_scope)
        .await;
    if let Ok(mut queue) = ctx.pending_memory_candidates.lock() {
        queue.retain(|c| c.project_id.as_ref() != Some(&project_id));
    }
    emit_projects_list(ctx).await;
    emit_conversations_list(ctx).await;
}

#[allow(clippy::too_many_arguments)]
async fn maybe_capture_verified_episodic(
    ctx: &RuntimeCtx,
    policy: MemoryCapturePolicy,
    project_id: Option<ProjectId>,
    conversation_id: Option<ConversationId>,
    failed_tool: &str,
    failed_err: &str,
    fixed_tool: &str,
    fixed_call_id: &str,
    evidence: crate::state_store::EvidenceRef,
) {
    if policy == MemoryCapturePolicy::Off {
        return;
    }
    let now = unix_timestamp_secs();
    let title = format!("Fix after {failed_tool} error");
    let content: String = format!(
        "After `{failed_tool}` failed ({failed_err}), `{fixed_tool}` succeeded cleanly (verified call {fixed_call_id})."
    )
    .chars()
    .take(crate::memory::MEMORY_CONTENT_MAX_CHARS)
    .collect();
    let source_ref = match &conversation_id {
        Some(cid) => format!("conv:{cid}:tool:{fixed_call_id}"),
        None => format!("tool:{fixed_call_id}"),
    };
    match policy {
        MemoryCapturePolicy::Off => {}
        MemoryCapturePolicy::Ask => {
            let candidate = MemoryCandidate {
                id: crate::domain::new_ulid(),
                kind: MemoryKind::Episodic,
                project_id,
                conversation_id,
                category: crate::memory::MemoryCategory::ProjectContext,
                origin: crate::memory::MemoryOrigin::Inferred,
                durability: crate::memory::MemoryDurability::Permanent,
                confidence: 0.9,
                is_explicit_request: false,
                supersedes_memory_id: None,
                title,
                content,
                source_ref,
                evidence_ref: Some(evidence),
                created_at: now,
            };
            if let Ok(mut q) = ctx.pending_memory_candidates.lock() {
                q.push(candidate.clone());
            }
            emit_ignoring_closed(ctx, ControlEvent::MemoryCandidateSuggested { candidate }).await;
        }
        MemoryCapturePolicy::AutoWithBadge => {
            let record = MemoryRecord {
                id: MemoryId::new_ulid(),
                kind: MemoryKind::Episodic,
                project_id,
                category: crate::memory::MemoryCategory::ProjectContext,
                origin: crate::memory::MemoryOrigin::Inferred,
                durability: crate::memory::MemoryDurability::Permanent,
                confidence: 0.9,
                revision: 1,
                source_observation_ids: Vec::new(),
                title,
                content_sha256: normalize_content_sha256(&content),
                content,
                source_ref,
                evidence_ref: Some(evidence),
                pinned: false,
                conflict_group_id: None,
                expires_at: None,
                access_count: 0,
                last_used_at: None,
                created_at: now,
                updated_at: now,
            };
            match ctx.deps.memory_repo.upsert_memory(record.clone()).await {
                Ok(()) => {
                    emit_ignoring_closed(ctx, ControlEvent::MemoryAutoSaved { record }).await;
                }
                Err(err) => {
                    emit_ignoring_closed(
                        ctx,
                        ControlEvent::MemoryOperationFailed {
                            message: err.to_string(),
                        },
                    )
                    .await;
                }
            }
        }
    }
}

async fn handle_list_memories_cmd(
    ctx: &RuntimeCtx,
    scope: MemoryScopeFilter,
    query: Option<String>,
    include_expired: bool,
) {
    let now = unix_timestamp_secs();
    match ctx
        .deps
        .memory_repo
        .list_memories(&scope, query.as_deref(), include_expired, now, 200)
        .await
    {
        Ok(memories) => {
            emit_ignoring_closed(ctx, ControlEvent::MemoriesLoaded { scope, memories }).await;
        }
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: err.to_string(),
                },
            )
            .await;
        }
    }
}

async fn handle_save_memory_cmd(ctx: &RuntimeCtx, mut record: MemoryRecord) {
    let now = unix_timestamp_secs();
    record.content_sha256 = normalize_content_sha256(&record.content);
    record.updated_at = now;
    if record.created_at == 0 {
        record.created_at = now;
    }
    let scope_key = record.scope_key();
    let vec_id = memory_vector_id(&record.id);
    // Remove any stale vector before persisting edited content so outdated embeddings are never recalled.
    let _ = ctx
        .deps
        .vector_store
        .delete_vector(&vec_id, &scope_key)
        .await;
    let scope = match &record.project_id {
        Some(pid) => MemoryScopeFilter::GlobalAndProject(pid.clone()),
        None => MemoryScopeFilter::GlobalOnly,
    };
    if let Err(err) = ctx.deps.memory_repo.upsert_memory(record).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
        return;
    }
    handle_list_memories_cmd(ctx, scope, None, false).await;
}

async fn handle_delete_memory_cmd(ctx: &RuntimeCtx, id: MemoryId) {
    let existing = ctx.deps.memory_repo.get_memory(&id).await.ok().flatten();
    if let Err(err) = ctx.deps.memory_repo.delete_memory(&id).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
        return;
    }
    let scope = match existing.and_then(|m| m.project_id) {
        Some(pid) => MemoryScopeFilter::GlobalAndProject(pid),
        None => MemoryScopeFilter::GlobalOnly,
    };
    handle_list_memories_cmd(ctx, scope, None, false).await;
}

async fn handle_toggle_pin_memory_cmd(ctx: &RuntimeCtx, id: MemoryId, pinned: bool) {
    match ctx.deps.memory_repo.get_memory(&id).await {
        Ok(Some(mut rec)) => {
            rec.pinned = pinned;
            rec.updated_at = unix_timestamp_secs();
            handle_save_memory_cmd(ctx, rec).await;
        }
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: format!("Memory '{id}' not found."),
                },
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: err.to_string(),
                },
            )
            .await;
        }
    }
}

async fn handle_list_decisions_cmd(
    ctx: &RuntimeCtx,
    project_id: ProjectId,
    status_filter: Option<DecisionStatus>,
) {
    match ctx
        .deps
        .memory_repo
        .list_decisions(&project_id, status_filter, 200)
        .await
    {
        Ok(decisions) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::DecisionsLoaded {
                    project_id,
                    decisions,
                },
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: err.to_string(),
                },
            )
            .await;
        }
    }
}

async fn handle_save_decision_cmd(ctx: &RuntimeCtx, mut record: DecisionRecord) {
    let now = unix_timestamp_secs();
    record.updated_at = now;
    if record.created_at == 0 {
        record.created_at = now;
    }
    let scope_key = memory_scope_key(Some(&record.project_id));
    let _ = ctx
        .deps
        .vector_store
        .delete_vector(&decision_vector_id(&record.id), &scope_key)
        .await;
    let pid = record.project_id.clone();
    let dec_id = record.id.clone();
    let dec_summary = format!("{}: {}", record.title, record.summary);
    if let Err(err) = ctx.deps.memory_repo.upsert_decision(record).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
        return;
    }
    let obs_settings = ctx.settings_service.load().await.unwrap_or_default();
    spawn_lifecycle_observation(
        ctx,
        obs_settings.memory_capture_policy,
        &obs_settings.memory_settings,
        crate::memory::ObservationEventType::ProjectDecisionRecorded,
        Some(pid.clone()),
        None,
        format!("decision:{dec_id}"),
        dec_summary,
        serde_json::json!({ "decision_id": dec_id.as_str() }).to_string(),
    );
    handle_list_decisions_cmd(ctx, pid, None).await;
}

async fn handle_supersede_decision_cmd(
    ctx: &RuntimeCtx,
    old_id: DecisionId,
    mut new_decision: DecisionRecord,
) {
    let now = unix_timestamp_secs();
    new_decision.created_at = now;
    new_decision.updated_at = now;
    new_decision.status = DecisionStatus::Active;
    let pid = new_decision.project_id.clone();
    let dec_id = new_decision.id.clone();
    let dec_summary = format!(
        "Superseded {old_id} -> {}: {}",
        new_decision.title, new_decision.summary
    );
    if let Err(err) = ctx
        .deps
        .memory_repo
        .supersede_decision(&old_id, new_decision)
        .await
    {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
        return;
    }
    let obs_settings = ctx.settings_service.load().await.unwrap_or_default();
    spawn_lifecycle_observation(
        ctx,
        obs_settings.memory_capture_policy,
        &obs_settings.memory_settings,
        crate::memory::ObservationEventType::ProjectDecisionRecorded,
        Some(pid.clone()),
        None,
        format!("decision:{dec_id}"),
        dec_summary,
        serde_json::json!({ "decision_id": dec_id.as_str(), "superseded": old_id.as_str() })
            .to_string(),
    );
    handle_list_decisions_cmd(ctx, pid, None).await;
}

/// Non-blocking fire-and-record helper persisting sanitized lifecycle observations off the chat
/// hot path (`Task 59317 §4`). Never runs when capture is `Off` or `auto_observe_lifecycle` is false.
#[allow(clippy::too_many_arguments)]
fn spawn_lifecycle_observation(
    ctx: &RuntimeCtx,
    policy: MemoryCapturePolicy,
    mem_settings: &crate::memory::MemoryRuntimeSettings,
    event_type: crate::memory::ObservationEventType,
    project_id: Option<ProjectId>,
    session_id: Option<ConversationId>,
    source_ref: String,
    raw_content: String,
    metadata_json: String,
) {
    if policy == MemoryCapturePolicy::Off || !mem_settings.auto_observe_lifecycle {
        return;
    }
    let now = unix_timestamp_secs();
    let Some(obs) = crate::memory::build_sanitized_observation(
        event_type,
        project_id,
        session_id,
        source_ref,
        &raw_content,
        metadata_json,
        now,
    ) else {
        return;
    };
    let repo = Arc::clone(&ctx.deps.memory_repo);
    let auto_consolidate = mem_settings.auto_consolidation_enabled;
    let threshold = mem_settings.consolidation_observation_threshold.max(1);
    let obs_project_id = obs.project_id.clone();
    let task_ctx = if auto_consolidate {
        Some(ctx.clone())
    } else {
        None
    };
    tokio::spawn(async move {
        match repo.record_observation(obs).await {
            Ok(true) if auto_consolidate => {
                if let Some(bg_ctx) = task_ctx {
                    let scope = match obs_project_id {
                        Some(pid) => MemoryScopeFilter::GlobalAndProject(pid),
                        None => MemoryScopeFilter::GlobalOnly,
                    };
                    let check_now = unix_timestamp_secs();
                    if repo
                        .count_pending_observations(&scope, check_now)
                        .await
                        .unwrap_or(0)
                        >= threshold
                    {
                        handle_consolidate_memories_cmd(&bg_ctx, scope).await;
                    }
                }
            }
            Ok(_) => {}
            Err(err) => {
                tracing::debug!(error = %err, "failed to record lifecycle memory observation");
            }
        }
    });
}

async fn handle_delete_decision_cmd(ctx: &RuntimeCtx, id: DecisionId) {
    let existing = ctx.deps.memory_repo.get_decision(&id).await.ok().flatten();
    if let Err(err) = ctx.deps.memory_repo.delete_decision(&id).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
        return;
    }
    if let Some(dec) = existing {
        handle_list_decisions_cmd(ctx, dec.project_id, None).await;
    }
}

/// Queues (`Ask`) or persists (`AutoWithBadge`) deterministic candidates from `text` using
/// [`crate::memory::classify_memory_utterance`].
///
/// - Explicit save requests & corrections bypass `max_auto_candidates_per_session`, take priority,
///   and update equivalent existing memories (incrementing `revision`) instead of duplicating.
/// - Automatic candidates obey `max_auto_candidates_per_session` (default `2`).
/// - `TaskInstruction`, `TemporaryContext`, `QuotedOrExample`, and `Ambiguous` are never
///   persisted deterministically.
async fn maybe_capture_explicit_utterances(
    ctx: &RuntimeCtx,
    policy: MemoryCapturePolicy,
    mem_settings: &crate::memory::MemoryRuntimeSettings,
    project_id: Option<ProjectId>,
    conversation_id: &ConversationId,
    message_id: &MessageId,
    text: &str,
) {
    if policy == MemoryCapturePolicy::Off {
        return;
    }
    let source_ref = format!("conv:{conversation_id}:msg:{message_id}");
    let now = unix_timestamp_secs();
    let mut analyses = crate::memory::classify_memory_utterance(text);
    // Prioritize explicit save requests & corrections ahead of regular candidates.
    analyses.sort_by_key(|a| !a.is_explicit_save_request);

    let scope_filter = match &project_id {
        Some(pid) => MemoryScopeFilter::GlobalAndProject(pid.clone()),
        None => MemoryScopeFilter::GlobalOnly,
    };
    let existing = ctx
        .deps
        .memory_repo
        .list_memories(&scope_filter, None, false, now, 200)
        .await
        .unwrap_or_default();

    for analysis in analyses {
        if !analysis.is_persistable_candidate() {
            continue;
        }
        let Some(category) = analysis.suggested_category else {
            continue;
        };
        // Project-scoped context requires an active project; never leak it into Global.
        let (kind, storage_project_id) = match analysis.suggested_scope {
            crate::memory::MemoryScope::Project => match project_id.clone() {
                Some(pid) => (MemoryKind::Project, Some(pid)),
                None => continue,
            },
            crate::memory::MemoryScope::Global => (MemoryKind::Global, None),
        };
        let content: String = analysis
            .clause
            .chars()
            .take(crate::memory::MEMORY_CONTENT_MAX_CHARS)
            .collect();
        let title = analysis.build_title();
        let sha = normalize_content_sha256(&content);

        // Enforce per-session cap ONLY on non-explicit-save candidates.
        if !analysis.is_explicit_save_request {
            let cap = mem_settings.max_auto_candidates_per_session;
            let current_count = ctx
                .auto_memory_candidates_per_session
                .lock()
                .ok()
                .and_then(|m| m.get(conversation_id).copied())
                .unwrap_or(0);
            if current_count >= cap {
                continue;
            }
        }

        // Check if an equivalent memory already exists in the same scope + category.
        let existing_match = existing.iter().find(|m| {
            m.project_id == storage_project_id
                && m.kind == kind
                && (m.content_sha256 == sha
                    || (m.category == category
                        && analysis.is_explicit_save_request
                        && m.content.eq_ignore_ascii_case(&content)))
        });

        match policy {
            MemoryCapturePolicy::Off => {}
            MemoryCapturePolicy::Ask => {
                // Skip exact-duplicate already stored when not an explicit update.
                if existing_match.is_some() && !analysis.is_explicit_save_request {
                    continue;
                }
                let duplicate = ctx.pending_memory_candidates.lock().is_ok_and(|q| {
                    q.iter().any(|c| {
                        c.project_id == project_id
                            && c.conversation_id.as_ref() == Some(conversation_id)
                            && normalize_content_sha256(&c.content) == sha
                    })
                });
                if duplicate {
                    continue;
                }
                let candidate = MemoryCandidate {
                    id: crate::domain::new_ulid(),
                    kind,
                    project_id: project_id.clone(),
                    conversation_id: Some(conversation_id.clone()),
                    category,
                    origin: analysis.origin,
                    durability: analysis.durability,
                    confidence: analysis.confidence,
                    is_explicit_request: analysis.is_explicit_save_request,
                    supersedes_memory_id: existing_match.map(|m| m.id.clone()),
                    title,
                    content,
                    source_ref: source_ref.clone(),
                    evidence_ref: None,
                    created_at: now,
                };
                if !analysis.is_explicit_save_request
                    && let Ok(mut counts) = ctx.auto_memory_candidates_per_session.lock()
                {
                    *counts.entry(conversation_id.clone()).or_insert(0) += 1;
                }
                if let Ok(mut q) = ctx.pending_memory_candidates.lock() {
                    q.push(candidate.clone());
                }
                emit_ignoring_closed(ctx, ControlEvent::MemoryCandidateSuggested { candidate })
                    .await;
            }
            MemoryCapturePolicy::AutoWithBadge => {
                let record = if let Some(prev) = existing_match {
                    let mut updated = prev.clone();
                    updated.title = title;
                    updated.content = content;
                    updated.content_sha256 = sha;
                    updated.category = category;
                    updated.origin = analysis.origin;
                    updated.confidence = analysis.confidence;
                    updated.revision = prev.revision.saturating_add(1);
                    updated.source_ref = source_ref.clone();
                    updated.updated_at = now;
                    updated
                } else {
                    MemoryRecord {
                        id: MemoryId::new_ulid(),
                        kind,
                        project_id: storage_project_id,
                        category,
                        origin: analysis.origin,
                        durability: analysis.durability,
                        confidence: analysis.confidence,
                        revision: 1,
                        source_observation_ids: Vec::new(),
                        title,
                        content_sha256: sha,
                        content,
                        source_ref: source_ref.clone(),
                        evidence_ref: None,
                        pinned: false,
                        conflict_group_id: None,
                        expires_at: None,
                        access_count: 0,
                        last_used_at: None,
                        created_at: now,
                        updated_at: now,
                    }
                };
                if !analysis.is_explicit_save_request
                    && let Ok(mut counts) = ctx.auto_memory_candidates_per_session.lock()
                {
                    *counts.entry(conversation_id.clone()).or_insert(0) += 1;
                }
                match ctx.deps.memory_repo.upsert_memory(record.clone()).await {
                    Ok(()) => {
                        emit_ignoring_closed(ctx, ControlEvent::MemoryAutoSaved { record }).await;
                    }
                    Err(err) => {
                        emit_ignoring_closed(
                            ctx,
                            ControlEvent::MemoryOperationFailed {
                                message: err.to_string(),
                            },
                        )
                        .await;
                    }
                }
            }
        }
    }
}

async fn handle_approve_memory_candidate_cmd(
    ctx: &RuntimeCtx,
    candidate_id: String,
    active_project_id: Option<ProjectId>,
) {
    let candidate = ctx.pending_memory_candidates.lock().ok().and_then(|mut q| {
        let idx = q.iter().position(|c| c.id == candidate_id)?;
        // Strict scope check: never approve a Project A candidate while Project B is active.
        if q[idx].project_id != active_project_id {
            return None;
        }
        Some(q.remove(idx))
    });
    let Some(cand) = candidate else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: "Memory candidate missing or does not match active project scope."
                    .to_owned(),
            },
        )
        .await;
        return;
    };
    let now = unix_timestamp_secs();
    // Global memories are never project-tagged in storage; the candidate's project tag only
    // scopes the pending queue (strict approval check above).
    let stored_project_id = if cand.kind == MemoryKind::Global {
        None
    } else {
        cand.project_id.clone()
    };
    let record = if let Some(ref existing_id) = cand.supersedes_memory_id
        && let Ok(Some(mut prev)) = ctx.deps.memory_repo.get_memory(existing_id).await
    {
        prev.title = cand.title;
        prev.content_sha256 = normalize_content_sha256(&cand.content);
        prev.content = cand.content;
        prev.category = cand.category;
        prev.origin = crate::memory::MemoryOrigin::Explicit;
        prev.durability = cand.durability;
        prev.confidence = cand.confidence.clamp(0.0, 1.0);
        prev.revision = prev.revision.saturating_add(1);
        prev.source_ref = cand.source_ref;
        prev.updated_at = now;
        prev
    } else {
        MemoryRecord {
            id: MemoryId::new_ulid(),
            kind: cand.kind,
            project_id: stored_project_id,
            category: cand.category,
            origin: crate::memory::MemoryOrigin::Explicit,
            durability: cand.durability,
            confidence: cand.confidence.clamp(0.0, 1.0),
            revision: 1,
            source_observation_ids: Vec::new(),
            title: cand.title,
            content_sha256: normalize_content_sha256(&cand.content),
            content: cand.content,
            source_ref: cand.source_ref,
            evidence_ref: cand.evidence_ref,
            pinned: false,
            conflict_group_id: None,
            expires_at: None,
            access_count: 0,
            last_used_at: None,
            created_at: now,
            updated_at: now,
        }
    };
    if let Err(err) = ctx.deps.memory_repo.upsert_memory(record).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
        return;
    }
    emit_ignoring_closed(ctx, ControlEvent::MemoryCandidateResolved { candidate_id }).await;
    let scope = match cand.project_id {
        Some(pid) => MemoryScopeFilter::GlobalAndProject(pid),
        None => MemoryScopeFilter::GlobalOnly,
    };
    handle_list_memories_cmd(ctx, scope, None, false).await;
}

async fn handle_dismiss_memory_conflict_cmd(ctx: &RuntimeCtx, group_id: String, pair_key: String) {
    let now = unix_timestamp_secs();
    if let Err(err) = ctx
        .deps
        .memory_repo
        .dismiss_conflict_pair(&pair_key, now)
        .await
    {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
        return;
    }
    let _ = ctx.deps.memory_repo.clear_conflict_group(&group_id).await;
}

async fn resolve_semantic_consolidation_ctx(
    ctx: &RuntimeCtx,
) -> Option<crate::memory_consolidation::SemanticConsolidationContext> {
    let model_entry = ctx.model_cache.lock().ok().and_then(|cache| {
        cache
            .iter()
            .find(|(_, info)| info.loaded)
            .map(|((pid, mid), _)| (pid.clone(), mid.clone()))
    });
    let (provider_id, model_id) = model_entry?;
    let provider = ctx.registry.read().await.get(&provider_id).cloned()?;
    let needs_gpu_lock = match provider.kind() {
        ProviderKind::Lemonade => true,
        ProviderKind::OpenAiCompatible => ctx
            .deps
            .providers
            .list_providers()
            .await
            .ok()
            .and_then(|list| {
                list.into_iter()
                    .find(|p| p.id == provider_id)
                    .map(|p| is_loopback_endpoint_url(&p.base_url))
            })
            .unwrap_or(false),
    };
    Some(crate::memory_consolidation::SemanticConsolidationContext {
        provider,
        model_id,
        gpu_inference_lock: needs_gpu_lock.then(|| Arc::clone(&ctx.gpu_inference_lock)),
    })
}

async fn handle_consolidate_memories_cmd(ctx: &RuntimeCtx, scope: MemoryScopeFilter) {
    let now = unix_timestamp_secs();
    let settings = ctx.settings_service.load().await.unwrap_or_default();

    // Step 1 (Task 59317 Phase 3): Deferred observation consolidation batch (idempotent, leased,
    // transactional, bounded GPU lock timeout).
    let semantic_ctx = if settings.memory_settings.semantic_extraction_enabled {
        resolve_semantic_consolidation_ctx(ctx).await
    } else {
        None
    };
    let obs_outcome = crate::memory_consolidation::run_deferred_consolidation_batch(
        ctx.deps.memory_repo.as_ref(),
        &scope,
        settings.memory_capture_policy,
        &settings.memory_settings,
        semantic_ctx.as_ref(),
        now,
        32,
        ctx.shutdown_token.child_token(),
    )
    .await
    .unwrap_or_default();

    for cand in obs_outcome.suggested_candidates {
        let sha = normalize_content_sha256(&cand.content);
        let dup = ctx.pending_memory_candidates.lock().is_ok_and(|q| {
            q.iter().any(|existing| {
                existing.project_id == cand.project_id
                    && normalize_content_sha256(&existing.content) == sha
            })
        });
        if !dup {
            if let Ok(mut q) = ctx.pending_memory_candidates.lock() {
                q.push(cand.clone());
            }
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryCandidateSuggested { candidate: cand },
            )
            .await;
        }
    }
    for saved in obs_outcome.auto_saved_records {
        emit_ignoring_closed(ctx, ControlEvent::MemoryAutoSaved { record: saved }).await;
    }

    // Step 2: Expiry purge, dedup, and conflict flagging over stored memories.
    let purged_expired = ctx
        .deps
        .memory_repo
        .purge_expired_memories(now)
        .await
        .unwrap_or(0);
    let records = match ctx
        .deps
        .memory_repo
        .list_memories(&scope, None, true, now, 500)
        .await
    {
        Ok(r) => r,
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: err.to_string(),
                },
            )
            .await;
            return;
        }
    };
    let dismissed: std::collections::HashSet<String> = ctx
        .deps
        .memory_repo
        .list_dismissed_conflicts()
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    let plan = crate::memory_audit_markdown::plan_enhanced_consolidation(
        &records,
        &dismissed,
        &std::collections::HashMap::new(),
        now,
    );
    let mut deduplicated = 0usize;
    for (dup_id, _scope_key) in plan.duplicate_deletes {
        if ctx
            .deps
            .memory_repo
            .delete_memory(&dup_id)
            .await
            .unwrap_or(false)
        {
            deduplicated += 1;
        }
    }
    for keeper in plan.keeper_updates {
        let _ = ctx.deps.memory_repo.upsert_memory(keeper).await;
    }
    let mut conflicts_flagged = 0usize;
    for (gid, ids) in plan.conflict_groups {
        if ctx
            .deps
            .memory_repo
            .mark_conflict_group(ids, gid)
            .await
            .is_ok()
        {
            conflicts_flagged += 1;
        }
    }
    emit_ignoring_closed(
        ctx,
        ControlEvent::MemoryConsolidationCompleted {
            report: MemoryConsolidationReport {
                purged_expired,
                deduplicated,
                conflicts_flagged,
                vectors_cleaned: purged_expired + deduplicated,
                observations_processed: obs_outcome.report.observations_processed,
                candidates_proposed: obs_outcome.report.candidates_proposed,
                memories_created: obs_outcome.report.memories_created,
                memories_updated: obs_outcome.report.memories_updated,
                semantic_used: obs_outcome.report.semantic_used,
                deferred_gpu_busy: obs_outcome.deferred_gpu_busy,
            },
        },
    )
    .await;
    handle_list_memories_cmd(ctx, scope, None, false).await;
}

async fn handle_audit_memories_cmd(ctx: &RuntimeCtx, scope: MemoryScopeFilter) {
    let now = unix_timestamp_secs();
    let records = match ctx
        .deps
        .memory_repo
        .list_memories(&scope, None, true, now, 500)
        .await
    {
        Ok(r) => r,
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: err.to_string(),
                },
            )
            .await;
            return;
        }
    };
    let dismissed: std::collections::HashSet<String> = ctx
        .deps
        .memory_repo
        .list_dismissed_conflicts()
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    let report = crate::memory_audit_markdown::audit_memories(
        &records,
        &dismissed,
        &std::collections::HashMap::new(),
        now,
        crate::memory_audit_markdown::DEFAULT_STALE_MEMORY_SECS,
    );
    emit_ignoring_closed(ctx, ControlEvent::MemoryAuditCompleted { report }).await;
}

async fn handle_export_memories_markdown_cmd(
    ctx: &RuntimeCtx,
    scope: MemoryScopeFilter,
    base_dir: Option<PathBuf>,
) {
    let Some(target_dir) = base_dir.or_else(|| ctx.deps.data_dir.clone()) else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: "No data directory configured for Markdown memory export.".to_owned(),
            },
        )
        .await;
        return;
    };
    let now = unix_timestamp_secs();
    let memories = match ctx
        .deps
        .memory_repo
        .list_memories(&scope, None, false, now, 500)
        .await
    {
        Ok(m) => m,
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: err.to_string(),
                },
            )
            .await;
            return;
        }
    };
    let projects = ctx
        .deps
        .projects
        .list_projects(true)
        .await
        .unwrap_or_default();
    let project_slugs: std::collections::HashMap<ProjectId, String> = projects
        .iter()
        .map(|p| {
            (
                p.id.clone(),
                crate::memory_audit_markdown::slugify_project_name(&p.name),
            )
        })
        .collect();
    let mut decisions = Vec::new();
    match &scope {
        MemoryScopeFilter::ProjectOnly(pid) | MemoryScopeFilter::GlobalAndProject(pid) => {
            if let Ok(decs) = ctx.deps.memory_repo.list_decisions(pid, None, 200).await {
                decisions.extend(decs);
            }
        }
        MemoryScopeFilter::GlobalOnly => {}
    }
    let files = crate::memory_audit_markdown::render_markdown_projection(
        &memories,
        &decisions,
        &project_slugs,
    );
    match crate::memory_audit_markdown::write_markdown_projection(
        &target_dir,
        &files,
        memories.len(),
        decisions.len(),
    ) {
        Ok(report) => {
            emit_ignoring_closed(ctx, ControlEvent::MemoryMarkdownExported { report }).await;
        }
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: format!("Markdown export failed: {err}"),
                },
            )
            .await;
        }
    }
}

async fn handle_import_memories_markdown_cmd(
    ctx: &RuntimeCtx,
    base_dir: Option<PathBuf>,
    overwrite_conflicts: bool,
) {
    let Some(target_dir) = base_dir.or_else(|| ctx.deps.data_dir.clone()) else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: "No data directory configured for Markdown memory import.".to_owned(),
            },
        )
        .await;
        return;
    };
    let now = unix_timestamp_secs();
    let mut existing = ctx
        .deps
        .memory_repo
        .list_memories(&MemoryScopeFilter::GlobalOnly, None, true, now, 500)
        .await
        .unwrap_or_default();
    let projects = ctx
        .deps
        .projects
        .list_projects(true)
        .await
        .unwrap_or_default();
    for proj in &projects {
        if let Ok(pm) = ctx
            .deps
            .memory_repo
            .list_memories(
                &MemoryScopeFilter::ProjectOnly(proj.id.clone()),
                None,
                true,
                now,
                500,
            )
            .await
        {
            existing.extend(pm);
        }
    }
    let plan = match crate::memory_audit_markdown::plan_markdown_import(
        &target_dir,
        &existing,
        overwrite_conflicts,
        now,
    ) {
        Ok(p) => p,
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: format!("Markdown import failed: {err}"),
                },
            )
            .await;
            return;
        }
    };

    let mut created = 0usize;
    for rec in plan.to_create {
        if ctx.deps.memory_repo.upsert_memory(rec).await.is_ok() {
            created += 1;
        }
    }
    let mut updated = 0usize;
    for rec in plan.to_update {
        let scope_key = rec.scope_key();
        let vec_id = memory_vector_id(&rec.id);
        let _ = ctx
            .deps
            .vector_store
            .delete_vector(&vec_id, &scope_key)
            .await;
        if ctx.deps.memory_repo.upsert_memory(rec).await.is_ok() {
            updated += 1;
        }
    }
    let report = crate::memory_audit_markdown::MarkdownImportReport {
        base_dir: target_dir,
        created,
        updated,
        unchanged: plan.unchanged_ids.len(),
        conflicts: plan.conflicts,
        validation_errors: plan.validation_errors,
    };
    emit_ignoring_closed(ctx, ControlEvent::MemoryMarkdownImported { report }).await;
    handle_list_memories_cmd(ctx, MemoryScopeFilter::GlobalOnly, None, false).await;
}

async fn handle_rebuild_memory_indexes_cmd(ctx: &RuntimeCtx) {
    match ctx.deps.memory_repo.rebuild_memory_indexes().await {
        Ok(indexed_records) => {
            emit_ignoring_closed(ctx, ControlEvent::MemoryIndexesRebuilt { indexed_records }).await;
        }
        Err(err) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::MemoryOperationFailed {
                    message: format!("Failed to rebuild memory indexes: {err}"),
                },
            )
            .await;
        }
    }
}

async fn handle_set_memory_capture_policy_cmd(ctx: &RuntimeCtx, policy: MemoryCapturePolicy) {
    let mut settings = ctx.settings_service.load().await.unwrap_or_default();
    settings.memory_capture_policy = policy;
    if let Err(err) = ctx.deps.settings.save(&settings).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
    }
}

async fn handle_update_memory_runtime_settings_cmd(
    ctx: &RuntimeCtx,
    memory_settings: crate::memory::MemoryRuntimeSettings,
) {
    let mut settings = ctx.settings_service.load().await.unwrap_or_default();
    settings.memory_settings = memory_settings;
    if let Err(err) = ctx.deps.settings.save(&settings).await {
        emit_ignoring_closed(
            ctx,
            ControlEvent::MemoryOperationFailed {
                message: err.to_string(),
            },
        )
        .await;
    }
}

async fn handle_save_message_to_memory_cmd(
    ctx: &RuntimeCtx,
    project_id: Option<ProjectId>,
    _conversation_id: Option<ConversationId>,
    title: String,
    content: String,
    source_ref: String,
) {
    let now = unix_timestamp_secs();
    let trimmed_content: String = content
        .trim()
        .chars()
        .take(crate::memory::MEMORY_CONTENT_MAX_CHARS)
        .collect();
    let trimmed_title: String = if title.trim().is_empty() {
        trimmed_content
            .lines()
            .next()
            .unwrap_or("Saved memory")
            .chars()
            .take(crate::memory::MEMORY_TITLE_MAX_CHARS)
            .collect()
    } else {
        title
            .trim()
            .chars()
            .take(crate::memory::MEMORY_TITLE_MAX_CHARS)
            .collect()
    };
    let kind = if project_id.is_some() {
        MemoryKind::Project
    } else {
        MemoryKind::Global
    };
    let record = MemoryRecord {
        id: MemoryId::new_ulid(),
        kind,
        project_id,
        category: if kind == MemoryKind::Project {
            crate::memory::MemoryCategory::ProjectContext
        } else {
            crate::memory::MemoryCategory::Preference
        },
        origin: crate::memory::MemoryOrigin::Explicit,
        durability: crate::memory::MemoryDurability::Permanent,
        confidence: 1.0,
        revision: 1,
        source_observation_ids: Vec::new(),
        title: trimmed_title,
        content_sha256: normalize_content_sha256(&trimmed_content),
        content: trimmed_content,
        source_ref,
        evidence_ref: Some(crate::state_store::EvidenceRef::UserConfirmed),
        pinned: false,
        conflict_group_id: None,
        expires_at: None,
        access_count: 0,
        last_used_at: None,
        created_at: now,
        updated_at: now,
    };
    handle_save_memory_cmd(ctx, record).await;
}

async fn handle_create_conversation_in_project_cmd(
    ctx: &RuntimeCtx,
    project_id: Option<ProjectId>,
    provider_id: Option<ProviderId>,
    model_id: Option<ModelId>,
) {
    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let project = if let Some(ref pid) = project_id {
        match ctx.deps.projects.get_project(pid).await {
            Ok(Some(p)) => Some(p),
            Ok(None) => {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!("Project '{pid}' not found.")),
                )
                .await;
                return;
            }
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        }
    } else {
        None
    };

    let eff_provider =
        provider_id.or_else(|| project.as_ref().and_then(|p| p.default_provider_id.clone()));
    let eff_model = model_id.or_else(|| project.as_ref().and_then(|p| p.default_model_id.clone()));
    let now = unix_timestamp_secs();
    let conv = ConversationRecord {
        id: ConversationId::new_ulid(),
        title: DEFAULT_CONVERSATION_TITLE.to_owned(),
        project_id,
        provider_id: eff_provider,
        model_id: eff_model,
        assistant_id: None,
        active_leaf_message_id: None,
        // Leave empty when bound to a project so project instructions resolve dynamically.
        system_prompt: if project.is_some() {
            String::new()
        } else {
            settings.default_system_prompt
        },
        params: SamplingParams::default(),
        archived: false,
        created_at: now,
        updated_at: now,
    };

    if let Err(err) = ctx
        .deps
        .conversations
        .create_conversation(conv.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationLoaded {
            conversation: conv,
            messages: Vec::new(),
        },
    )
    .await;
    emit_conversations_list(ctx).await;
}

async fn handle_assign_conversation_project_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    project_id: Option<ProjectId>,
) {
    if let Some(ref pid) = project_id {
        match ctx.deps.projects.get_project(pid).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!("Project '{pid}' not found.")),
                )
                .await;
                return;
            }
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        }
    }

    match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(mut conv)) => {
            conv.project_id = project_id;
            conv.updated_at = unix_timestamp_secs();
            if let Err(err) = ctx
                .deps
                .conversations
                .update_conversation(conv.clone())
                .await
            {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
            let messages = ctx
                .deps
                .conversations
                .list_active_branch(&conversation_id)
                .await
                .unwrap_or_default();
            emit_ignoring_closed(
                ctx,
                ControlEvent::ConversationLoaded {
                    conversation: conv,
                    messages,
                },
            )
            .await;
            emit_conversations_list(ctx).await;
        }
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("Conversation '{conversation_id}' not found.")),
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_archive_conversation_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    archived: bool,
) {
    match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(mut conv)) => {
            conv.archived = archived;
            conv.updated_at = unix_timestamp_secs();
            if let Err(err) = ctx
                .deps
                .conversations
                .update_conversation(conv.clone())
                .await
            {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
            emit_conversations_list(ctx).await;
        }
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("Conversation '{conversation_id}' not found.")),
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_fork_conversation_from_message_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    message_id: MessageId,
) {
    let source = match ctx
        .deps
        .conversations
        .get_conversation(&conversation_id)
        .await
    {
        Ok(Some(conv)) => conv,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("Conversation '{conversation_id}' not found.")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let branch = match ctx
        .deps
        .conversations
        .list_branch_to_message(&conversation_id, &message_id)
        .await
    {
        Ok(branch) if !branch.is_empty() => branch,
        Ok(_) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!(
                    "Message '{message_id}' not found in conversation '{conversation_id}'."
                )),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let now = unix_timestamp_secs();
    let forked_conv_id = ConversationId::new_ulid();
    let fork_title = if source.title.ends_with(" (Fork)") {
        source.title.clone()
    } else {
        format!("{} (Fork)", source.title)
    };
    let mut forked_conv = ConversationRecord {
        id: forked_conv_id.clone(),
        title: fork_title,
        project_id: source.project_id.clone(),
        provider_id: source.provider_id.clone(),
        model_id: source.model_id.clone(),
        assistant_id: source.assistant_id.clone(),
        active_leaf_message_id: None,
        system_prompt: source.system_prompt.clone(),
        params: source.params.clone(),
        archived: false,
        created_at: now,
        updated_at: now,
    };

    if let Err(err) = ctx
        .deps
        .conversations
        .create_conversation(forked_conv.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    let mut cloned_messages = Vec::with_capacity(branch.len());
    let mut prev_new_id: Option<MessageId> = None;
    for orig in branch {
        let new_id = MessageId::new_ulid();
        let cloned = Message {
            id: new_id.clone(),
            conversation_id: forked_conv_id.clone(),
            parent_id: prev_new_id.clone(),
            role: orig.role,
            content: orig.content,
            reasoning: orig.reasoning,
            status: orig.status,
            provider_id: orig.provider_id,
            model_id: orig.model_id,
            error_code: orig.error_code,
            error_message: orig.error_message,
            usage: orig.usage,
            metadata: orig.metadata,
            created_at: orig.created_at,
            completed_at: orig.completed_at,
        };
        if let Err(err) = ctx.deps.conversations.append_message(cloned.clone()).await {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
        prev_new_id = Some(new_id);
        cloned_messages.push(cloned);
    }

    forked_conv.active_leaf_message_id = prev_new_id;
    emit_ignoring_closed(
        ctx,
        ControlEvent::ConversationLoaded {
            conversation: forked_conv,
            messages: cloned_messages,
        },
    )
    .await;
    emit_conversations_list(ctx).await;
}

async fn handle_load_project_files_cmd(ctx: &RuntimeCtx, project_id: ProjectId) {
    match ctx.deps.projects.list_project_files(&project_id).await {
        Ok(files) => {
            emit_ignoring_closed(ctx, ControlEvent::ProjectFilesUpdated { project_id, files })
                .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn call_workspace_read_tool(
    ctx: &RuntimeCtx,
    project_id: &ProjectId,
    tool_name: &str,
    arguments: serde_json::Value,
) -> Result<String, String> {
    let root = resolve_project_root_dir(ctx, project_id)
        .await
        .ok_or_else(|| "Choose a project folder before browsing workspace files.".to_owned())?;
    let tool_ctx = ToolExecutionContext {
        project_id: Some(project_id.clone()),
        project_root: Some(root),
        conversation_id: None,
    };
    let result = ctx
        .deps
        .tool_registry
        .call_native(
            &tool_ctx,
            new_ulid(),
            &format!("coding__{tool_name}"),
            arguments,
            CancellationToken::new(),
        )
        .await
        .ok_or_else(|| "Coding Agent workspace tools are unavailable.".to_owned())?
        .map_err(|err| err.to_string())?;
    if result.result.is_error {
        return Err(result.result.content);
    }
    Ok(result.result.content)
}

async fn handle_browse_workspace_cmd(
    ctx: &RuntimeCtx,
    project_id: ProjectId,
    relative_path: String,
) {
    let entries = call_workspace_read_tool(
        ctx,
        &project_id,
        "list_dir",
        serde_json::json!({ "path": relative_path }),
    )
    .await
    .map(|text| {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    });
    emit_ignoring_closed(
        ctx,
        ControlEvent::WorkspaceEntriesLoaded {
            project_id,
            relative_path,
            entries,
        },
    )
    .await;
}

async fn handle_read_workspace_file_cmd(
    ctx: &RuntimeCtx,
    project_id: ProjectId,
    relative_path: String,
) {
    let content = call_workspace_read_tool(
        ctx,
        &project_id,
        "read_file",
        serde_json::json!({ "path": relative_path }),
    )
    .await
    .and_then(|text| {
        let prefix = format!("File: {relative_path}\n");
        text.strip_prefix(&prefix)
            .map(strip_workspace_line_numbers)
            .ok_or_else(|| "Workspace file preview returned an unexpected response.".to_owned())
    });
    emit_ignoring_closed(
        ctx,
        ControlEvent::WorkspaceFileLoaded {
            project_id,
            relative_path,
            content,
        },
    )
    .await;
}

/// Strips sequential 1-based `"N: "` line prefixes emitted by `coding::read_file` so
/// human-facing previews (Markdown rendering and `CodeEditor` gutter numbering) receive raw text.
fn strip_workspace_line_numbers(body: &str) -> String {
    if body.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = body.lines().collect();
    let mut stripped = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        let num = idx + 1;
        let prefix = format!("{num}: ");
        if let Some(rest) = line.strip_prefix(&prefix) {
            stripped.push(rest);
        } else if *line == format!("{num}:") {
            stripped.push("");
        } else {
            return body.to_owned();
        }
    }
    stripped.join("\n")
}

fn is_tool_call_json_parse_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("failed to parse tool call arguments")
        || (lower.contains("tool call") && lower.contains("json.exception.parse_error"))
        || (lower.contains("missing closing quote") && lower.contains("tool call"))
}

fn escape_unescaped_control_chars_in_json_strings(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    let mut in_string = false;
    let mut escaped = false;
    for ch in input.chars() {
        if in_string {
            if escaped {
                out.push(ch);
                escaped = false;
            } else {
                match ch {
                    '\\' => {
                        out.push(ch);
                        escaped = true;
                    }
                    '"' => {
                        out.push(ch);
                        in_string = false;
                    }
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => {
                        out.push_str(&format!("\\u{:04x}", c as u32));
                    }
                    _ => out.push(ch),
                }
            }
        } else {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
        }
    }
    out
}

fn parse_tool_arguments_lenient(raw: &str) -> serde_json::Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return serde_json::json!({});
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let serde_json::Value::String(inner) = &val
            && let Ok(nested) = serde_json::from_str::<serde_json::Value>(inner.trim())
            && (nested.is_object() || nested.is_array())
        {
            return nested;
        }
        return val;
    }
    let repaired = escape_unescaped_control_chars_in_json_strings(trimmed);
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&repaired) {
        return val;
    }
    serde_json::json!({ "raw": raw })
}

fn tool_activity_summary(tool_name: &str, arguments: &serde_json::Value) -> String {
    let safe_value = |key: &str| {
        arguments
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::split_whitespace)
            .map(|parts| parts.collect::<Vec<_>>().join(" "))
            .map(|value| value.chars().take(72).collect::<String>())
            .filter(|value| !value.is_empty())
    };
    match tool_name {
        "read_file" => safe_value("path").map_or_else(
            || "Read a workspace file".to_owned(),
            |path| format!("Read {path}"),
        ),
        "list_dir" => safe_value("path").map_or_else(
            || "Listed workspace files".to_owned(),
            |path| format!("Listed {path}"),
        ),
        "search_code" => safe_value("pattern").map_or_else(
            || "Searched workspace files".to_owned(),
            |pattern| format!("Searched for \"{pattern}\""),
        ),
        "propose_edit" => safe_value("path").map_or_else(
            || "Proposed a workspace edit".to_owned(),
            |path| format!("Proposed edit {path}"),
        ),
        "run_command" => safe_value("program").map_or_else(
            || "Ran a workspace command".to_owned(),
            |program| format!("Ran {program}"),
        ),
        "git_status" => "Checked Git status".to_owned(),
        "git_diff" => safe_value("path").map_or_else(
            || "Reviewed a Git diff".to_owned(),
            |path| format!("Reviewed Git diff for {path}"),
        ),
        "git_log" => "Read Git history".to_owned(),
        "git_commit" => "Created a Git commit".to_owned(),
        _ => format!("Use {tool_name}"),
    }
}

async fn handle_delete_project_file_cmd(
    ctx: &RuntimeCtx,
    project_id: ProjectId,
    file_id: ProjectFileId,
) {
    if let Err(err) = ctx
        .deps
        .projects
        .delete_project_file(&project_id, &file_id)
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    handle_load_project_files_cmd(ctx, project_id).await;
}

async fn handle_add_project_file_cmd(
    ctx: &RuntimeCtx,
    project_id: ProjectId,
    file: StagedImageInput,
    tasks: &mut JoinSet<()>,
) {
    let job_id = BackgroundJobId::new_ulid();
    let cancel = ctx.shutdown_token.child_token();
    ctx.active_jobs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(job_id.clone(), cancel.clone());

    let now = unix_timestamp_secs();
    let mut job = BackgroundJobRecord {
        id: job_id.clone(),
        project_id: Some(project_id.clone()),
        conversation_id: None,
        kind: "index_project_file".to_owned(),
        title: format!("Index project file: {}", file.filename),
        status: BackgroundJobStatus::Running,
        progress: 0.1,
        summary: "Reading and storing file…".to_owned(),
        error_message: None,
        checkpoint_json: serde_json::json!({ "filename": file.filename }),
        created_at: now,
        updated_at: now,
        completed_at: None,
    };
    let _ = ctx.deps.jobs.upsert_job(job.clone()).await;
    emit_background_jobs_list(ctx).await;

    let job_task_id = AgentTaskId::new(job_id.as_str());
    let job_tool_call_id = format!("job_index_{}", job_id.as_str());
    let job_started_at = Instant::now();
    ctx.activity
        .emit(
            &job_task_id,
            None,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::BackgroundJob,
                title: job.title.clone(),
                message_id: None,
                goal_summary: Some(format!("Index {}", file.filename)),
            },
        )
        .await;
    ctx.activity
        .emit(
            &job_task_id,
            None,
            AgentEventPayload::ToolStarted {
                tool_call_id: job_tool_call_id.clone(),
                step_id: None,
                tool_name: "index_project_file".to_owned(),
                server_name: "Background Jobs".to_owned(),
                description: format!("Index {}", file.filename),
                parallel_group_id: None,
            },
        )
        .await;

    let ctx_clone = ctx.clone();
    tasks.spawn(async move {
        let outcome: Result<(ProjectFileRecord, usize), String> = async {
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let bytes = match &file.source {
                StagedImageSource::Bytes(b) => b.clone(),
                StagedImageSource::FilePath(p) => ctx_clone
                    .deps
                    .blobs
                    .read_file_bounded(p, MAX_IMAGE_ATTACHMENT_BYTES)
                    .await
                    .map_err(|e| e.to_string())?,
            };
            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }
            let stored = ctx_clone
                .deps
                .blobs
                .store_attachment_bytes(file.filename.clone(), bytes.clone())
                .await
                .map_err(|e| e.to_string())?;

            job.progress = 0.55;
            job.summary = "Extracting text and indexing chunks…".to_owned();
            job.updated_at = unix_timestamp_secs();
            let _ = ctx_clone.deps.jobs.upsert_job(job.clone()).await;
            emit_background_jobs_list(&ctx_clone).await;

            if cancel.is_cancelled() {
                return Err("cancelled".to_owned());
            }

            let chunks = if is_image_mime(&stored.mime_type) {
                Vec::new()
            } else {
                let text = ctx_clone
                    .deps
                    .blobs
                    .extract_document_text(stored.mime_type.clone(), bytes)
                    .await
                    .map_err(|e| e.to_string())?;
                chunk_document_text(&text, 1200, 180)
            };
            let chunk_count = chunks.len();
            if chunk_count > 0 {
                ctx_clone
                    .activity
                    .emit(
                        &job_task_id,
                        None,
                        AgentEventPayload::ToolProgress {
                            tool_call_id: job_tool_call_id.clone(),
                            message: format!("Indexing {chunk_count} text chunks..."),
                            progress: ProgressIndicator::Determinate {
                                current: chunk_count as u64,
                                total: chunk_count as u64,
                                unit: "chunks".to_owned(),
                            },
                        },
                    )
                    .await;
            }

            let record = ProjectFileRecord {
                id: ProjectFileId::new_ulid(),
                project_id: project_id.clone(),
                filename: file.filename.clone(),
                mime_type: stored.mime_type,
                size_bytes: stored.size_bytes,
                sha256: stored.sha256,
                rel_path: stored.rel_path,
                created_at: unix_timestamp_secs(),
            };
            ctx_clone
                .deps
                .projects
                .add_project_file(record.clone(), chunks.clone())
                .await
                .map_err(|e| e.to_string())?;

            // Best-effort incremental vector indexing whenever an embedding model is installed
            // locally (degrades silently to FTS5 if none is installed or the provider is busy).
            if !chunks.is_empty()
                && let Some((embed_pid, embed_mid)) =
                    resolve_installed_embedding_model(&ctx_clone, None)
            {
                let embed_provider = ctx_clone.registry.read().await.get(&embed_pid).cloned();
                if let Some(embed_provider) = embed_provider
                    && embed_provider.as_embedding_provider().is_some()
                {
                    let docs: Vec<IndexableDocument> = chunks
                        .iter()
                        .enumerate()
                        .map(|(idx, text)| {
                            let chunk_idx = u32::try_from(idx).unwrap_or(u32::MAX);
                            let chunk_sha = format!("{}:{chunk_idx}:{}", record.sha256, text.len());
                            let hit = ProjectChunkHit {
                                file_id: record.id.clone(),
                                filename: record.filename.clone(),
                                chunk_index: chunk_idx,
                                sha256: chunk_sha.clone(),
                                content: text.clone(),
                            };
                            IndexableDocument {
                                id: format!("{}:{chunk_idx}", record.id.as_str()),
                                content: text.clone(),
                                content_sha256: chunk_sha,
                                metadata_json: serde_json::to_string(&hit).unwrap_or_default(),
                            }
                        })
                        .collect();
                    let scope_key = format!("project:{}", project_id);
                    let indexer =
                        IncrementalVectorIndexer::new(Arc::clone(&ctx_clone.deps.vector_store));
                    let _ = tokio::time::timeout(
                        Duration::from_secs(15),
                        indexer.index_documents(
                            &scope_key,
                            &docs,
                            embed_provider.as_embedding_provider(),
                            Some(&embed_mid),
                            cancel.clone(),
                        ),
                    )
                    .await;
                }
            }
            Ok((record, chunk_count))
        }
        .await;

        ctx_clone
            .active_jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&job_id);

        let finished_at = unix_timestamp_secs();
        let elapsed_ms = u64::try_from(job_started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        job.updated_at = finished_at;
        job.completed_at = Some(finished_at);
        match outcome {
            Ok((rec, chunk_count)) => {
                let summary = format!("Indexed '{}' ({chunk_count} chunks)", rec.filename);
                job.status = BackgroundJobStatus::Completed;
                job.progress = 1.0;
                job.summary = summary.clone();
                job.checkpoint_json = serde_json::json!({
                    "file_id": rec.id.as_str(),
                    "filename": rec.filename,
                    "chunks": chunk_count,
                });
                let _ = ctx_clone.deps.jobs.upsert_job(job).await;
                ctx_clone
                    .activity
                    .emit(
                        &job_task_id,
                        None,
                        AgentEventPayload::ToolCompleted {
                            tool_call_id: job_tool_call_id,
                            tool_name: "index_project_file".to_owned(),
                            result_summary: summary.clone(),
                            duration_ms: Some(elapsed_ms),
                            partial_result: None,
                        },
                    )
                    .await;
                ctx_clone
                    .activity
                    .emit(
                        &job_task_id,
                        None,
                        AgentEventPayload::AgentCompleted {
                            summary,
                            duration_ms: Some(elapsed_ms),
                        },
                    )
                    .await;
                handle_load_project_files_cmd(&ctx_clone, project_id).await;
            }
            Err(err) if cancel.is_cancelled() || err == "cancelled" => {
                job.status = BackgroundJobStatus::Cancelled;
                job.summary = "Cancelled".to_owned();
                let _ = ctx_clone.deps.jobs.upsert_job(job).await;
                ctx_clone
                    .activity
                    .emit(
                        &job_task_id,
                        None,
                        AgentEventPayload::AgentCancelled {
                            reason: "Cancelled by user".to_owned(),
                            interrupted_by_restart: false,
                        },
                    )
                    .await;
            }
            Err(err) => {
                job.status = BackgroundJobStatus::Failed;
                job.error_message = Some(err.clone());
                job.summary = format!("Failed: {err}");
                let _ = ctx_clone.deps.jobs.upsert_job(job).await;
                ctx_clone
                    .activity
                    .emit(
                        &job_task_id,
                        None,
                        AgentEventPayload::ToolFailed {
                            tool_call_id: job_tool_call_id,
                            tool_name: "index_project_file".to_owned(),
                            error: err.clone(),
                            duration_ms: Some(elapsed_ms),
                            recoverable: true,
                        },
                    )
                    .await;
                ctx_clone
                    .activity
                    .emit(
                        &job_task_id,
                        None,
                        AgentEventPayload::AgentFailed {
                            error_code: Some("job_failed".to_owned()),
                            error: err.clone(),
                            recoverable: true,
                        },
                    )
                    .await;
                emit_ignoring_closed(&ctx_clone, ControlEvent::ErrorBanner(err)).await;
            }
        }
        emit_background_jobs_list(&ctx_clone).await;
    });
}

async fn handle_cancel_background_job_cmd(ctx: &RuntimeCtx, job_id: BackgroundJobId) {
    let token = ctx
        .active_jobs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&job_id);
    if let Some(token) = token {
        token.cancel();
    }
    if let Ok(jobs) = ctx.deps.jobs.list_jobs(32).await
        && let Some(mut job) = jobs.into_iter().find(|j| j.id == job_id)
        && job.status.is_active()
    {
        let now = unix_timestamp_secs();
        job.status = BackgroundJobStatus::Cancelled;
        job.summary = "Cancelled by user".to_owned();
        job.updated_at = now;
        job.completed_at = Some(now);
        let _ = ctx.deps.jobs.upsert_job(job).await;
        emit_background_jobs_list(ctx).await;
    }
}

async fn resolve_project_root_dir(ctx: &RuntimeCtx, project_id: &ProjectId) -> Option<PathBuf> {
    ctx.deps
        .projects
        .get_project(project_id)
        .await
        .ok()
        .flatten()
        .and_then(|p| p.root_dir)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

async fn load_resolved_skills(
    ctx: &RuntimeCtx,
    project_id: Option<&ProjectId>,
) -> Result<Vec<SkillRecord>, StorageError> {
    let project_root = if let Some(pid) = project_id {
        resolve_project_root_dir(ctx, pid)
            .await
            .map(|r| (pid.clone(), r))
    } else {
        None
    };
    let active_pair = project_root
        .as_ref()
        .map(|(pid, root)| (pid, root.as_path()));
    let mut skills = ctx.deps.skill_store.discover_skills(active_pair).await?;
    let overrides = ctx
        .deps
        .skills_repo
        .list_skill_enabled_overrides()
        .await
        .unwrap_or_default();
    for skill in &mut skills {
        if let Some(&enabled) = overrides.get(&skill.id) {
            skill.enabled = enabled;
        }
    }
    Ok(skills)
}

async fn emit_skills_list(ctx: &RuntimeCtx, project_id: Option<&ProjectId>) {
    match load_resolved_skills(ctx, project_id).await {
        Ok(disk_skills) => {
            let (skills, _) =
                crate::builtin_skills::merge_skills_with_builtins(disk_skills, HashMap::new());
            *ctx.skills_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = skills.clone();
            emit_ignoring_closed(ctx, ControlEvent::SkillsUpdated(skills)).await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn emit_prompt_templates_list(ctx: &RuntimeCtx) {
    match ctx.deps.skills_repo.list_prompt_templates().await {
        Ok(templates) => {
            emit_ignoring_closed(ctx, ControlEvent::PromptTemplatesUpdated(templates)).await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_reload_skills_cmd(ctx: &RuntimeCtx, project_id: Option<ProjectId>) {
    *ctx.last_skills_project_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = project_id.clone();
    emit_skills_list(ctx, project_id.as_ref()).await;
}

async fn handle_save_skill_cmd(ctx: &RuntimeCtx, request: SkillWriteRequest) {
    let project_id_for_reload = match &request.scope {
        SkillScope::Global => ctx
            .last_skills_project_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        SkillScope::Project(pid) => Some(pid.clone()),
    };
    let project_root = match &request.scope {
        SkillScope::Global => None,
        SkillScope::Project(pid) => resolve_project_root_dir(ctx, pid).await,
    };
    if let Err(err) = ctx
        .deps
        .skill_store
        .save_skill(request, project_root.as_deref())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_skills_list(ctx, project_id_for_reload.as_ref()).await;
}

async fn handle_install_skill_from_dir_cmd(
    ctx: &RuntimeCtx,
    source_dir: PathBuf,
    scope: SkillScope,
) {
    let project_id_for_reload = match &scope {
        SkillScope::Global => ctx
            .last_skills_project_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        SkillScope::Project(pid) => Some(pid.clone()),
    };
    let project_root = match &scope {
        SkillScope::Global => None,
        SkillScope::Project(pid) => resolve_project_root_dir(ctx, pid).await,
    };
    if let Err(err) = ctx
        .deps
        .skill_store
        .install_skill_from_dir(&source_dir, scope, project_root.as_deref())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_skills_list(ctx, project_id_for_reload.as_ref()).await;
}

async fn handle_set_skill_enabled_cmd(ctx: &RuntimeCtx, skill_id: SkillId, enabled: bool) {
    if let Err(err) = ctx
        .deps
        .skills_repo
        .set_skill_enabled(&skill_id, enabled)
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    let active_pid = ctx
        .last_skills_project_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    emit_skills_list(ctx, active_pid.as_ref()).await;
}

async fn handle_delete_skill_cmd(ctx: &RuntimeCtx, scope: SkillScope, slug: String) {
    let project_id_for_reload = match &scope {
        SkillScope::Global => ctx
            .last_skills_project_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        SkillScope::Project(pid) => Some(pid.clone()),
    };
    let project_root = match &scope {
        SkillScope::Global => None,
        SkillScope::Project(pid) => resolve_project_root_dir(ctx, pid).await,
    };
    if let Err(err) = ctx
        .deps
        .skill_store
        .delete_skill(scope, &slug, project_root.as_deref())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_skills_list(ctx, project_id_for_reload.as_ref()).await;
}

async fn handle_load_skill_reference_cmd(ctx: &RuntimeCtx, skill_id: SkillId, rel_path: String) {
    let source_dir = ctx
        .skills_cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|s| s.id == skill_id)
        .map(|s| PathBuf::from(&s.source_dir));
    let Some(dir) = source_dir.filter(|p| !p.as_os_str().is_empty()) else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Skill '{skill_id}' source directory not found.")),
        )
        .await;
        return;
    };
    match ctx
        .deps
        .skill_store
        .read_skill_reference(&dir, &rel_path, 65_536)
        .await
    {
        Ok(content) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::SkillReferenceLoaded {
                    skill_id,
                    rel_path,
                    content,
                },
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_upsert_prompt_template_cmd(ctx: &RuntimeCtx, mut template: PromptTemplateRecord) {
    template.variables = extract_template_variables(&template.body)
        .into_iter()
        .map(|v| v.name)
        .collect();
    let now = unix_timestamp_secs();
    if template.created_at == 0 {
        template.created_at = now;
    }
    template.updated_at = now;
    if let Err(err) = template.validate() {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    if let Err(err) = ctx.deps.skills_repo.upsert_prompt_template(template).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_prompt_templates_list(ctx).await;
}

async fn handle_delete_prompt_template_cmd(ctx: &RuntimeCtx, template_id: PromptTemplateId) {
    if let Err(err) = ctx
        .deps
        .skills_repo
        .delete_prompt_template(&template_id)
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_prompt_templates_list(ctx).await;
}

async fn resolve_tool_ctx_for_conversation(
    ctx: &RuntimeCtx,
    conversation: &ConversationRecord,
) -> ToolExecutionContext {
    let project_root = if let Some(ref pid) = conversation.project_id {
        resolve_project_root_dir(ctx, pid).await
    } else {
        None
    }
    .or_else(|| resolve_conversation_workspace_dir(ctx, Some(&conversation.id)));
    ToolExecutionContext {
        project_id: conversation.project_id.clone(),
        project_root,
        conversation_id: Some(conversation.id.clone()),
    }
}

fn resolve_conversation_workspace_dir(
    ctx: &RuntimeCtx,
    conversation_id: Option<&ConversationId>,
) -> Option<PathBuf> {
    let base = ctx.deps.default_workspaces_dir.as_ref()?;
    let cid = conversation_id?;
    let safe: String = cid
        .as_str()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe.is_empty() {
        return None;
    }
    let dir = base.join(safe);
    if std::fs::create_dir_all(&dir).is_ok() {
        Some(dir)
    } else {
        None
    }
}

/// Computes effective `LoadOptions` for local runtime loads so models like Gemma 4 / Qwen 3
/// never silently default to Lemonade's tiny 2048-token slot context window and truncate mid-answer.
async fn resolve_effective_load_options(
    ctx: &RuntimeCtx,
    provider_id: &ProviderId,
    provider: &Arc<dyn AiProvider>,
    model_id: &ModelId,
    mut options: LoadOptions,
) -> LoadOptions {
    if options.ctx_size.is_some() || provider.kind() != ProviderKind::Lemonade {
        return options;
    }

    if let Ok(Some(user_settings)) = ctx
        .deps
        .model_settings
        .get_model_settings(provider_id, model_id)
        .await
        && let Some(ov) = user_settings.context_length_override
        && ov >= 512
    {
        options.ctx_size = Some(ov);
        return options;
    }

    let ram_gib = if let Some(ref rt) = ctx.deps.managed_runtime {
        rt.detect_hardware().await.total_ram_gib
    } else {
        16.0
    };
    let mut default_ctx: u32 = if ram_gib < 12.0 { 8_192 } else { 16_384 };

    let cached_max_ctx = ctx
        .model_cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(provider_id.clone(), model_id.clone()))
        .and_then(|m| m.capabilities.context_length);
    if let Some(max_ctx) = cached_max_ctx
        && max_ctx >= 1024
    {
        default_ctx = default_ctx.min(max_ctx);
    }

    options.ctx_size = Some(default_ctx);
    options
}

const CONTEXT_BUDGET_ERROR_MESSAGE: &str = "This chat and its required instructions are too large for the active model's context. Shorten the message or choose a model with a larger context window.";

fn context_budget_error(report: &ContextAssemblyReport) -> Option<String> {
    (report.estimated_prompt_tokens > report.budget_tokens)
        .then(|| CONTEXT_BUDGET_ERROR_MESSAGE.to_owned())
}

/// Uses the context size actually requested for this loaded model instead of the provider's
/// advertised maximum when that maximum is larger than the active runtime allocation.
fn clamp_capabilities_to_loaded_context(
    caps: &mut ModelCapabilities,
    loaded_context_size: Option<u32>,
) {
    if let Some(loaded) = loaded_context_size.filter(|size| *size >= 512) {
        caps.context_length = Some(
            caps.context_length
                .map_or(loaded, |reported| reported.min(loaded)),
        );
    }
}

async fn active_unified_tools_for_turn(
    ctx: &RuntimeCtx,
    tool_ctx: &ToolExecutionContext,
) -> Vec<ToolDefinition> {
    let mcp_tools = active_mcp_tools_for_turn(ctx).await;
    ctx.deps
        .tool_registry
        .list_unified_tools(tool_ctx, mcp_tools)
}

async fn emit_goal_contract_snapshot(
    ctx: &RuntimeCtx,
    conversation_id: &ConversationId,
    contract: Option<GoalContract>,
) {
    let actions = ctx
        .executed_actions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(conversation_id)
        .cloned()
        .unwrap_or_default();
    let (drift, omissions) = match contract.as_ref() {
        Some(goal) => (
            Some(detect_goal_drift(goal, &actions)),
            Some(detect_omissions(goal, &actions)),
        ),
        None => (None, None),
    };
    emit_ignoring_closed(
        ctx,
        ControlEvent::GoalContractUpdated {
            conversation_id: conversation_id.clone(),
            contract,
            drift,
            omissions,
        },
    )
    .await;
}

async fn emit_goal_contract_if_any(ctx: &RuntimeCtx, conversation_id: &ConversationId) {
    if let Ok(Some(goal)) = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(conversation_id)
        .await
    {
        emit_goal_contract_snapshot(ctx, conversation_id, Some(goal)).await;
    }
}

async fn handle_set_goal_contract_cmd(ctx: &RuntimeCtx, contract: GoalContract) {
    let Some(conversation_id) = contract.conversation_id.clone() else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Goal contract must be bound to an active conversation.".to_owned(),
            ),
        )
        .await;
        return;
    };
    if let Err(err) = ctx
        .deps
        .goal_contracts
        .upsert_goal_contract(contract.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract)).await;
}

async fn handle_set_goal_plan_mode_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    enabled: bool,
) {
    let existing = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation_id)
        .await
        .ok()
        .flatten();
    let mut contract = match existing {
        Some(c) => c,
        None => {
            let conv = ctx
                .deps
                .conversations
                .get_conversation(&conversation_id)
                .await
                .ok()
                .flatten();
            let objective = conv
                .as_ref()
                .map(|c| c.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Active conversation goal".to_owned());
            let project_id = conv.and_then(|c| c.project_id);
            GoalContract::new(
                Some(conversation_id.clone()),
                project_id,
                objective,
                GoalScope::default(),
                Vec::new(),
                Vec::new(),
                enabled,
            )
        }
    };
    if enabled {
        let _ = contract.enter_planning("User enabled Plan Mode");
    } else {
        contract.plan_mode = false;
        if matches!(
            contract.state,
            crate::goal_integrity::GoalState::Planning
                | crate::goal_integrity::GoalState::AwaitingPlanApproval
        ) {
            contract.state = crate::goal_integrity::GoalState::Active;
            contract.updated_at = unix_timestamp_secs();
        }
    }
    if let Err(err) = ctx
        .deps
        .goal_contracts
        .upsert_goal_contract(contract.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract)).await;
}

async fn handle_propose_goal_plan_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    plan: ExecutionPlanProposal,
) {
    let existing = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation_id)
        .await
        .ok()
        .flatten();
    let mut contract = existing.unwrap_or_else(|| {
        GoalContract::new(
            Some(conversation_id.clone()),
            None,
            plan.summary.clone(),
            GoalScope::default(),
            Vec::new(),
            Vec::new(),
            true,
        )
    });
    if let Err(err) = contract.propose_plan(plan.clone()) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    if let Err(err) = ctx
        .deps
        .goal_contracts
        .upsert_goal_contract(contract.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract.clone())).await;

    // Mirror into the full Plan Mode ExecutionPlan so the interactive Plan Review UI stays synced.
    let plan_steps: Vec<PlanStepItem> = plan
        .steps
        .iter()
        .enumerate()
        .map(|(idx, step)| {
            let op_class = if step.mutating {
                PlanOperationClass::FileModification
            } else {
                PlanOperationClass::ReadOnly
            };
            PlanStepItem {
                id: step.id.clone(),
                order: idx + 1,
                title: step.title.clone(),
                short_description: step.tool_hint.clone().unwrap_or_default(),
                detailed_description: String::new(),
                expected_actions: Vec::new(),
                operation_class: op_class,
                depends_on: Vec::new(),
                expected_files: step
                    .target_paths
                    .iter()
                    .map(|p| PlanFileImpact {
                        path: p.clone(),
                        action: if step.mutating {
                            PlannedFileAction::Modify
                        } else {
                            PlannedFileAction::Inspect
                        },
                        resource_id: None,
                        lifecycle: ResourceLifecycleState::Planned,
                        actual_performed: false,
                    })
                    .collect(),
                risks: Vec::new(),
                completion_criteria: Vec::new(),
                status: if step.completed {
                    PlanItemStatus::Completed
                } else {
                    PlanItemStatus::Pending
                },
                actual_summary: None,
                non_idempotent: false,
                evidence: Vec::new(),
                blocked_reason: None,
            }
        })
        .collect();
    if !plan_steps.is_empty() {
        let exec_plan = PlanManager::create_plan(
            contract.project_id.clone(),
            Some(conversation_id),
            Some(contract.id),
            if plan.summary.trim().is_empty() {
                "Execution Plan".to_owned()
            } else {
                plan.summary.clone()
            },
            contract.objective,
            plan.summary,
            contract.constraints,
            plan_steps,
            Vec::new(),
            Vec::new(),
            contract
                .success_criteria
                .into_iter()
                .map(|c| c.description)
                .collect(),
        );
        persist_and_emit_plan(ctx, exec_plan).await;
    }
}

async fn handle_approve_goal_plan_cmd(ctx: &RuntimeCtx, conversation_id: ConversationId) {
    let Ok(Some(mut contract)) = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation_id)
        .await
    else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("No active Goal Contract to approve.".to_owned()),
        )
        .await;
        return;
    };
    if let Err(err) = contract.approve_plan() {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    if let Err(err) = ctx
        .deps
        .goal_contracts
        .upsert_goal_contract(contract.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract)).await;
}

async fn handle_reject_goal_plan_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    reason: Option<String>,
) {
    let Ok(Some(mut contract)) = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation_id)
        .await
    else {
        return;
    };
    let reason = reason.unwrap_or_else(|| "User rejected proposed plan".to_owned());
    if let Err(err) = contract.reject_plan(reason) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    if let Err(err) = ctx
        .deps
        .goal_contracts
        .upsert_goal_contract(contract.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract)).await;
}

async fn handle_switch_goal_subgoal_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    title: String,
    return_condition: String,
) {
    let Ok(Some(mut contract)) = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation_id)
        .await
    else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("No active Goal Contract for sub-goal switch.".to_owned()),
        )
        .await;
        return;
    };
    if let Err(err) = contract.switch_to_subgoal(title, return_condition) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    if let Err(err) = ctx
        .deps
        .goal_contracts
        .upsert_goal_contract(contract.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract)).await;
}

async fn handle_return_goal_subgoal_cmd(
    ctx: &RuntimeCtx,
    conversation_id: ConversationId,
    evidence: String,
) {
    let Ok(Some(mut contract)) = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation_id)
        .await
    else {
        return;
    };
    if let Err(err) = contract.return_from_subgoal(evidence) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    if let Err(err) = ctx
        .deps
        .goal_contracts
        .upsert_goal_contract(contract.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract)).await;
}

async fn handle_complete_goal_contract_cmd(ctx: &RuntimeCtx, conversation_id: ConversationId) {
    let Ok(Some(mut contract)) = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation_id)
        .await
    else {
        return;
    };
    if let Err(err) = contract.complete() {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract)).await;
        return;
    }
    if let Err(err) = ctx
        .deps
        .goal_contracts
        .upsert_goal_contract(contract.clone())
        .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    emit_goal_contract_snapshot(ctx, &conversation_id, Some(contract)).await;
}

async fn handle_clear_goal_contract_cmd(ctx: &RuntimeCtx, conversation_id: ConversationId) {
    if let Ok(Some(contract)) = ctx
        .deps
        .goal_contracts
        .get_goal_for_conversation(&conversation_id)
        .await
        && let Err(err) = ctx
            .deps
            .goal_contracts
            .delete_goal_contract(&contract.id)
            .await
    {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    ctx.executed_actions
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&conversation_id);
    emit_goal_contract_snapshot(ctx, &conversation_id, None).await;
}

async fn handle_open_resource_preview_cmd(
    ctx: &RuntimeCtx,
    resource_id: ResourceId,
    source_message_id: Option<MessageId>,
) {
    let resource = match ctx.deps.resources.get_resource(&resource_id).await {
        Ok(Some(res)) => res,
        Ok(None) => {
            let placeholder = Resource {
                id: resource_id.clone(),
                project_id: None,
                session_id: None,
                name: format!("Resource {resource_id}"),
                rel_path: None,
                storage_key: None,
                mime_type: None,
                size_bytes: None,
                resource_type: ResourceType::Other,
                origin: ResourceOrigin::ProjectExisting,
                lifecycle: ResourceLifecycleState::Unavailable,
                staged_edit_id: None,
                task_id: None,
                version: 1,
                created_at: unix_timestamp_secs(),
                updated_at: unix_timestamp_secs(),
            };
            let reason = format!(
                "Resource '{resource_id}' could not be found in the registry. It may have been removed or belongs to another workspace."
            );
            emit_ignoring_closed(
                ctx,
                ControlEvent::ResourcePreviewLoaded(ResourcePreviewPayload {
                    resource: placeholder,
                    preview_kind: PreviewKind::Unavailable {
                        reason: reason.clone(),
                    },
                    text_content: None,
                    tabular_rows: None,
                    staged_diff: None,
                    source_message_id,
                    truncated: false,
                    error: Some(reason),
                    structured_preview: None,
                }),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    if let Err(reason) = validate_resource_access(
        &resource,
        resource.project_id.as_ref(),
        resource.session_id.as_ref(),
    ) {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ResourcePreviewLoaded(ResourcePreviewPayload {
                resource,
                preview_kind: PreviewKind::Unavailable {
                    reason: reason.clone(),
                },
                text_content: None,
                tabular_rows: None,
                staged_diff: None,
                source_message_id,
                truncated: false,
                error: Some(reason),
                structured_preview: None,
            }),
        )
        .await;
        return;
    }

    let preview_kind = select_preview_kind(&resource);
    if matches!(preview_kind, PreviewKind::Unavailable { .. }) {
        let reason = match &preview_kind {
            PreviewKind::Unavailable { reason } => reason.clone(),
            _ => "Resource is unavailable".to_owned(),
        };
        emit_ignoring_closed(
            ctx,
            ControlEvent::ResourcePreviewLoaded(ResourcePreviewPayload {
                resource,
                preview_kind,
                text_content: None,
                tabular_rows: None,
                staged_diff: None,
                source_message_id,
                truncated: false,
                error: Some(reason),
                structured_preview: None,
            }),
        )
        .await;
        return;
    }

    let linked_staged_edit = resource.staged_edit_id.as_ref().and_then(|eid| {
        ctx.staged_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|e| e.id == *eid)
            .cloned()
    });

    let staged_diff = linked_staged_edit.as_ref().map(|e| e.unified_diff.clone());
    let mut structured_preview: Option<serde_json::Value> = None;

    let raw_text_result: Result<Option<String>, String> = if let Some(ref edit) = linked_staged_edit
    {
        Ok(Some(edit.proposed_content.clone()))
    } else if let Some(ref storage_key) = resource.storage_key {
        match ctx.deps.blobs.read_blob(storage_key).await {
            Ok(bytes) => {
                if matches!(preview_kind, PreviewKind::Image) {
                    Ok(None)
                } else {
                    let mime = resource
                        .mime_type
                        .clone()
                        .unwrap_or_else(|| "text/plain".to_owned());
                    ctx.deps
                        .blobs
                        .extract_document_text(mime, bytes)
                        .await
                        .map(Some)
                        .map_err(|e| e.to_string())
                }
            }
            Err(err) => Err(format!("Unable to read stored attachment: {err}")),
        }
    } else if let Some(ref rel_path) = resource.rel_path {
        let root_dir = if let Some(ref pid) = resource.project_id {
            resolve_project_root_dir(ctx, pid).await
        } else {
            None
        }
        .or_else(|| resolve_conversation_workspace_dir(ctx, resource.session_id.as_ref()));

        if let Some(root) = root_dir {
            let tool_ctx = ToolExecutionContext {
                project_id: resource.project_id.clone(),
                project_root: Some(root),
                conversation_id: resource.session_id.clone(),
            };
            let is_work_structured_format = matches!(
                preview_kind,
                PreviewKind::Pdf
                    | PreviewKind::Spreadsheet
                    | PreviewKind::Presentation
                    | PreviewKind::DocumentSummary
                    | PreviewKind::HtmlSandboxed
                    | PreviewKind::SvgSandboxed
                    | PreviewKind::MermaidDiagram
                    | PreviewKind::LatexSource
            );
            let work_attempt = if is_work_structured_format {
                ctx.deps
                    .tool_registry
                    .call_native(
                        &tool_ctx,
                        new_ulid(),
                        "work__preview_document",
                        serde_json::json!({ "path": rel_path }),
                        CancellationToken::new(),
                    )
                    .await
            } else {
                None
            };
            if let Some(Ok(out)) = work_attempt {
                if !out.result.is_error {
                    if let Ok(parsed) =
                        serde_json::from_str::<serde_json::Value>(&out.result.content)
                    {
                        let text = parsed
                            .get("preview_text")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        structured_preview = Some(parsed);
                        Ok(text)
                    } else {
                        Ok(Some(out.result.content))
                    }
                } else {
                    Err(out.result.content)
                }
            } else {
                match ctx
                    .deps
                    .tool_registry
                    .call_native(
                        &tool_ctx,
                        new_ulid(),
                        "coding__read_file",
                        serde_json::json!({ "path": rel_path }),
                        CancellationToken::new(),
                    )
                    .await
                {
                    Some(Ok(out)) if !out.result.is_error => {
                        let prefix = format!("File: {rel_path}\n");
                        let body = out
                            .result
                            .content
                            .strip_prefix(&prefix)
                            .map(strip_workspace_line_numbers)
                            .unwrap_or(out.result.content);
                        Ok(Some(body))
                    }
                    Some(Ok(out)) => Err(out.result.content),
                    Some(Err(err)) => Err(err.to_string()),
                    None => Err("Workspace file reader is unavailable.".to_owned()),
                }
            }
        } else {
            Err("No authorized workspace folder is attached to this resource.".to_owned())
        }
    } else {
        Err("Resource has no readable backing file or attachment blob.".to_owned())
    };

    let payload = match raw_text_result {
        Ok(Some(mut text)) => {
            let mut truncated = false;
            if text.len() > MAX_RESOURCE_PREVIEW_BYTES {
                let mut end = MAX_RESOURCE_PREVIEW_BYTES;
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                truncated = true;
            }
            let tabular_rows = if matches!(preview_kind, PreviewKind::Tabular) {
                let delim = if resource.name.to_ascii_lowercase().ends_with(".tsv") {
                    '\t'
                } else {
                    ','
                };
                Some(parse_tabular_preview(&text, delim))
            } else {
                None
            };
            ResourcePreviewPayload {
                resource,
                preview_kind,
                text_content: Some(text),
                tabular_rows,
                staged_diff,
                source_message_id,
                truncated,
                error: None,
                structured_preview,
            }
        }
        Ok(None) => ResourcePreviewPayload {
            resource,
            preview_kind,
            text_content: None,
            tabular_rows: None,
            staged_diff,
            source_message_id,
            truncated: false,
            error: None,
            structured_preview,
        },
        Err(reason) => ResourcePreviewPayload {
            resource,
            preview_kind: PreviewKind::Unavailable {
                reason: reason.clone(),
            },
            text_content: None,
            tabular_rows: None,
            staged_diff,
            source_message_id,
            truncated: false,
            error: Some(reason),
            structured_preview: None,
        },
    };

    emit_ignoring_closed(ctx, ControlEvent::ResourcePreviewLoaded(payload)).await;
}

async fn handle_list_project_artifact_versions_cmd(ctx: &RuntimeCtx, project_id: ProjectId) {
    match ctx
        .deps
        .artifact_versions
        .list_project_artifact_versions(&project_id)
        .await
    {
        Ok(versions) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ProjectArtifactVersionsLoaded {
                    project_id,
                    versions,
                },
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_update_artifact_acceptance_cmd(
    ctx: &RuntimeCtx,
    version_id: ArtifactVersionId,
    acceptance_status: ArtifactAcceptanceStatus,
    lifecycle_stage: ArtifactLifecycleStage,
) {
    match ctx
        .deps
        .artifact_versions
        .update_artifact_version_status(
            &version_id,
            None,
            Some(acceptance_status),
            Some(lifecycle_stage),
        )
        .await
    {
        Ok(Some(updated)) => {
            emit_ignoring_closed(ctx, ControlEvent::ArtifactVersionUpdated(updated)).await;
        }
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("Artifact version '{version_id}' was not found")),
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_compare_artifact_versions_cmd(
    ctx: &RuntimeCtx,
    project_id: ProjectId,
    base_version_id: ArtifactVersionId,
    target_version_id: ArtifactVersionId,
) {
    let base = match ctx
        .deps
        .artifact_versions
        .get_artifact_version(&base_version_id)
        .await
    {
        Ok(Some(v)) => v,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!(
                    "Base artifact version '{base_version_id}' was not found"
                )),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };
    let target = match ctx
        .deps
        .artifact_versions
        .get_artifact_version(&target_version_id)
        .await
    {
        Ok(Some(v)) => v,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!(
                    "Target artifact version '{target_version_id}' was not found"
                )),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };
    if base.project_id != project_id || target.project_id != project_id {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Cannot compare artifact versions from different projects.".to_owned(),
            ),
        )
        .await;
        return;
    }

    let root = resolve_project_root_dir(ctx, &project_id).await;
    if let Some(root_dir) = root {
        let tool_ctx = ToolExecutionContext {
            project_id: Some(project_id.clone()),
            project_root: Some(root_dir),
            conversation_id: target.session_id.clone(),
        };
        if let Some(Ok(out)) = ctx
            .deps
            .tool_registry
            .call_native(
                &tool_ctx,
                new_ulid(),
                "work__compare_artifact_versions",
                serde_json::json!({
                    "base_path": base.stored_path,
                    "target_path": target.stored_path,
                    "base_version_id": base_version_id.as_str(),
                    "target_version_id": target_version_id.as_str(),
                }),
                CancellationToken::new(),
            )
            .await
            && !out.result.is_error
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&out.result.content)
        {
            let summary = parsed
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("Comparison completed")
                .to_owned();
            let diff_text = parsed
                .get("unified_diff")
                .and_then(|v| v.as_str())
                .unwrap_or(&out.result.content)
                .to_owned();
            emit_ignoring_closed(
                ctx,
                ControlEvent::ArtifactDiffComputed {
                    project_id,
                    base_version_id,
                    target_version_id,
                    summary,
                    diff_text,
                },
            )
            .await;
            return;
        }
    }

    let summary = format!(
        "Metadata comparison: v{} ({}) -> v{} ({})",
        base.version_number, base.stored_path, target.version_number, target.stored_path
    );
    let diff_text = format!(
        "--- v{} ({})\n+++ v{} ({})\n@@ -1,2 +1,2 @@\n-sha256: {}\n-change: {}\n+sha256: {}\n+change: {}\n",
        base.version_number,
        base.stored_path,
        target.version_number,
        target.stored_path,
        base.content_sha256,
        base.change_description,
        target.content_sha256,
        target.change_description,
    );
    emit_ignoring_closed(
        ctx,
        ControlEvent::ArtifactDiffComputed {
            project_id,
            base_version_id,
            target_version_id,
            summary,
            diff_text,
        },
    )
    .await;
}

async fn handle_export_artifact_version_cmd(
    ctx: &RuntimeCtx,
    version_id: ArtifactVersionId,
    target_rel_path: String,
    target_format: String,
) {
    let safe_target = match validate_safe_relative_path(&target_rel_path) {
        Ok(p) => p,
        Err(reason) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(reason)).await;
            return;
        }
    };
    let version = match ctx
        .deps
        .artifact_versions
        .get_artifact_version(&version_id)
        .await
    {
        Ok(Some(v)) => v,
        Ok(None) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(format!("Artifact version '{version_id}' was not found")),
            )
            .await;
            return;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let Some(root_dir) = resolve_project_root_dir(ctx, &version.project_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Project workspace folder is unavailable for export.".to_owned(),
            ),
        )
        .await;
        return;
    };

    let tool_ctx = ToolExecutionContext {
        project_id: Some(version.project_id.clone()),
        project_root: Some(root_dir),
        conversation_id: version.session_id.clone(),
    };
    match ctx
        .deps
        .tool_registry
        .call_native(
            &tool_ctx,
            new_ulid(),
            "work__export_artifact",
            serde_json::json!({
                "source_path": version.stored_path,
                "target_path": safe_target,
                "format": target_format,
            }),
            CancellationToken::new(),
        )
        .await
    {
        Some(Ok(out)) if !out.result.is_error => {
            let _ = ctx
                .deps
                .artifact_versions
                .update_artifact_version_status(
                    &version_id,
                    None,
                    None,
                    Some(ArtifactLifecycleStage::Exported),
                )
                .await;
            emit_ignoring_closed(
                ctx,
                ControlEvent::ArtifactExported {
                    version_id,
                    exported_path: safe_target,
                    format: target_format,
                },
            )
            .await;
        }
        Some(Ok(out)) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(out.result.content)).await;
        }
        Some(Err(err)) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
        None => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ErrorBanner(
                    "Work Agent export provider is not registered.".to_owned(),
                ),
            )
            .await;
        }
    }
}

async fn persist_and_emit_plan(ctx: &RuntimeCtx, plan: ExecutionPlan) {
    if let Err(err) = ctx.deps.plans.upsert_plan(plan.clone()).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }
    let obs_settings = ctx.settings_service.load().await.unwrap_or_default();
    let plan_event = if plan.state == PlanLifecycleState::Completed {
        Some(crate::memory::ObservationEventType::PlanCompleted)
    } else if plan.revision <= 1 {
        Some(crate::memory::ObservationEventType::PlanCreated)
    } else {
        None
    };
    if let Some(ev_type) = plan_event {
        spawn_lifecycle_observation(
            ctx,
            obs_settings.memory_capture_policy,
            &obs_settings.memory_settings,
            ev_type,
            plan.project_id.clone(),
            plan.session_id.clone(),
            format!("plan:{}:rev:{}", plan.id, plan.revision),
            format!("Plan '{}' ({} steps)", plan.title, plan.steps.len()),
            serde_json::json!({ "plan_id": plan.id.as_str(), "state": plan.state.label() })
                .to_string(),
        );
    }
    if let Some(session_id) = plan.session_id.clone() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ExecutionPlanUpdated {
                conversation_id: session_id,
                plan: Some(plan),
            },
        )
        .await;
    }
}

async fn handle_upsert_execution_plan_cmd(ctx: &RuntimeCtx, plan: ExecutionPlan) {
    let issues = PlanValidator::validate(&plan);
    if !issues.is_empty()
        && matches!(
            plan.state,
            PlanLifecycleState::Approved | PlanLifecycleState::Executing
        )
    {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "Execution plan failed validation: {}",
                issues[0].message
            )),
        )
        .await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_edit_plan_step_cmd(
    ctx: &RuntimeCtx,
    plan_id: PlanId,
    step_id: String,
    title: String,
    short_description: String,
    operation_class: Option<PlanOperationClass>,
) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Execution plan '{plan_id}' not found.")),
        )
        .await;
        return;
    };
    if let Err(err) = PlanManager::edit_step(
        &mut plan,
        &step_id,
        title,
        short_description,
        operation_class,
    ) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_add_plan_step_cmd(ctx: &RuntimeCtx, plan_id: PlanId, step: PlanStepItem) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Execution plan '{plan_id}' not found.")),
        )
        .await;
        return;
    };
    if let Err(err) = PlanManager::add_step(&mut plan, step) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_remove_plan_step_cmd(ctx: &RuntimeCtx, plan_id: PlanId, step_id: String) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Execution plan '{plan_id}' not found.")),
        )
        .await;
        return;
    };
    if let Err(err) = PlanManager::remove_step(&mut plan, &step_id) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_reorder_plan_step_cmd(
    ctx: &RuntimeCtx,
    plan_id: PlanId,
    step_id: String,
    new_index: usize,
) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Execution plan '{plan_id}' not found.")),
        )
        .await;
        return;
    };
    if let Err(err) = PlanManager::reorder_step(&mut plan, &step_id, new_index) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_answer_plan_clarification_cmd(
    ctx: &RuntimeCtx,
    plan_id: PlanId,
    question_id: String,
    answer: String,
) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Execution plan '{plan_id}' not found.")),
        )
        .await;
        return;
    };
    if let Err(err) = PlanManager::answer_clarification(&mut plan, &question_id, answer) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_add_plan_requirement_cmd(ctx: &RuntimeCtx, plan_id: PlanId, requirement: String) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Execution plan '{plan_id}' not found.")),
        )
        .await;
        return;
    };
    if let Err(err) = PlanManager::add_requirement(&mut plan, requirement) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_approve_execution_plan_cmd(
    ctx: &RuntimeCtx,
    plan_id: PlanId,
    expected_revision: u32,
) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Execution plan '{plan_id}' not found.")),
        )
        .await;
        return;
    };
    if let Err(errors) = PlanManager::approve_revision(&mut plan, expected_revision) {
        let msg = errors
            .iter()
            .map(|e| e.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Cannot approve plan: {msg}")),
        )
        .await;
        return;
    }
    if let Err(err) = PlanManager::begin_execution(&mut plan) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    // Synchronize approval with the session's anchored GoalContract when present.
    if let Some(ref cid) = plan.session_id
        && let Ok(Some(mut contract)) = ctx.deps.goal_contracts.get_goal_for_conversation(cid).await
        && contract.plan_mode
    {
        let _ = contract.propose_plan(ExecutionPlanProposal {
            plan_id: plan.id.as_str().to_owned(),
            summary: plan.summary.clone(),
            steps: plan
                .steps
                .iter()
                .map(|s| ProposedPlanStep {
                    id: s.id.clone(),
                    title: s.title.clone(),
                    tool_hint: None,
                    target_paths: s.expected_files.iter().map(|f| f.path.clone()).collect(),
                    mutating: s.operation_class.is_protected_mutation(),
                    completed: false,
                })
                .collect(),
            approved: false,
            approved_at: None,
        });
        let _ = contract.approve_plan();
        if ctx
            .deps
            .goal_contracts
            .upsert_goal_contract(contract.clone())
            .await
            .is_ok()
        {
            emit_goal_contract_snapshot(ctx, cid, Some(contract)).await;
        }
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_reject_execution_plan_cmd(
    ctx: &RuntimeCtx,
    plan_id: PlanId,
    reason: Option<String>,
) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        return;
    };
    PlanManager::reject_or_cancel(&mut plan, reason.as_deref().unwrap_or("Rejected by user"));
    if let Some(ref cid) = plan.session_id
        && let Ok(Some(mut contract)) = ctx.deps.goal_contracts.get_goal_for_conversation(cid).await
        && contract.plan_mode
    {
        let _ = contract.reject_plan(reason.as_deref().unwrap_or("Rejected by user"));
        if ctx
            .deps
            .goal_contracts
            .upsert_goal_contract(contract.clone())
            .await
            .is_ok()
        {
            emit_goal_contract_snapshot(ctx, cid, Some(contract)).await;
        }
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_pause_execution_plan_cmd(ctx: &RuntimeCtx, plan_id: PlanId) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        return;
    };
    if let Err(err) = PlanManager::pause(&mut plan) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn handle_resume_execution_plan_cmd(ctx: &RuntimeCtx, plan_id: PlanId) {
    let Ok(Some(mut plan)) = ctx.deps.plans.get_plan(&plan_id).await else {
        return;
    };
    if let Err(err) = PlanManager::resume_from_checkpoint(&mut plan) {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err)).await;
        return;
    }
    persist_and_emit_plan(ctx, plan).await;
}

async fn record_and_emit_permission_audit(ctx: &RuntimeCtx, event: PermissionAuditEvent) {
    let _ = ctx
        .deps
        .permission_audit
        .record_permission_audit(event.clone())
        .await;
    emit_ignoring_closed(ctx, ControlEvent::PermissionAuditRecorded(event)).await;
}

async fn handle_set_approval_mode_cmd(
    ctx: &RuntimeCtx,
    project_id: Option<ProjectId>,
    mode: ToolApprovalMode,
    confirmed_full_access: bool,
) {
    if mode == ToolApprovalMode::FullAccess && !confirmed_full_access {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(
                "Enabling Full Access requires explicit user confirmation.".to_owned(),
            ),
        )
        .await;
        return;
    }
    let mut settings = match ctx.settings_service.load().await {
        Ok(s) => s,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };
    if let Some(ref pid) = project_id {
        settings
            .project_approval_modes
            .insert(pid.as_str().to_owned(), mode);
    } else {
        settings.tool_approval_mode = mode;
    }
    match ctx.settings_service.update(settings).await {
        Ok(saved) => {
            emit_ignoring_closed(ctx, ControlEvent::SettingsUpdated(saved)).await;
            let scope_desc = project_id
                .as_ref()
                .map(|p| format!("project '{}'", p.as_str()))
                .unwrap_or_else(|| "application default".to_owned());
            let audit = PermissionAuditEvent::new(
                project_id,
                None,
                ApprovalMode::from(mode),
                OperationCategory::Permission,
                "kestrel__set_approval_mode",
                Some(scope_desc.clone()),
                "allow",
                ApprovalSource::UserExplicit,
                if mode == ToolApprovalMode::FullAccess {
                    RiskLevel::High
                } else {
                    RiskLevel::Low
                },
                sha256_hex(format!("mode:{}|scope:{scope_desc}", mode.as_str()).as_bytes()),
                format!(
                    "User changed approval mode to '{}' for {scope_desc}.",
                    mode.label()
                ),
            );
            record_and_emit_permission_audit(ctx, audit).await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_load_permission_audit_cmd(
    ctx: &RuntimeCtx,
    project_id: Option<ProjectId>,
    limit: usize,
) {
    match ctx
        .deps
        .permission_audit
        .list_permission_audits(project_id.as_ref(), limit)
        .await
    {
        Ok(events) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::PermissionAuditLoaded { project_id, events },
            )
            .await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn resolve_tool_ctx_for_staged_edit(
    ctx: &RuntimeCtx,
    edit: &StagedEdit,
) -> ToolExecutionContext {
    let project_root = if let Some(ref pid) = edit.project_id {
        resolve_project_root_dir(ctx, pid).await
    } else {
        None
    }
    .or_else(|| resolve_conversation_workspace_dir(ctx, edit.conversation_id.as_ref()));
    ToolExecutionContext {
        project_id: edit.project_id.clone(),
        project_root,
        conversation_id: edit.conversation_id.clone(),
    }
}

async fn handle_apply_staged_edit_cmd(ctx: &RuntimeCtx, edit_id: StagedEditId) {
    let target = {
        let edits = ctx
            .staged_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        edits.iter().find(|e| e.id == edit_id).cloned()
    };
    let Some(mut edit) = target else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Staged edit '{edit_id}' not found.")),
        )
        .await;
        return;
    };
    if edit.status != StagedEditStatus::Pending && edit.status != StagedEditStatus::Accepted {
        return;
    }
    let tool_ctx = resolve_tool_ctx_for_staged_edit(ctx, &edit).await;
    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let effective_mode =
        ApprovalMode::from(settings.effective_approval_mode(edit.project_id.as_ref()));

    // Preserve a backup record in the Artifact Library before mutating an existing file.
    if let Some(ref pid) = edit.project_id {
        let backup_id = ArtifactVersionId::new_ulid();
        let filename = Path::new(&edit.rel_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&edit.rel_path)
            .to_owned();
        let backup_record = ArtifactVersionRecord {
            version_id: backup_id.clone(),
            resource_id: ResourceId::new(format!("staged:{}", edit.id.as_str())),
            project_id: pid.clone(),
            session_id: edit.conversation_id.clone(),
            original_filename: filename,
            stored_path: edit.rel_path.clone(),
            mime_type: None,
            category: crate::resources::ArtifactCategory::Other,
            version_number: 1,
            originating_task_id: None,
            parent_version_id: None,
            change_description: if edit.description.trim().is_empty() {
                format!("Pre-apply backup for {}", edit.rel_path)
            } else {
                format!("Pre-apply backup: {}", edit.description)
            },
            validation_status: ArtifactValidationStatus::Passed,
            acceptance_status: ArtifactAcceptanceStatus::Accepted,
            lifecycle_stage: ArtifactLifecycleStage::Accepted,
            content_sha256: edit
                .original_sha256
                .clone()
                .unwrap_or_else(|| sha256_hex(edit.original_content.as_bytes())),
            provenance: serde_json::json!({
                "staged_edit_id": edit.id.as_str(),
                "original_bytes": edit.original_content.len(),
                "proposed_bytes": edit.proposed_content.len(),
            }),
            created_at: unix_timestamp_secs(),
        };
        if ctx
            .deps
            .artifact_versions
            .upsert_artifact_version(backup_record)
            .await
            .is_ok()
        {
            edit.backup_version_id = Some(backup_id.as_str().to_owned());
        }
    }

    match ctx
        .deps
        .tool_registry
        .apply_staged_edit(&tool_ctx, &edit)
        .await
    {
        Ok(msg) => {
            edit.status = StagedEditStatus::Applied;
            let _ = ctx
                .deps
                .staged_edits_repo
                .upsert_staged_edit(edit.clone())
                .await;
            let snapshot = {
                let mut edits = ctx
                    .staged_edits
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(slot) = edits.iter_mut().find(|e| e.id == edit_id) {
                    *slot = edit.clone();
                }
                edits.clone()
            };
            emit_ignoring_closed(ctx, ControlEvent::StagedEditsUpdated(snapshot)).await;
            let audit = PermissionAuditEvent::new(
                edit.project_id.clone(),
                edit.conversation_id.clone(),
                effective_mode,
                if edit.original_sha256.is_none() {
                    OperationCategory::Create
                } else {
                    OperationCategory::Modify
                },
                "kestrel__apply_staged_edit",
                Some(edit.rel_path.clone()),
                "applied",
                ApprovalSource::UserExplicit,
                RiskLevel::Medium,
                sha256_hex(edit.proposed_content.as_bytes()),
                msg,
            );
            record_and_emit_permission_audit(ctx, audit).await;
        }
        Err(err) => {
            let err_str = err.to_string();
            if err_str.contains("changed on disk since this edit was staged")
                || err_str.to_ascii_lowercase().contains("stale")
            {
                edit.status = StagedEditStatus::Conflict;
                let _ = ctx
                    .deps
                    .staged_edits_repo
                    .upsert_staged_edit(edit.clone())
                    .await;
                let snapshot = {
                    let mut edits = ctx
                        .staged_edits
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Some(slot) = edits.iter_mut().find(|e| e.id == edit_id) {
                        *slot = edit.clone();
                    }
                    edits.clone()
                };
                emit_ignoring_closed(ctx, ControlEvent::StagedEditsUpdated(snapshot)).await;
            }
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err_str)).await;
        }
    }
}

async fn handle_apply_staged_hunk_cmd(
    ctx: &RuntimeCtx,
    edit_id: StagedEditId,
    hunk_index: usize,
    accept: bool,
) {
    let target = {
        let edits = ctx
            .staged_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        edits.iter().find(|e| e.id == edit_id).cloned()
    };
    let Some(mut edit) = target else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Staged edit '{edit_id}' not found.")),
        )
        .await;
        return;
    };
    if edit.status != StagedEditStatus::Pending && edit.status != StagedEditStatus::Accepted {
        return;
    }
    let tool_ctx = resolve_tool_ctx_for_staged_edit(ctx, &edit).await;
    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let effective_mode =
        ApprovalMode::from(settings.effective_approval_mode(edit.project_id.as_ref()));

    match ctx
        .deps
        .tool_registry
        .apply_staged_hunk(&tool_ctx, &edit, hunk_index, accept)
        .await
    {
        Ok(updated) => {
            let _ = ctx
                .deps
                .staged_edits_repo
                .upsert_staged_edit(updated.clone())
                .await;
            let snapshot = {
                let mut edits = ctx
                    .staged_edits
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(slot) = edits.iter_mut().find(|e| e.id == edit_id) {
                    *slot = updated.clone();
                }
                edits.clone()
            };
            emit_ignoring_closed(ctx, ControlEvent::StagedEditsUpdated(snapshot)).await;
            let audit = PermissionAuditEvent::new(
                updated.project_id.clone(),
                updated.conversation_id.clone(),
                effective_mode,
                OperationCategory::Modify,
                "kestrel__apply_staged_hunk",
                Some(updated.rel_path.clone()),
                if accept {
                    "hunk_applied"
                } else {
                    "hunk_rejected"
                },
                ApprovalSource::UserExplicit,
                RiskLevel::Medium,
                sha256_hex(format!("{}:{hunk_index}:{accept}", updated.id.as_str()).as_bytes()),
                if accept {
                    format!(
                        "Accepted and applied hunk #{} in '{}'.",
                        hunk_index + 1,
                        updated.rel_path
                    )
                } else {
                    format!(
                        "Rejected hunk #{} in '{}'.",
                        hunk_index + 1,
                        updated.rel_path
                    )
                },
            );
            record_and_emit_permission_audit(ctx, audit).await;
        }
        Err(err) => {
            let err_str = err.to_string();
            if err_str.contains("changed on disk since this edit was staged")
                || err_str.to_ascii_lowercase().contains("stale")
            {
                edit.status = StagedEditStatus::Conflict;
                let _ = ctx
                    .deps
                    .staged_edits_repo
                    .upsert_staged_edit(edit.clone())
                    .await;
                let snapshot = {
                    let mut edits = ctx
                        .staged_edits
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Some(slot) = edits.iter_mut().find(|e| e.id == edit_id) {
                        *slot = edit.clone();
                    }
                    edits.clone()
                };
                emit_ignoring_closed(ctx, ControlEvent::StagedEditsUpdated(snapshot)).await;
            }
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err_str)).await;
        }
    }
}

async fn handle_reject_staged_edit_cmd(ctx: &RuntimeCtx, edit_id: StagedEditId) {
    let updated_edit = {
        let mut edits = ctx
            .staged_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut found = None;
        if let Some(slot) = edits.iter_mut().find(|e| e.id == edit_id) {
            slot.status = StagedEditStatus::Rejected;
            found = Some(slot.clone());
        }
        (found, edits.clone())
    };
    if let Some(edit) = updated_edit.0 {
        let _ = ctx
            .deps
            .staged_edits_repo
            .upsert_staged_edit(edit.clone())
            .await;
        let settings = ctx.settings_service.load().await.unwrap_or_default();
        let effective_mode =
            ApprovalMode::from(settings.effective_approval_mode(edit.project_id.as_ref()));
        let audit = PermissionAuditEvent::new(
            edit.project_id.clone(),
            edit.conversation_id.clone(),
            effective_mode,
            OperationCategory::Modify,
            "kestrel__reject_staged_edit",
            Some(edit.rel_path.clone()),
            "rejected",
            ApprovalSource::DeniedByUser,
            RiskLevel::Low,
            sha256_hex(edit.id.as_str().as_bytes()),
            format!("User rejected staged edit for '{}'.", edit.rel_path),
        );
        record_and_emit_permission_audit(ctx, audit).await;
    }
    emit_ignoring_closed(ctx, ControlEvent::StagedEditsUpdated(updated_edit.1)).await;
}

async fn handle_accept_all_staged_edits_cmd(ctx: &RuntimeCtx, project_id: Option<ProjectId>) {
    let pending_ids: Vec<StagedEditId> = {
        let edits = ctx
            .staged_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        edits
            .iter()
            .filter(|e| {
                matches!(
                    e.status,
                    StagedEditStatus::Pending | StagedEditStatus::Accepted
                ) && (project_id.is_none() || e.project_id == project_id)
            })
            .map(|e| e.id.clone())
            .collect()
    };
    for id in pending_ids {
        handle_apply_staged_edit_cmd(ctx, id).await;
    }
}

async fn handle_reject_all_staged_edits_cmd(ctx: &RuntimeCtx, project_id: Option<ProjectId>) {
    let pending_ids: Vec<StagedEditId> = {
        let edits = ctx
            .staged_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        edits
            .iter()
            .filter(|e| {
                matches!(
                    e.status,
                    StagedEditStatus::Pending | StagedEditStatus::Accepted
                ) && (project_id.is_none() || e.project_id == project_id)
            })
            .map(|e| e.id.clone())
            .collect()
    };
    for id in pending_ids {
        handle_reject_staged_edit_cmd(ctx, id).await;
    }
}

async fn handle_rollback_staged_edit_cmd(ctx: &RuntimeCtx, edit_id: StagedEditId) {
    let target = {
        let edits = ctx
            .staged_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        edits.iter().find(|e| e.id == edit_id).cloned()
    };
    let Some(mut edit) = target else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!("Staged edit '{edit_id}' not found.")),
        )
        .await;
        return;
    };
    if edit.status != StagedEditStatus::Applied {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("Only applied edits can be rolled back.".to_owned()),
        )
        .await;
        return;
    }
    let tool_ctx = resolve_tool_ctx_for_staged_edit(ctx, &edit).await;
    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let effective_mode =
        ApprovalMode::from(settings.effective_approval_mode(edit.project_id.as_ref()));

    match ctx
        .deps
        .tool_registry
        .rollback_staged_edit(&tool_ctx, &edit)
        .await
    {
        Ok(msg) => {
            edit.status = StagedEditStatus::RolledBack;
            let _ = ctx
                .deps
                .staged_edits_repo
                .upsert_staged_edit(edit.clone())
                .await;
            let snapshot = {
                let mut edits = ctx
                    .staged_edits
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(slot) = edits.iter_mut().find(|e| e.id == edit_id) {
                    *slot = edit.clone();
                }
                edits.clone()
            };
            emit_ignoring_closed(ctx, ControlEvent::StagedEditsUpdated(snapshot)).await;
            let audit = PermissionAuditEvent::new(
                edit.project_id.clone(),
                edit.conversation_id.clone(),
                effective_mode,
                OperationCategory::Modify,
                "kestrel__rollback_staged_edit",
                Some(edit.rel_path.clone()),
                "rolled_back",
                ApprovalSource::UserExplicit,
                RiskLevel::Medium,
                sha256_hex(edit.original_content.as_bytes()),
                msg,
            );
            record_and_emit_permission_audit(ctx, audit).await;
        }
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn handle_managed_runtime_cmd(ctx: &RuntimeCtx, restart: bool, tasks: &mut JoinSet<()>) {
    let Some(rt) = ctx.deps.managed_runtime.clone() else {
        return;
    };
    let ctx_clone = ctx.clone();
    tasks.spawn(async move {
        let hw = rt.detect_hardware().await;
        emit_ignoring_closed(&ctx_clone, ControlEvent::HostHardwareDetected(hw)).await;

        let initial_status = rt.status();
        emit_ignoring_closed(
            &ctx_clone,
            ControlEvent::ManagedRuntimeStatusUpdated(initial_status),
        )
        .await;

        let cancel = ctx_clone.shutdown_token.child_token();
        let final_status = if restart {
            rt.restart(cancel.clone()).await
        } else {
            rt.ensure_started(cancel.clone()).await
        };
        let is_ready = final_status.state.is_ready();
        emit_ignoring_closed(
            &ctx_clone,
            ControlEvent::ManagedRuntimeStatusUpdated(final_status),
        )
        .await;

        if is_ready {
            // Automatically probe & refresh local installed models via `run_refresh_models`
            // so `model_cache` and `model_settings` overrides are populated and the sole
            // installed model auto-selects cleanly.
            let local_id = ProviderId::new(BUILTIN_LEMONADE_PROVIDER_ID);
            let maybe_provider = ctx_clone.registry.read().await.get(&local_id).cloned();
            if let Some(provider) = maybe_provider {
                let _ =
                    run_probe_provider(ctx_clone.clone(), local_id.clone(), Some(provider.clone()))
                        .await;
                run_refresh_models(
                    ctx_clone,
                    local_id,
                    Some(provider),
                    ModelListFilter::InstalledOnly,
                )
                .await;
            }
        }
    });
}

async fn handle_install_starter_model_cmd(
    ctx: &RuntimeCtx,
    provider_id: ProviderId,
    model_id: ModelId,
    tasks: &mut JoinSet<()>,
) {
    let Some(provider) = ctx.registry.read().await.get(&provider_id).cloned() else {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner(format!(
                "AI engine '{provider_id}' is not ready yet. Click Restart Engine first."
            )),
        )
        .await;
        return;
    };
    let ctx_clone = ctx.clone();
    tasks.spawn(async move {
        let cancel = ctx_clone.shutdown_token.child_token();
        // 1. Download starter model with live PullProgress events when catalog supports pulling.
        if let Some(catalog) = provider.as_model_catalog() {
            let pull_req = PullRequest::catalog(model_id.clone());
            match catalog.pull_model(pull_req, cancel.clone()).await {
                Ok(mut stream) => {
                    while let Some(item) = stream.next().await {
                        if cancel.is_cancelled() {
                            return;
                        }
                        match item {
                            Ok(event) => {
                                emit_ignoring_closed(
                                    &ctx_clone,
                                    ControlEvent::ModelPullProgress {
                                        provider_id: provider_id.clone(),
                                        model_id: model_id.clone(),
                                        event,
                                    },
                                )
                                .await;
                            }
                            Err(err) => {
                                emit_ignoring_closed(
                                    &ctx_clone,
                                    ControlEvent::ModelPullFailed {
                                        provider_id: provider_id.clone(),
                                        model_id: model_id.clone(),
                                        error: err.to_string(),
                                    },
                                )
                                .await;
                                return;
                            }
                        }
                    }
                    emit_ignoring_closed(
                        &ctx_clone,
                        ControlEvent::ModelPullCompleted {
                            provider_id: provider_id.clone(),
                            model_id: model_id.clone(),
                        },
                    )
                    .await;
                }
                Err(err) => {
                    emit_ignoring_closed(
                        &ctx_clone,
                        ControlEvent::ModelPullFailed {
                            provider_id: provider_id.clone(),
                            model_id: model_id.clone(),
                            error: err.to_string(),
                        },
                    )
                    .await;
                    return;
                }
            }
        }

        // 2. Refresh installed models via `run_refresh_models` so `model_cache` and UI stay synced.
        run_refresh_models(
            ctx_clone.clone(),
            provider_id.clone(),
            Some(provider.clone()),
            ModelListFilter::InstalledOnly,
        )
        .await;

        // 3. Automatically load the starter model with a safe hardware-sized context window.
        if let Some(lifecycle) = provider.as_model_lifecycle() {
            let load_opts = resolve_effective_load_options(
                &ctx_clone,
                &provider_id,
                &provider,
                &model_id,
                LoadOptions::default(),
            )
            .await;
            emit_ignoring_closed(
                &ctx_clone,
                ControlEvent::ModelLoadStateChanged {
                    provider_id: provider_id.clone(),
                    model_id: Some(model_id.clone()),
                    state: ModelLoadState::Loading,
                },
            )
            .await;
            match lifecycle.load_model(&model_id, load_opts, cancel).await {
                Ok(()) => {
                    emit_ignoring_closed(
                        &ctx_clone,
                        ControlEvent::ModelLoadStateChanged {
                            provider_id,
                            model_id: Some(model_id),
                            state: ModelLoadState::Loaded,
                        },
                    )
                    .await;
                }
                Err(err) => {
                    emit_ignoring_closed(
                        &ctx_clone,
                        ControlEvent::ModelLoadStateChanged {
                            provider_id,
                            model_id: Some(model_id),
                            state: ModelLoadState::Failed(err.to_string()),
                        },
                    )
                    .await;
                }
            }
        }
    });
}

/// Resolves the best installed embedding model from `ctx.model_cache`, prioritizing
/// `preferred_provider` (e.g. active chat provider) and otherwise falling back to any provider
/// with an installed embedding model. Never triggers a network probe.
fn resolve_installed_embedding_model(
    ctx: &RuntimeCtx,
    preferred_provider: Option<&ProviderId>,
) -> Option<(ProviderId, ModelId)> {
    let cache = ctx
        .model_cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(pid) = preferred_provider {
        let models: Vec<ModelInfo> = cache
            .iter()
            .filter(|((p, _), _)| p == pid)
            .map(|(_, info)| info.clone())
            .collect();
        if let Some(mid) = select_best_installed_embedding_model(&models) {
            return Some((pid.clone(), mid));
        }
    }
    let all_models: Vec<ModelInfo> = cache.values().cloned().collect();
    let best_id = select_best_installed_embedding_model(&all_models)?;
    let best_pid = all_models
        .into_iter()
        .find(|m| m.id == best_id)
        .map(|m| m.provider_id)?;
    Some((best_pid, best_id))
}

/// Resolves the best installed cross-encoder reranking model on `provider_id` from `ctx.model_cache`
/// along with its estimated footprint in MiB (for `DecisionResourceScheduler`).
fn resolve_installed_rerank_model(
    ctx: &RuntimeCtx,
    provider_id: &ProviderId,
) -> Option<(ModelId, u32)> {
    let cache = ctx
        .model_cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let models: Vec<ModelInfo> = cache
        .iter()
        .filter(|((p, _), _)| p == provider_id)
        .map(|(_, info)| info.clone())
        .collect();
    let best_id = select_best_installed_rerank_model(&models)?;
    let est_mib = models
        .iter()
        .find(|m| m.id == best_id)
        .and_then(|m| m.size_bytes)
        .map(|b| u32::try_from((b / (1024 * 1024)).max(64)).unwrap_or(1024))
        .unwrap_or(600);
    Some((best_id, est_mib))
}

/// Detects when a small local model ended a mid-workflow turn by announcing an immediate
/// next inspection/edit action without emitting the corresponding structural tool call.
#[cfg(test)]
fn looks_like_unfinished_tool_narration(content: &str) -> bool {
    let detector = ToolIntentDetector::default();
    detector
        .detect(content, &IntentDetectionContext::default())
        .is_some_and(|d| !d.suppressed)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::domain::{ConversationId, MessageId};

    struct NoopRepaint;

    impl RepaintSignal for NoopRepaint {
        fn request_repaint(&self) {}
    }

    #[test]
    fn poll_frame_updates_never_observes_terminal_control_ahead_of_pre_flush_deltas() {
        let repaint: Arc<dyn RepaintSignal> = Arc::new(NoopRepaint);
        let coalescer = StreamDeltaCoalescer::new(repaint);
        let (command_tx, _command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (control_tx, control_rx) = mpsc::channel(CONTROL_CHANNEL_CAPACITY);

        let mut handle = CoreHandle {
            command_tx,
            control_rx,
            coalescer: coalescer.clone(),
            shutdown_token: CancellationToken::new(),
        };

        let conv_id = ConversationId::new_ulid();
        let prod_conv = conv_id.clone();
        let producer = std::thread::spawn(move || {
            for i in 0..500 {
                let msg_id = MessageId::new(format!("msg-{i}"));
                coalescer.push_content(&prod_conv, &msg_id, "head-");
                coalescer.push_content(&prod_conv, &msg_id, "tail");
                coalescer.flush_stream(&prod_conv, &msg_id);
                control_tx
                    .blocking_send(ControlEvent::GenerationCompleted {
                        conversation_id: prod_conv.clone(),
                        message_id: msg_id,
                    })
                    .unwrap();
            }
        });

        let mut buffered_text: HashMap<MessageId, String> = HashMap::new();
        let mut completed_count = 0usize;

        while completed_count < 500 {
            let (deltas, controls) = handle.poll_frame_updates();
            for delta in deltas {
                buffered_text
                    .entry(delta.message_id)
                    .or_default()
                    .push_str(&delta.content_append);
            }
            for evt in controls {
                if let ControlEvent::GenerationCompleted { message_id, .. } = evt {
                    assert_eq!(
                        buffered_text.get(&message_id).map(String::as_str),
                        Some("head-tail"),
                        "terminal event observed before pre-flush tail delta for {message_id}"
                    );
                    completed_count += 1;
                }
            }
            std::thread::yield_now();
        }

        producer.join().unwrap();
        assert_eq!(completed_count, 500);
    }

    #[test]
    fn automatic_approval_follows_unified_permission_manager_policy() {
        let ask_mgr =
            PermissionManager::from_settings(ToolApprovalMode::AskEveryAction, &BTreeMap::new());
        let auto_mgr = PermissionManager::from_settings(
            ToolApprovalMode::AutoApproveSafeReads,
            &BTreeMap::new(),
        );
        let read_req = PermissionRequest::from_tool_call(
            None,
            Some(ProjectId::new("proj-1")),
            None,
            None,
            "native-coding",
            "Coding Agent",
            "read_file",
            "coding__read_file",
            ToolSafetyClass::ReadOnly,
            serde_json::json!({"path": "README.md"}),
            false,
            InstructionAuthority::User,
        );
        assert!(matches!(
            ask_mgr.evaluate(&read_req, None),
            PermissionDecision::RequireApproval { .. }
        ));
        assert!(matches!(
            auto_mgr.evaluate(&read_req, None),
            PermissionDecision::Allow { .. }
        ));

        for (server, tool, safety, target_exists) in [
            (
                "external-mcp",
                "read_file",
                ToolSafetyClass::ReadOnly,
                false,
            ),
            (
                "native-coding",
                "propose_edit",
                ToolSafetyClass::ProposeEdit,
                true,
            ),
            (
                "native-coding",
                "run_command",
                ToolSafetyClass::ExecuteCommand,
                false,
            ),
            (
                "native-coding",
                "git_commit",
                ToolSafetyClass::GitCommit,
                false,
            ),
        ] {
            let mut req = PermissionRequest::from_tool_call(
                None,
                Some(ProjectId::new("proj-1")),
                None,
                None,
                server,
                server,
                tool,
                format!("{server}__{tool}"),
                safety,
                serde_json::json!({"path": "src/main.rs"}),
                false,
                InstructionAuthority::User,
            );
            req.target_exists = target_exists;
            if target_exists && safety == ToolSafetyClass::ProposeEdit {
                req.category = OperationCategory::Modify;
            }
            assert!(
                matches!(
                    auto_mgr.evaluate(&req, None),
                    PermissionDecision::RequireApproval { .. }
                ),
                "expected RequireApproval for ({server}, {tool}, {safety:?}, target_exists={target_exists})"
            );
        }
    }

    #[test]
    fn local_context_overflow_message_suggests_a_recovery_action() {
        let report = ContextAssemblyReport {
            budget_tokens: 768,
            estimated_prompt_tokens: 769,
            ..Default::default()
        };
        let message = context_budget_error(&report).expect("overflow is reported before request");
        assert!(message.contains("Shorten the message"));
        assert!(
            context_budget_error(&ContextAssemblyReport {
                budget_tokens: 768,
                estimated_prompt_tokens: 768,
                ..Default::default()
            })
            .is_none()
        );
    }

    #[test]
    fn strip_workspace_line_numbers_removes_sequential_prefixes_and_preserves_raw_text() {
        assert_eq!(
            strip_workspace_line_numbers("1: # Title\n2: \n3: Body line"),
            "# Title\n\nBody line"
        );
        assert_eq!(
            strip_workspace_line_numbers("1: fn main() {}\n2:"),
            "fn main() {}\n"
        );
        assert_eq!(
            strip_workspace_line_numbers("# Raw markdown\n\nParagraph"),
            "# Raw markdown\n\nParagraph"
        );
        assert_eq!(strip_workspace_line_numbers(""), "");
    }

    #[test]
    fn parse_tool_arguments_lenient_handles_double_encoded_and_raw_newlines() {
        let double_encoded = r#""{\"path\":\"portfolio.html\",\"description\":\"Hero section\"}""#;
        let parsed = parse_tool_arguments_lenient(double_encoded);
        assert_eq!(parsed["path"], "portfolio.html");
        assert_eq!(parsed["description"], "Hero section");

        let raw_newlines =
            "{\"path\":\"portfolio.html\",\"proposed_content\":\"<h1>Hi</h1>\n<p>Body</p>\"}";
        let repaired = parse_tool_arguments_lenient(raw_newlines);
        assert_eq!(repaired["path"], "portfolio.html");
        assert_eq!(repaired["proposed_content"], "<h1>Hi</h1>\n<p>Body</p>");

        let truncated = "{\"path\":\"portfolio.html\",\"proposed_content\":\"<h1>unclosed";
        let fallback = parse_tool_arguments_lenient(truncated);
        assert_eq!(fallback["raw"], truncated);

        assert!(is_tool_call_json_parse_error(
            "invalid provider response (HTTP None): Failed to parse tool call arguments as JSON: [json.exception.parse_error.101] missing closing quote"
        ));
        assert!(!is_tool_call_json_parse_error("connection refused"));
        assert!(
            crate::onboarding::friendly_runtime_error(
                "Failed to parse tool call arguments as JSON: [json.exception.parse_error.101]"
            )
            .contains("incomplete tool call")
        );
    }

    #[test]
    fn unfinished_tool_narration_detector_catches_stalled_small_model_handoffs() {
        assert!(looks_like_unfinished_tool_narration(
            "Vou inspecionar o `db_manager.py` e o `main_app.py`.\n\nComeçando por `db_manager.py` ..."
        ));
        assert!(looks_like_unfinished_tool_narration(
            "Aguarde um momento enquanto preparo os arquivos."
        ));
        assert!(looks_like_unfinished_tool_narration(
            "Let me inspect `src/main.rs` next..."
        ));
        assert!(!looks_like_unfinished_tool_narration(
            "Aqui está a arquitetura completa do projeto.\n\nSe precisar de mais detalhes, basta pedir!"
        ));
        assert!(!looks_like_unfinished_tool_narration(
            "Qual arquitetura você prefere adotar?"
        ));
    }
}
