//! Dedicated SQLite worker thread implementing `kestrel-core` repository ports.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;

use kestrel_core::activity::{
    AgentEvent, AgentEventId, AgentEventPayload, AgentEventType, AgentTaskId,
    MAX_PERSISTED_EVENTS_PER_SESSION,
};
use kestrel_core::domain::{
    AssistantId, AssistantProfile, AttachmentId, BackgroundJobId, BackgroundJobRecord,
    BackgroundJobStatus, ConversationId, ConversationRecord, ConversationSummary, ImageAttachment,
    ImportSummary, McpServerConfig, McpServerId, Message, MessageBranchInfo, MessageFinalize,
    MessageId, MessageRole, MessageStatus, ModelCapabilityOverrides, ModelId, ModelUserSettings,
    ProjectChunkHit, ProjectFileId, ProjectFileRecord, ProjectId, ProjectRecord, PromptTemplateId,
    PromptTemplateRecord, ProviderConfig, ProviderId, ProviderKind, SamplingParams, SearchHit,
    SecretRef, SkillId, StagedEdit, StagedEditId, TokenUsage,
};
use kestrel_core::error::StorageError;
use kestrel_core::goal_integrity::{GoalContract, GoalContractId};
use kestrel_core::learn::{Flashcard, LearnNodeKind, LearnNodeMeta, MasteryState, SourceScope};
use kestrel_core::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MemoryCategory, MemoryDurability, MemoryId,
    MemoryKind, MemoryObservation, MemoryOrigin, MemoryRecord, MemoryScope, MemoryScopeFilter,
    ObservationEventType, ObservationStatus, decision_vector_id, memory_scope_key,
    memory_vector_id, validate_decision_record, validate_memory_record,
};
use kestrel_core::permissions::PermissionAuditEvent;
use kestrel_core::plan_mode::{ExecutionPlan, PlanId};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::{
    AgentEventRepository, ArtifactVersionRepository, AssistantRepository, BackgroundJobRepository,
    ConversationRepository, GoalContractRepository, LearnRepository, McpServerRepository,
    MemoryRepository, ModelSettingsRepository, PermissionAuditRepository, PlanRepository,
    ProjectRepository, ProviderRepository, ResearchChunkHit, ResearchRepository,
    ResourceRepository, SkillAndTemplateRepository, StagedEditRepository, VectorStore,
    WorkingMemoryRepository,
};
use kestrel_core::research::{
    ClaimCitation, ClaimVerificationStatus, ConfidenceLevel, ResearchBudget, ResearchClaimId,
    ResearchClaimRecord, ResearchSessionId, ResearchSessionRecord, ResearchSessionStatus,
    ResearchSourceId, ResearchSourceRecord, ResearchStage, ResearchSummary, RetrievalMode,
};
use kestrel_core::resources::{
    ArtifactAcceptanceStatus, ArtifactCategory, ArtifactLifecycleStage, ArtifactValidationStatus,
    ArtifactVersionId, ArtifactVersionRecord, FilePresentation, MessageResourceLink, Resource,
    ResourceId,
};
use kestrel_core::retrieval::{
    VectorEntry, VectorSearchHit, cosine_similarity, pack_f32_le, unpack_f32_le,
};
use kestrel_core::small_model::{
    ExecutionPatternRecord, FailurePatternRecord, SkillHistoricalStats, StructuredWorkingMemory,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::migrations::{initialize_connection, map_db_err};

const SQLITE_QUEUE_CAPACITY: usize = 128;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct ProviderExtraConfig {
    allow_insecure_http: bool,
    custom_headers: BTreeMap<String, String>,
    custom_models: Vec<String>,
    request_timeout_secs: Option<u64>,
}

enum DbRequest {
    CreateConversation {
        conv: ConversationRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetConversation {
        conversation_id: ConversationId,
        reply: oneshot::Sender<Result<Option<ConversationRecord>, StorageError>>,
    },
    UpdateConversation {
        conv: ConversationRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteConversation {
        conversation_id: ConversationId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListConversations {
        reply: oneshot::Sender<Result<Vec<ConversationSummary>, StorageError>>,
    },
    AppendMessage {
        msg: Message,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    CheckpointMessage {
        message_id: MessageId,
        content: String,
        reasoning: Option<String>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    FinalizeMessage {
        update: MessageFinalize,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ReopenStoppedMessage {
        conversation_id: ConversationId,
        message_id: MessageId,
        reply: oneshot::Sender<Result<Message, StorageError>>,
    },
    ListActiveBranch {
        conversation_id: ConversationId,
        reply: oneshot::Sender<Result<Vec<Message>, StorageError>>,
    },
    ListBranchToMessage {
        conversation_id: ConversationId,
        message_id: MessageId,
        reply: oneshot::Sender<Result<Vec<Message>, StorageError>>,
    },
    DeleteMessageSubtree {
        conversation_id: ConversationId,
        message_id: MessageId,
        reply: oneshot::Sender<Result<Option<MessageId>, StorageError>>,
    },
    SearchFts {
        query: String,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<SearchHit>, StorageError>>,
    },
    ListBranchSiblings {
        conversation_id: ConversationId,
        branch_keys: Vec<(MessageId, Option<MessageId>)>,
        reply: oneshot::Sender<Result<BTreeMap<MessageId, MessageBranchInfo>, StorageError>>,
    },
    SwitchActiveBranch {
        conversation_id: ConversationId,
        target_message_id: MessageId,
        reply: oneshot::Sender<Result<MessageId, StorageError>>,
    },
    ListAllMessages {
        conversation_id: ConversationId,
        reply: oneshot::Sender<Result<Vec<Message>, StorageError>>,
    },
    ImportBundle {
        assistants: Vec<AssistantProfile>,
        conversations: Vec<(ConversationRecord, Vec<Message>)>,
        reply: oneshot::Sender<Result<ImportSummary, StorageError>>,
    },
    AttachImages {
        attachments: Vec<ImageAttachment>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListConversationAttachments {
        conversation_id: ConversationId,
        reply: oneshot::Sender<Result<BTreeMap<MessageId, Vec<ImageAttachment>>, StorageError>>,
    },
    ListAssistants {
        reply: oneshot::Sender<Result<Vec<AssistantProfile>, StorageError>>,
    },
    GetAssistant {
        assistant_id: AssistantId,
        reply: oneshot::Sender<Result<Option<AssistantProfile>, StorageError>>,
    },
    UpsertAssistant {
        assistant: AssistantProfile,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteAssistant {
        assistant_id: AssistantId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListMcpServers {
        reply: oneshot::Sender<Result<Vec<McpServerConfig>, StorageError>>,
    },
    UpsertMcpServer {
        server: McpServerConfig,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteMcpServer {
        server_id: McpServerId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListProjects {
        include_archived: bool,
        reply: oneshot::Sender<Result<Vec<ProjectRecord>, StorageError>>,
    },
    GetProject {
        project_id: ProjectId,
        reply: oneshot::Sender<Result<Option<ProjectRecord>, StorageError>>,
    },
    UpsertProject {
        project: ProjectRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteProject {
        project_id: ProjectId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListProjectFiles {
        project_id: ProjectId,
        reply: oneshot::Sender<Result<Vec<ProjectFileRecord>, StorageError>>,
    },
    AddProjectFile {
        file: ProjectFileRecord,
        chunks: Vec<String>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteProjectFile {
        project_id: ProjectId,
        file_id: ProjectFileId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    SearchProjectChunks {
        project_id: ProjectId,
        query: String,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<ProjectChunkHit>, StorageError>>,
    },
    ListJobs {
        limit: usize,
        reply: oneshot::Sender<Result<Vec<BackgroundJobRecord>, StorageError>>,
    },
    UpsertJob {
        job: BackgroundJobRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListSkillEnabledOverrides {
        reply: oneshot::Sender<Result<HashMap<SkillId, bool>, StorageError>>,
    },
    SetSkillEnabled {
        skill_id: SkillId,
        enabled: bool,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListPromptTemplates {
        reply: oneshot::Sender<Result<Vec<PromptTemplateRecord>, StorageError>>,
    },
    UpsertPromptTemplate {
        template: PromptTemplateRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeletePromptTemplate {
        template_id: PromptTemplateId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetGoalForConversation {
        conversation_id: ConversationId,
        reply: oneshot::Sender<Result<Option<GoalContract>, StorageError>>,
    },
    ListGoalContracts {
        project_id: Option<ProjectId>,
        reply: oneshot::Sender<Result<Vec<GoalContract>, StorageError>>,
    },
    UpsertGoalContract {
        contract: GoalContract,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteGoalContract {
        goal_id: GoalContractId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    AppendAgentEvent {
        event: AgentEvent,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListSessionAgentEvents {
        session_id: ConversationId,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<AgentEvent>, StorageError>>,
    },
    ListTaskAgentEvents {
        task_id: AgentTaskId,
        reply: oneshot::Sender<Result<Vec<AgentEvent>, StorageError>>,
    },
    PruneSessionAgentEvents {
        session_id: ConversationId,
        max_events: usize,
        reply: oneshot::Sender<Result<usize, StorageError>>,
    },
    UpsertResource {
        resource: Resource,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetResource {
        resource_id: ResourceId,
        reply: oneshot::Sender<Result<Option<Resource>, StorageError>>,
    },
    ListSessionResources {
        session_id: ConversationId,
        reply: oneshot::Sender<Result<Vec<Resource>, StorageError>>,
    },
    ListProjectResources {
        project_id: ProjectId,
        reply: oneshot::Sender<Result<Vec<Resource>, StorageError>>,
    },
    LinkMessageResources {
        links: Vec<MessageResourceLink>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListMessageResources {
        message_id: MessageId,
        reply: oneshot::Sender<Result<Vec<MessageResourceLink>, StorageError>>,
    },
    UpsertPlan {
        plan: ExecutionPlan,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetPlan {
        plan_id: PlanId,
        reply: oneshot::Sender<Result<Option<ExecutionPlan>, StorageError>>,
    },
    GetActivePlanForSession {
        session_id: ConversationId,
        reply: oneshot::Sender<Result<Option<ExecutionPlan>, StorageError>>,
    },
    ListPlanRevisions {
        plan_id: PlanId,
        reply: oneshot::Sender<Result<Vec<ExecutionPlan>, StorageError>>,
    },
    UpsertVector {
        entry: VectorEntry,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteVector {
        id: String,
        scope_key: String,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    DeleteVectorsForScope {
        scope_key: String,
        reply: oneshot::Sender<Result<usize, StorageError>>,
    },
    ListScopeVectors {
        scope_key: String,
        model_id: String,
        reply: oneshot::Sender<Result<Vec<VectorEntry>, StorageError>>,
    },
    SearchSimilarVectors {
        scope_key: String,
        model_id: String,
        query_embedding: Vec<f32>,
        top_k: usize,
        reply: oneshot::Sender<Result<Vec<VectorSearchHit>, StorageError>>,
    },
    GetCachedEmbedding {
        content_sha256: String,
        model_id: String,
        reply: oneshot::Sender<Result<Option<Vec<f32>>, StorageError>>,
    },
    PutCachedEmbedding {
        content_sha256: String,
        model_id: String,
        embedding: Vec<f32>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetIndexedSha256 {
        doc_id: String,
        model_id: String,
        reply: oneshot::Sender<Result<Option<String>, StorageError>>,
    },
    UpsertWorkingMemory {
        memory: StructuredWorkingMemory,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetWorkingMemory {
        conversation_id: ConversationId,
        reply: oneshot::Sender<Result<Option<StructuredWorkingMemory>, StorageError>>,
    },
    RecordSkillOutcome {
        skill_slug: String,
        succeeded: bool,
        token_overhead: u32,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListSkillStats {
        reply: oneshot::Sender<Result<HashMap<String, SkillHistoricalStats>, StorageError>>,
    },
    UpsertExecutionPattern {
        pattern: ExecutionPatternRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListExecutionPatterns {
        project_id: Option<ProjectId>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<ExecutionPatternRecord>, StorageError>>,
    },
    UpsertFailurePattern {
        pattern: FailurePatternRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListFailurePatterns {
        project_id: Option<ProjectId>,
        now_secs: i64,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<FailurePatternRecord>, StorageError>>,
    },
    UpsertArtifactVersion {
        record: ArtifactVersionRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetArtifactVersion {
        version_id: ArtifactVersionId,
        reply: oneshot::Sender<Result<Option<ArtifactVersionRecord>, StorageError>>,
    },
    ListProjectArtifactVersions {
        project_id: ProjectId,
        reply: oneshot::Sender<Result<Vec<ArtifactVersionRecord>, StorageError>>,
    },
    ListResourceArtifactVersions {
        resource_id: ResourceId,
        reply: oneshot::Sender<Result<Vec<ArtifactVersionRecord>, StorageError>>,
    },
    ListSessionArtifactVersions {
        session_id: ConversationId,
        reply: oneshot::Sender<Result<Vec<ArtifactVersionRecord>, StorageError>>,
    },
    UpdateArtifactVersionStatus {
        version_id: ArtifactVersionId,
        validation_status: Option<ArtifactValidationStatus>,
        acceptance_status: Option<ArtifactAcceptanceStatus>,
        lifecycle_stage: Option<ArtifactLifecycleStage>,
        reply: oneshot::Sender<Result<Option<ArtifactVersionRecord>, StorageError>>,
    },
    ListProviders {
        reply: oneshot::Sender<Result<Vec<ProviderConfig>, StorageError>>,
    },
    UpsertProvider {
        provider: ProviderConfig,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteProvider {
        provider_id: ProviderId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetModelSettings {
        provider_id: ProviderId,
        model_id: ModelId,
        reply: oneshot::Sender<Result<Option<ModelUserSettings>, StorageError>>,
    },
    UpsertModelSettings {
        settings: ModelUserSettings,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteModelSettings {
        provider_id: ProviderId,
        model_id: ModelId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    RecordPermissionAudit {
        event: PermissionAuditEvent,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListPermissionAudits {
        project_id: Option<ProjectId>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<PermissionAuditEvent>, StorageError>>,
    },
    UpsertStagedEdit {
        edit: StagedEdit,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListStagedEdits {
        reply: oneshot::Sender<Result<Vec<StagedEdit>, StorageError>>,
    },
    DeleteStagedEdit {
        edit_id: StagedEditId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    SaveSourceScope {
        scope: SourceScope,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetSourceScope {
        plan_id: PlanId,
        reply: oneshot::Sender<Result<Option<SourceScope>, StorageError>>,
    },
    ListSourceScopes {
        reply: oneshot::Sender<Result<Vec<SourceScope>, StorageError>>,
    },
    DeleteSourceScope {
        plan_id: PlanId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    UpsertLearnProgress {
        entries: Vec<LearnNodeMeta>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListLearnProgress {
        plan_id: PlanId,
        reply: oneshot::Sender<Result<Vec<LearnNodeMeta>, StorageError>>,
    },
    UpsertLearnFlashcards {
        cards: Vec<Flashcard>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListLearnFlashcards {
        plan_id: PlanId,
        reply: oneshot::Sender<Result<Vec<Flashcard>, StorageError>>,
    },
    UpsertMemory {
        record: MemoryRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetMemory {
        id: MemoryId,
        reply: oneshot::Sender<Result<Option<MemoryRecord>, StorageError>>,
    },
    ListMemories {
        scope: MemoryScopeFilter,
        query: Option<String>,
        include_expired: bool,
        now: i64,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<MemoryRecord>, StorageError>>,
    },
    SearchMemoriesFts {
        project_id: Option<ProjectId>,
        query: String,
        now: i64,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<MemoryRecord>, StorageError>>,
    },
    UpsertResearchSession {
        record: ResearchSessionRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetResearchSession {
        session_id: ResearchSessionId,
        reply: oneshot::Sender<Result<Option<ResearchSessionRecord>, StorageError>>,
    },
    ListResearchSessions {
        project_id: Option<ProjectId>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<ResearchSessionRecord>, StorageError>>,
    },
    DeleteResearchSession {
        session_id: ResearchSessionId,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    UpsertResearchSource {
        record: ResearchSourceRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListResearchSources {
        session_id: ResearchSessionId,
        reply: oneshot::Sender<Result<Vec<ResearchSourceRecord>, StorageError>>,
    },
    MarkResearchSourceClaimsExtracted {
        source_id: ResearchSourceId,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ReplaceResearchClaims {
        session_id: ResearchSessionId,
        claims: Vec<ResearchClaimRecord>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListResearchClaims {
        session_id: ResearchSessionId,
        reply: oneshot::Sender<Result<Vec<ResearchClaimRecord>, StorageError>>,
    },
    ReplaceResearchSourceChunks {
        session_id: ResearchSessionId,
        source_id: ResearchSourceId,
        url: String,
        title: String,
        chunks: Vec<String>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    SearchResearchChunksFts {
        session_id: ResearchSessionId,
        query: String,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<ResearchChunkHit>, StorageError>>,
    },
    DeleteMemory {
        id: MemoryId,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    UpsertDecision {
        record: DecisionRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    GetDecision {
        id: DecisionId,
        reply: oneshot::Sender<Result<Option<DecisionRecord>, StorageError>>,
    },
    ListDecisions {
        project_id: ProjectId,
        status_filter: Option<DecisionStatus>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<DecisionRecord>, StorageError>>,
    },
    SearchDecisionsFts {
        project_id: ProjectId,
        query: String,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<DecisionRecord>, StorageError>>,
    },
    SupersedeDecision {
        old_id: DecisionId,
        new_decision: DecisionRecord,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DeleteDecision {
        id: DecisionId,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    RecordMemoryAccess {
        ids: Vec<MemoryId>,
        now: i64,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    PurgeExpiredMemories {
        now: i64,
        reply: oneshot::Sender<Result<usize, StorageError>>,
    },
    MarkConflictGroup {
        ids: Vec<MemoryId>,
        group_id: String,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ClearConflictGroup {
        group_id: String,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    DismissConflictPair {
        pair_key: String,
        now: i64,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    ListDismissedConflicts {
        reply: oneshot::Sender<Result<Vec<String>, StorageError>>,
    },
    RecordMemoryObservation {
        observation: MemoryObservation,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    ListMemoryObservations {
        scope: MemoryScopeFilter,
        status: Option<ObservationStatus>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<MemoryObservation>, StorageError>>,
    },
    ClaimPendingObservations {
        scope: MemoryScopeFilter,
        worker_id: String,
        now: i64,
        lease_secs: i64,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<MemoryObservation>, StorageError>>,
    },
    CompleteMemoryObservation {
        id: String,
        worker_id: String,
        now: i64,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    FailMemoryObservation {
        id: String,
        worker_id: String,
        error: String,
        retryable: bool,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    CountPendingObservations {
        scope: MemoryScopeFilter,
        now: i64,
        reply: oneshot::Sender<Result<usize, StorageError>>,
    },
    ApplyConsolidationBatch {
        worker_id: String,
        now: i64,
        batch: kestrel_core::memory_consolidation::ConsolidationBatchMutation,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    RebuildMemoryIndexes {
        reply: oneshot::Sender<Result<usize, StorageError>>,
    },
    Shutdown {
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
}

/// Asynchronous SQLite adapter backed by a single dedicated OS worker thread.
pub struct SqliteStore {
    tx: Mutex<Option<mpsc::Sender<DbRequest>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteStore").finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Opens or initializes the SQLite database at `db_path` on a dedicated worker thread,
    /// enabling WAL, verifying FTS5 at runtime, running v1 migrations, and recovering
    /// orphaned `streaming`/`pending` messages to `stopped`.
    pub fn open(db_path: PathBuf) -> Result<Self, StorageError> {
        let is_file_db = db_path != Path::new(":memory:");
        if is_file_db
            && let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let (req_tx, req_rx) = mpsc::channel(SQLITE_QUEUE_CAPACITY);
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel(1);

        let handle = std::thread::Builder::new()
            .name("kestrel-sqlite-worker".to_owned())
            .spawn(move || worker_main(db_path, is_file_db, req_rx, init_tx))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx: Mutex::new(Some(req_tx)),
                worker: Mutex::new(Some(handle)),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(StorageError::WorkerUnavailable)
            }
        }
    }

    /// Flushes queued requests, runs `PRAGMA wal_checkpoint(PASSIVE)`, and joins the worker thread.
    pub async fn shutdown(&self) -> Result<(), StorageError> {
        let maybe_tx = self
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();

        if let Some(tx) = maybe_tx {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx
                .send(DbRequest::Shutdown { reply: reply_tx })
                .await
                .is_ok()
            {
                drop(tx);
                let checkpoint_res = reply_rx
                    .await
                    .map_err(|_| StorageError::WorkerUnavailable)?;
                self.join_worker_async().await;
                return checkpoint_res;
            }
        }

        self.join_worker_async().await;
        Ok(())
    }

    async fn join_worker_async(&self) {
        let maybe_handle = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = maybe_handle {
            let _ = tokio::task::spawn_blocking(move || handle.join()).await;
        }
    }

    async fn call<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T, StorageError>>) -> DbRequest,
    ) -> Result<T, StorageError> {
        let tx = self
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .cloned()
            .ok_or(StorageError::WorkerUnavailable)?;

        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(build(reply_tx))
            .await
            .map_err(|_| StorageError::WorkerUnavailable)?;

        reply_rx
            .await
            .map_err(|_| StorageError::WorkerUnavailable)?
    }
}

impl Drop for SqliteStore {
    fn drop(&mut self) {
        let _ = self
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }
}

impl ConversationRepository for SqliteStore {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::CreateConversation { conv, reply })
                .await
        })
    }

    fn get_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            self.call(|reply| DbRequest::GetConversation {
                conversation_id,
                reply,
            })
            .await
        })
    }

    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpdateConversation { conv, reply })
                .await
        })
    }

    fn delete_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            self.call(|reply| DbRequest::DeleteConversation {
                conversation_id,
                reply,
            })
            .await
        })
    }

    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ListConversations { reply })
                .await
        })
    }

    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::AppendMessage { msg, reply })
                .await
        })
    }

    fn checkpoint_message<'a>(
        &'a self,
        message_id: &'a MessageId,
        content: &'a str,
        reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let message_id = message_id.clone();
            let content = content.to_owned();
            let reasoning = reasoning.map(str::to_owned);
            self.call(|reply| DbRequest::CheckpointMessage {
                message_id,
                content,
                reasoning,
                reply,
            })
            .await
        })
    }

    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::FinalizeMessage { update, reply })
                .await
        })
    }

    fn reopen_stopped_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            let message_id = message_id.clone();
            self.call(|reply| DbRequest::ReopenStoppedMessage {
                conversation_id,
                message_id,
                reply,
            })
            .await
        })
    }

    fn list_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            self.call(|reply| DbRequest::ListActiveBranch {
                conversation_id,
                reply,
            })
            .await
        })
    }

    fn list_branch_to_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            let message_id = message_id.clone();
            self.call(|reply| DbRequest::ListBranchToMessage {
                conversation_id,
                message_id,
                reply,
            })
            .await
        })
    }

    fn delete_message_subtree<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            let message_id = message_id.clone();
            self.call(|reply| DbRequest::DeleteMessageSubtree {
                conversation_id,
                message_id,
                reply,
            })
            .await
        })
    }

    fn search_fts<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>> {
        Box::pin(async move {
            let query = query.to_owned();
            self.call(|reply| DbRequest::SearchFts {
                query,
                limit,
                reply,
            })
            .await
        })
    }

    fn list_branch_siblings<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        branch: &'a [Message],
    ) -> BoxFuture<'a, Result<BTreeMap<MessageId, MessageBranchInfo>, StorageError>> {
        Box::pin(async move {
            if branch.is_empty() {
                return Ok(BTreeMap::new());
            }
            let conversation_id = conversation_id.clone();
            let branch_keys = branch
                .iter()
                .map(|m| (m.id.clone(), m.parent_id.clone()))
                .collect();
            self.call(|reply| DbRequest::ListBranchSiblings {
                conversation_id,
                branch_keys,
                reply,
            })
            .await
        })
    }

    fn switch_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        target_message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<MessageId, StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            let target_message_id = target_message_id.clone();
            self.call(|reply| DbRequest::SwitchActiveBranch {
                conversation_id,
                target_message_id,
                reply,
            })
            .await
        })
    }

    fn list_all_messages<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            self.call(|reply| DbRequest::ListAllMessages {
                conversation_id,
                reply,
            })
            .await
        })
    }

    fn import_bundle(
        &self,
        assistants: Vec<AssistantProfile>,
        conversations: Vec<(ConversationRecord, Vec<Message>)>,
    ) -> BoxFuture<'_, Result<ImportSummary, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ImportBundle {
                assistants,
                conversations,
                reply,
            })
            .await
        })
    }

    fn attach_images(
        &self,
        attachments: Vec<ImageAttachment>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::AttachImages { attachments, reply })
                .await
        })
    }

    fn list_conversation_attachments<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<BTreeMap<MessageId, Vec<ImageAttachment>>, StorageError>> {
        Box::pin(async move {
            let conversation_id = conversation_id.clone();
            self.call(|reply| DbRequest::ListConversationAttachments {
                conversation_id,
                reply,
            })
            .await
        })
    }
}

impl AssistantRepository for SqliteStore {
    fn list_assistants(&self) -> BoxFuture<'_, Result<Vec<AssistantProfile>, StorageError>> {
        Box::pin(async move { self.call(|reply| DbRequest::ListAssistants { reply }).await })
    }

    fn get_assistant<'a>(
        &'a self,
        assistant_id: &'a AssistantId,
    ) -> BoxFuture<'a, Result<Option<AssistantProfile>, StorageError>> {
        Box::pin(async move {
            let assistant_id = assistant_id.clone();
            self.call(|reply| DbRequest::GetAssistant {
                assistant_id,
                reply,
            })
            .await
        })
    }

    fn upsert_assistant(
        &self,
        assistant: AssistantProfile,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertAssistant { assistant, reply })
                .await
        })
    }

    fn delete_assistant<'a>(
        &'a self,
        assistant_id: &'a AssistantId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let assistant_id = assistant_id.clone();
            self.call(|reply| DbRequest::DeleteAssistant {
                assistant_id,
                reply,
            })
            .await
        })
    }
}

impl McpServerRepository for SqliteStore {
    fn list_mcp_servers(&self) -> BoxFuture<'_, Result<Vec<McpServerConfig>, StorageError>> {
        Box::pin(async move { self.call(|reply| DbRequest::ListMcpServers { reply }).await })
    }

    fn upsert_mcp_server(
        &self,
        server: McpServerConfig,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertMcpServer { server, reply })
                .await
        })
    }

    fn delete_mcp_server<'a>(
        &'a self,
        server_id: &'a McpServerId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let server_id = server_id.clone();
            self.call(|reply| DbRequest::DeleteMcpServer { server_id, reply })
                .await
        })
    }
}

impl ProjectRepository for SqliteStore {
    fn list_projects(
        &self,
        include_archived: bool,
    ) -> BoxFuture<'_, Result<Vec<ProjectRecord>, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ListProjects {
                include_archived,
                reply,
            })
            .await
        })
    }

    fn get_project<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Option<ProjectRecord>, StorageError>> {
        Box::pin(async move {
            let project_id = project_id.clone();
            self.call(|reply| DbRequest::GetProject { project_id, reply })
                .await
        })
    }

    fn upsert_project(&self, project: ProjectRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertProject { project, reply })
                .await
        })
    }

    fn delete_project<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let project_id = project_id.clone();
            self.call(|reply| DbRequest::DeleteProject { project_id, reply })
                .await
        })
    }

    fn list_project_files<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<ProjectFileRecord>, StorageError>> {
        Box::pin(async move {
            let project_id = project_id.clone();
            self.call(|reply| DbRequest::ListProjectFiles { project_id, reply })
                .await
        })
    }

    fn add_project_file(
        &self,
        file: ProjectFileRecord,
        chunks: Vec<String>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::AddProjectFile {
                file,
                chunks,
                reply,
            })
            .await
        })
    }

    fn delete_project_file<'a>(
        &'a self,
        project_id: &'a ProjectId,
        file_id: &'a ProjectFileId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let project_id = project_id.clone();
            let file_id = file_id.clone();
            self.call(|reply| DbRequest::DeleteProjectFile {
                project_id,
                file_id,
                reply,
            })
            .await
        })
    }

    fn search_project_chunks<'a>(
        &'a self,
        project_id: &'a ProjectId,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ProjectChunkHit>, StorageError>> {
        Box::pin(async move {
            let project_id = project_id.clone();
            let query = query.to_owned();
            self.call(|reply| DbRequest::SearchProjectChunks {
                project_id,
                query,
                limit,
                reply,
            })
            .await
        })
    }
}

