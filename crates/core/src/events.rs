//! Split command, reliable control-event, and ordered stream-delta coalescing contracts.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc};

use crate::activity::AgentEvent;
use crate::context::ContextAssemblyReport;
use crate::domain::{
    AppSettings, AssistantId, AssistantProfile, BackgroundJobId, BackgroundJobRecord, ChatMessage,
    ConversationId, ConversationRecord, ConversationSummary, DownloadAction, DownloadInfo,
    ExportFormat, HostHardwareProfile, ImageAttachment, ImportSummary, InferenceStats, LoadOptions,
    ManagedRuntimeStatus, McpServerConfig, McpServerId, McpServerStatus, Message,
    MessageBranchInfo, MessageId, ModelId, ModelInfo, ModelListFilter, ModelLoadOptions,
    ModelLoadState, ModelServerOptions, ModelUserSettings, PendingToolApproval, ProjectFileId,
    ProjectFileRecord, ProjectId, ProjectRecord, PromptTemplateId, PromptTemplateRecord,
    ProviderConfig, ProviderId, ProviderStatus, PullProgressEvent, PullRequest, PullVariantsInfo,
    SamplingParams, SearchHit, SkillId, SkillRecord, SkillScope, SkillWriteRequest, StagedEdit,
    StagedEditId, StagedImageInput, SystemInfo, SystemStats, ToolApprovalDecision,
    ToolApprovalMode,
};
use crate::error::CoreError;
use crate::goal_integrity::{DriftReport, ExecutionPlanProposal, GoalContract, OmissionReport};
use crate::harness::HarnessId;
use crate::permissions::PermissionAuditEvent;
use crate::plan_mode::{ExecutionPlan, PlanId, PlanOperationClass, PlanStepItem};
use crate::resources::{
    ArtifactVersionId, ArtifactVersionRecord, Resource, ResourceId, ResourcePreviewPayload,
};

/// Bounded capacity for UI-to-core [`AppCommand`] messages.
pub const COMMAND_CHANNEL_CAPACITY: usize = 64;

/// Bounded capacity for reliable core-to-UI [`ControlEvent`] messages.
pub const CONTROL_CHANNEL_CAPACITY: usize = 256;

/// Maximum repaint throttle interval (~60 Hz) for coalesced streaming deltas.
pub const DEFAULT_REPAINT_INTERVAL: Duration = Duration::from_millis(16);

/// Standardized typed lifecycle hook events across Kestrel's single Agent Loop (`Task 96410 §3D`).
///
/// State-mutating events (checkpoints, approvals, tool results, plan versions) persist to SQLite;
/// high-frequency UI streaming/progress updates broadcast in memory over [`AgentEventBroadcastBus`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleHookEvent {
    BeforeModelRequest {
        conversation_id: ConversationId,
        harness: HarnessId,
        active_tool_count: usize,
        estimated_prompt_tokens: usize,
    },
    AfterModelResponse {
        conversation_id: ConversationId,
        tool_call_count: usize,
        stripped_markers: usize,
    },
    BeforeToolExecution {
        conversation_id: ConversationId,
        tool_call_id: String,
        tool_name: String,
    },
    AfterToolExecution {
        conversation_id: ConversationId,
        tool_call_id: String,
        tool_name: String,
        succeeded: bool,
        elapsed_ms: u64,
    },
    OnContextCompaction {
        conversation_id: ConversationId,
        before_tokens: usize,
        after_tokens: usize,
    },
    OnExecutionCheckpoint {
        conversation_id: ConversationId,
        plan_revision: u32,
        completed_steps: usize,
        total_steps: usize,
    },
    OnTaskVerification {
        conversation_id: ConversationId,
        task_id: String,
        verified: bool,
    },
    OnExecutionRecovery {
        conversation_id: ConversationId,
        strategy: String,
        attempt: u32,
    },
}

/// Lightweight in-memory `tokio::sync::broadcast` bus separating live UI/observer hooks
/// from durable SQLite state-mutation persistence (`Task 96410 §3D`).
#[derive(Clone, Debug)]
pub struct AgentEventBroadcastBus {
    tx: broadcast::Sender<LifecycleHookEvent>,
}

impl Default for AgentEventBroadcastBus {
    fn default() -> Self {
        Self::new(256)
    }
}

impl AgentEventBroadcastBus {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self { tx }
    }

    pub fn publish(&self, event: LifecycleHookEvent) {
        // Non-blocking best-effort broadcast; never stalls the runtime when no UI subscriber is attached.
        let _ = self.tx.send(event);
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<LifecycleHookEvent> {
        self.tx.subscribe()
    }
}
/// One observable step in the lifecycle of an assistant tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolActivityPhase {
    Requested,
    AwaitingApproval,
    Running,
    Completed,
    Denied,
    Failed,
}

/// Wakeup signal implemented by the UI host to schedule an event-driven repaint.
pub trait RepaintSignal: Send + Sync {
    /// Requests the host UI to run a frame on its next event-loop tick.
    fn request_repaint(&self);

    /// Requests a delayed wakeup after `delay` (e.g. when a streaming delta is throttled).
    fn request_repaint_after(&self, _delay: Duration) {}
}

/// Secret mutation accompanying [`AppCommand::SaveProvider`].
///
/// Implements a redacted [`fmt::Debug`] so raw credentials never leak into logs.
#[derive(Clone, PartialEq, Eq)]
pub enum ProviderSecretUpdate {
    /// Keep any existing keyring/env/session credential untouched.
    Unchanged,
    /// Store `secret` in the OS keyring under `key` and persist `keyring:<key>`.
    StoreKeyring { key: String, secret: String },
    /// Reference an environment variable (`env:<VAR_NAME>`) without storing a secret.
    SetEnvVar(String),
    /// Hold `secret` strictly in process memory for the current session only.
    SetSessionOnly(String),
    /// Remove any configured secret reference and clear keyring/session state.
    Clear,
}

impl fmt::Debug for ProviderSecretUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unchanged => f.write_str("ProviderSecretUpdate::Unchanged"),
            Self::StoreKeyring { key, .. } => f
                .debug_struct("ProviderSecretUpdate::StoreKeyring")
                .field("key", key)
                .field("secret", &"<redacted>")
                .finish(),
            Self::SetEnvVar(var) => f
                .debug_tuple("ProviderSecretUpdate::SetEnvVar")
                .field(var)
                .finish(),
            Self::SetSessionOnly(_) => f
                .debug_tuple("ProviderSecretUpdate::SetSessionOnly")
                .field(&"<redacted>")
                .finish(),
            Self::Clear => f.write_str("ProviderSecretUpdate::Clear"),
        }
    }
}