impl BackgroundJobRepository for SqliteStore {
    fn list_jobs(
        &self,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<BackgroundJobRecord>, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ListJobs { limit, reply })
                .await
        })
    }

    fn upsert_job(&self, job: BackgroundJobRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move { self.call(|reply| DbRequest::UpsertJob { job, reply }).await })
    }
}

impl SkillAndTemplateRepository for SqliteStore {
    fn list_skill_enabled_overrides(
        &self,
    ) -> BoxFuture<'_, Result<HashMap<SkillId, bool>, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ListSkillEnabledOverrides { reply })
                .await
        })
    }

    fn set_skill_enabled<'a>(
        &'a self,
        skill_id: &'a SkillId,
        enabled: bool,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let skill_id = skill_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::SetSkillEnabled {
                skill_id,
                enabled,
                reply,
            })
            .await
        })
    }

    fn list_prompt_templates(
        &self,
    ) -> BoxFuture<'_, Result<Vec<PromptTemplateRecord>, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ListPromptTemplates { reply })
                .await
        })
    }

    fn upsert_prompt_template(
        &self,
        template: PromptTemplateRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertPromptTemplate { template, reply })
                .await
        })
    }

    fn delete_prompt_template<'a>(
        &'a self,
        template_id: &'a PromptTemplateId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let template_id = template_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeletePromptTemplate { template_id, reply })
                .await
        })
    }
}

impl GoalContractRepository for SqliteStore {
    fn get_goal_for_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<GoalContract>, StorageError>> {
        let conversation_id = conversation_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetGoalForConversation {
                conversation_id,
                reply,
            })
            .await
        })
    }

    fn list_goal_contracts<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
    ) -> BoxFuture<'a, Result<Vec<GoalContract>, StorageError>> {
        let project_id = project_id.cloned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListGoalContracts { project_id, reply })
                .await
        })
    }

    fn upsert_goal_contract(
        &self,
        contract: GoalContract,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertGoalContract { contract, reply })
                .await
        })
    }

    fn delete_goal_contract<'a>(
        &'a self,
        goal_id: &'a GoalContractId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let goal_id = goal_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeleteGoalContract { goal_id, reply })
                .await
        })
    }
}

impl AgentEventRepository for SqliteStore {
    fn append_agent_event(&self, event: AgentEvent) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::AppendAgentEvent { event, reply })
                .await
        })
    }

    fn list_session_agent_events<'a>(
        &'a self,
        session_id: &'a ConversationId,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<AgentEvent>, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListSessionAgentEvents {
                session_id,
                limit,
                reply,
            })
            .await
        })
    }

    fn list_task_agent_events<'a>(
        &'a self,
        task_id: &'a AgentTaskId,
    ) -> BoxFuture<'a, Result<Vec<AgentEvent>, StorageError>> {
        let task_id = task_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListTaskAgentEvents { task_id, reply })
                .await
        })
    }

    fn prune_session_agent_events<'a>(
        &'a self,
        session_id: &'a ConversationId,
        max_events: usize,
    ) -> BoxFuture<'a, Result<usize, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::PruneSessionAgentEvents {
                session_id,
                max_events,
                reply,
            })
            .await
        })
    }
}

impl ResourceRepository for SqliteStore {
    fn upsert_resource(&self, resource: Resource) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertResource { resource, reply })
                .await
        })
    }

    fn get_resource<'a>(
        &'a self,
        resource_id: &'a ResourceId,
    ) -> BoxFuture<'a, Result<Option<Resource>, StorageError>> {
        let resource_id = resource_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetResource { resource_id, reply })
                .await
        })
    }

    fn list_session_resources<'a>(
        &'a self,
        session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Resource>, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListSessionResources { session_id, reply })
                .await
        })
    }

    fn list_project_resources<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<Resource>, StorageError>> {
        let project_id = project_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListProjectResources { project_id, reply })
                .await
        })
    }

    fn link_message_resources(
        &self,
        links: Vec<MessageResourceLink>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::LinkMessageResources { links, reply })
                .await
        })
    }

    fn list_message_resources<'a>(
        &'a self,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<MessageResourceLink>, StorageError>> {
        let message_id = message_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListMessageResources { message_id, reply })
                .await
        })
    }
}

impl PlanRepository for SqliteStore {
    fn upsert_plan(&self, plan: ExecutionPlan) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertPlan { plan, reply })
                .await
        })
    }

    fn get_plan<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, StorageError>> {
        let plan_id = plan_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetPlan { plan_id, reply })
                .await
        })
    }

    fn get_active_plan_for_session<'a>(
        &'a self,
        session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetActivePlanForSession { session_id, reply })
                .await
        })
    }

    fn list_plan_revisions<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPlan>, StorageError>> {
        let plan_id = plan_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListPlanRevisions { plan_id, reply })
                .await
        })
    }
}

impl VectorStore for SqliteStore {
    fn upsert_vector(&self, entry: VectorEntry) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertVector { entry, reply })
                .await
        })
    }

    fn delete_vector<'a>(
        &'a self,
        id: &'a str,
        scope_key: &'a str,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        let id = id.to_owned();
        let scope_key = scope_key.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeleteVector {
                id,
                scope_key,
                reply,
            })
            .await
        })
    }

    fn delete_vectors_for_scope<'a>(
        &'a self,
        scope_key: &'a str,
    ) -> BoxFuture<'a, Result<usize, StorageError>> {
        let scope_key = scope_key.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeleteVectorsForScope { scope_key, reply })
                .await
        })
    }

    fn list_scope_vectors<'a>(
        &'a self,
        scope_key: &'a str,
        model_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<VectorEntry>, StorageError>> {
        let scope_key = scope_key.to_owned();
        let model_id = model_id.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListScopeVectors {
                scope_key,
                model_id,
                reply,
            })
            .await
        })
    }

    fn search_similar<'a>(
        &'a self,
        scope_key: &'a str,
        model_id: &'a str,
        query_embedding: &'a [f32],
        top_k: usize,
    ) -> BoxFuture<'a, Result<Vec<VectorSearchHit>, StorageError>> {
        let scope_key = scope_key.to_owned();
        let model_id = model_id.to_owned();
        let query_embedding = query_embedding.to_vec();
        Box::pin(async move {
            self.call(|reply| DbRequest::SearchSimilarVectors {
                scope_key,
                model_id,
                query_embedding,
                top_k,
                reply,
            })
            .await
        })
    }

    fn get_cached_embedding<'a>(
        &'a self,
        content_sha256: &'a str,
        model_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<f32>>, StorageError>> {
        let content_sha256 = content_sha256.to_owned();
        let model_id = model_id.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetCachedEmbedding {
                content_sha256,
                model_id,
                reply,
            })
            .await
        })
    }

    fn put_cached_embedding<'a>(
        &'a self,
        content_sha256: &'a str,
        model_id: &'a str,
        embedding: Vec<f32>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let content_sha256 = content_sha256.to_owned();
        let model_id = model_id.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::PutCachedEmbedding {
                content_sha256,
                model_id,
                embedding,
                reply,
            })
            .await
        })
    }

    fn get_indexed_sha256<'a>(
        &'a self,
        doc_id: &'a str,
        model_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        let doc_id = doc_id.to_owned();
        let model_id = model_id.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetIndexedSha256 {
                doc_id,
                model_id,
                reply,
            })
            .await
        })
    }
}

impl WorkingMemoryRepository for SqliteStore {
    fn upsert_working_memory(
        &self,
        memory: StructuredWorkingMemory,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertWorkingMemory { memory, reply })
                .await
        })
    }

    fn get_working_memory<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<StructuredWorkingMemory>, StorageError>> {
        let conversation_id = conversation_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetWorkingMemory {
                conversation_id,
                reply,
            })
            .await
        })
    }

    fn record_skill_outcome<'a>(
        &'a self,
        skill_slug: &'a str,
        succeeded: bool,
        token_overhead: u32,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let skill_slug = skill_slug.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::RecordSkillOutcome {
                skill_slug,
                succeeded,
                token_overhead,
                reply,
            })
            .await
        })
    }

    fn list_skill_stats(
        &self,
    ) -> BoxFuture<'_, Result<HashMap<String, SkillHistoricalStats>, StorageError>> {
        Box::pin(async move { self.call(|reply| DbRequest::ListSkillStats { reply }).await })
    }

    fn upsert_execution_pattern(
        &self,
        pattern: ExecutionPatternRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertExecutionPattern { pattern, reply })
                .await
        })
    }

    fn list_execution_patterns<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPatternRecord>, StorageError>> {
        let project_id = project_id.cloned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListExecutionPatterns {
                project_id,
                limit,
                reply,
            })
            .await
        })
    }

    fn upsert_failure_pattern(
        &self,
        pattern: FailurePatternRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertFailurePattern { pattern, reply })
                .await
        })
    }

    fn list_failure_patterns<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        now_secs: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<FailurePatternRecord>, StorageError>> {
        let project_id = project_id.cloned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListFailurePatterns {
                project_id,
                now_secs,
                limit,
                reply,
            })
            .await
        })
    }
}

impl ArtifactVersionRepository for SqliteStore {
    fn upsert_artifact_version(
        &self,
        record: ArtifactVersionRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertArtifactVersion { record, reply })
                .await
        })
    }

    fn get_artifact_version<'a>(
        &'a self,
        version_id: &'a ArtifactVersionId,
    ) -> BoxFuture<'a, Result<Option<ArtifactVersionRecord>, StorageError>> {
        let version_id = version_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetArtifactVersion { version_id, reply })
                .await
        })
    }

    fn list_project_artifact_versions<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>> {
        let project_id = project_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListProjectArtifactVersions { project_id, reply })
                .await
        })
    }

    fn list_resource_artifact_versions<'a>(
        &'a self,
        resource_id: &'a ResourceId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>> {
        let resource_id = resource_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListResourceArtifactVersions { resource_id, reply })
                .await
        })
    }

    fn list_session_artifact_versions<'a>(
        &'a self,
        session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<ArtifactVersionRecord>, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListSessionArtifactVersions { session_id, reply })
                .await
        })
    }

    fn update_artifact_version_status<'a>(
        &'a self,
        version_id: &'a ArtifactVersionId,
        validation_status: Option<ArtifactValidationStatus>,
        acceptance_status: Option<ArtifactAcceptanceStatus>,
        lifecycle_stage: Option<ArtifactLifecycleStage>,
    ) -> BoxFuture<'a, Result<Option<ArtifactVersionRecord>, StorageError>> {
        let version_id = version_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::UpdateArtifactVersionStatus {
                version_id,
                validation_status,
                acceptance_status,
                lifecycle_stage,
                reply,
            })
            .await
        })
    }
}

impl PermissionAuditRepository for SqliteStore {
    fn record_permission_audit(
        &self,
        event: PermissionAuditEvent,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::RecordPermissionAudit { event, reply })
                .await
        })
    }

    fn list_permission_audits<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<PermissionAuditEvent>, StorageError>> {
        let project_id = project_id.cloned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListPermissionAudits {
                project_id,
                limit,
                reply,
            })
            .await
        })
    }
}

impl StagedEditRepository for SqliteStore {
    fn upsert_staged_edit(&self, edit: StagedEdit) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertStagedEdit { edit, reply })
                .await
        })
    }

    fn list_staged_edits(&self) -> BoxFuture<'_, Result<Vec<StagedEdit>, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ListStagedEdits { reply })
                .await
        })
    }

    fn delete_staged_edit<'a>(
        &'a self,
        edit_id: &'a StagedEditId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let edit_id = edit_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeleteStagedEdit { edit_id, reply })
                .await
        })
    }
}

impl LearnRepository for SqliteStore {
    fn save_source_scope(&self, scope: SourceScope) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::SaveSourceScope { scope, reply })
                .await
        })
    }

    fn get_source_scope<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Option<SourceScope>, StorageError>> {
        let plan_id = plan_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetSourceScope { plan_id, reply })
                .await
        })
    }

    fn list_source_scopes(&self) -> BoxFuture<'_, Result<Vec<SourceScope>, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ListSourceScopes { reply })
                .await
        })
    }

    fn delete_source_scope<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let plan_id = plan_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeleteSourceScope { plan_id, reply })
                .await
        })
    }

    fn upsert_learn_progress(
        &self,
        entries: Vec<LearnNodeMeta>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertLearnProgress { entries, reply })
                .await
        })
    }

    fn list_learn_progress<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<LearnNodeMeta>, StorageError>> {
        let plan_id = plan_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListLearnProgress { plan_id, reply })
                .await
        })
    }

    fn upsert_learn_flashcards(
        &self,
        cards: Vec<Flashcard>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertLearnFlashcards { cards, reply })
                .await
        })
    }

    fn list_learn_flashcards<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<Flashcard>, StorageError>> {
        let plan_id = plan_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListLearnFlashcards { plan_id, reply })
                .await
        })
    }
}

impl ProviderRepository for SqliteStore {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        Box::pin(async move { self.call(|reply| DbRequest::ListProviders { reply }).await })
    }

    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertProvider { provider, reply })
                .await
        })
    }

    fn delete_provider<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let provider_id = provider_id.clone();
            self.call(|reply| DbRequest::DeleteProvider { provider_id, reply })
                .await
        })
    }
}

impl ModelSettingsRepository for SqliteStore {
    fn get_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>> {
        Box::pin(async move {
            let provider_id = provider_id.clone();
            let model_id = model_id.clone();
            self.call(|reply| DbRequest::GetModelSettings {
                provider_id,
                model_id,
                reply,
            })
            .await
        })
    }

    fn upsert_model_settings(
        &self,
        settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertModelSettings { settings, reply })
                .await
        })
    }

    fn delete_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let provider_id = provider_id.clone();
            let model_id = model_id.clone();
            self.call(|reply| DbRequest::DeleteModelSettings {
                provider_id,
                model_id,
                reply,
            })
            .await
        })
    }
}

fn worker_main(
    db_path: PathBuf,
    is_file_db: bool,
    mut req_rx: mpsc::Receiver<DbRequest>,
    init_tx: std::sync::mpsc::SyncSender<Result<(), StorageError>>,
) {
    let mut conn = match Connection::open(&db_path) {
        Ok(conn) => conn,
        Err(err) => {
            let _ = init_tx.send(Err(map_db_err(err)));
            return;
        }
    };

    if let Err(err) = initialize_connection(&mut conn, is_file_db) {
        let _ = init_tx.send(Err(err));
        return;
    }

    let _ = init_tx.send(Ok(()));

    while let Some(req) = req_rx.blocking_recv() {
        match req {
            DbRequest::CreateConversation { conv, reply } => {
                let _ = reply.send(handle_create_conversation(&mut conn, conv));
            }
            DbRequest::GetConversation {
                conversation_id,
                reply,
            } => {
                let _ = reply.send(handle_get_conversation(&conn, &conversation_id));
            }
            DbRequest::UpdateConversation { conv, reply } => {
                let _ = reply.send(handle_update_conversation(&mut conn, conv));
            }
            DbRequest::DeleteConversation {
                conversation_id,
                reply,
            } => {
                let _ = reply.send(handle_delete_conversation(&mut conn, &conversation_id));
            }
            DbRequest::ListConversations { reply } => {
                let _ = reply.send(handle_list_conversations(&conn));
            }
            DbRequest::AppendMessage { msg, reply } => {
                let _ = reply.send(handle_append_message(&mut conn, msg));
            }
            DbRequest::CheckpointMessage {
                message_id,
                content,
                reasoning,
                reply,
            } => {
                let _ = reply.send(handle_checkpoint_message(
                    &conn,
                    &message_id,
                    &content,
                    reasoning.as_deref(),
                ));
            }
            DbRequest::FinalizeMessage { update, reply } => {
                let _ = reply.send(handle_finalize_message(&mut conn, update));
            }
            DbRequest::ReopenStoppedMessage {
                conversation_id,
                message_id,
                reply,
            } => {
                let _ = reply.send(handle_reopen_stopped_message(
                    &mut conn,
                    &conversation_id,
                    &message_id,
                ));
            }
            DbRequest::ListActiveBranch {
                conversation_id,
                reply,
            } => {
                let _ = reply.send(handle_list_active_branch(&conn, &conversation_id));
            }
            DbRequest::ListBranchToMessage {
                conversation_id,
                message_id,
                reply,
            } => {
                let _ = reply.send(handle_list_branch_to_message(
                    &conn,
                    &conversation_id,
                    &message_id,
                ));
            }
            DbRequest::DeleteMessageSubtree {
                conversation_id,
                message_id,
                reply,
            } => {
                let _ = reply.send(handle_delete_message_subtree(
                    &mut conn,
                    &conversation_id,
                    &message_id,
                ));
            }
            DbRequest::SearchFts {
                query,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_search_fts(&conn, &query, limit));
            }
            DbRequest::ListBranchSiblings {
                conversation_id,
                branch_keys,
                reply,
            } => {
                let _ = reply.send(handle_list_branch_siblings(
                    &conn,
                    &conversation_id,
                    &branch_keys,
                ));
            }
            DbRequest::SwitchActiveBranch {
                conversation_id,
                target_message_id,
                reply,
            } => {
                let _ = reply.send(handle_switch_active_branch(
                    &mut conn,
                    &conversation_id,
                    &target_message_id,
                ));
            }
            DbRequest::ListAllMessages {
                conversation_id,
                reply,
            } => {
                let _ = reply.send(handle_list_all_messages(&conn, &conversation_id));
            }
            DbRequest::ImportBundle {
                assistants,
                conversations,
                reply,
            } => {
                let _ = reply.send(handle_import_bundle(&mut conn, assistants, conversations));
            }
            DbRequest::AttachImages { attachments, reply } => {
                let _ = reply.send(handle_attach_images(&mut conn, &attachments));
            }
            DbRequest::ListConversationAttachments {
                conversation_id,
                reply,
            } => {
                let _ = reply.send(handle_list_conversation_attachments(
                    &conn,
                    &conversation_id,
                ));
            }
            DbRequest::ListAssistants { reply } => {
                let _ = reply.send(handle_list_assistants(&conn));
            }
            DbRequest::GetAssistant {
                assistant_id,
                reply,
            } => {
                let _ = reply.send(handle_get_assistant(&conn, &assistant_id));
            }
            DbRequest::UpsertAssistant { assistant, reply } => {
                let _ = reply.send(handle_upsert_assistant(&conn, assistant));
            }
            DbRequest::DeleteAssistant {
                assistant_id,
                reply,
            } => {
                let _ = reply.send(handle_delete_assistant(&mut conn, &assistant_id));
            }
            DbRequest::ListMcpServers { reply } => {
                let _ = reply.send(handle_list_mcp_servers(&conn));
            }
            DbRequest::UpsertMcpServer { server, reply } => {
                let _ = reply.send(handle_upsert_mcp_server(&conn, server));
            }
            DbRequest::DeleteMcpServer { server_id, reply } => {
                let _ = reply.send(handle_delete_mcp_server(&conn, &server_id));
            }
            DbRequest::ListProjects {
                include_archived,
                reply,
            } => {
                let _ = reply.send(handle_list_projects(&conn, include_archived));
            }
            DbRequest::GetProject { project_id, reply } => {
                let _ = reply.send(handle_get_project(&conn, &project_id));
            }
            DbRequest::UpsertProject { project, reply } => {
                let _ = reply.send(handle_upsert_project(&conn, project));
            }
            DbRequest::DeleteProject { project_id, reply } => {
                let _ = reply.send(handle_delete_project(&mut conn, &project_id));
            }
            DbRequest::ListProjectFiles { project_id, reply } => {
                let _ = reply.send(handle_list_project_files(&conn, &project_id));
            }
            DbRequest::AddProjectFile {
                file,
                chunks,
                reply,
            } => {
                let _ = reply.send(handle_add_project_file(&mut conn, file, &chunks));
            }
            DbRequest::DeleteProjectFile {
                project_id,
                file_id,
                reply,
            } => {
                let _ = reply.send(handle_delete_project_file(&mut conn, &project_id, &file_id));
            }
            DbRequest::SearchProjectChunks {
                project_id,
                query,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_search_project_chunks(
                    &conn,
                    &project_id,
                    &query,
                    limit,
                ));
            }
            DbRequest::ListJobs { limit, reply } => {
                let _ = reply.send(handle_list_jobs(&conn, limit));
            }
            DbRequest::UpsertJob { job, reply } => {
                let _ = reply.send(handle_upsert_job(&conn, job));
            }
            DbRequest::ListSkillEnabledOverrides { reply } => {
                let _ = reply.send(handle_list_skill_enabled_overrides(&conn));
            }
            DbRequest::SetSkillEnabled {
                skill_id,
                enabled,
                reply,
            } => {
                let _ = reply.send(handle_set_skill_enabled(&conn, &skill_id, enabled));
            }
            DbRequest::ListPromptTemplates { reply } => {
                let _ = reply.send(handle_list_prompt_templates(&conn));
            }
            DbRequest::UpsertPromptTemplate { template, reply } => {
                let _ = reply.send(handle_upsert_prompt_template(&conn, template));
            }
            DbRequest::DeletePromptTemplate { template_id, reply } => {
                let _ = reply.send(handle_delete_prompt_template(&conn, &template_id));
            }
            DbRequest::GetGoalForConversation {
                conversation_id,
                reply,
            } => {
                let _ = reply.send(handle_get_goal_for_conversation(&conn, &conversation_id));
            }
            DbRequest::ListGoalContracts { project_id, reply } => {
                let _ = reply.send(handle_list_goal_contracts(&conn, project_id.as_ref()));
            }
            DbRequest::UpsertGoalContract { contract, reply } => {
                let _ = reply.send(handle_upsert_goal_contract(&conn, contract));
            }
            DbRequest::DeleteGoalContract { goal_id, reply } => {
                let _ = reply.send(handle_delete_goal_contract(&conn, &goal_id));
            }
            DbRequest::AppendAgentEvent { event, reply } => {
                let _ = reply.send(handle_append_agent_event(&conn, event));
            }
            DbRequest::ListSessionAgentEvents {
                session_id,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list_session_agent_events(&conn, &session_id, limit));
            }
            DbRequest::ListTaskAgentEvents { task_id, reply } => {
                let _ = reply.send(handle_list_task_agent_events(&conn, &task_id));
            }
            DbRequest::PruneSessionAgentEvents {
                session_id,
                max_events,
                reply,
            } => {
                let _ = reply.send(handle_prune_session_agent_events(
                    &conn,
                    &session_id,
                    max_events,
                ));
            }
            DbRequest::UpsertResource { resource, reply } => {
                let _ = reply.send(handle_upsert_resource(&conn, resource));
            }
            DbRequest::GetResource { resource_id, reply } => {
                let _ = reply.send(handle_get_resource(&conn, &resource_id));
            }
            DbRequest::ListSessionResources { session_id, reply } => {
                let _ = reply.send(handle_list_session_resources(&conn, &session_id));
            }
            DbRequest::ListProjectResources { project_id, reply } => {
                let _ = reply.send(handle_list_project_resources(&conn, &project_id));
            }
            DbRequest::LinkMessageResources { links, reply } => {
                let _ = reply.send(handle_link_message_resources(&mut conn, links));
            }
            DbRequest::ListMessageResources { message_id, reply } => {
                let _ = reply.send(handle_list_message_resources(&conn, &message_id));
            }
            DbRequest::UpsertPlan { plan, reply } => {
                let _ = reply.send(handle_upsert_plan(&mut conn, plan));
            }
            DbRequest::GetPlan { plan_id, reply } => {
                let _ = reply.send(handle_get_plan(&conn, &plan_id));
            }
            DbRequest::GetActivePlanForSession { session_id, reply } => {
                let _ = reply.send(handle_get_active_plan_for_session(&conn, &session_id));
            }
            DbRequest::ListPlanRevisions { plan_id, reply } => {
                let _ = reply.send(handle_list_plan_revisions(&conn, &plan_id));
            }
            DbRequest::UpsertVector { entry, reply } => {
                let _ = reply.send(handle_upsert_vector(&conn, entry));
            }
            DbRequest::DeleteVector {
                id,
                scope_key,
                reply,
            } => {
                let res = conn
                    .execute(
                        "DELETE FROM vector_entries WHERE id = ?1 AND scope_key = ?2",
                        params![id, scope_key],
                    )
                    .map(|n| n > 0)
                    .map_err(map_db_err);
                let _ = reply.send(res);
            }
            DbRequest::DeleteVectorsForScope { scope_key, reply } => {
                let _ = reply.send(handle_delete_vectors_for_scope(&conn, &scope_key));
            }
            DbRequest::ListScopeVectors {
                scope_key,
                model_id,
                reply,
            } => {
                let _ = reply.send(handle_list_scope_vectors(&conn, &scope_key, &model_id));
            }
            DbRequest::SearchSimilarVectors {
                scope_key,
                model_id,
                query_embedding,
                top_k,
                reply,
            } => {
                let _ = reply.send(handle_search_similar_vectors(
                    &conn,
                    &scope_key,
                    &model_id,
                    &query_embedding,
                    top_k,
                ));
            }
            DbRequest::GetCachedEmbedding {
                content_sha256,
                model_id,
                reply,
            } => {
                let _ = reply.send(handle_get_cached_embedding(
                    &conn,
                    &content_sha256,
                    &model_id,
                ));
            }
            DbRequest::PutCachedEmbedding {
                content_sha256,
                model_id,
                embedding,
                reply,
            } => {
                let _ = reply.send(handle_put_cached_embedding(
                    &conn,
                    &content_sha256,
                    &model_id,
                    &embedding,
                ));
            }
            DbRequest::GetIndexedSha256 {
                doc_id,
                model_id,
                reply,
            } => {
                let _ = reply.send(handle_get_indexed_sha256(&conn, &doc_id, &model_id));
            }
            DbRequest::UpsertWorkingMemory { memory, reply } => {
                let _ = reply.send(handle_upsert_working_memory(&conn, memory));
            }
            DbRequest::GetWorkingMemory {
                conversation_id,
                reply,
            } => {
                let _ = reply.send(handle_get_working_memory(&conn, &conversation_id));
            }
            DbRequest::RecordSkillOutcome {
                skill_slug,
                succeeded,
                token_overhead,
                reply,
            } => {
                let _ = reply.send(handle_record_skill_outcome(
                    &conn,
                    &skill_slug,
                    succeeded,
                    token_overhead,
                ));
            }
            DbRequest::ListSkillStats { reply } => {
                let _ = reply.send(handle_list_skill_stats(&conn));
            }
            DbRequest::UpsertExecutionPattern { pattern, reply } => {
                let _ = reply.send(handle_upsert_execution_pattern(&conn, pattern));
            }
            DbRequest::ListExecutionPatterns {
                project_id,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list_execution_patterns(
                    &conn,
                    project_id.as_ref(),
                    limit,
                ));
            }
            DbRequest::UpsertFailurePattern { pattern, reply } => {
                let _ = reply.send(handle_upsert_failure_pattern(&conn, pattern));
            }
            DbRequest::ListFailurePatterns {
                project_id,
                now_secs,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list_failure_patterns(
                    &conn,
                    project_id.as_ref(),
                    now_secs,
                    limit,
                ));
            }
            DbRequest::UpsertArtifactVersion { record, reply } => {
                let _ = reply.send(handle_upsert_artifact_version(&conn, record));
            }
            DbRequest::GetArtifactVersion { version_id, reply } => {
                let _ = reply.send(handle_get_artifact_version(&conn, &version_id));
            }
            DbRequest::ListProjectArtifactVersions { project_id, reply } => {
                let _ = reply.send(handle_list_project_artifact_versions(&conn, &project_id));
            }
            DbRequest::ListResourceArtifactVersions { resource_id, reply } => {
                let _ = reply.send(handle_list_resource_artifact_versions(&conn, &resource_id));
            }
            DbRequest::ListSessionArtifactVersions { session_id, reply } => {
                let _ = reply.send(handle_list_session_artifact_versions(&conn, &session_id));
            }
            DbRequest::UpdateArtifactVersionStatus {
                version_id,
                validation_status,
                acceptance_status,
                lifecycle_stage,
                reply,
            } => {
                let _ = reply.send(handle_update_artifact_version_status(
                    &conn,
                    &version_id,
                    validation_status,
                    acceptance_status,
                    lifecycle_stage,
                ));
            }
            DbRequest::ListProviders { reply } => {
                let _ = reply.send(handle_list_providers(&conn));
            }
            DbRequest::UpsertProvider { provider, reply } => {
                let _ = reply.send(handle_upsert_provider(&mut conn, provider));
            }
            DbRequest::DeleteProvider { provider_id, reply } => {
                let _ = reply.send(handle_delete_provider(&conn, &provider_id));
            }
            DbRequest::GetModelSettings {
                provider_id,
                model_id,
                reply,
            } => {
                let _ = reply.send(handle_get_model_settings(&conn, &provider_id, &model_id));
            }
            DbRequest::UpsertModelSettings { settings, reply } => {
                let _ = reply.send(handle_upsert_model_settings(&conn, settings));
            }
            DbRequest::DeleteModelSettings {
                provider_id,
                model_id,
                reply,
            } => {
                let _ = reply.send(handle_delete_model_settings(&conn, &provider_id, &model_id));
            }
            DbRequest::RecordPermissionAudit { event, reply } => {
                let _ = reply.send(handle_record_permission_audit(&conn, event));
            }
            DbRequest::ListPermissionAudits {
                project_id,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list_permission_audits(
                    &conn,
                    project_id.as_ref(),
                    limit,
                ));
            }
            DbRequest::UpsertStagedEdit { edit, reply } => {
                let _ = reply.send(handle_upsert_staged_edit(&conn, edit));
            }
            DbRequest::ListStagedEdits { reply } => {
                let _ = reply.send(handle_list_staged_edits(&conn));
            }
            DbRequest::DeleteStagedEdit { edit_id, reply } => {
                let _ = reply.send(handle_delete_staged_edit(&conn, &edit_id));
            }
            DbRequest::SaveSourceScope { scope, reply } => {
                let _ = reply.send(handle_save_source_scope(&conn, scope));
            }
            DbRequest::GetSourceScope { plan_id, reply } => {
                let _ = reply.send(handle_get_source_scope(&conn, &plan_id));
            }
            DbRequest::ListSourceScopes { reply } => {
                let _ = reply.send(handle_list_source_scopes(&conn));
            }
            DbRequest::DeleteSourceScope { plan_id, reply } => {
                let _ = reply.send(handle_delete_source_scope(&mut conn, &plan_id));
            }
            DbRequest::UpsertLearnProgress { entries, reply } => {
                let _ = reply.send(handle_upsert_learn_progress(&conn, entries));
            }
            DbRequest::ListLearnProgress { plan_id, reply } => {
                let _ = reply.send(handle_list_learn_progress(&conn, &plan_id));
            }
            DbRequest::UpsertLearnFlashcards { cards, reply } => {
                let _ = reply.send(handle_upsert_learn_flashcards(&conn, cards));
            }
            DbRequest::ListLearnFlashcards { plan_id, reply } => {
                let _ = reply.send(handle_list_learn_flashcards(&conn, &plan_id));
            }
            DbRequest::UpsertMemory { record, reply } => {
                let _ = reply.send(handle_upsert_memory(&conn, record));
            }
            DbRequest::GetMemory { id, reply } => {
                let _ = reply.send(handle_get_memory(&conn, &id));
            }
            DbRequest::ListMemories {
                scope,
                query,
                include_expired,
                now,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list_memories(
                    &conn,
                    &scope,
                    query.as_deref(),
                    include_expired,
                    now,
                    limit,
                ));
            }
            DbRequest::SearchMemoriesFts {
                project_id,
                query,
                now,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_search_memories_fts(
                    &conn,
                    project_id.as_ref(),
                    &query,
                    now,
                    limit,
                ));
            }
            DbRequest::UpsertResearchSession { record, reply } => {
                let _ = reply.send(handle_upsert_research_session(&conn, record));
            }
            DbRequest::GetResearchSession { session_id, reply } => {
                let _ = reply.send(handle_get_research_session(&conn, &session_id));
            }
            DbRequest::ListResearchSessions {
                project_id,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list_research_sessions(
                    &conn,
                    project_id.as_ref(),
                    limit,
                ));
            }
            DbRequest::DeleteResearchSession { session_id, reply } => {
                let _ = reply.send(handle_delete_research_session(&mut conn, &session_id));
            }
            DbRequest::UpsertResearchSource { record, reply } => {
                let _ = reply.send(handle_upsert_research_source(&conn, record));
            }
            DbRequest::ListResearchSources { session_id, reply } => {
                let _ = reply.send(handle_list_research_sources(&conn, &session_id));
            }
            DbRequest::MarkResearchSourceClaimsExtracted { source_id, reply } => {
                let _ = reply.send(handle_mark_research_source_claims_extracted(
                    &conn, &source_id,
                ));
            }
            DbRequest::ReplaceResearchClaims {
                session_id,
                claims,
                reply,
            } => {
                let _ = reply.send(handle_replace_research_claims(
                    &mut conn,
                    &session_id,
                    claims,
                ));
            }
            DbRequest::ListResearchClaims { session_id, reply } => {
                let _ = reply.send(handle_list_research_claims(&conn, &session_id));
            }
            DbRequest::ReplaceResearchSourceChunks {
                session_id,
                source_id,
                url,
                title,
                chunks,
                reply,
            } => {
                let _ = reply.send(handle_replace_research_source_chunks(
                    &mut conn,
                    &session_id,
                    &source_id,
                    &url,
                    &title,
                    chunks,
                ));
            }
            DbRequest::SearchResearchChunksFts {
                session_id,
                query,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_search_research_chunks_fts(
                    &conn,
                    &session_id,
                    &query,
                    limit,
                ));
            }
            DbRequest::DeleteMemory { id, reply } => {
                let _ = reply.send(handle_delete_memory(&mut conn, &id));
            }
            DbRequest::UpsertDecision { record, reply } => {
                let _ = reply.send(handle_upsert_decision(&conn, record));
            }
            DbRequest::GetDecision { id, reply } => {
                let _ = reply.send(handle_get_decision(&conn, &id));
            }
            DbRequest::ListDecisions {
                project_id,
                status_filter,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list_decisions(
                    &conn,
                    &project_id,
                    status_filter,
                    limit,
                ));
            }
            DbRequest::SearchDecisionsFts {
                project_id,
                query,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_search_decisions_fts(
                    &conn,
                    &project_id,
                    &query,
                    limit,
                ));
            }
            DbRequest::SupersedeDecision {
                old_id,
                new_decision,
                reply,
            } => {
                let _ = reply.send(handle_supersede_decision(&mut conn, &old_id, new_decision));
            }
            DbRequest::DeleteDecision { id, reply } => {
                let _ = reply.send(handle_delete_decision(&mut conn, &id));
            }
            DbRequest::RecordMemoryAccess { ids, now, reply } => {
                let _ = reply.send(handle_record_memory_access(&mut conn, &ids, now));
            }
            DbRequest::PurgeExpiredMemories { now, reply } => {
                let _ = reply.send(handle_purge_expired_memories(&mut conn, now));
            }
            DbRequest::MarkConflictGroup {
                ids,
                group_id,
                reply,
            } => {
                let _ = reply.send(handle_mark_conflict_group(&mut conn, &ids, &group_id));
            }
            DbRequest::ClearConflictGroup { group_id, reply } => {
                let _ = reply.send(handle_clear_conflict_group(&conn, &group_id));
            }
            DbRequest::DismissConflictPair {
                pair_key,
                now,
                reply,
            } => {
                let _ = reply.send(handle_dismiss_conflict_pair(&conn, &pair_key, now));
            }
            DbRequest::ListDismissedConflicts { reply } => {
                let _ = reply.send(handle_list_dismissed_conflicts(&conn));
            }
            DbRequest::RecordMemoryObservation { observation, reply } => {
                let _ = reply.send(handle_record_memory_observation(&conn, observation));
            }
            DbRequest::ListMemoryObservations {
                scope,
                status,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list_memory_observations(
                    &conn, &scope, status, limit,
                ));
            }
            DbRequest::ClaimPendingObservations {
                scope,
                worker_id,
                now,
                lease_secs,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_claim_pending_observations(
                    &mut conn, &scope, &worker_id, now, lease_secs, limit,
                ));
            }
            DbRequest::CompleteMemoryObservation {
                id,
                worker_id,
                now,
                reply,
            } => {
                let _ = reply.send(handle_complete_memory_observation(
                    &conn, &id, &worker_id, now,
                ));
            }
            DbRequest::FailMemoryObservation {
                id,
                worker_id,
                error,
                retryable,
                reply,
            } => {
                let _ = reply.send(handle_fail_memory_observation(
                    &conn, &id, &worker_id, &error, retryable,
                ));
            }
            DbRequest::CountPendingObservations { scope, now, reply } => {
                let _ = reply.send(handle_count_pending_observations(&conn, &scope, now));
            }
            DbRequest::ApplyConsolidationBatch {
                worker_id,
                now,
                batch,
                reply,
            } => {
                let _ = reply.send(handle_apply_consolidation_batch(
                    &mut conn, &worker_id, now, batch,
                ));
            }
            DbRequest::RebuildMemoryIndexes { reply } => {
                let _ = reply.send(handle_rebuild_memory_indexes(&mut conn));
            }
            DbRequest::Shutdown { reply } => {
                let _ = reply.send(run_wal_checkpoint(&conn));
                return;
            }
        }
    }

    let _ = run_wal_checkpoint(&conn);
}

fn run_wal_checkpoint(conn: &Connection) -> Result<(), StorageError> {
    let (busy, log_frames, checkpointed): (i64, i64, i64) = conn
        .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .map_err(map_db_err)?;
    tracing::debug!(
        busy,
        log_frames,
        checkpointed,
        "SQLite WAL passive checkpoint completed"
    );
    Ok(())
}

fn serialize_json<T: Serialize>(value: &T) -> Result<String, StorageError> {
    serde_json::to_string(value).map_err(|err| StorageError::Serialization(err.to_string()))
}

fn deserialize_json<T: for<'de> Deserialize<'de>>(raw: &str) -> Result<T, StorageError> {
    serde_json::from_str(raw).map_err(|err| StorageError::Serialization(err.to_string()))
}

fn i64_to_u32(val: i64) -> Result<u32, StorageError> {
    u32::try_from(val)
        .map_err(|_| StorageError::Database(format!("integer {val} out of range for u32")))
}

fn handle_create_conversation(
    conn: &mut Connection,
    conv: ConversationRecord,
) -> Result<(), StorageError> {
    let params_json = serialize_json(&conv.params)?;
    let tx = conn.transaction().map_err(map_db_err)?;

    tx.execute(
        "INSERT INTO conversations (
            id, title, project_id, provider_id, model_id, assistant_id, active_leaf_message_id,
            system_prompt, params_json, archived, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            conv.id.as_str(),
            conv.title,
            conv.project_id.as_ref().map(ProjectId::as_str),
            conv.provider_id.as_ref().map(ProviderId::as_str),
            conv.model_id.as_ref().map(ModelId::as_str),
            conv.assistant_id.as_deref(),
            conv.active_leaf_message_id.as_ref().map(MessageId::as_str),
            conv.system_prompt,
            params_json,
            i64::from(conv.archived),
            conv.created_at,
            conv.updated_at,
        ],
    )
    .map_err(map_db_err)?;

    tx.execute(
        "INSERT INTO search_fts (conversation_id, message_id, title, content)
         VALUES (?1, NULL, ?2, '')",
        params![conv.id.as_str(), conv.title],
    )
    .map_err(map_db_err)?;

    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_get_conversation(
    conn: &Connection,
    conversation_id: &ConversationId,
) -> Result<Option<ConversationRecord>, StorageError> {
    let row = conn
        .query_row(
            "SELECT id, title, project_id, provider_id, model_id, assistant_id, active_leaf_message_id,
                    system_prompt, params_json, archived, created_at, updated_at
             FROM conversations
             WHERE id = ?1",
            [conversation_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, i64>(9)?,
                    row.get::<_, i64>(10)?,
                    row.get::<_, i64>(11)?,
                ))
            },
        )
        .optional()
        .map_err(map_db_err)?;

    let Some((
        id,
        title,
        project_id,
        provider_id,
        model_id,
        assistant_id,
        active_leaf_message_id,
        system_prompt,
        params_json,
        archived,
        created_at,
        updated_at,
    )) = row
    else {
        return Ok(None);
    };

    let params: SamplingParams = deserialize_json(&params_json)?;
    Ok(Some(ConversationRecord {
        id: ConversationId::new(id),
        title,
        project_id: project_id.map(ProjectId::new),
        provider_id: provider_id.map(ProviderId::new),
        model_id: model_id.map(ModelId::new),
        assistant_id,
        active_leaf_message_id: active_leaf_message_id.map(MessageId::new),
        system_prompt,
        params,
        archived: archived != 0,
        created_at,
        updated_at,
    }))
}

fn handle_update_conversation(
    conn: &mut Connection,
    conv: ConversationRecord,
) -> Result<(), StorageError> {
    let params_json = serialize_json(&conv.params)?;
    let tx = conn.transaction().map_err(map_db_err)?;

    let changed = tx
        .execute(
            "UPDATE conversations
             SET title = ?1,
                 project_id = ?2,
                 provider_id = ?3,
                 model_id = ?4,
                 assistant_id = ?5,
                 system_prompt = ?6,
                 params_json = ?7,
                 archived = ?8,
                 updated_at = ?9
             WHERE id = ?10",
            params![
                conv.title,
                conv.project_id.as_ref().map(ProjectId::as_str),
                conv.provider_id.as_ref().map(ProviderId::as_str),
                conv.model_id.as_ref().map(ModelId::as_str),
                conv.assistant_id.as_deref(),
                conv.system_prompt,
                params_json,
                i64::from(conv.archived),
                conv.updated_at,
                conv.id.as_str(),
            ],
        )
        .map_err(map_db_err)?;

    if changed == 0 {
        return Err(StorageError::NotFound(format!(
            "conversation '{}'",
            conv.id
        )));
    }

    tx.execute(
        "DELETE FROM search_fts WHERE conversation_id = ?1 AND message_id IS NULL",
        [conv.id.as_str()],
    )
    .map_err(map_db_err)?;

    tx.execute(
        "INSERT INTO search_fts (conversation_id, message_id, title, content)
         VALUES (?1, NULL, ?2, '')",
        params![conv.id.as_str(), conv.title],
    )
    .map_err(map_db_err)?;

    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_delete_conversation(
    conn: &mut Connection,
    conversation_id: &ConversationId,
) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;

    tx.execute(
        "DELETE FROM search_fts WHERE conversation_id = ?1",
        [conversation_id.as_str()],
    )
    .map_err(map_db_err)?;

    let deleted = tx
        .execute(
            "DELETE FROM conversations WHERE id = ?1",
            [conversation_id.as_str()],
        )
        .map_err(map_db_err)?;

    if deleted == 0 {
        return Err(StorageError::NotFound(format!(
            "conversation '{conversation_id}'"
        )));
    }

    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_checkpoint_message(
    conn: &Connection,
    message_id: &MessageId,
    content: &str,
    reasoning: Option<&str>,
) -> Result<(), StorageError> {
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM messages WHERE id = ?1",
            [message_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;

    match status.as_deref() {
        None => Err(StorageError::NotFound(format!("message '{message_id}'"))),
        Some("streaming") => {
            conn.execute(
                "UPDATE messages SET content = ?1, reasoning = ?2 WHERE id = ?3 AND status = 'streaming'",
                params![content, reasoning, message_id.as_str()],
            )
            .map_err(map_db_err)?;
            Ok(())
        }
        Some(other) => Err(StorageError::Database(format!(
            "cannot checkpoint message '{message_id}' with non-streaming status '{other}'"
        ))),
    }
}

fn handle_finalize_message(
    conn: &mut Connection,
    update: MessageFinalize,
) -> Result<(), StorageError> {
    if matches!(
        update.status,
        MessageStatus::Pending | MessageStatus::Streaming
    ) {
        return Err(StorageError::Database(format!(
            "finalize_message requires terminal status, got '{}'",
            update.status
        )));
    }

    let metadata_json = serialize_json(&update.metadata)?;
    let prompt_tokens = update.usage.and_then(|u| u.prompt_tokens).map(i64::from);
    let completion_tokens = update
        .usage
        .and_then(|u| u.completion_tokens)
        .map(i64::from);
    let tokens_per_second = update.usage.and_then(|u| u.tokens_per_second);

    let tx = conn.transaction().map_err(map_db_err)?;

    let changed = tx
        .execute(
            "UPDATE messages
             SET content = ?1,
                 reasoning = ?2,
                 status = ?3,
                 error_code = ?4,
                 error_message = ?5,
                 prompt_tokens = ?6,
                 completion_tokens = ?7,
                 tokens_per_second = ?8,
                 metadata_json = ?9,
                 completed_at = ?10
             WHERE id = ?11 AND conversation_id = ?12",
            params![
                update.content,
                update.reasoning,
                update.status.as_str(),
                update.error_code,
                update.error_message,
                prompt_tokens,
                completion_tokens,
                tokens_per_second,
                metadata_json,
                update.completed_at,
                update.message_id.as_str(),
                update.conversation_id.as_str(),
            ],
        )
        .map_err(map_db_err)?;

    if changed == 0 {
        return Err(StorageError::NotFound(format!(
            "message '{}' in conversation '{}'",
            update.message_id, update.conversation_id
        )));
    }

    tx.execute(
        "UPDATE conversations
         SET updated_at = CASE WHEN updated_at < ?1 THEN ?1 ELSE updated_at END
         WHERE id = ?2",
        params![update.completed_at, update.conversation_id.as_str()],
    )
    .map_err(map_db_err)?;

    tx.execute(
        "DELETE FROM search_fts WHERE conversation_id = ?1 AND message_id = ?2",
        params![update.conversation_id.as_str(), update.message_id.as_str()],
    )
    .map_err(map_db_err)?;

    tx.execute(
        "INSERT INTO search_fts (conversation_id, message_id, title, content)
         VALUES (?1, ?2, '', ?3)",
        params![
            update.conversation_id.as_str(),
            update.message_id.as_str(),
            update.content,
        ],
    )
    .map_err(map_db_err)?;

    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_reopen_stopped_message(
    conn: &mut Connection,
    conversation_id: &ConversationId,
    message_id: &MessageId,
) -> Result<Message, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;

    let existing = tx
        .query_row(
            "SELECT id, conversation_id, parent_id, role, content, reasoning,
                    status, provider_id, model_id, error_code, error_message,
                    prompt_tokens, completion_tokens, tokens_per_second,
                    metadata_json, created_at, completed_at
             FROM messages
             WHERE id = ?1 AND conversation_id = ?2",
            params![message_id.as_str(), conversation_id.as_str()],
            |row| Ok(read_message_row(row)),
        )
        .optional()
        .map_err(map_db_err)?
        .transpose()?
        .ok_or_else(|| {
            StorageError::NotFound(format!(
                "message '{message_id}' in conversation '{conversation_id}'"
            ))
        })?;

    if existing.role != MessageRole::Assistant {
        return Err(StorageError::Database(format!(
            "cannot reopen non-assistant message '{message_id}' (role: '{}')",
            existing.role
        )));
    }

    if existing.status != MessageStatus::Stopped {
        return Err(StorageError::Database(format!(
            "cannot reopen message '{message_id}' with status '{}' (expected 'stopped')",
            existing.status
        )));
    }

    let has_children: i64 = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id = ?1 AND parent_id = ?2)",
            params![conversation_id.as_str(), message_id.as_str()],
            |row| row.get(0),
        )
        .map_err(map_db_err)?;
    if has_children != 0 {
        return Err(StorageError::Database(format!(
            "cannot reopen non-leaf message '{message_id}': downstream replies exist"
        )));
    }

    tx.execute(
        "UPDATE messages
         SET status = 'streaming',
             error_code = NULL,
             error_message = NULL,
             completed_at = NULL
         WHERE id = ?1 AND conversation_id = ?2",
        params![message_id.as_str(), conversation_id.as_str()],
    )
    .map_err(map_db_err)?;

    tx.execute(
        "UPDATE conversations
         SET active_leaf_message_id = ?1
         WHERE id = ?2",
        params![message_id.as_str(), conversation_id.as_str()],
    )
    .map_err(map_db_err)?;

    tx.commit().map_err(map_db_err)?;

    let mut reopened = existing;
    reopened.status = MessageStatus::Streaming;
    reopened.error_code = None;
    reopened.error_message = None;
    reopened.completed_at = None;
    Ok(reopened)
}

fn handle_list_conversations(conn: &Connection) -> Result<Vec<ConversationSummary>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, title, project_id, provider_id, model_id, active_leaf_message_id, archived, created_at, updated_at
             FROM conversations
             WHERE id NOT IN (
                 SELECT ep.session_id
                 FROM execution_plans ep
                 INNER JOIN learn_source_scopes lss ON lss.plan_id = ep.id
                 WHERE ep.session_id IS NOT NULL
             )
             ORDER BY updated_at DESC, created_at DESC, rowid DESC",
        )
        .map_err(map_db_err)?;

    let rows = stmt
        .query_map([], |row| {
            let id: String = row.get(0)?;
            let title: String = row.get(1)?;
            let project_id: Option<String> = row.get(2)?;
            let provider_id: Option<String> = row.get(3)?;
            let model_id: Option<String> = row.get(4)?;
            let active_leaf_message_id: Option<String> = row.get(5)?;
            let archived: i64 = row.get(6)?;
            let created_at: i64 = row.get(7)?;
            let updated_at: i64 = row.get(8)?;
            Ok(ConversationSummary {
                id: ConversationId::new(id),
                title,
                project_id: project_id.map(ProjectId::new),
                provider_id: provider_id.map(ProviderId::new),
                model_id: model_id.map(ModelId::new),
                active_leaf_message_id: active_leaf_message_id.map(MessageId::new),
                archived: archived != 0,
                created_at,
                updated_at,
            })
        })
        .map_err(map_db_err)?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(map_db_err)?);
    }
    Ok(out)
}