/// Commands dispatched from the UI thread or application lifecycle host to `AppCore`.
#[derive(Debug, Clone, PartialEq)]
pub enum AppCommand {
    /// Loads initial settings, conversation summaries, and provider configs on startup.
    LoadInitialState,
    /// Validates and persists updated application settings.
    UpdateSettings(AppSettings),
    /// Resets `settings.toml` preferences to `AppSettings::default()`.
    ResetSettings,
    /// Validates, stores any API key strictly in OS keyring / env ref, persists `AppSettings.web_search_config`,
    /// and hot-swaps the active web search provider.
    SaveWebSearchConfig {
        config: crate::web_tools::WebSearchConfig,
        secret: ProviderSecretUpdate,
    },
    /// Clears `AppSettings.web_search_config`, removes any stored keyring secret, and restores default search.
    ResetWebSearchConfig,
    /// Probes live health and loaded-model residency for a configured provider.
    ProbeProvider { provider_id: ProviderId },
    /// Refreshes installed or catalog model entries for a configured provider.
    RefreshModels {
        provider_id: ProviderId,
        filter: ModelListFilter,
    },
    /// Explicitly loads a model on a lifecycle-capable provider.
    LoadModel {
        provider_id: ProviderId,
        model_id: ModelId,
        options: LoadOptions,
    },
    /// Explicitly unloads one model (or all models when `None`) on a lifecycle-capable provider.
    UnloadModel {
        provider_id: ProviderId,
        model_id: Option<ModelId>,
    },
    /// Serialized unload followed by load on a lifecycle-capable provider (e.g. after saving options).
    ReloadModel {
        provider_id: ProviderId,
        model_id: ModelId,
        options: LoadOptions,
    },
    /// Starts a streaming quick-inference prompt on a provider and model.
    SendQuickPrompt {
        conversation_id: ConversationId,
        provider_id: ProviderId,
        model_id: ModelId,
        prompt: String,
    },
    /// Creates a new persisted empty conversation and loads it as active.
    CreateConversation {
        provider_id: Option<ProviderId>,
        model_id: Option<ModelId>,
    },
    /// Hydrates a persisted conversation record and its active message branch.
    LoadConversation { conversation_id: ConversationId },
    /// Renames an existing conversation and updates `search_fts`.
    RenameConversation {
        conversation_id: ConversationId,
        title: String,
    },
    /// Deletes a conversation, its message tree, and all corresponding `search_fts` rows.
    DeleteConversation { conversation_id: ConversationId },
    /// Updates per-conversation model binding, system prompt, and sampling overrides.
    UpdateConversationConfig {
        conversation_id: ConversationId,
        provider_id: Option<ProviderId>,
        model_id: Option<ModelId>,
        system_prompt: String,
        params: SamplingParams,
    },
    /// Persists a user message (lazily creating & auto-titling the conversation when `None`)
    /// and streams the assistant reply with 2 s / 2 KiB SQLite checkpoints.
    SendMessage {
        conversation_id: Option<ConversationId>,
        provider_id: ProviderId,
        model_id: ModelId,
        content: String,
    },
    /// Sends a user message with optional staged attachments (images and/or documents) and optional
    /// lazy assistant/project binding on the first turn (`conversation_id: None`).
    /// Images are gated by `supports_vision == Supported`; text/code/PDF documents work on all models.
    SendMessageWithImages {
        conversation_id: Option<ConversationId>,
        provider_id: ProviderId,
        model_id: ModelId,
        assistant_id: Option<AssistantId>,
        project_id: Option<ProjectId>,
        content: String,
        images: Vec<StagedImageInput>,
    },
    /// Opens the native OS multi-file picker asynchronously to select one or more attachments.
    OpenAttachmentPicker { allow_images: bool },
    /// Checks the OS clipboard off-thread for copied files (`text/uri-list`) or raster images.
    PasteClipboardAttachments { allow_images: bool },
    /// Non-destructively edits a message (creates a sibling under the same `parent_id`).
    /// Editing a user message re-runs generation; editing an assistant message saves without re-running.
    EditMessage {
        conversation_id: ConversationId,
        message_id: MessageId,
        new_content: String,
    },
    /// Creates a non-destructive assistant sibling under the target assistant message's parent
    /// and streams a fresh reply.
    RegenerateMessage {
        conversation_id: ConversationId,
        message_id: MessageId,
    },
    /// Deletes a message and its downstream subtree transactionally and reloads the active branch.
    DeleteMessage {
        conversation_id: ConversationId,
        message_id: MessageId,
    },
    /// Capability-gated continuation of a `stopped` assistant message via assistant-prefill.
    ContinueMessage {
        conversation_id: ConversationId,
        message_id: MessageId,
    },
    /// Switches the active branch of a persisted conversation to the latest leaf under `target_message_id`.
    SwitchMessageBranch {
        conversation_id: ConversationId,
        target_message_id: MessageId,
    },
    /// Executes an FTS5 search over persisted conversations and messages for Quick Search (`Ctrl+K`).
    SearchConversations {
        request_id: u64,
        query: String,
        limit: usize,
    },
    /// Streams an ephemeral (memory-only) chat turn without writing to SQLite or `search_fts`.
    SendEphemeralMessage {
        conversation_id: ConversationId,
        assistant_message_id: MessageId,
        provider_id: ProviderId,
        model_id: ModelId,
        history: Vec<ChatMessage>,
        system_prompt: String,
        params: SamplingParams,
    },
    /// Cancels an active generation stream for `conversation_id`.
    CancelGeneration { conversation_id: ConversationId },
    /// Validates, persists, and rebuilds an updated provider configuration (preserving secrets).
    UpdateProviderConfig(ProviderConfig),
    /// Atomically validates, updates zero-disk secret state, persists, and rebuilds a provider.
    SaveProvider {
        config: ProviderConfig,
        secret_update: ProviderSecretUpdate,
    },
    /// Deletes a custom provider, cleans up keyring/session secrets, and cascades model settings.
    DeleteProvider { provider_id: ProviderId },
    /// Starts a streaming model download via a catalog-capable provider (`POST /pull`).
    PullModel {
        provider_id: ProviderId,
        request: PullRequest,
    },
    /// Inspects installable variants of a Hugging Face / ModelScope repository (`GET /pull/variants`).
    InspectPullVariants {
        provider_id: ProviderId,
        repo_or_url: String,
        source: Option<String>,
    },
    /// Cancels an active model download for `(provider_id, model_id)`.
    CancelPull {
        provider_id: ProviderId,
        model_id: ModelId,
    },
    /// Issues pause/resume/cancel against a server-tracked download ID (`/downloads/control`).
    ControlDownload {
        provider_id: ProviderId,
        download_id: String,
        action: DownloadAction,
    },
    /// Deletes a downloaded model after explicit user confirmation (`confirm == true`).
    DeleteModel {
        provider_id: ProviderId,
        model_id: ModelId,
        confirm: bool,
    },
    /// Fetches server-side model options and persisted SQLite `model_user_settings`.
    LoadModelOptions {
        provider_id: ProviderId,
        model_id: ModelId,
    },
    /// Persists server-side `ModelLoadOptions` (when supported) and SQLite `ModelUserSettings`.
    SaveModelOptions {
        provider_id: ProviderId,
        model_id: ModelId,
        server_options: Option<ModelLoadOptions>,
        user_settings: ModelUserSettings,
    },
    /// Fetches host hardware/recipe/backend inventory via `HardwareTelemetry::system_info`.
    FetchSystemInfo { provider_id: ProviderId },
    /// Starts (when `visible == true`) or immediately cancels (`visible == false`) the 5 s
    /// visible-only `/system-stats` telemetry poller.
    SetHardwareTelemetryVisible {
        provider_id: Option<ProviderId>,
        visible: bool,
    },
    /// Validates and persists a reusable named assistant profile.
    UpsertAssistant(AssistantProfile),
    /// Deletes an assistant profile and detaches it from referencing conversations.
    DeleteAssistant { assistant_id: AssistantId },
    /// Creates a new persisted conversation optionally bound to a reusable assistant profile.
    CreateConversationWithAssistant {
        assistant_id: Option<AssistantId>,
        provider_id: Option<ProviderId>,
        model_id: Option<ModelId>,
    },
    /// Binds or clears the assistant profile on an existing persisted conversation.
    SetConversationAssistant {
        conversation_id: ConversationId,
        assistant_id: Option<AssistantId>,
    },
    /// Exports a single conversation to Markdown or JSON, optionally saving atomically to `target_path`.
    ExportConversation {
        conversation_id: ConversationId,
        format: ExportFormat,
        target_path: Option<PathBuf>,
    },
    /// Exports all persisted assistants and full-tree conversations (zero secrets) to `target_path`.
    ExportAllBackup { target_path: PathBuf },
    /// Validates and atomically imports a `KestrelBackupV1` JSON file from disk.
    ImportBackupFromPath { path: PathBuf },
    /// Validates and atomically imports a `KestrelBackupV1` JSON payload string.
    ImportBackupJson { json: String },
    /// Validates and persists an MCP server configuration.
    UpsertMcpServer(McpServerConfig),
    /// Deletes an MCP server configuration and disconnects any active session.
    DeleteMcpServer { server_id: McpServerId },
    /// Connects (or reconnects) to an MCP server and refreshes its discovered tools.
    ConnectMcpServer { server_id: McpServerId },
    /// Disconnects a running MCP server session cleanly.
    DisconnectMcpServer { server_id: McpServerId },
    /// Explicit user approval or denial for a pending MCP tool call.
    RespondToolApproval {
        approval_id: String,
        decision: ToolApprovalDecision,
    },
    /// Validates and persists a workspace project (`projects` table).
    UpsertProject(ProjectRecord),
    /// Archives or unarchives an existing workspace project.
    ArchiveProject {
        project_id: ProjectId,
        archived: bool,
    },
    /// Deletes a workspace project and its shared files (preserving detached conversations).
    DeleteProject { project_id: ProjectId },
    /// Creates a new persisted conversation optionally bound to `project_id`.
    CreateConversationInProject {
        project_id: Option<ProjectId>,
        provider_id: Option<ProviderId>,
        model_id: Option<ModelId>,
    },
    /// Moves or unassigns a conversation to/from a workspace project.
    AssignConversationProject {
        conversation_id: ConversationId,
        project_id: Option<ProjectId>,
    },
    /// Archives or unarchives a persisted conversation.
    ArchiveConversation {
        conversation_id: ConversationId,
        archived: bool,
    },
    /// Forks a persisted conversation from `message_id` into an independent new session.
    ForkConversationFromMessage {
        conversation_id: ConversationId,
        message_id: MessageId,
    },
    /// Loads the shared file list for `project_id`.
    LoadProjectFiles { project_id: ProjectId },
    /// Lists workspace entries below `relative_path` for the selected project.
    BrowseWorkspace {
        project_id: ProjectId,
        relative_path: String,
    },
    /// Reads one bounded UTF-8 workspace file for the selected project.
    ReadWorkspaceFile {
        project_id: ProjectId,
        relative_path: String,
    },
    /// Stores and indexes a shared file for `project_id` in a cancellable background job.
    AddProjectFile {
        project_id: ProjectId,
        file: StagedImageInput,
    },
    /// Removes a shared project file and its indexed FTS5 chunks.
    DeleteProjectFile {
        project_id: ProjectId,
        file_id: ProjectFileId,
    },
    /// Requests cancellation of an active background job.
    CancelBackgroundJob { job_id: BackgroundJobId },
    /// Reloads discovered Agent Skills for global + optional active project scope.
    ReloadSkills { project_id: Option<ProjectId> },
    /// Creates or updates a `SKILL.md` file in global or active project scope.
    SaveSkill(SkillWriteRequest),
    /// Installs an external Agent Skill directory into global or active project scope.
    InstallSkillFromDir {
        source_dir: PathBuf,
        scope: SkillScope,
    },
    /// Enables or disables an individual discovered skill.
    SetSkillEnabled { skill_id: SkillId, enabled: bool },
    /// Deletes a skill directory from global or active project scope.
    DeleteSkill { scope: SkillScope, slug: String },
    /// Reads an auxiliary reference file belonging to a discovered skill.
    LoadSkillReference { skill_id: SkillId, rel_path: String },
    /// Validates and persists a reusable parameterized Prompt Template.
    UpsertPromptTemplate(PromptTemplateRecord),
    /// Deletes a persisted Prompt Template.
    DeletePromptTemplate { template_id: PromptTemplateId },
    /// Accepts and applies a pending Coding Agent [`StagedEdit`] to disk after diff review.
    ApplyStagedEdit { edit_id: StagedEditId },
    /// Rejects a pending Coding Agent [`StagedEdit`] without modifying disk.
    RejectStagedEdit { edit_id: StagedEditId },
    /// Accepts (`accept = true`, applying immediately to disk) or rejects (`accept = false`) one
    /// diff hunk of a pending [`StagedEdit`].
    ApplyStagedHunk {
        edit_id: StagedEditId,
        hunk_index: usize,
        accept: bool,
    },
    /// Accepts and applies all currently pending [`StagedEdit`]s (scoped to `project_id` if set).
    AcceptAllStagedEdits { project_id: Option<ProjectId> },
    /// Rejects all currently pending [`StagedEdit`]s (scoped to `project_id` if set).
    RejectAllStagedEdits { project_id: Option<ProjectId> },
    /// Rolls back a previously applied [`StagedEdit`] to its pre-apply backup content.
    RollbackStagedEdit { edit_id: StagedEditId },
    /// Updates the approval mode either app-wide (`project_id: None`) or for a specific project.
    /// Enabling `ToolApprovalMode::FullAccess` requires `confirmed_full_access == true`.
    SetApprovalMode {
        project_id: Option<ProjectId>,
        mode: ToolApprovalMode,
        confirmed_full_access: bool,
    },
    /// Selects an explicit execution harness (`Chat`, `Code`, `Work`, `Research`) or `None` for Auto routing.
    SetHarnessMode {
        conversation_id: ConversationId,
        harness: Option<HarnessId>,
    },
    /// Loads recent permission audit records for inspection (surfaced in Advanced Mode).
    LoadPermissionAudit {
        project_id: Option<ProjectId>,
        limit: usize,
    },
    /// Opens the native OS folder chooser off the UI thread for selecting a Project working folder.
    OpenProjectFolderPicker,
    /// Opens an `http://` or `https://` URL in the user's default browser off the UI thread.
    OpenExternalUrl { url: String },
    /// Opens a workspace file or generated artifact with the OS default application off the UI thread.
    OpenResourceExternal {
        resource_id: crate::resources::ResourceId,
    },
    /// Opens a workspace-relative file (e.g. a Work artifact or staged edit) with the OS default app.
    OpenWorkspaceFileExternal {
        project_id: Option<ProjectId>,
        conversation_id: Option<ConversationId>,
        rel_path: String,
    },
    /// Ensures the internally managed local inference runtime is started and healthy (`M10.5`).
    EnsureManagedRuntime,
    /// Restarts the internally managed local inference runtime for error recovery (`M10.5`).
    RestartManagedRuntime,
    /// 1-click starter model workflow: downloads `model_id`, refreshes installed models, and loads it (`M10.5`).
    InstallStarterModel {
        provider_id: ProviderId,
        model_id: ModelId,
    },
    /// Persists or updates the anchored [`GoalContract`] for a conversation (`M10.6a`).
    SetGoalContract(GoalContract),
    /// Toggles Plan Mode (user-gated execution before mutating actions) on a conversation (`M10.6a`).
    SetGoalPlanMode {
        conversation_id: ConversationId,
        enabled: bool,
    },
    /// Sets whether the next newly created conversation should start with Plan Mode enabled.
    SetPendingPlanMode { enabled: bool },
    /// Proposes a structured Plan Mode execution plan awaiting user approval (`M10.6a`).
    ProposeGoalPlan {
        conversation_id: ConversationId,
        plan: ExecutionPlanProposal,
    },
    /// Approves the pending Plan Mode execution plan and unlocks execution (`M10.6a`).
    ApproveGoalPlan { conversation_id: ConversationId },
    /// Rejects the pending Plan Mode execution plan (`M10.6a`).
    RejectGoalPlan {
        conversation_id: ConversationId,
        reason: Option<String>,
    },
    /// Performs a controlled temporary goal switch with an explicit return condition (`M10.6a`).
    SwitchGoalSubGoal {
        conversation_id: ConversationId,
        title: String,
        return_condition: String,
    },
    /// Returns from the active temporary sub-goal back to the primary objective (`M10.6a`).
    ReturnGoalSubGoal {
        conversation_id: ConversationId,
        evidence: String,
    },
    /// Runs deterministic omission verification and completes the conversation's Goal Contract (`M10.6a`).
    CompleteGoalContract { conversation_id: ConversationId },
    /// Removes the anchored Goal Contract from a conversation (`M10.6a`).
    ClearGoalContract { conversation_id: ConversationId },
    /// Resolves and opens a registered [`Resource`] in the integrated read-only Workspace Panel preview.
    OpenResourcePreview {
        resource_id: ResourceId,
        source_message_id: Option<MessageId>,
    },
    /// Creates or persists a structured Plan Mode [`ExecutionPlan`].
    UpsertExecutionPlan { plan: ExecutionPlan },
    /// Edits one step of an [`ExecutionPlan`] (automatically invalidating approval if material).
    EditPlanStep {
        plan_id: PlanId,
        step_id: String,
        title: String,
        short_description: String,
        operation_class: Option<PlanOperationClass>,
    },
    /// Appends a new step to an [`ExecutionPlan`].
    AddPlanStep { plan_id: PlanId, step: PlanStepItem },
    /// Removes a step from an [`ExecutionPlan`] when no other step depends on it.
    RemovePlanStep { plan_id: PlanId, step_id: String },
    /// Reorders an independent step inside an [`ExecutionPlan`] while preserving dependencies.
    ReorderPlanStep {
        plan_id: PlanId,
        step_id: String,
        new_index: usize,
    },
    /// Submits a user answer for a Plan Mode clarification question.
    AnswerPlanClarification {
        plan_id: PlanId,
        question_id: String,
        answer: String,
    },
    /// Adds a new requirement/constraint to an existing [`ExecutionPlan`] without losing steps.
    AddPlanRequirement {
        plan_id: PlanId,
        requirement: String,
    },
    /// Approves a specific validated revision of an [`ExecutionPlan`] and enables execution.
    ApproveExecutionPlan {
        plan_id: PlanId,
        expected_revision: u32,
    },
    /// Rejects or cancels an [`ExecutionPlan`].
    RejectExecutionPlan {
        plan_id: PlanId,
        reason: Option<String>,
    },
    /// Pauses an actively executing [`ExecutionPlan`].
    PauseExecutionPlan { plan_id: PlanId },
    /// Safely resumes a paused or recovered [`ExecutionPlan`] from its last valid checkpoint.
    ResumeExecutionPlan { plan_id: PlanId },
    /// Lists persisted artifact version history records for `project_id` (`M11`).
    ListProjectArtifactVersions { project_id: ProjectId },
    /// Marks a generated/modified artifact version as explicitly accepted by the user (`M11`).
    AcceptArtifactVersion { version_id: ArtifactVersionId },
    /// Marks a generated/modified artifact version as rejected by the user (`M11`).
    RejectArtifactVersion { version_id: ArtifactVersionId },
    /// Computes a structural or textual comparison between two artifact versions (`M11`).
    CompareArtifactVersions {
        project_id: ProjectId,
        base_version_id: ArtifactVersionId,
        target_version_id: ArtifactVersionId,
    },
    /// Exports a validated artifact version to `target_path` inside the authorized project scope (`M11`).
    ExportArtifactVersion {
        version_id: ArtifactVersionId,
        target_rel_path: String,
        target_format: String,
    },
    /// Loads all persisted Study Notebooks (`SourceScope`, progress, and due flashcards) for `Learn Home` (`Task 97210`).
    LoadLearnNotebooks,
    /// Dispatches a typed [`crate::learn::LearnHomeAction`] off the UI thread (`Task 97210`).
    DispatchLearnHomeAction(crate::learn::LearnHomeAction),
    /// Persists a generated or updated Study Notebook (`SourceScope`, progress, flashcards, and plan DAG).
    SaveLearnNotebook {
        scope: crate::learn::SourceScope,
        node_meta: Vec<crate::learn::LearnNodeMeta>,
        flashcards: Vec<crate::learn::Flashcard>,
        plan: crate::plan_mode::ExecutionPlan,
    },
    /// Persists an SM-2 flashcard review rating deterministically in SQLite.
    ReviewLearnFlashcard { card: crate::learn::Flashcard },
    /// Persists updated mastery progress for a lesson node and unlocked prerequisites.
    UpdateLearnProgress {
        plan_id: crate::plan_mode::PlanId,
        node_meta: Vec<crate::learn::LearnNodeMeta>,
    },
    /// Opens the native OS file picker and attaches chosen files to a Study Notebook's `SourceScope`.
    OpenLearnSourcePicker { plan_id: crate::plan_mode::PlanId },
    /// Opens the native OS file picker to stage initial sources while creating a new Learn notebook.
    OpenLearnCreateSourcePicker,
    /// Deletes a Study Notebook (`SourceScope`, progress, and flashcards) from SQLite.
    DeleteLearnNotebook { plan_id: crate::plan_mode::PlanId },
    /// Extracts real text from attached `SourceScope` documents (PDF via `pdftotext`, MD, TXT, CSV, code)
    /// and generates a grounded Study Pack using the selected model (with deterministic local fallback).
    GenerateLearnStudyPack {
        plan_id: crate::plan_mode::PlanId,
        topic: String,
        scope: crate::learn::SourceScope,
        provider_id: Option<ProviderId>,
        model_id: Option<ModelId>,
        language: crate::learn::LearnLanguage,
    },
    /// Runs optional CPU Audio Overview script/TTS planning off the UI thread.
    GenerateLearnAudioOverview {
        plan_id: crate::plan_mode::PlanId,
        topic: String,
        scope: crate::learn::SourceScope,
    },
    /// M13: Loads durable memories scoped strictly to `scope` (never leaks across projects).
    ListMemories {
        scope: crate::memory::MemoryScopeFilter,
        query: Option<String>,
        include_expired: bool,
    },
    /// M13: Creates or updates a durable memory (enforces `Episodic` evidence guard).
    SaveMemory { record: crate::memory::MemoryRecord },
    /// M13: Permanently deletes a memory and its matching vector entry.
    DeleteMemory { id: crate::memory::MemoryId },
    /// M13: Toggles `pinned` on a persisted memory.
    TogglePinMemory {
        id: crate::memory::MemoryId,
        pinned: bool,
    },
    /// M13: Loads project-scoped decision history entries.
    ListDecisions {
        project_id: ProjectId,
        status_filter: Option<crate::memory::DecisionStatus>,
    },
    /// M13: Creates or updates a project decision record.
    SaveDecision {
        record: crate::memory::DecisionRecord,
    },
    /// M13: Atomically supersedes `old_id` with `new_decision`.
    SupersedeDecision {
        old_id: crate::memory::DecisionId,
        new_decision: crate::memory::DecisionRecord,
    },
    /// M13: Permanently deletes a decision record and its vector entry.
    DeleteDecision { id: crate::memory::DecisionId },
    /// M13: Approves a pending `Ask`-mode memory candidate for the active scope.
    ApproveMemoryCandidate {
        candidate_id: String,
        active_project_id: Option<ProjectId>,
    },
    /// M13: Dismisses a pending `Ask`-mode memory candidate without saving.
    DismissMemoryCandidate { candidate_id: String },
    /// M13: Dismisses a conflict pair so consolidation will not re-flag it.
    DismissMemoryConflict { group_id: String, pair_key: String },
    /// M13 / Task 59317: Runs hybrid deferred consolidation (observations + TTL purge + dedup + conflicts) for `scope`.
    ConsolidateMemories {
        scope: crate::memory::MemoryScopeFilter,
    },
    /// Task 59317: Records a `SessionCompleted` lifecycle observation and triggers deferred
    /// consolidation when `auto_consolidation_enabled` is active.
    FinalizeSessionObservations {
        conversation_id: ConversationId,
        project_id: Option<ProjectId>,
    },
    /// Task 59317 Phase 4: Runs a strictly read-only memory audit (duplicates, contradictions,
    /// low-evidence, generic, obsolete, stale) without deleting any memory automatically.
    AuditMemories {
        scope: crate::memory::MemoryScopeFilter,
    },
    /// Task 59317 Phase 4: Explicitly exports canonical SQLite memories & decisions to editable
    /// Markdown files under `base_dir` (defaults to `<data_dir>`).
    ExportMemoriesMarkdown {
        scope: crate::memory::MemoryScopeFilter,
        base_dir: Option<PathBuf>,
    },
    /// Task 59317 Phase 4: Explicitly validates & imports edited Markdown files back into canonical
    /// SQLite, surfacing revision conflicts instead of silently overwriting.
    ImportMemoriesMarkdown {
        base_dir: Option<PathBuf>,
        overwrite_conflicts: bool,
    },
    /// Task 59317 Phase 4: Rebuilds FTS5 memory & decision search indexes from canonical SQLite.
    RebuildMemoryIndexes,
    /// M13: Updates `AppSettings::memory_capture_policy`.
    SetMemoryCapturePolicy {
        policy: crate::memory::MemoryCapturePolicy,
    },
    /// Task 59317: Updates `AppSettings::memory_settings` (observation, auto-consolidation,
    /// semantic extraction toggles, and conservative limits).
    UpdateMemoryRuntimeSettings {
        settings: crate::memory::MemoryRuntimeSettings,
    },
    /// M13: Explicitly saves a chat message or `/remember` text as a `UserConfirmed` memory.
    SaveMessageToMemory {
        project_id: Option<ProjectId>,
        conversation_id: Option<ConversationId>,
        title: String,
        content: String,
        source_ref: String,
    },
    /// M14: Starts a budgeted Deep Research run gated by a single runtime-driven approval modal.
    StartDeepResearch {
        conversation_id: Option<ConversationId>,
        project_id: Option<ProjectId>,
        provider_id: ProviderId,
        model_id: ModelId,
        topic: String,
        budget: crate::research::ResearchBudget,
    },
    /// M14: Resumes a saved Deep Research session (prompts only when extending scope/budget).
    ResumeDeepResearch {
        session_id: crate::research::ResearchSessionId,
        additional_query: Option<String>,
        extra_budget: Option<crate::research::ResearchBudget>,
    },
    /// M14: Exports a persisted Deep Research report atomically (Markdown, JSON, or PDF).
    ExportResearchReport {
        session_id: crate::research::ResearchSessionId,
        format: crate::research::ResearchExportFormat,
        destination_path: PathBuf,
    },
    /// Cancels active background work and cleanly shuts down the core runtime.
    Shutdown,
}