fn handle_append_message(conn: &mut Connection, msg: Message) -> Result<(), StorageError> {
    let metadata_json = serialize_json(&msg.metadata)?;
    let tx = conn.transaction().map_err(map_db_err)?;

    if let Some(ref parent_id) = msg.parent_id {
        let parent_conv: Option<String> = tx
            .query_row(
                "SELECT conversation_id FROM messages WHERE id = ?1",
                [parent_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_db_err)?;
        match parent_conv {
            Some(ref cid) if cid == msg.conversation_id.as_str() => {}
            Some(_) => {
                return Err(StorageError::Database(format!(
                    "parent message '{}' belongs to a different conversation",
                    parent_id
                )));
            }
            None => {
                return Err(StorageError::NotFound(format!(
                    "parent message '{}'",
                    parent_id
                )));
            }
        }
    }

    let prompt_tokens = msg.usage.and_then(|u| u.prompt_tokens).map(i64::from);
    let completion_tokens = msg.usage.and_then(|u| u.completion_tokens).map(i64::from);
    let tokens_per_second = msg.usage.and_then(|u| u.tokens_per_second);

    tx.execute(
        "INSERT INTO messages (
            id, conversation_id, parent_id, role, content, reasoning, status,
            provider_id, model_id, error_code, error_message,
            prompt_tokens, completion_tokens, tokens_per_second,
            metadata_json, created_at, completed_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            msg.id.as_str(),
            msg.conversation_id.as_str(),
            msg.parent_id.as_ref().map(MessageId::as_str),
            msg.role.as_str(),
            msg.content,
            msg.reasoning,
            msg.status.as_str(),
            msg.provider_id.as_ref().map(ProviderId::as_str),
            msg.model_id.as_ref().map(ModelId::as_str),
            msg.error_code,
            msg.error_message,
            prompt_tokens,
            completion_tokens,
            tokens_per_second,
            metadata_json,
            msg.created_at,
            msg.completed_at,
        ],
    )
    .map_err(map_db_err)?;

    tx.execute(
        "INSERT INTO search_fts (conversation_id, message_id, title, content)
         VALUES (?1, ?2, '', ?3)",
        params![msg.conversation_id.as_str(), msg.id.as_str(), msg.content],
    )
    .map_err(map_db_err)?;

    tx.execute(
        "UPDATE conversations
         SET active_leaf_message_id = ?1,
             updated_at = CASE WHEN updated_at < ?2 THEN ?2 ELSE updated_at END
         WHERE id = ?3",
        params![
            msg.id.as_str(),
            msg.created_at,
            msg.conversation_id.as_str()
        ],
    )
    .map_err(map_db_err)?;

    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_list_active_branch(
    conn: &Connection,
    conversation_id: &ConversationId,
) -> Result<Vec<Message>, StorageError> {
    let active_leaf: Option<Option<String>> = conn
        .query_row(
            "SELECT active_leaf_message_id FROM conversations WHERE id = ?1",
            [conversation_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;

    let leaf_id = match active_leaf {
        None => {
            return Err(StorageError::NotFound(format!(
                "conversation '{}'",
                conversation_id
            )));
        }
        Some(None) => return Ok(Vec::new()),
        Some(Some(id)) => id,
    };

    query_branch_ending_at(conn, conversation_id, &leaf_id)
}

fn handle_list_branch_to_message(
    conn: &Connection,
    conversation_id: &ConversationId,
    message_id: &MessageId,
) -> Result<Vec<Message>, StorageError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT id FROM messages WHERE id = ?1 AND conversation_id = ?2",
            params![message_id.as_str(), conversation_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;

    if exists.is_none() {
        return Err(StorageError::NotFound(format!(
            "message '{message_id}' in conversation '{conversation_id}'"
        )));
    }

    query_branch_ending_at(conn, conversation_id, message_id.as_str())
}

fn query_branch_ending_at(
    conn: &Connection,
    conversation_id: &ConversationId,
    leaf_id: &str,
) -> Result<Vec<Message>, StorageError> {
    let mut stmt = conn
        .prepare(
            "WITH RECURSIVE branch(id, parent_id, depth) AS (
                SELECT id, parent_id, 0
                FROM messages
                WHERE id = ?1 AND conversation_id = ?2
                UNION ALL
                SELECT m.id, m.parent_id, b.depth + 1
                FROM messages m
                INNER JOIN branch b ON m.id = b.parent_id
                WHERE m.conversation_id = ?2 AND b.depth < 100000
            )
            SELECT m.id, m.conversation_id, m.parent_id, m.role, m.content, m.reasoning,
                   m.status, m.provider_id, m.model_id, m.error_code, m.error_message,
                   m.prompt_tokens, m.completion_tokens, m.tokens_per_second,
                   m.metadata_json, m.created_at, m.completed_at
            FROM messages m
            INNER JOIN branch b ON m.id = b.id
            ORDER BY b.depth DESC",
        )
        .map_err(map_db_err)?;

    let mut rows = stmt
        .query(params![leaf_id, conversation_id.as_str()])
        .map_err(map_db_err)?;

    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(map_db_err)? {
        out.push(read_message_row(row)?);
    }
    Ok(out)
}

fn read_message_row(row: &rusqlite::Row<'_>) -> Result<Message, StorageError> {
    let id: String = row.get(0).map_err(map_db_err)?;
    let conv_id: String = row.get(1).map_err(map_db_err)?;
    let parent_id: Option<String> = row.get(2).map_err(map_db_err)?;
    let role_str: String = row.get(3).map_err(map_db_err)?;
    let content: String = row.get(4).map_err(map_db_err)?;
    let reasoning: Option<String> = row.get(5).map_err(map_db_err)?;
    let status_str: String = row.get(6).map_err(map_db_err)?;
    let provider_id: Option<String> = row.get(7).map_err(map_db_err)?;
    let model_id: Option<String> = row.get(8).map_err(map_db_err)?;
    let error_code: Option<String> = row.get(9).map_err(map_db_err)?;
    let error_message: Option<String> = row.get(10).map_err(map_db_err)?;
    let prompt_tokens: Option<i64> = row.get(11).map_err(map_db_err)?;
    let completion_tokens: Option<i64> = row.get(12).map_err(map_db_err)?;
    let tokens_per_second: Option<f64> = row.get(13).map_err(map_db_err)?;
    let metadata_json: String = row.get(14).map_err(map_db_err)?;
    let created_at: i64 = row.get(15).map_err(map_db_err)?;
    let completed_at: Option<i64> = row.get(16).map_err(map_db_err)?;

    let role: MessageRole = role_str.parse()?;
    let status: MessageStatus = status_str.parse()?;
    let metadata: serde_json::Value = deserialize_json(&metadata_json)?;

    let usage = match (prompt_tokens, completion_tokens, tokens_per_second) {
        (None, None, None) => None,
        (p, c, tps) => Some(TokenUsage {
            prompt_tokens: p.map(i64_to_u32).transpose()?,
            completion_tokens: c.map(i64_to_u32).transpose()?,
            total_tokens: None,
            tokens_per_second: tps,
        }),
    };

    Ok(Message {
        id: MessageId::new(id),
        conversation_id: ConversationId::new(conv_id),
        parent_id: parent_id.map(MessageId::new),
        role,
        content,
        reasoning,
        status,
        provider_id: provider_id.map(ProviderId::new),
        model_id: model_id.map(ModelId::new),
        error_code,
        error_message,
        usage,
        metadata,
        created_at,
        completed_at,
    })
}

fn handle_delete_message_subtree(
    conn: &mut Connection,
    conversation_id: &ConversationId,
    message_id: &MessageId,
) -> Result<Option<MessageId>, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;

    let parent_id: Option<String> = tx
        .query_row(
            "SELECT parent_id FROM messages WHERE id = ?1 AND conversation_id = ?2",
            params![message_id.as_str(), conversation_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?
        .ok_or_else(|| {
            StorageError::NotFound(format!(
                "message '{}' in conversation '{}'",
                message_id, conversation_id
            ))
        })?;

    let current_active_leaf: Option<String> = tx
        .query_row(
            "SELECT active_leaf_message_id FROM conversations WHERE id = ?1",
            [conversation_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?
        .flatten();

    let subtree_ids: Vec<String> = {
        let mut stmt = tx
            .prepare(
                "WITH RECURSIVE subtree(id, depth) AS (
                    SELECT id, 0
                    FROM messages
                    WHERE id = ?1 AND conversation_id = ?2
                    UNION ALL
                    SELECT m.id, s.depth + 1
                    FROM messages m
                    INNER JOIN subtree s ON m.parent_id = s.id
                    WHERE m.conversation_id = ?2 AND s.depth < 100000
                )
                SELECT id FROM subtree",
            )
            .map_err(map_db_err)?;

        let rows = stmt
            .query_map(
                params![message_id.as_str(), conversation_id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .map_err(map_db_err)?;

        let mut ids = Vec::new();
        for id in rows {
            ids.push(id.map_err(map_db_err)?);
        }
        ids
    };

    {
        let mut fts_del = tx
            .prepare("DELETE FROM search_fts WHERE conversation_id = ?1 AND message_id = ?2")
            .map_err(map_db_err)?;
        for id in &subtree_ids {
            fts_del
                .execute(params![conversation_id.as_str(), id])
                .map_err(map_db_err)?;
        }
    }

    tx.execute(
        "DELETE FROM messages WHERE id = ?1 AND conversation_id = ?2",
        params![message_id.as_str(), conversation_id.as_str()],
    )
    .map_err(map_db_err)?;

    let new_active_leaf = select_surviving_active_leaf(
        &tx,
        conversation_id.as_str(),
        current_active_leaf.as_deref(),
        &subtree_ids,
        parent_id.as_deref(),
    )?;

    tx.execute(
        "UPDATE conversations SET active_leaf_message_id = ?1 WHERE id = ?2",
        params![new_active_leaf.as_deref(), conversation_id.as_str()],
    )
    .map_err(map_db_err)?;

    tx.commit().map_err(map_db_err)?;
    Ok(new_active_leaf.map(MessageId::new))
}

fn select_surviving_active_leaf(
    tx: &rusqlite::Transaction<'_>,
    conversation_id: &str,
    current_active_leaf: Option<&str>,
    deleted_ids: &[String],
    deleted_parent_id: Option<&str>,
) -> Result<Option<String>, StorageError> {
    if let Some(leaf) = current_active_leaf
        && !deleted_ids.iter().any(|id| id == leaf)
    {
        let still_exists: Option<String> = tx
            .query_row(
                "SELECT id FROM messages WHERE id = ?1 AND conversation_id = ?2",
                params![leaf, conversation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_db_err)?;
        if still_exists.is_some() {
            return Ok(still_exists);
        }
    }

    let surviving_sibling: Option<String> = match deleted_parent_id {
        Some(pid) => tx
            .query_row(
                "SELECT id FROM messages
                 WHERE conversation_id = ?1 AND parent_id = ?2
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT 1",
                params![conversation_id, pid],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_db_err)?,
        None => tx
            .query_row(
                "SELECT id FROM messages
                 WHERE conversation_id = ?1 AND parent_id IS NULL
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT 1",
                [conversation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_db_err)?,
    };

    if let Some(sibling_id) = surviving_sibling {
        let latest_descendant: Option<String> = tx
            .query_row(
                "WITH RECURSIVE desc_tree(id, depth, created_at, ord_rowid) AS (
                    SELECT id, 0, created_at, rowid
                    FROM messages
                    WHERE id = ?1 AND conversation_id = ?2
                    UNION ALL
                    SELECT m.id, d.depth + 1, m.created_at, m.rowid
                    FROM messages m
                    INNER JOIN desc_tree d ON m.parent_id = d.id
                    WHERE m.conversation_id = ?2 AND d.depth < 100000
                )
                SELECT id FROM desc_tree
                ORDER BY created_at DESC, depth DESC, ord_rowid DESC
                LIMIT 1",
                params![sibling_id, conversation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_db_err)?;

        return Ok(latest_descendant.or(Some(sibling_id)));
    }

    Ok(deleted_parent_id.map(str::to_owned))
}

fn handle_list_branch_siblings(
    conn: &Connection,
    conversation_id: &ConversationId,
    branch_keys: &[(MessageId, Option<MessageId>)],
) -> Result<BTreeMap<MessageId, MessageBranchInfo>, StorageError> {
    if branch_keys.is_empty() {
        return Ok(BTreeMap::new());
    }

    // Single batched query per conversation avoids N+1 roundtrips on 1,000+ message threads
    // and handles `parent_id IS NULL` roots uniformly without SQL NULL equality pitfalls.
    let mut stmt = conn
        .prepare(
            "SELECT id, parent_id
             FROM messages
             WHERE conversation_id = ?1
             ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(map_db_err)?;

    let mut by_parent: HashMap<Option<String>, Vec<MessageId>> = HashMap::new();
    let rows = stmt
        .query_map([conversation_id.as_str()], |row| {
            let id: String = row.get(0)?;
            let parent_id: Option<String> = row.get(1)?;
            Ok((id, parent_id))
        })
        .map_err(map_db_err)?;

    for row in rows {
        let (id, parent_id) = row.map_err(map_db_err)?;
        by_parent
            .entry(parent_id)
            .or_default()
            .push(MessageId::new(id));
    }

    let mut result = BTreeMap::new();
    for (msg_id, parent_id) in branch_keys {
        let key = parent_id.as_ref().map(|p| p.as_str().to_owned());
        if let Some(siblings) = by_parent.get(&key)
            && siblings.len() > 1
            && let Some(active_index) = siblings.iter().position(|id| id == msg_id)
        {
            result.insert(
                msg_id.clone(),
                MessageBranchInfo {
                    sibling_ids: siblings.clone(),
                    active_index,
                },
            );
        }
    }

    Ok(result)
}

fn handle_switch_active_branch(
    conn: &mut Connection,
    conversation_id: &ConversationId,
    target_message_id: &MessageId,
) -> Result<MessageId, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;

    let exists: Option<String> = tx
        .query_row(
            "SELECT id FROM messages WHERE id = ?1 AND conversation_id = ?2",
            params![target_message_id.as_str(), conversation_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;

    if exists.is_none() {
        return Err(StorageError::NotFound(format!(
            "message '{target_message_id}' not found in conversation '{conversation_id}'"
        )));
    }

    let latest_leaf: Option<String> = tx
        .query_row(
            "WITH RECURSIVE desc_tree(id, depth, created_at, ord_rowid) AS (
                SELECT id, 0, created_at, rowid
                FROM messages
                WHERE id = ?1 AND conversation_id = ?2
                UNION ALL
                SELECT m.id, d.depth + 1, m.created_at, m.rowid
                FROM messages m
                INNER JOIN desc_tree d ON m.parent_id = d.id
                WHERE m.conversation_id = ?2 AND d.depth < 100000
            )
            SELECT d.id
            FROM desc_tree d
            WHERE NOT EXISTS (
                SELECT 1
                FROM messages c
                WHERE c.conversation_id = ?2 AND c.parent_id = d.id
            )
            ORDER BY d.created_at DESC, d.depth DESC, d.ord_rowid DESC
            LIMIT 1",
            params![target_message_id.as_str(), conversation_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;

    let leaf_id = latest_leaf.unwrap_or_else(|| target_message_id.as_str().to_owned());

    tx.execute(
        "UPDATE conversations SET active_leaf_message_id = ?1 WHERE id = ?2",
        params![leaf_id, conversation_id.as_str()],
    )
    .map_err(map_db_err)?;

    tx.commit().map_err(map_db_err)?;
    Ok(MessageId::new(leaf_id))
}

fn handle_search_fts(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>, StorageError> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '"' || c.is_whitespace()) || limit == 0 {
        return Ok(Vec::new());
    }

    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    match execute_fts_match(conn, trimmed, limit_i64) {
        Ok(hits) => Ok(hits),
        Err(ref err) if is_fts5_query_error(err) => {
            let escaped = format!("\"{}\"", trimmed.replace('"', "\"\""));
            execute_fts_match(conn, &escaped, limit_i64)
        }
        Err(err) => Err(err),
    }
}

fn is_fts5_query_error(err: &StorageError) -> bool {
    let msg = err.to_string();
    msg.contains("fts5: syntax error") || msg.contains("no such column:")
}

fn execute_fts_match(
    conn: &Connection,
    fts_query: &str,
    limit: i64,
) -> Result<Vec<SearchHit>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT
                search_fts.conversation_id,
                search_fts.message_id,
                c.title,
                snippet(search_fts, -1, '', '', '...', 16)
             FROM search_fts
             INNER JOIN conversations c ON c.id = search_fts.conversation_id
             WHERE search_fts MATCH ?1
             ORDER BY bm25(search_fts)
             LIMIT ?2",
        )
        .map_err(map_db_err)?;

    let rows = stmt
        .query_map(params![fts_query, limit], |row| {
            let conv_id: String = row.get(0)?;
            let msg_id: Option<String> = row.get(1)?;
            let title: String = row.get(2)?;
            let snippet: String = row.get(3)?;
            Ok(SearchHit {
                conversation_id: ConversationId::new(conv_id),
                message_id: msg_id.map(MessageId::new),
                title,
                snippet,
            })
        })
        .map_err(map_db_err)?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(map_db_err)?);
    }
    Ok(out)
}

fn handle_list_providers(conn: &Connection) -> Result<Vec<ProviderConfig>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, kind, display_name, base_url, api_prefix, enabled, api_key_ref,
                    config_json, created_at, updated_at
             FROM providers
             ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(map_db_err)?;

    let mut rows = stmt.query([]).map_err(map_db_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(map_db_err)? {
        let id: String = row.get(0).map_err(map_db_err)?;
        let kind_str: String = row.get(1).map_err(map_db_err)?;
        let display_name: String = row.get(2).map_err(map_db_err)?;
        let base_url: String = row.get(3).map_err(map_db_err)?;
        let api_prefix: String = row.get(4).map_err(map_db_err)?;
        let enabled: i64 = row.get(5).map_err(map_db_err)?;
        let raw_key_ref: Option<String> = row.get(6).map_err(map_db_err)?;
        let config_json: String = row.get(7).map_err(map_db_err)?;
        let created_at: i64 = row.get(8).map_err(map_db_err)?;
        let updated_at: i64 = row.get(9).map_err(map_db_err)?;

        let kind: ProviderKind = kind_str.parse()?;
        let api_key_ref = raw_key_ref.as_deref().map(SecretRef::parse).transpose()?;
        let extra: ProviderExtraConfig = deserialize_json(&config_json)?;

        out.push(ProviderConfig {
            id: ProviderId::new(id),
            kind,
            display_name,
            base_url,
            api_prefix,
            enabled: enabled != 0,
            api_key_ref,
            allow_insecure_http: extra.allow_insecure_http,
            custom_headers: extra.custom_headers,
            custom_models: extra.custom_models,
            request_timeout_secs: extra.request_timeout_secs,
            created_at,
            updated_at,
        });
    }
    Ok(out)
}

fn handle_upsert_provider(
    conn: &mut Connection,
    provider: ProviderConfig,
) -> Result<(), StorageError> {
    let stored_key_ref = match provider.api_key_ref.as_ref() {
        Some(secret_ref) => {
            let formatted = secret_ref.to_storage_string();
            if let Some(ref raw) = formatted {
                SecretRef::parse(raw)?;
            }
            formatted
        }
        None => None,
    };

    let extra = ProviderExtraConfig {
        allow_insecure_http: provider.allow_insecure_http,
        custom_headers: provider.custom_headers,
        custom_models: provider.custom_models,
        request_timeout_secs: provider.request_timeout_secs,
    };
    let config_json = serialize_json(&extra)?;

    conn.execute(
        "INSERT INTO providers (
            id, kind, display_name, base_url, api_prefix, enabled, api_key_ref,
            config_json, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
        ON CONFLICT(id) DO UPDATE SET
            kind = excluded.kind,
            display_name = excluded.display_name,
            base_url = excluded.base_url,
            api_prefix = excluded.api_prefix,
            enabled = excluded.enabled,
            api_key_ref = excluded.api_key_ref,
            config_json = excluded.config_json,
            updated_at = excluded.updated_at",
        params![
            provider.id.as_str(),
            provider.kind.as_str(),
            provider.display_name,
            provider.base_url,
            provider.api_prefix,
            i64::from(provider.enabled),
            stored_key_ref,
            config_json,
            provider.created_at,
            provider.updated_at,
        ],
    )
    .map_err(map_db_err)?;

    Ok(())
}

fn handle_delete_provider(conn: &Connection, provider_id: &ProviderId) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM providers WHERE id = ?1",
        [provider_id.as_str()],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_model_settings(
    conn: &Connection,
    provider_id: &ProviderId,
    model_id: &ModelId,
) -> Result<Option<ModelUserSettings>, StorageError> {
    let row = conn
        .query_row(
            "SELECT sampling_params_json, capability_overrides_json, context_length_override, updated_at
             FROM model_user_settings
             WHERE provider_id = ?1 AND model_id = ?2",
            params![provider_id.as_str(), model_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()
        .map_err(map_db_err)?;

    match row {
        None => Ok(None),
        Some((sampling_json, overrides_json, ctx_override, updated_at)) => {
            let sampling_params: SamplingParams = deserialize_json(&sampling_json)?;
            let capability_overrides: ModelCapabilityOverrides = deserialize_json(&overrides_json)?;
            let context_length_override = ctx_override.map(i64_to_u32).transpose()?;

            Ok(Some(ModelUserSettings {
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                sampling_params,
                capability_overrides,
                context_length_override,
                updated_at,
            }))
        }
    }
}

fn handle_upsert_model_settings(
    conn: &Connection,
    settings: ModelUserSettings,
) -> Result<(), StorageError> {
    let sampling_json = serialize_json(&settings.sampling_params)?;
    let overrides_json = serialize_json(&settings.capability_overrides)?;
    let ctx_override = settings.context_length_override.map(i64::from);

    conn.execute(
        "INSERT INTO model_user_settings (
            provider_id, model_id, sampling_params_json, capability_overrides_json,
            context_length_override, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(provider_id, model_id) DO UPDATE SET
            sampling_params_json = excluded.sampling_params_json,
            capability_overrides_json = excluded.capability_overrides_json,
            context_length_override = excluded.context_length_override,
            updated_at = excluded.updated_at",
        params![
            settings.provider_id.as_str(),
            settings.model_id.as_str(),
            sampling_json,
            overrides_json,
            ctx_override,
            settings.updated_at,
        ],
    )
    .map_err(map_db_err)?;

    Ok(())
}

fn handle_delete_model_settings(
    conn: &Connection,
    provider_id: &ProviderId,
    model_id: &ModelId,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM model_user_settings WHERE provider_id = ?1 AND model_id = ?2",
        params![provider_id.as_str(), model_id.as_str()],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_all_messages(
    conn: &Connection,
    conversation_id: &ConversationId,
) -> Result<Vec<Message>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, conversation_id, parent_id, role, content, reasoning,
                    status, provider_id, model_id, error_code, error_message,
                    prompt_tokens, completion_tokens, tokens_per_second,
                    metadata_json, created_at, completed_at
             FROM messages
             WHERE conversation_id = ?1
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(map_db_err)?;

    let mut rows = stmt.query([conversation_id.as_str()]).map_err(map_db_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(map_db_err)? {
        out.push(read_message_row(row)?);
    }
    Ok(out)
}

fn read_assistant_row(row: &rusqlite::Row<'_>) -> Result<AssistantProfile, StorageError> {
    let id: String = row.get(0).map_err(map_db_err)?;
    let name: String = row.get(1).map_err(map_db_err)?;
    let description: String = row.get(2).map_err(map_db_err)?;
    let system_prompt: String = row.get(3).map_err(map_db_err)?;
    let default_provider_id: Option<String> = row.get(4).map_err(map_db_err)?;
    let default_model_id: Option<String> = row.get(5).map_err(map_db_err)?;
    let params_json: String = row.get(6).map_err(map_db_err)?;
    let created_at: i64 = row.get(7).map_err(map_db_err)?;
    let updated_at: i64 = row.get(8).map_err(map_db_err)?;
    let params: SamplingParams = deserialize_json(&params_json)?;

    Ok(AssistantProfile {
        id: AssistantId::new(id),
        name,
        description,
        system_prompt,
        default_provider_id: default_provider_id.map(ProviderId::new),
        default_model_id: default_model_id.map(ModelId::new),
        params,
        created_at,
        updated_at,
    })
}

fn handle_list_assistants(conn: &Connection) -> Result<Vec<AssistantProfile>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, description, system_prompt, default_provider_id,
                    default_model_id, params_json, created_at, updated_at
             FROM assistants
             ORDER BY name COLLATE NOCASE ASC, created_at ASC",
        )
        .map_err(map_db_err)?;

    let mut rows = stmt.query([]).map_err(map_db_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(map_db_err)? {
        out.push(read_assistant_row(row)?);
    }
    Ok(out)
}

fn handle_get_assistant(
    conn: &Connection,
    assistant_id: &AssistantId,
) -> Result<Option<AssistantProfile>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, description, system_prompt, default_provider_id,
                    default_model_id, params_json, created_at, updated_at
             FROM assistants
             WHERE id = ?1",
        )
        .map_err(map_db_err)?;

    let mut rows = stmt.query([assistant_id.as_str()]).map_err(map_db_err)?;
    match rows.next().map_err(map_db_err)? {
        Some(row) => Ok(Some(read_assistant_row(row)?)),
        None => Ok(None),
    }
}

fn upsert_assistant_on_conn(
    conn: &Connection,
    assistant: &AssistantProfile,
) -> Result<(), StorageError> {
    assistant.validate()?;
    let params_json = serialize_json(&assistant.params)?;
    conn.execute(
        "INSERT INTO assistants (
            id, name, description, system_prompt, default_provider_id,
            default_model_id, params_json, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            description = excluded.description,
            system_prompt = excluded.system_prompt,
            default_provider_id = excluded.default_provider_id,
            default_model_id = excluded.default_model_id,
            params_json = excluded.params_json,
            updated_at = excluded.updated_at",
        params![
            assistant.id.as_str(),
            assistant.name,
            assistant.description,
            assistant.system_prompt,
            assistant.default_provider_id.as_ref().map(|p| p.as_str()),
            assistant.default_model_id.as_ref().map(|m| m.as_str()),
            params_json,
            assistant.created_at,
            assistant.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_upsert_assistant(
    conn: &Connection,
    assistant: AssistantProfile,
) -> Result<(), StorageError> {
    upsert_assistant_on_conn(conn, &assistant)
}

fn handle_delete_assistant(
    conn: &mut Connection,
    assistant_id: &AssistantId,
) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    // Preserve conversation history when an assistant profile is removed.
    tx.execute(
        "UPDATE conversations SET assistant_id = NULL WHERE assistant_id = ?1",
        [assistant_id.as_str()],
    )
    .map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM assistants WHERE id = ?1",
        [assistant_id.as_str()],
    )
    .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_import_bundle(
    conn: &mut Connection,
    assistants: Vec<AssistantProfile>,
    conversations: Vec<(ConversationRecord, Vec<Message>)>,
) -> Result<ImportSummary, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    let mut summary = ImportSummary::default();

    for assistant in &assistants {
        upsert_assistant_on_conn(&tx, assistant)?;
        summary.assistants_imported += 1;
    }

    for (conv, messages) in &conversations {
        let params_json = serialize_json(&conv.params)?;
        tx.execute(
            "INSERT INTO conversations (
                id, title, provider_id, model_id, assistant_id, active_leaf_message_id,
                system_prompt, params_json, archived, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                conv.id.as_str(),
                conv.title,
                conv.provider_id.as_ref().map(|p| p.as_str()),
                conv.model_id.as_ref().map(|m| m.as_str()),
                conv.assistant_id.as_deref(),
                conv.active_leaf_message_id.as_ref().map(|m| m.as_str()),
                conv.system_prompt,
                params_json,
                i64::from(conv.archived),
                conv.created_at,
                conv.updated_at,
            ],
        )
        .map_err(map_db_err)?;

        tx.execute(
            "INSERT INTO search_fts (conversation_id, message_id, title, content)
             VALUES (?1, NULL, ?2, '')",
            params![conv.id.as_str(), conv.title],
        )
        .map_err(map_db_err)?;

        for msg in messages {
            let metadata_json = serialize_json(&msg.metadata)?;
            let (prompt_tokens, completion_tokens, tokens_per_second) = match &msg.usage {
                Some(u) => (
                    u.prompt_tokens.map(i64::from),
                    u.completion_tokens.map(i64::from),
                    u.tokens_per_second,
                ),
                None => (None, None, None),
            };
            tx.execute(
                "INSERT INTO messages (
                    id, conversation_id, parent_id, role, content, reasoning, status,
                    provider_id, model_id, error_code, error_message,
                    prompt_tokens, completion_tokens, tokens_per_second,
                    metadata_json, created_at, completed_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                params![
                    msg.id.as_str(),
                    msg.conversation_id.as_str(),
                    msg.parent_id.as_ref().map(|p| p.as_str()),
                    msg.role.as_str(),
                    msg.content,
                    msg.reasoning,
                    msg.status.as_str(),
                    msg.provider_id.as_ref().map(|p| p.as_str()),
                    msg.model_id.as_ref().map(|m| m.as_str()),
                    msg.error_code,
                    msg.error_message,
                    prompt_tokens,
                    completion_tokens,
                    tokens_per_second,
                    metadata_json,
                    msg.created_at,
                    msg.completed_at,
                ],
            )
            .map_err(map_db_err)?;

            if !msg.content.trim().is_empty() {
                tx.execute(
                    "INSERT INTO search_fts (conversation_id, message_id, title, content)
                     VALUES (?1, ?2, '', ?3)",
                    params![msg.conversation_id.as_str(), msg.id.as_str(), msg.content],
                )
                .map_err(map_db_err)?;
            }
            summary.messages_imported += 1;
        }
        summary.conversations_imported += 1;
    }

    tx.commit().map_err(map_db_err)?;
    Ok(summary)
}

fn handle_attach_images(
    conn: &mut Connection,
    attachments: &[ImageAttachment],
) -> Result<(), StorageError> {
    if attachments.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction().map_err(map_db_err)?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO attachments (
                    id, message_id, filename, mime_type, size_bytes, sha256, rel_path, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .map_err(map_db_err)?;
        for att in attachments {
            let size_i64 = i64::try_from(att.size_bytes).map_err(|_| {
                StorageError::InvalidConfig("attachment size_bytes overflows i64".to_owned())
            })?;
            stmt.execute(params![
                att.id.as_str(),
                att.message_id.as_str(),
                att.filename,
                att.mime_type,
                size_i64,
                att.sha256,
                att.rel_path,
                att.created_at,
            ])
            .map_err(map_db_err)?;
        }
    }
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_list_conversation_attachments(
    conn: &Connection,
    conversation_id: &ConversationId,
) -> Result<BTreeMap<MessageId, Vec<ImageAttachment>>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT a.id, a.message_id, a.filename, a.mime_type, a.size_bytes, a.sha256, a.rel_path, a.created_at
             FROM attachments a
             INNER JOIN messages m ON m.id = a.message_id
             WHERE m.conversation_id = ?1
             ORDER BY a.created_at ASC, a.rowid ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([conversation_id.as_str()], |row| {
            let size_raw: i64 = row.get(4)?;
            Ok(ImageAttachment {
                id: AttachmentId::new(row.get::<_, String>(0)?),
                message_id: MessageId::new(row.get::<_, String>(1)?),
                filename: row.get(2)?,
                mime_type: row.get(3)?,
                size_bytes: u64::try_from(size_raw).unwrap_or(0),
                sha256: row.get(5)?,
                rel_path: row.get(6)?,
                created_at: row.get(7)?,
            })
        })
        .map_err(map_db_err)?;

    let mut out: BTreeMap<MessageId, Vec<ImageAttachment>> = BTreeMap::new();
    for row in rows {
        let att = row.map_err(map_db_err)?;
        out.entry(att.message_id.clone()).or_default().push(att);
    }
    Ok(out)
}

fn handle_list_mcp_servers(conn: &Connection) -> Result<Vec<McpServerConfig>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, command, args_json, env_json, enabled, created_at, updated_at
             FROM mcp_servers
             ORDER BY name COLLATE NOCASE ASC, created_at ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })
        .map_err(map_db_err)?;

    let mut out = Vec::new();
    for row in rows {
        let (id, name, command, args_json, env_json, enabled, created_at, updated_at) =
            row.map_err(map_db_err)?;
        let args: Vec<String> = serde_json::from_str(&args_json)
            .map_err(|e| StorageError::Database(format!("invalid mcp_servers args_json: {e}")))?;
        let env: BTreeMap<String, String> = serde_json::from_str(&env_json)
            .map_err(|e| StorageError::Database(format!("invalid mcp_servers env_json: {e}")))?;
        out.push(McpServerConfig {
            id: McpServerId::new(id),
            name,
            command,
            args,
            env,
            enabled: enabled != 0,
            created_at,
            updated_at,
        });
    }
    Ok(out)
}

fn handle_upsert_mcp_server(
    conn: &Connection,
    server: McpServerConfig,
) -> Result<(), StorageError> {
    server.validate()?;
    let args_json = serialize_json(&server.args)?;
    let env_json = serialize_json(&server.env)?;
    conn.execute(
        "INSERT INTO mcp_servers (
            id, name, command, args_json, env_json, enabled, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            command = excluded.command,
            args_json = excluded.args_json,
            env_json = excluded.env_json,
            enabled = excluded.enabled,
            updated_at = excluded.updated_at",
        params![
            server.id.as_str(),
            server.name,
            server.command,
            args_json,
            env_json,
            i64::from(server.enabled),
            server.created_at,
            server.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_delete_mcp_server(
    conn: &Connection,
    server_id: &McpServerId,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM mcp_servers WHERE id = ?1",
        [server_id.as_str()],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_projects(
    conn: &Connection,
    include_archived: bool,
) -> Result<Vec<ProjectRecord>, StorageError> {
    let sql = if include_archived {
        "SELECT id, name, goal, instructions, root_dir, default_provider_id, default_model_id,
                archived, created_at, updated_at
         FROM projects
         ORDER BY archived ASC, updated_at DESC, name COLLATE NOCASE ASC"
    } else {
        "SELECT id, name, goal, instructions, root_dir, default_provider_id, default_model_id,
                archived, created_at, updated_at
         FROM projects
         WHERE archived = 0
         ORDER BY updated_at DESC, name COLLATE NOCASE ASC"
    };
    let mut stmt = conn.prepare(sql).map_err(map_db_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(ProjectRecord {
                id: ProjectId::new(row.get::<_, String>(0)?),
                name: row.get(1)?,
                goal: row.get(2)?,
                instructions: row.get(3)?,
                root_dir: row.get(4)?,
                default_provider_id: row.get::<_, Option<String>>(5)?.map(ProviderId::new),
                default_model_id: row.get::<_, Option<String>>(6)?.map(ModelId::new),
                archived: row.get::<_, i64>(7)? != 0,
                created_at: row.get(8)?,
                updated_at: row.get(9)?,
            })
        })
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(map_db_err)?);
    }
    Ok(out)
}

fn handle_get_project(
    conn: &Connection,
    project_id: &ProjectId,
) -> Result<Option<ProjectRecord>, StorageError> {
    conn.query_row(
        "SELECT id, name, goal, instructions, root_dir, default_provider_id, default_model_id,
                archived, created_at, updated_at
         FROM projects
         WHERE id = ?1",
        [project_id.as_str()],
        |row| {
            Ok(ProjectRecord {
                id: ProjectId::new(row.get::<_, String>(0)?),
                name: row.get(1)?,
                goal: row.get(2)?,
                instructions: row.get(3)?,
                root_dir: row.get(4)?,
                default_provider_id: row.get::<_, Option<String>>(5)?.map(ProviderId::new),
                default_model_id: row.get::<_, Option<String>>(6)?.map(ModelId::new),
                archived: row.get::<_, i64>(7)? != 0,
                created_at: row.get(8)?,
                updated_at: row.get(9)?,
            })
        },
    )
    .optional()
    .map_err(map_db_err)
}

fn handle_upsert_project(conn: &Connection, project: ProjectRecord) -> Result<(), StorageError> {
    project.validate()?;
    conn.execute(
        "INSERT INTO projects (
            id, name, goal, instructions, root_dir, default_provider_id, default_model_id,
            archived, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            goal = excluded.goal,
            instructions = excluded.instructions,
            root_dir = excluded.root_dir,
            default_provider_id = excluded.default_provider_id,
            default_model_id = excluded.default_model_id,
            archived = excluded.archived,
            updated_at = excluded.updated_at",
        params![
            project.id.as_str(),
            project.name,
            project.goal,
            project.instructions,
            project.root_dir,
            project.default_provider_id.as_ref().map(ProviderId::as_str),
            project.default_model_id.as_ref().map(ModelId::as_str),
            i64::from(project.archived),
            project.created_at,
            project.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_delete_project(
    conn: &mut Connection,
    project_id: &ProjectId,
) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM project_chunks_fts WHERE project_id = ?1",
        [project_id.as_str()],
    )
    .map_err(map_db_err)?;
    tx.execute("DELETE FROM projects WHERE id = ?1", [project_id.as_str()])
        .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_list_project_files(
    conn: &Connection,
    project_id: &ProjectId,
) -> Result<Vec<ProjectFileRecord>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, project_id, filename, mime_type, size_bytes, sha256, rel_path, created_at
             FROM project_files
             WHERE project_id = ?1
             ORDER BY created_at DESC, rowid DESC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([project_id.as_str()], |row| {
            let size_raw: i64 = row.get(4)?;
            Ok(ProjectFileRecord {
                id: ProjectFileId::new(row.get::<_, String>(0)?),
                project_id: ProjectId::new(row.get::<_, String>(1)?),
                filename: row.get(2)?,
                mime_type: row.get(3)?,
                size_bytes: u64::try_from(size_raw).unwrap_or(0),
                sha256: row.get(5)?,
                rel_path: row.get(6)?,
                created_at: row.get(7)?,
            })
        })
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(map_db_err)?);
    }
    Ok(out)
}

fn handle_add_project_file(
    conn: &mut Connection,
    file: ProjectFileRecord,
    chunks: &[String],
) -> Result<(), StorageError> {
    let size_i64 = i64::try_from(file.size_bytes).map_err(|_| {
        StorageError::InvalidConfig("project file size_bytes overflows i64".to_owned())
    })?;
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "INSERT INTO project_files (
            id, project_id, filename, mime_type, size_bytes, sha256, rel_path, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            file.id.as_str(),
            file.project_id.as_str(),
            file.filename,
            file.mime_type,
            size_i64,
            file.sha256,
            file.rel_path,
            file.created_at,
        ],
    )
    .map_err(map_db_err)?;

    for (idx, chunk) in chunks.iter().enumerate() {
        let idx_str = idx.to_string();
        tx.execute(
            "INSERT INTO project_chunks_fts (
                project_id, file_id, filename, chunk_index, sha256, content
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                file.project_id.as_str(),
                file.id.as_str(),
                file.filename,
                idx_str,
                file.sha256,
                chunk,
            ],
        )
        .map_err(map_db_err)?;
    }

    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_delete_project_file(
    conn: &mut Connection,
    project_id: &ProjectId,
    file_id: &ProjectFileId,
) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM project_chunks_fts WHERE project_id = ?1 AND file_id = ?2",
        params![project_id.as_str(), file_id.as_str()],
    )
    .map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM project_files WHERE project_id = ?1 AND id = ?2",
        params![project_id.as_str(), file_id.as_str()],
    )
    .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_search_project_chunks(
    conn: &Connection,
    project_id: &ProjectId,
    query: &str,
    limit: usize,
) -> Result<Vec<ProjectChunkHit>, StorageError> {
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| w.chars().count() >= 2)
        .take(12)
        .map(|w| format!("\"{}\"", w.replace('"', "")))
        .collect();
    if terms.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let fts_query = terms.join(" OR ");
    let limit_i64 = i64::try_from(limit).unwrap_or(16);

    let mut stmt = conn
        .prepare(
            "SELECT file_id, filename, chunk_index, sha256, content
             FROM project_chunks_fts
             WHERE project_id = ?1 AND project_chunks_fts MATCH ?2
             ORDER BY bm25(project_chunks_fts) ASC
             LIMIT ?3",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map(params![project_id.as_str(), fts_query, limit_i64], |row| {
            let idx_raw: String = row.get(2)?;
            Ok(ProjectChunkHit {
                file_id: ProjectFileId::new(row.get::<_, String>(0)?),
                filename: row.get(1)?,
                chunk_index: idx_raw.parse::<u32>().unwrap_or(0),
                sha256: row.get(3)?,
                content: row.get(4)?,
            })
        })
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(map_db_err)?);
    }
    Ok(out)
}

fn handle_list_jobs(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<BackgroundJobRecord>, StorageError> {
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(32);
    let mut stmt = conn
        .prepare(
            "SELECT id, project_id, conversation_id, kind, title, status, progress, summary,
                    error_message, checkpoint_json, created_at, updated_at, completed_at
             FROM background_jobs
             ORDER BY updated_at DESC, rowid DESC
             LIMIT ?1",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([limit_i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, f64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, i64>(11)?,
                row.get::<_, Option<i64>>(12)?,
            ))
        })
        .map_err(map_db_err)?;

    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            project_id,
            conversation_id,
            kind,
            title,
            status_raw,
            progress,
            summary,
            error_message,
            checkpoint_raw,
            created_at,
            updated_at,
            completed_at,
        ) = row.map_err(map_db_err)?;
        let status: BackgroundJobStatus = status_raw.parse()?;
        let checkpoint_json: serde_json::Value =
            serde_json::from_str(&checkpoint_raw).unwrap_or_else(|_| serde_json::json!({}));
        out.push(BackgroundJobRecord {
            id: BackgroundJobId::new(id),
            project_id: project_id.map(ProjectId::new),
            conversation_id: conversation_id.map(ConversationId::new),
            kind,
            title,
            status,
            progress: progress as f32,
            summary,
            error_message,
            checkpoint_json,
            created_at,
            updated_at,
            completed_at,
        });
    }
    Ok(out)
}

fn handle_upsert_job(conn: &Connection, job: BackgroundJobRecord) -> Result<(), StorageError> {
    let checkpoint_json = serialize_json(&job.checkpoint_json)?;
    conn.execute(
        "INSERT INTO background_jobs (
            id, project_id, conversation_id, kind, title, status, progress, summary,
            error_message, checkpoint_json, created_at, updated_at, completed_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(id) DO UPDATE SET
            status = excluded.status,
            progress = excluded.progress,
            summary = excluded.summary,
            error_message = excluded.error_message,
            checkpoint_json = excluded.checkpoint_json,
            updated_at = excluded.updated_at,
            completed_at = excluded.completed_at",
        params![
            job.id.as_str(),
            job.project_id.as_ref().map(ProjectId::as_str),
            job.conversation_id.as_ref().map(ConversationId::as_str),
            job.kind,
            job.title,
            job.status.as_str(),
            f64::from(job.progress.clamp(0.0, 1.0)),
            job.summary,
            job.error_message,
            checkpoint_json,
            job.created_at,
            job.updated_at,
            job.completed_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_skill_enabled_overrides(
    conn: &Connection,
) -> Result<HashMap<SkillId, bool>, StorageError> {
    let mut stmt = conn
        .prepare("SELECT skill_id, enabled FROM skill_states")
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0))
        })
        .map_err(map_db_err)?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, enabled) = row.map_err(map_db_err)?;
        out.insert(SkillId::new(id), enabled);
    }
    Ok(out)
}

fn handle_set_skill_enabled(
    conn: &Connection,
    skill_id: &SkillId,
    enabled: bool,
) -> Result<(), StorageError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let updated_at = i64::try_from(now).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO skill_states (skill_id, enabled, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(skill_id) DO UPDATE SET
            enabled = excluded.enabled,
            updated_at = excluded.updated_at",
        params![skill_id.as_str(), i64::from(enabled), updated_at],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_prompt_templates(
    conn: &Connection,
) -> Result<Vec<PromptTemplateRecord>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, description, category, body, variables_json, skill_slug,
                    assistant_id, created_at, updated_at
             FROM prompt_templates
             ORDER BY category ASC, name ASC, updated_at DESC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
            ))
        })
        .map_err(map_db_err)?;

    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            name,
            description,
            category,
            body,
            vars_json,
            skill_slug,
            assistant_id,
            created_at,
            updated_at,
        ) = row.map_err(map_db_err)?;
        let variables: Vec<String> = serde_json::from_str(&vars_json).unwrap_or_default();
        out.push(PromptTemplateRecord {
            id: PromptTemplateId::new(id),
            name,
            description,
            category,
            body,
            variables,
            skill_slug,
            assistant_id: assistant_id.map(AssistantId::new),
            created_at,
            updated_at,
        });
    }
    Ok(out)
}