/// Mandatory lifecycle and state-transition events delivered reliably to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlEvent {
    /// Initial persisted settings, conversation summaries, and provider configs loaded at startup.
    InitialStateLoaded {
        settings: AppSettings,
        conversations: Vec<ConversationSummary>,
        providers: Vec<ProviderConfig>,
    },
    /// Updated or reset application settings persisted cleanly.
    SettingsUpdated(AppSettings),
    /// Updated newest-first conversation summary list for sidebar hydration.
    ConversationsUpdated(Vec<ConversationSummary>),
    /// Full persisted conversation record and its active message branch.
    ConversationLoaded {
        conversation: ConversationRecord,
        messages: Vec<Message>,
    },
    /// Sibling-version metadata (`< 1 / N >`) for messages on the active branch of `conversation_id`.
    ConversationBranchInfo {
        conversation_id: ConversationId,
        branch_siblings: BTreeMap<MessageId, MessageBranchInfo>,
    },
    /// Persisted image or document attachments grouped by message ID for `conversation_id`.
    ConversationAttachments {
        conversation_id: ConversationId,
        attachments: BTreeMap<MessageId, Vec<ImageAttachment>>,
    },
    /// Files selected by the user from the native OS multi-file picker dialog or pasted via clipboard.
    AttachmentsPicked { paths: Vec<PathBuf> },
    /// Raster image bytes pasted from the OS clipboard (e.g. screenshot via `Ctrl+V`).
    ClipboardImagePasted { filename: String, bytes: Vec<u8> },
    /// Results returned for an asynchronous `AppCommand::SearchConversations` query.
    SearchResults {
        request_id: u64,
        query: String,
        hits: Vec<SearchHit>,
    },
    /// Confirmation that a conversation was deleted from SQLite.
    ConversationDeleted { conversation_id: ConversationId },
    /// Confirmation that a new message node was committed to SQLite.
    MessagePersisted {
        conversation_id: ConversationId,
        message: Message,
    },
    /// Updated message state committed to SQLite (e.g., terminal completed/stopped/error state).
    MessageUpdated {
        conversation_id: ConversationId,
        message: Message,
    },
    /// Result of a live provider health probe.
    ProviderHealthUpdated {
        provider_id: ProviderId,
        status: Result<ProviderStatus, String>,
        unreachable_hint: Option<String>,
    },
    /// Updated model catalog/installed list fetched from a provider.
    ModelsListed {
        provider_id: ProviderId,
        models: Vec<ModelInfo>,
    },
    /// Lifecycle transition update for a model load or unload request.
    ModelLoadStateChanged {
        provider_id: ProviderId,
        model_id: Option<ModelId>,
        state: ModelLoadState,
    },
    /// Assistant generation started and registered an active stream.
    GenerationStarted {
        conversation_id: ConversationId,
        message_id: MessageId,
        provider_id: ProviderId,
        model_id: ModelId,
    },
    /// Assistant generation completed after all buffered stream deltas were flushed.
    GenerationCompleted {
        conversation_id: ConversationId,
        message_id: MessageId,
    },
    /// Assistant generation stopped by user cancellation or shutdown after buffered deltas were flushed.
    GenerationStopped {
        conversation_id: ConversationId,
        message_id: MessageId,
    },
    /// Assistant generation failed after all buffered partial deltas were flushed.
    GenerationFailed {
        conversation_id: ConversationId,
        message_id: MessageId,
        error: String,
    },
    /// Post-completion token/throughput telemetry reported for a generated message.
    GenerationStatsUpdated {
        conversation_id: ConversationId,
        message_id: MessageId,
        stats: InferenceStats,
    },
    /// Provider configuration saved and applied cleanly.
    ProviderConfigSaved(ProviderConfig),
    /// Custom provider deleted from registry, secrets store, and SQLite.
    ProviderDeleted { provider_id: ProviderId },
    /// Incremental download progress emitted during `AppCommand::PullModel`.
    ModelPullProgress {
        provider_id: ProviderId,
        model_id: ModelId,
        event: PullProgressEvent,
    },
    /// Model pull finished cleanly and refreshed the catalog.
    ModelPullCompleted {
        provider_id: ProviderId,
        model_id: ModelId,
    },
    /// Model pull was cancelled by user or shutdown.
    ModelPullCancelled {
        provider_id: ProviderId,
        model_id: ModelId,
    },
    /// Model pull failed with a typed/actionable error message.
    ModelPullFailed {
        provider_id: ProviderId,
        model_id: ModelId,
        error: String,
    },
    /// Installable variants discovered for a Hugging Face / ModelScope repository.
    PullVariantsLoaded {
        provider_id: ProviderId,
        repo_or_url: String,
        info: PullVariantsInfo,
    },
    /// Repository inspection failed (e.g. unsupported GGUF architecture, gated repo, or offline).
    PullVariantsFailed {
        provider_id: ProviderId,
        repo_or_url: String,
        error: String,
    },
    /// Active/paused downloads snapshot returned by a catalog provider.
    DownloadsListed {
        provider_id: ProviderId,
        downloads: Vec<DownloadInfo>,
    },
    /// Confirmation that a model was deleted from disk and cleaned up in SQLite.
    ModelDeleted {
        provider_id: ProviderId,
        model_id: ModelId,
    },
    /// Loaded server-side and local SQLite options for a specific model.
    ModelOptionsLoaded {
        provider_id: ProviderId,
        model_id: ModelId,
        server_options: Option<ModelServerOptions>,
        user_settings: Option<ModelUserSettings>,
    },
    /// Failed to load server-side or local SQLite options for a model.
    ModelOptionsLoadFailed {
        provider_id: ProviderId,
        model_id: ModelId,
        error: String,
    },
    /// Saved server-side and/or local SQLite options for a model.
    ModelOptionsSaved {
        provider_id: ProviderId,
        model_id: ModelId,
        reload_required: bool,
        user_settings: ModelUserSettings,
    },
    /// Failed to save server-side or local SQLite options for a model.
    ModelOptionsSaveFailed {
        provider_id: ProviderId,
        model_id: ModelId,
        error: String,
    },
    /// Result of a host hardware & recipe/backend discovery fetch.
    SystemInfoUpdated {
        provider_id: ProviderId,
        info: Result<SystemInfo, String>,
    },
    /// Updated list of persisted reusable assistant profiles.
    AssistantsUpdated(Vec<AssistantProfile>),
    /// Single conversation export completed (clipboard content and optional saved file path).
    ConversationExported {
        conversation_id: ConversationId,
        format: ExportFormat,
        content: String,
        saved_path: Option<PathBuf>,
    },
    /// Full zero-secret workspace backup JSON written atomically to disk.
    BackupExported {
        path: PathBuf,
        assistants_count: usize,
        conversations_count: usize,
        messages_count: usize,
    },
    /// Backup JSON validated and atomically imported into SQLite + FTS5.
    BackupImported { summary: ImportSummary },
    /// Live hardware telemetry snapshot from visible-only polling.
    SystemStatsUpdated {
        provider_id: ProviderId,
        stats: Result<SystemStats, String>,
    },
    /// Updated list of configured MCP servers persisted in SQLite.
    McpServersUpdated(Vec<McpServerConfig>),
    /// Live connection and discovered-tool state for a configured MCP server.
    McpServerStatusUpdated {
        server_id: McpServerId,
        status: McpServerStatus,
    },
    /// Model requested an MCP tool call that requires explicit user approval before executing.
    ToolApprovalRequested(PendingToolApproval),
    /// Pending tool approval was resolved (approved, denied, or cancelled).
    ToolApprovalResolved { approval_id: String },
    /// Ordered agent activity update for a single tool call.
    ToolActivityUpdated {
        conversation_id: ConversationId,
        tool_call_id: String,
        server_name: String,
        tool_name: String,
        action_summary: String,
        phase: ToolActivityPhase,
    },
    /// Updated list of workspace projects persisted in SQLite.
    ProjectsUpdated(Vec<ProjectRecord>),
    /// Updated shared file list for a workspace project.
    ProjectFilesUpdated {
        project_id: ProjectId,
        files: Vec<ProjectFileRecord>,
    },
    /// Asynchronous direct-child workspace listing returned by the Coding Agent read tool.
    WorkspaceEntriesLoaded {
        project_id: ProjectId,
        relative_path: String,
        entries: Result<Vec<String>, String>,
    },
    /// Asynchronous bounded UTF-8 file preview returned by the Coding Agent read tool.
    WorkspaceFileLoaded {
        project_id: ProjectId,
        relative_path: String,
        content: Result<String, String>,
    },
    /// Updated list of recent and active background jobs.
    BackgroundJobsUpdated(Vec<BackgroundJobRecord>),
    /// Structured observability snapshot of how the outgoing prompt context was assembled for a turn.
    ContextAssembled {
        conversation_id: ConversationId,
        report: ContextAssemblyReport,
    },
    /// Updated list of discovered Agent Skills (global + active project scope).
    SkillsUpdated(Vec<SkillRecord>),
    /// Content loaded for an auxiliary skill reference file (`references/`, `scripts/`, `assets/`).
    SkillReferenceLoaded {
        skill_id: SkillId,
        rel_path: String,
        content: String,
    },
    /// Updated list of persisted reusable Prompt Templates.
    PromptTemplatesUpdated(Vec<PromptTemplateRecord>),
    /// Updated list of staged Coding Agent file edits awaiting user diff review.
    StagedEditsUpdated(Vec<StagedEdit>),
    /// Active execution harness resolved for `conversation_id` (`Task 96410`).
    HarnessSelected {
        conversation_id: ConversationId,
        harness: HarnessId,
        explicit: bool,
    },
    /// Recent permission audit log entries loaded for Advanced Mode inspection.
    PermissionAuditLoaded {
        project_id: Option<ProjectId>,
        events: Vec<PermissionAuditEvent>,
    },
    /// One new permission decision or diff apply/rollback audit event was recorded.
    PermissionAuditRecorded(PermissionAuditEvent),
    /// Folder selected via the native OS directory chooser for a Project working directory.
    ProjectFolderPicked { path: PathBuf },
    /// Updated lifecycle snapshot of Kestrel's managed local inference runtime (`M10.5`).
    ManagedRuntimeStatusUpdated(ManagedRuntimeStatus),
    /// Host hardware specs detected automatically for starter-model sizing (`M10.5`).
    HostHardwareDetected(HostHardwareProfile),
    /// Anchored Goal Contract, drift analysis, and omission report updated for a conversation (`M10.6a`).
    GoalContractUpdated {
        conversation_id: ConversationId,
        contract: Option<GoalContract>,
        drift: Option<DriftReport>,
        omissions: Option<OmissionReport>,
    },
    /// Unified real-time agent activity lifecycle or progress event.
    AgentEvent(AgentEvent),
    /// Persisted agent activity history hydrated for a loaded conversation (post-restart recovery).
    AgentActivityLoaded {
        conversation_id: ConversationId,
        events: Vec<AgentEvent>,
    },
    /// Persisted resource registry records hydrated for a loaded conversation.
    SessionResourcesLoaded {
        conversation_id: ConversationId,
        resources: Vec<Resource>,
    },
    /// One resource metadata record was created or updated in the Resource Registry.
    ResourceUpdated(Resource),
    /// Resolved read-only resource preview ready for display in the Workspace Panel.
    ResourcePreviewLoaded(ResourcePreviewPayload),
    /// Active Plan Mode [`ExecutionPlan`] updated or loaded for a conversation.
    ExecutionPlanUpdated {
        conversation_id: ConversationId,
        plan: Option<ExecutionPlan>,
    },
    /// Artifact Library & Version History loaded for `project_id` (`M11`).
    ProjectArtifactVersionsLoaded {
        project_id: ProjectId,
        versions: Vec<ArtifactVersionRecord>,
    },
    /// One artifact version record was created or updated (`M11`).
    ArtifactVersionUpdated(ArtifactVersionRecord),
    /// Structural or textual version comparison computed inside the project (`M11`).
    ArtifactDiffComputed {
        project_id: ProjectId,
        base_version_id: ArtifactVersionId,
        target_version_id: ArtifactVersionId,
        summary: String,
        diff_text: String,
    },
    /// Artifact export finished cleanly and registered the exported path (`M11`).
    ArtifactExported {
        version_id: ArtifactVersionId,
        exported_path: String,
        format: String,
    },
    /// Hydrated list of persisted Study Notebooks for `Learn Home` (`Task 97210`).
    LearnNotebooksLoaded {
        notebooks: Vec<crate::learn::LearnNotebookSnapshot>,
        total_due_flashcards: usize,
    },
    /// A Study Notebook was created or opened and is ready for `Learn Workspace` (`Task 97210`).
    LearnNotebookOpened {
        notebook: Box<crate::learn::LearnNotebookSnapshot>,
    },
    /// A Study Notebook persistence call succeeded.
    LearnNotebookSaved { plan_id: crate::plan_mode::PlanId },
    /// A Study Notebook was deleted from SQLite.
    LearnNotebookDeleted { plan_id: crate::plan_mode::PlanId },
    /// Native file picker returned files to attach while creating a new Learn notebook.
    LearnCreateSourcesPicked { paths: Vec<PathBuf> },
    /// Result of document-grounded Study Pack generation (`Gerar Material`).
    LearnStudyPackGenerated {
        plan_id: crate::plan_mode::PlanId,
        notebook: Box<crate::learn::LearnNotebookSnapshot>,
        used_model: bool,
        extracted_sources: usize,
        warning: Option<String>,
    },
    /// CPU Audio Overview planning/synthesis finished for `plan_id`.
    LearnAudioOverviewReady {
        plan_id: crate::plan_mode::PlanId,
        result: crate::learn::AudioOverviewResult,
    },
    /// M13: Hydrated memory list for the requested scope.
    MemoriesLoaded {
        scope: crate::memory::MemoryScopeFilter,
        memories: Vec<crate::memory::MemoryRecord>,
    },
    /// M13: Hydrated project decision history list.
    DecisionsLoaded {
        project_id: ProjectId,
        decisions: Vec<crate::memory::DecisionRecord>,
    },
    /// M13: Pending `Ask`-mode memory candidates visible for the active scope.
    MemoryCandidateSuggested {
        candidate: crate::memory::MemoryCandidate,
    },
    /// M13: Candidate was auto-saved under `AutoWithBadge` (includes undo/delete id).
    MemoryAutoSaved { record: crate::memory::MemoryRecord },
    /// M13: Candidate was dismissed or approved and removed from the in-memory queue.
    MemoryCandidateResolved { candidate_id: String },
    /// M13: Deterministic consolidation completed for the requested scope.
    MemoryConsolidationCompleted {
        report: crate::memory::MemoryConsolidationReport,
    },
    /// Task 59317 Phase 4: Read-only audit report produced for the requested memory scope.
    MemoryAuditCompleted {
        report: crate::memory_audit_markdown::MemoryAuditReport,
    },
    /// Task 59317 Phase 4: Explicit Markdown projection export finished.
    MemoryMarkdownExported {
        report: crate::memory_audit_markdown::MarkdownExportReport,
    },
    /// Task 59317 Phase 4: Explicit validated Markdown -> SQLite import finished.
    MemoryMarkdownImported {
        report: crate::memory_audit_markdown::MarkdownImportReport,
    },
    /// Task 59317 Phase 4: Canonical FTS5 memory/decision indexes rebuilt cleanly.
    MemoryIndexesRebuilt { indexed_records: usize },
    /// M13: Memory operation validation or storage failure surfaced cleanly.
    MemoryOperationFailed { message: String },
    /// M14: Recent persisted Deep Research sessions loaded at startup.
    ResearchSessionsLoaded(Vec<crate::research::ResearchSessionRecord>),
    /// M14: Updated checkpoint snapshot for a Deep Research session.
    ResearchSessionUpdated(crate::research::ResearchSessionRecord),
    /// M14: Report export succeeded atomically.
    ResearchReportExported {
        session_id: crate::research::ResearchSessionId,
        format: crate::research::ResearchExportFormat,
        destination_path: String,
    },
    /// Non-fatal operational or validation error banner surfaced to the UI.
    ErrorBanner(String),
    /// Core runtime loop has cancelled child tasks and is ready to join.
    ShutdownComplete,
}