fn handle_upsert_prompt_template(
    conn: &Connection,
    template: PromptTemplateRecord,
) -> Result<(), StorageError> {
    template
        .validate()
        .map_err(|err| StorageError::Database(err.to_string()))?;
    let vars_json = serialize_json(&template.variables)?;
    conn.execute(
        "INSERT INTO prompt_templates (
            id, name, description, category, body, variables_json, skill_slug,
            assistant_id, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            description = excluded.description,
            category = excluded.category,
            body = excluded.body,
            variables_json = excluded.variables_json,
            skill_slug = excluded.skill_slug,
            assistant_id = excluded.assistant_id,
            updated_at = excluded.updated_at",
        params![
            template.id.as_str(),
            template.name,
            template.description,
            template.category,
            template.body,
            vars_json,
            template.skill_slug,
            template.assistant_id.as_ref().map(AssistantId::as_str),
            template.created_at,
            template.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_delete_prompt_template(
    conn: &Connection,
    template_id: &PromptTemplateId,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM prompt_templates WHERE id = ?1",
        [template_id.as_str()],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_goal_for_conversation(
    conn: &Connection,
    conversation_id: &ConversationId,
) -> Result<Option<GoalContract>, StorageError> {
    let json_row: Option<String> = conn
        .query_row(
            "SELECT contract_json FROM goal_contracts WHERE conversation_id = ?1",
            [conversation_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;
    match json_row {
        Some(raw) => deserialize_json(&raw).map(Some),
        None => Ok(None),
    }
}

fn handle_list_goal_contracts(
    conn: &Connection,
    project_id: Option<&ProjectId>,
) -> Result<Vec<GoalContract>, StorageError> {
    let mut out = Vec::new();
    match project_id {
        Some(pid) => {
            let mut stmt = conn
                .prepare(
                    "SELECT contract_json FROM goal_contracts
                     WHERE project_id = ?1
                     ORDER BY updated_at DESC, created_at DESC",
                )
                .map_err(map_db_err)?;
            let rows = stmt
                .query_map([pid.as_str()], |row| row.get::<_, String>(0))
                .map_err(map_db_err)?;
            for row in rows {
                let raw = row.map_err(map_db_err)?;
                out.push(deserialize_json(&raw)?);
            }
        }
        None => {
            let mut stmt = conn
                .prepare(
                    "SELECT contract_json FROM goal_contracts
                     ORDER BY updated_at DESC, created_at DESC",
                )
                .map_err(map_db_err)?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(map_db_err)?;
            for row in rows {
                let raw = row.map_err(map_db_err)?;
                out.push(deserialize_json(&raw)?);
            }
        }
    }
    Ok(out)
}

fn handle_upsert_goal_contract(
    conn: &Connection,
    contract: GoalContract,
) -> Result<(), StorageError> {
    let contract_json = serialize_json(&contract)?;
    // If another contract row already exists for this conversation_id with a different id,
    // replace it atomically so each conversation has at most one active anchored contract.
    if let Some(ref cid) = contract.conversation_id {
        conn.execute(
            "DELETE FROM goal_contracts WHERE conversation_id = ?1 AND id != ?2",
            params![cid.as_str(), contract.id.as_str()],
        )
        .map_err(map_db_err)?;
    }
    conn.execute(
        "INSERT INTO goal_contracts (
            id, conversation_id, project_id, objective, state_kind, plan_mode,
            contract_json, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(id) DO UPDATE SET
            conversation_id = excluded.conversation_id,
            project_id = excluded.project_id,
            objective = excluded.objective,
            state_kind = excluded.state_kind,
            plan_mode = excluded.plan_mode,
            contract_json = excluded.contract_json,
            updated_at = excluded.updated_at",
        params![
            contract.id.as_str(),
            contract
                .conversation_id
                .as_ref()
                .map(ConversationId::as_str),
            contract.project_id.as_ref().map(ProjectId::as_str),
            contract.objective,
            contract.state.label(),
            i64::from(contract.plan_mode),
            contract_json,
            contract.created_at,
            contract.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_delete_goal_contract(
    conn: &Connection,
    goal_id: &GoalContractId,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM goal_contracts WHERE id = ?1",
        [goal_id.as_str()],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_append_agent_event(conn: &Connection, event: AgentEvent) -> Result<(), StorageError> {
    // Defense-in-depth: never persist high-frequency TextDelta chunks row-by-row and always
    // sanitize payloads before writing to SQLite.
    if event.event_type == AgentEventType::TextDelta {
        return Ok(());
    }
    let sanitized_payload = event.payload.sanitized();
    let payload_json = serialize_json(&sanitized_payload)?;
    let seq_i64 = i64::try_from(event.sequence).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT OR IGNORE INTO agent_activity_events (
            event_id, task_id, session_id, sequence, timestamp, event_type, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            event.event_id.as_str(),
            event.task_id.as_str(),
            event.session_id.as_ref().map(ConversationId::as_str),
            seq_i64,
            event.timestamp,
            event.event_type.as_str(),
            payload_json,
        ],
    )
    .map_err(map_db_err)?;

    if event.event_type.is_terminal()
        && let Some(ref sid) = event.session_id
    {
        let _ = handle_prune_session_agent_events(conn, sid, MAX_PERSISTED_EVENTS_PER_SESSION);
    }
    Ok(())
}

fn decode_agent_event_row(row: &rusqlite::Row<'_>) -> Result<AgentEvent, rusqlite::Error> {
    let event_id: String = row.get(0)?;
    let task_id: String = row.get(1)?;
    let session_id: Option<String> = row.get(2)?;
    let sequence_i64: i64 = row.get(3)?;
    let timestamp: i64 = row.get(4)?;
    let payload_json: String = row.get(5)?;
    let payload: AgentEventPayload = serde_json::from_str(&payload_json).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let event_type = payload.event_type();
    Ok(AgentEvent {
        event_id: AgentEventId::new(event_id),
        task_id: AgentTaskId::new(task_id),
        session_id: session_id.map(ConversationId::new),
        sequence: u64::try_from(sequence_i64).unwrap_or(0),
        timestamp,
        event_type,
        payload,
    })
}

fn handle_list_session_agent_events(
    conn: &Connection,
    session_id: &ConversationId,
    limit: usize,
) -> Result<Vec<AgentEvent>, StorageError> {
    let cap = i64::try_from(limit.max(1)).unwrap_or(500);
    let mut stmt = conn
        .prepare(
            "SELECT event_id, task_id, session_id, sequence, timestamp, payload_json
             FROM (
                 SELECT event_id, task_id, session_id, sequence, timestamp, payload_json
                 FROM agent_activity_events
                 WHERE session_id = ?1
                 ORDER BY timestamp DESC, sequence DESC
                 LIMIT ?2
             )
             ORDER BY timestamp ASC, sequence ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map(params![session_id.as_str(), cap], decode_agent_event_row)
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}

fn handle_list_task_agent_events(
    conn: &Connection,
    task_id: &AgentTaskId,
) -> Result<Vec<AgentEvent>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT event_id, task_id, session_id, sequence, timestamp, payload_json
             FROM agent_activity_events
             WHERE task_id = ?1
             ORDER BY sequence ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([task_id.as_str()], decode_agent_event_row)
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}

fn handle_prune_session_agent_events(
    conn: &Connection,
    session_id: &ConversationId,
    max_events: usize,
) -> Result<usize, StorageError> {
    let keep = i64::try_from(max_events.max(1)).unwrap_or(500);
    let deleted = conn
        .execute(
            "DELETE FROM agent_activity_events
             WHERE session_id = ?1
               AND event_id NOT IN (
                   SELECT event_id
                   FROM agent_activity_events
                   WHERE session_id = ?1
                   ORDER BY timestamp DESC, sequence DESC
                   LIMIT ?2
               )",
            params![session_id.as_str(), keep],
        )
        .map_err(map_db_err)?;
    Ok(deleted)
}

fn handle_upsert_resource(conn: &Connection, resource: Resource) -> Result<(), StorageError> {
    let resource_json = serialize_json(&resource)?;
    let size_i64 = resource.size_bytes.and_then(|s| i64::try_from(s).ok());
    conn.execute(
        "INSERT INTO resources (
            id, project_id, session_id, name, rel_path, storage_key, mime_type, size_bytes,
            resource_type, origin, lifecycle, staged_edit_id, task_id, version,
            resource_json, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            session_id = excluded.session_id,
            name = excluded.name,
            rel_path = excluded.rel_path,
            storage_key = excluded.storage_key,
            mime_type = excluded.mime_type,
            size_bytes = excluded.size_bytes,
            resource_type = excluded.resource_type,
            origin = excluded.origin,
            lifecycle = excluded.lifecycle,
            staged_edit_id = excluded.staged_edit_id,
            task_id = excluded.task_id,
            version = excluded.version,
            resource_json = excluded.resource_json,
            updated_at = excluded.updated_at",
        params![
            resource.id.as_str(),
            resource.project_id.as_ref().map(ProjectId::as_str),
            resource.session_id.as_ref().map(ConversationId::as_str),
            resource.name,
            resource.rel_path.as_deref(),
            resource.storage_key.as_deref(),
            resource.mime_type.as_deref(),
            size_i64,
            resource.resource_type.label(),
            resource.origin.label(),
            resource.lifecycle.label(),
            resource.staged_edit_id.as_ref().map(|id| id.as_str()),
            resource
                .task_id
                .as_ref()
                .map(kestrel_core::activity::AgentTaskId::as_str),
            i64::from(resource.version),
            resource_json,
            resource.created_at,
            resource.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_resource(
    conn: &Connection,
    resource_id: &ResourceId,
) -> Result<Option<Resource>, StorageError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT resource_json FROM resources WHERE id = ?1",
            [resource_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;
    match raw {
        Some(json) => deserialize_json(&json).map(Some),
        None => Ok(None),
    }
}

fn handle_list_session_resources(
    conn: &Connection,
    session_id: &ConversationId,
) -> Result<Vec<Resource>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT resource_json FROM resources
             WHERE session_id = ?1
             ORDER BY updated_at DESC, created_at DESC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([session_id.as_str()], |row| row.get::<_, String>(0))
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for row in rows {
        let raw = row.map_err(map_db_err)?;
        out.push(deserialize_json(&raw)?);
    }
    Ok(out)
}

fn handle_list_project_resources(
    conn: &Connection,
    project_id: &ProjectId,
) -> Result<Vec<Resource>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT resource_json FROM resources
             WHERE project_id = ?1
             ORDER BY updated_at DESC, created_at DESC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([project_id.as_str()], |row| row.get::<_, String>(0))
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for row in rows {
        let raw = row.map_err(map_db_err)?;
        out.push(deserialize_json(&raw)?);
    }
    Ok(out)
}

fn handle_link_message_resources(
    conn: &mut Connection,
    links: Vec<MessageResourceLink>,
) -> Result<(), StorageError> {
    if links.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction().map_err(map_db_err)?;
    for link in links {
        let pres = serialize_json(&link.presentation)?;
        let idx_i64 = i64::try_from(link.block_index).unwrap_or(0);
        tx.execute(
            "INSERT OR REPLACE INTO message_resources (
                message_id, resource_id, presentation, block_index
             ) VALUES (?1, ?2, ?3, ?4)",
            params![
                link.message_id.as_str(),
                link.resource_id.as_str(),
                pres,
                idx_i64,
            ],
        )
        .map_err(map_db_err)?;
    }
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_list_message_resources(
    conn: &Connection,
    message_id: &MessageId,
) -> Result<Vec<MessageResourceLink>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT message_id, resource_id, presentation, block_index
             FROM message_resources
             WHERE message_id = ?1
             ORDER BY block_index ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([message_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for row in rows {
        let (mid, rid, pres_raw, idx_i64) = row.map_err(map_db_err)?;
        let presentation: FilePresentation =
            serde_json::from_str(&pres_raw).unwrap_or(FilePresentation::InlineChip);
        out.push(MessageResourceLink {
            message_id: MessageId::new(mid),
            resource_id: ResourceId::new(rid),
            presentation,
            block_index: usize::try_from(idx_i64).unwrap_or(0),
        });
    }
    Ok(out)
}

fn handle_upsert_plan(conn: &mut Connection, plan: ExecutionPlan) -> Result<(), StorageError> {
    let plan_json = serialize_json(&plan)?;
    let latest_rev_entry = plan.revisions.last();
    let rev_summary = latest_rev_entry
        .map(|r| r.summary.as_str())
        .unwrap_or("Updated plan");
    let material_change = latest_rev_entry.is_some_and(|r| r.material_change);

    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "INSERT INTO execution_plans (
            id, project_id, session_id, goal_contract_id, revision, approved_revision,
            state, plan_json, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            session_id = excluded.session_id,
            goal_contract_id = excluded.goal_contract_id,
            revision = excluded.revision,
            approved_revision = excluded.approved_revision,
            state = excluded.state,
            plan_json = excluded.plan_json,
            updated_at = excluded.updated_at",
        params![
            plan.id.as_str(),
            plan.project_id.as_ref().map(ProjectId::as_str),
            plan.session_id.as_ref().map(ConversationId::as_str),
            plan.goal_contract_id.as_ref().map(GoalContractId::as_str),
            i64::from(plan.revision),
            plan.approved_revision.map(i64::from),
            plan.state.as_db_str(),
            plan_json,
            plan.created_at,
            plan.updated_at,
        ],
    )
    .map_err(map_db_err)?;

    tx.execute(
        "INSERT OR REPLACE INTO plan_revisions (
            plan_id, revision, summary, material_change, snapshot_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            plan.id.as_str(),
            i64::from(plan.revision),
            rev_summary,
            i64::from(material_change),
            plan_json,
            plan.updated_at,
        ],
    )
    .map_err(map_db_err)?;

    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_get_plan(
    conn: &Connection,
    plan_id: &PlanId,
) -> Result<Option<ExecutionPlan>, StorageError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT plan_json FROM execution_plans WHERE id = ?1",
            [plan_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;
    match raw {
        Some(json) => deserialize_json(&json).map(Some),
        None => Ok(None),
    }
}

fn handle_get_active_plan_for_session(
    conn: &Connection,
    session_id: &ConversationId,
) -> Result<Option<ExecutionPlan>, StorageError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT plan_json FROM execution_plans
             WHERE session_id = ?1
             ORDER BY updated_at DESC, created_at DESC
             LIMIT 1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;
    match raw {
        Some(json) => deserialize_json(&json).map(Some),
        None => Ok(None),
    }
}

fn handle_list_plan_revisions(
    conn: &Connection,
    plan_id: &PlanId,
) -> Result<Vec<ExecutionPlan>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT snapshot_json FROM plan_revisions
             WHERE plan_id = ?1
             ORDER BY revision ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([plan_id.as_str()], |row| row.get::<_, String>(0))
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for row in rows {
        let raw = row.map_err(map_db_err)?;
        out.push(deserialize_json(&raw)?);
    }
    Ok(out)
}

fn handle_upsert_vector(conn: &Connection, entry: VectorEntry) -> Result<(), StorageError> {
    let dims = i64::try_from(entry.embedding.len())
        .map_err(|_| StorageError::Database("embedding dimensions overflow i64".to_owned()))?;
    let blob = pack_f32_le(&entry.embedding);
    conn.execute(
        "INSERT INTO vector_entries (
            id, scope_key, content_sha256, model_id, dims, embedding, metadata_json, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
            scope_key = excluded.scope_key,
            content_sha256 = excluded.content_sha256,
            model_id = excluded.model_id,
            dims = excluded.dims,
            embedding = excluded.embedding,
            metadata_json = excluded.metadata_json,
            updated_at = excluded.updated_at",
        params![
            entry.id,
            entry.scope_key,
            entry.content_sha256,
            entry.model_id,
            dims,
            blob,
            entry.metadata_json,
            entry.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_delete_vectors_for_scope(
    conn: &Connection,
    scope_key: &str,
) -> Result<usize, StorageError> {
    let deleted = conn
        .execute(
            "DELETE FROM vector_entries WHERE scope_key = ?1",
            [scope_key],
        )
        .map_err(map_db_err)?;
    Ok(deleted)
}

fn handle_list_scope_vectors(
    conn: &Connection,
    scope_key: &str,
    model_id: &str,
) -> Result<Vec<VectorEntry>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, scope_key, content_sha256, model_id, embedding, metadata_json, updated_at
             FROM vector_entries
             WHERE scope_key = ?1 AND model_id = ?2
             ORDER BY id ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map(params![scope_key, model_id], |row| {
            let blob: Vec<u8> = row.get(4)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                blob,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })
        .map_err(map_db_err)?;

    let mut out = Vec::new();
    for row in rows {
        let (id, scope_key, content_sha256, model_id, blob, metadata_json, updated_at) =
            row.map_err(map_db_err)?;
        let embedding = unpack_f32_le(&blob).ok_or_else(|| {
            StorageError::Database(format!("corrupt vector blob length for entry '{id}'"))
        })?;
        out.push(VectorEntry {
            id,
            scope_key,
            content_sha256,
            model_id,
            embedding,
            metadata_json,
            updated_at,
        });
    }
    Ok(out)
}

fn handle_search_similar_vectors(
    conn: &Connection,
    scope_key: &str,
    model_id: &str,
    query_embedding: &[f32],
    top_k: usize,
) -> Result<Vec<VectorSearchHit>, StorageError> {
    if query_embedding.is_empty() || top_k == 0 {
        return Ok(Vec::new());
    }
    let query_dims = i64::try_from(query_embedding.len()).unwrap_or(0);
    let mut stmt = conn
        .prepare(
            "SELECT id, embedding, metadata_json
             FROM vector_entries
             WHERE scope_key = ?1 AND model_id = ?2 AND dims = ?3",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map(params![scope_key, model_id, query_dims], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(map_db_err)?;

    let mut scored = Vec::new();
    for row in rows {
        let (id, blob, metadata_json) = row.map_err(map_db_err)?;
        let Some(embedding) = unpack_f32_le(&blob) else {
            continue;
        };
        let score = cosine_similarity(query_embedding, &embedding);
        if score.is_finite() {
            scored.push(VectorSearchHit {
                id,
                score,
                metadata_json,
            });
        }
    }

    scored.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    scored.truncate(top_k);
    Ok(scored)
}

fn handle_get_cached_embedding(
    conn: &Connection,
    content_sha256: &str,
    model_id: &str,
) -> Result<Option<Vec<f32>>, StorageError> {
    let raw: Option<Vec<u8>> = conn
        .query_row(
            "SELECT embedding FROM embedding_cache
             WHERE content_sha256 = ?1 AND model_id = ?2",
            params![content_sha256, model_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;
    match raw {
        Some(blob) => unpack_f32_le(&blob)
            .map(Some)
            .ok_or_else(|| StorageError::Database("corrupt cached embedding blob".to_owned())),
        None => Ok(None),
    }
}

fn handle_put_cached_embedding(
    conn: &Connection,
    content_sha256: &str,
    model_id: &str,
    embedding: &[f32],
) -> Result<(), StorageError> {
    let dims = i64::try_from(embedding.len())
        .map_err(|_| StorageError::Database("embedding dimensions overflow i64".to_owned()))?;
    let blob = pack_f32_le(embedding);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let created_at = i64::try_from(now_secs).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO embedding_cache (content_sha256, model_id, dims, embedding, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(content_sha256, model_id) DO UPDATE SET
            dims = excluded.dims,
            embedding = excluded.embedding,
            created_at = excluded.created_at",
        params![content_sha256, model_id, dims, blob, created_at],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_indexed_sha256(
    conn: &Connection,
    doc_id: &str,
    model_id: &str,
) -> Result<Option<String>, StorageError> {
    conn.query_row(
        "SELECT content_sha256 FROM vector_entries WHERE id = ?1 AND model_id = ?2",
        params![doc_id, model_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(map_db_err)
}

fn handle_upsert_working_memory(
    conn: &Connection,
    memory: StructuredWorkingMemory,
) -> Result<(), StorageError> {
    let state_json = serialize_json(&memory)?;
    conn.execute(
        "INSERT INTO working_memory_states (
            conversation_id, project_id, revision, state_json, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(conversation_id) DO UPDATE SET
            project_id = excluded.project_id,
            revision = excluded.revision,
            state_json = excluded.state_json,
            updated_at = excluded.updated_at",
        params![
            memory.conversation_id.as_str(),
            memory.project_id.as_ref().map(ProjectId::as_str),
            i64::from(memory.revision),
            state_json,
            memory.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_working_memory(
    conn: &Connection,
    conversation_id: &ConversationId,
) -> Result<Option<StructuredWorkingMemory>, StorageError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT state_json FROM working_memory_states WHERE conversation_id = ?1",
            [conversation_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_err)?;
    match raw {
        Some(json) => deserialize_json(&json).map(Some),
        None => Ok(None),
    }
}

fn handle_record_skill_outcome(
    conn: &Connection,
    skill_slug: &str,
    succeeded: bool,
    token_overhead: u32,
) -> Result<(), StorageError> {
    let slug = skill_slug.trim().to_ascii_lowercase();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let updated_at = i64::try_from(now_secs).unwrap_or(i64::MAX);
    let succ_inc: i64 = if succeeded { 1 } else { 0 };
    conn.execute(
        "INSERT INTO skill_execution_stats (
            skill_slug, samples, successes, total_token_overhead, updated_at
         ) VALUES (?1, 1, ?2, ?3, ?4)
         ON CONFLICT(skill_slug) DO UPDATE SET
            samples = skill_execution_stats.samples + 1,
            successes = skill_execution_stats.successes + excluded.successes,
            total_token_overhead = skill_execution_stats.total_token_overhead + excluded.total_token_overhead,
            updated_at = excluded.updated_at",
        params![slug, succ_inc, i64::from(token_overhead), updated_at],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_skill_stats(
    conn: &Connection,
) -> Result<HashMap<String, SkillHistoricalStats>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT skill_slug, samples, successes, total_token_overhead
             FROM skill_execution_stats",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(map_db_err)?;
    let mut out = HashMap::new();
    for row in rows {
        let (slug, samples_i, successes_i, total_tok_i) = row.map_err(map_db_err)?;
        let samples = u32::try_from(samples_i.max(0)).unwrap_or(u32::MAX);
        let successes = u32::try_from(successes_i.max(0)).unwrap_or(0);
        let total_tok = u64::try_from(total_tok_i.max(0)).unwrap_or(0);
        let success_rate = if samples > 0 {
            (successes as f32 / samples as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let avg_token_overhead = if samples > 0 {
            u32::try_from(total_tok / u64::from(samples)).unwrap_or(u32::MAX)
        } else {
            0
        };
        out.insert(
            slug,
            SkillHistoricalStats {
                samples,
                success_rate,
                avg_token_overhead,
            },
        );
    }
    Ok(out)
}

fn handle_upsert_execution_pattern(
    conn: &Connection,
    pattern: ExecutionPatternRecord,
) -> Result<(), StorageError> {
    let pattern_json = serialize_json(&pattern)?;
    conn.execute(
        "INSERT INTO execution_patterns (
            id, project_id, task_type, pattern_json, verified, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET
            pattern_json = excluded.pattern_json,
            verified = excluded.verified",
        params![
            pattern.id,
            pattern.project_id.as_ref().map(ProjectId::as_str),
            pattern.task_type.as_str(),
            pattern_json,
            i64::from(pattern.verified),
            pattern.created_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_execution_patterns(
    conn: &Connection,
    project_id: Option<&ProjectId>,
    limit: usize,
) -> Result<Vec<ExecutionPatternRecord>, StorageError> {
    let lim = i64::try_from(limit.max(1)).unwrap_or(32);
    let mut out = Vec::new();
    match project_id {
        Some(pid) => {
            let mut stmt = conn
                .prepare(
                    "SELECT pattern_json FROM execution_patterns
                     WHERE project_id = ?1 OR project_id IS NULL
                     ORDER BY verified DESC, created_at DESC
                     LIMIT ?2",
                )
                .map_err(map_db_err)?;
            let rows = stmt
                .query_map(params![pid.as_str(), lim], |row| row.get::<_, String>(0))
                .map_err(map_db_err)?;
            for row in rows {
                let raw = row.map_err(map_db_err)?;
                out.push(deserialize_json(&raw)?);
            }
        }
        None => {
            let mut stmt = conn
                .prepare(
                    "SELECT pattern_json FROM execution_patterns
                     WHERE project_id IS NULL
                     ORDER BY verified DESC, created_at DESC
                     LIMIT ?1",
                )
                .map_err(map_db_err)?;
            let rows = stmt
                .query_map([lim], |row| row.get::<_, String>(0))
                .map_err(map_db_err)?;
            for row in rows {
                let raw = row.map_err(map_db_err)?;
                out.push(deserialize_json(&raw)?);
            }
        }
    }
    Ok(out)
}

fn handle_upsert_failure_pattern(
    conn: &Connection,
    pattern: FailurePatternRecord,
) -> Result<(), StorageError> {
    let pattern_json = serialize_json(&pattern)?;
    conn.execute(
        "INSERT INTO failure_patterns (
            id, project_id, category, signature, pattern_json, verified, expires_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
            pattern_json = excluded.pattern_json,
            verified = excluded.verified,
            expires_at = excluded.expires_at,
            updated_at = excluded.updated_at",
        params![
            pattern.id,
            pattern.project_id.as_ref().map(ProjectId::as_str),
            pattern.category.as_str(),
            pattern.signature,
            pattern_json,
            i64::from(pattern.verified),
            pattern.expires_at,
            pattern.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_failure_patterns(
    conn: &Connection,
    project_id: Option<&ProjectId>,
    now_secs: i64,
    limit: usize,
) -> Result<Vec<FailurePatternRecord>, StorageError> {
    let lim = i64::try_from(limit.max(1)).unwrap_or(32);
    let mut out = Vec::new();
    match project_id {
        Some(pid) => {
            let mut stmt = conn
                .prepare(
                    "SELECT pattern_json FROM failure_patterns
                     WHERE (project_id = ?1 OR project_id IS NULL) AND expires_at > ?2
                     ORDER BY verified DESC, updated_at DESC
                     LIMIT ?3",
                )
                .map_err(map_db_err)?;
            let rows = stmt
                .query_map(params![pid.as_str(), now_secs, lim], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(map_db_err)?;
            for row in rows {
                let raw = row.map_err(map_db_err)?;
                out.push(deserialize_json(&raw)?);
            }
        }
        None => {
            let mut stmt = conn
                .prepare(
                    "SELECT pattern_json FROM failure_patterns
                     WHERE project_id IS NULL AND expires_at > ?1
                     ORDER BY verified DESC, updated_at DESC
                     LIMIT ?2",
                )
                .map_err(map_db_err)?;
            let rows = stmt
                .query_map(params![now_secs, lim], |row| row.get::<_, String>(0))
                .map_err(map_db_err)?;
            for row in rows {
                let raw = row.map_err(map_db_err)?;
                out.push(deserialize_json(&raw)?);
            }
        }
    }
    Ok(out)
}

fn artifact_version_from_row(
    row: &rusqlite::Row<'_>,
) -> Result<ArtifactVersionRecord, rusqlite::Error> {
    let version_id: String = row.get(0)?;
    let resource_id: String = row.get(1)?;
    let project_id: String = row.get(2)?;
    let session_id: Option<String> = row.get(3)?;
    let original_filename: String = row.get(4)?;
    let stored_path: String = row.get(5)?;
    let mime_type: Option<String> = row.get(6)?;
    let category_raw: String = row.get(7)?;
    let version_number: i64 = row.get(8)?;
    let originating_task_id: Option<String> = row.get(9)?;
    let parent_version_id: Option<String> = row.get(10)?;
    let change_description: String = row.get(11)?;
    let validation_raw: String = row.get(12)?;
    let acceptance_raw: String = row.get(13)?;
    let lifecycle_raw: String = row.get(14)?;
    let content_sha256: String = row.get(15)?;
    let provenance_json: String = row.get(16)?;
    let created_at: i64 = row.get(17)?;
    let provenance =
        serde_json::from_str(&provenance_json).unwrap_or_else(|_| serde_json::json!({}));

    Ok(ArtifactVersionRecord {
        version_id: ArtifactVersionId::new(version_id),
        resource_id: ResourceId::new(resource_id),
        project_id: ProjectId::new(project_id),
        session_id: session_id.map(ConversationId::new),
        original_filename,
        stored_path,
        mime_type,
        category: ArtifactCategory::from_db_str(&category_raw),
        version_number: u32::try_from(version_number.max(1)).unwrap_or(1),
        originating_task_id: originating_task_id.map(AgentTaskId::new),
        parent_version_id: parent_version_id.map(ArtifactVersionId::new),
        change_description,
        validation_status: ArtifactValidationStatus::from_db_str(&validation_raw),
        acceptance_status: ArtifactAcceptanceStatus::from_db_str(&acceptance_raw),
        lifecycle_stage: ArtifactLifecycleStage::from_db_str(&lifecycle_raw),
        content_sha256,
        provenance,
        created_at,
    })
}

const ARTIFACT_VERSION_SELECT_COLS: &str = "version_id, resource_id, project_id, session_id, \
    original_filename, stored_path, mime_type, category, version_number, originating_task_id, \
    parent_version_id, change_description, validation_status, acceptance_status, lifecycle_stage, \
    content_sha256, provenance_json, created_at";

fn handle_upsert_artifact_version(
    conn: &Connection,
    record: ArtifactVersionRecord,
) -> Result<(), StorageError> {
    let provenance_json = serialize_json(&record.provenance)?;
    conn.execute(
        "INSERT INTO project_file_versions (
            version_id, resource_id, project_id, session_id, original_filename, stored_path,
            mime_type, category, version_number, originating_task_id, parent_version_id,
            change_description, validation_status, acceptance_status, lifecycle_stage,
            content_sha256, provenance_json, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15,
            ?16, ?17, ?18
         )
         ON CONFLICT(version_id) DO UPDATE SET
            stored_path = excluded.stored_path,
            mime_type = excluded.mime_type,
            category = excluded.category,
            version_number = excluded.version_number,
            change_description = excluded.change_description,
            validation_status = excluded.validation_status,
            acceptance_status = excluded.acceptance_status,
            lifecycle_stage = excluded.lifecycle_stage,
            content_sha256 = excluded.content_sha256,
            provenance_json = excluded.provenance_json",
        params![
            record.version_id.as_str(),
            record.resource_id.as_str(),
            record.project_id.as_str(),
            record.session_id.as_ref().map(ConversationId::as_str),
            record.original_filename,
            record.stored_path,
            record.mime_type,
            record.category.as_str(),
            i64::from(record.version_number),
            record.originating_task_id.as_ref().map(AgentTaskId::as_str),
            record
                .parent_version_id
                .as_ref()
                .map(ArtifactVersionId::as_str),
            record.change_description,
            record.validation_status.as_str(),
            record.acceptance_status.as_str(),
            record.lifecycle_stage.as_str(),
            record.content_sha256,
            provenance_json,
            record.created_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_artifact_version(
    conn: &Connection,
    version_id: &ArtifactVersionId,
) -> Result<Option<ArtifactVersionRecord>, StorageError> {
    let sql = format!(
        "SELECT {ARTIFACT_VERSION_SELECT_COLS} FROM project_file_versions WHERE version_id = ?1"
    );
    conn.query_row(&sql, [version_id.as_str()], artifact_version_from_row)
        .optional()
        .map_err(map_db_err)
}

fn handle_list_project_artifact_versions(
    conn: &Connection,
    project_id: &ProjectId,
) -> Result<Vec<ArtifactVersionRecord>, StorageError> {
    let sql = format!(
        "SELECT {ARTIFACT_VERSION_SELECT_COLS} FROM project_file_versions \
         WHERE project_id = ?1 ORDER BY created_at DESC, version_number DESC"
    );
    let mut stmt = conn.prepare(&sql).map_err(map_db_err)?;
    let rows = stmt
        .query_map([project_id.as_str()], artifact_version_from_row)
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}

fn handle_list_resource_artifact_versions(
    conn: &Connection,
    resource_id: &ResourceId,
) -> Result<Vec<ArtifactVersionRecord>, StorageError> {
    let sql = format!(
        "SELECT {ARTIFACT_VERSION_SELECT_COLS} FROM project_file_versions \
         WHERE resource_id = ?1 ORDER BY version_number DESC, created_at DESC"
    );
    let mut stmt = conn.prepare(&sql).map_err(map_db_err)?;
    let rows = stmt
        .query_map([resource_id.as_str()], artifact_version_from_row)
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}

fn handle_list_session_artifact_versions(
    conn: &Connection,
    session_id: &ConversationId,
) -> Result<Vec<ArtifactVersionRecord>, StorageError> {
    let sql = format!(
        "SELECT {ARTIFACT_VERSION_SELECT_COLS} FROM project_file_versions \
         WHERE session_id = ?1 ORDER BY created_at DESC, version_number DESC"
    );
    let mut stmt = conn.prepare(&sql).map_err(map_db_err)?;
    let rows = stmt
        .query_map([session_id.as_str()], artifact_version_from_row)
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}

fn handle_update_artifact_version_status(
    conn: &Connection,
    version_id: &ArtifactVersionId,
    validation_status: Option<ArtifactValidationStatus>,
    acceptance_status: Option<ArtifactAcceptanceStatus>,
    lifecycle_stage: Option<ArtifactLifecycleStage>,
) -> Result<Option<ArtifactVersionRecord>, StorageError> {
    let Some(mut existing) = handle_get_artifact_version(conn, version_id)? else {
        return Ok(None);
    };
    if let Some(v) = validation_status {
        existing.validation_status = v;
    }
    if let Some(a) = acceptance_status {
        existing.acceptance_status = a;
    }
    if let Some(l) = lifecycle_stage {
        existing.lifecycle_stage = l;
    }
    handle_upsert_artifact_version(conn, existing.clone())?;
    Ok(Some(existing))
}

fn handle_record_permission_audit(
    conn: &Connection,
    event: PermissionAuditEvent,
) -> Result<(), StorageError> {
    let event_json = serialize_json(&event)?;
    conn.execute(
        "INSERT OR REPLACE INTO permission_audit_log (
            id, timestamp, project_id, conversation_id, approval_mode, category, tool_name,
            target_resource, outcome, source, risk_level, binding_hash, reason, event_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            event.id,
            event.timestamp,
            event.project_id.as_ref().map(ProjectId::as_str),
            event.conversation_id.as_ref().map(ConversationId::as_str),
            event.approval_mode.as_str(),
            event.category.as_str(),
            event.tool_name,
            event.target_resource,
            event.outcome,
            event.source.as_str(),
            event.risk_level.as_str(),
            event.binding_hash,
            event.reason,
            event_json,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_permission_audits(
    conn: &Connection,
    project_id: Option<&ProjectId>,
    limit: usize,
) -> Result<Vec<PermissionAuditEvent>, StorageError> {
    let cap = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
    let mut out = Vec::new();
    if let Some(pid) = project_id {
        let mut stmt = conn
            .prepare(
                "SELECT event_json FROM permission_audit_log
                 WHERE project_id = ?1 OR project_id IS NULL
                 ORDER BY timestamp DESC, id DESC
                 LIMIT ?2",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map(params![pid.as_str(), cap], |row| row.get::<_, String>(0))
            .map_err(map_db_err)?;
        for raw in rows {
            let raw = raw.map_err(map_db_err)?;
            out.push(deserialize_json(&raw)?);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT event_json FROM permission_audit_log
                 ORDER BY timestamp DESC, id DESC
                 LIMIT ?1",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map(params![cap], |row| row.get::<_, String>(0))
            .map_err(map_db_err)?;
        for raw in rows {
            let raw = raw.map_err(map_db_err)?;
            out.push(deserialize_json(&raw)?);
        }
    }
    Ok(out)
}

fn handle_upsert_staged_edit(conn: &Connection, edit: StagedEdit) -> Result<(), StorageError> {
    let edit_json = serialize_json(&edit)?;
    let updated_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(edit.created_at);
    conn.execute(
        "INSERT INTO staged_edits (
            id, project_id, conversation_id, rel_path, status, created_at, updated_at, edit_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
            status = excluded.status,
            updated_at = excluded.updated_at,
            edit_json = excluded.edit_json",
        params![
            edit.id.as_str(),
            edit.project_id.as_ref().map(ProjectId::as_str),
            edit.conversation_id.as_ref().map(ConversationId::as_str),
            edit.rel_path,
            edit.status.as_str(),
            edit.created_at,
            updated_at,
            edit_json,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_staged_edits(conn: &Connection) -> Result<Vec<StagedEdit>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT edit_json FROM staged_edits
             ORDER BY created_at DESC, id DESC
             LIMIT 200",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for raw in rows {
        let raw = raw.map_err(map_db_err)?;
        out.push(deserialize_json(&raw)?);
    }
    Ok(out)
}

fn handle_delete_staged_edit(
    conn: &Connection,
    edit_id: &StagedEditId,
) -> Result<(), StorageError> {
    conn.execute("DELETE FROM staged_edits WHERE id = ?1", [edit_id.as_str()])
        .map_err(map_db_err)?;
    Ok(())
}

fn handle_save_source_scope(conn: &Connection, scope: SourceScope) -> Result<(), StorageError> {
    let sources_json = serialize_json(&scope.sources)?;
    let updated_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    conn.execute(
        "INSERT INTO learn_source_scopes (plan_id, locked, sources_json, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(plan_id) DO UPDATE SET
            locked = excluded.locked,
            sources_json = excluded.sources_json,
            updated_at = excluded.updated_at",
        params![
            scope.plan_id.as_str(),
            i64::from(scope.locked),
            sources_json,
            updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_source_scope(
    conn: &Connection,
    plan_id: &PlanId,
) -> Result<Option<SourceScope>, StorageError> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT locked, sources_json FROM learn_source_scopes WHERE plan_id = ?1",
            [plan_id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(map_db_err)?;
    let Some((locked, sources_json)) = row else {
        return Ok(None);
    };
    let sources = deserialize_json(&sources_json)?;
    Ok(Some(SourceScope {
        plan_id: plan_id.clone(),
        locked: locked != 0,
        sources,
    }))
}

fn handle_list_source_scopes(conn: &Connection) -> Result<Vec<SourceScope>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT plan_id, locked, sources_json
             FROM learn_source_scopes
             ORDER BY updated_at DESC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for row in rows {
        let (plan_id, locked, sources_json) = row.map_err(map_db_err)?;
        let sources = deserialize_json(&sources_json)?;
        out.push(SourceScope {
            plan_id: PlanId::new(plan_id),
            locked: locked != 0,
            sources,
        });
    }
    Ok(out)
}

fn handle_delete_source_scope(conn: &mut Connection, plan_id: &PlanId) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM learn_flashcards WHERE plan_id = ?1",
        [plan_id.as_str()],
    )
    .map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM learn_progress WHERE plan_id = ?1",
        [plan_id.as_str()],
    )
    .map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM learn_source_scopes WHERE plan_id = ?1",
        [plan_id.as_str()],
    )
    .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_upsert_learn_progress(
    conn: &Connection,
    entries: Vec<LearnNodeMeta>,
) -> Result<(), StorageError> {
    for meta in entries {
        let refs_json = serialize_json(&meta.source_refs)?;
        conn.execute(
            "INSERT INTO learn_progress (
                plan_id, task_id, node_kind, attempts, hints_used,
                mastery_state, last_verified_at, source_refs_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(plan_id, task_id) DO UPDATE SET
                node_kind = excluded.node_kind,
                attempts = excluded.attempts,
                hints_used = excluded.hints_used,
                mastery_state = excluded.mastery_state,
                last_verified_at = excluded.last_verified_at,
                source_refs_json = excluded.source_refs_json",
            params![
                meta.plan_id.as_str(),
                meta.task_id,
                meta.node_kind.as_str(),
                i64::from(meta.attempts),
                i64::from(meta.hints_used),
                meta.mastery_state.as_str(),
                meta.last_verified_at,
                refs_json,
            ],
        )
        .map_err(map_db_err)?;
    }
    Ok(())
}

fn handle_list_learn_progress(
    conn: &Connection,
    plan_id: &PlanId,
) -> Result<Vec<LearnNodeMeta>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT task_id, node_kind, attempts, hints_used,
                    mastery_state, last_verified_at, source_refs_json
             FROM learn_progress
             WHERE plan_id = ?1
             ORDER BY task_id ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([plan_id.as_str()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, String>(6)?,
            ))
        })
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for item in rows {
        let (task_id, kind_raw, attempts, hints_used, mastery_raw, last_verified_at, refs_json) =
            item.map_err(map_db_err)?;
        out.push(LearnNodeMeta {
            plan_id: plan_id.clone(),
            task_id,
            node_kind: LearnNodeKind::from_db_str(&kind_raw),
            attempts: u32::try_from(attempts.max(0)).unwrap_or(u32::MAX),
            hints_used: u8::try_from(hints_used.max(0)).unwrap_or(u8::MAX),
            mastery_state: MasteryState::from_db_str(&mastery_raw),
            last_verified_at,
            source_refs: deserialize_json(&refs_json)?,
        });
    }
    Ok(out)
}

fn handle_upsert_learn_flashcards(
    conn: &Connection,
    cards: Vec<Flashcard>,
) -> Result<(), StorageError> {
    for card in cards {
        let card_json = serialize_json(&card)?;
        conn.execute(
            "INSERT INTO learn_flashcards (id, plan_id, due_at, card_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                due_at = excluded.due_at,
                card_json = excluded.card_json",
            params![card.id, card.plan_id.as_str(), card.due_at, card_json],
        )
        .map_err(map_db_err)?;
    }
    Ok(())
}

fn handle_list_learn_flashcards(
    conn: &Connection,
    plan_id: &PlanId,
) -> Result<Vec<Flashcard>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT card_json FROM learn_flashcards
             WHERE plan_id = ?1
             ORDER BY due_at ASC, id ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([plan_id.as_str()], |r| r.get::<_, String>(0))
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    for raw in rows {
        out.push(deserialize_json(&raw.map_err(map_db_err)?)?);
    }
    Ok(out)
}

impl MemoryRepository for SqliteStore {
    fn upsert_memory(&self, record: MemoryRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertMemory { record, reply })
                .await
        })
    }

    fn get_memory<'a>(
        &'a self,
        id: &'a MemoryId,
    ) -> BoxFuture<'a, Result<Option<MemoryRecord>, StorageError>> {
        let id = id.clone();
        Box::pin(async move { self.call(|reply| DbRequest::GetMemory { id, reply }).await })
    }

    fn list_memories<'a>(
        &'a self,
        scope: &'a MemoryScopeFilter,
        query: Option<&'a str>,
        include_expired: bool,
        now: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>> {
        let scope = scope.clone();
        let query = query.map(str::to_owned);
        Box::pin(async move {
            self.call(|reply| DbRequest::ListMemories {
                scope,
                query,
                include_expired,
                now,
                limit,
                reply,
            })
            .await
        })
    }

    fn search_memories_fts<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        query: &'a str,
        now: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>> {
        let project_id = project_id.cloned();
        let query = query.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::SearchMemoriesFts {
                project_id,
                query,
                now,
                limit,
                reply,
            })
            .await
        })
    }

    fn delete_memory<'a>(&'a self, id: &'a MemoryId) -> BoxFuture<'a, Result<bool, StorageError>> {
        let id = id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeleteMemory { id, reply })
                .await
        })
    }

    fn upsert_decision(&self, record: DecisionRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertDecision { record, reply })
                .await
        })
    }

    fn get_decision<'a>(
        &'a self,
        id: &'a DecisionId,
    ) -> BoxFuture<'a, Result<Option<DecisionRecord>, StorageError>> {
        let id = id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetDecision { id, reply })
                .await
        })
    }

    fn list_decisions<'a>(
        &'a self,
        project_id: &'a ProjectId,
        status_filter: Option<DecisionStatus>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DecisionRecord>, StorageError>> {
        let project_id = project_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListDecisions {
                project_id,
                status_filter,
                limit,
                reply,
            })
            .await
        })
    }

    fn search_decisions_fts<'a>(
        &'a self,
        project_id: &'a ProjectId,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DecisionRecord>, StorageError>> {
        let project_id = project_id.clone();
        let query = query.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::SearchDecisionsFts {
                project_id,
                query,
                limit,
                reply,
            })
            .await
        })
    }

    fn supersede_decision<'a>(
        &'a self,
        old_id: &'a DecisionId,
        new_decision: DecisionRecord,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let old_id = old_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::SupersedeDecision {
                old_id,
                new_decision,
                reply,
            })
            .await
        })
    }

    fn delete_decision<'a>(
        &'a self,
        id: &'a DecisionId,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        let id = id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeleteDecision { id, reply })
                .await
        })
    }

    fn record_memory_access(
        &self,
        ids: Vec<MemoryId>,
        now: i64,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::RecordMemoryAccess { ids, now, reply })
                .await
        })
    }

    fn purge_expired_memories(&self, now: i64) -> BoxFuture<'_, Result<usize, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::PurgeExpiredMemories { now, reply })
                .await
        })
    }

    fn mark_conflict_group(
        &self,
        ids: Vec<MemoryId>,
        group_id: String,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::MarkConflictGroup {
                ids,
                group_id,
                reply,
            })
            .await
        })
    }

    fn clear_conflict_group<'a>(
        &'a self,
        group_id: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let group_id = group_id.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ClearConflictGroup { group_id, reply })
                .await
        })
    }

    fn dismiss_conflict_pair<'a>(
        &'a self,
        pair_key: &'a str,
        now: i64,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let pair_key = pair_key.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::DismissConflictPair {
                pair_key,
                now,
                reply,
            })
            .await
        })
    }

    fn list_dismissed_conflicts(&self) -> BoxFuture<'_, Result<Vec<String>, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::ListDismissedConflicts { reply })
                .await
        })
    }

    fn record_observation(
        &self,
        observation: MemoryObservation,
    ) -> BoxFuture<'_, Result<bool, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::RecordMemoryObservation { observation, reply })
                .await
        })
    }

    fn list_observations<'a>(
        &'a self,
        scope: &'a MemoryScopeFilter,
        status: Option<ObservationStatus>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryObservation>, StorageError>> {
        let scope = scope.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListMemoryObservations {
                scope,
                status,
                limit,
                reply,
            })
            .await
        })
    }

    fn claim_pending_observations<'a>(
        &'a self,
        scope: &'a MemoryScopeFilter,
        worker_id: &'a str,
        now: i64,
        lease_secs: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryObservation>, StorageError>> {
        let scope = scope.clone();
        let worker_id = worker_id.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ClaimPendingObservations {
                scope,
                worker_id,
                now,
                lease_secs,
                limit,
                reply,
            })
            .await
        })
    }

    fn complete_observation<'a>(
        &'a self,
        id: &'a str,
        worker_id: &'a str,
        now: i64,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        let id = id.to_owned();
        let worker_id = worker_id.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::CompleteMemoryObservation {
                id,
                worker_id,
                now,
                reply,
            })
            .await
        })
    }

    fn fail_observation<'a>(
        &'a self,
        id: &'a str,
        worker_id: &'a str,
        error: &'a str,
        retryable: bool,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        let id = id.to_owned();
        let worker_id = worker_id.to_owned();
        let error = error.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::FailMemoryObservation {
                id,
                worker_id,
                error,
                retryable,
                reply,
            })
            .await
        })
    }

    fn count_pending_observations<'a>(
        &'a self,
        scope: &'a MemoryScopeFilter,
        now: i64,
    ) -> BoxFuture<'a, Result<usize, StorageError>> {
        let scope = scope.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::CountPendingObservations { scope, now, reply })
                .await
        })
    }

    fn apply_consolidation_batch<'a>(
        &'a self,
        worker_id: &'a str,
        now: i64,
        batch: kestrel_core::memory_consolidation::ConsolidationBatchMutation,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let worker_id = worker_id.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ApplyConsolidationBatch {
                worker_id,
                now,
                batch,
                reply,
            })
            .await
        })
    }

    fn rebuild_memory_indexes(&self) -> BoxFuture<'_, Result<usize, StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::RebuildMemoryIndexes { reply })
                .await
        })
    }
}

fn sanitize_fts5_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::trim)
        .filter(|t| t.len() >= 2)
        .take(12)
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" OR "))
    }
}

fn row_to_memory_record(row: &rusqlite::Row<'_>) -> Result<MemoryRecord, StorageError> {
    let id: String = row.get(0).map_err(map_db_err)?;
    let kind_raw: String = row.get(1).map_err(map_db_err)?;
    let project_id: Option<String> = row.get(2).map_err(map_db_err)?;
    let title: String = row.get(3).map_err(map_db_err)?;
    let content: String = row.get(4).map_err(map_db_err)?;
    let content_sha256: String = row.get(5).map_err(map_db_err)?;
    let source_ref: String = row.get(6).map_err(map_db_err)?;
    let evidence_json: Option<String> = row.get(7).map_err(map_db_err)?;
    let pinned: i64 = row.get(8).map_err(map_db_err)?;
    let conflict_group_id: Option<String> = row.get(9).map_err(map_db_err)?;
    let expires_at: Option<i64> = row.get(10).map_err(map_db_err)?;
    let access_count: i64 = row.get(11).map_err(map_db_err)?;
    let last_used_at: Option<i64> = row.get(12).map_err(map_db_err)?;
    let created_at: i64 = row.get(13).map_err(map_db_err)?;
    let updated_at: i64 = row.get(14).map_err(map_db_err)?;
    let category_raw: String = row.get(15).map_err(map_db_err)?;
    let origin_raw: String = row.get(16).map_err(map_db_err)?;
    let durability_raw: String = row.get(17).map_err(map_db_err)?;
    let confidence_f64: f64 = row.get(18).map_err(map_db_err)?;
    let revision_i64: i64 = row.get(19).map_err(map_db_err)?;
    let obs_ids_json: String = row.get(20).map_err(map_db_err)?;
    let evidence_ref = match evidence_json {
        Some(raw) if !raw.trim().is_empty() => Some(deserialize_json(&raw)?),
        _ => None,
    };
    let source_observation_ids: Vec<String> = if obs_ids_json.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&obs_ids_json).unwrap_or_default()
    };
    Ok(MemoryRecord {
        id: MemoryId::new(id),
        kind: MemoryKind::parse_db(&kind_raw),
        project_id: project_id.map(ProjectId::new),
        category: MemoryCategory::parse_db(&category_raw),
        origin: MemoryOrigin::parse_db(&origin_raw),
        durability: MemoryDurability::parse_db(&durability_raw),
        confidence: (confidence_f64 as f32).clamp(0.0, 1.0),
        revision: u32::try_from(revision_i64.max(1)).unwrap_or(u32::MAX),
        source_observation_ids,
        title,
        content,
        content_sha256,
        source_ref,
        evidence_ref,
        pinned: pinned != 0,
        conflict_group_id,
        expires_at,
        access_count: u32::try_from(access_count.max(0)).unwrap_or(u32::MAX),
        last_used_at,
        created_at,
        updated_at,
    })
}

fn row_to_decision_record(row: &rusqlite::Row<'_>) -> Result<DecisionRecord, StorageError> {
    let id: String = row.get(0).map_err(map_db_err)?;
    let project_id: String = row.get(1).map_err(map_db_err)?;
    let title: String = row.get(2).map_err(map_db_err)?;
    let summary: String = row.get(3).map_err(map_db_err)?;
    let rationale: String = row.get(4).map_err(map_db_err)?;
    let status_raw: String = row.get(5).map_err(map_db_err)?;
    let superseded_by: Option<String> = row.get(6).map_err(map_db_err)?;
    let source_ref: String = row.get(7).map_err(map_db_err)?;
    let evidence_json: Option<String> = row.get(8).map_err(map_db_err)?;
    let created_at: i64 = row.get(9).map_err(map_db_err)?;
    let updated_at: i64 = row.get(10).map_err(map_db_err)?;
    let evidence_ref = match evidence_json {
        Some(raw) if !raw.trim().is_empty() => Some(deserialize_json(&raw)?),
        _ => None,
    };
    Ok(DecisionRecord {
        id: DecisionId::new(id),
        project_id: ProjectId::new(project_id),
        title,
        summary,
        rationale,
        status: DecisionStatus::parse_db(&status_raw),
        superseded_by: superseded_by.map(DecisionId::new),
        source_ref,
        evidence_ref,
        created_at,
        updated_at,
    })
}

fn handle_upsert_memory(conn: &Connection, record: MemoryRecord) -> Result<(), StorageError> {
    validate_memory_record(&record).map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
    let evidence_json = match &record.evidence_ref {
        Some(ev) => Some(serialize_json(ev)?),
        None => None,
    };
    let obs_ids_json = serialize_json(&record.source_observation_ids)?;
    conn.execute(
        "INSERT INTO memories (
            id, kind, project_id, title, content, content_sha256, source_ref,
            evidence_ref_json, pinned, conflict_group_id, expires_at,
            access_count, last_used_at, created_at, updated_at,
            category, origin, durability, confidence, revision, source_observation_ids_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
        ON CONFLICT(id) DO UPDATE SET
            kind = excluded.kind,
            project_id = excluded.project_id,
            title = excluded.title,
            content = excluded.content,
            content_sha256 = excluded.content_sha256,
            source_ref = excluded.source_ref,
            evidence_ref_json = excluded.evidence_ref_json,
            pinned = excluded.pinned,
            conflict_group_id = excluded.conflict_group_id,
            expires_at = excluded.expires_at,
            access_count = excluded.access_count,
            last_used_at = excluded.last_used_at,
            updated_at = excluded.updated_at,
            category = excluded.category,
            origin = excluded.origin,
            durability = excluded.durability,
            confidence = excluded.confidence,
            revision = excluded.revision,
            source_observation_ids_json = excluded.source_observation_ids_json",
        params![
            record.id.as_str(),
            record.kind.as_str(),
            record.project_id.as_ref().map(ProjectId::as_str),
            record.title,
            record.content,
            record.content_sha256,
            record.source_ref,
            evidence_json,
            i64::from(record.pinned),
            record.conflict_group_id,
            record.expires_at,
            i64::from(record.access_count),
            record.last_used_at,
            record.created_at,
            record.updated_at,
            record.category.as_str(),
            record.origin.as_str(),
            record.durability.as_str(),
            f64::from(record.confidence),
            i64::from(record.revision),
            obs_ids_json,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_memory(
    conn: &Connection,
    id: &MemoryId,
) -> Result<Option<MemoryRecord>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, kind, project_id, title, content, content_sha256, source_ref,
                    evidence_ref_json, pinned, conflict_group_id, expires_at,
                    access_count, last_used_at, created_at, updated_at,
                    category, origin, durability, confidence, revision, source_observation_ids_json
             FROM memories WHERE id = ?1",
        )
        .map_err(map_db_err)?;
    let mut rows = stmt.query([id.as_str()]).map_err(map_db_err)?;
    if let Some(row) = rows.next().map_err(map_db_err)? {
        Ok(Some(row_to_memory_record(row)?))
    } else {
        Ok(None)
    }
}

fn handle_list_memories(
    conn: &Connection,
    scope: &MemoryScopeFilter,
    query: Option<&str>,
    include_expired: bool,
    now: i64,
    limit: usize,
) -> Result<Vec<MemoryRecord>, StorageError> {
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(500);
    let fts = query.and_then(sanitize_fts5_query);
    let mut out = Vec::new();
    let base_select = "SELECT m.id, m.kind, m.project_id, m.title, m.content, m.content_sha256, m.source_ref, \
        m.evidence_ref_json, m.pinned, m.conflict_group_id, m.expires_at, \
        m.access_count, m.last_used_at, m.created_at, m.updated_at, \
        m.category, m.origin, m.durability, m.confidence, m.revision, m.source_observation_ids_json";
    let (scope_where, scope_pid): (&str, Option<&str>) = match scope {
        MemoryScopeFilter::GlobalOnly => ("m.project_id IS NULL", None),
        MemoryScopeFilter::ProjectOnly(pid) => ("m.project_id = ?1", Some(pid.as_str())),
        MemoryScopeFilter::GlobalAndProject(pid) => (
            "(m.project_id IS NULL OR m.project_id = ?1)",
            Some(pid.as_str()),
        ),
    };
    // Build strictly matched positional params (?1, ?2, ...) to avoid unused-bind errors.
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();
    let mut where_parts: Vec<String> = Vec::new();
    if let Some(pid) = scope_pid {
        bind_vals.push(rusqlite::types::Value::Text(pid.to_owned()));
        where_parts.push(scope_where.to_owned());
    } else {
        where_parts.push(scope_where.to_owned());
    }
    let join_clause = if let Some(ref q) = fts {
        bind_vals.push(rusqlite::types::Value::Text(q.clone()));
        let idx = bind_vals.len();
        where_parts.push(format!("memories_fts MATCH ?{idx}"));
        "JOIN memories_fts f ON f.rowid = m.rowid"
    } else {
        ""
    };
    if !include_expired {
        bind_vals.push(rusqlite::types::Value::Integer(now));
        let idx = bind_vals.len();
        where_parts.push(format!(
            "(m.pinned = 1 OR m.expires_at IS NULL OR m.expires_at > ?{idx})"
        ));
    }
    bind_vals.push(rusqlite::types::Value::Integer(limit_i64));
    let limit_idx = bind_vals.len();
    let order_by = if fts.is_some() {
        "m.pinned DESC, bm25(memories_fts), m.updated_at DESC"
    } else {
        "m.pinned DESC, m.updated_at DESC"
    };
    let sql = format!(
        "{base_select} FROM memories m {join_clause} WHERE {} ORDER BY {order_by} LIMIT ?{limit_idx}",
        where_parts.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql).map_err(map_db_err)?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(bind_vals))
        .map_err(map_db_err)?;
    while let Some(row) = rows.next().map_err(map_db_err)? {
        out.push(row_to_memory_record(row)?);
    }
    Ok(out)
}

fn handle_search_memories_fts(
    conn: &Connection,
    project_id: Option<&ProjectId>,
    query: &str,
    now: i64,
    limit: usize,
) -> Result<Vec<MemoryRecord>, StorageError> {
    if sanitize_fts5_query(query).is_none() {
        return Ok(Vec::new());
    }
    let scope = match project_id {
        Some(pid) => MemoryScopeFilter::GlobalAndProject(pid.clone()),
        None => MemoryScopeFilter::GlobalOnly,
    };
    handle_list_memories(conn, &scope, Some(query), false, now, limit)
}

fn handle_delete_memory(conn: &mut Connection, id: &MemoryId) -> Result<bool, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    let scope_opt: Option<Option<String>> = tx
        .query_row(
            "SELECT project_id FROM memories WHERE id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_db_err)?;
    let Some(project_id_raw) = scope_opt else {
        return Ok(false);
    };
    let scope_key = memory_scope_key(project_id_raw.map(ProjectId::new).as_ref());
    let vec_id = memory_vector_id(id);
    tx.execute("DELETE FROM memories WHERE id = ?1", [id.as_str()])
        .map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM vector_entries WHERE id = ?1 AND scope_key = ?2",
        params![vec_id, scope_key],
    )
    .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok(true)
}

fn handle_upsert_decision(conn: &Connection, record: DecisionRecord) -> Result<(), StorageError> {
    validate_decision_record(&record).map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
    let evidence_json = match &record.evidence_ref {
        Some(ev) => Some(serialize_json(ev)?),
        None => None,
    };
    conn.execute(
        "INSERT INTO decision_history (
            id, project_id, title, summary, rationale, status, superseded_by,
            source_ref, evidence_ref_json, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            title = excluded.title,
            summary = excluded.summary,
            rationale = excluded.rationale,
            status = excluded.status,
            superseded_by = excluded.superseded_by,
            source_ref = excluded.source_ref,
            evidence_ref_json = excluded.evidence_ref_json,
            updated_at = excluded.updated_at",
        params![
            record.id.as_str(),
            record.project_id.as_str(),
            record.title,
            record.summary,
            record.rationale,
            record.status.as_str(),
            record.superseded_by.as_ref().map(DecisionId::as_str),
            record.source_ref,
            evidence_json,
            record.created_at,
            record.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_decision(
    conn: &Connection,
    id: &DecisionId,
) -> Result<Option<DecisionRecord>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, project_id, title, summary, rationale, status, superseded_by,
                    source_ref, evidence_ref_json, created_at, updated_at
             FROM decision_history WHERE id = ?1",
        )
        .map_err(map_db_err)?;
    let mut rows = stmt.query([id.as_str()]).map_err(map_db_err)?;
    if let Some(row) = rows.next().map_err(map_db_err)? {
        Ok(Some(row_to_decision_record(row)?))
    } else {
        Ok(None)
    }
}

fn handle_list_decisions(
    conn: &Connection,
    project_id: &ProjectId,
    status_filter: Option<DecisionStatus>,
    limit: usize,
) -> Result<Vec<DecisionRecord>, StorageError> {
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(200);
    let mut out = Vec::new();
    if let Some(status) = status_filter {
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, title, summary, rationale, status, superseded_by,
                        source_ref, evidence_ref_json, created_at, updated_at
                 FROM decision_history
                 WHERE project_id = ?1 AND status = ?2
                 ORDER BY updated_at DESC
                 LIMIT ?3",
            )
            .map_err(map_db_err)?;
        let mut rows = stmt
            .query(params![project_id.as_str(), status.as_str(), limit_i64])
            .map_err(map_db_err)?;
        while let Some(row) = rows.next().map_err(map_db_err)? {
            out.push(row_to_decision_record(row)?);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, title, summary, rationale, status, superseded_by,
                        source_ref, evidence_ref_json, created_at, updated_at
                 FROM decision_history
                 WHERE project_id = ?1
                 ORDER BY updated_at DESC
                 LIMIT ?2",
            )
            .map_err(map_db_err)?;
        let mut rows = stmt
            .query(params![project_id.as_str(), limit_i64])
            .map_err(map_db_err)?;
        while let Some(row) = rows.next().map_err(map_db_err)? {
            out.push(row_to_decision_record(row)?);
        }
    }
    Ok(out)
}

fn handle_search_decisions_fts(
    conn: &Connection,
    project_id: &ProjectId,
    query: &str,
    limit: usize,
) -> Result<Vec<DecisionRecord>, StorageError> {
    let Some(fts_q) = sanitize_fts5_query(query) else {
        return Ok(Vec::new());
    };
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(50);
    let mut stmt = conn
        .prepare(
            "SELECT d.id, d.project_id, d.title, d.summary, d.rationale, d.status, d.superseded_by,
                    d.source_ref, d.evidence_ref_json, d.created_at, d.updated_at
             FROM decision_history d
             JOIN decision_history_fts f ON f.rowid = d.rowid
             WHERE d.project_id = ?1 AND d.status = 'active' AND decision_history_fts MATCH ?2
             ORDER BY bm25(decision_history_fts), d.updated_at DESC
             LIMIT ?3",
        )
        .map_err(map_db_err)?;
    let mut rows = stmt
        .query(params![project_id.as_str(), fts_q, limit_i64])
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(map_db_err)? {
        out.push(row_to_decision_record(row)?);
    }
    Ok(out)
}

fn handle_supersede_decision(
    conn: &mut Connection,
    old_id: &DecisionId,
    new_decision: DecisionRecord,
) -> Result<(), StorageError> {
    validate_decision_record(&new_decision)
        .map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
    let tx = conn.transaction().map_err(map_db_err)?;
    let evidence_json = match &new_decision.evidence_ref {
        Some(ev) => Some(serialize_json(ev)?),
        None => None,
    };
    tx.execute(
        "INSERT INTO decision_history (
            id, project_id, title, summary, rationale, status, superseded_by,
            source_ref, evidence_ref_json, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, 'active', NULL, ?6, ?7, ?8, ?9)",
        params![
            new_decision.id.as_str(),
            new_decision.project_id.as_str(),
            new_decision.title,
            new_decision.summary,
            new_decision.rationale,
            new_decision.source_ref,
            evidence_json,
            new_decision.created_at,
            new_decision.updated_at,
        ],
    )
    .map_err(map_db_err)?;
    let updated = tx
        .execute(
            "UPDATE decision_history
             SET status = 'superseded', superseded_by = ?1, updated_at = ?2
             WHERE id = ?3 AND project_id = ?4",
            params![
                new_decision.id.as_str(),
                new_decision.updated_at,
                old_id.as_str(),
                new_decision.project_id.as_str(),
            ],
        )
        .map_err(map_db_err)?;
    if updated == 0 {
        return Err(StorageError::InvalidConfig(format!(
            "decision '{old_id}' not found in project '{}'",
            new_decision.project_id
        )));
    }
    let scope_key = memory_scope_key(Some(&new_decision.project_id));
    tx.execute(
        "DELETE FROM vector_entries WHERE id = ?1 AND scope_key = ?2",
        params![decision_vector_id(old_id), scope_key],
    )
    .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_delete_decision(conn: &mut Connection, id: &DecisionId) -> Result<bool, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    let proj_opt: Option<String> = tx
        .query_row(
            "SELECT project_id FROM decision_history WHERE id = ?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_db_err)?;
    let Some(project_id_raw) = proj_opt else {
        return Ok(false);
    };
    let scope_key = memory_scope_key(Some(&ProjectId::new(project_id_raw)));
    tx.execute("DELETE FROM decision_history WHERE id = ?1", [id.as_str()])
        .map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM vector_entries WHERE id = ?1 AND scope_key = ?2",
        params![decision_vector_id(id), scope_key],
    )
    .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok(true)
}

fn handle_record_memory_access(
    conn: &mut Connection,
    ids: &[MemoryId],
    now: i64,
) -> Result<(), StorageError> {
    if ids.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction().map_err(map_db_err)?;
    for id in ids {
        tx.execute(
            "UPDATE memories SET access_count = access_count + 1, last_used_at = ?1 WHERE id = ?2",
            params![now, id.as_str()],
        )
        .map_err(map_db_err)?;
    }
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_purge_expired_memories(conn: &mut Connection, now: i64) -> Result<usize, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    let expired: Vec<(String, Option<String>)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, project_id FROM memories
                 WHERE pinned = 0 AND expires_at IS NOT NULL AND expires_at <= ?1",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(map_db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)?
    };
    let count = expired.len();
    for (id, project_id_raw) in expired {
        let scope_key = memory_scope_key(project_id_raw.map(ProjectId::new).as_ref());
        tx.execute("DELETE FROM memories WHERE id = ?1", [id.as_str()])
            .map_err(map_db_err)?;
        tx.execute(
            "DELETE FROM vector_entries WHERE id = ?1 AND scope_key = ?2",
            params![memory_vector_id(&MemoryId::new(id)), scope_key],
        )
        .map_err(map_db_err)?;
    }
    tx.commit().map_err(map_db_err)?;
    Ok(count)
}