/// Coalesced text and reasoning chunks for a single assistant message stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDelta {
    pub conversation_id: ConversationId,
    pub message_id: MessageId,
    pub content_append: String,
    pub reasoning_append: String,
}

impl StreamDelta {
    /// Returns `true` when neither content nor reasoning text is buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.content_append.is_empty() && self.reasoning_append.is_empty()
    }
}

/// Sends a mandatory [`ControlEvent`] using async backpressure (never `try_send`) and wakes the UI.
pub async fn emit_control_event(
    tx: &mpsc::Sender<ControlEvent>,
    repaint: &dyn RepaintSignal,
    event: ControlEvent,
) -> Result<(), CoreError> {
    tx.send(event).await.map_err(|_| CoreError::ChannelClosed)?;
    repaint.request_repaint();
    Ok(())
}

enum DeltaChannel {
    Content,
    Reasoning,
}

struct CoalescerState {
    pending: HashMap<ConversationId, HashMap<MessageId, StreamDelta>>,
    order: Vec<(ConversationId, MessageId)>,
    last_repaint_at: Option<Instant>,
    delayed_repaint_scheduled: bool,
}

/// Per-stream ordered accumulator coalescing high-frequency chunks with a 16 ms repaint window.
#[derive(Clone)]
pub struct StreamDeltaCoalescer {
    state: Arc<Mutex<CoalescerState>>,
    repaint: Arc<dyn RepaintSignal>,
    repaint_interval: Duration,
}