fn handle_mark_conflict_group(
    conn: &mut Connection,
    ids: &[MemoryId],
    group_id: &str,
) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    for id in ids {
        tx.execute(
            "UPDATE memories SET conflict_group_id = ?1 WHERE id = ?2",
            params![group_id, id.as_str()],
        )
        .map_err(map_db_err)?;
    }
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_clear_conflict_group(conn: &Connection, group_id: &str) -> Result<(), StorageError> {
    conn.execute(
        "UPDATE memories SET conflict_group_id = NULL WHERE conflict_group_id = ?1",
        [group_id],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_dismiss_conflict_pair(
    conn: &Connection,
    pair_key: &str,
    now: i64,
) -> Result<(), StorageError> {
    conn.execute(
        "INSERT INTO dismissed_memory_conflicts (pair_key, dismissed_at)
         VALUES (?1, ?2)
         ON CONFLICT(pair_key) DO UPDATE SET dismissed_at = excluded.dismissed_at",
        params![pair_key, now],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_dismissed_conflicts(conn: &Connection) -> Result<Vec<String>, StorageError> {
    let mut stmt = conn
        .prepare("SELECT pair_key FROM dismissed_memory_conflicts ORDER BY pair_key ASC")
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}

fn row_to_memory_observation(row: &rusqlite::Row<'_>) -> Result<MemoryObservation, StorageError> {
    let id: String = row.get(0).map_err(map_db_err)?;
    let event_type_raw: String = row.get(1).map_err(map_db_err)?;
    let scope_raw: String = row.get(2).map_err(map_db_err)?;
    let project_id: Option<String> = row.get(3).map_err(map_db_err)?;
    let session_id: Option<String> = row.get(4).map_err(map_db_err)?;
    let source_ref: String = row.get(5).map_err(map_db_err)?;
    let sanitized_content: String = row.get(6).map_err(map_db_err)?;
    let content_sha256: String = row.get(7).map_err(map_db_err)?;
    let metadata_json: String = row.get(8).map_err(map_db_err)?;
    let status_raw: String = row.get(9).map_err(map_db_err)?;
    let worker_id: Option<String> = row.get(10).map_err(map_db_err)?;
    let processing_started_at: Option<i64> = row.get(11).map_err(map_db_err)?;
    let lease_expires_at: Option<i64> = row.get(12).map_err(map_db_err)?;
    let attempt_count: i64 = row.get(13).map_err(map_db_err)?;
    let last_error: Option<String> = row.get(14).map_err(map_db_err)?;
    let created_at: i64 = row.get(15).map_err(map_db_err)?;
    let processed_at: Option<i64> = row.get(16).map_err(map_db_err)?;
    Ok(MemoryObservation {
        id,
        event_type: ObservationEventType::parse_db(&event_type_raw),
        scope: MemoryScope::parse_db(&scope_raw),
        project_id: project_id.map(ProjectId::new),
        session_id: session_id.map(ConversationId::new),
        source_ref,
        sanitized_content,
        content_sha256,
        metadata_json,
        status: ObservationStatus::parse_db(&status_raw),
        worker_id,
        processing_started_at,
        lease_expires_at,
        attempt_count: u32::try_from(attempt_count.max(0)).unwrap_or(u32::MAX),
        last_error,
        created_at,
        processed_at,
    })
}

const OBSERVATION_SELECT_COLS: &str = "id, event_type, scope_kind, project_id, session_id, \
    source_ref, sanitized_content, content_sha256, metadata_json, status, worker_id, \
    processing_started_at, lease_expires_at, attempt_count, last_error, created_at, processed_at";

fn handle_record_memory_observation(
    conn: &Connection,
    obs: MemoryObservation,
) -> Result<bool, StorageError> {
    let inserted = conn
        .execute(
            "INSERT OR IGNORE INTO memory_observations (
                id, event_type, scope_kind, project_id, session_id, source_ref,
                sanitized_content, content_sha256, metadata_json, status, worker_id,
                processing_started_at, lease_expires_at, attempt_count, last_error,
                created_at, processed_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                obs.id,
                obs.event_type.as_str(),
                obs.scope.as_str(),
                obs.project_id.as_ref().map(ProjectId::as_str),
                obs.session_id.as_ref().map(ConversationId::as_str),
                obs.source_ref,
                obs.sanitized_content,
                obs.content_sha256,
                obs.metadata_json,
                obs.status.as_str(),
                obs.worker_id,
                obs.processing_started_at,
                obs.lease_expires_at,
                i64::from(obs.attempt_count),
                obs.last_error,
                obs.created_at,
                obs.processed_at,
            ],
        )
        .map_err(map_db_err)?;
    Ok(inserted > 0)
}

fn handle_list_memory_observations(
    conn: &Connection,
    scope: &MemoryScopeFilter,
    status: Option<ObservationStatus>,
    limit: usize,
) -> Result<Vec<MemoryObservation>, StorageError> {
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(500);
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();
    let mut where_parts: Vec<String> = Vec::new();
    match scope {
        MemoryScopeFilter::GlobalOnly => where_parts.push("project_id IS NULL".to_owned()),
        MemoryScopeFilter::ProjectOnly(pid) => {
            bind_vals.push(rusqlite::types::Value::Text(pid.as_str().to_owned()));
            where_parts.push(format!("project_id = ?{}", bind_vals.len()));
        }
        MemoryScopeFilter::GlobalAndProject(pid) => {
            bind_vals.push(rusqlite::types::Value::Text(pid.as_str().to_owned()));
            where_parts.push(format!(
                "(project_id IS NULL OR project_id = ?{})",
                bind_vals.len()
            ));
        }
    }
    if let Some(st) = status {
        bind_vals.push(rusqlite::types::Value::Text(st.as_str().to_owned()));
        where_parts.push(format!("status = ?{}", bind_vals.len()));
    }
    bind_vals.push(rusqlite::types::Value::Integer(limit_i64));
    let sql = format!(
        "SELECT {OBSERVATION_SELECT_COLS} FROM memory_observations WHERE {} ORDER BY created_at ASC LIMIT ?{}",
        where_parts.join(" AND "),
        bind_vals.len()
    );
    let mut stmt = conn.prepare(&sql).map_err(map_db_err)?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(bind_vals))
        .map_err(map_db_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(map_db_err)? {
        out.push(row_to_memory_observation(row)?);
    }
    Ok(out)
}

fn handle_claim_pending_observations(
    conn: &mut Connection,
    scope: &MemoryScopeFilter,
    worker_id: &str,
    now: i64,
    lease_secs: i64,
    limit: usize,
) -> Result<Vec<MemoryObservation>, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    // 1. Recover expired leases automatically before claiming fresh work.
    tx.execute(
        "UPDATE memory_observations
         SET status = 'pending', worker_id = NULL, processing_started_at = NULL, lease_expires_at = NULL
         WHERE status = 'processing' AND lease_expires_at IS NOT NULL AND lease_expires_at <= ?1",
        [now],
    )
    .map_err(map_db_err)?;

    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(100);
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();
    let scope_sql = match scope {
        MemoryScopeFilter::GlobalOnly => "project_id IS NULL".to_owned(),
        MemoryScopeFilter::ProjectOnly(pid) => {
            bind_vals.push(rusqlite::types::Value::Text(pid.as_str().to_owned()));
            format!("project_id = ?{}", bind_vals.len())
        }
        MemoryScopeFilter::GlobalAndProject(pid) => {
            bind_vals.push(rusqlite::types::Value::Text(pid.as_str().to_owned()));
            format!("(project_id IS NULL OR project_id = ?{})", bind_vals.len())
        }
    };
    bind_vals.push(rusqlite::types::Value::Integer(limit_i64));
    let select_sql = format!(
        "SELECT id FROM memory_observations
         WHERE {scope_sql} AND status = 'pending'
         ORDER BY created_at ASC
         LIMIT ?{}",
        bind_vals.len()
    );
    let ids: Vec<String> = {
        let mut stmt = tx.prepare(&select_sql).map_err(map_db_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(bind_vals), |r| r.get(0))
            .map_err(map_db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)?
    };
    let lease_expires_at = now.saturating_add(lease_secs.max(10));
    let mut claimed = Vec::with_capacity(ids.len());
    for id in &ids {
        tx.execute(
            "UPDATE memory_observations
             SET status = 'processing',
                 worker_id = ?1,
                 processing_started_at = ?2,
                 lease_expires_at = ?3,
                 attempt_count = attempt_count + 1
             WHERE id = ?4 AND status = 'pending'",
            params![worker_id, now, lease_expires_at, id],
        )
        .map_err(map_db_err)?;
        let sql_one =
            format!("SELECT {OBSERVATION_SELECT_COLS} FROM memory_observations WHERE id = ?1");
        let mut one_stmt = tx.prepare(&sql_one).map_err(map_db_err)?;
        let mut one_rows = one_stmt.query([id.as_str()]).map_err(map_db_err)?;
        if let Some(row) = one_rows.next().map_err(map_db_err)? {
            claimed.push(row_to_memory_observation(row)?);
        }
    }
    tx.commit().map_err(map_db_err)?;
    Ok(claimed)
}

fn handle_complete_memory_observation(
    conn: &Connection,
    id: &str,
    worker_id: &str,
    now: i64,
) -> Result<bool, StorageError> {
    let updated = conn
        .execute(
            "UPDATE memory_observations
             SET status = 'processed', processed_at = ?1, lease_expires_at = NULL, last_error = NULL
             WHERE id = ?2 AND worker_id = ?3 AND status = 'processing'",
            params![now, id, worker_id],
        )
        .map_err(map_db_err)?;
    Ok(updated > 0)
}

fn handle_fail_memory_observation(
    conn: &Connection,
    id: &str,
    worker_id: &str,
    error: &str,
    retryable: bool,
) -> Result<bool, StorageError> {
    let next_status = if retryable { "pending" } else { "failed" };
    let updated = conn
        .execute(
            "UPDATE memory_observations
             SET status = ?1, worker_id = NULL, processing_started_at = NULL,
                 lease_expires_at = NULL, last_error = ?2
             WHERE id = ?3 AND worker_id = ?4 AND status = 'processing'",
            params![next_status, error, id, worker_id],
        )
        .map_err(map_db_err)?;
    Ok(updated > 0)
}

fn handle_count_pending_observations(
    conn: &Connection,
    scope: &MemoryScopeFilter,
    now: i64,
) -> Result<usize, StorageError> {
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();
    let scope_sql = match scope {
        MemoryScopeFilter::GlobalOnly => "project_id IS NULL".to_owned(),
        MemoryScopeFilter::ProjectOnly(pid) => {
            bind_vals.push(rusqlite::types::Value::Text(pid.as_str().to_owned()));
            format!("project_id = ?{}", bind_vals.len())
        }
        MemoryScopeFilter::GlobalAndProject(pid) => {
            bind_vals.push(rusqlite::types::Value::Text(pid.as_str().to_owned()));
            format!("(project_id IS NULL OR project_id = ?{})", bind_vals.len())
        }
    };
    bind_vals.push(rusqlite::types::Value::Integer(now));
    let sql = format!(
        "SELECT COUNT(*) FROM memory_observations
         WHERE {scope_sql}
           AND (status = 'pending' OR (status = 'processing' AND lease_expires_at IS NOT NULL AND lease_expires_at <= ?{}))",
        bind_vals.len()
    );
    let count: i64 = conn
        .query_row(&sql, rusqlite::params_from_iter(bind_vals), |r| r.get(0))
        .map_err(map_db_err)?;
    Ok(usize::try_from(count.max(0)).unwrap_or(0))
}

fn handle_apply_consolidation_batch(
    conn: &mut Connection,
    worker_id: &str,
    now: i64,
    batch: kestrel_core::memory_consolidation::ConsolidationBatchMutation,
) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    for record in batch.upserts {
        validate_memory_record(&record).map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
        let evidence_json = match &record.evidence_ref {
            Some(ev) => Some(serialize_json(ev)?),
            None => None,
        };
        let obs_ids_json = serialize_json(&record.source_observation_ids)?;
        tx.execute(
            "INSERT INTO memories (
                id, kind, project_id, title, content, content_sha256, source_ref,
                evidence_ref_json, pinned, conflict_group_id, expires_at,
                access_count, last_used_at, created_at, updated_at,
                category, origin, durability, confidence, revision, source_observation_ids_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
            ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                project_id = excluded.project_id,
                title = excluded.title,
                content = excluded.content,
                content_sha256 = excluded.content_sha256,
                source_ref = excluded.source_ref,
                evidence_ref_json = excluded.evidence_ref_json,
                pinned = excluded.pinned,
                conflict_group_id = excluded.conflict_group_id,
                expires_at = excluded.expires_at,
                access_count = excluded.access_count,
                last_used_at = excluded.last_used_at,
                updated_at = excluded.updated_at,
                category = excluded.category,
                origin = excluded.origin,
                durability = excluded.durability,
                confidence = excluded.confidence,
                revision = excluded.revision,
                source_observation_ids_json = excluded.source_observation_ids_json",
            params![
                record.id.as_str(),
                record.kind.as_str(),
                record.project_id.as_ref().map(ProjectId::as_str),
                record.title,
                record.content,
                record.content_sha256,
                record.source_ref,
                evidence_json,
                i64::from(record.pinned),
                record.conflict_group_id,
                record.expires_at,
                i64::from(record.access_count),
                record.last_used_at,
                record.created_at,
                record.updated_at,
                record.category.as_str(),
                record.origin.as_str(),
                record.durability.as_str(),
                f64::from(record.confidence),
                i64::from(record.revision),
                obs_ids_json,
            ],
        )
        .map_err(map_db_err)?;
    }
    for dup_id in &batch.delete_ids {
        let scope_opt: Option<Option<String>> = tx
            .query_row(
                "SELECT project_id FROM memories WHERE id = ?1",
                [dup_id.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_db_err)?;
        if let Some(pid_raw) = scope_opt {
            let scope_key = memory_scope_key(pid_raw.map(ProjectId::new).as_ref());
            tx.execute("DELETE FROM memories WHERE id = ?1", [dup_id.as_str()])
                .map_err(map_db_err)?;
            tx.execute(
                "DELETE FROM vector_entries WHERE id = ?1 AND scope_key = ?2",
                params![memory_vector_id(dup_id), scope_key],
            )
            .map_err(map_db_err)?;
        }
    }
    for (gid, ids) in &batch.conflict_groups {
        for id in ids {
            tx.execute(
                "UPDATE memories SET conflict_group_id = ?1 WHERE id = ?2",
                params![gid, id.as_str()],
            )
            .map_err(map_db_err)?;
        }
    }
    for obs_id in &batch.completed_observation_ids {
        tx.execute(
            "UPDATE memory_observations
             SET status = 'processed', processed_at = ?1, lease_expires_at = NULL, last_error = NULL
             WHERE id = ?2 AND worker_id = ?3 AND status = 'processing'",
            params![now, obs_id, worker_id],
        )
        .map_err(map_db_err)?;
    }
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_rebuild_memory_indexes(conn: &mut Connection) -> Result<usize, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "INSERT INTO memories_fts(memories_fts) VALUES('rebuild')",
        [],
    )
    .map_err(map_db_err)?;
    tx.execute(
        "INSERT INTO decision_history_fts(decision_history_fts) VALUES('rebuild')",
        [],
    )
    .map_err(map_db_err)?;
    let mem_count: i64 = tx
        .query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
        .map_err(map_db_err)?;
    let dec_count: i64 = tx
        .query_row("SELECT COUNT(*) FROM decision_history", [], |row| {
            row.get(0)
        })
        .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok((mem_count.max(0) as usize).saturating_add(dec_count.max(0) as usize))
}

impl ResearchRepository for SqliteStore {
    fn upsert_session(
        &self,
        record: ResearchSessionRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertResearchSession { record, reply })
                .await
        })
    }

    fn get_session<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Option<ResearchSessionRecord>, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::GetResearchSession { session_id, reply })
                .await
        })
    }

    fn list_sessions<'a>(
        &'a self,
        project_id: Option<&'a ProjectId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ResearchSessionRecord>, StorageError>> {
        let project_id = project_id.cloned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListResearchSessions {
                project_id,
                limit,
                reply,
            })
            .await
        })
    }

    fn delete_session<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::DeleteResearchSession { session_id, reply })
                .await
        })
    }

    fn upsert_source(
        &self,
        record: ResearchSourceRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.call(|reply| DbRequest::UpsertResearchSource { record, reply })
                .await
        })
    }

    fn list_sources<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Vec<ResearchSourceRecord>, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListResearchSources { session_id, reply })
                .await
        })
    }

    fn mark_source_claims_extracted<'a>(
        &'a self,
        source_id: &'a ResearchSourceId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let source_id = source_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::MarkResearchSourceClaimsExtracted { source_id, reply })
                .await
        })
    }

    fn replace_claims<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
        claims: Vec<ResearchClaimRecord>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ReplaceResearchClaims {
                session_id,
                claims,
                reply,
            })
            .await
        })
    }

    fn list_claims<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Vec<ResearchClaimRecord>, StorageError>> {
        let session_id = session_id.clone();
        Box::pin(async move {
            self.call(|reply| DbRequest::ListResearchClaims { session_id, reply })
                .await
        })
    }

    fn replace_source_chunks<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
        source_id: &'a ResearchSourceId,
        url: &'a str,
        title: &'a str,
        chunks: Vec<String>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let session_id = session_id.clone();
        let source_id = source_id.clone();
        let url = url.to_owned();
        let title = title.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::ReplaceResearchSourceChunks {
                session_id,
                source_id,
                url,
                title,
                chunks,
                reply,
            })
            .await
        })
    }

    fn search_chunks_fts<'a>(
        &'a self,
        session_id: &'a ResearchSessionId,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(ResearchSourceId, String, String, String)>, StorageError>> {
        let session_id = session_id.clone();
        let query = query.to_owned();
        Box::pin(async move {
            self.call(|reply| DbRequest::SearchResearchChunksFts {
                session_id,
                query,
                limit,
                reply,
            })
            .await
        })
    }
}

fn map_research_session_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ResearchSessionRecord> {
    let status_s: String = row.get(7)?;
    let stage_s: String = row.get(8)?;
    let retrieval_s: String = row.get(9)?;
    let sub_queries_json: String = row.get(10)?;
    let executed_queries_json: String = row.get(11)?;
    let pending_urls_json: String = row.get(12)?;
    let budget_json: String = row.get(13)?;
    let budget_used_json: String = row.get(14)?;
    let summary_json: String = row.get(17)?;

    Ok(ResearchSessionRecord {
        id: ResearchSessionId::new(row.get::<_, String>(0)?),
        project_id: row.get::<_, Option<String>>(1)?.map(ProjectId::new),
        conversation_id: row.get::<_, Option<String>>(2)?.map(ConversationId::new),
        job_id: row.get::<_, Option<String>>(3)?.map(BackgroundJobId::new),
        provider_id: ProviderId::new(row.get::<_, String>(4)?),
        model_id: ModelId::new(row.get::<_, String>(5)?),
        topic: row.get(6)?,
        status: status_s
            .parse::<ResearchSessionStatus>()
            .unwrap_or(ResearchSessionStatus::Failed),
        current_stage: stage_s
            .parse::<ResearchStage>()
            .unwrap_or(ResearchStage::Decompose),
        retrieval_mode: retrieval_s
            .parse::<RetrievalMode>()
            .unwrap_or(RetrievalMode::Fts5Only),
        sub_queries: serde_json::from_str(&sub_queries_json).unwrap_or_default(),
        executed_queries: serde_json::from_str(&executed_queries_json).unwrap_or_default(),
        pending_urls: serde_json::from_str(&pending_urls_json).unwrap_or_default(),
        budget: serde_json::from_str(&budget_json).unwrap_or_else(|_| ResearchBudget::default()),
        budget_used: serde_json::from_str(&budget_used_json).unwrap_or_default(),
        report_markdown: row.get(15)?,
        report_artifact_version_id: row
            .get::<_, Option<String>>(16)?
            .map(ArtifactVersionId::new),
        summary: serde_json::from_str(&summary_json).unwrap_or_else(|_| ResearchSummary::default()),
        error_message: row.get(18)?,
        created_at: row.get(19)?,
        updated_at: row.get(20)?,
        completed_at: row.get(21)?,
    })
}

const RESEARCH_SESSION_COLS: &str = "id, project_id, conversation_id, job_id, provider_id, model_id, topic, status, current_stage, retrieval_mode, sub_queries_json, executed_queries_json, pending_urls_json, budget_json, budget_used_json, report_markdown, report_artifact_version_id, summary_json, error_message, created_at, updated_at, completed_at";

fn handle_upsert_research_session(
    conn: &Connection,
    r: ResearchSessionRecord,
) -> Result<(), StorageError> {
    let sub_queries_json =
        serde_json::to_string(&r.sub_queries).map_err(|e| StorageError::Database(e.to_string()))?;
    let executed_queries_json = serde_json::to_string(&r.executed_queries)
        .map_err(|e| StorageError::Database(e.to_string()))?;
    let pending_urls_json = serde_json::to_string(&r.pending_urls)
        .map_err(|e| StorageError::Database(e.to_string()))?;
    let budget_json =
        serde_json::to_string(&r.budget).map_err(|e| StorageError::Database(e.to_string()))?;
    let budget_used_json =
        serde_json::to_string(&r.budget_used).map_err(|e| StorageError::Database(e.to_string()))?;
    let summary_json =
        serde_json::to_string(&r.summary).map_err(|e| StorageError::Database(e.to_string()))?;

    conn.execute(
        "INSERT INTO research_sessions (
            id, project_id, conversation_id, job_id, provider_id, model_id, topic, status,
            current_stage, retrieval_mode, sub_queries_json, executed_queries_json,
            pending_urls_json, budget_json, budget_used_json, report_markdown,
            report_artifact_version_id, summary_json, error_message, created_at, updated_at,
            completed_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
         ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            conversation_id = excluded.conversation_id,
            job_id = excluded.job_id,
            provider_id = excluded.provider_id,
            model_id = excluded.model_id,
            topic = excluded.topic,
            status = excluded.status,
            current_stage = excluded.current_stage,
            retrieval_mode = excluded.retrieval_mode,
            sub_queries_json = excluded.sub_queries_json,
            executed_queries_json = excluded.executed_queries_json,
            pending_urls_json = excluded.pending_urls_json,
            budget_json = excluded.budget_json,
            budget_used_json = excluded.budget_used_json,
            report_markdown = excluded.report_markdown,
            report_artifact_version_id = excluded.report_artifact_version_id,
            summary_json = excluded.summary_json,
            error_message = excluded.error_message,
            updated_at = excluded.updated_at,
            completed_at = excluded.completed_at",
        params![
            r.id.as_str(),
            r.project_id.as_ref().map(ProjectId::as_str),
            r.conversation_id.as_ref().map(ConversationId::as_str),
            r.job_id.as_ref().map(BackgroundJobId::as_str),
            r.provider_id.as_str(),
            r.model_id.as_str(),
            r.topic,
            r.status.as_str(),
            r.current_stage.as_str(),
            r.retrieval_mode.as_str(),
            sub_queries_json,
            executed_queries_json,
            pending_urls_json,
            budget_json,
            budget_used_json,
            r.report_markdown,
            r.report_artifact_version_id
                .as_ref()
                .map(ArtifactVersionId::as_str),
            summary_json,
            r.error_message,
            r.created_at,
            r.updated_at,
            r.completed_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_get_research_session(
    conn: &Connection,
    session_id: &ResearchSessionId,
) -> Result<Option<ResearchSessionRecord>, StorageError> {
    let sql = format!("SELECT {RESEARCH_SESSION_COLS} FROM research_sessions WHERE id = ?1");
    conn.query_row(&sql, [session_id.as_str()], map_research_session_row)
        .optional()
        .map_err(map_db_err)
}

fn handle_list_research_sessions(
    conn: &Connection,
    project_id: Option<&ProjectId>,
    limit: usize,
) -> Result<Vec<ResearchSessionRecord>, StorageError> {
    let limit = i64::try_from(limit.clamp(1, 200)).unwrap_or(50);
    if let Some(pid) = project_id {
        let sql = format!(
            "SELECT {RESEARCH_SESSION_COLS} FROM research_sessions WHERE project_id = ?1 ORDER BY updated_at DESC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql).map_err(map_db_err)?;
        let rows = stmt
            .query_map(params![pid.as_str(), limit], map_research_session_row)
            .map_err(map_db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
    } else {
        let sql = format!(
            "SELECT {RESEARCH_SESSION_COLS} FROM research_sessions ORDER BY updated_at DESC LIMIT ?1"
        );
        let mut stmt = conn.prepare(&sql).map_err(map_db_err)?;
        let rows = stmt
            .query_map(params![limit], map_research_session_row)
            .map_err(map_db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
    }
}

fn handle_delete_research_session(
    conn: &mut Connection,
    session_id: &ResearchSessionId,
) -> Result<bool, StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM research_chunks_fts WHERE session_id = ?1",
        [session_id.as_str()],
    )
    .map_err(map_db_err)?;
    let deleted = tx
        .execute(
            "DELETE FROM research_sessions WHERE id = ?1",
            [session_id.as_str()],
        )
        .map_err(map_db_err)?;
    tx.commit().map_err(map_db_err)?;
    Ok(deleted > 0)
}

fn handle_upsert_research_source(
    conn: &Connection,
    s: ResearchSourceRecord,
) -> Result<(), StorageError> {
    conn.execute(
        "INSERT INTO research_sources (
            id, session_id, url, final_url, title, snippet, query, content_sha256,
            extracted_text, truncated, claims_extracted, fetched_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(session_id, url) DO UPDATE SET
            final_url = excluded.final_url,
            title = excluded.title,
            snippet = excluded.snippet,
            query = excluded.query,
            content_sha256 = excluded.content_sha256,
            extracted_text = excluded.extracted_text,
            truncated = excluded.truncated,
            fetched_at = excluded.fetched_at",
        params![
            s.id.as_str(),
            s.session_id.as_str(),
            s.url,
            s.final_url,
            s.title,
            s.snippet,
            s.query,
            s.content_sha256,
            s.extracted_text,
            i64::from(s.truncated),
            i64::from(s.claims_extracted),
            s.fetched_at,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_list_research_sources(
    conn: &Connection,
    session_id: &ResearchSessionId,
) -> Result<Vec<ResearchSourceRecord>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, session_id, url, final_url, title, snippet, query, content_sha256,
                    extracted_text, truncated, claims_extracted, fetched_at
             FROM research_sources
             WHERE session_id = ?1
             ORDER BY fetched_at ASC, id ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([session_id.as_str()], |row| {
            Ok(ResearchSourceRecord {
                id: ResearchSourceId::new(row.get::<_, String>(0)?),
                session_id: ResearchSessionId::new(row.get::<_, String>(1)?),
                url: row.get(2)?,
                final_url: row.get(3)?,
                title: row.get(4)?,
                snippet: row.get(5)?,
                query: row.get(6)?,
                content_sha256: row.get(7)?,
                extracted_text: row.get(8)?,
                truncated: row.get::<_, i64>(9)? != 0,
                claims_extracted: row.get::<_, i64>(10)? != 0,
                fetched_at: row.get(11)?,
            })
        })
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}

fn handle_mark_research_source_claims_extracted(
    conn: &Connection,
    source_id: &ResearchSourceId,
) -> Result<(), StorageError> {
    conn.execute(
        "UPDATE research_sources SET claims_extracted = 1 WHERE id = ?1",
        [source_id.as_str()],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn handle_replace_research_claims(
    conn: &mut Connection,
    session_id: &ResearchSessionId,
    claims: Vec<ResearchClaimRecord>,
) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM research_claims WHERE session_id = ?1",
        [session_id.as_str()],
    )
    .map_err(map_db_err)?;
    for c in claims {
        let citations_json = serde_json::to_string(&c.citations)
            .map_err(|e| StorageError::Database(e.to_string()))?;
        let contra_json = serde_json::to_string(&c.contradicting_source_ids)
            .map_err(|e| StorageError::Database(e.to_string()))?;
        tx.execute(
            "INSERT INTO research_claims (
                id, session_id, claim_text, verification_status, confidence,
                citations_json, contradicting_source_ids_json, notes, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                c.id.as_str(),
                c.session_id.as_str(),
                c.claim_text,
                c.verification_status.as_str(),
                c.confidence.as_str(),
                citations_json,
                contra_json,
                c.notes,
                c.created_at,
            ],
        )
        .map_err(map_db_err)?;
    }
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_list_research_claims(
    conn: &Connection,
    session_id: &ResearchSessionId,
) -> Result<Vec<ResearchClaimRecord>, StorageError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, session_id, claim_text, verification_status, confidence,
                    citations_json, contradicting_source_ids_json, notes, created_at
             FROM research_claims
             WHERE session_id = ?1
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map([session_id.as_str()], |row| {
            let status_s: String = row.get(3)?;
            let conf_s: String = row.get(4)?;
            let citations_json: String = row.get(5)?;
            let contra_json: String = row.get(6)?;
            let citations: Vec<ClaimCitation> =
                serde_json::from_str(&citations_json).unwrap_or_default();
            let contradicting_source_ids: Vec<ResearchSourceId> =
                serde_json::from_str(&contra_json).unwrap_or_default();
            Ok(ResearchClaimRecord {
                id: ResearchClaimId::new(row.get::<_, String>(0)?),
                session_id: ResearchSessionId::new(row.get::<_, String>(1)?),
                claim_text: row.get(2)?,
                verification_status: status_s
                    .parse::<ClaimVerificationStatus>()
                    .unwrap_or(ClaimVerificationStatus::Unsupported),
                confidence: conf_s
                    .parse::<ConfidenceLevel>()
                    .unwrap_or(ConfidenceLevel::Low),
                citations,
                contradicting_source_ids,
                notes: row.get(7)?,
                created_at: row.get(8)?,
            })
        })
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}

fn handle_replace_research_source_chunks(
    conn: &mut Connection,
    session_id: &ResearchSessionId,
    source_id: &ResearchSourceId,
    url: &str,
    title: &str,
    chunks: Vec<String>,
) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute(
        "DELETE FROM research_chunks_fts WHERE session_id = ?1 AND source_id = ?2",
        params![session_id.as_str(), source_id.as_str()],
    )
    .map_err(map_db_err)?;
    for chunk in chunks {
        tx.execute(
            "INSERT INTO research_chunks_fts (session_id, source_id, url, title, content)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id.as_str(), source_id.as_str(), url, title, chunk],
        )
        .map_err(map_db_err)?;
    }
    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn handle_search_research_chunks_fts(
    conn: &Connection,
    session_id: &ResearchSessionId,
    query: &str,
    limit: usize,
) -> Result<Vec<(ResearchSourceId, String, String, String)>, StorageError> {
    let Some(fts_q) = sanitize_fts5_query(query) else {
        return Ok(Vec::new());
    };
    let limit = i64::try_from(limit.clamp(1, 50)).unwrap_or(8);
    let mut stmt = conn
        .prepare(
            "SELECT source_id, url, title, content
             FROM research_chunks_fts
             WHERE session_id = ?1 AND research_chunks_fts MATCH ?2
             ORDER BY rank
             LIMIT ?3",
        )
        .map_err(map_db_err)?;
    let rows = stmt
        .query_map(params![session_id.as_str(), fts_q, limit], |row| {
            Ok((
                ResearchSourceId::new(row.get::<_, String>(0)?),
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(map_db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)
}