impl StreamDeltaCoalescer {
    /// Creates a coalescer with the default 16 ms (<=60 Hz) repaint throttle window.
    #[must_use]
    pub fn new(repaint: Arc<dyn RepaintSignal>) -> Self {
        Self::with_repaint_interval(repaint, DEFAULT_REPAINT_INTERVAL)
    }

    /// Creates a coalescer with an explicit repaint throttle interval.
    #[must_use]
    pub fn with_repaint_interval(
        repaint: Arc<dyn RepaintSignal>,
        repaint_interval: Duration,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(CoalescerState {
                pending: HashMap::new(),
                order: Vec::new(),
                last_repaint_at: None,
                delayed_repaint_scheduled: false,
            })),
            repaint,
            repaint_interval,
        }
    }

    /// Appends ordered content text for `(conv_id, msg_id)` and triggers throttled repaint.
    pub fn push_content(&self, conv_id: &ConversationId, msg_id: &MessageId, chunk: &str) {
        self.push_chunk(conv_id, msg_id, chunk, DeltaChannel::Content);
    }

    /// Appends ordered reasoning text for `(conv_id, msg_id)` and triggers throttled repaint.
    pub fn push_reasoning(&self, conv_id: &ConversationId, msg_id: &MessageId, chunk: &str) {
        self.push_chunk(conv_id, msg_id, chunk, DeltaChannel::Reasoning);
    }

    /// Explicit ordering barrier called strictly before emitting terminal `ControlEvent::Generation*`.
    ///
    /// Forces immediate repaint readiness when buffered deltas exist for `(conv_id, msg_id)` so
    /// the UI observes and drains all remaining text before processing the terminal control event.
    pub fn flush_stream(&self, conv_id: &ConversationId, msg_id: &MessageId) {
        let should_repaint = {
            let mut state = self.lock_state();
            let has_pending = state
                .pending
                .get(conv_id)
                .and_then(|by_msg| by_msg.get(msg_id))
                .is_some_and(|delta| !delta.is_empty());
            if has_pending {
                state.last_repaint_at = Some(Instant::now());
                state.delayed_repaint_scheduled = false;
            }
            has_pending
        };

        if should_repaint {
            self.repaint.request_repaint();
        }
    }

    /// Drains all buffered deltas in deterministic first-arrival stream order.
    #[must_use]
    pub fn drain_ready(&self) -> Vec<StreamDelta> {
        let (order, mut pending) = {
            let mut state = self.lock_state();
            state.delayed_repaint_scheduled = false;
            if state.order.is_empty() {
                return Vec::new();
            }
            (
                std::mem::take(&mut state.order),
                std::mem::take(&mut state.pending),
            )
        };

        let mut drained = Vec::with_capacity(order.len());
        for (conv_id, msg_id) in order {
            if let Some(by_msg) = pending.get_mut(&conv_id)
                && let Some(delta) = by_msg.remove(&msg_id)
                && !delta.is_empty()
            {
                drained.push(delta);
            }
        }
        drained
    }

    fn push_chunk(
        &self,
        conv_id: &ConversationId,
        msg_id: &MessageId,
        chunk: &str,
        channel: DeltaChannel,
    ) {
        if chunk.is_empty() {
            return;
        }

        enum RepaintAction {
            Immediate,
            After(Duration),
            None,
        }

        let action = {
            let mut state = self.lock_state();
            let inserted_new = Self::append_to_buffer(&mut state, conv_id, msg_id, chunk, channel);
            if inserted_new {
                state.order.push((conv_id.clone(), msg_id.clone()));
            }

            let now = Instant::now();
            match state.last_repaint_at {
                None => {
                    state.last_repaint_at = Some(now);
                    state.delayed_repaint_scheduled = false;
                    RepaintAction::Immediate
                }
                Some(prev) => {
                    let elapsed = now.saturating_duration_since(prev);
                    if elapsed >= self.repaint_interval {
                        state.last_repaint_at = Some(now);
                        state.delayed_repaint_scheduled = false;
                        RepaintAction::Immediate
                    } else if !state.delayed_repaint_scheduled {
                        state.delayed_repaint_scheduled = true;
                        RepaintAction::After(self.repaint_interval.saturating_sub(elapsed))
                    } else {
                        RepaintAction::None
                    }
                }
            }
        };

        match action {
            RepaintAction::Immediate => self.repaint.request_repaint(),
            RepaintAction::After(delay) => self.repaint.request_repaint_after(delay),
            RepaintAction::None => {}
        }
    }

    fn append_to_buffer(
        state: &mut CoalescerState,
        conv_id: &ConversationId,
        msg_id: &MessageId,
        chunk: &str,
        channel: DeltaChannel,
    ) -> bool {
        if let Some(by_msg) = state.pending.get_mut(conv_id)
            && let Some(delta) = by_msg.get_mut(msg_id)
        {
            match channel {
                DeltaChannel::Content => delta.content_append.push_str(chunk),
                DeltaChannel::Reasoning => delta.reasoning_append.push_str(chunk),
            }
            return false;
        }

        let mut delta = StreamDelta {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
            content_append: String::new(),
            reasoning_append: String::new(),
        };
        match channel {
            DeltaChannel::Content => delta.content_append.push_str(chunk),
            DeltaChannel::Reasoning => delta.reasoning_append.push_str(chunk),
        }

        state
            .pending
            .entry(conv_id.clone())
            .or_default()
            .insert(msg_id.clone(), delta);
        true
    }

    fn lock_state(&self) -> MutexGuard<'_, CoalescerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for StreamDeltaCoalescer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pending_streams = self.lock_state().order.len();
        f.debug_struct("StreamDeltaCoalescer")
            .field("repaint_interval", &self.repaint_interval)
            .field("pending_streams", &pending_streams)
            .finish_non_exhaustive()
    }
}
